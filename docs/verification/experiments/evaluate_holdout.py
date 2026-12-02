"""Measure the frozen fault corpus from the current Git worktree."""

import argparse
import hashlib
import json
import runpy
import subprocess
from copy import deepcopy
from dataclasses import asdict, is_dataclass
from decimal import Decimal
from pathlib import Path
from unittest.mock import patch

EXPECTED_CORPUS = "1488eb580ed43c32d283effdf6841ed0ba22a5f02540e87be1d46c883e110333"
FINGERPRINT_LAW = "erpnext.idempotency_payload_completeness"
PROFIT_LAW = "erpnext.complete_query_differential"

corpus_path = Path(__file__).with_name("holdout_cases.py.txt")
if hashlib.sha256(corpus_path.read_bytes()).hexdigest() != EXPECTED_CORPUS:
    raise ValueError("held-out corpus changed")
corpus = runpy.run_path(str(corpus_path))
PROFIT_FAULTS = corpus["PROFIT_FAULTS"]
SALE_FAULTS = corpus["SALE_FAULTS"]
altered_fingerprint = corpus["altered_fingerprint"]
profit_world_operations = corpus["profit_world_operations"]
projected_profit_rows = corpus["projected_profit_rows"]


def evidence(value):
    if is_dataclass(value):
        return asdict(value)
    if isinstance(value, (Decimal, Path)):
        return str(value)
    if isinstance(value, (set, frozenset)):
        return sorted(value)
    raise TypeError(f"unsupported result type: {type(value)}")


def law_outcomes(ids=()):
    from verify.kernel.fixtures import load_fixtures
    from verify.kernel.model import Tier
    from verify.kernel.registry import Registry
    from verify.kernel.runner import run_law

    registry = Registry()
    registry.load_pack("verify.packs.erpnext")
    names = tuple(ids) or tuple(registry.freeze(Tier.EDIT))
    fixtures = load_fixtures(Path("tools/verify/fixtures"), decode_types=False)
    rows = {}
    for name in names:
        law = registry.get(name)
        row = run_law(law, registry.world(law.world), tier=Tier.EDIT, seed=0, fixtures=fixtures)
        rows[name] = {
            "outcome": row.outcome.value,
            "examples": row.examples,
            "covered": sorted(row.covered_classes),
            "detail": row.detail,
            "counterexample": row.counterexample,
        }
    return rows


def fingerprint_experiment(campaign):
    from khitmee_ops.api import payloads

    clean = payloads.sale_fingerprint
    evaluate = None
    if campaign:
        from verify.campaigns.sale_fingerprint import evaluate

    control = law_outcomes((FINGERPRINT_LAW,))
    assert control[FINGERPRINT_LAW]["outcome"] == "pass", control
    results = {"control": control, "faults": {}}
    if evaluate is not None:
        outcome = evaluate(clean)
        assert outcome.passed, outcome
        results["campaign_control"] = evidence(outcome)
    for fault in SALE_FAULTS:
        mutant = altered_fingerprint(clean, fault)
        a, b = fault.first, fault.second
        clean_first, clean_second = clean(**deepcopy(a)), clean(**deepcopy(b))
        bad_first, bad_second = mutant(**deepcopy(a)), mutant(**deepcopy(b))
        assert clean_first != clean_second and bad_first == bad_second, fault.name
        with patch.object(payloads, "sale_fingerprint", mutant):
            row = law_outcomes((FINGERPRINT_LAW,))
        witness = {"inputs": (a, b), "clean_distinct": True, "mutant_distinct": False, "rationale": fault.rationale}
        results["faults"][fault.name] = {"witness": witness, "existing_law": row}
        if evaluate is not None:
            results["faults"][fault.name]["campaign"] = evidence(evaluate(mutant))
    return results


def profit_witness(fault):
    from verify.packs.erpnext.protocol import ProfitFilters
    from verify.packs.erpnext.world_model import ModelWorld

    world = ModelWorld()
    for operation in profit_world_operations(fault.name):
        world.apply(operation)
    filters = ProfitFilters(company=world.company, from_date="2026-06-05", to_date="2026-06-05", group_by="Warehouse")
    actual = world.profit_query(filters)
    oracle = world.oracle_profit(filters)
    return projected_profit_rows(fault, actual), actual == oracle


def profit_experiment(reference_law, all_laws):
    from verify.packs.erpnext.world_model import ModelWorld

    names = () if all_laws else (PROFIT_LAW,) + ((reference_law,) if reference_law else ())
    control = law_outcomes(names)
    assert all(row["outcome"] == "pass" for row in control.values()), control
    results = {"control": control, "faults": {}}
    original = ModelWorld._format_groups
    for fault in PROFIT_FAULTS:
        def format_with_fault(self, groups, filters):
            return fault.transform(original(self, groups, filters))

        expected = tuple((name, tuple(Decimal(amount) for amount in cells)) for name, cells in fault.expected)
        clean, clean_agrees = profit_witness(fault)
        assert clean == expected and clean_agrees, (fault.name, clean, expected)
        with patch.object(ModelWorld, "_format_groups", format_with_fault):
            mutant, mutant_agrees = profit_witness(fault)
            assert mutant != expected and mutant_agrees, (fault.name, mutant, expected)
            row = law_outcomes(names)
        witness = {"expected": expected, "clean": clean, "mutant": mutant, "mutant_agrees_with_oracle": True, "rationale": fault.rationale}
        results["faults"][fault.name] = {"witness": witness, "laws": row}
    return results


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("subject", choices=("fingerprint", "profit"))
    parser.add_argument("--campaign", action="store_true")
    parser.add_argument("--reference-law")
    parser.add_argument("--all-laws", action="store_true")
    args = parser.parse_args()
    data = {
        "subject": args.subject,
        "commit": subprocess.check_output(["git", "rev-parse", "HEAD"], text=True).strip(),
        "corpus_sha256": EXPECTED_CORPUS,
        "tier": "edit",
        "seed": 0,
    }
    if args.subject == "fingerprint":
        data.update(fingerprint_experiment(args.campaign))
    else:
        data.update(profit_experiment(args.reference_law, args.all_laws))
    print(json.dumps(data, indent=2, sort_keys=True, default=evidence))


if __name__ == "__main__":
    main()
