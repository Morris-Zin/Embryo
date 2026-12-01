"""Offline model of the ADR 0008 durable background posting protocol.

``sale_posting`` ties claim, dispatch, failure recording and invoice commit to
Frappe rows, transactions and Redis. The model treats each row-locked mutation
as atomic and uses integer time and simulated wake-ups. It assumes valid sales
with healthy idempotency reservations and an infrastructure fault budget that
leaves a successful attempt before the three-attempt review limit. It cannot
verify SQL lock races, Frappe commit/rollback behavior, invoice side effects,
or the separate synchronous retry path in ``vouchers._run_idempotent``.
"""

from __future__ import annotations

from collections import deque
from dataclasses import dataclass
from typing import Literal

CLAIM_SECONDS = 150
MAX_ATTEMPTS = 3


@dataclass(frozen=True)
class Claim:
	key: str
	token: int | None


@dataclass
class _Request:
	status: str = "pending"
	attempts: int = 0
	token: int | None = None
	ready_at: int = 0


class PostingWorld:
	"""Durable requests and invoice bindings survive loss of wake-up delivery."""

	def reset(self) -> None:
		self.now = 0
		self.scheduler_online = True
		self.queue_online = True
		self._requests: dict[str, _Request] = {}
		self._wakes: deque[str] = deque()
		self.invoices: list[tuple[str, str]] = []
		self.bindings: dict[str, str] = {}

	def snapshot(self):
		return {
			"requests": {
				key: (row.status, row.attempts, row.token, row.ready_at) for key, row in self._requests.items()
			},
			"invoices": tuple(self.invoices),
			"bindings": dict(self.bindings),
		}

	def advance(self, seconds: int) -> None:
		self.now += seconds

	def accept(self, key: str) -> str:
		if key not in self._requests:
			self._requests[key] = _Request()
			self._wake(key)
		return self._requests[key].status

	def _wake(self, key: str) -> None:
		if self.queue_online:
			self._wakes.append(key)

	def set_queue_online(self, online: bool) -> None:
		self.queue_online = online
		if not online:
			self._wakes.clear()

	def take_wake(self) -> str | None:
		return self._wakes.popleft() if self._wakes else None

	def _head(self) -> tuple[str, _Request] | None:
		return next((pair for pair in self._requests.items() if pair[1].status in {"pending", "posting"}), None)

	def _dispatchable(self, row: _Request) -> bool:
		return self.now >= row.ready_at

	def scheduler_tick(self) -> None:
		if self.scheduler_online and (head := self._head()) is not None:
			key, row = head
			if self._dispatchable(row):
				self._wake(key)

	def _token(self, attempt: int) -> int | None:
		return attempt

	def deliver(self, wake_hint: str) -> Claim | None:
		"""Begin a job. The hint wakes the worker and the durable head picks the sale."""
		if not wake_hint or (head := self._head()) is None:
			return None
		key, row = head
		if self.now < row.ready_at:
			return None
		if key in self.bindings or row.attempts >= MAX_ATTEMPTS:
			self._transition(row, "needs_review")
			return None
		row.attempts += 1
		self._transition(row, "posting", ready_at=self.now + CLAIM_SECONDS, token=self._token(row.attempts))
		return Claim(key, row.token)

	@staticmethod
	def _transition(row: _Request, status: str, *, ready_at: int = 0, token: int | None = None) -> None:
		row.status = status
		row.token = token
		row.ready_at = ready_at

	def _owned_request(self, claim: Claim) -> _Request | None:
		row = self._requests[claim.key]
		if row.status == "posting" and row.token == claim.token:
			return row
		return None

	def post(self, claim: Claim, *, crash: Literal["before_commit", "after_commit"] | None = None) -> str | None:
		row = self._owned_request(claim)
		if row is None or self.now >= row.ready_at:
			return None
		if claim.key in self.bindings:
			self._transition(row, "needs_review")
			return None
		invoice = f"INV-{len(self.invoices) + 1}"
		if crash == "before_commit":
			return None
		self.invoices.append((claim.key, invoice))
		self.bindings[claim.key] = invoice
		self._transition(row, "posted")
		return None if crash == "after_commit" else invoice

	def retry(self, claim: Claim) -> None:
		row = self._owned_request(claim)
		if row is None:
			return
		if claim.key in self.bindings or row.attempts >= MAX_ATTEMPTS:
			self._transition(row, "needs_review")
			return
		self._transition(row, "pending", ready_at=self.now + 2 ** row.attempts)


class UnfencedClaimWorld(PostingWorld):
	"""Defect: claim creation omits the token, so old and replacement claims match."""

	def _token(self, attempt: int) -> None:
		return None


class SkipsStaleClaimsWorld(PostingWorld):
	"""Defect: the recovery dispatcher wakes pending requests only."""

	def _dispatchable(self, row: _Request) -> bool:
		return row.status == "pending" and super()._dispatchable(row)
