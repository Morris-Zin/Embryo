# ADR 0011 — Verification kernel: reusable, token-free evidence that the financial system works as intended

**Status** Proposed
**Date** 2026-12-01
**Baseline** origin/main at 01267c87
**Related** ADR-0001 (ERPNext Oracle), ADR-0003 (stock locks), ADR-0005 (frozen evaluator, Tier 0), ADR-0008 (background posting), ADR-0010 (stacked runs, doctor)

## Context

The goal is to show that Khitmee works as intended: money and stock are never created, lost or misreported. "Free of bugs" cannot be proven outright. What can be established is conformance to a written specification, under stated assumptions, with the residual risk quantified. Aviation, nuclear and hardware verification all frame correctness this way: an **assurance case** of claims, each backed by evidence and explicit about its assumptions.

Today correctness evidence is spread across `tools/fast_check.py`, `tools/fast_verify.py` (hash-pinned Oracle cache), `tools/perf_parity.py`, unit tests under `apps/khitmee_ops/khitmee_ops/tests/` and autoloop gates. Each agent that needs a new kind of check tends to rebuild generators, oracle comparisons and reporting. That costs tokens every time, produces inconsistent rigor, and leaves no single statement of what is actually known to be true.

Aggressive performance work (fast gross profit, voucher fast path, background posting, the native client) adds a new place for bugs with every optimization. The thing that makes such optimization safe is an automatic, trusted judge.

## Decision

Build a **verification kernel**: a domain-independent engine that runs **laws** against a **world** and emits **evidence**. Agents write laws, which are small declarative checks. They never rewrite the machinery. Deterministic code (Tier 0 in ADR-0005) executes everything. Tokens are spent only on writing a law or reading a compact failure.

### 1. Layering

```
kernel (domain-free)  ←  domain packs (plugins)  ←  consumers
tools/verify/kernel      verify/packs/erpnext        hooks, CI, nightly,
                         verify/packs/khitmee        autoloop gate backend
```

- The kernel never imports Frappe, ERPNext, Khitmee or autoloop. A `fast_check` rule enforces this.
- A domain pack supplies a `World` (snapshot, apply operation, query oracle, reset), generators and laws. ERPNext/Khitmee is the first pack. The kernel API is kept minimal (`World`, `Law`, `Generator`, `Backend`, `Evidence`) until a second domain exists to shape any generalization.
- The kernel is built on pytest and Hypothesis rather than as a new test runner. It adds only the law registry, the dependency-aware cache, evidence levels, fail-closed verdicts, self-tests and the report. Less kernel code means a smaller trusted base.

### 2. Laws

A law is a named, versioned property with a tier and an assurance level it can earn. Kinds:

- **Invariant:** a conservation law over state. Examples: Σ debit = Σ credit per voucher and per ledger; stock in − stock out = on hand per item and warehouse; stock-ledger value = GL stock account.
- **Inverse / idempotence:** submit then cancel restores every balance; sale then full return yields zero profit; a retried post is recorded once.
- **Differential:** a fast path equals the unmodified ERPNext Oracle on the same input (N-version checking, ADR-0001).
- **Metamorphic:** a transformation that must not change the output. Examples: splitting a basket across invoices preserves profit; reordering same-timestamp invoices preserves totals; renaming a warehouse preserves numbers.
- **Additivity:** the sum of Daily Profit Summary over any day range equals the Oracle over that range.
- **Rounding:** rounding never creates or destroys money beyond the stated precision bound; money is never a float.

Invariants that do not consult the Oracle are required alongside differential laws, so that defects in ERPNext itself are also caught.

### 3. Generators and simulated worlds

Shared stateful generators (Hypothesis `RuleBasedStateMachine`) produce realistic shop days: sales, partial and full returns, backdated entries, valuation-rate changes, multi-UOM items, discounts, precision edges and day/timezone boundaries. A simulator runs a generated sequence on an isolated world and records a full history. A fault injector can kill a worker mid-post, force deadlocks, drop Redis or cut the client–server network. Histories are checked against the laws and, for concurrent paths, for linearizability with an Elle-style checker.

### 4. Fail-closed verdicts

A verdict is `pass`, `fail` or `inconclusive`. Only explicit success is `pass`.

- **Vacuity is failure.** A law that saw zero examples, or whose generator coverage misses a declared required class (for example returns or backdated entries), fails.
- **Exhausted budget is inconclusive,** never pass and never silently skipped.
- **Nondeterminism is a kernel defect.** Seeds, clock and ordering are controlled. A flaky result fails the run and is filed against the kernel or the pack.

### 5. Dependency-aware cache

A cached result is reused only if nothing it depends on has changed. Dependencies are **discovered**, not declared:

- Record the code that actually executed during the law's run, as `pytest-testmon` does. Static import analysis alone is unsound for Frappe because of `hooks.py` doc_events, whitelisted-method overrides and data-driven dispatch.
- The cache key is: executed-code hashes, seeds, a fingerprint of non-code inputs (`hooks.py`, database schema, fixtures, site config, lockfiles, ERPNext version and source hash, precision settings), the generator hashes and the kernel hash.
- Any kernel or generator change invalidates everything.
- Hand-declared `touches` may only add dependencies, never replace discovered ones.
- A nightly run ignores the cache entirely, as a backstop against unsound reuse.

The Oracle cache in `fast_verify.py` already keys on database fingerprint, ERPNext source hash, report, filters, user and precision, and fails closed on mismatch. The kernel reuses it rather than replacing it.

### 6. Permanent regression fixtures

Every confirmed counterexample is shrunk and committed as a deterministic fixture under `verify/fixtures/`. Fixtures are append-only and run first in every tier. Hypothesis's local example database is only a convenience; it is not the record.

### 7. Backends

One backend interface. Each backend states the strongest assurance level it can award.

| Backend | Use | Tier |
|---|---|---|
| Hypothesis / pytest | Laws over generated worlds | edit, pr |
| Oracle differential | Fast paths against unmodified ERPNext | pr |
| Simulator + fault injection | Concurrency, posting, locks | nightly |
| Mutation testing (`mutmut`, `cargo-mutants`) | Measure whether laws catch planted defects | nightly |
| Static (pyright strict on money modules, Semgrep, no-float-money lint) | Whole bug classes | edit |
| TLC / Apalache (TLA+) | Lock protocol, background posting queue, Dirty Range invalidation | nightly |
| Kani | Real Rust code in the native client | nightly |
| Lean | Algebraic facts: discount allocation sums exactly, summary additivity, invalidation completeness over an abstract model | nightly |

Every TLA+ or Lean model must have **conformance tests**: the same operation traces run through the model and the real code, with matching results. Without one, a proof is reported as being about the model only.

### 8. Assurance levels and the generated report

Each claim in the report carries exactly one level, the commit it was verified at and its scope.

| Level | Meaning |
|---|---|
| Proven (model) | Machine-checked proof about a named model, with the conformance test tying it to code |
| Model-checked (bounded) | Exhaustive within stated bounds |
| Tested | N examples, seeds and generator coverage stated |
| Observed in production | Days reconciled with zero discrepancy and the resulting confidence bound (rule of three: zero failures in N independent days bounds the rate below 3/N at 95%) |
| Assumed | Trust base: ERPNext Oracle, MariaDB, Python `Decimal`, the kernel itself |
| Unverified | Claimed but not checked |

`verify report` generates the assurance case from the registry and stored evidence. It is never hand-written, so it cannot drift from what is actually checked.

### 9. Kernel self-verification

The kernel is part of the trust base, so it is tested independently of any domain pack:

- **Planted-bug canaries.** A corpus of deliberately defective implementations that each law family must catch. If a canary survives, the kernel run fails.
- Mutation testing of the kernel itself in the nightly tier.
- Self-tests for vacuity detection, fail-closed handling, cache invalidation and determinism.

### 10. Law changes and the `allow-rule-edit` label

Adding laws or fixtures needs no approval. Editing or removing an existing law, fixture, generator coverage requirement or canary fails CI unless the PR carries the existing **`allow-rule-edit`** label, authenticated as autoloop's guard already does. Strict owner review is not required. The label exists to make weakening **explicit and visible**, not to stop a determined adversary.

When the label is present, CI posts a **weakening report** generated from the canary and mutant kill matrix: which planted defects are no longer caught, which coverage classes shrank, which claims dropped a level. Every labelled weakening is appended to a permanent log with its reason. This reuses the old-gate/new-gate counterexample pattern already proven in `tools/autoloop/proofs/fixtures/removed_assertion/`.

### 11. Tiers, parallelism and budgets

| Tier | Budget | Runs | Trigger |
|---|---|---|---|
| edit | under 10 s, offline | static checks, fixtures, cached laws | Claude Code hook, pre-push |
| pr | minutes, bench + Oracle | affected laws, differential laws | CI, autoloop gate |
| nightly | hours | full uncached run, mutation, simulator + faults, TLC, Kani, Lean, production reconciliation | schedule |

Workers run in parallel. The binding constraint is isolated database state, not CPU: each worker gets its own site, snapshot or rolled-back transaction. Budgets cover wall time and memory, and respect the 2 GiB / 2 vCPU target host.

### 12. Output contract

Output is designed for near-zero token cost:

- Pass: one line, e.g. `verify: 142 laws pass (cache 131, ran 11) 38s`.
- Fail: law name, shrunk counterexample (about 10 lines) and a replay command.
- Full logs, histories and evidence go to files referenced by hash, opened only on demand.
- Machine consumers read a JSON verdict: `{verdict, tier, base, candidate, claims[{id, level, result, evidence_sha256}], weakened[], inconclusive[]}`.

### 13. Autoloop integration

The kernel and autoloop remain separate packages. **An optimizer must not own its judge.**

- The dependency is one-way: autoloop calls the kernel; the kernel knows nothing about autoloop.
- Autoloop invokes `verify run --tier pr --base <sha> --candidate <sha> --json` as a gate backend, alongside its existing integrity and shard checks. The JSON verdict is a Tier 0 result. No model judges it.
- **The judge comes from the base commit.** `trusted_tooling.py` materializes the kernel, existing laws, fixtures and canaries from immutable base blobs. Laws added by the candidate also run, as additional checks only. A candidate cannot alter the code that judges it except through a labelled, reported rule edit.
- **Weak spots feed the loop.** The nightly report's surviving mutants, vacuous or low-coverage laws and claims at `Unverified` become work items for autoloop's self-improvement (ADR-0005), so the loop improves verification as well as the product.
- The kernel runs without autoloop: in hooks, in plain CI, nightly against production and in other projects.

### 14. Production reconciliation

The same laws run read-only against production every night: Daily Profit Summary against the Oracle, stock ledger against the GL, cash collected against payments recorded. Discrepancies fail loudly and are converted into fixtures once reproduced. Posting paths carry runtime contracts that halt rather than corrupt the books.

### 15. Validation of the specification

Verification only checks code against laws. An accountant reviews the law catalog in plain language, and an independent adversarial reviewer (a different model or person) tries to break each claim. Findings become laws or explicit assumptions.

## Increments

1. **Kernel core.** Registry, pytest/Hypothesis integration, fail-closed verdicts, vacuity checks, determinism controls, JSON and one-line output, canary self-tests. Offline; no bench required.
2. **Law-change control.** `allow-rule-edit` enforcement on laws, fixtures and canaries; kill-matrix weakening report; permanent log.
3. **ERPNext/Khitmee pack.** World adapter over the bench, Oracle adapter over `fast_verify.py`, first laws: double entry, stock conservation, Daily Profit Summary equals Oracle. Wire into hooks and the autoloop gate.
4. **Dependency cache.** Executed-code tracking, non-code fingerprint, nightly uncached backstop.
5. **Worlds at scale.** Stateful shop-day generators, simulator, fault injection, history checking.
6. **Heavier backends.** Mutation testing, TLC for locks / posting / Dirty Range, generated assurance report.
7. **Proof backends.** Kani for the Rust client, Lean for the algebraic facts, each with conformance tests.
8. **Production.** Nightly read-only reconciliation and runtime contracts.

## Consequences

- One place states what is known to be true, at which level, at which commit.
- New checks cost a few lines of law, not a new tool. Routine verification costs no tokens.
- Performance optimization becomes safer: any change that alters a financial result is rejected automatically.
- The kernel joins the trust base. Canaries, self-tests and kernel mutation testing exist to keep that trust earned.
- Discovered-dependency caching adds instrumentation overhead in the pr tier. The nightly uncached run trades compute for soundness.
- Isolated database state per worker costs disk and setup time and must fit the 2 GiB host constraints.
- The `allow-rule-edit` label relies on visibility rather than prevention. A labelled weakening is still possible, but never silent.

## Rejected alternatives

- **Each agent writes its own checks.** Rejected: repeated token cost, inconsistent rigor, no unified assurance statement.
- **Merge the kernel into autoloop.** Rejected: the optimizer would own its judge, and the kernel could not be reused outside autoloop.
- **Declared `touches` only.** Rejected: stale cached passes would hide bugs.
- **Strict owner review for every law edit.** Rejected by the owner as too costly. Replaced by the label, the automatic weakening report and the permanent log.
- **Lean in the foundation.** Deferred: proofs are about models, are expensive for agents to write and need conformance tests to mean anything about code.
- **A custom test runner.** Rejected: pytest and Hypothesis are mature; a smaller kernel is a smaller trust base.

## Open questions

- Exact world-isolation mechanism on the bench (separate site, database snapshot or transaction rollback) and its cost at the 2 GiB budget.
- Which coverage classes each law family must declare as required.
- Whether production reconciliation runs on the production host or against a nightly replica.
