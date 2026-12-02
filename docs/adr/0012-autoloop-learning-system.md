# ADR 0012 — Autoloop learning system: consolidated lessons with proven guards

**Status** Proposed
**Date** 2026-12-01
**Baseline** origin/main
**Related** ADR-0005 (Tier 0 lesson dedup, safeguards, red proofs), ADR-0010 (stacked runs), ADR-0011 (verification kernel: laws, canaries, differential checks)

## Context

Autoloop lessons today are flat JSON records (`run_id`, `kind`, `summary`, `evidence`, `applies_to`, `created_at`) under `.autoloop/lessons/`, surfaced to workers by glob overlap (`tools/autoloop/lessons.py`). Nothing merges duplicates, retires lessons that no longer apply, or records whether the mistake is now mechanically prevented. As lessons accumulate, briefs get longer and noisier, the same mistake is re-learned under different wording, and a lesson only helps if a worker happens to read it.

Separately, review findings already climb a safeguard ladder (`record-safeguard`: `layer_1_architecture`, `layer_2_type`, `layer_3_static_lint`, `layer_4_runtime_test`; static rules carry a bad-example fixture proven by `verify_rule_fixture`). ADR 0011 added stronger mechanisms (property laws with canaries, differential checks against the ERPNext Oracle) and the S16/S17 work added a units lint and fault-tree analysis. Lessons are not connected to any of these.

The goal is to turn a lesson into a reproducible guard or keep the missing evidence visible. A proven law guard replays its recorded counterexample against both the faulty and healthy worlds. Periodic consolidation reduces repeated guidance while keeping its source evidence.

## Decision

### 1. Lesson schema v2 (backward compatible)

Existing files stay valid (v1 = no `schema` field). New and consolidated lessons carry:

| Field | Meaning |
|---|---|
| `schema` | `2` |
| `id` | stable id, `L-<12 hex>` (sha256 of run_id+summary+created_at, truncated) |
| `theme` | canonical theme key, lowercase kebab (`sale-idempotency`, `float-money`, `worker-crash-trust`) |
| `invariant` | one sentence stating what must always hold (the thing a guard enforces) |
| `status` | `active` · `guarded` · `superseded` · `retired` |
| `consolidates` | ids of lessons merged into this one (consolidated lessons only) |
| `superseded_by` | id of the consolidated lesson (superseded lessons only) |
| `occurrences` | list of `{run_id, evidence, created_at}`. Count distinct recorded run IDs for recurrence. |
| `guards` | list of guard records (§3) |
| `retired_reason` | why it no longer applies (e.g. paths deleted) |

v1 lessons read as `status=active`, `theme` derived, `guards=[]`. Files are never deleted: supersession and retirement are status changes, so provenance survives.

### 2. Consolidation

`autoloop consolidate-lessons --plan <out.json>` computes, deterministically and offline (stdlib only):

- **Proposed clusters** require every pair to agree on the normalized `applies_to` scope and match by stated invariant or wording similarity. Shared themes, partial scope overlaps, and ambiguous matches remain visible as review suggestions.
- **Retirement candidates** have no matching literal path in either `HEAD` or the Git index. Apply checks both again before preparing a retirement. A staged deletion alone leaves the lesson active.
- **Recurrence** flags an unguarded lesson when at least two recorded runs reported it. The plan retains the total number of notes alongside the number of runs.

`autoloop consolidate-lessons --apply <plan.json>` rechecks the reviewed groups against their current source records. Wording edits preserve a guard's exact invariant. For a guard without an invariant, the existing summary supplies its recorded claim. The planner and apply retain separate records when guard attachment, scope, stated claims, or archived witnesses disagree. Source notes and guard evidence come from the original records. Reviewers still decide whether similar wording describes the same mistake.

Apply records the validated writes in local Git metadata before updating any lesson. If the process stops after that point, rerun `--apply` with the original plan to finish the saved writes. This completes the previously validated scope and retirement decisions. Planning and briefs wait for an active writer and report unfinished work after an interruption. Recovery accepts files that match the saved input or completed output, and reports a conflict if a touched file has since changed. Original lessons stay available as superseded or retired records.

**Cadence.** Consolidation is due after `consolidate_every_lessons` new lessons (default 8) or `consolidate_every_closeouts` closed runs (default 3). Settings live in `.autoloop/learning.json`. The last-apply counts live in `.autoloop/lessons/.consolidated.json`. `record-lesson`, `doctor`, and run closeout report when consolidation is due.

### 3. Guards: the escalation ladder

Every active lesson must name its strongest feasible guard. `autoloop guard-plan --lesson <id>` proposes one from a deterministic decision table over the lesson's kind, theme, invariant and paths; the agent confirms or overrides with a reason.

| Mistake shape | Guard type | Proof that the guard works (red proof) |
|---|---|---|
| A code pattern that is wrong wherever it appears | `static_rule` (`.autoloop/rules/*.py`) | bad-example fixture flagged, clean tree passes (`verify_rule_fixture`) |
| A wrong type or unit mixing (money + qty, rate vs amount) | `type_or_units` (units lint / typing) | lint flags the recorded bad snippet |
| One specific input produces a wrong output | `unit_test` | test id exists and is collected; optionally fails on the pre-fix revision |
| Output must equal a reference implementation (ERPNext Oracle, stock report) | `differential` (ADR 0011 DIFFERENTIAL law or `perf_parity`) | law's canary is killed |
| An invariant over a space of inputs (conservation, idempotency, round trip, additivity) | `property_law` (ADR 0011 law + canary JSON) | canary killed in the kill matrix |
| Ordering, retries, crashes, locks, exactly-once, state machines | `model_check` (TLA+ spec checked by TLC) | the mutated spec / bug config produces a TLC counterexample; the correct spec passes |
| A workflow/process mistake by an agent | `process_guard` (CLI precondition that refuses, or skill checklist step) | CLI test showing the refusal |
| Not mechanizable yet | `none` with `why_not` | — (stays `active`, always shown in briefs) |

A guard record: `{type, ref, status: proposed|active|proven, proof: {kind, artifact, verified_at, tree}, why_not}`. `autoloop guard-verify` re-runs every recorded proof for its type and sets `status`; a guard whose proof stops working drops back to `active` and the lesson re-enters briefs. `lessons --unguarded` lists lessons with no proven guard, highest recurrence first.

Property and differential guards discover an assertion failure on the faulty world and require the law to pass on the clean world. They then replay the exact drawn inputs on fresh instances of both worlds. The same input must produce an assertion failure and a checked success, respectively. The lesson records the original canary digest, law and world identities, discovery seed, and encoded inputs under a witness digest. A separate commitment retains that digest when replay fails. `guard-verify --run` replays the original witness and demotes the guard if the archive is missing, the case can no longer be checked, or the canary source changes. Restore a missing archived witness from its original record. To establish a witness for an older guard that was recorded before archives existed, run `guard-attach --run` explicitly. A run without `--run` reports a skipped law guard when its recorded evidence is present.

Portable projects commit the canary under the pack's `.embryo/verify.toml` canary directory before attaching it. Use `guard-attach --lesson <id> --type property_law --ref <repo-relative canary JSON> --run`, followed by `guard-verify --lesson <id> --run` in a later run. `--probe-seed <integer>` adds a separate search of the known fault with another seed. The probe records search stability. The archived witness remains the original incident. Independent faults need their own canaries and expected outcomes.

The existing `record-safeguard` layers map onto this ladder (`layer_3_static_lint` → `static_rule`, `layer_4_runtime_test` → `unit_test`/`property_law`/`differential`, `layer_2_type` → `type_or_units`). New layers `layer_5_property`, `layer_6_differential` and `layer_7_model_check` are accepted by `record-safeguard`, and recording a safeguard for a finding that produced a lesson attaches the guard to that lesson.

### 4. TLA+ model checking

`tools/tla/` holds specs (`*.tla` + `*.cfg`) and a runner `tools/tla/check.py` that runs TLC from a pinned `tla2tools.jar` (version and sha256 pinned; downloaded and verified in CI, cached locally under `.autoloop/tmp/tla/`). Each spec ships with at least one **bug config** (a `.cfg` enabling a buggy action or a weakened invariant) that must produce a counterexample; the runner fails if a bug config passes (vacuity guard, like ADR 0011 canaries). First specs: ADR 0008 background posting (claim/fence/retry/recovery: exactly-once, no lost sale) and ADR 0003 stock locks (no two writers in one bin). A dedicated CI job runs the specs; fast-check does not (Java dependency, runtime).

### 5. Briefs

`lessons --paths` returns active lessons (unguarded first, then by recurrence), and one line per guarded lesson naming its guard ("guarded by static_rule verify-packs-no-float-money"). Superseded and retired lessons are omitted unless `--all`.

## Consequences

- The active lesson set shrinks over time instead of growing; repeated mistakes become visible (recurrence) and force a stronger guard.
- "Never happens again" is checkable: a lesson is only `guarded` while its guard's red proof still works.
- Consolidation stays deterministic and reviewable; the agent edits wording but cannot silently drop a lesson (sources become `superseded`, never deleted).
- TLA+ adds a Java dependency limited to one CI job.
- Lessons and rules remain judge-side for autoloop's policy paths; changes go through the existing owner gates.
