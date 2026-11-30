import json
import re
import shutil
import subprocess
import unittest
from pathlib import Path


ROOT = Path(__file__).resolve().parent


class SeasonalContentionNodeTests(unittest.TestCase):
    def test_contention_posts_all_seven_and_measures_each_confirmation(self):
        node = shutil.which("node") or shutil.which("node.exe")
        if not node:
            self.skipTest("node is unavailable")
        runtime = (ROOT / "lib/seasonal_runtime.js").read_text(encoding="utf-8")
        functions = []
        for name in ("finishVoucher", "resolveVoucherAttempts", "performContentionBurst"):
            match = re.search(
                rf"^(?:export )?(?:async )?function {name}\(.*?^}}",
                runtime,
                re.MULTILINE | re.DOTALL,
            )
            self.assertIsNotNone(match, name)
            functions.append(match.group().removeprefix("export "))
        script = """
let now = 1000;
Date.now = () => now;
const requests = [];
const starts = [];
const events = [];
const metric = {add() {}};
const seasonalVoucherCompleted = metric, seasonalVoucherLinesCompleted = metric;
const seasonalVoucherRetried = metric, submitDuration = metric, submitServerDuration = metric;
const EXPECTED_DOCTYPES = {sale: 'Sales Invoice', transfer: 'Stock Entry'};
const manifestContext = {};
const deterministicLines = () => [{item_code: 'HOT'}];
const choose = (values) => values[0];
const contentionSaleSequence = (_, shop) => shop;
const contentionTransferSequence = () => 0;
const buildSeasonalWorkPayload = (_, work, options) => ({
  work, payload: options, clientVoucherId: work.type + work.sequence, lines: deterministicLines()
});
const tagCashierActor = (built) => built;
const emitVoucherStart = (built) => starts.push(built.clientVoucherId);
const logSeasonalEvent = (event) => events.push(event);
const endpointFor = (type) => type;
const postMethodRequest = (_, url) => ({method: 'POST', url});
const sleepForSimulatedRtt = () => {};
const metricTags = () => ({});
const isPurchaseVoucherType = () => false;
const isBackgroundSaleWork = () => false;
const validateVoucherResponse = (response) => ({ok: response.status === 200, voucherNo: response.id});
const retryableResponse = (_, response) => response.status === 500;
const sleep = () => {};
const responseDurationMs = (_, elapsed) => elapsed;
const sendVoucherAttempt = () => {
  const start = now;
  now += 300;
  return {response: response(6, 200, 'retry'), startedAtMs: start, serverDurationMs: 300};
};
function response(index, status, id = 'req-' + index) {
  return {status, id, request: {headers: {'X-K6-Request-Id': [id]}}};
}
const http = {asyncRequest(method, url) {
  return new Promise(resolve => requests.push({method, url, submitted: now, resolve}));
}};
""" + "\n".join(functions) + """
const plan = {
  settings: {maxRetries: 2, retryBackoffMs: 0},
  warehouses: {all: ['Dist', 'R1', 'R2', 'R3', 'R4', 'R5'], distribution: ['Dist'], retail: ['R1']},
};
const burst = performContentionBurst({}, plan, {minute: 0, sequence: 0, scheduledAtMs: 900});
if (requests.length !== 7 || starts.length !== 7) throw new Error('expected a seven-request burst');
now = 1200;
requests[0].resolve(response(0, 200));
await Promise.resolve();
now = 2000;
requests.slice(1).forEach((request, i) => request.resolve(response(i + 1, i === 5 ? 500 : 200)));
await burst;
console.log(JSON.stringify({
  submissions: requests.map(({method, url, submitted}) => [method, url, submitted]),
  confirmations: events.map(event => [
    event.at, event.duration_ms, event.scheduled_to_confirmation_ms,
    event.http_submit_to_confirmation_ms, event.http_submit_request_id, event.attempts
  ]),
}));
"""
        result = subprocess.run(
            [node, "--input-type=module", "-"], input=script, text=True, capture_output=True, check=False
        )
        self.assertEqual(result.returncode, 0, result.stderr)
        evidence = json.loads(result.stdout)
        self.assertEqual(evidence["submissions"], [["POST", "sale", 1000]] * 6 + [["POST", "transfer", 1000]])
        self.assertEqual(len(evidence["confirmations"]), 7)
        self.assertEqual(evidence["confirmations"][0], ["1970-01-01T00:00:01.200Z", 200, 300, 200, "req-0", 1])
        self.assertEqual(evidence["confirmations"][-1], ["1970-01-01T00:00:02.300Z", 1300, 1400, 1300, "retry", 2])
