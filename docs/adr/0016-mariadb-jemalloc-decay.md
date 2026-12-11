# ADR 0016 — MariaDB jemalloc decay in the 384 MiB envelope

Status: Proposed

## Context

The wave-2 mixed workload runs MariaDB inside a 384 MiB cgroup against an approximately 8.2 GiB database working set. Phase 1 sampled MariaDB at a 356.832 MiB process-RSS peak, while MariaDB's own `MEMORY_USED` accounting after the admission candidate run was only 171.7 MiB. Buffer-pool and per-connection settings therefore did not explain the resident-memory gap: the 96 MiB buffer pool still had free pages after the scan-heavy workload, at most 13 of 18 connections were used, and temporary-table memory growth was small. The gap was allocator-retained or fragmented memory. Cgroup `memory.current` also included reclaimable file cache and could saturate 384 MiB even when process RSS was lower, so cgroup current alone was not evidence of process-memory pressure.

## Decision

Keep jemalloc preloaded for MariaDB and configure faster unused-page return with:

```text
MALLOC_CONF=background_thread:true,dirty_decay_ms:1000,muzzy_decay_ms:0
```

Do not change `innodb-flush-log-at-trx-commit=1`, `innodb-flush-method=O_DIRECT`, the buffer-pool size, temporary-table size, or per-connection buffer sizes as part of this decision. Any later buffer-pool or connection-buffer change needs its own paired measurement.

## Consequences and limits

- Background jemalloc threads spend some CPU returning dirty pages. The paired short allocator arms had nearly identical MariaDB work and request latency, so that cost was not material in the measured envelope.
- Decay cannot reduce memory that is actively allocated by MariaDB; it only returns unused dirty or muzzy pages sooner.
- File cache may still fill otherwise unused cgroup memory. That is reclaimable and must not be confused with anonymous process memory or process RSS.
- Python backend memory is independent and remains governed by its own 256 MiB cgroup.

## Validation

The Phase-2 peak-RAM receipt records the allocator A/B evidence and the full mixed-workload validation. The short paired arms compare the original jemalloc configuration, no jemalloc, and jemalloc decay under the same workload; the full ABBA runs hold this MariaDB configuration constant while comparing the admission binaries, including exact export bytes and cgroup memory events.
