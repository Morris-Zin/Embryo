# Preserving the evidence behind a PASS

Two experiments against `11257ca` tested whether the launcher observes every intended obligation and whether a recorded counterexample still exercises the failed observation.

## When an intended law disappears

In a disposable checkout, remove `tools/verify/packs/erpnext/laws/sale_return_zero_profit.py` and run:

```sh
python -B tools/verify run --pack verify.packs.erpnext --tier edit --seed 0 --json verdict.json
```

The original launcher exited `0` with 13 laws. The worker's inventory and verdict agreed because both came from runtime discovery, which silently omitted the law. This would leave the zero-profit claim about a sale and its full return unchecked. The revised launcher exits `1`, names `erpnext.sale_return_zero_profit` as missing, and still requires 14 laws. A clean run completes the full inventory.

The launcher now reads the first-party minimum from `required-laws.toml` before it starts a judge worker. The list is covered by the judge manifest and changes with the judge through normal review. Runtime discovery can add obligations. A missing declaration cannot remove a pinned obligation, and a successful worker needs matching inventory and completion evidence even for custom packs. Custom packs outside `verify.packs` still declare their own minimum at runtime. The floor establishes law identity and tier membership. It leaves the correctness and coverage of each law body to other evidence. [Pinned inventory](../../tools/verify/packs/required-laws.toml) · [Launcher regression](../../tools/verify/integration/test_launcher.py)

The independent review also found two errors at the worker handoff. A valid worker verdict with all law rows passing and a kernel-level failure became a parent PASS when the parent copied only the rows. An envelope from a different tier passed when the tiers shared law IDs. The launcher now checks the requested tier and preserves worker-level failures as failing evidence across both worker roles. [Worker handoff regressions](../../tools/verify/integration/test_launcher.py)

## When a counterexample changes during replay

A mapping drawn with `warehouse` before `company` exposed an adapter that returned the keys in arrival order where the law required sorted keys. The old codec sorted keys before saving. On replay, the same adapter received `company` first and passed. Both orders also had the same case ID. The revised codec preserves noncanonical insertion order, gives the two inputs different case IDs, and fails against the same bad adapter on both generation and replay. The control adapter explicitly sorts the keys and still passes.

```sh
python -B -m unittest \
  tools.verify.tests.test_fixtures.FixtureTests.test_order_sensitive_counterexample_stays_failing_after_fixture_replay \
  tools.verify.tests.test_codec.CodecTests.test_mapping_order_survives_json_and_nested_dataclass
```

All eight pre-existing fixtures retain their case IDs. Legacy plain maps replay in canonical key order, and older readers reject the new ordered-map format. The codec represents a value tree. Subtype behavior, shared object identity, and custom fixed-offset timezone names can still be lost. Future replay contracts should state the observable projection and either preserve it exactly or refuse to issue a fixture. Python value equality can hold after information is lost. [Fixture codec](../../tools/verify/kernel/codec.py) · [Fixture regression](../../tools/verify/tests/test_fixtures.py)
