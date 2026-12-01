# ADR 0010 — Stacked runs and mergeability preflight

**Status** Accepted (owner: "no1 is a must", 2026-11-29)  
**Date** 2026-11-29  
**Baseline** origin/main at c991ac15

## Context

PR #19 targeted main at c7b1e0c but recorded its integration commit 4d94c71 as its base. Its branch carried both its own checkpoint and PR #17's checkpoint. Fourteen review rounds could establish code quality without ever satisfying either base identity or checkpoint cardinality. Deleting the inherited file changed the reviewed hash. Measuring historical shards from main charged them for their parent's work. PR #21 exposed a second transition when its target branch merged. The owner ultimately disabled the main ruleset to integrate the stack.

## Decision

Introduce an opt-in, versioned stack contract. Bind B to its repository, PR, run ID, final target ref and a direct parent identified by repository, PR number, reviewed head SHA and optional run ID. Publish these fields through the existing authenticated owner contract. Resolve ancestors recursively from their authenticated declarations. Reject cycles, missing objects, ambiguous ownership and cross-repository edges in version one. A parent without a run may contribute ordinary code but cannot introduce an unauthenticated checkpoint. Changing the pin requires a contract amendment.

Keep three identities. The live base binding names the actual PR target ref and tip. The scope anchor is the pinned parent head from which B branched. The review identity binds the run, contract digest, tree-hash algorithm, candidate code hash and B's scoped change digest (both sides' paths, modes and object IDs). Never accept a candidate-supplied integration commit as an anchor. For an existing integration merge verify that its tree equals a clean trusted merge of its recorded parents, attribute each parent independently and include B-side changes made before that merge. Ambiguous attribution requires replaying B's commits on the pin.

B may target A's branch or main during development. Doctor permits review with an open, declared, verified dependency, but marks merge readiness pending. Require the parent PR's live head to equal its pin. Before landing B, verify GitHub's merged PR identity, final head, target and landing commit reachable from the final target. For a nested stack repeat this proof through the chain. A closed unmerged or repinned parent blocks promotion.

On parent merge, a trusted reconciliation worker finds open dependent PRs by authenticated contract, retargets each to its final target if necessary and invokes stack-aware refresh-base. Re-read live refs after retarget. Replay B's independently attributed delta on the actual landing tree and current target, including for squash and rebase merges. Require clean application and equality with the proposed integration tree. Conflicts or unequal results require explicit reconciliation and fresh verification. Preserve immutable shard attempt endpoints and compare each attempt against its recorded start on B's lineage after removing only verified parent contributions. Check the aggregate B delta against the contract as well. Never subtract a list of filenames shared with A. B's later edits to those files still count.

Refresh uses expected old base, head and contract digest, records old/new bindings and proof in checkpoint history, and updates the branch with a lease. Retry from observed state after interruption. A duplicate event is a no-op. Keep the existing pending-amendment restriction. Preserve code-review verdicts, resolved findings and tree-bound shard evidence only for identical review identity and unchanged shard inputs. Recompute the integrated tree and invalidate affected evidence when it changes. Always rerun base-dependent safeguards, external check runs and final integrity against current refs. Reacquire SHA-specific attestations, GitHub approvals required by branch policy and applicable owner labels after a push. Recheck labels and rules after retarget even without a push. Recompute ready_to_merge only after all live obligations pass.

### Checkpoint integrity

Discover exactly one active checkpoint by authenticated B identity and canonical path. Inventory the entire runs directory before excluding it from the versioned code hash (including B's self-referential checkpoint). Validate B's state and evidence separately under existing trusted transition and contract checks. For every other entry require exact path, mode and blob equality to the trusted target or verified pinned dependency, including expected presence. Reject unexplained adds, edits, deletes, renames, unsafe types and collisions. Reject conflicting parent inventories. Keep all other framework files in the normal hash under existing rules. Without this independent inventory, an attacker could conceal a fabricated run or overwrite another run's audit history. Apply identical inventory and digest logic in local, shard and trusted final verification.

### Doctor

Expose read-only autoloop doctor --pr N in the CLI and invoke the same evaluator from trusted CI preflight and the review-request transition. Collect a coherent live snapshot, paginate GitHub results and recheck base/head before reporting. Use trusted default-branch code and configuration. Never execute candidate code with the collector's credentials. Extract shared gate predicates so pre-review checks do not require a completed review. Emit stable check ID, stage, observed and expected values, and a concrete repair with actual PR, path, SHA or check context substituted.

| Condition | Repair shown |
|---|---|
| Missing or extra active checkpoint or inventory mismatch | Name the expected B path and each differing entry with its trusted source for restoration. |
| Base or dependency mismatch | Name the correct target, parent pin and refresh-base invocation, or require authenticated amendment for a changed parent. |
| Contract absent or stale | Identify the contract issue, expected digest and owner publication step. |
| Scope violation | Identify shard, attempt endpoints and both paths of a rename. Revert the change or publish an approved scope amendment. |
| Missing owner authorization | Identify the trusted owner label and last push. Require owner-approved and the applicable allow-rule-edit or allow-auto-merge according to existing predicates. Use label events, actor and current presence. |
| Unproducible required check | Inspect effective target rulesets and branch protection, required context and app, workflow triggers, filters and job conditions. Name the missing producer or mismatched context and the workflow correction. |
| Required thread resolution | Query all threads, list unresolved thread links and request resolution and a fresh run. Identify required review counts or restrictions that the configured workflow cannot satisfy. |

Return nonzero for structural failure or inaccessible evidence, including unreadable effective rules. Name the missing API permission. Report future reviews, candidate CI results and final-push labels as pending with their due stage. A pending obligation becomes blocking at its due stage. Doctor cannot predict a later push, new thread or policy change. Run it again before readiness and in final integrity. Trigger reconciliation on dependency closure, target edits, synchronization and relevant authorization changes, with manual retry for missed events.

## Migration and acceptance

Absent a versioned stack contract, retain the legacy selector, hash, refresh-base invalidation and gate verdict. Add paired golden tests for old checkpoints. Migration of an in-flight stack requires owner publication, verified pins and independent recomputation from the original review inputs. Carry evidence only if equivalence can be proved for its original binding. Otherwise collect new evidence once. Keep the old history.

Use real temporary Git repositories and recorded GitHub responses in integration_tests. Construct main, A with checkpoint, independent B commits, the #19-style merge of A into B, and B's checkpoint with main as PR base. Assert both original legacy failures independently. Declare A, pass review preflight, block merge, then merge A, refresh and pass final integrity with both checkpoints intact and zero additional code reviews for an equivalent tree. Repeat with B targeting A as in #21. Exercise merge, squash and rebase landings, same-path B edits, conflicts, unrelated main advances, malicious checkpoint edits, stale labels, absent check producers, unresolved threads, partial API results and repeated or racing refreshes. Assert exact repair IDs and stage-specific outcomes.

## Phase 2b enforcement (issue #22)

Keep advisory decisions isolated from legacy exits. Emit one structured observation per obligation alongside SHADOW-DIVERGENCE, including agreements, errors and missing evidence. Record run, PR, head, obligation, verifier version, both verdicts, reason and trusted CI artifact link. Deduplicate retries by those identities. Publish a weekly per-check table on #22 with distinct eligible runs, coverage, both divergence directions, adjudicated defects, false blocks and unresolved cases. An owner reviews evidence and records disposition.

Proposed promotion threshold per check and version: 20 distinct consecutive eligible real runs with complete observations, at least two independently confirmed defects accepted by legacy, zero false blocks and zero unexplained divergences or verifier errors. Count each defect once. Sparse evidence extends observation. Require regression fixtures for each confirmed defect and explicit owner approval on #22. Enable one check at a time behind a trusted switch. Revert it to advisory on a confirmed false block and restart qualification after a semantic change.

## Implementation shards

Paths below are relative to tools/autoloop unless otherwise indicated. Freeze shard 1's typed interfaces and fixtures first, then implement shards 2–5 concurrently.

| Shard | Owned files | Interface and acceptance tests |
|---|---|---|
| 1. Shared model | New stack_model.py and test_stack_model.py | Define immutable Dependency, Binding, ReviewIdentity, Snapshot and Finding records, canonical serialization and version dispatch. Test legacy decoding, malformed pins and deterministic digests. |
| 2. Git proofs and integrity | guard.py, new stack_proof.py and test_stack_proof.py | Resolve verified scope, checkpoint inventory and review identity from snapshot and Git objects. Expose pure gate predicates for doctor. Test overlapping paths, forged metadata and all landing strategies. |
| 3. Lifecycle | state.py, new stack_refresh.py and test_stack_refresh.py | Consume proof and binding, plan retarget/replay, apply leased refresh and invalidate evidence by binding. Test interrupted transitions, stale leases and duplicate events. |
| 4. Preflight and commands | cli.py, new doctor.py and test_doctor.py | Collect snapshot, evaluate findings, render repairs and wire doctor, review requests and refresh dispatch. Test permissions, pagination, label timing, rules and stage exits. |
| 5. Trusted CI and acceptance | .github/workflows/autoloop-gate.yml at repo root, new dependency-event workflow, integration_tests/ and new shadow_report.py | Invoke shared CLI, schedule reconciliation, publish shadow observations and aggregate per-check counts. Exercise incident fixtures, trust isolation, final-gate parity and deduplication. |
