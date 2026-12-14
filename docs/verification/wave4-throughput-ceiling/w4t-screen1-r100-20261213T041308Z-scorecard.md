# Seasonal acceptance scorecard: w4t-screen1-r100-20261213T041308Z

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
| Offered/started/completed/rejected/dropped accounting | PASS | started 1007; bounded integer schedule total 1000..1008; completed 1007; rejected 0; unknown 0; dropped_iterations no data; unaccounted 0 | started events exactly match one endpoint-bounded integer schedule; one matching terminal outcome per start; dropped = 0 |  |
| Approved per-minute voucher mix | PASS | baseline: regular=880, contention=11 | each logical minute exactly matches one endpoint-bounded integer schedule candidate |  |
| Approved margin/recovery offered rates | FAIL | baseline: 1x regular=88.0/min contention=1.0/min | baseline/recovery 88/min, margin 1.25x baseline, overload above baseline | baseline: duration 600s, expected 3600s |
| Cashier submit-to-confirmation p95 | FAIL | baseline/sale/10-lines: 268.0 ms (n=606); baseline/sale/50-lines: 675.0 ms (n=160); baseline/sale/200-lines: 236.0 ms (n=40); baseline/transfer: 969.0 ms (n=101); baseline/purchase_receipt: 2121.0 ms (n=50); baseline/purchase_invoice: 1089.0 ms (n=50); margin/sale/10-lines: no data (n=0); margin/sale/50-lines: no data (n=0); margin/sale/200-lines: no data (n=0); margin/transfer: no data (n=0); margin/purchase_receipt: no data (n=0); margin/purchase_invoice: no data (n=0); recovery/sale/10-lines: no data (n=0); recovery/sale/50-lines: no data (n=0); recovery/sale/200-lines: no data (n=0); recovery/transfer: no data (n=0); recovery/purchase_receipt: no data (n=0); recovery/purchase_invoice: no data (n=0) | p95 < 1500 ms | failed groups: baseline/purchase_receipt, margin/sale/10-lines, margin/sale/50-lines, margin/sale/200-lines, margin/transfer, margin/purchase_receipt, margin/purchase_invoice, recovery/sale/10-lines, recovery/sale/50-lines, recovery/sale/200-lines, recovery/transfer, recovery/purchase_receipt, recovery/purchase_invoice |
| Synchronous voucher posting | PASS | 0 asynchronous acceptances | all vouchers use synchronous posting |  |
| Six-shop hot-stock contention | FAIL | baseline: 11 minute(s) | every minute has six simultaneous shop sales and one transfer sharing hot stock | margin: no contention burst; recovery: no contention burst |
| Cashier search p95 | FAIL | baseline/all: 59.0 ms (n=800); margin/all: no data (n=0); recovery/all: no data (n=0) | p95 < 300 ms | failed groups: margin/all, recovery/all |
| Independent database correctness | PASS | started 1007; confirmed 1007; unknown 0; retried confirmations 4; lost acks 4 | no lost/duplicate/ledger defects |  |
| Lost-acknowledgement retry identity | PASS | 4 verified retry confirmation(s) returned the original voucher | sales/transfers resubmit idempotently in flight; purchases start read-only recovery in flight; both must return the original voucher |  |
| Baseline/margin/recovery workflow completion | PASS | 50 purchase receipt/invoice pair(s) started | no core-phase rejection/unknown; every receipt workflow starts its linked invoice |  |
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
| baseline | 1007 / 1000..1008 | purchase_invoicex50 50..50, purchase_receiptx50 50..50, salex10 600..606, salex200 40..40, salex50 160..161, transferx50 100..101 |

## Container memory, OOM and restart evidence

| Container | Peak cgroup MiB | Limit MiB | OOM kills | OOM events | Restarts | Docker OOM |
|---|---:|---:|---:|---:|---:|---|
| khitmee-w4-throughput-backend-1 | 157.1 | 256.0 | 0 | 0 | 0 | no |
| khitmee-w4-throughput-db-1 | 278.0 | 384.0 | 0 | 0 | 0 | no |
| khitmee-w4-throughput-frontend-1 | 7.5 | 16.0 | 0 | 0 | 0 | no |
| khitmee-w4-throughput-khitmee-edge-1 | 25.4 | 128.0 | 0 | 0 | 0 | no |
| khitmee-w4-throughput-khitmee-scheduler-1 | 7.5 | 32.0 | 0 | 0 | 0 | no |
| khitmee-w4-throughput-redis-cache-1 | 33.8 | 40.0 | 0 | 0 | 0 | no |
| khitmee-w4-throughput-redis-queue-1 | 10.4 | 24.0 | 0 | 0 | 0 | no |

## Login/session lifecycle

login begins: 1; login completions: 1; failed/incomplete: 0
login HTTP cost total/p50/p95: 1181.0 ms / 1181.0 ms / 1181.0 ms
Desk bootstrap cost total/p50/p95: 1278.0 ms / 1278.0 ms / 1278.0 ms
combined login+bootstrap total/p50/p95: 2459.0 ms / 2459.0 ms / 2459.0 ms
session lifecycle: one authenticated SID/CSRF pair per active k6 VU actor; cached across iterations until that client is reinitialized or login fails

## Request attribution: nginx to Gunicorn

`estimated dispatch/entry` is nginx upstream response time minus Gunicorn service duration. It includes proxy dispatch/transport and worker admission wait; it is not a true nginx upstream_queue_time.

**COLLECTION FAILED:** no nginx attribution rows match the run-scoped request-id prefix; cashier_submit: nginx rows cover 0/1015 k6 requests, below 0.95; cashier_submit: joined rows cover 0/1015 k6 requests, below 0.95; login/bootstrap: nginx rows cover 0/3 k6 requests, below 0.95; login/bootstrap: joined rows cover 0/3 k6 requests, below 0.95; manager_detail: missing or zero k6 request denominator; manager_export: missing or zero k6 request denominator; manager_summary: missing or zero k6 request denominator; search: nginx rows cover 0/801 k6 requests, below 0.95; search: joined rows cover 0/801 k6 requests, below 0.95; nginx attribution rows lack parseable first/last timestamps; MariaDB InnoDB row-lock start snapshot failed or returned no rows; nginx attribution log missing, unreadable, or contains no upstream rows

| Endpoint class | Requests | Joined | nginx response p50/p95 ms | Gunicorn service p50/p95 ms | Est. dispatch/entry p50/p95 ms |
|---|---:|---:|---:|---:|---:|

Attribution join counts: nginx=0, gunicorn=0, joined=0, nginx-only=0.

### Redis command deltas

| Redis | Command | Calls | Total ms | Avg ms |
|---|---|---:|---:|---:|
| cache | set | 10696 | 75.6 | 0.007 |
| cache | unlink | 31710 | 72.0 | 0.002 |
| cache | get | 17679 | 38.9 | 0.002 |
| cache | hget | 1077 | 5.7 | 0.005 |
| cache | lpush | 100 | 1.0 | 0.010 |
| cache | hset | 26 | 0.3 | 0.010 |
| cache | info | 1 | 0.2 | 0.162 |
| cache | ping | 100 | 0.1 | 0.001 |
| queue | publish | 5752 | 1.8 | 0.000 |
| queue | info | 1 | 0.2 | 0.176 |
| queue | ping | 100 | 0.1 | 0.001 |
| queue | client|setinfo | 2 | 0.0 | 0.001 |

### InnoDB row-lock deltas

```json
{
  "row_lock_time_avg_ms_end": 261.0,
  "row_lock_time_max_ms_end": 1053.0,
  "row_lock_time_ms_delta": 34517.0,
  "row_lock_waits_delta": 132
}
```

## Independent verifier

```json
{
  "by_type": {
    "purchase_invoice": {
      "confirmed": 50,
      "duplicates": 0,
      "found": 50,
      "missing": 0,
      "started": 50,
      "unknown": 0
    },
    "purchase_receipt": {
      "confirmed": 50,
      "duplicates": 0,
      "found": 50,
      "missing": 0,
      "started": 50,
      "unknown": 0
    },
    "sale": {
      "confirmed": 806,
      "duplicates": 0,
      "found": 806,
      "missing": 0,
      "started": 806,
      "unknown": 0
    },
    "transfer": {
      "confirmed": 101,
      "duplicates": 0,
      "found": 101,
      "missing": 0,
      "started": 101,
      "unknown": 0
    }
  },
  "completed": 1007,
  "lost_ack_observed": 4,
  "passed": true,
  "reconciled_completed": 2,
  "rejected": 0,
  "retried_completed": 4,
  "run_prefix": "K6S-b4a199a07c-",
  "started": 1007,
  "unknown": 0
}
```
