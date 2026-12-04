# TLA+ models

Model checks for the parts of Khitmee where ordering, retries, crashes and locks decide correctness (ADR 0012 §4). Tests and property laws sample executions. TLC explores every interleaving of a small bounded model, so it finds the rare schedule that loses or double-posts a sale.

| Spec | Models | Checked (must hold) | Bug configs (must be caught) |
|---|---|---|---|
| `specs/BackgroundPosting.tla` | ADR 0008 background posting in `api/sale_posting.py`: accept, wake-up, dispatch, claim with fence token and lease, post, crash, retry with backoff, lease expiry, escalation, duplicate/lost delivery | no sale is posted twice; every accepted sale ends posted or stays recoverable (liveness under fairness) | `bug-no-fence`: commit without the fence check → double post. `bug-skip-expired`: recovery ignores expired claims → lost sale |
| `specs/StockLocks.tla` | ADR 0003 stock locks in `api/stock_locks.py`: vouchers lock every (item, warehouse) bin they touch, in one global order | no two writers hold one bin; no deadlock | `bug-unordered`: unordered acquisition → deadlock. `bug-skip-lock`: a writer that skips its lock → two writers in a bin |
| `specs/SteadySeriesReservations.tla` | `qualification_series.py` persists each exclusive reservation before the protected runner may restore. An admitted failed or interrupted slot remains consumed. | at most one start per slot, acceptance requires every slot sealed | `bug-volatile-reservation` starts before persistence, `bug-retry-failed-slot` recycles a failure, `bug-count-failure` qualifies with a failed slot |

Each spec's header maps its actions to the Python functions it abstracts. When those functions change, update the spec in the same PR.

## Running

```
python tools/tla/check.py              # every spec and config
python tools/tla/check.py --spec StockLocks
python tools/tla/check.py --spec SteadySeriesReservations
```

The runner needs Java 17+ and downloads `tla2tools.jar` (version and SHA-256 pinned in `check.py`) into `.autoloop/tmp/tla/`. It refuses a jar whose hash differs. For every spec, `<Name>.cfg` must complete successfully and every `<Name>.bug*.cfg` must produce its expected violation with the corresponding TLC exit status. With no Java on PATH the runner exits 2.

Without a local JDK, use a throwaway container:

```
docker run --rm -v "$PWD:/repo" -w /repo python:3.12-slim \
  bash -c 'apt-get update -qq && apt-get install -y -qq default-jre-headless && python tools/tla/check.py'
```

CI runs the models in the `tla-models` job. fast-check runs only the runner's offline tests (`tools/tla/test_check.py`).

## Adding a model

Add `specs/<Name>.tla`, a passing `specs/<Name>.cfg` and at least one `specs/<Name>.bug-<what>.cfg` that enables the mistake the model guards against. Declare the expected result in each bug config. Use `\* EXPECT_VIOLATION invariant NoDoublePost`, `\* EXPECT_VIOLATION property EventuallyDone`, or `\* EXPECT_VIOLATION deadlock` as appropriate. The passing config must also exercise that check. A bug config for a property must list that single property because TLC can report a temporal violation without naming the property. Keep constants small enough that each config finishes in well under a minute. Attach the model to the lesson it guards with `python tools/autoloop/cli.py guard-attach --lesson <id> --type model_check --ref <Name>`.
