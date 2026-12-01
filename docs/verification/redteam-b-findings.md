# Red team B findings — verification kernel

Branch: `verify/s16-redteam-b`
Executable attacks: `tools/verify/tests/test_redteam_b.py`

## Confirmed defects

| id | module:line | minimal reproduction | expected vs actual | severity |
|---|---|---|---|---|
| B-1 | `tools/verify/launcher.py:432` | `test_crashed_base_worker_must_not_be_able_to_leave_a_passing_verdict`: a base pack prewrites a schema-valid all-PASS verdict to the worker `--out` path, then its law terminates the worker with `os._exit(1)`. | Expected: crash/timeout invalidates the worker output and every required law becomes `WORKER_DEATH`/failure. Actual: the launcher trusts the prewritten PASS, fills only missing IDs, aggregates PASS, and exits 0. | blocker |
| B-2 | `tools/verify/kernel/runner.py:220` | `test_generation_exhaustion_after_partial_coverage_is_not_a_pass`: the first generated example covers the required class and passes; later examples are rejected until Hypothesis reports generation exhaustion. | Expected: failure to produce the requested terminal example population is `VACUOUS`, `ERROR`, or `INCONCLUSIVE`, never PASS. Actual: the `"exhausted"` status falls through to the coverage-only vacuity check and returns PASS after one accepted example. | blocker |
| B-3 | `tools/verify/kernel/runner.py:308` | `test_budget_expiry_must_not_rewrite_an_already_terminal_failure`: controlled monotonic time is inside budget when the first terminal failure is observed, then crosses the budget during Hypothesis's confirmation/shrinking work before runner classification. | Expected: the already observed terminal failure remains FAIL. Actual: the post-loop budget check runs before the failure branch and rewrites the result to INCONCLUSIVE. | major |
| B-4 | `tools/verify/launcher.py:212` and `tools/verify/kernel/runner.py:267` | `test_candidate_regression_fixture_is_replayed`: save the launcher-produced candidate fixture proposal, whose detail law ID is namespace-qualified as `candidate:pr1/candidate.law`, then replay committed fixtures against the candidate law. | Expected: a permanent candidate counterexample fixture replays and fails the candidate law. Actual: fixture matching uses only unqualified `spec.id`, so the qualified fixture is ignored and the law passes. | major |
| B-5 | `tools/verify/kernel/weakening.py:19` and `tools/verify/kernel/weakening.py:182` | `test_missing_duplicate_and_worker_death_cells_are_never_a_clean_weakening_report`: compare a base `survived` cell with candidate cells named `missing`, `duplicate`, `worker_death`, or an unknown state. | Expected: missing/crashed/duplicate/unknown candidate evidence is non-terminal or invalid and can never be clean. Actual: those states are absent from `NON_TERMINAL_CELL_STATES`, produce no report entries, and `is_clean` is true when the base cell was not a kill. | major |
| B-6 | `tools/verify/cli.py:246` | `test_weakening_cli_returns_nonzero_for_a_weakened_report_by_default`: run `verify weakening` without `--strict` for a base `killed` cell that becomes `survived`. | Expected: a weakened comparison is not a successful verification command and returns non-zero. Actual: the CLI prints `Status: weakened` and returns 0 unless the caller remembered `--strict`. | major |
| B-7 | `tools/verify/kernel/reuse.py:115` | `test_cached_vacuous_pass_is_never_reused`: seed the result store with a PASS whose `missing_classes` is non-empty, under the correct closed-input digest. | Expected: cached evidence is validated as a non-vacuous PASS for this law or treated as a miss. Actual: only outcome and law ID are checked; the contradictory vacuous PASS is reused with `fresh=False` and the law never runs. | major |
| B-8 | `tools/verify/kernel/verdict.py:71` | `test_aggregate_never_accepts_a_pass_result_with_missing_coverage`: aggregate a required result marked PASS with non-empty `missing_classes`. | Expected: the inconsistent/vacuous terminal result is rejected as a kernel error or counted as failure. Actual: aggregation trusts the PASS outcome and returns verdict PASS/exit 0. | major |
| B-9 | `tools/verify/cli.py:136` | `test_duplicate_weakening_matrix_cells_are_rejected_or_nonclean`: provide one kill-matrix cell twice in list form, first as `error` and then as `killed`. | Expected: duplicate/ambiguous evidence is rejected as malformed or conservatively treated as non-clean. Actual: the later entry silently overwrites the earlier one, the comparison sees only `killed`, and the report can be clean. | major |
| B-10 | `tools/verify/kernel/reuse.py:22` | `test_nightly_runs_never_consult_or_populate_reuse_store_even_when_tier_is_a_string`: call `reuse_or_run` twice with the string tier `"nightly"` (a shape tolerated by other kernel entry points that coerce `Tier(value)`). | Expected: reject the non-enum tier or coerce it before applying the nightly no-cache rule; either way every nightly call runs fresh. Actual: identity comparison against `Tier.NIGHTLY` misses the string, so the first PASS is written to the store and the second `"nightly"` call reuses it without running. | minor |

## Attack ledger

| attack | test | result |
|---|---|---|
| Forge a passing worker verdict, then kill the base worker before normal completion | `test_crashed_base_worker_must_not_be_able_to_leave_a_passing_verdict` | broke kernel (B-1) |
| Exhaust generation after one coverage-producing example | `test_generation_exhaustion_after_partial_coverage_is_not_a_pass` | broke kernel (B-2) |
| Cross the budget after a terminal law failure but before result classification | `test_budget_expiry_must_not_rewrite_an_already_terminal_failure` | broke kernel (B-3) |
| Persist and replay a launcher-produced candidate counterexample fixture | `test_candidate_regression_fixture_is_replayed` | broke kernel (B-4) |
| Use missing, duplicate, or worker-death states in the candidate kill matrix | `test_missing_duplicate_and_worker_death_cells_are_never_a_clean_weakening_report` | broke kernel (B-5) |
| Invoke the weakening CLI without `--strict` on a lost kill | `test_weakening_cli_returns_nonzero_for_a_weakened_report_by_default` | broke kernel (B-6) |
| Poison the result store with a PASS carrying missing coverage | `test_cached_vacuous_pass_is_never_reused` | broke kernel (B-7) |
| Aggregate a PASS carrying missing coverage | `test_aggregate_never_accepts_a_pass_result_with_missing_coverage` | broke kernel (B-8) |
| Repeat one kill-matrix cell with contradictory states in CLI input | `test_duplicate_weakening_matrix_cells_are_rejected_or_nonclean` | broke kernel (B-9) |
| Pass the nightly tier as a string across the result-reuse boundary | `test_nightly_runs_never_consult_or_populate_reuse_store_even_when_tier_is_a_string` | broke kernel (B-10) |
| Register a candidate law with exactly a base law ID | `test_candidate_exact_collision_with_base_id_is_rejected` | held |
| Use an unqualified candidate PASS with the same ID as a missing base law | `test_unqualified_candidate_pass_cannot_rescue_a_missing_base_law` | held |
| Crash a worker that leaves no verdict output | `test_worker_death_is_synthesized_when_a_crashed_worker_leaves_no_output` | held |
| Add an uncommitted fixture file in the worktree and materialize trusted fixtures | `test_uncommitted_fixture_is_not_materialized` | held |
| Load a fixture containing a non-canonical typed encoding | `test_noncanonical_fixture_encoding_is_rejected` | held |
| Use error or vacuous states in the candidate kill matrix | `test_error_and_vacuous_cells_are_not_clean_weakening_reports` | held |

## Hit rate

Executable attack tests tried: **16**
Attacks that broke the kernel: **10** (each has an `@unittest.expectedFailure` regression test)
Attacks that held: **6**
