# Desktop performance baseline on f9329964

The Windows `verify` build used the software renderer and ERPNext on port 18087.
The live probe and diagnostics launched isolated profiles. Earlier release
results from PR #169 provide historical context.

| Metric | Current base | Budget |
| --- | ---: | ---: |
| Second 20-transition journey growth, live probe | −38.85 MiB | ≤5 MiB |
| Second 20-transition journey growth, per-route diagnostic | +5.01 MiB | ≤5 MiB |
| Fresh Home, live probe | 2,574 ms | ≤1,500 ms |
| Awesomebar input p95, targeted standalone diagnostic | 12.06 ms | ≤16 ms |

The diagnostic sampled private bytes and committed virtual regions after each
transition. Four consecutive journey endpoints were 44.76, 49.77, 47.03 and
57.87 MiB. The second journey added about 12 MiB across its two largest growing
private regions while other regions dropped about 7 MiB. The opposing changes
and lower third endpoint point to allocator commitment variability. The probe
does not identify individual live allocations.

The unmodified Awesomebar probe timed out while looking for the search field.
The element snapshot is capped at 1,000 entries. Using Slint's targeted role
and label lookup in a scratch driver found the input and measured seven
dispatch-to-frame intervals between 8.12 and 12.06 ms.

Edge displayed Home workspace blocks before it requested the Total Outgoing
Bills result and before the upstream account-filter dialog appeared. In the
native request waterfall, Total Outgoing Bills took 2.07 s. Native withheld
the workspace structure until the widget reads settled. The initial software
shell frame was already present at 77 ms in the direct native run.
