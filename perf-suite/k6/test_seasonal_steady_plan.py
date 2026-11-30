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
