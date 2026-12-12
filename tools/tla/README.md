# TLA+ models

Model checks for the parts of Khitmee where ordering, retries, crashes and locks decide correctness (ADR 0012 §4). Tests and property laws sample executions. TLC explores every interleaving of a small bounded model, so it finds the rare schedule that loses or double-posts a sale.

| Spec | Models | Checked (must hold) | Bug configs (must be caught) |
|---|---|---|---|
| `specs/AutoloopGating.tla` | Autoloop Gate label freshness, validate/publish non-atomicity, commit-scoped green statuses, and label-retraction in `.github/workflows/autoloop-gate.yml` and `tools/autoloop/guard.py` | for enrolled heads, merges consume a currently valid green status whose relied-on owner/auto labels are still fresh at publication; pushes cannot consume stale-head green | `bug-label-retraction`: publishing without the live recheck/retraction latch → the nine-state owner-label race. `bug-auto-label-retraction`: same race for `allow-auto-merge` |
| `specs/BackgroundPosting.tla` | ADR 0008 background posting in `api/sale_posting.py`: accept, wake-up, dispatch, claim with fence token and lease, post, crash, retry with backoff, lease expiry, escalation, duplicate/lost delivery | no sale is posted twice; every accepted sale ends posted or stays recoverable (liveness under fairness) | `bug-no-fence`: commit without the fence check → double post. `bug-skip-expired`: recovery ignores expired claims → lost sale |
| `specs/StockLocks.tla` | ADR 0003 stock locks in `api/stock_locks.py`: vouchers lock every (item, warehouse) bin they touch, in one global order | no two writers hold one bin; no deadlock | `bug-unordered`: unordered acquisition → deadlock. `bug-skip-lock`: a writer that skips its lock → two writers in a bin |
| `specs/SteadySeriesReservations.tla` | `qualification_series.py` persists each exclusive reservation before the protected runner may restore. An admitted failed or interrupted slot remains consumed. | at most one start per slot, acceptance requires every slot sealed | `bug-volatile-reservation` starts before persistence, `bug-retry-failed-slot` recycles a failure, `bug-count-failure` qualifies with a failed slot |

Each spec's header maps its actions to the Python functions it abstracts. When those functions change, update the spec in the same PR.

## Running

```
python tools/tla/check.py              # every spec and config
python tools/tla/check.py --spec StockLocks
python tools/tla/check.py --spec SteadySeriesReservations
python tools/tla/check.py --spec AutoloopGating
```

The runner needs Java 17+ and downloads `tla2tools.jar` (version and SHA-256 pinned in `check.py`) into `.autoloop/tmp/tla/`. It refuses a jar whose hash differs. For every spec, `<Name>.cfg` must complete successfully and every `<Name>.bug*.cfg` must produce its expected violation with the corresponding TLC exit status. With no Java on PATH the runner exits 2.

### AutoloopGating configurations

Run one configuration directly from the repository root after the pinned jar exists:

```
java -XX:+UseParallelGC -cp .autoloop/tmp/tla/tla2tools-1.7.4.jar tlc2.TLC \
  -workers auto -config tools/tla/specs/AutoloopGating.cfg tools/tla/specs/AutoloopGating.tla
```

`AutoloopGating.cfg` is the fixed implementation model: publish-time recheck plus the unlabeled-event status latch, scoped to enrolled PRs (`ForceEnrolled = TRUE`). `AutoloopGating.ideal.cfg` is the stronger merge-time-recheck design. The `inv-*.cfg` files are focused retraction/freshness checks. Observed results from the 2026-12-06 evidence run. Counts for violated invariants are search-prefix counts and can vary slightly with parallel scheduling; the pinned runner above passed the control and both vacuity bugs:

| Config | Result | States generated | Distinct states |
|---|---|---:|---:|
| `AutoloopGating.cfg` | pass, exit 0 | 2,701,164 | 494,649 |
| `AutoloopGating.ideal.cfg` | pass, exit 0 | 52,446,240 | 8,683,053 |
| `AutoloopGating.inv-owner-forced.cfg` | pass, exit 0 | 4,072 | 987 |
| `AutoloopGating.inv-enrolled-owner.cfg` | pass, exit 0 | 4,072 | 987 |
| `AutoloopGating.inv-auto-retraction.cfg` | pass, exit 0 | 4,072 | 987 |
| `AutoloopGating.inv-green.cfg` | pass, exit 0 | 4,072 | 987 |
| `AutoloopGating.inv-push-stale.cfg` | pass, exit 0 | 2,701,164 | 494,649 |
| `AutoloopGating.bug-label-retraction.cfg` | expected violation, exit 12, nine-state trace | 2,753 | 738 |
| `AutoloopGating.bug-auto-label-retraction.cfg` | expected violation, exit 12 | 3,175 | 860 |
| `AutoloopGating.known-open-owner-nonenrolled.cfg` | expected violation, exit 12 | 1,404 | 625 |
| `AutoloopGating.known-open-critical-nonenrolled.cfg` | expected violation, exit 12 | 1,386 | 512 |
| `AutoloopGating.known-open-native-auto.cfg` | expected violation, exit 12 | 3,837 | 1,319 |

The `known-open-*.cfg` files document policy questions deliberately left outside this fix: owner approval is not universal for non-enrolled PRs, critical-path authorization has the trusted-owner/non-enrolled exceptions, and native GitHub auto-merge is external to this repository. They still violate their named invariants and are not passing controls. The status latch is asynchronous in production: a merge that happens after the final live recheck but before the `unlabeled` webhook writes the failure status remains a small residual race. A synchronize push is different because GitHub required checks are commit-scoped; a green check on the old SHA does not satisfy the new head.

Without a local JDK, use a throwaway container:

```
docker run --rm -v "$PWD:/repo" -w /repo python:3.12-slim \
  bash -c 'apt-get update -qq && apt-get install -y -qq default-jre-headless && python tools/tla/check.py'
```

CI runs the models in the `tla-models` job. fast-check runs only the runner's offline tests (`tools/tla/test_check.py`).

## Adding a model

Add `specs/<Name>.tla`, a passing `specs/<Name>.cfg` and at least one `specs/<Name>.bug-<what>.cfg` that enables the mistake the model guards against. Declare the expected result in each bug config. Use `\* EXPECT_VIOLATION invariant NoDoublePost`, `\* EXPECT_VIOLATION property EventuallyDone`, or `\* EXPECT_VIOLATION deadlock` as appropriate. The passing config must also exercise that check. A bug config for a property must list that single property because TLC can report a temporal violation without naming the property. Keep constants small enough that each config finishes in well under a minute. Attach the model to the lesson it guards with `python tools/autoloop/cli.py guard-attach --lesson <id> --type model_check --ref <Name>`.
