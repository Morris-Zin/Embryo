"""Check double-entry balance for active vouchers and the entire ledger."""

from collections import defaultdict
from decimal import Decimal

from verify.kernel.context import LawContext
from verify.kernel.model import LawKind
from verify.kernel.registry import Registry
from verify.packs.erpnext import strategies

_REQUIRED_CLASSES = frozenset({strategies.SALE, strategies.MULTI_LINE})
_ZERO = Decimal(0)


def double_entry(ctx: LawContext) -> None:
	ops, classes = ctx.draw(strategies.operations())
	for op in ops:
		ctx.world.apply(op)
	for cls in sorted(classes & _REQUIRED_CLASSES):
		ctx.cover(cls)

	debits: dict[str, Decimal] = defaultdict(Decimal)
	credits: dict[str, Decimal] = defaultdict(Decimal)
	for entry in ctx.world.gl_entries():
		if not entry.is_cancelled:
			debits[entry.voucher_ref] += entry.debit
			credits[entry.voucher_ref] += entry.credit
	for ref in sorted(debits):
		ctx.check_equal(debits[ref], credits[ref], f"voucher {ref} debits must equal credits")
	ctx.check_equal(sum(debits.values(), _ZERO), sum(credits.values(), _ZERO), "ledger debits must equal credits")


def register(registry: Registry) -> None:
	registry.law(
		"erpnext.double_entry",
		LawKind.INVARIANT,
		required_classes=_REQUIRED_CLASSES,
		world="erpnext.model",
		description="active GL debits equal credits per voucher and across the ledger",
	)(double_entry)
