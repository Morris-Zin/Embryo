# Native cashier worker layout accounting

Hold admission at cap two and keep the general and queue workers unchanged. Compare the existing one-worker, three-thread GThread cashier with two preloaded synchronous cashier workers. Use the same sealed fixture, actor, arrival schedule, security configuration and native ERPNext app in both arms. The change lets two independent Python threads run in separate interpreters. It also adds a worker's private memory and leaves time blocked behind MariaDB Item, Bin and numbering locks on the critical path.

On two vCPUs, doubling cashier Python execution capacity can save at most half of the time attributable to available and parallelizable cashier Python work. In the archived isolated 200-line sale, cashier CPU was 1.789 seconds, DB CPU 0.563 seconds and elapsed time 2.493 seconds. An optimistic model that discounts half the cashier CPU in that work mix yields a 1.60-second equivalent service demand and a 1.56× capacity ratio. A single sale still needs all of its own cashier CPU. The cap-two comparison tests the effect on queueing and tail latency directly, including any extra lock contention. [Isolated cashier baseline](../../../docs/adr/0006-voucher-admission-and-large-basket-contract.md)

The pinned CPython 3.14.10 image already uses GCC PGO and LTO. A future matched Clang build could test the opt-in tail-call interpreter. CPython's published 3–5% improvement is a `pyperformance` geometric mean relative to a matched Clang control. Giving the entire 71.8% backend CPU share of the historical sales-only slice that gain implies a 2.1–3.4% reduction in total CPU time before queueing effects. This prior places the compiler comparison behind architecture attribution. [Historical CPU split](../seasonal-smoke/ranked-instrumented-profile.json) · [Pinned interpreter notes](https://github.com/python/cpython/blob/v3.14.10/Doc/whatsnew/3.14.rst#L438-L468)

## Attach to the existing development arm

Use the existing leases and resource windows. Record each service process's `$!` when the existing arm starts it. In the same Linux PID namespace, call the helper twice while those roots are live and at a stable barrier. Compare captures from one arm before comparing the two layouts. Other Docker services can be captured separately in their appropriate PID namespace through the same helper, using their inspected init PID as the root. Continue using the existing inclusive guest cgroup counters for total CPU, memory, kernel and supporting costs. Charge work outside the new process window, including final queue drain, to the unchanged inclusive windows.

```bash
roles=(--root "cashier=$cashier_pid" --root "general=$general_pid" --root "queue=$queue_pid")
python -B "$ROLE_PROBE" capture --pss "${roles[@]}" > "$ARTIFACT_DIR/role-start.json"
# Run the existing matched workload. Capture before shutting down any role root.
python -B "$ROLE_PROBE" capture --pss "${roles[@]}" > "$ARTIFACT_DIR/role-end.json"
python -B "$ROLE_PROBE" compare "$ARTIFACT_DIR/role-start.json" "$ARTIFACT_DIR/role-end.json" \
  > "$ARTIFACT_DIR/role-delta.json"
```

Set `ROLE_PROBE` to `process_role_resources.py` from this directory. For warm or peak-adjacent PSS, take the same additional snapshots in both arms. A single PSS sample has no peak coverage. Each role records measured PSS fields and the count of readable members. The helper reads `/proc/*/stat` and, when requested, `smaps_rollup` for selected descendants. It uses role roots, PID start ticks, boot ID and namespace identity and does not read process arguments or environments.

The CPU delta sums process-group user and system ticks and the CPU of waited-for descendants. It therefore charges a short-lived RQ workhorse once when its parent reaps it. It rejects moved live processes, role restart, duplicate roots, backward totals and unstable membership across a capture. Use barriers with no process launches or shutdown in progress. A descendant that escapes to an unmonitored reaper and exits between both boundaries cannot be attributed to a role. Report those costs through the authoritative guest cgroup, alongside route latencies, committed outcomes, resource headroom and Oracle comparisons. Retain the existing metric and verdict machinery.
