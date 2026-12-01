"""Tiny double-entry ledger worlds used by the verification kernel self-tests."""

from __future__ import annotations

from collections.abc import Mapping
from dataclasses import dataclass
from decimal import Decimal, InvalidOperation
from typing import Any

ZERO = Decimal(0)


@dataclass(frozen=True)
class LedgerLine:
	account: str
	debit: Decimal | float = ZERO
	credit: Decimal | float = ZERO


@dataclass(frozen=True)
class Voucher:
	voucher_id: str
	lines: tuple[LedgerLine, ...]


def _coerce_amount(value: Any, field: str) -> Decimal:
	if isinstance(value, (bool, float)):
		raise TypeError(f"{field} must be exact decimal money, not {type(value).__name__}")
	try:
		amount = Decimal(value)
	except (InvalidOperation, TypeError, ValueError) as exc:
		raise ValueError(f"{field} is not valid decimal money") from exc
	if not amount.is_finite():
		raise ValueError(f"{field} must be finite")
	if amount < ZERO:
		raise ValueError(f"{field} must not be negative")
	return amount


def _coerce_account(value: Any) -> str:
	if not isinstance(value, str) or not value.strip():
		raise ValueError("line account must be a non-empty string")
	return value


def _coerce_line(line: Any) -> LedgerLine:
	if isinstance(line, Mapping):
		account = line.get("account")
		debit = line.get("debit", ZERO)
		credit = line.get("credit", ZERO)
	elif isinstance(line, LedgerLine):
		account = line.account
		debit = line.debit
		credit = line.credit
	elif isinstance(line, (tuple, list)) and len(line) == 3:
		account, debit, credit = line
	else:
		raise TypeError("ledger line must be a mapping, LedgerLine or (account, debit, credit) tuple")

	account = _coerce_account(account)
	debit = _coerce_amount(debit, "debit")
	credit = _coerce_amount(credit, "credit")
	if debit != ZERO and credit != ZERO:
		raise ValueError("a ledger line cannot have both debit and credit amounts")
	if debit == ZERO and credit == ZERO:
		raise ValueError("a ledger line must have a non-zero amount")
	return LedgerLine(account=account, debit=debit, credit=credit)


def _voucher_parts(voucher: Any) -> tuple[Any, Any]:
	if isinstance(voucher, Voucher):
		return voucher.voucher_id, voucher.lines
	if isinstance(voucher, Mapping):
		voucher_id = voucher.get("voucher_id", voucher.get("id"))
		lines = voucher.get("lines", voucher.get("entries"))
		return voucher_id, lines
	if hasattr(voucher, "voucher_id") and hasattr(voucher, "lines"):
		return voucher.voucher_id, voucher.lines
	raise TypeError("voucher must be a mapping or Voucher")


def _coerce_voucher(voucher: Any) -> Voucher:
	voucher_id, raw_lines = _voucher_parts(voucher)
	if voucher_id is None or not str(voucher_id):
		raise ValueError("voucher_id must be non-empty")
	if raw_lines is None:
		raise ValueError("voucher must contain lines")
	lines = tuple(_coerce_line(line) for line in raw_lines)
	if not lines:
		raise ValueError("voucher must contain at least one line")
	total_debit = sum((line.debit for line in lines), ZERO)
	total_credit = sum((line.credit for line in lines), ZERO)
	if total_debit != total_credit:
		raise ValueError("voucher debits must equal credits")
	return Voucher(voucher_id=str(voucher_id), lines=lines)


def _cancel_voucher_id(voucher: Any) -> str:
	if isinstance(voucher, str):
		return voucher
	if isinstance(voucher, Voucher):
		return voucher.voucher_id
	if isinstance(voucher, Mapping):
		voucher_id = voucher.get("voucher_id", voucher.get("id"))
		if voucher_id is not None:
			return str(voucher_id)
	if hasattr(voucher, "voucher_id"):
		return str(voucher.voucher_id)
	raise TypeError("cancel expects a voucher or voucher id")


class ToyLedger:
	"""A small exact-money double-entry ledger.

	Balances are net debit balances. Credit balances are therefore negative.
	"""

	def __init__(self) -> None:
		self.reset()

	@property
	def accounts(self) -> tuple[str, ...]:
		return tuple(sorted(self._accounts))

	@property
	def vouchers(self) -> tuple[Voucher, ...]:
		return tuple(self._vouchers.values())

	def reset(self) -> None:
		self._accounts: set[str] = set()
		self._balances: dict[str, Decimal | float | int] = {}
		self._vouchers: dict[str, Voucher] = {}
		self._cancelled: set[str] = set()

	def post(self, voucher: Any) -> Voucher:
		coerced = _coerce_voucher(voucher)
		if coerced.voucher_id in self._vouchers:
			raise ValueError(f"duplicate voucher id {coerced.voucher_id}")
		input_lines = tuple(self._storage_line(line) for line in coerced.lines)
		posted_lines = tuple(self._lines_for_posting(input_lines))
		if not posted_lines:
			raise ValueError("voucher posting must contain at least one line")
		posted = Voucher(voucher_id=coerced.voucher_id, lines=posted_lines)
		self._vouchers[posted.voucher_id] = posted
		self._apply_lines(posted.lines)
		return posted

	def cancel(self, voucher: Any) -> Voucher:
		voucher_id = _cancel_voucher_id(voucher)
		if voucher_id not in self._vouchers:
			raise KeyError(f"unknown voucher id {voucher_id}")
		if voucher_id in self._cancelled:
			raise ValueError(f"voucher {voucher_id} is already cancelled")
		original = self._vouchers[voucher_id]
		reversal_lines = tuple(self._reversal_lines(original.lines))
		reversal = Voucher(voucher_id=f"{voucher_id}:reversal", lines=reversal_lines)
		self._vouchers[reversal.voucher_id] = reversal
		self._apply_lines(reversal.lines)
		self._cancelled.add(voucher_id)
		return reversal

	def balances(self) -> dict[str, Decimal | float | int]:
		return {account: self._balances.get(account, 0) for account in sorted(self._accounts)}

	def snapshot(self) -> dict[str, Any]:
		return {
			"accounts": self.accounts,
			"balances": self.balances(),
			"vouchers": tuple(self._vouchers.values()),
			"cancelled": frozenset(self._cancelled),
		}

	def _apply_lines(self, lines: tuple[LedgerLine, ...]) -> None:
		for line in lines:
			self._accounts.add(line.account)
			self._balances[line.account] = self._balances.get(line.account, 0) + line.debit - line.credit

	def _amount_for_storage(self, amount: Decimal) -> Decimal | float:
		return amount

	def _storage_line(self, line: LedgerLine) -> LedgerLine:
		return LedgerLine(
			account=line.account,
			debit=self._amount_for_storage(line.debit),
			credit=self._amount_for_storage(line.credit),
		)

	def _lines_for_posting(self, lines: tuple[LedgerLine, ...]) -> tuple[LedgerLine, ...]:
		return lines

	def _reversal_lines(self, lines: tuple[LedgerLine, ...]) -> tuple[LedgerLine, ...]:
		return tuple(
			LedgerLine(account=line.account, debit=line.credit, credit=line.debit)
			for line in lines
		)


class UnbalancedPostLedger(ToyLedger):
	"""Defective world: posting silently drops the first line."""

	def _lines_for_posting(self, lines: tuple[LedgerLine, ...]) -> tuple[LedgerLine, ...]:
		return lines[1:]


class CancelLeaksLedger(ToyLedger):
	"""Defective world: cancellation leaves up to one cent of the first line unreversed."""

	_LEAK = Decimal("0.01")

	@staticmethod
	def _reduced_reversal_amount(amount: Decimal | float) -> Decimal | float:
		if amount == ZERO:
			return amount
		return amount - min(amount, CancelLeaksLedger._LEAK)

	def _reversal_lines(self, lines: tuple[LedgerLine, ...]) -> tuple[LedgerLine, ...]:
		reversal = super()._reversal_lines(lines)
		if not reversal:
			return reversal
		first = reversal[0]
		reduced = LedgerLine(
			account=first.account,
			debit=self._reduced_reversal_amount(first.debit),
			credit=self._reduced_reversal_amount(first.credit),
		)
		return (reduced, *reversal[1:])


class FloatRoundingLedger(ToyLedger):
	"""Defective world: amounts are stored as binary floating point values."""

	def _amount_for_storage(self, amount: Decimal) -> float:
		return float(amount)
