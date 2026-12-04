# Independent semantic fault evaluation

The four sale fingerprint faults and four offline profit report faults were frozen at 2026-12-02T11:18:19Z using only baseline `11257ca7cf8e51d808aa522c12d2d2bd501fc517`, the public interfaces, and application behavior. Neither implementation nor known fault cases were inspected until after freezing. The immutable input corpus SHA-256 is `1488eb580ed43c32d283effdf6841ed0ba22a5f02540e87be1d46c883e110333`. Candidate revisions `79acc53a7c734354c273376ec9904262d897f9ce` and `113b16cdf8c8fdbda8c7a9a2ea3a0ad8c80eee3c` were scored before any fault definitions were disclosed to implementers. The corpus includes one fingerprint behavior already checked by a general existing property, as a positive calibration case; novelty is measured by additional detected faults.

| Subject | Sealed fault | Baseline | First candidate |
| --- | --- | --- | --- |
| Sale fingerprint | Collapse adjacent identical rows | Existing law detects | Campaign detects |
| Sale fingerprint | Convert an omitted override to zero in a mixed basket | Survives | Campaign detects |
| Sale fingerprint | Round valid three-place override prices to cents | Survives | Survives |
| Sale fingerprint | Sort rate assignments independently of the quantities they price | Survives | Campaign detects |
| Offline model report | Swap warehouse buying costs while preserving total amounts | Survives | New reference law detects |
| Offline model report | Average displayed percentages without weighting by sales | Survives | Survives, outside stated ratio scope |
| Offline model report | Omit a real warehouse sale with zero margin | Survives | Survives |
| Offline model report | Convert displayed losses to positive profit | Existing sale/return law detects | Both sale/return and reference laws detect |

Both honest controls pass. The fingerprint checker detects three of four versus one of four for the baseline law. The full offline ERPNext pack detects two of four versus one of four. On the new reference law's declared group-membership and monetary totals scope, the full pack detects two of three versus one of three. These are measurements for this specific independent fault set. They support no count-based probability of correctness.

For fingerprint faults, each hand-selected pair is checked independently against the real implementation and the mutant. The real implementation must distinguish both inputs, and the mutant must produce a collision. For the model report, Decimal values calculated from documented input sales and unit costs must equal the healthy report; each mutant must alter those values while leaving the two model query paths in agreement on that witness. The same wrappers then observe the normal laws in-process through `run_law`, with fixture replay and `EDIT`, seed `0`. The model experiments run every selected ERPNext edit law. The fingerprint experiment uses the existing fingerprint law and applies the new campaign API to identical wrappers. No actual application file changes are necessary. No live service or external state participates.

The harness verifies the digest of `holdout_cases.py.txt` before loading the archived case definitions. Set `HARNESS` to the absolute path of `docs/verification/experiments/evaluate_holdout.py` in the checkout containing this experiment. With pinned dev dependencies, change to the worktree for the revision under test, use the commands below, and retain stdout.

```sh
PYTHONPATH=tools:apps/khitmee_ops python -B "$HARNESS" fingerprint
PYTHONPATH=tools:apps/khitmee_ops python -B "$HARNESS" fingerprint --campaign
PYTHONPATH=tools:apps/khitmee_ops python -B "$HARNESS" profit --all-laws
PYTHONPATH=tools:apps/khitmee_ops python -B "$HARNESS" profit --all-laws --reference-law erpnext.constant_cost_profit_reference
```

Any revision that changes the check after disclosure may be replayed against this corpus as a regression measurement. It must retain the first-candidate numbers and use a newly sealed corpus for another independent generalization claim.

## Disclosed regression rounds

- Fingerprint `6576d16a813855a526e3acdc0740e92255fc46b9`: clean pass, four of four detected and zero observation errors. The three-place rate case is now retained as a regression. The first-candidate holdout score remains three of four.
- Model reference `fed7720b91812a7fbb5c41b54cf7bad617bcfb66`: clean pass, two of four detected. The zero-margin omission was caught, but the cost-swap case regressed because the only two-warehouse view was replaced by a three-warehouse view. The unchanged score masked the change in fault detection.
- Model reference `084eeb826c2187a2ebeaba820b286769b3e24445`: clean pass, three of four detected. The two-warehouse date window preserves the cost-swap detection, and the additional window detects the zero-margin omission. The weighted-margin percentage fault remains outside the reference's declared scope. The first-candidate holdout score remains two of four.

## Kernel verdict aggregation

An independent reviewer used only baseline `6c5f9e1c489b8ccc250fba652f6ed6b30a24eca5` and the public verdict contract to fix six aggregate fault families. The [sealed harness](kernel_aggregate_holdout.py.txt) has SHA-256 `c853f8c4ec06c86e59449a49283abd3b19d81bd7f94bccd59b3b537b4a52b6f8`. The reviewer locked it before seeing or running candidate code. Each fault must change a literal expected observation, and detection requires a law failure on an activated fault. An execution error does not count. All four honest aggregation laws and all four existing aggregate canary controls behaved as expected in all three rounds.

| Fault family | Baseline | Frozen candidate `ede0f07` | Disclosed replay |
| --- | --- | --- | --- |
| Count a failing diagnostic as a required law | Survives | Detected | Detected |
| Credit a namespaced candidate for a missing reviewed law | Survives | Survives | Detected |
| Discard the counterexample and replay command from a failing row | Survives | Survives | Detected |
| Credit a pass that missed mandatory coverage | Survives | Detected | Detected |
| Lose the integration tree from the verdict binding | Survives | Detected | Detected |
| Return an ordinary failure exit when a kernel error is present | Survives | Detected | Detected |

The two initial survivors changed observations the finite checker did not cover. It now probes a candidate whose ID suffix exactly matches a missing required law, and verifies result metadata separately from the exit decision. Both cases have regression tests. The first sealed comparison remains four of six versus zero of six. The six-of-six replay confirms retention after disclosure. It speaks only to these fault families and this interface.

Set `HARNESS` to the absolute path of the archived kernel harness. From the root of each revision, with the project's pinned Python and Hypothesis, run `PYTHONPATH=tools python -B "$HARNESS"`. The JSON records the literal expectation, observed change, activation, and law outcome for each fault. For another research cycle, freeze a fresh candidate before giving a new independent set to the evaluator. Retain results by fault family and review any survivor before adding it to the regression corpus.
