# ADR 0009 candidate on the 2 GiB guest

Run the control with `--profile 2gb-guest --with-khitmee-ops --with-sale-posting`.
Add `--with-write-admission` to select the candidate. Keep the ADR 0008 site flag
and 100-row cutoff identical across arms. The write cap defaults to 2. Export
`KHITMEE_VOUCHER_WRITE_CAP=3` before startup for the isolated cap-3 arm. Compare
the control against isolated cap 2 first, then compare the two isolated caps.
Warm cashier search after each restore or migration. The route smoke script
expects `EXPECT_WRITE_ADMISSION=1` on candidate runs.

## Routing and admission

| Request | Candidate upstream | Admission |
| --- | --- | --- |
| Voucher submit and Desk `savedocs` POST | Cashier, one preloaded worker with three threads | 2 site-wide write slots by default, or 3 |
| Item search GET | Counter read, one preloaded gthread worker with two threads | 1 search slot |
| Purchase Receipt and Purchase Invoice resource list/document GET | Counter read | 1 recovery slot |
| Durable sale status GET | Counter read | 1 status slot |
| Export enqueue POST | General backend, existing long-queue handoff | 1 shared export slot |
| Export status/download GET | General backend | Same export slot, plus 4 requests/s per client with burst 4 |
| Other general and login requests | General backend | Existing limits |

The three read classes share a two-request ceiling so they fit the two upstream
threads. Export classes cover both the current RPC names and the compatibility
aliases used by the seasonal driver. One site-wide export request in flight
bounds HTTP work while leaving the native authorization, snapshot checks, and
per-user/filter enqueue deduplication in place. Use one full-year export job in
the experiment. The five-second driver polling interval fits the rate limit,
including its immediate follow-up after the first status probe. The export
class has independent nginx admission from general and voucher traffic. It
shares the general backend and can still wait for a manager request. nginx
error logs record the rejecting zone when a limit returns 429.

## Configured memory ceilings

| Service | Control MiB | Candidate MiB |
| --- | ---: | ---: |
| MariaDB | 544 | 480 |
| Cashier | 416 | 272 |
| Counter read | — | 224 |
| Sale posting | 256 | 192 |
| General backend | 224 | 224 |
| General/export queue | 256 | 256 |
| Scheduler | 96 | 96 |
| Redis cache and queue | 96 | 96 |
| Websocket | 72 | 72 |
| nginx | 24 | 24 |
| **Steady-state total** | **1,984** | **1,936** |
| **Reserve within 2,048 MiB** | **64** | **112** |
| Startup configurator | 64 | 64 |
| **Sum including configurator** | **2,048** | **2,000** |

The cashier ceiling is 22 MiB above the sum of the supplied 103 MiB master and
147 MiB worker RSS peaks. The posting ceiling is 23 MiB above the 169 MiB
cgroup peak recorded in the interim results. RSS sums can double-count shared
pages. Keep the 96 MiB combined Redis ceilings with a supplied aggregate peak
around 50 MiB. The 224 MiB read ceiling follows the search analysis, which
reports 166–199 MiB for a backend-like service and estimates about 7 MiB for
the search catalog.

The 480 MiB DB ceiling leaves 165 MiB over the supplied 315 MiB peak and
retains the 320 MiB buffer pool. Interim timed runs also recorded MariaDB
cgroup peaks at 544 MiB and whole-guest peaks up to 1,618 MiB. The lower DB
ceiling is an experiment setting with that discrepancy unresolved. Check
proportional memory and cgroup peaks together, including memory events at the
DB ceiling, export, worker replacement, and guest reserve. Stop on memory
pressure, swap, OOM, restart, or guest usage reaching the search study's
1.85 GiB stop line. The 2 GiB parent slice remains authoritative.
