"""Receipt-backed ResultStore for callers opting into autoloop's CheckCache."""

from __future__ import annotations

import hashlib
import json
import math
import time
from pathlib import Path
from typing import TYPE_CHECKING

from verify.kernel.model import KernelError, LawResult, Outcome
from verify.kernel.verdict import _result_from_json, _result_to_json, evidence_digest

if TYPE_CHECKING:
	from collections.abc import Callable

	from autoloop.verification.cache import CheckCache, CheckCacheKey
	from autoloop.verification.receipts import ReceiptAttestation, ReceiptValidator

_KEY_DOMAIN = "verify-law-result-v1"
_SHA256_HEX = frozenset("0123456789abcdef")


class AutoloopCacheStore:
	"""Use with kernel.reuse.reuse_or_run and a trusted execution receipt authority.

	The issuer receives the exact attestation for a fresh result and returns its
	receipt ID, or None if the execution cannot be vouched for. The validator
	must check that receipt on every lookup, including its current validity.
	The kernel owns eligibility, law identity and required coverage checks.
	"""

	def __init__(
		self,
		cache: CheckCache,
		*,
		issue_receipt: Callable[[ReceiptAttestation], str | None],
		receipt_validator: ReceiptValidator,
	) -> None:
		self.cache = cache
		self._issue_receipt = issue_receipt
		self._receipt_validator = receipt_validator

	def get(self, key_digest: str) -> LawResult | None:
		if not _is_digest(key_digest):
			return None
		try:
			found = self.cache.lookup(_cache_key(key_digest), self._validate_entry, cacheable=True)
			if not found.hit or found.outcome is None:
				return None
			payload = self._read_payload(found.outcome.output_digest)
			if payload is None:
				return None
			result = _result_from_json(json.loads(payload))
			if _cacheable_pass(result) and evidence_digest(result) == found.outcome.evidence_digest:
				return result
		except (KernelError, OSError, ValueError, OverflowError, RecursionError):
			# Cache I/O, malformed metadata and malformed payloads are all misses.
			return None
		return None

	def put(self, key_digest: str, result: LawResult) -> None:
		from autoloop.verification.cache import CheckOutcome, _atomic_write, receipt_attestation

		if not _is_digest(key_digest) or not _cacheable_pass(result):
			return
		key = _cache_key(key_digest)
		payload = json.dumps(_result_to_json(result), sort_keys=True, separators=(",", ":"), allow_nan=False).encode()
		output_digest = hashlib.sha256(payload).hexdigest()
		outcome = CheckOutcome(
			evidence_id=f"{_KEY_DOMAIN}-{output_digest}",
			evidence_digest=evidence_digest(result),
			output_digest=output_digest,
			exit_code=0,
			completed_at=int(time.time()),
		)
		try:
			receipt_id = self._issue_receipt(receipt_attestation(self.cache.key_digest(key), outcome))
			if not receipt_id:
				return
			# Publish the payload before metadata. Interrupted writes leave at
			# most an unreferenced payload, and readers always verify its digest.
			if self._read_payload(output_digest) is None:
				_atomic_write(self._payload_path(output_digest), payload)
			self.cache.store(key, outcome, receipt_id, self._validate_entry, cacheable=True)
		except (OSError, ValueError, RecursionError):
			# A cache write failure must not discard a fresh result.
			return

	def _validate_entry(self, receipt_id: str, attestation: ReceiptAttestation) -> bool:
		# Missing or damaged payloads invalidate an entry on lookup and
		# allow CheckCache.store to replace it after fresh execution.
		return (
			attestation.exit_code == 0
			and self._receipt_validator(receipt_id, attestation) is True
			and self._read_payload(attestation.output_digest) is not None
		)

	def _payload_path(self, digest: str) -> Path:
		return self.cache.root / "verify-law-results" / digest[:2] / f"{digest[2:]}.json"

	def _read_payload(self, digest: str) -> bytes | None:
		if not _is_digest(digest):
			return None
		try:
			payload = self._payload_path(digest).read_bytes()
		except OSError:
			return None
		return payload if hashlib.sha256(payload).hexdigest() == digest else None


def _cache_key(key_digest: str) -> CheckCacheKey:
	from autoloop.verification.cache import CheckCacheKey, InputDigest

	# ResultStore receives a digest that already commits to every closed input
	# and to the law ID, version, namespace and tier. Domain-separate the
	# projection so it cannot be confused with an ordinary command entry.
	return CheckCacheKey(
		code_tree_sha256=_KEY_DOMAIN,
		tooling_digest=_KEY_DOMAIN,
		argv=(_KEY_DOMAIN,),
		interpreter_dependency_lock_digest=_KEY_DOMAIN,
		env_allowlist_digest=_KEY_DOMAIN,
		platform=_KEY_DOMAIN,
		input_digests=(InputDigest("law-key", key_digest),),
	)


def _is_digest(value: object) -> bool:
	return isinstance(value, str) and len(value) == 64 and all(char in _SHA256_HEX for char in value)


def _cacheable_pass(result: LawResult) -> bool:
	return (
		result.outcome is Outcome.PASS
		and result.fresh
		and result.examples > 0
		and not result.missing_classes
		and 0 <= result.duration_s
		and math.isfinite(result.duration_s)
	)


AutoloopCacheResultStore = AutoloopCacheStore
