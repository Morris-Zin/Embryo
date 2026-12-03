# ADR 0009 candidate on the 2 GiB guest

Run the control with `--profile 2gb-guest --with-khitmee-ops --with-sale-posting`.
Add `--with-write-admission` to select the candidate. Keep the ADR 0008 site flag
and 100-row cutoff identical across arms. The write cap defaults to 2. Export
`KHITMEE_VOUCHER_WRITE_CAP=3` before startup for the isolated cap-3 arm. Compare
the control against isolated cap 2 first, then compare the two isolated caps.
Warm cashier search after each restore or migration. The route smoke script
expects `EXPECT_WRITE_ADMISSION=1` on candidate runs.

With `qualify_2gb.sh`, set `SEASONAL_BACKGROUND_SALE_MIN_LINES=100` for both
`--runtime-profile adr0009-control` and `--runtime-profile adr0009-write-admission`
to select the queued comparison. The supervisor sets and verifies the site flag
before k6 starts. The default cutoff is 0, and `--steady-rate` always sets it to 0.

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
| MariaDB | 544 | 544 |
| Cashier | 416 | 240 |
| Counter read | — | 224 |
| Sale posting | 256 | 192 |
| General backend | 224 | 208 |
| General/export queue | 256 | 256 |
| Scheduler | 96 | 88 |
| Redis cache and queue | 96 | 96 |
| Websocket | 72 | 72 |
| nginx | 24 | 16 |
| **Steady-state total** | **1,984** | **1,936** |
| **Reserve within 2,048 MiB** | **64** | **112** |
| Startup configurator | 64 | 64 |
| **Sum including configurator** | **2,048** | **2,000** |

Restoring the provisional budget to 544 MiB for MariaDB moves 32 MiB from
cashier, 16 MiB from general HTTP, and 8 MiB each from scheduler and nginx.
The 320 MiB InnoDB buffer pool stays in place.

Cap-2 diagnostics with the pinned fixture and 125 mixed vouchers per minute
measured the following DB cgroup pressure totals. The paced export diagnostic
ran ten minutes of mixed traffic.

| DB ceiling MiB | Guest peak MiB | DB peak MiB | DB ceiling events | DB PSI some / full ms | Directly reclaimed pages |
| ---: | ---: | ---: | ---: | ---: | ---: |
| 480 | 1,659.9 | 480.0 | 319 | 6.00 / 5.05 | 14,084 |
| 544 | 1,722.8 | 536.6 | 0 | 0.64 / 0.32 | 0 |
| 544, paced export | 1,726.4 | 540.5 | 0 | 4.49 / 3.21 | 0 |

The diagnostics recorded zero swap, OOM kills, container restarts and
InnoDB buffer-pool wait-free stalls. The paced export was still running at
its 600-second deadline. Memory fit through export completion remains
unverified. For the timed comparison, stop on swap, OOM, restarts, MariaDB
ceiling events, DB PSI materially above the diagnostic, or guest usage
reaching 1.85 GiB. The 2 GiB parent slice remains authoritative.
