# Testing the observations behind a PASS

The verification kernel can establish that a predicate held on an observed result. The predicate still needs evidence that the expected business event was observed and that its reference can disagree for the right reason. These experiments used the offline ERPNext pack at edit tier, seed `0`, with healthy controls and deliberate local defects.

| Deliberate fault | Why the previous verdict passed | Evidence now required |
| --- | --- | --- |
| Omit every sale's GL entries | The remaining entries balanced and the coverage came from the input sale. | Each active voucher must appear in the observed GL before its presence and balanced entries can earn coverage. |
| Omit receipts from both the ledger and the on-hand projection | The projections agreed because they observed the same incomplete movement data. | Expected voucher movements and final quantities are derived from submitted operations. Both projections are checked against those expectations. |
| Double displayed selling amounts in the shared formatter | The model and the model oracle agreed on the incorrect result. In a fixed case both implied `66.00` profit where a calculation from the submitted amounts gives `27.00`. | An exact-cent reference derives amounts and group membership from the operation inputs. It observes report rows, including quantities, through the world API without using either implementation's profit calculation. |
| Double the sales receivable and income entries together | All 15 edit-tier laws passed after the first reference was added. The journal remained balanced and complete, and the profit report was correct. A sale for `18.00` was posted with `36.00` on each commercial leg. | The reference now derives the expected Debtors and Income entries for its active sales and linked return and compares their amounts and cardinality with observed rows. |
| Round a material three-place override rate to cents | All 14 offline laws passed. An existing application unit test exercised the precision case separately. | The independent fingerprint campaign checks that inputs with meaningfully different rates, including `10.120` and `10.121`, receive distinct fingerprints. |

Healthy controls pass. The strengthened ledger laws fail on both missing-observation cases. The new profit reference rejects the shared formatter fault and two independently found group defects. Those defects have pinned pack canaries. The three-place rate case has a deterministic campaign regression. [Ledger regressions](../../tools/verify/tests/test_erpnext_ledger_laws.py) · [Reference law](../../tools/verify/packs/erpnext/laws/constant_cost_profit_reference.py) · [Campaign](../../tools/verify/campaigns/README.md)

## Independent holdout

An independent reviewer froze eight faults and healthy/defective witnesses before seeing either candidate implementation. The first candidate was measured before the fault definitions were disclosed. Subsequent changes were replayed against the same corpus and count as regression evidence.

| Scope | Baseline | First blinded candidate | Final regression replay |
| --- | ---: | ---: | ---: |
| Fingerprint law versus independent campaign | 1 of 4 | 3 of 4 | 4 of 4 |
| Full offline ERPNext pack before and after the profit reference | 1 of 4 | 2 of 4 | 3 of 4 |

The intermediate profit candidate kept the same two-of-four count when it caught break-even omission and lost a previously detected cost swap. Adding a third warehouse had displaced the only two-warehouse query. The final reference checks both query shapes. Keep the outcome and checked witness for each fault when comparing revisions. Aggregate counts conceal lost detections. [Frozen inputs, hashes, and reproduction commands](experiments/README.md)

## Continuing the search

The fingerprint campaign independently constructs finite groups of semantically equal or distinct inputs. It compares the resulting equivalence partitions and reports the failing relationship with input witnesses. CI runs the healthy subject and the pinned defective controls on each verification build. This continuously checks the chosen boundary while retaining the original law as a different source of evidence. [Campaign command and output contract](../../tools/verify/campaigns/README.md) · [CI workflow](../../.github/workflows/ci.yml)

For a new research round, freeze an independent input and fault set before changing the law, require a passing clean control and a semantic witness for each claimed detection, then compare against the previous per-fault results. A newly revealed case belongs in the permanent regression corpus. Use fresh independent faults to test the next revision's generalization. This keeps exploration, regression enforcement, and independent evaluation distinct. [Empirical mutation testing study](https://homes.cs.washington.edu/~mernst/pubs/mutation-effectiveness-fse2014-abstract.html)

## What remains unproven

The profit reference covers constant unit costs, selected group views, and the documented monetary and quantity fields. Weighted margin percentages remain outside that claim. The journal reference checks the sampled commercial account pair. Inventory and COGS amounts, chart-of-accounts mappings, posting times, and how all receipts and cancellations reach a live journal remain unverified by that reference. Registry pins establish that a law was required, while the author still determines the business meaning of each coverage label. The campaign exhausts its finite inputs and equivalence relationships. It leaves full input behavior, persisted fingerprint compatibility, and live posting conformance unverified. Live ERPNext parity was outside these experiments.
