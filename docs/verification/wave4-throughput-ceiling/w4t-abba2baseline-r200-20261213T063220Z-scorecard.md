# Seasonal acceptance scorecard: w4t-abba2baseline-r200-20261213T063220Z

## Feature qualification

| Feature | Status |
|---|---|
| cashier qualification | NO-GO |
| manager summary | SKIP |
| issue #2 detail pagination | SKIP |
| issue #2 full-year export | SKIP |
| overall seasonal qualification | NOT RUN (cashier-only mode; manager gates intentionally skipped) |
| cashier-only verdict | NO-GO |

## Gates

| Gate | Status | Observed | Threshold | Detail |
|---|---|---|---|---|
| Real cashier-only discovery | PASS | login + counter search | must pass before mutation |  |
| Authorized exact distinct actor users | PASS | cashier=cashier@seasonal.invalid | cashier, two summary readers, detail reader and export requester are distinct non-administrator users |  |
| Explicit YTD and full-year windows | PASS | year_to_date=2026-01-01..2026-11-26; full_year=2025-11-27..2026-11-26 | manager events must declare year_to_date; export events must declare a >=365-date full_year window |  |
| Offered/started/completed/rejected/dropped accounting | FAIL | started 1997; bounded integer schedule total 2000..2008; completed 1992; rejected 5; unknown 0; dropped_iterations 37; unaccounted 0 | started events exactly match one endpoint-bounded integer schedule; one matching terminal outcome per start; dropped = 0 | baseline: minute 9 purchase_invoicex50: started 9, integer schedule 10; minute 9 purchase_receiptx50: started 9, integer schedule 10; minute 9 salex10: started 117, integer schedule 120; minute 9 salex50: started 31, integer schedule 32; k6 reported 37 dropped iterations; the generator must not drop offered load |
| Approved per-minute voucher mix | FAIL |  | each logical minute exactly matches one endpoint-bounded integer schedule candidate | baseline: minute 9 purchase_invoicex50: started 9, integer schedule 10; minute 9 purchase_receiptx50: started 9, integer schedule 10; minute 9 salex10: started 117, integer schedule 120; minute 9 salex50: started 31, integer schedule 32 |
| Approved margin/recovery offered rates | FAIL | baseline: 2x regular=176.0/min contention=2.0/min | baseline/recovery 176/min, margin 1.25x baseline, overload above baseline | baseline: duration 600s, expected 3600s |
| Cashier submit-to-confirmation p95 | FAIL | baseline/sale/10-lines: 4319.0 ms (n=1200); baseline/sale/50-lines: 5188.0 ms (n=318); baseline/sale/200-lines: 10339.0 ms (n=79); baseline/transfer: 5404.0 ms (n=197); baseline/purchase_receipt: 5338.0 ms (n=99); baseline/purchase_invoice: 8310.0 ms (n=99); margin/sale/10-lines: no data (n=0); margin/sale/50-lines: no data (n=0); margin/sale/200-lines: no data (n=0); margin/transfer: no data (n=0); margin/purchase_receipt: no data (n=0); margin/purchase_invoice: no data (n=0); recovery/sale/10-lines: no data (n=0); recovery/sale/50-lines: no data (n=0); recovery/sale/200-lines: no data (n=0); recovery/transfer: no data (n=0); recovery/purchase_receipt: no data (n=0); recovery/purchase_invoice: no data (n=0) | p95 < 1500 ms | failed groups: baseline/sale/10-lines, baseline/sale/50-lines, baseline/sale/200-lines, baseline/transfer, baseline/purchase_receipt, baseline/purchase_invoice, margin/sale/10-lines, margin/sale/50-lines, margin/sale/200-lines, margin/transfer, margin/purchase_receipt, margin/purchase_invoice, recovery/sale/10-lines, recovery/sale/50-lines, recovery/sale/200-lines, recovery/transfer, recovery/purchase_receipt, recovery/purchase_invoice |
| Synchronous voucher posting | PASS | 0 asynchronous acceptances | all vouchers use synchronous posting |  |
| Six-shop hot-stock contention | FAIL | baseline: 11 minute(s) | every minute has six simultaneous shop sales and one transfer sharing hot stock | margin: no contention burst; recovery: no contention burst |
| Cashier search p95 | FAIL | baseline/all: 3594.0 ms (n=1573); margin/all: no data (n=0); recovery/all: no data (n=0) | p95 < 300 ms | failed groups: baseline/all, margin/all, recovery/all |
| Independent database correctness | PASS | started 1997; confirmed 1992; unknown 0; retried confirmations 8; lost acks 4 | no lost/duplicate/ledger defects |  |
| Lost-acknowledgement retry identity | PASS | 4 verified retry confirmation(s) returned the original voucher | sales/transfers resubmit idempotently in flight; purchases start read-only recovery in flight; both must return the original voucher |  |
| Baseline/margin/recovery workflow completion | FAIL | 99 purchase receipt/invoice pair(s) started | no core-phase rejection/unknown; every receipt workflow starts its linked invoice | baseline: 6 cashier rejection(s), 0 unknown voucher(s) |
| Overload failure induced | FAIL | no cashier rejection or SLA breach observed | at least one cashier target must fail under overload | Increase overload multipliers/durations; surviving the maximum step does not prove recovery. |
| Recovery within 2 minutes | FAIL | 0 rejection(s); voucher p95 no data; search p95 no data | no restart and core SLAs recovered within 2 minutes |  |
| Container OOM/restart evidence | PASS | oom=0, docker_oom=0, restarts=0 | 0 OOM kills, 0 restarts |  |
| Manager warm summary p95 | SKIP | managers disabled | p95 < 500 ms |  |
| Issue #2 detail pagination | SKIP | managers disabled | pages honored; first 50 p95 < 2000 ms |  |
| Issue #2 full-year export | SKIP | export disabled | at least one verified CSV export |  |
| Comparable manager output hashes | SKIP | managers disabled | summary/detail/export hashes required |  |

## Offered voucher mix by segment

| Segment | Started / offered | Type breakdown |
|---|---|---|
| baseline | 1997 / 2000..2008 | purchase_invoicex50 100..100, purchase_receiptx50 100..100, salex10 1200..1207, salex200 80..80, salex50 320..320, transferx50 200..201 |

## Container memory, OOM and restart evidence

| Container | Peak cgroup MiB | Limit MiB | OOM kills | OOM events | Restarts | Docker OOM |
|---|---:|---:|---:|---:|---:|---|
| khitmee-w4-throughput-backend-1 | 169.0 | 256.0 | 0 | 0 | 0 | no |
| khitmee-w4-throughput-db-1 | 290.5 | 384.0 | 0 | 0 | 0 | no |
| khitmee-w4-throughput-frontend-1 | 8.3 | 16.0 | 0 | 0 | 0 | no |
| khitmee-w4-throughput-khitmee-edge-1 | 23.1 | 128.0 | 0 | 0 | 0 | no |
| khitmee-w4-throughput-khitmee-scheduler-1 | 2.4 | 32.0 | 0 | 0 | 0 | no |
| khitmee-w4-throughput-redis-cache-1 | 40.0 | 40.0 | 0 | 0 | 0 | no |
| khitmee-w4-throughput-redis-queue-1 | 9.8 | 24.0 | 0 | 0 | 0 | no |

## Login/session lifecycle

login begins: 1; login completions: 1; failed/incomplete: 0
login HTTP cost total/p50/p95: 1532.0 ms / 1532.0 ms / 1532.0 ms
Desk bootstrap cost total/p50/p95: 1893.0 ms / 1893.0 ms / 1893.0 ms
combined login+bootstrap total/p50/p95: 3425.0 ms / 3425.0 ms / 3425.0 ms
session lifecycle: one authenticated SID/CSRF pair per active k6 VU actor; cached across iterations until that client is reinitialized or login fails

## Request attribution: nginx to Gunicorn

`estimated dispatch/entry` is nginx upstream response time minus Gunicorn service duration. It includes proxy dispatch/transport and worker admission wait; it is not a true nginx upstream_queue_time.

**COLLECTION FAILED:** no nginx attribution rows match the run-scoped request-id prefix; cashier_submit: nginx rows cover 0/2020 k6 requests, below 0.95; cashier_submit: joined rows cover 0/2020 k6 requests, below 0.95; login/bootstrap: nginx rows cover 0/3 k6 requests, below 0.95; login/bootstrap: joined rows cover 0/3 k6 requests, below 0.95; manager_detail: missing or zero k6 request denominator; manager_export: missing or zero k6 request denominator; manager_summary: missing or zero k6 request denominator; search: nginx rows cover 0/1575 k6 requests, below 0.95; search: joined rows cover 0/1575 k6 requests, below 0.95; nginx attribution rows lack parseable first/last timestamps; nginx attribution log missing, unreadable, or contains no upstream rows

| Endpoint class | Requests | Joined | nginx response p50/p95 ms | Gunicorn service p50/p95 ms | Est. dispatch/entry p50/p95 ms |
|---|---:|---:|---:|---:|---:|

Attribution join counts: nginx=0, gunicorn=0, joined=0, nginx-only=0.

### Redis command deltas

| Redis | Command | Calls | Total ms | Avg ms |
|---|---|---:|---:|---:|
| cache | unlink | 99914 | 244.4 | 0.002 |
| cache | set | 21784 | 188.8 | 0.009 |
| cache | get | 41443 | 120.5 | 0.003 |
| cache | hget | 2644 | 14.6 | 0.006 |
| cache | evalsha | 55 | 2.9 | 0.052 |
| cache | lpush | 252 | 2.7 | 0.011 |
| cache | del | 54 | 1.0 | 0.019 |
| cache | hset | 29 | 0.6 | 0.019 |
| queue | publish | 24735 | 7.8 | 0.000 |
| queue | ping | 99 | 0.1 | 0.001 |
| queue | info | 1 | 0.1 | 0.065 |
| queue | client|setinfo | 2 | 0.0 | 0.006 |

### InnoDB row-lock deltas

```json
{
  "row_lock_time_avg_ms_end": 581.0,
  "row_lock_time_max_ms_end": 6440.0,
  "row_lock_time_ms_delta": 498446.0,
  "row_lock_waits_delta": 857
}
```

## Independent verifier

```json
{
  "by_type": {
    "purchase_invoice": {
      "confirmed": 99,
      "duplicates": 0,
      "found": 99,
      "missing": 0,
      "started": 99,
      "unknown": 0
    },
    "purchase_receipt": {
      "confirmed": 99,
      "duplicates": 0,
      "found": 99,
      "missing": 0,
      "started": 99,
      "unknown": 0
    },
    "sale": {
      "confirmed": 1597,
      "duplicates": 0,
      "found": 1597,
      "missing": 5,
      "started": 1602,
      "unknown": 0
    },
    "transfer": {
      "confirmed": 197,
      "duplicates": 0,
      "found": 197,
      "missing": 0,
      "started": 197,
      "unknown": 0
    }
  },
  "completed": 1992,
  "lost_ack_observed": 4,
  "passed": true,
  "reconciled_completed": 2,
  "rejected": 5,
  "retried_completed": 8,
  "run_prefix": "K6S-f461d92c82-",
  "started": 1997,
  "unknown": 0
}
```
