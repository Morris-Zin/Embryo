# Seasonal acceptance scorecard: w5t-abba3baseline-r200-20261213T150519Z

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
| Offered/started/completed/rejected/dropped accounting | FAIL | started 2005; bounded integer schedule total 2000..2008; completed 2005; rejected 0; unknown 0; dropped_iterations 11; unaccounted 0 | started events exactly match one endpoint-bounded integer schedule; one matching terminal outcome per start; dropped = 0 | baseline: minute 9 salex10: started 118, integer schedule 120; k6 reported 11 dropped iterations; the generator must not drop offered load |
| Approved per-minute voucher mix | FAIL |  | each logical minute exactly matches one endpoint-bounded integer schedule candidate | baseline: minute 9 salex10: started 118, integer schedule 120 |
| Approved margin/recovery offered rates | FAIL | baseline: 2x regular=176.0/min contention=2.0/min | baseline/recovery 176/min, margin 1.25x baseline, overload above baseline | baseline: duration 600s, expected 3600s |
| Cashier submit-to-confirmation p95 | FAIL | baseline/sale/10-lines: 1376.0 ms (n=1204); baseline/sale/50-lines: 2064.0 ms (n=320); baseline/sale/200-lines: 4526.0 ms (n=80); baseline/transfer: 3580.0 ms (n=201); baseline/purchase_receipt: 7516.0 ms (n=100); baseline/purchase_invoice: 7246.0 ms (n=100); margin/sale/10-lines: no data (n=0); margin/sale/50-lines: no data (n=0); margin/sale/200-lines: no data (n=0); margin/transfer: no data (n=0); margin/purchase_receipt: no data (n=0); margin/purchase_invoice: no data (n=0); recovery/sale/10-lines: no data (n=0); recovery/sale/50-lines: no data (n=0); recovery/sale/200-lines: no data (n=0); recovery/transfer: no data (n=0); recovery/purchase_receipt: no data (n=0); recovery/purchase_invoice: no data (n=0) | p95 < 1500 ms | failed groups: baseline/sale/50-lines, baseline/sale/200-lines, baseline/transfer, baseline/purchase_receipt, baseline/purchase_invoice, margin/sale/10-lines, margin/sale/50-lines, margin/sale/200-lines, margin/transfer, margin/purchase_receipt, margin/purchase_invoice, recovery/sale/10-lines, recovery/sale/50-lines, recovery/sale/200-lines, recovery/transfer, recovery/purchase_receipt, recovery/purchase_invoice |
| Synchronous voucher posting | PASS | 0 asynchronous acceptances | all vouchers use synchronous posting |  |
| Six-shop hot-stock contention | FAIL | baseline: 11 minute(s) | every minute has six simultaneous shop sales and one transfer sharing hot stock | margin: no contention burst; recovery: no contention burst |
| Cashier search p95 | FAIL | baseline/all: 723.0 ms (n=1592); margin/all: no data (n=0); recovery/all: no data (n=0) | p95 < 300 ms | failed groups: baseline/all, margin/all, recovery/all |
| Independent database correctness | PASS | started 2005; confirmed 2005; unknown 0; retried confirmations 4; lost acks 4 | no lost/duplicate/ledger defects |  |
| Lost-acknowledgement retry identity | PASS | 4 verified retry confirmation(s) returned the original voucher | sales/transfers resubmit idempotently in flight; purchases start read-only recovery in flight; both must return the original voucher |  |
| Baseline/margin/recovery workflow completion | PASS | 100 purchase receipt/invoice pair(s) started | no core-phase rejection/unknown; every receipt workflow starts its linked invoice |  |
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
| baseline | 2005 / 2000..2008 | purchase_invoicex50 100..100, purchase_receiptx50 100..100, salex10 1200..1207, salex200 80..80, salex50 320..320, transferx50 200..201 |

## Container memory, OOM and restart evidence

| Container | Peak cgroup MiB | Limit MiB | OOM kills | OOM events | Restarts | Docker OOM |
|---|---:|---:|---:|---:|---:|---|
| khitmee-w5-ceiling-backend-1 | 169.0 | 256.0 | 0 | 0 | 0 | no |
| khitmee-w5-ceiling-db-1 | 292.7 | 384.0 | 0 | 0 | 0 | no |
| khitmee-w5-ceiling-frontend-1 | 8.4 | 16.0 | 0 | 0 | 0 | no |
| khitmee-w5-ceiling-khitmee-edge-1 | 22.3 | 128.0 | 0 | 0 | 0 | no |
| khitmee-w5-ceiling-khitmee-scheduler-1 | 2.2 | 32.0 | 0 | 0 | 0 | no |
| khitmee-w5-ceiling-redis-cache-1 | 24.1 | 40.0 | 0 | 0 | 0 | no |
| khitmee-w5-ceiling-redis-queue-1 | 21.0 | 24.0 | 0 | 0 | 0 | no |

## Login/session lifecycle

login begins: 1; login completions: 1; failed/incomplete: 0
login HTTP cost total/p50/p95: 1166.0 ms / 1166.0 ms / 1166.0 ms
Desk bootstrap cost total/p50/p95: 1294.0 ms / 1294.0 ms / 1294.0 ms
combined login+bootstrap total/p50/p95: 2460.0 ms / 2460.0 ms / 2460.0 ms
session lifecycle: one authenticated SID/CSRF pair per active k6 VU actor; cached across iterations until that client is reinitialized or login fails

## Request attribution: nginx to Gunicorn

`estimated dispatch/entry` is nginx upstream response time minus Gunicorn service duration. It includes proxy dispatch/transport and worker admission wait; it is not a true nginx upstream_queue_time.

**COLLECTION FAILED:** no nginx attribution rows match the run-scoped request-id prefix; cashier_submit: nginx rows cover 0/2013 k6 requests, below 0.95; cashier_submit: joined rows cover 0/2013 k6 requests, below 0.95; login/bootstrap: nginx rows cover 0/3 k6 requests, below 0.95; login/bootstrap: joined rows cover 0/3 k6 requests, below 0.95; manager_detail: missing or zero k6 request denominator; manager_export: missing or zero k6 request denominator; manager_summary: missing or zero k6 request denominator; search: nginx rows cover 0/1593 k6 requests, below 0.95; search: joined rows cover 0/1593 k6 requests, below 0.95; nginx attribution rows lack parseable first/last timestamps; nginx attribution log missing, unreadable, or contains no upstream rows

| Endpoint class | Requests | Joined | nginx response p50/p95 ms | Gunicorn service p50/p95 ms | Est. dispatch/entry p50/p95 ms |
|---|---:|---:|---:|---:|---:|

Attribution join counts: nginx=0, gunicorn=0, joined=0, nginx-only=0.

### Redis command deltas

| Redis | Command | Calls | Total ms | Avg ms |
|---|---|---:|---:|---:|
| cache | unlink | 82827 | 201.5 | 0.002 |
| cache | set | 21533 | 184.0 | 0.009 |
| cache | get | 38410 | 105.9 | 0.003 |
| cache | hget | 2456 | 13.8 | 0.006 |
| cache | lpush | 233 | 2.5 | 0.011 |
| cache | evalsha | 34 | 1.6 | 0.046 |
| cache | hset | 30 | 0.3 | 0.011 |
| cache | del | 33 | 0.2 | 0.005 |
| queue | publish | 18603 | 5.7 | 0.000 |
| queue | ping | 99 | 0.1 | 0.001 |
| queue | info | 1 | 0.1 | 0.057 |
| queue | client|setinfo | 2 | 0.0 | 0.001 |

### InnoDB row-lock deltas

```json
{
  "row_lock_time_avg_ms_end": 390.0,
  "row_lock_time_max_ms_end": 4336.0,
  "row_lock_time_ms_delta": 239166.0,
  "row_lock_waits_delta": 613
}
```

## Independent verifier

```json
{
  "by_type": {
    "purchase_invoice": {
      "confirmed": 100,
      "duplicates": 0,
      "found": 100,
      "missing": 0,
      "started": 100,
      "unknown": 0
    },
    "purchase_receipt": {
      "confirmed": 100,
      "duplicates": 0,
      "found": 100,
      "missing": 0,
      "started": 100,
      "unknown": 0
    },
    "sale": {
      "confirmed": 1604,
      "duplicates": 0,
      "found": 1604,
      "missing": 0,
      "started": 1604,
      "unknown": 0
    },
    "transfer": {
      "confirmed": 201,
      "duplicates": 0,
      "found": 201,
      "missing": 0,
      "started": 201,
      "unknown": 0
    }
  },
  "completed": 2005,
  "lost_ack_observed": 4,
  "passed": true,
  "reconciled_completed": 2,
  "rejected": 0,
  "retried_completed": 4,
  "run_prefix": "K6S-b1945b9cb9-",
  "started": 2005,
  "unknown": 0
}
```
