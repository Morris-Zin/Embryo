# ADR 0011 — Verification kernel: reusable, token-free evidence that the financial system works as intended

**Status** Proposed (revised after adversarial audit)
**Date** 2026-12-01
**Baseline** origin/main at 01267c87
**Related** ADR-0001 (ERPNext Oracle), ADR-0003 (stock locks), ADR-0005 (frozen evaluator, Tier 0, check cache, `verify()` obligations), ADR-0008 (background posting), ADR-0010 (stacked runs, review identity)

## Context

The goal is to show that Khitmee works as intended: money and stock are never created, lost or misreported. "Free of bugs" cannot be proven outright. What can be established is conformance to a written specification, under stated assumptions, with residual risk stated honestly. Aviation, nuclear and hardware verification frame correctness this way: an **assurance case** of claims, each backed by evidence and explicit about its assumptions.

Today correctness evidence is spread across `tools/fast_check.py`, `tools/fast_verify.py` (hash-pinned Oracle cache), `tools/perf_parity.py` (live parity), unit tests under `apps/khitmee_ops/khitmee_ops/tests/` and autoloop gates. Each agent that needs a new kind of check tends to rebuild generators, Oracle comparisons and reporting. That costs tokens every time, produces inconsistent rigor and leaves no single statement of what is known to be true.

Aggressive performance work (fast gross profit, voucher fast path, background posting, the native client) adds a new place for bugs with every optimization. An automatic, trusted judge is what makes such optimization safe.

## Decision

Build a **verification kernel**: a domain-independent engine that runs **laws** against a **world** and emits **evidence**. Agents write laws, which are small declarative checks. They never rewrite the machinery. Deterministic code (Tier 0, ADR-0005) executes everything. Tokens are spent only on writing a law or reading a compact failure.

### 1. Layering

```
kernel (domain-free)  ←  domain packs (plugins)  ←  consumers
tools/verify/kernel      tools/verify/packs/erpnext   hooks, CI, nightly,
                         tools/verify/packs/khitmee   autoloop gate backend
```

- The kernel never imports Frappe, ERPNext, Khitmee or autoloop. A `fast_check` rule enforces this.
- A domain pack supplies a `World` (snapshot, apply operation, query oracle, reset), generators and laws. ERPNext/Khitmee is the first pack. The kernel API stays minimal (`World`, `Law`, `Generator`, `Backend`, `Evidence`) until a second domain exists to shape any generalization.
- Everything judge-side (kernel, packs, laws, fixtures, canaries, collection configuration) lives under `tools/verify/`, inside autoloop's existing `TOOLING_PATHS`, so base-commit materialization covers it (§13).
- The kernel is built on pytest and Hypothesis rather than as a new test runner. It adds the law registry, verdict rules, evidence levels, self-tests and the report. Less kernel code means a smaller trusted base.

### 2. Laws

A law is a named, versioned property with a stable ID, a tier, a list of required coverage classes and the assurance level it can earn. Kinds:

- **Invariant:** a conservation law over state. Examples: Σ debit = Σ credit per voucher and per ledger; stock in − stock out = on hand per item and warehouse; stock-ledger value = GL stock account.
- **Inverse / idempotence:** submit then cancel restores every balance; sale then full return yields zero profit; a retried post is recorded once.
- **Differential:** a fast path equals the unmodified ERPNext Oracle on the same input, filters, user and precision (N-version checking, ADR-0001).
- **Metamorphic:** a transformation that must not change the output. Examples: splitting a basket across invoices preserves profit; reordering same-timestamp invoices preserves totals; renaming a warehouse preserves numbers.
- **Clean Set A additivity:** summing certified **Clean Set A** contributions stored in the Daily Profit Summary over any day range equals summing the same contributions computed directly. This law does **not** claim that stored summaries alone equal the Oracle: per ADR-0001, Replay Candidates (Set B) are re-evaluated under the complete request (linked returns, request-dependent valuation such as end-date-dependent last purchase rate), and dirty days are rebuilt.
- **Complete-query differential:** the full profit query (stored Clean Set A summaries + whole-invoice Set B replay + dirty-range handling) equals the unmodified Oracle under identical filters, user and precision.
- **Rounding:** rounding never creates or destroys money beyond the stated precision bound; money is never a float.

Invariants that do not consult the Oracle are required alongside differential laws, so that defects in ERPNext itself are also caught.

### 3. Generators and simulated worlds

Shared stateful generators (Hypothesis `RuleBasedStateMachine`) produce realistic shop days: sales, partial and full returns, backdated entries, valuation-rate changes, multi-UOM items, discounts, precision edges and day/timezone boundaries. A simulator runs a generated sequence on an isolated world (§11) and records a full history. A fault injector can kill a worker mid-post, force deadlocks, drop Redis or cut the client–server network. Histories are checked against the laws and, for concurrent paths, for linearizability with an Elle-style checker.

### 4. What counts as a pass

A PR-tier `pass` is issued **only by the trusted launcher (§13)** and only when all of the following hold:

1. **Frozen law set.** The required law IDs for the tier are frozen from the **base** registry before collection. Each must produce **exactly one terminal result**. A required ID that is missing, deselected, duplicated, skipped, errored, or lost to worker death fails the run. Collection that omits a whole law is therefore a failure, not an absence.
2. **Non-vacuous coverage.** A coverage class counts only for examples whose operation **met its preconditions, reached its required outcome and executed the law's assertion**. A "return" whose operations all failed preconditions does not count as a return. A law whose required classes are not all covered fails.
3. **Freshness.** Live checks (Oracle parity against the bench, timing, evaluator checks) ran fresh in this invocation (§5).
4. **Determinism.** Seeds, clock and ordering are controlled. A flaky result fails the run and is filed against the kernel or the pack.

Terminal results map to the JSON verdict and the process exit code:

| Condition | Law result | Run verdict | Exit |
|---|---|---|---|
| All required IDs pass | pass | pass | 0 |
| Any required ID fails | fail | fail | 1 |
| Missing / duplicate / skipped / errored / worker death / vacuous | fail | fail | 1 |
| Budget exhausted before a terminal result | inconclusive | inconclusive | 2 |
| Kernel self-test or canary failure | — | fail | 3 |

Consumers must treat any non-zero exit as not passing. Inconclusive is never converted to pass.

### 5. Result reuse

The kernel does **not** operate its own verdict cache. It uses the ADR-0005 Phase 2 check cache and its rules:

- **Reusable:** only deterministic, offline checks with a **closed, fully fingerprinted input set** (code tree, trusted tooling digest, argv, interpreter and dependency identity, environment, runtime image, and digests of every readable input including fixtures).
- **Always fresh:** every check that observes live state. In particular, PR-tier Oracle parity runs fresh through `perf_parity.py --require-db` on every PR-tier invocation. The live fingerprint in `perf_parity.py` (counts, maxima, aggregate ledger values) and the Oracle source pin (currently `gross_profit.py` only) are not sufficient to prove two databases or two ERPNext installs behave identically, so they key nothing that grants a pass.
- **Execution traces are a selection aid, not a proof.** Recorded executed-code sets (as in `pytest-testmon`) may choose which laws run first or which to run in the edit tier. They never justify reusing a PR-tier pass: a trace cannot show what a newly registered hook, queue worker or native dependency will execute next time.
- The nightly tier ignores all caches.

### 6. Permanent regression fixtures

Every confirmed counterexample is shrunk and committed as a deterministic fixture under `tools/verify/fixtures/` with a stable case ID. Fixtures are append-only and run first in every tier. Hypothesis's local example database is a convenience, not the record.

### 7. Backends

One backend interface. Each backend states the strongest assurance level it can award.

| Backend | Use | Tier |
|---|---|---|
| Hypothesis / pytest | Laws over generated worlds | edit, pr |
| Oracle differential | Fast paths and the complete profit query against unmodified ERPNext | pr (fresh) |
| Simulator + fault injection | Concurrency, posting, locks | nightly |
| Mutation testing (`mutmut`, `cargo-mutants`) | Measure whether laws catch generated defects | nightly |
| Static (pyright strict on money modules, Semgrep, no-float-money lint) | Whole bug classes | edit |
| TLC / Apalache (TLA+) | Lock protocol, background posting queue, Dirty Range invalidation | nightly |
| Kani | Real Rust code in the native client | nightly |
| Lean | Algebraic facts: discount allocation sums exactly, Clean Set A additivity, invalidation completeness over an abstract model | nightly |

Every TLA+ or Lean model must have **conformance tests**: the same operation traces run through the model and the real code, with matching results. Model proof and sampled code conformance are reported as **separate** claims (§8).

### 8. Assurance levels and the generated report

Each claim carries exactly one level, the integration tree it was verified at (§13), its scope and its predicates.

| Level | Meaning |
|---|---|
| Proven (model) | Machine-checked proof about a named model. Says nothing about code by itself. |
| Model conformance (sampled) | N traces run through model and code with matching results; seeds and trace generator stated |
| Model-checked (bounded) | Exhaustive within stated bounds |
| Tested | N examples, seeds and covered classes stated (§4) |
| Observed in production | Reconciled dates, counts and discrepancies (§14). A probabilistic bound is published only if §14's conditions hold. |
| Assumed | Trust base: ERPNext Oracle, MariaDB, Python `Decimal`, the kernel and trusted launcher |
| Unverified | Claimed but not checked |

`verify report` generates the assurance case from the registry and stored evidence. It is never hand-written, so it cannot drift from what is checked. Every claim is stated as "on the checked cases, under these predicates", never as a blanket guarantee.

### 9. Kernel self-verification

The kernel is part of the trust base, so it is tested independently of any domain pack:

- **Pinned canaries.** A frozen corpus of deliberately defective implementations, each with a stable case ID, that each law family must catch. If a canary survives, the run fails with exit 3. Canaries are judge-side files (§10).
- Mutation testing of the kernel itself in the nightly tier (from increment 6).
- Self-tests for frozen-ID accounting, vacuity detection, fail-closed exits, cache-eligibility rules and determinism.

A canary kill requires an observed false predicate through `ctx.check` or `ctx.check_equal`. Framework and world exceptions are execution errors. Autoloop's property and differential guards also require the same law to pass on its declared clean world before marking the lesson guarded. See the [verification assurance assessment](../verification-assurance.md) for reproduced failures and remaining trust assumptions.

### 10. Judge-side changes and the `allow-rule-edit` label

**Scope is behavior, not law files.** A base-owned **judge inventory** lists every component whose change can alter a verdict:

- kernel, registry, verdict and exit logic, trusted launcher
- laws, fixtures, fixture loaders, canaries, coverage-class declarations
- generators, `World` implementations, Oracle and bench adapters, shared helpers
- pytest/Hypothesis collection configuration (`conftest.py`, plugins, settings profiles)

Adding new laws, fixtures or canaries needs no label. Any other change to an inventory path (edit, removal, rename, mode change), on **any** PR including ordinary unenrolled PRs, fails CI unless the PR carries the existing **`allow-rule-edit`** label. Authentication reuses the guard's label-event check explicitly: the label must be applied by the owner, as a label event after the last push. The guard's broader policy-path rule that also admits qualifying owner-authored commits does **not** apply here. Strict owner review is not required. The label makes weakening **explicit and visible**; it is not meant to stop a determined adversary.

**Weakening report.** When the label is present, CI runs **both** the base judge and the candidate judge against the **same frozen base corpus** (base fixtures, base canaries, base controls) keyed by stable case IDs, and posts a per-cell comparison:

- every case that the base judge killed and the candidate judge does not (lost kill);
- every case missing, skipped, errored or timed out under the candidate judge;
- every removed or narrowed coverage obligation;
- every claim whose level dropped.

Comparing only against the candidate's own corpus is not permitted, because removing a canary together with the assertion that killed it would show zero lost kills. Every labelled change is appended to a permanent log with its reason and the report digest. Increment 2 uses pinned canaries; mutation-derived cells join the matrix in increment 6.

### 11. Tiers, isolation and budgets

| Tier | Budget | Runs | Trigger |
|---|---|---|---|
| edit | under 10 s, offline | static checks, fixtures, offline laws (cache-eligible) | Claude Code hook, pre-push |
| pr | minutes, bench + Oracle | required laws, fresh differential laws | CI, autoloop gate |
| nightly | hours | full uncached run, mutation, simulator + faults, TLC, Kani, Lean, production reconciliation | schedule |

**Isolation.** Transaction rollback is not an isolation mechanism for anything that touches posting, because a background worker (ADR-0008) can commit after the test transaction rolls back and contaminate the next example. For increment 3:

- **One serialized Oracle lane.** Bench-backed laws run one at a time.
- **A disposable site with isolated job state**: its own database and its own queue/Redis namespace, so no other worker can drain or inject jobs.
- **Verified reset.** Before reuse, the lane checks that the site matches its reset fingerprint and that its queues are empty; otherwise it is rebuilt.
- Each law declares whether it needs a bench. Offline laws run in parallel without a bench.

Additional bench parallelism is enabled only after measuring per-lane memory and reset time on the 2 GiB / 2 vCPU host and recording a budget. Budgets cover wall time and memory. Exhaustion yields inconclusive (§4).

### 12. Output contract

- Pass: one line, e.g. `verify: 142 laws pass (reused 131, ran 11) 38s`.
- Fail: law ID, shrunk counterexample (about 10 lines) and a replay command.
- Full logs, histories and evidence go to files referenced by digest, opened only on demand.
- Machine consumers read a JSON verdict: `{verdict, exit, tier, binding{...}, required_ids[], results[{id, level, result, covered_classes, evidence_sha256, fresh|reused}], weakened[], inconclusive[]}`. `binding` is defined in §13.

### 13. Autoloop integration and the trusted launcher

The kernel and autoloop remain separate packages. **An optimizer must not own its judge.** The dependency is one-way: autoloop calls the kernel; the kernel knows nothing about autoloop. The kernel also runs without autoloop: in hooks, plain CI, nightly against production and in other projects.

**Trusted launcher.**

- A launcher materialized from **base** blobs by `trusted_tooling.py` starts every PR-tier run. It verifies a **judge manifest**: a digest over every judge-inventory path (§10), all judge-side pack dependencies, and the pinned tool versions. A mismatch fails closed.
- Approved shard overlays under `tools/` never overlay judge-inventory paths. Changing those needs `allow-rule-edit` (§10).
- The candidate's application code is installed and exercised in a **separate process** from the judge. The judge session never imports candidate `conftest.py`, plugins or test modules.
- **Candidate-added laws** run in a second, separate session with IDs namespaced to the candidate. They cannot share, shadow or deselect a base ID; a collision fails the run. Their results are reported independently and can only add failures, never satisfy a required base ID.

**Binding.** Evidence binds to the obligation it serves (ADR-0005 `verify()`), not to a pair of SHAs. The JSON `binding` records: repository, run and PR; the **actual integration tree** digest; trusted tooling and judge manifest digests; frozen contract revision and digest; obligation; and, for stacked runs, the ADR-0010 review identity and parent pins. After a parent landing, retarget or refresh, previous evidence for a different integration tree is invalid; the launcher reruns, and base-dependent gates are rechecked against live refs.

**Bootstrap.** The PR that first enables the kernel gate (increment 3) cannot be judged by a base judge that does not exist yet. It is judged by the existing gates, carries `allow-rule-edit`, and its merge commit becomes the first base judge. From then on, every PR is judged by its base.

**Weak spots feed the loop.** Nightly surviving mutants, vacuous or low-coverage laws and claims at `Unverified` become work items for autoloop's self-improvement (ADR-0005), so the loop improves verification as well as the product.

### 14. Production reconciliation

The same laws run read-only against production every night: the complete profit query against the Oracle, stock ledger against GL, cash collected against payments recorded. Discrepancies fail loudly and become fixtures once reproduced. Posting paths carry runtime contracts that halt rather than corrupt the books.

The report states **reconciled dates, counts and discrepancies**. It publishes a probabilistic bound (for example "rule of three") only when all of these are stated: the precise failure event, the sampling population, and a defensible independence assumption. Thirty days that share one valuation configuration are not thirty independent trials of a defect that only that configuration triggers.

### 15. Validation of the specification

Verification only checks code against laws. An accountant reviews the law catalog in plain language, and an independent adversarial reviewer (a different model or person) tries to break each claim. Findings become laws or explicit assumptions.

## Increments

1. **Kernel core and pass contract.** Registry with stable IDs, frozen required-ID accounting, non-vacuous coverage counting, exit-code contract (§4), determinism controls, JSON and one-line output, pinned canaries and kernel self-tests. Offline; no bench.
2. **Judge-side change control.** Judge inventory and manifest, `allow-rule-edit` enforcement on all PRs using the guard's label-event authentication, frozen-base-corpus weakening report, permanent log.
3. **ERPNext/Khitmee pack and gate.** Serialized Oracle lane on a disposable site with isolated job state and verified reset; Oracle adapter over `fast_verify.py` plus fresh `perf_parity.py --require-db`; first laws: double entry, stock conservation, complete-query differential; trusted launcher, candidate-law session, binding; bootstrap PR.
4. **Result reuse.** Wire offline laws into the ADR-0005 check cache; execution traces for edit-tier selection; nightly uncached run.
5. **Worlds at scale.** Stateful shop-day generators, simulator, fault injection, history checking.
6. **Heavier backends.** Mutation testing (adds cells to the kill matrix), TLC for locks / posting / Dirty Range, generated assurance report.
7. **Proof backends.** Kani for the Rust client, Lean for the algebraic facts, each with conformance tests.
8. **Production.** Nightly read-only reconciliation and runtime contracts.

## Consequences

- One place states what has been checked, at which level, against which integration tree, under which predicates.
- New checks cost a few lines of law, not a new tool. Routine verification costs no tokens.
- On the checked cases and predicates, a change that alters a financial result fails the gate. Cases and predicates nobody wrote are not covered; the report's `Unverified` and coverage sections make that visible.
- The kernel and trusted launcher join the trust base. Canaries, self-tests and kernel mutation testing keep that trust earned.
- PR-tier Oracle parity always costs a fresh bench run. That is the price of not trusting fingerprints that cannot prove equivalence.
- One serialized bench lane limits PR-tier throughput until parallel lanes are measured to fit the 2 GiB host.
- The `allow-rule-edit` label relies on visibility rather than prevention. A labelled weakening is still possible, but never silent and never unreported.

## Rejected alternatives

- **Each agent writes its own checks.** Rejected: repeated token cost, inconsistent rigor, no unified assurance statement.
- **Merge the kernel into autoloop.** Rejected: the optimizer would own its judge, and the kernel could not be reused outside autoloop.
- **A separate kernel verdict cache keyed by execution traces.** Rejected after audit: traces cannot predict newly reachable code, and the live fingerprint cannot prove Oracle equivalence. ADR-0005's closed-input cache is reused instead.
- **Transaction rollback for world isolation.** Rejected: background posting workers commit outside the test transaction.
- **Strict owner review for every judge-side edit.** Rejected by the owner as too costly. Replaced by the label, the frozen-corpus weakening report and the permanent log.
- **Lean in the foundation.** Deferred: proofs are about models, are expensive for agents to write and need conformance tests to say anything about code.
- **A custom test runner.** Rejected: pytest and Hypothesis are mature; a smaller kernel is a smaller trust base.

## Open questions

- Exact disposable-site mechanism on the bench (template restore vs. snapshot) and its reset time at the 2 GiB budget.
- Which coverage classes each law family must declare as required.
- Whether production reconciliation runs on the production host or against a nightly replica.
