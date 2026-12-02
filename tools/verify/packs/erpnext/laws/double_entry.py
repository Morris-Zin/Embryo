"""Check double-entry balance for active vouchers and the entire ledger."""

from collections import defaultdict
from decimal import Decimal

from verify.kernel.context import LawContext
from verify.kernel.model import LawKind
from verify.kernel.registry import Registry
from verify.packs.erpnext import strategies
from verify.packs.erpnext.protocol import Cancel, Sale

_REQUIRED_CLASSES = frozenset({strategies.SALE, strategies.MULTI_LINE})
_ZERO = Decimal(0)


def double_entry(ctx: LawContext) -> None:
	ops, _ = ctx.draw(strategies.operations())
	active: dict[str, tuple[str, int]] = {}
	for op in ops:
		name = ctx.world.apply(op)
		if isinstance(op, Cancel):
			del active[op.ref]
		else:
			active[op.ref] = name, len(op.lines) if isinstance(op, Sale) else 0

	debits: dict[str, Decimal] = defaultdict(Decimal)
	credits: dict[str, Decimal] = defaultdict(Decimal)
	for entry in ctx.world.gl_entries():
		if not entry.is_cancelled:
			debits[entry.voucher_ref] += entry.debit
			credits[entry.voucher_ref] += entry.credit
	# A balanced projection can still have dropped every row for a submitted voucher.
	expected_refs = {name for name, _ in active.values()}
	ctx.check_equal(len(expected_refs), len(active), "active vouchers must have distinct document names")
	ctx.check_equal(set(debits), expected_refs, "active GL voucher references must match submitted vouchers")
	for ref in sorted(debits):
		ctx.check_equal(debits[ref], credits[ref], f"voucher {ref} debits must equal credits")
	ctx.check_equal(sum(debits.values(), _ZERO), sum(credits.values(), _ZERO), "ledger debits must equal credits")
	max_sale_lines = max((width for _, width in active.values()), default=0)
	if max_sale_lines > 0:
		ctx.cover(strategies.SALE)
	if max_sale_lines > 1:
		ctx.cover(strategies.MULTI_LINE)


def register(registry: Registry) -> None:
	registry.law(
		"erpnext.double_entry",
		LawKind.INVARIANT,
		required_classes=_REQUIRED_CLASSES,
		world="erpnext.model",
		version=2,
		description="active vouchers have GL rows and debits equal credits per voucher and across the ledger",
	)(double_entry)
