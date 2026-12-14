# Seasonal acceptance scorecard: w4t-screen2-r120-20261213T043148Z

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
| Offered/started/completed/rejected/dropped accounting | PASS | started 1201; bounded integer schedule total 1200..1208; completed 1201; rejected 0; unknown 0; dropped_iterations no data; unaccounted 0 | started events exactly match one endpoint-bounded integer schedule; one matching terminal outcome per start; dropped = 0 |  |
| Approved per-minute voucher mix | PASS | baseline: regular=1057, contention=12 | each logical minute exactly matches one endpoint-bounded integer schedule candidate |  |
| Approved margin/recovery offered rates | FAIL | baseline: 1.2x regular=105.6/min contention=1.2/min | baseline/recovery 105.6/min, margin 1.25x baseline, overload above baseline | baseline: duration 600s, expected 3600s |
| Cashier submit-to-confirmation p95 | FAIL | baseline/sale/10-lines: 433.0 ms (n=721); baseline/sale/50-lines: 718.0 ms (n=192); baseline/sale/200-lines: 354.0 ms (n=48); baseline/transfer: 728.0 ms (n=120); baseline/purchase_receipt: 2849.0 ms (n=60); baseline/purchase_invoice: 2259.0 ms (n=60); margin/sale/10-lines: no data (n=0); margin/sale/50-lines: no data (n=0); margin/sale/200-lines: no data (n=0); margin/transfer: no data (n=0); margin/purchase_receipt: no data (n=0); margin/purchase_invoice: no data (n=0); recovery/sale/10-lines: no data (n=0); recovery/sale/50-lines: no data (n=0); recovery/sale/200-lines: no data (n=0); recovery/transfer: no data (n=0); recovery/purchase_receipt: no data (n=0); recovery/purchase_invoice: no data (n=0) | p95 < 1500 ms | failed groups: baseline/purchase_receipt, baseline/purchase_invoice, margin/sale/10-lines, margin/sale/50-lines, margin/sale/200-lines, margin/transfer, margin/purchase_receipt, margin/purchase_invoice, recovery/sale/10-lines, recovery/sale/50-lines, recovery/sale/200-lines, recovery/transfer, recovery/purchase_receipt, recovery/purchase_invoice |
| Synchronous voucher posting | PASS | 0 asynchronous acceptances | all vouchers use synchronous posting |  |
| Six-shop hot-stock contention | FAIL | baseline: 10 minute(s) | every minute has six simultaneous shop sales and one transfer sharing hot stock | margin: no contention burst; recovery: no contention burst |
| Cashier search p95 | FAIL | baseline/all: 61.0 ms (n=961); margin/all: no data (n=0); recovery/all: no data (n=0) | p95 < 300 ms | failed groups: margin/all, recovery/all |
| Independent database correctness | PASS | started 1201; confirmed 1201; unknown 0; retried confirmations 4; lost acks 4 | no lost/duplicate/ledger defects |  |
| Lost-acknowledgement retry identity | PASS | 4 verified retry confirmation(s) returned the original voucher | sales/transfers resubmit idempotently in flight; purchases start read-only recovery in flight; both must return the original voucher |  |
| Baseline/margin/recovery workflow completion | PASS | 60 purchase receipt/invoice pair(s) started | no core-phase rejection/unknown; every receipt workflow starts its linked invoice |  |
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
| baseline | 1201 / 1200..1208 | purchase_invoicex50 60..60, purchase_receiptx50 60..60, salex10 720..727, salex200 48..48, salex50 192..192, transferx50 120..121 |

## Container memory, OOM and restart evidence

| Container | Peak cgroup MiB | Limit MiB | OOM kills | OOM events | Restarts | Docker OOM |
|---|---:|---:|---:|---:|---:|---|
| khitmee-w4-throughput-backend-1 | 167.9 | 256.0 | 0 | 0 | 0 | no |
| khitmee-w4-throughput-db-1 | 289.6 | 384.0 | 0 | 0 | 0 | no |
| khitmee-w4-throughput-frontend-1 | 8.4 | 16.0 | 0 | 0 | 0 | no |
| khitmee-w4-throughput-khitmee-edge-1 | 24.8 | 128.0 | 0 | 0 | 0 | no |
| khitmee-w4-throughput-khitmee-scheduler-1 | 6.8 | 32.0 | 0 | 0 | 0 | no |
| khitmee-w4-throughput-redis-cache-1 | 23.5 | 40.0 | 0 | 0 | 0 | no |
| khitmee-w4-throughput-redis-queue-1 | 18.4 | 24.0 | 0 | 0 | 0 | no |

## Login/session lifecycle

login begins: 1; login completions: 1; failed/incomplete: 0
login HTTP cost total/p50/p95: 1167.0 ms / 1167.0 ms / 1167.0 ms
Desk bootstrap cost total/p50/p95: 1314.0 ms / 1314.0 ms / 1314.0 ms
combined login+bootstrap total/p50/p95: 2481.0 ms / 2481.0 ms / 2481.0 ms
session lifecycle: one authenticated SID/CSRF pair per active k6 VU actor; cached across iterations until that client is reinitialized or login fails

## Request attribution: nginx to Gunicorn

`estimated dispatch/entry` is nginx upstream response time minus Gunicorn service duration. It includes proxy dispatch/transport and worker admission wait; it is not a true nginx upstream_queue_time.

**COLLECTION FAILED:** no nginx attribution rows match the run-scoped request-id prefix; cashier_submit: nginx rows cover 0/1209 k6 requests, below 0.95; cashier_submit: joined rows cover 0/1209 k6 requests, below 0.95; login/bootstrap: nginx rows cover 0/3 k6 requests, below 0.95; login/bootstrap: joined rows cover 0/3 k6 requests, below 0.95; manager_detail: missing or zero k6 request denominator; manager_export: missing or zero k6 request denominator; manager_summary: missing or zero k6 request denominator; search: nginx rows cover 0/962 k6 requests, below 0.95; search: joined rows cover 0/962 k6 requests, below 0.95; nginx attribution rows lack parseable first/last timestamps; nginx attribution log missing, unreadable, or contains no upstream rows

| Endpoint class | Requests | Joined | nginx response p50/p95 ms | Gunicorn service p50/p95 ms | Est. dispatch/entry p50/p95 ms |
|---|---:|---:|---:|---:|---:|

Attribution join counts: nginx=0, gunicorn=0, joined=0, nginx-only=0.

### Redis command deltas

| Redis | Command | Calls | Total ms | Avg ms |
|---|---|---:|---:|---:|
| cache | unlink | 40037 | 89.2 | 0.002 |
| cache | set | 12898 | 87.9 | 0.007 |
| cache | get | 21452 | 46.4 | 0.002 |
| cache | hget | 1318 | 6.6 | 0.005 |
| cache | lpush | 123 | 1.1 | 0.009 |
| cache | hset | 29 | 0.3 | 0.010 |
| cache | evalsha | 4 | 0.2 | 0.040 |
| cache | script|load | 1 | 0.1 | 0.082 |
| queue | publish | 7713 | 2.3 | 0.000 |
| queue | ping | 100 | 0.1 | 0.001 |
| queue | info | 1 | 0.1 | 0.050 |
| queue | client|setinfo | 2 | 0.0 | 0.001 |

### InnoDB row-lock deltas

```json
{
  "row_lock_time_avg_ms_end": 311.0,
  "row_lock_time_max_ms_end": 1772.0,
  "row_lock_time_ms_delta": 59216.0,
  "row_lock_waits_delta": 190
}
```

## Independent verifier

```json
{
  "by_type": {
    "purchase_invoice": {
      "confirmed": 60,
      "duplicates": 0,
      "found": 60,
      "missing": 0,
      "started": 60,
      "unknown": 0
    },
    "purchase_receipt": {
      "confirmed": 60,
      "duplicates": 0,
      "found": 60,
      "missing": 0,
      "started": 60,
      "unknown": 0
    },
    "sale": {
      "confirmed": 961,
      "duplicates": 0,
      "found": 961,
      "missing": 0,
      "started": 961,
      "unknown": 0
    },
    "transfer": {
      "confirmed": 120,
      "duplicates": 0,
      "found": 120,
      "missing": 0,
      "started": 120,
      "unknown": 0
    }
  },
  "completed": 1201,
  "lost_ack_observed": 4,
  "passed": true,
  "reconciled_completed": 2,
  "rejected": 0,
  "retried_completed": 4,
  "run_prefix": "K6S-52ae901df8-",
  "started": 1201,
  "unknown": 0
}
```
