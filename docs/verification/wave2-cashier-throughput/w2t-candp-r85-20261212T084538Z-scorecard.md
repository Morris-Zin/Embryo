# Seasonal acceptance scorecard: w2t-candp-r85-20261212T084538Z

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
| Offered/started/completed/rejected/dropped accounting | PASS | started 172; bounded integer schedule total 172..172; completed 172; rejected 0; unknown 0; dropped_iterations no data; unaccounted 0 | started events exactly match one endpoint-bounded integer schedule; one matching terminal outcome per start; dropped = 0 |  |
| Approved per-minute voucher mix | PASS | baseline: regular=150, contention=2 | each logical minute exactly matches one endpoint-bounded integer schedule candidate |  |
| Approved margin/recovery offered rates | FAIL | baseline: 0.85x regular=74.8/min contention=0.85/min | baseline/recovery 74.8/min, margin 1.25x baseline, overload above baseline | baseline: duration 120s, expected 3600s |
| Cashier submit-to-confirmation p95 | FAIL | baseline/sale/10-lines: 754.0 ms (n=104); baseline/sale/50-lines: 927.0 ms (n=28); baseline/sale/200-lines: 261.0 ms (n=7); baseline/transfer: 4704.0 ms (n=17); baseline/purchase_receipt: 4724.0 ms (n=8); baseline/purchase_invoice: 4852.0 ms (n=8); margin/sale/10-lines: no data (n=0); margin/sale/50-lines: no data (n=0); margin/sale/200-lines: no data (n=0); margin/transfer: no data (n=0); margin/purchase_receipt: no data (n=0); margin/purchase_invoice: no data (n=0); recovery/sale/10-lines: no data (n=0); recovery/sale/50-lines: no data (n=0); recovery/sale/200-lines: no data (n=0); recovery/transfer: no data (n=0); recovery/purchase_receipt: no data (n=0); recovery/purchase_invoice: no data (n=0) | p95 < 1500 ms | failed groups: baseline/transfer, baseline/purchase_receipt, baseline/purchase_invoice, margin/sale/10-lines, margin/sale/50-lines, margin/sale/200-lines, margin/transfer, margin/purchase_receipt, margin/purchase_invoice, recovery/sale/10-lines, recovery/sale/50-lines, recovery/sale/200-lines, recovery/transfer, recovery/purchase_receipt, recovery/purchase_invoice |
| Synchronous voucher posting | PASS | 0 asynchronous acceptances | all vouchers use synchronous posting |  |
| Six-shop hot-stock contention | FAIL | baseline: 2 minute(s) | every minute has six simultaneous shop sales and one transfer sharing hot stock | margin: no contention burst; recovery: no contention burst |
| Cashier search p95 | FAIL | baseline/all: 61.0 ms (n=137); margin/all: no data (n=0); recovery/all: no data (n=0) | p95 < 300 ms | failed groups: margin/all, recovery/all |
| Independent database correctness | PASS | started 172; confirmed 172; unknown 0; retried confirmations 4; lost acks 4 | no lost/duplicate/ledger defects |  |
| Lost-acknowledgement retry identity | PASS | 4 verified retry confirmation(s) returned the original voucher | sales/transfers resubmit idempotently in flight; purchases start read-only recovery in flight; both must return the original voucher |  |
| Baseline/margin/recovery workflow completion | PASS | 8 purchase receipt/invoice pair(s) started | no core-phase rejection/unknown; every receipt workflow starts its linked invoice |  |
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
| baseline | 172 / 172..172 | purchase_invoicex50 8..8, purchase_receiptx50 8..8, salex10 104..104, salex200 7..7, salex50 28..28, transferx50 17..17 |

## Container memory, OOM and restart evidence

| Container | Peak cgroup MiB | Limit MiB | OOM kills | OOM events | Restarts | Docker OOM |
|---|---:|---:|---:|---:|---:|---|
| khitmee-w2-throughput-backend-1 | 167.5 | 256.0 | 0 | 0 | 0 | no |
| khitmee-w2-throughput-db-1 | 274.1 | 384.0 | 0 | 0 | 0 | no |
| khitmee-w2-throughput-frontend-1 | 7.2 | 16.0 | 0 | 0 | 0 | no |
| khitmee-w2-throughput-khitmee-edge-1 | 26.5 | 128.0 | 0 | 0 | 0 | no |
| khitmee-w2-throughput-redis-cache-1 | 29.8 | 40.0 | 0 | 0 | 0 | no |
| khitmee-w2-throughput-redis-queue-1 | 7.4 | 24.0 | 0 | 0 | 0 | no |

## Login/session lifecycle

login begins: 1; login completions: 1; failed/incomplete: 0
login HTTP cost total/p50/p95: 1160.0 ms / 1160.0 ms / 1160.0 ms
Desk bootstrap cost total/p50/p95: 1176.0 ms / 1176.0 ms / 1176.0 ms
combined login+bootstrap total/p50/p95: 2336.0 ms / 2336.0 ms / 2336.0 ms
session lifecycle: one authenticated SID/CSRF pair per active k6 VU actor; cached across iterations until that client is reinitialized or login fails

## Request attribution: nginx to Gunicorn

`estimated dispatch/entry` is nginx upstream response time minus Gunicorn service duration. It includes proxy dispatch/transport and worker admission wait; it is not a true nginx upstream_queue_time.

**COLLECTION FAILED:** no nginx attribution rows match the run-scoped request-id prefix; cashier_submit: nginx rows cover 0/180 k6 requests, below 0.95; cashier_submit: joined rows cover 0/180 k6 requests, below 0.95; login/bootstrap: nginx rows cover 0/3 k6 requests, below 0.95; login/bootstrap: joined rows cover 0/3 k6 requests, below 0.95; manager_detail: missing or zero k6 request denominator; manager_export: missing or zero k6 request denominator; manager_summary: missing or zero k6 request denominator; search: nginx rows cover 0/138 k6 requests, below 0.95; search: joined rows cover 0/138 k6 requests, below 0.95; nginx attribution rows lack parseable first/last timestamps; nginx attribution log missing, unreadable, or contains no upstream rows

| Endpoint class | Requests | Joined | nginx response p50/p95 ms | Gunicorn service p50/p95 ms | Est. dispatch/entry p50/p95 ms |
|---|---:|---:|---:|---:|---:|

Attribution join counts: nginx=0, gunicorn=0, joined=0, nginx-only=0.

### Redis command deltas

| Redis | Command | Calls | Total ms | Avg ms |
|---|---|---:|---:|---:|
| cache | unlink | 14229 | 23.1 | 0.002 |
| cache | set | 2753 | 16.4 | 0.006 |
| cache | get | 4819 | 9.6 | 0.002 |
| cache | hget | 333 | 1.4 | 0.004 |
| cache | evalsha | 16 | 0.5 | 0.034 |
| cache | lpush | 31 | 0.3 | 0.008 |
| cache | hset | 27 | 0.2 | 0.008 |
| cache | script|load | 1 | 0.1 | 0.095 |
| queue | publish | 3952 | 0.9 | 0.000 |
| queue | info | 1 | 0.1 | 0.095 |
| queue | ping | 99 | 0.1 | 0.001 |
| queue | client|setinfo | 2 | 0.0 | 0.000 |

### InnoDB row-lock deltas

```json
{
  "row_lock_time_avg_ms_end": 374.0,
  "row_lock_time_max_ms_end": 1249.0,
  "row_lock_time_ms_delta": 15734.0,
  "row_lock_waits_delta": 42
}
```

## Independent verifier

```json
{
  "by_type": {
    "purchase_invoice": {
      "confirmed": 8,
      "duplicates": 0,
      "found": 8,
      "missing": 0,
      "started": 8,
      "unknown": 0
    },
    "purchase_receipt": {
      "confirmed": 8,
      "duplicates": 0,
      "found": 8,
      "missing": 0,
      "started": 8,
      "unknown": 0
    },
    "sale": {
      "confirmed": 139,
      "duplicates": 0,
      "found": 139,
      "missing": 0,
      "started": 139,
      "unknown": 0
    },
    "transfer": {
      "confirmed": 17,
      "duplicates": 0,
      "found": 17,
      "missing": 0,
      "started": 17,
      "unknown": 0
    }
  },
  "completed": 172,
  "lost_ack_observed": 4,
  "passed": true,
  "reconciled_completed": 2,
  "rejected": 0,
  "retried_completed": 4,
  "run_prefix": "K6S-a435119844-",
  "started": 172,
  "unknown": 0
}
```
