import json
import shutil
import subprocess
import sys
import unittest
from pathlib import Path


ROOT = Path(__file__).resolve().parent
sys.path.insert(0, str(ROOT))
import evaluate_seasonal


class SeasonalSteadyPlanNodeTests(unittest.TestCase):
    def context(self):
        distribution = ["Dist Hub 1", "Dist Hub 2"]
        retail = ["Shop 1", "Shop 2", "Shop 3", "Shop 4"]
        warehouses = [{"name": name, "role": "distribution"} for name in distribution] + [
            {"name": name, "role": "retail"} for name in retail
        ]
        items = [{"item_code": f"ITEM-{i:04d}", "item_name": f"Item {i}", "uom": "Nos", "rate": 20 + i} for i in range(1, 221)]
        in_stock = {}
        for name in distribution:
            in_stock[name.lower()] = {"warehouse": name, "items": [{"item_code": item["item_code"], "qty": 10000, "uom": "Nos"} for item in items[:200]]}
        for name in retail:
            in_stock[name.lower()] = {"warehouse": name, "items": [{"item_code": item["item_code"], "qty": 10000, "uom": "Nos"} for item in items[:50]]}
        return {
            "raw": {"seed_id": "offline-test"},
            "items": items,
            "warehouses": warehouses,
            "inStock": in_stock,
            "suppliers": ["Supplier 1"],
            "company": "Khitmee",
            "reportWindow": {"from_date": "2025-01-01", "to_date": "2025-12-31"},
            "defaultUom": "Nos",
            "defaultCustomer": "Walk-in Customer",
            "defaultPriceList": "Standard Selling",
            "defaultCurrency": "USD",
            "paymentMode": "Cash",
        }

    def test_steady_hour_exact_rate_and_basket_mix(self):
        node = shutil.which("node") or shutil.which("node.exe")
        if not node:
            self.skipTest("node is unavailable")
        module = (ROOT / "lib/seasonal_plan.js").as_uri()
        script = f"""
import {{ buildSeasonalPlan, publicPlanConfig }} from {json.dumps(module)};
const context = {json.dumps(self.context())};
function schedule(target, regular) {{
  const env = {{SEASONAL_PROFILE:'acceptance', SEASONAL_BASELINE_ONLY:'1', PERF_USER:'cashier@test.invalid',
    PERF_PASSWORD:'fixture', REPORT_TO_DATE:'2025-12-31', EXPORT_FROM_DATE:'2025-01-01',
    SEASONAL_STEADY_TARGET_RATE:String(target), SEASONAL_REGULAR_VOUCHERS_PER_MINUTE:String(regular)}};
  for (const role of ['WAREHOUSE', 'MONTHLY', 'DETAIL', 'EXPORT']) {{
    env['SEASONAL_MANAGER_' + role + '_USER'] = role.toLowerCase() + '@test.invalid';
    env['SEASONAL_MANAGER_' + role + '_PASSWORD'] = 'fixture';
  }}
  return publicPlanConfig(buildSeasonalPlan(env, context));
}}
let wrongRateRejected = false;
try {{ schedule(125, 125); }} catch (_) {{ wrongRateRejected = true; }}
console.log(JSON.stringify([schedule(100, 88), schedule(125, 110), wrongRateRejected]));
"""
        result = subprocess.run([node, "--input-type=module", "-"], input=script, text=True, capture_output=True, check=False)
        self.assertEqual(result.returncode, 0, result.stderr)
        baseline_config, margin_config, wrong_rate_rejected = json.loads(result.stdout)
        for config in (baseline_config, margin_config):
            self.assertEqual(config["background_sale_min_lines"], 0)
            self.assertIs(config["preauthenticated_actors"], False)
            self.assertIs(config["manager_target_override"], False)
            self.assertEqual(len(config["phases"]), 1)
            phase = config["phases"][0]
            self.assertEqual(phase["duration_seconds"], 3600)
            match = evaluate_seasonal.match_integer_arrival_schedule({"config": config, "events": []}, phase)
            self.assertEqual(match["config_failures"], [])
            self.assertEqual(match["total_range"], (config["steady_target_rate"] * 60,) * 2)
        baseline = baseline_config["phases"][0]["steady_schedule"]
        margin = margin_config["phases"][0]["steady_schedule"]
        self.assertTrue(wrong_rate_rejected)
        self.assertEqual((baseline["total"], baseline["regularIterations"], baseline["contentionIterations"]), (6000, 5280, 60))
        self.assertEqual((margin["total"], margin["regularIterations"], margin["contentionIterations"]), (7500, 6600, 75))
        self.assertEqual([baseline["counts"][key] for key in ("sale_small", "sale_medium", "sale_large")], [3600, 960, 240])
        self.assertEqual([margin["counts"][key] for key in ("sale_small", "sale_medium", "sale_large")], [4500, 1200, 300])

    def test_steady_plan_rejects_shared_sessions_and_alternate_manager_target(self):
        node = shutil.which("node") or shutil.which("node.exe")
        if not node:
            self.skipTest("node is unavailable")
        module = (ROOT / "lib/seasonal_plan.js").as_uri()
        script = f"""
import {{ seasonalSettings }} from {json.dumps(module)};
const diagnostics = {{
  SEASONAL_PREAUTHENTICATE_ACTORS: '1',
  SEASONAL_MANAGER_TARGET_URL: 'https://manager.example.invalid',
}};
const diagnosticSettings = seasonalSettings(diagnostics);
const rejected = [];
for (const [key, value] of Object.entries(diagnostics)) {{
  try {{
    seasonalSettings({{SEASONAL_STEADY_TARGET_RATE: '100', [key]: value}});
  }} catch (error) {{
    rejected.push(error.message);
  }}
}}
console.log(JSON.stringify([diagnosticSettings.preauthenticateActors, diagnosticSettings.managerTargetUrl, rejected]));
"""
        result = subprocess.run([node, "--input-type=module", "-"], input=script, text=True, capture_output=True, check=False)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(json.loads(result.stdout), [True, "https://manager.example.invalid", [
            "Steady qualification requires an independent session for each active client",
            "Steady qualification requires managers to use the same benchmark target as cashiers",
        ]])

    def test_explicit_seed_matches_workload_across_run_ids(self):
        node = shutil.which("node") or shutil.which("node.exe")
        if not node:
            self.skipTest("node is unavailable")
        module = (ROOT / "lib/seasonal_plan.js").as_uri()
        runtime = (ROOT / "lib/seasonal_runtime.js").read_text(encoding="utf-8")
        functions = []
        for declaration in (
            "export function buildSeasonalWorkPayload(",
            "export async function performContentionBurst(",
            "export function performSeasonalSearch(",
        ):
            start = runtime.index(declaration)
            end = runtime.index("\n}\n", start) + 2
            functions.append(runtime[start:end])
        script = f"""
import {{ buildSeasonalPlan, publicPlanConfig, basketHash, deterministicLines, stableHash32,
          contentionSaleSequence, contentionTransferSequence, makeClientVoucherId }} from {json.dumps(module)};
const manifestContext = {json.dumps(self.context())};
""" + "\n".join(functions) + """
const choose = (values, index) => values[index % values.length];
const isBackgroundSaleWork = () => false;
const endpointFor = (type) => type;
const tagCashierActor = (built) => built;
const emitVoucherStart = () => {};
const sleepForSimulatedRtt = () => {};
const responseDurationMs = () => 0;
const resolveVoucherAttempts = () => {};
const logSeasonalEvent = () => {};
const managerTags = () => ({});
const searchDuration = {add() {}}, searchServerDuration = searchDuration;
const messageBody = () => ({items: [{}]});
const responseOk = () => true;
const postMethodRequest = (_, url, body) => ({method: 'POST', url, body});
const burstPayloads = [], searchQueries = [];
const http = {asyncRequest: async (_, _url, body) => {
  burstPayloads.push(body);
  return {status: 200};
}};
const getMethod = (_, query) => searchQueries.push(query);

async function simulate(runId, seed) {
  const plan = buildSeasonalPlan({ RUN_ID: runId, SEASONAL_SEED: seed,
    SEASONAL_PROFILE: 'smoke', SEASONAL_ENABLE_MANAGERS: '0',
    PERF_USER: 'cashier@test.invalid', PERF_PASSWORD: 'fixture' }, manifestContext);
  const segment = plan.segments[0];
  const sale = buildSeasonalWorkPayload(plan, segment.template.find(entry => entry.mixKey === 'sale_small'));
  burstPayloads.length = 0;
  searchQueries.length = 0;
  await performContentionBurst({}, plan, {minute: 1, sequence: 0, segment: segment.name});
  for (let index = 0; index < 6; index++) performSeasonalSearch({}, plan, segment, index);
  const config = publicPlanConfig(plan);
  return {
    schedule: config.phases,
    workloadSeed: config.workload_seed,
    baskets: [sale.lines, ...burstPayloads.map(body => body.items)],
    searchQueries: [...searchQueries],
    clientIds: [sale.clientVoucherId, ...burstPayloads.map(body => body.client_voucher_id)],
  };
}
console.log(JSON.stringify([
  await simulate('baseline-A', 'matched-pair-1'), await simulate('candidate-B', 'matched-pair-1'),
  await simulate('candidate-B', 'matched-pair-2'),
  await simulate('baseline-A', ''), await simulate('candidate-B', ''),
]));
"""
        result = subprocess.run([node, "--input-type=module", "-"], input=script, text=True, capture_output=True, check=False)
        self.assertEqual(result.returncode, 0, result.stderr)
        baseline, candidate, alternate, unseeded_a, unseeded_b = json.loads(result.stdout)
        for field in ("schedule", "baskets", "searchQueries"):
            self.assertEqual(baseline[field], candidate[field], field)
        self.assertEqual(baseline["workloadSeed"], "matched-pair-1")
        self.assertEqual(candidate["workloadSeed"], baseline["workloadSeed"])
        self.assertEqual(len(set(baseline["clientIds"])), 8)
        self.assertEqual(len(set(candidate["clientIds"])), 8)
        self.assertTrue(set(baseline["clientIds"]).isdisjoint(candidate["clientIds"]))
        self.assertNotEqual(candidate["baskets"], alternate["baskets"])
        self.assertNotEqual(candidate["searchQueries"], alternate["searchQueries"])
        self.assertEqual(unseeded_a["workloadSeed"], "baseline-A:offline-test")
        self.assertNotEqual(unseeded_a["baskets"], unseeded_b["baskets"])
        self.assertNotEqual(unseeded_a["searchQueries"], unseeded_b["searchQueries"])
