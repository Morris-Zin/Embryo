# Verification kernel — implementation contract (ADR 0011)

This file is the build contract for the parallel implementation of ADR 0011
(`docs/adr/0011-verification-kernel.md`). Read the ADR first. Each shard owns
exactly the files listed for it and must not edit files owned by another shard.
If you need something from another shard, code against the API written here; do
not wait for or change their file.

## Ground rules (all shards)

- **Python 3.11+, stdlib + `hypothesis` only.** No pytest (not installed in CI). Tests use `unittest`.
- **Import convention:** the `tools/` directory is on `sys.path`; import as `from verify.kernel.model import ...`. Test files start with the `sys.path` bootstrap shown in `tools/verify/tests/test_model.py`. Ruff enforces `collections.abc` imports and isort ordering.
- **Boundary:** nothing under `tools/verify/kernel/` may import `frappe`, `erpnext`, `khitmee_ops`, `autoloop` or anything under `tools/autoloop`. Packs and adapters may.
- **Fail closed:** any unexpected state raises `KernelError` or yields a failing `Outcome`. Never return a pass by default.
- **Deterministic:** no wall-clock or randomness in outputs except measured durations. Sort everything that is serialized. JSON uses `sort_keys=True`, `separators=(",", ":")` for digests.
- **Run tests the way CI does:** `python -m unittest_parallel -s tools/verify -t tools -p "test_*.py" --level test -j 4 -q`. It runs each test method alone and never calls `setUpClass`/`setUpModule`, so use `setUp` or a module-level cache.
- **Fast tests.** CI runs all `tools/**/test_*.py` under a single 45 s timeout that is already close to its limit. Each shard's test module must finish in **under 2 s** on a laptop. Use small `max_examples`.
- **Tabs for indentation**, matching `tools/fast_check.py` and `model.py`. Run `python -m ruff check --config apps/khitmee_ops/pyproject.toml tools/verify` before committing (the repo config; bare `ruff check` uses different rules).
- Tests live in `tools/verify/tests/test_<module>.py` (one file per shard, owned by that shard). Tests that start subprocesses or build git repositories go in `tools/verify/integration/`: fast-check runs only `tools/verify/tests` (60 s budget); the `verify-kernel` CI job runs both.

## Shared types

`tools/verify/kernel/model.py` (owned by the orchestrator; do not edit): `Tier`, `LawKind`, `Level` (+ `.rank`, lower = stronger), `Outcome` (+ `.is_failure`), `Verdict`, `ExitCode`, `KernelError`, `Rejected`, `World` protocol, `WorldFactory`, `LawSpec`, `LawResult`, `Binding`, `RunVerdict`, `BASE_NAMESPACE`, `CANDIDATE_NAMESPACE_PREFIX`.

## Shards

### S1 — registry · `kernel/registry.py`
- `class Registry(namespace: str = BASE_NAMESPACE)`
  - `register(spec: LawSpec) -> LawSpec` — duplicate `id` in the same registry raises `KernelError`. Spec namespace is forced to the registry's namespace.
  - `law(id, kind, *, tiers=None, required_classes=(), max_level=Level.TESTED, world=None, needs_bench=False, live=False, version=1, description="")` — decorator returning the function unchanged after registering.
  - `get(id) -> LawSpec`, `laws(tier: Tier | None = None) -> tuple[LawSpec, ...]` sorted by id.
  - `freeze(tier) -> tuple[str, ...]` — sorted ids of laws enabled for `tier`. This is the frozen required-ID set of ADR §4.
  - `register_world(name, factory: WorldFactory)`, `world(name) -> WorldFactory` (missing raises `KernelError`).
  - `load_pack(module_name: str) -> None` — imports the module and calls its `register(registry)` function. A pack without `register` raises `KernelError`.
- `def candidate_registry(label: str) -> Registry` with namespace `CANDIDATE_NAMESPACE_PREFIX + label`.
- `def check_no_collisions(base: Registry, candidate: Registry) -> None` — any candidate id equal to a base id raises `KernelError` (ADR §13).

### S2 — law context and coverage · `kernel/context.py`
- `class LawContext(world, draw: Callable[[Any], Any])` where `draw(strategy)` returns a value.
  - `.world`
  - `.draw(strategy) -> Any` — delegates to `draw`, and appends the JSON-able repr of the value to `.drawn` (list; use `value` if JSON-serializable else `repr(value)`).
  - `.cover(cls: str)` — marks a coverage class as **pending** for this example.
  - `.reject(reason="")` — raises `Rejected`; pending classes are discarded.
  - `.check(condition: bool, message: str = "")` — accepts a Boolean and records that an assertion executed. A false condition raises a typed law violation and latches it for the runner even if the law catches it.
  - `.check_equal(actual, expected, message="")`.
  - `.commit() -> frozenset[str]` — called by the runner after the example finished without exception. Returns the pending classes **only if at least one check executed**; otherwise returns empty. Clears pending.
- `class CoverageLedger(required: frozenset[str])`
  - `.record_example(committed: frozenset[str])`, `.record_rejected()`
  - `.examples` (completed examples with ≥1 check), `.rejected`, `.covered -> frozenset[str]`, `.missing -> frozenset[str]`, `.is_vacuous -> bool` (examples == 0 or missing non-empty).

### S3 — runner · `kernel/runner.py`
- `TIER_SETTINGS = {Tier.EDIT: 25, Tier.PR: 200, Tier.NIGHTLY: 2000}` (max_examples).
- `def run_law(spec, world_factory, *, tier, seed=0, max_examples=None, budget_s=None, fixtures=()) -> LawResult`
  - Runs fixtures first (S5 `Fixture` objects whose `law_id == spec.id`), replaying `fixture.drawn` values through a `LawContext` whose `draw` pops recorded values in order.
  - Then runs Hypothesis via `@given(st.data())` with `settings(max_examples=..., deadline=None, database=None, derandomize=False, suppress_health_check=[HealthCheck.too_slow])` and `@seed(seed)`. Each example: fresh `world_factory()` (call `reset()`), new `LawContext`, call `spec.func(ctx)`, then `ledger.record_example(ctx.commit())`. `Rejected` → `ledger.record_rejected()` and `hypothesis.reject()`.
  - Outcomes: a violated `ctx.check` or `ctx.check_equal` during generation gives `FAIL` with a counterexample (up to ten lines of drawn values as JSON) and a replay command. An unexpected execution exception, including a bare assertion raised by an adapter, gives `ERROR`. `hypothesis.errors.Flaky` also gives `ERROR` with detail `nondeterministic`. Budget exhaustion gives `INCONCLUSIVE`. A vacuous ledger gives `VACUOUS`. A successful test run can award at most `TESTED`.
  - On FAIL, also set `LawResult.detail` to the JSON of a proposed fixture (`{"law_id", "drawn"}`) so the caller can persist it via S5.
- `def run_laws(registry, tier, *, seed=0, fixtures=(), budget_s=None, only: Sequence[str] | None = None) -> tuple[LawResult, ...]`
  - Required ids = `registry.freeze(tier)`. Produces **exactly one** result per required id in sorted order. A law whose world factory is missing yields `ERROR`. Never raises for a law failure.

### S4 — verdict and output · `kernel/verdict.py`
- `def aggregate(required_ids, results, *, tier, binding=Binding(), candidate_results=(), weakened=(), kernel_errors=()) -> RunVerdict` implementing ADR §4's table:
  - any `kernel_errors` → `FAIL`, `ExitCode.KERNEL`;
  - required id with no result → synthesize `MISSING`; with >1 result → `DUPLICATE`; result for a non-required id is ignored for the verdict but kept;
  - any failing outcome (`Outcome.is_failure`) in required or candidate results → `FAIL`, `ExitCode.FAIL`;
  - else any `INCONCLUSIVE` → `INCONCLUSIVE`, `ExitCode.INCONCLUSIVE`;
  - else `PASS`, `ExitCode.PASS`. Candidate results can only add failures.
- `def to_json(verdict) -> str` — ADR §12 schema: `{verdict, exit, tier, binding{...}, required_ids[], results[{id, outcome, level, examples, covered_classes, missing_classes, evidence_sha256, fresh, counterexample, replay}], candidate_results[...], weakened[], kernel_errors[]}`; deterministic, `sort_keys=True`, indent 2.
- `def from_json(text) -> RunVerdict` (round-trips `to_json`). Requires one terminal row per declared required law, valid coverage for passing counted rows, and a verdict and exit code consistent with the rows and kernel errors.
- `def one_line(verdict, duration_s) -> str` — e.g. `verify: 142 laws pass (reused 131, ran 11) 38.0s`; on fail `verify: FAIL 2/142 laws (law_a, law_b) 38.0s`.
- `def failure_text(verdict, max_lines=10) -> str` — law id, counterexample truncated to `max_lines`, replay command, for each failing law.
- `def evidence_digest(result: LawResult) -> str` — sha256 over the canonical JSON of the result excluding `duration_s` and `evidence_sha256`.

### S5 — regression fixtures · `kernel/fixtures.py`
- `@dataclass(frozen=True) class Fixture: case_id, law_id, law_version, drawn: tuple, note: str = ""`
- `def case_id_for(law_id, drawn) -> str` — `sha256` of canonical JSON `{law_id, drawn}`, prefixed `fx-` and truncated to 16 hex chars.
- `def load_fixtures(directory) -> tuple[Fixture, ...]` — reads `*.json`, validates schema and that `case_id == case_id_for(...)`; any violation raises `KernelError`. Sorted by case_id.
- `def save_fixture(directory, law_id, law_version, drawn, note="") -> Fixture` — writes `<case_id>.json`; if it exists with different content raise `KernelError` (append-only); identical content is a no-op.
- `def diff_fixture_sets(base: Iterable[Fixture], candidate: Iterable[Fixture]) -> dict` → `{"added": [...], "removed": [...], "modified": [...]}` case ids.

### S6 — canaries · `kernel/canaries.py` (wave 2; depends on S1, S3)
- `@dataclass(frozen=True) class Canary: case_id, law_ids: tuple[str, ...], world: str, description`. `world` names a defective world factory registered in the registry.
- `class CanaryCorpus`: `add(canary)` (duplicate case_id → `KernelError`), `canaries()` sorted.
- `def run_canaries(corpus, registry, *, tier=Tier.EDIT, seed=0) -> KillMatrix` — for each canary and each of its law ids, run the law (S3 `run_law`) against the canary's defective world. A witnessed law violation gives `"killed"` and a pass gives `"survived"`. Execution errors and incomplete evidence retain their outcome values.
- `KillMatrix`: mapping `(case_id, law_id) -> str`, with `.survivors()` and `to_json()/from_json()`.
- `def assert_all_killed(matrix) -> None` — any canary with no `"killed"` cell raises `KernelError` (exit 3 path).

### S7 — judge inventory and manifest · `kernel/manifest.py`
- `DEFAULT_INVENTORY = ("tools/verify/**",)`; `ADDITIVE_GLOBS = ("tools/verify/packs/*/laws/**", "tools/verify/fixtures/**", "tools/verify/canaries/**")`.
- `@dataclass(frozen=True) class Manifest: entries: Mapping[str, tuple[str, str]]  # path -> (mode, sha256)`, `.digest` (sha256 of canonical JSON of entries).
- `def manifest_from_worktree(root, globs=DEFAULT_INVENTORY) -> Manifest` and `def manifest_from_git(repo, rev, globs=DEFAULT_INVENTORY) -> Manifest` (use `git ls-tree -r` and `git cat-file`; posix paths; ignore `__pycache__`).
- `def verify_manifest(expected_digest, manifest) -> None` — mismatch raises `KernelError`.
- `def classify_changes(base, head) -> dict` → `{"added", "modified", "removed", "mode_changed"}` sorted path lists. Renames appear as removed + added.
- `def requires_rule_edit(changes, additive_globs=ADDITIVE_GLOBS) -> tuple[str, ...]` — every path that is modified, removed or mode-changed, plus every **added** path outside `additive_globs`. Empty tuple means no label needed.

### S8 — rule-edit gate · `verify/rule_edit.py` + CI wiring (wave 2; depends on S7; may import `autoloop`)
- `def check(repo, base_rev, head_rev, *, labels_authenticated: bool) -> RuleEditResult` using S7.
- Owner label authentication reuses `tools/autoloop/guard.py`'s label-event logic (owner-applied `allow-rule-edit` label event after the last push). Do **not** accept owner-authored commits as approval.
- CLI subcommand (S12 owns `cli.py`; S8 exposes `main(argv) -> int` in `rule_edit.py` for S12 to call) and a job in `.github/workflows/ci.yml` that runs it on pull requests.

### S9 — weakening report · `kernel/weakening.py`
- Inputs: two kill matrices as `Mapping[tuple[str, str], str]` (base judge vs candidate judge, both run on the **same frozen base corpus**), two coverage-obligation maps `Mapping[str, frozenset[str]]` (law id → required classes), two level maps `Mapping[str, Level]`.
- `def compare(base_matrix, cand_matrix, base_obligations, cand_obligations, base_levels, cand_levels) -> WeakeningReport` with sorted lists: `lost_kills` (base `"killed"`, candidate not), `missing_cells` (in base, absent in candidate), `non_terminal_cells` (candidate cell in error/skipped/inconclusive/timeout/vacuous), `narrowed_obligations` (law id, removed classes) including removed laws, `level_drops` (law id, base level, candidate level) where candidate rank is higher.
- `WeakeningReport.is_clean`, `.to_markdown()`, `.to_json()`.
- `def append_log(path, report, *, reason, actor, pr) -> str` — append one JSON line to an append-only log with `prev` = sha256 of the previous line (hash chain); returns the new line's digest. `def verify_log(path) -> None` raises `KernelError` on a broken chain.

### S10 — result reuse · `kernel/reuse.py` + `verify/adapters/autoloop_cache.py`
- `def reuse_eligible(spec: LawSpec, tier: Tier) -> bool` — False if `spec.live` or `spec.needs_bench` or `tier is Tier.NIGHTLY`.
- `@dataclass(frozen=True) class ReuseKey: code_tree, tooling_digest, judge_manifest_digest, argv: tuple, interpreter, deps_lock_digest, env: tuple[tuple[str, str], ...], platform, schema_version, extra_inputs: tuple[tuple[str, str], ...]` with `.digest`.
- `class ResultStore(Protocol)`: `get(key_digest) -> LawResult | None`, `put(key_digest, result) -> None`. `class MemoryStore` for tests.
- `def reuse_or_run(spec, tier, key, store, run: Callable[[], LawResult]) -> LawResult` — uses the store only when eligible; a reused result is returned with `fresh=False`; never reuses a non-PASS result.
- `def order_by_trace(law_ids, changed_paths, traces: Mapping[str, frozenset[str]]) -> tuple[str, ...]` — laws whose traced paths intersect `changed_paths` first; **returns every input id** (selection aid only, ADR §5).
- The adapter (outside the kernel) implements `ResultStore` on top of `tools/autoloop/verification/cache.py`'s `CheckCache` if its API allows; otherwise a documented stub raising `NotImplementedError` plus a TODO naming the gap.

### S11 — assurance report · `kernel/report.py`
- `@dataclass(frozen=True) class Claim: id, statement, level: Level, scope, predicates: tuple[str, ...], integration_tree, evidence: Mapping[str, Any]`.
- `@dataclass(frozen=True) class ProductionObservation: claim_id, dates: tuple[str, ...], reconciled: int, discrepancies: int, failure_event: str | None, population: str | None, independence: str | None`.
- `def production_bound(obs) -> str | None` — returns a rule-of-three bound text (`< 3/N at 95%`) **only** when `discrepancies == 0` and all of `failure_event`, `population`, `independence` are non-empty; else `None`.
- `def build_report(verdict: RunVerdict, registry, *, assumptions: Sequence[str], production=(), models=()) -> Report` — one `Claim` per law; a law result never yields a level stronger than `TESTED`; model proofs and model-conformance evidence come only from `models` entries and are separate claims; laws with no result are `UNVERIFIED`.
- `Report.to_markdown()` (grouped by level, strongest first, with an "Assumed" trust-base section and an "Unverified" section) and `Report.to_json()`.

### S12 — launcher and CLI · `verify/launcher.py`, `verify/cli.py`, `verify/__main__.py` (wave 2)
- `python tools/verify <cmd>` (directory execution; `__main__` inserts the tools dir into `sys.path`). Commands: `run`, `replay`, `report`, `weakening`, `rule-edit-check`, `manifest`.
- `run --tier {edit,pr,nightly} --pack <module> [--candidate-pack <module>] [--manifest-digest <sha>] [--json PATH] [--seed N] [--budget-s N]`:
  - verifies the judge manifest (S7) when a digest is given;
  - runs the base judge in a **subprocess** (`python tools/verify _judge ...`) that loads only base packs and writes JSON results; a crashed subprocess yields `WORKER_DEATH` for every required id without a result;
  - runs candidate packs in a **separate** subprocess with a candidate registry; collisions fail (S1 `check_no_collisions`);
  - runs canaries (S6) and fails with exit 3 if any survive;
  - aggregates (S4), prints `one_line` / `failure_text`, writes JSON, exits with `verdict.exit`.

### S13 — toy ledger pack · `verify/packs/toyledger/`
- Domain-free example pack used by kernel self-tests and as the reference for future packs. A tiny double-entry ledger with `Decimal` money: accounts, post(voucher), cancel(voucher), balances().
- `register(registry)` registers world `"toyledger"` and defective worlds `"toyledger.unbalanced_post"`, `"toyledger.cancel_leaks"`, `"toyledger.float_rounding"`, plus laws: `toy.double_entry` (invariant), `toy.cancel_inverse` (inverse, required classes `{"multi_line", "cancel"}`), `toy.no_float_money` (rounding).
- `canaries.py` in the pack exposes `def canaries() -> list[Canary-like dict]` — `{"case_id", "law_ids", "world", "description"}` (plain dicts so the pack does not depend on S6 at import time).
- Laws use only the `LawContext` API from S2 and Hypothesis strategies.

### S14 — boundary guardrail and suite wiring · `tools/fast_check.py` (minimal additive edit) + `tools/test_fast_check_guardrails.py`
- Add a fast-check rule: modules under `tools/verify/kernel/` must not import `frappe`, `erpnext`, `khitmee_ops`, `autoloop` (or `tools.autoloop`). Add tests for the rule (one violating, one clean fixture).
- Confirm that `tools/verify/tests/` is discovered by the existing tools suite and measure the suite time; if the kernel tests would push the 45 s timeout, add a separate `tools/verify` suite invocation with its own timeout instead of growing the shared one. Report the measured numbers in your summary.

### S15 — adversarial self-verification (red team) · `verify/packs/kernelself/`, `.autoloop/rules/verify_kernel.py`, `.autoloop/rules/fixtures/<rule-id>/**`, `.autoloop/lessons/verify-kernel-*.json`, `tools/verify/tests/test_kernelself.py`
- **The kernel verifies itself.** `kernelself` is a domain pack whose `World` is the kernel. Its laws state the kernel's own guarantees as properties, run by the kernel's own runner over Hypothesis-generated inputs, for example:
  - `aggregate` never yields `PASS` if any required id is missing, duplicated, failing or vacuous; inconclusive never becomes pass; kernel errors always win (exit 3); candidate results can only add failures.
  - `to_json`/`from_json` round-trip; `evidence_digest` ignores only duration and its own field.
  - fixture `case_id` is a pure function of `(law_id, drawn)`; saving is append-only.
  - weakening `compare` is never clean when any base-killed cell is missing or not killed in the candidate matrix.
  - manifest digest changes on any content or mode change; `requires_rule_edit` never returns empty for a modification or removal.
  - `reuse_or_run` never consults the store for live, bench or nightly laws, and never reuses a non-pass result.
  - `production_bound` is `None` unless all three conditions hold.
- **Kernel canaries.** Each law gets at least one defective kernel variant (e.g. an `aggregate` that treats `MISSING` as pass) registered as a canary world. The kernel must kill every one.
- **Learning loop.** Every confirmed kernel defect found by S15 produces, in the same commit series:
  1. a permanent regression fixture (S5 format) under `tools/verify/fixtures/`;
  2. an autoloop lesson: `python tools/autoloop/cli.py record-lesson --run-id verify-kernel-20261201 --kind review_finding --summary "<mistake and rule of thumb>" --evidence "<commit or law id>" --applies-to "tools/verify/**"`;
  3. when the mistake class is mechanically detectable, a static rule in `.autoloop/rules/verify_kernel.py` (`RULES` list, same structure as `.autoloop/rules/stub_cleanup.py`) plus a bad-example fixture under `.autoloop/rules/fixtures/<rule-id>/` mirroring a real `tools/verify/...` path.
- S15 reports each defect to the orchestrator with the owning shard; it does not edit other shards' files.

## Pack layout (applies to every pack, including S15 `kernelself`)

Follow `tools/verify/packs/toyledger/`: one module per law under `packs/<pack>/laws/<law>.py`, each exposing `register(registry)` and discovered in sorted order by `laws/__init__.py`; one JSON file per canary under `packs/<pack>/canaries/<case_id>.json` (keys `case_id`, `law_ids`, `world`, `description`), loaded by `canaries/__init__.py: canaries()`. Shared strategies and helpers go in a separate module (editing them needs `allow-rule-edit`). This keeps adding a law or canary additive under the judge inventory (`packs/*/laws/**`, `packs/*/canaries/**`).
