"""Frozen independent semantic witnesses for the two offline subjects."""

from __future__ import annotations

from copy import deepcopy
from dataclasses import dataclass
from datetime import datetime
from decimal import Decimal
from typing import Callable


BASELINE = "11257ca"


@dataclass(frozen=True)
class SaleFault:
    name: str
    rationale: str
    transform: Callable[[dict], dict]
    first: dict
    second: dict


def line(code, qty, rate):
    return {"item_code": code, "uom": "Nos", "qty": qty, "rate": rate}


def sale_payload(*items):
    return {
        "customer": "Holdout Customer",
        "warehouse": "Holdout Shop",
        "price_list": "Holdout Retail",
        "payment_mode": "Card",
        "override_rate": True,
        "items": list(items),
    }


def deduplicate_adjacent(parts):
    items = []
    for row in parts["items"]:
        if not items or row != items[-1]:
            items.append(row)
    return {**parts, "items": items}


def replace_missing_rate_in_mixed_basket(parts):
    items = parts["items"]
    if any(item.get("rate") is not None for item in items):
        items = [{**item, "rate": 0 if item.get("rate") is None else item["rate"]} for item in items]
    return {**parts, "items": items}


def round_rates_to_cents(parts):
    return {**parts, "items": [
        {**item, "rate": round(float(item["rate"]), 2)} if item.get("rate") is not None else item
        for item in parts["items"]
    ]}


def dissociate_override_rates(parts):
    items = parts["items"]
    if parts["override_rate"] and all(item.get("rate") is not None for item in items):
        rates = sorted((item["rate"] for item in items), key=float)
        items = [{**item, "rate": rate} for item, rate in zip(items, rates, strict=True)]
    return {**parts, "items": items}


SALE_FAULTS = (
    SaleFault(
        "adjacent_identical_rows_collapsed",
        "Two equal rows carry twice the quantity; normalizing a payload cannot remove one.",
        deduplicate_adjacent,
        sale_payload(line("A", 2, 10), line("A", 2, 10)),
        sale_payload(line("A", 2, 10)),
    ),
    SaleFault(
        "mixed_none_rates_coerced_to_zero",
        "An omitted rate leaves pricing unresolved; an explicit zero is a different authorized instruction.",
        replace_missing_rate_in_mixed_basket,
        sale_payload(line("A", 1, None), line("B", 3, 7)),
        sale_payload(line("A", 1, 0), line("B", 3, 7)),
    ),
    SaleFault(
        "fractional_override_rates_rounded_to_cents",
        "Rates at distinct supported three-place precision can change the posted invoice.",
        round_rates_to_cents,
        sale_payload(line("A", 2, "10.123")),
        sale_payload(line("A", 2, "10.124")),
    ),
    SaleFault(
        "override_rates_sorted_independently_of_lines",
        "The same rate multiset bound to quantities one and three produces different sales (52 versus 44).",
        dissociate_override_rates,
        sale_payload(line("A", 1, 10), line("A", 3, 14)),
        sale_payload(line("A", 1, 14), line("A", 3, 10)),
    ),
)


@dataclass(frozen=True)
class ProfitFault:
    name: str
    rationale: str
    transform: Callable[[tuple[dict, ...]], tuple[dict, ...]]
    expected: tuple[tuple[str, tuple[str, ...]], ...]


def swap_warehouse_costs(rows):
    if len(rows) != 3 or "warehouse" not in rows[0]:
        return rows
    first, second, total = rows
    changed = []
    for row, other in ((first, second), (second, first)):
        cost = other["buying_amount"]
        profit = row["selling_amount"] - cost
        changed.append({**row, "buying_amount": cost, "gross_profit": profit})
    return (*changed, total)


def average_group_percentages(rows):
    if len(rows) < 3 or "warehouse" not in rows[0]:
        return rows
    *groups, total = rows
    average = sum(row["gross_profit_%"] for row in groups) / len(groups)
    return (*groups, {**total, "gross_profit_%": average})


def omit_break_even_group(rows):
    if not rows or "warehouse" not in rows[0]:
        return rows
    return tuple(row for row in rows if row["warehouse"] == "Total" or row["gross_profit"] != 0)


def show_losses_as_positive(rows):
    return tuple({**row, "gross_profit": abs(row["gross_profit"]), "gross_profit_%": abs(row["gross_profit_%"])} for row in rows)


def profit_world_operations(profit_fault_name):
    from verify.packs.erpnext.protocol import Receipt, Sale, SaleLine

    receipt_day = datetime(2026, 6, 4, 8)
    sale_day = datetime(2026, 6, 5, 9)
    values = {
        "warehouse_costs_swapped": (("SHOP-A", "2", "9", "3"), ("SHOP-B", "2", "9", "7")),
        "total_averages_group_percentages": (("SHOP-A", "2", "10", "4"), ("SHOP-B", "1", "5", "4")),
        "break_even_warehouse_omitted": (("SHOP-A", "2", "4", "4"), ("SHOP-B", "1", "8", "5")),
        "losses_rendered_as_profit": (("SHOP-A", "2", "2", "4"),),
    }[profit_fault_name]
    for index, (shop, qty, selling, cost) in enumerate(values):
        yield Receipt(f"R{index}", shop, receipt_day, "A", Decimal(10), Decimal(cost))
        yield Sale(f"S{index}", shop, sale_day, (SaleLine("A", Decimal(qty), Decimal(selling)),))


PROFIT_FAULTS = (
    ProfitFault(
        "warehouse_costs_swapped",
        "Two warehouses can have different costs for the same item; preserving global totals cannot repair misattribution.",
        swap_warehouse_costs,
        (("SHOP-A", ("2", "18", "6", "12")), ("SHOP-B", ("2", "18", "14", "4")), ("Total", ("4", "36", "20", "16"))),
    ),
    ProfitFault(
        "total_averages_group_percentages",
        "The total margin is 13/25 = 52%, whereas averaging 60% and 20% gives 40%.",
        average_group_percentages,
        (("Total", ("52",)),),
    ),
    ProfitFault(
        "break_even_warehouse_omitted",
        "A sale at cost belongs to a complete warehouse report despite its zero difference.",
        omit_break_even_group,
        (("SHOP-A", ("2", "8", "8", "0")), ("SHOP-B", ("1", "8", "5", "3")), ("Total", ("3", "16", "13", "3"))),
    ),
    ProfitFault(
        "losses_rendered_as_profit",
        "Two units sold at 2 with cost 4 lose 4; sorting or display must preserve the negative sign.",
        show_losses_as_positive,
        (("SHOP-A", ("2", "4", "8", "-4")), ("Total", ("2", "4", "8", "-4"))),
    ),
)


def projected_profit_rows(fault, rows):
    fields = ("qty", "selling_amount", "buying_amount", "gross_profit")
    if fault.name == "total_averages_group_percentages":
        fields = ("gross_profit_%",)
        rows = (row for row in rows if row["warehouse"] == "Total")
    return tuple((row["warehouse"], tuple(Decimal(row[field]) for field in fields)) for row in rows)


def altered_fingerprint(clean, fault):
    def fingerprint(**parts):
        return clean(**fault.transform(deepcopy(parts)))

    return fingerprint
