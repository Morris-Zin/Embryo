import hashlib
import json
import time
from pathlib import Path


def sha(path):
    return hashlib.sha256(Path(path).read_bytes()).hexdigest()


def rf(value, digits=3):
    return None if value is None else round(float(value), digits)


cost = json.load(open("tmp-wave2/cost-measurement.json"))
freq = json.load(open("tmp-wave2/probe-frequency.json"))
controlled = json.load(open("tmp-wave2/probe-controlled.json"))
combined = json.load(open("docs/verification/edge-swe21-combined.json"))

cost_groups = {}
for lc, group in cost["groups_by_line_count"].items():
    oracle = group["oracle_ms_median"]
    total = group["estimated_fallback_total_ms"]
    native = group["native_ms_median"]
    cost_groups[lc] = {
        "samples_per_arm": group["n"],
        "arm_order_cycle": "guard/native/oracle rotated through four permutations",
        "guard_fallback_reason": group["guard_fallback_reasons"],
        "guard_prework_ms": {
            "median": rf(group["guard_ms_median"]),
            "min": rf(group["guard_ms_min"]),
            "p75": rf(group["guard_ms_p75"]),
            "max": rf(group["guard_ms_max"]),
        },
        "forced_native_internal_ms": {
            "median": rf(native),
            "min": rf(group["native_ms_min"]),
            "p75": rf(group["native_ms_p75"]),
            "max": rf(group["native_ms_max"]),
        },
        "oracle_submit_ms": {
            "median": rf(oracle),
            "min": rf(group["oracle_ms_min"]),
            "p75": rf(group["oracle_ms_p75"]),
            "max": rf(group["oracle_ms_max"]),
        },
        "oracle_sql_count_median": group["oracle_sql_count_median"],
        "oracle_sql_time_ms": {
            "median": rf(group["oracle_sql_time_ms_median"]),
            "share_of_oracle": rf(group["oracle_sql_time_ms_median"] / oracle, 4),
        },
        "oracle_python_and_non_sql_ms": {
            "median": rf(group["oracle_python_plus_ms_median"]),
            "share_of_oracle": rf(group["oracle_python_plus_ms_median"] / oracle, 4),
        },
        "proxy_transport_ms": {
            "median": rf(group["proxy_overhead_ms_median"]),
            "min": rf(group["proxy_overhead_ms_min"]),
            "max": rf(group["proxy_overhead_ms_max"]),
            "samples": group["proxy_n"],
            "statuses": group["proxy_statuses"],
        },
        "estimated_fallback_total_ms": rf(total),
        "fallback_share": {
            "oracle_submit": rf(group["estimated_fallback_oracle_share"], 4),
            "edge_guard_prework": rf(group["estimated_fallback_guard_share"], 4),
            "proxy_transport": rf(group["proxy_overhead_ms_median"] / total, 4),
        },
        "native_to_estimated_fallback": {
            "speedup_factor_using_internal_native": rf(total / native, 2),
            "latency_reduction_fraction_using_internal_native": rf((total - native) / total, 4),
        },
    }

frequency = {}
for lc in ("3", "20", "50"):
    rows = [case for case in freq["cases"] if case["line_count"] == int(lc)]
    seeds = sorted(set(case["seed"] for case in rows))
    invariant = 0
    present = 0
    for seed in seeds:
        values = [bool(case["adjustment_present"]) for case in rows if case["seed"] == seed]
        invariant += len(set(values)) == 1
        present += values[0]
    frequency[lc] = {
        "independent_baskets": len(seeds),
        "repeats_per_basket": 4,
        "rollback_postings": len(rows),
        "presence_invariant_baskets": invariant,
        "adjustment_present_independent_baskets": present,
        "adjustment_frequency": rf(present / len(seeds), 4),
        "against_counts_over_adjusted_postings": freq["groups_by_line_count"][lc]["against_counts"],
        "first_leg_min_hash_name_first_count": freq["groups_by_line_count"][lc]["first_leg_min_hash_name_first_count"],
        "first_leg_max_hash_name_first_count": freq["groups_by_line_count"][lc]["first_leg_max_hash_name_first_count"],
        "oracle_submit_ms_median_during_frequency_probe": rf(freq["groups_by_line_count"][lc]["submit_ms_median"]),
    }

native50 = cost_groups["50"]["forced_native_internal_ms"]["median"]
total50 = cost_groups["50"]["estimated_fallback_total_ms"]
weighted50 = 0.3 * native50 + 0.7 * total50
explain = next(case.get("explain") for case in freq["cases"] if case.get("explain"))

receipt = {
    "schema": "edge-wave2-large-transfer-native-bottleneck-v1",
    "generated_at_utc": time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime()),
    "objective": {
        "slug": "large-transfer-native",
        "metric": "direct Material Transfer submit_transfer latency in milliseconds; secondary attribution is adjustment fallback frequency under the seasonal transfer mix",
        "measurement_workload": {
            "fixture": "khitmee-perf bench-loadtest.localhost year fixture; Dist Hub 1 - KMD to Shop 2 - KMD; direct transfer mode; concurrency 1; rollback-only posting arms",
            "line_counts_and_seeds": {"20": {"seed": 43}, "50": {"seed": 44}, "200": {"seed": 42}},
            "samples_per_arm": 8,
            "warmups_per_arm": 2,
            "seasonal_context": "perf-suite/k6 seasonal regular transfer mix is 50 lines at 9 arrivals/minute, distribution warehouse source to retail warehouse target; all six seasonal source/target warehouse stock accounts are distinct",
        },
        "why_this_metric": "The objective is the large-transfer native fallback. The measurable user-visible cost is the latency of transfers that would otherwise be native but are delegated to ERPNext.",
    },
    "environment": {
        "repo_baseline_commit": "eaca07fc",
        "analysis_head_when_written": "a2f7514968026886d25ebf233e682e3a72b7bf76",
        "guard_binary": {
            "source_commit": "eaca07fc",
            "sha256": "72f6cb2a29c2f7bd2318e8d5ad3ea789c06b74dae02c8cab48f933d895d57efa",
            "db_pool_max": 2,
        },
        "forced_native_measurement_binary": {
            "sha256": "8903e9836d8a91ae837bee567d59628e49b0822c1e4a3d1a9c144bffcb9371e3",
            "db_pool_max": 2,
            "patch": "measurement-only copy of eaca07fc with the TransferAdjustmentAccountOrder fallback block removed from build_native_transfer_gl; never deployed as a candidate",
        },
        "erpnext_image": "frappe/erpnext:v16.60.0",
        "erpnext_image_digest": "sha256:3847babae025dae001e638b7fc5503c944fd968216b3074e60edfcc240fb2db6",
        "oracle_source_sha256": {
            "erpnext/stock/doctype/stock_entry/stock_entry.py": "b4a17d5de39f132aa80a010e92803559b2c4780e1a98731f37faa59320353790",
            "erpnext/controllers/stock_controller.py": "d8e64c1c874882e5afaba355fabb5e7797431aa296b825d3c7d041abba074cad",
            "erpnext/accounts/general_ledger.py": "30c5f86e6cb230c7a486cac8939445a15e0fc1803989150dc0e219f7398a6482",
            "erpnext/stock/doctype/stock_ledger_entry/stock_ledger_entry.py": "bf965a24cdf9ac4b138881d063b71ca640d7888cff77963e9c505914cb9b6c12",
            "frappe/__init__.py": "f09cef5a00126f52f074664d0672aa6ab8c36620f0de169bc04b1fd4a88223f2",
        },
        "warehouse_accounts": {
            "Dist Hub 1 - KMD": "Stock - Dist Hub 1 - KMD",
            "Shop 2 - KMD": "Stock - Shop 2 - KMD",
            "company_stock_adjustment_account": "Stock Adjustment - KMD",
        },
    },
    "methodology_and_confounds": {
        "rollback_only": "Every oracle and Edge posting arm rolled back. Persisted table count deltas were zero in each probe and in the cost measurement.",
        "interleaving": "Guard, forced-native, and direct-oracle arms rotated through four order permutations; each line count used two warmups per arm and eight measured iterations.",
        "guard_ms": "The guarded fallback is detected before series allocation or write batch execution, so the internal rollback endpoint has no snapshot readback for this arm. This is close to Edge pre-fallback work, plus HTTP handling.",
        "forced_native_internal_ms": "The internal parity endpoint includes the write batch, transaction-local table snapshot readback, JSON serialization, and rollback rather than a production commit. It is not a clean production-native latency number. Wave-1 independent 200-line internal measurements were 125-141 ms, same order as this run's 78.7 ms, while the oracle fallback is 4.28 s; the material conclusion is insensitive to this confound.",
        "oracle_ms": "Direct in-process Frappe document submit timing excludes Frappe HTTP authentication, request parsing, and response serialization, so the production fallback posting component is at least this large.",
        "proxy_transport_ms": "Measured with same-size POSTs to frappe.ping direct-backend versus through the guard Edge. This isolates Edge forwarding overhead only; it does not include oracle posting work. One direct-backend probe spike produced a negative minimum difference at 20 lines; medians are the reported estimator.",
        "estimated_fallback_total_ms": "guard prework + direct oracle submit + Edge proxy transport. It deliberately excludes unmeasured Frappe HTTP overhead and is therefore conservative for total fallback cost.",
    },
    "cost_attribution": cost_groups,
    "adjustment_frequency": {
        "probe_design": "Ten independent semantic baskets (seeds 42-51) per line count, each independently posted four times in rollback mode. Presence/absence was invariant across all four repeats for every basket; repetitions are useful for against randomness but are not independent basket-frequency samples.",
        "by_line_count": frequency,
        "200_line_prior_evidence": combined["transfer_adjustment"]["observations"],
        "seasonal_projection": {
            "regular_transfer_line_count": 50,
            "regular_transfer_arrivals_per_minute": 9,
            "measured_50_line_adjustment_frequency": frequency["50"]["adjustment_frequency"],
            "expected_adjustment_fallbacks_per_minute": rf(9 * frequency["50"]["adjustment_frequency"], 2),
            "weighted_50_line_average_ms_estimate": rf(weighted50, 2),
            "weighted_average_formula": "0.3 * forced_native_internal_ms + 0.7 * estimated_fallback_total_ms using the measured 70% frequency; native timing is parity-internal and the exact implementation is not authorized",
        },
    },
    "root_cause": {
        "conclusion": "No deterministic voucher-semantic input observable by Edge decides the stock-adjustment GL against value in pinned ERPNext. The value is causally controlled by the relative lexical order of random SLE primary-key hash names selected through an unordered SQL read.",
        "mechanism": [
            "StockLedgerEntry.autoname calls frappe.generate_hash(txt='', length=10); pinned Frappe generate_hash returns secrets.token_hex(...), so the names are generated randomness rather than a deterministic function of voucher inputs.",
            "Stock Entry submits all source legs and then all target legs, but each leg receives an independent random hash name.",
            "StockController.get_stock_ledger_details selects SLE rows by voucher_type, voucher_no, and is_cancelled with no ORDER BY.",
            "MariaDB EXPLAIN uses voucher_no_voucher_type_index (type ref). InnoDB secondary-index rows carry the primary key, so within one voucher/detail the observed order follows random name order in this installation; SQL does not guarantee it.",
            "StockController.get_gl_entries iterates that unordered sle_list. Each leg emits a warehouse-account row and a stock-adjustment counterpart row whose against is that leg warehouse account.",
            "general_ledger.merge_similar_entries uses a merge key containing account/cost_center/voucher_detail_no/voucher_no/etc but not against. The first stock-adjustment row encountered survives and later rows only accumulate amounts.",
        ],
        "evidence": {
            "randomized_probe": {
                "postings": 120,
                "first_leg_min_hash_name_first": "120/120",
                "first_leg_max_hash_name_first": "0/120",
                "against_equals_first_unordered_leg_account": "88/88 adjusted postings",
                "presence_invariant_for_repeated_semantic_payloads": "30/30 basket and line-count combinations",
                "raw_json": "docs/verification/raw/edge-wave2-large-transfer-native-probe-frequency.json",
                "raw_sha256": sha("docs/verification/raw/edge-wave2-large-transfer-native-probe-frequency.json"),
            },
            "controlled_name_probe": {
                "method": "monkeypatch only StockLedgerEntry.autoname inside the rollback-only Python measurement process; assign the first source/target pair controlled low/high hash names, post, inspect, roll back",
                "controlled_adjusted_postings": controlled["controlled_pair_count"],
                "min_hash_first_count": controlled["min_hash_first_count"],
                "against_matches_controlled_order_count": controlled["against_matches_controlled_order_count"],
                "result": "8/8: lower source hash produced source-account against; lower target hash produced target-account against",
                "raw_json": "docs/verification/raw/edge-wave2-large-transfer-native-probe-controlled.json",
                "raw_sha256": sha("docs/verification/raw/edge-wave2-large-transfer-native-probe-controlled.json"),
            },
            "mariadb_explain": explain,
        },
    },
    "materiality_decision": {
        "bottleneck_is_material": True,
        "evidence": "Fallback is frequent (70% at the seasonal 50-line shape; 100/100 prior independent 200-line seeds) and estimated fallback latency is 39.5x-54.8x the forced-native internal measurement.",
        "implementable_under_exact_parity": False,
        "reason": "The exact GL parity contract includes against, but ERPNext does not determine that field from voucher-semantic inputs. Edge cannot reproduce an independent ERPNext posting's secrets.token_hex hash ordering. Selecting either value silently would be a parity-contract change, not an implementation of ERPNext behavior.",
        "narrowing_review": "No narrower input-only guard is available. Existing behavior already allows native posting when no stock-adjustment row survives and when both warehouse stock accounts are identical; every surviving adjustment row between distinct accounts has two possible oracle counterparts.",
        "early_fallback_optimization_projection": {
            "possible_latency_saving_fraction_of_fallback_total": {
                "20_lines": cost_groups["20"]["fallback_share"]["edge_guard_prework"],
                "50_lines": cost_groups["50"]["fallback_share"]["edge_guard_prework"],
                "200_lines": cost_groups["200"]["fallback_share"]["edge_guard_prework"],
            },
            "threshold_result": "0.70%-1.11%, below the 10% objective-improvement threshold; not implemented",
        },
        "decision": "Stop implementation; keep the existing guard unchanged; deliver Proposed ADR 0018 and this evidence. No comparator or tolerance was changed.",
    },
    "commands": {
        "docker_probe_prefix": "flock /tmp/khitmee-wave2-heavy.lock docker run --rm -i --network khitmee-perf_default --volumes-from khitmee-perf-backend-1 -v <repo>/tools:/opt/khitmee-tools:ro -v <repo>/tmp-wave2:/opt/khitmee-out:rw -w /home/frappe/frappe-bench/sites -e PYTHONDONTWRITEBYTECODE=1 -e PYTHONPATH=/home/frappe/frappe-bench/apps/khitmee_ops:/opt/khitmee-tools --entrypoint /home/frappe/frappe-bench/env/bin/python frappe/erpnext:v16.60.0",
        "frequency_probe": "<docker_probe_prefix> /opt/khitmee-tools/probe_transfer_adjustment.py --seeds 42-51 --line-counts 3,20,50 --repeats 4 --json-out /opt/khitmee-out/probe-frequency.json",
        "controlled_probe": "<docker_probe_prefix> /opt/khitmee-tools/probe_transfer_adjustment_controlled.py --seed 43 --line-count 3 --iterations 4 --json-out /opt/khitmee-out/probe-controlled.json",
        "cost_measurement": "flock /tmp/khitmee-wave2-heavy.lock tmp-wave2/run-cost-measurement.sh; inner command: /opt/khitmee-tools/measure_transfer_fallback.py --seeds 43 44 42 --line-counts 20 50 200 --iterations 8 --warmups 2 --proxy-iterations 8 --json-out /opt/khitmee-out/cost-measurement.json",
    },
    "raw_artifacts": {
        "cost_measurement": {
            "path": "docs/verification/raw/edge-wave2-large-transfer-native-cost-measurement.json",
            "sha256": sha("docs/verification/raw/edge-wave2-large-transfer-native-cost-measurement.json"),
        },
        "frequency_probe": {
            "path": "docs/verification/raw/edge-wave2-large-transfer-native-probe-frequency.json",
            "sha256": sha("docs/verification/raw/edge-wave2-large-transfer-native-probe-frequency.json"),
        },
        "controlled_probe": {
            "path": "docs/verification/raw/edge-wave2-large-transfer-native-probe-controlled.json",
            "sha256": sha("docs/verification/raw/edge-wave2-large-transfer-native-probe-controlled.json"),
        },
        "tools": {
            "tools/probe_transfer_adjustment.py": sha("tools/probe_transfer_adjustment.py"),
            "tools/probe_transfer_adjustment_controlled.py": sha("tools/probe_transfer_adjustment_controlled.py"),
            "tools/measure_transfer_fallback.py": sha("tools/measure_transfer_fallback.py"),
        },
    },
    "persisted_writes": {
        "frequency_probe": freq["persisted_writes"],
        "controlled_probe": controlled["persisted_writes"],
        "cost_measurement": cost["persisted_writes"],
        "table_count_deltas": {
            "frequency_probe": freq["persisted_table_count_delta"],
            "controlled_probe": controlled["persisted_table_count_delta"],
            "cost_measurement": cost["persisted_table_count_delta"],
        },
    },
    "external_context": {
        "wave2_red_team": "W2-6 ranked this bottleneck material (#4), with 100/100 200-line seeds falling back.",
        "wave2_throughput_context": "W2-5 reported transfer p95 around 2.8-2.9 s at 85 vouchers/min on the 2 vCPU / 2 GiB stack, mostly InnoDB Item row-lock waits behind Python writers. That context supports the cost of keeping Python fallback traffic but is not part of this receipt's concurrency-1 medians.",
    },
}

out = Path("docs/verification/edge-wave2-large-transfer-native-bottleneck.json")
out.write_text(json.dumps(receipt, indent=2, sort_keys=True) + "\n")
print(out, "bytes", out.stat().st_size)
print(json.dumps(receipt["materiality_decision"], indent=2))
