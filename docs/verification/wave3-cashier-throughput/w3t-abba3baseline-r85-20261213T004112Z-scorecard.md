# Seasonal acceptance scorecard: w3t-abba3baseline-r85-20261213T004112Z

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
| Offered/started/completed/rejected/dropped accounting | FAIL | started 854; bounded integer schedule total 853..854; completed 854; rejected 0; unknown 0; dropped_iterations 8; unaccounted 0 | started events exactly match one endpoint-bounded integer schedule; one matching terminal outcome per start; dropped = 0 | k6 reported 8 dropped iterations; the generator must not drop offered load |
| Approved per-minute voucher mix | PASS | baseline: regular=749, contention=9 | each logical minute exactly matches one endpoint-bounded integer schedule candidate |  |
| Approved margin/recovery offered rates | FAIL | baseline: 0.85x regular=74.8/min contention=0.85/min | baseline/recovery 74.8/min, margin 1.25x baseline, overload above baseline | baseline: duration 600s, expected 3600s |
| Cashier submit-to-confirmation p95 | FAIL | baseline/sale/10-lines: 7164.0 ms (n=514); baseline/sale/50-lines: 8283.0 ms (n=136); baseline/sale/200-lines: 4868.0 ms (n=34); baseline/transfer: 7830.0 ms (n=86); baseline/purchase_receipt: 2415.0 ms (n=42); baseline/purchase_invoice: 1171.0 ms (n=42); margin/sale/10-lines: no data (n=0); margin/sale/50-lines: no data (n=0); margin/sale/200-lines: no data (n=0); margin/transfer: no data (n=0); margin/purchase_receipt: no data (n=0); margin/purchase_invoice: no data (n=0); recovery/sale/10-lines: no data (n=0); recovery/sale/50-lines: no data (n=0); recovery/sale/200-lines: no data (n=0); recovery/transfer: no data (n=0); recovery/purchase_receipt: no data (n=0); recovery/purchase_invoice: no data (n=0) | p95 < 1500 ms | failed groups: baseline/sale/10-lines, baseline/sale/50-lines, baseline/sale/200-lines, baseline/transfer, baseline/purchase_receipt, margin/sale/10-lines, margin/sale/50-lines, margin/sale/200-lines, margin/transfer, margin/purchase_receipt, margin/purchase_invoice, recovery/sale/10-lines, recovery/sale/50-lines, recovery/sale/200-lines, recovery/transfer, recovery/purchase_receipt, recovery/purchase_invoice |
| Synchronous voucher posting | PASS | 0 asynchronous acceptances | all vouchers use synchronous posting |  |
| Six-shop hot-stock contention | FAIL | baseline: 9 minute(s) | every minute has six simultaneous shop sales and one transfer sharing hot stock | margin: no contention burst; recovery: no contention burst |
| Cashier search p95 | FAIL | baseline/all: 6749.0 ms (n=672); margin/all: no data (n=0); recovery/all: no data (n=0) | p95 < 300 ms | failed groups: baseline/all, margin/all, recovery/all |
| Independent database correctness | PASS | started 854; confirmed 854; unknown 0; retried confirmations 4; lost acks 4 | no lost/duplicate/ledger defects |  |
| Lost-acknowledgement retry identity | PASS | 4 verified retry confirmation(s) returned the original voucher | sales/transfers resubmit idempotently in flight; purchases start read-only recovery in flight; both must return the original voucher |  |
| Baseline/margin/recovery workflow completion | PASS | 42 purchase receipt/invoice pair(s) started | no core-phase rejection/unknown; every receipt workflow starts its linked invoice |  |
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
| baseline | 854 / 853..854 | purchase_invoicex50 42..42, purchase_receiptx50 42..42, salex10 513..514, salex200 34..34, salex50 136..136, transferx50 86..86 |

## Container memory, OOM and restart evidence

| Container | Peak cgroup MiB | Limit MiB | OOM kills | OOM events | Restarts | Docker OOM |
|---|---:|---:|---:|---:|---:|---|
| khitmee-w3-cashier-backend-1 | 160.0 | 256.0 | 0 | 0 | 0 | no |
| khitmee-w3-cashier-db-1 | 281.7 | 384.0 | 0 | 0 | 0 | no |
| khitmee-w3-cashier-frontend-1 | 7.0 | 16.0 | 0 | 0 | 0 | no |
| khitmee-w3-cashier-khitmee-edge-1 | 29.5 | 128.0 | 0 | 0 | 0 | no |
| khitmee-w3-cashier-khitmee-scheduler-1 | 1.4 | 32.0 | 0 | 0 | 0 | no |
| khitmee-w3-cashier-redis-cache-1 | 25.2 | 40.0 | 0 | 0 | 0 | no |
| khitmee-w3-cashier-redis-queue-1 | 11.2 | 24.0 | 0 | 0 | 0 | no |

## Login/session lifecycle

login begins: 1; login completions: 1; failed/incomplete: 0
login HTTP cost total/p50/p95: 1148.0 ms / 1148.0 ms / 1148.0 ms
Desk bootstrap cost total/p50/p95: 1315.0 ms / 1315.0 ms / 1315.0 ms
combined login+bootstrap total/p50/p95: 2463.0 ms / 2463.0 ms / 2463.0 ms
session lifecycle: one authenticated SID/CSRF pair per active k6 VU actor; cached across iterations until that client is reinitialized or login fails

## Request attribution: nginx to Gunicorn

`estimated dispatch/entry` is nginx upstream response time minus Gunicorn service duration. It includes proxy dispatch/transport and worker admission wait; it is not a true nginx upstream_queue_time.

**COLLECTION FAILED:** no nginx attribution rows match the run-scoped request-id prefix; cashier_submit: nginx rows cover 0/862 k6 requests, below 0.95; cashier_submit: joined rows cover 0/862 k6 requests, below 0.95; login/bootstrap: nginx rows cover 0/3 k6 requests, below 0.95; login/bootstrap: joined rows cover 0/3 k6 requests, below 0.95; manager_detail: missing or zero k6 request denominator; manager_export: missing or zero k6 request denominator; manager_summary: missing or zero k6 request denominator; search: nginx rows cover 0/673 k6 requests, below 0.95; search: joined rows cover 0/673 k6 requests, below 0.95; nginx attribution rows lack parseable first/last timestamps; nginx attribution log missing, unreadable, or contains no upstream rows

| Endpoint class | Requests | Joined | nginx response p50/p95 ms | Gunicorn service p50/p95 ms | Est. dispatch/entry p50/p95 ms |
|---|---:|---:|---:|---:|---:|

Attribution join counts: nginx=0, gunicorn=0, joined=0, nginx-only=0.

### Redis command deltas

| Redis | Command | Calls | Total ms | Avg ms |
|---|---|---:|---:|---:|
| cache | set | 9097 | 55.9 | 0.006 |
| cache | unlink | 26636 | 54.6 | 0.002 |
| cache | get | 15022 | 29.7 | 0.002 |
| cache | hget | 915 | 4.1 | 0.004 |
| cache | lpush | 84 | 0.7 | 0.008 |
| cache | hset | 30 | 0.3 | 0.009 |
| cache | ping | 101 | 0.1 | 0.001 |
| cache | info | 1 | 0.1 | 0.055 |
| queue | publish | 4832 | 1.5 | 0.000 |
| queue | ping | 99 | 0.1 | 0.001 |
| queue | info | 1 | 0.0 | 0.048 |
| queue | client|setinfo | 2 | 0.0 | 0.001 |

### InnoDB row-lock deltas

```json
{
  "row_lock_time_avg_ms_end": 164.0,
  "row_lock_time_max_ms_end": 1024.0,
  "row_lock_time_ms_delta": 26076.0,
  "row_lock_waits_delta": 159
}
```

## Independent verifier

```json
{
  "by_type": {
    "purchase_invoice": {
      "confirmed": 42,
      "duplicates": 0,
      "found": 42,
      "missing": 0,
      "started": 42,
      "unknown": 0
    },
    "purchase_receipt": {
      "confirmed": 42,
      "duplicates": 0,
      "found": 42,
      "missing": 0,
      "started": 42,
      "unknown": 0
    },
    "sale": {
      "confirmed": 684,
      "duplicates": 0,
      "found": 684,
      "missing": 0,
      "started": 684,
      "unknown": 0
    },
    "transfer": {
      "confirmed": 86,
      "duplicates": 0,
      "found": 86,
      "missing": 0,
      "started": 86,
      "unknown": 0
    }
  },
  "completed": 854,
  "lost_ack_observed": 4,
  "passed": true,
  "reconciled_completed": 2,
  "rejected": 0,
  "retried_completed": 4,
  "run_prefix": "K6S-18f97a56ad-",
  "started": 854,
  "unknown": 0
}
```
