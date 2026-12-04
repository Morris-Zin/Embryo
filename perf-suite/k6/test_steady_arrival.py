import copy
import json
import shutil
import subprocess
import unittest
from datetime import UTC, datetime, timedelta

import evaluate_seasonal as evaluator
import test_seasonal_steady_plan as plan_tests


class SteadyArrivalTests(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        node = shutil.which("node") or shutil.which("node.exe")
        if not node:
            raise unittest.SkipTest("node is unavailable for native JavaScript schedule fixtures")
        plan_module = json.dumps((plan_tests.ROOT / "lib/seasonal_plan.js").as_uri())
        context = json.dumps(plan_tests.SeasonalSteadyPlanNodeTests().context())
        script = f"""
import {{
  buildSeasonalPlan, publicPlanConfig, contentionSaleSequence, contentionTransferSequence,
}} from {plan_module};
const context = {context};
""" + """
const epoch = 1_800_000_000_000;
const at = ms => new Date(ms).toISOString();
function fixture(target, regular) {
  const env = {SEASONAL_PROFILE:'acceptance', SEASONAL_BASELINE_ONLY:'1', PERF_USER:'cashier@test.invalid',
    PERF_PASSWORD:'fixture', REPORT_TO_DATE:'2025-12-31', EXPORT_FROM_DATE:'2025-01-01',
    SEASONAL_STEADY_TARGET_RATE:String(target), SEASONAL_REGULAR_VOUCHERS_PER_MINUTE:String(regular)};
  for (const role of ['WAREHOUSE', 'MONTHLY', 'DETAIL', 'EXPORT']) {
    env['SEASONAL_MANAGER_' + role + '_USER'] = role.toLowerCase() + '@test.invalid';
    env['SEASONAL_MANAGER_' + role + '_PASSWORD'] = 'fixture';
  }
  const plan = buildSeasonalPlan(env, context);
  const [segment] = plan.segments;
  const events = [
    {event:'config', config:publicPlanConfig(plan)},
    {event:'measured_window_start', at:at(epoch - 100)},
    {event:'scheduled_load_start', at:at(epoch)},
    {event:'measured_window_end', at:at(epoch + 3_600_100)},
  ];
  const phase = {phase:segment.phase, segment:segment.name};
  let nextVoucher = 0;
  function voucher(work, stamp, contention) {
    const client_voucher_id = 'fixture-' + ++nextVoucher;
    const finishedAt = Math.floor(stamp) + 100;
    events.push(
      {...phase, ...work, event:'voucher_start', contention, client_voucher_id,
       scheduled_at_ms:stamp, at:at(Math.floor(stamp) + 1)},
      {...phase, ...work, event:'voucher_complete', client_voucher_id,
       scheduled_to_confirmation_ms:finishedAt - stamp, at:at(finishedAt)},
    );
  }
  for (let i = 0; i < segment.steadySchedule.regularIterations; i++) {
    const row = segment.template[i % segment.template.length];
    const minute = row.minute + Math.floor(i / segment.template.length) * segment.scaleDen;
    const work = {minute, sequence:row.sequence, type:row.type, mix_key:row.mixKey, line_count:row.lineCount};
    const stamp = epoch + 1 + i * 60000 * segment.scaleDen / segment.regularRate.rate;
    events.push({...phase, ...work, event:'voucher_iteration_entry', at:at(stamp), iteration:i});
    if (work.type === 'purchase_cycle') {
      for (const type of ['purchase_receipt', 'purchase_invoice']) {
        voucher({...work, type, mix_key:type}, stamp, false);
      }
    } else {
      voucher(work, stamp, false);
    }
  }
  for (let i = 0; i < segment.steadySchedule.contentionIterations; i++) {
    const row = segment.contentionTemplate[i % segment.contentionTemplate.length];
    const minute = row.minute + Math.floor(i / segment.contentionTemplate.length) * segment.scaleDen;
    const stamp = epoch + 7 + i * 60000 * segment.scaleDen / segment.contentionRate.rate;
    for (let shop = 0; shop < 6; shop++) {
      voucher({minute, sequence:contentionSaleSequence(row.sequence, shop),
               type:'sale', mix_key:'contention_sale', line_count:10}, stamp, true);
    }
    voucher({minute, sequence:contentionTransferSequence(row.sequence),
             type:'transfer', mix_key:'contention_transfer', line_count:50}, stamp, true);
  }
  return events;
}
console.log(JSON.stringify([fixture(100, 88), fixture(125, 110)]));
"""
        output = subprocess.run(
            [node, "--input-type=module", "-"], input=script, text=True,
            capture_output=True, check=True,
        )
        cls.events = dict(zip((100, 125), json.loads(output.stdout), strict=True))

    @staticmethod
    def gate(events, *, shared_hour=False):
        return evaluator.steady_arrival_gates(evaluator.normalize_events(events), shared_hour=shared_hour)[0]

    def copy_events(self, rate):
        # The native fixture's clock events contain only scalars. The config
        # event has nested schedule data and needs a recursive copy.
        return [
            copy.deepcopy(event) if event["event"] == "config" else event.copy()
            for event in self.events[rate]
        ]

    def test_native_javascript_plan_and_fractional_clocks_at_both_rates(self):
        for rate, events in self.events.items():
            with self.subTest(rate=rate):
                gate = self.gate(events)
                self.assertEqual(gate.status, "PASS", gate.observed)
                self.assertEqual(gate.observed, f"{rate * 60} voucher starts matched")
                self.assertEqual(self.gate(events, shared_hour=True).status, "PASS")

    def test_two_individually_valid_streams_must_share_one_attested_hour(self):
        for rate in (100, 125):
            for delayed_stream in (False, True):
                with self.subTest(rate=rate, delayed_stream=delayed_stream):
                    events = self.copy_events(rate)
                    delayed = {event["client_voucher_id"] for event in events
                               if event["event"] == "voucher_start" and event["contention"] is delayed_stream}
                    delay = timedelta(hours=1)
                    for event in events:
                        if event.get("client_voucher_id") in delayed or event["event"] == "measured_window_end":
                            event["at"] = (datetime.fromisoformat(event["at"]) + delay).isoformat()
                            if event["event"] == "voucher_start":
                                event["scheduled_at_ms"] += 3_600_000
                    self.assertEqual(self.gate(events).status, "PASS")
                    self.assertIn("do not share the attested scheduled hour",
                                  self.gate(events, shared_hour=True).observed)

    def test_complete_mix_and_fast_terminals_in_two_minutes_do_not_make_an_hour(self):
        events = self.copy_events(100)
        stamps = {}
        for event in events:
            if event["event"] == "voucher_start":
                stamp = event["scheduled_at_ms"] = 1_800_000_000_000 + len(stamps) * 20
                stamps[event["client_voucher_id"]] = stamp
            elif event["event"] == "voucher_complete":
                stamp = stamps[event["client_voucher_id"]]
                event["at"] = datetime.fromtimestamp((stamp + 100) / 1000, UTC).isoformat()
                event["scheduled_to_confirmation_ms"] = 100
        bundle = evaluator.normalize_events(events)
        self.assertEqual(max(stamps.values()) - min(stamps.values()), 119_980)
        self.assertEqual(evaluator.per_minute_mix_gate(bundle).status, "PASS")
        self.assertEqual([gate.status for gate in evaluator.steady_schedule_gates(bundle)], ["PASS", "PASS"])
        gate = self.gate(events)
        self.assertEqual(gate.status, "FAIL")
        self.assertIn("scheduled timestamp disagrees", gate.observed)

    def test_preserved_lattice_and_fast_terminals_cannot_hide_late_observed_starts(self):
        events = self.copy_events(100)
        end = next(datetime.fromisoformat(event["at"]) for event in events if event["event"] == "measured_window_end")
        started = [event for event in events if event["event"] == "voucher_start"]
        for index, event in enumerate(started):
            event["at"] = (end - timedelta(milliseconds=len(started) - index)).isoformat()
        earliest = datetime.fromisoformat(started[0]["at"])
        latest = datetime.fromisoformat(started[-1]["at"])
        self.assertEqual(latest - earliest, timedelta(milliseconds=5999))
        bundle = evaluator.normalize_events(events)
        self.assertEqual(evaluator.per_minute_mix_gate(bundle).status, "PASS")
        self.assertEqual([gate.status for gate in evaluator.steady_schedule_gates(bundle)], ["PASS", "PASS"])
        gate = self.gate(events)
        self.assertEqual(gate.status, "FAIL")
        self.assertIn("completion is outside its start-to-close interval", gate.observed)

    def test_matching_start_and_completion_can_share_a_millisecond(self):
        events = self.copy_events(100)
        start = next(event for event in events if event["event"] == "voucher_start")
        complete = next(event for event in events if event["event"] == "voucher_complete"
                        and event["client_voucher_id"] == start["client_voucher_id"])
        complete["at"] = start["at"]
        started_ms = round(datetime.fromisoformat(start["at"]).timestamp() * 1000)
        complete["scheduled_to_confirmation_ms"] = started_ms - start["scheduled_at_ms"]
        bundle = evaluator.normalize_events(events)
        self.assertEqual(evaluator.steady_arrival_gates(bundle)[0].status, "PASS")
        self.assertEqual([gate.status for gate in evaluator.steady_schedule_gates(bundle)], ["PASS", "PASS"])

    def test_missing_or_extra_completion_fails_with_its_exact_identity(self):
        events = self.copy_events(100)
        complete = next(event for event in events if event["event"] == "voucher_complete")
        events.remove(complete)
        self.assertIn("no matching completion", self.gate(events).observed)
        events.append(complete)
        events.append({**complete, "client_voucher_id": "unmatched"})
        self.assertIn("no matching start", self.gate(events).observed)

    def test_fanout_child_must_use_the_same_slot_timestamp(self):
        for mix in ("contention_transfer", "purchase_invoice"):
            with self.subTest(mix=mix):
                events = self.copy_events(125)
                start = next(event for event in events if event["event"] == "voucher_start" and event["mix_key"] == mix)
                start["scheduled_at_ms"] += 1
                self.assertEqual(self.gate(events).status, "FAIL")

    def test_exact_schedule_does_not_cover_an_early_observed_dispatch(self):
        events = self.copy_events(125)
        start = next(event for event in events if event["event"] == "voucher_start" and event["minute"] == 50)
        start["at"] = "2027-01-15T08:01:00.000Z"
        self.assertIn("outside its dispatch interval at minute 50", self.gate(events).observed)

    def test_iteration_identity_cannot_be_reused_with_different_client_id(self):
        events = self.copy_events(125)
        sales = [event for event in events if event["event"] == "voucher_start"
                 and event["minute"] == 0 and event["mix_key"] == "sale_small"]
        sales[1]["sequence"] = sales[0]["sequence"]
        self.assertNotEqual(sales[1]["client_voucher_id"], sales[0]["client_voucher_id"])
        self.assertIn("duplicate steady voucher slot", self.gate(events).observed)

    def test_missing_regular_iteration_fails_with_complete_voucher_counts(self):
        events = [event for event in self.events[100]
                  if event["event"] != "voucher_iteration_entry" or event["iteration"] != 2]
        self.assertIn("steady regular iterations observed 5279, expected 5280", self.gate(events).observed)

    def test_exact_clocks_outside_measured_interval_fail(self):
        for shift in (-1000, 100, 120_000):
            with self.subTest(shift=shift):
                events = self.copy_events(100)
                for event in events:
                    if event["event"] == "voucher_start":
                        event["scheduled_at_ms"] += shift
                        event["at"] = (datetime.fromisoformat(event["at"]) + timedelta(milliseconds=shift)).isoformat()
                self.assertIn("outside the measured window", self.gate(events).observed)

    def test_unfrozen_rate_and_duplicate_measured_marker_fail_closed(self):
        events = self.copy_events(100)
        events[0]["config"]["phases"][0]["regular_rate"]["rate"] += 1
        self.assertIn("unexpected steady regular_rate", self.gate(events).observed)
        events = self.events[100] + [self.events[100][1]]
        self.assertIn("expected one measured_window_start event", self.gate(events).observed)

    def test_nonsteady_workload_is_out_of_scope(self):
        events = evaluator.normalize_events([{"event": "config", "config": {"steady_target_rate": 0}}])
        self.assertEqual(evaluator.steady_arrival_gates(events), [])


if __name__ == "__main__":
    unittest.main()
