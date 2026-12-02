# Desk component SSIM

Microsoft Edge at 1366 × 768 and scale 1 compared with Slint 1.19.1 headless snapshots.
The fixed diagnostic threshold is **0.98** in both themes. The repository comparator uses a 7 × 7 luminance window and blur sigma 1.5.
Multi-start coordinate search used up to 2 passes with bounded changes to text padding and position, font size, line height, letter spacing, label spacing, borders, corner radii and icon geometry. Crops already above 0.985 or below 0.88 are not searched. SSIM ranks candidates first, followed by mean channel delta. Each local side-by-side image shows Edge on the left and Slint on the right.

Compiled all registered components using the Slint 1.19.1 compiler through `slint-build` in the scratch `khitmee-desk-codegen-preview` crate.

Cells show tuned SSIM and outcome. **Missing** means capture produced no matching reference crop. **n/a** means the state is outside the component's interaction surface. Composite chrome is scored with its preview content and may require the adopting screen's native children.

## Light

43/43 components captured. 45/124 scored states passed. 76 improved after tuning. Mean SSIM rose from 0.8579 to 0.8685.

| Component | default | hover | focus | disabled | required | checked | State notes |
|---|---:|---:|---:|---:|---:|---:|---|
| data | 0.9916 pass | 0.9916 pass | 0.9915 pass | missing | 0.9877 pass | n/a | Checked state is inapplicable. |
| int | 0.9986 pass | 0.9986 pass | 0.9973 pass | missing | 0.9911 pass | n/a | Checked state is inapplicable. |
| float | 0.9733 fail | 0.9733 fail | missing | 0.9733 fail | missing | n/a | Checked state is inapplicable. |
| currency | 0.8636 fail | 0.8636 fail | 0.8475 fail | 0.8602 fail | 0.8325 fail | n/a | Checked state is inapplicable. |
| percent | 0.9989 pass | 0.9989 pass | 0.9989 pass | 0.9979 pass | 0.9880 pass | n/a | Checked state is inapplicable. |
| date | 0.9192 fail | 0.9192 fail | missing | 0.9192 fail | missing | n/a | Checked state is inapplicable. |
| datetime | 0.9687 fail | 0.9687 fail | 0.9767 fail | missing | 0.9687 fail | n/a | Checked state is inapplicable. |
| time | 0.9496 fail | 0.9496 fail | missing | 0.9496 fail | missing | n/a | Checked state is inapplicable. |
| select | 0.9857 pass | 0.9857 pass | 0.9849 pass | 0.9147 fail | 0.9857 pass | n/a | Checked state is inapplicable. |
| link | 0.9894 pass | 0.9894 pass | 0.9839 pass | missing | 0.9879 pass | n/a | Checked state is inapplicable. |
| dynamic-link | 0.9981 pass | 0.9981 pass | 0.9967 pass | missing | 0.9905 pass | n/a | Checked state is inapplicable. |
| check | 0.7624 fail | 0.7624 fail | 0.7572 fail | 0.7596 fail | 0.7624 fail | 0.7530 fail | Boolean checked state. |
| small-text | 0.9961 pass | 0.9961 pass | 0.9939 pass | missing | 0.9961 pass | n/a | Checked state is inapplicable. |
| text | 0.9979 pass | 0.9979 pass | 0.9895 pass | missing | 0.9970 pass | n/a | Checked state is inapplicable. |
| text-editor | 0.9634 fail | 0.9634 fail | 0.9535 fail | missing | 0.9632 fail | n/a | Checked state is inapplicable. |
| code | 0.9877 pass | 0.9877 pass | missing | missing | 0.9869 pass | n/a | Checked state is inapplicable. |
| read-only | 0.9963 pass | n/a | n/a | 0.9963 pass | n/a | n/a | Structural or display-only sample. |
| attach | 0.9924 pass | 0.9927 pass | 0.9845 pass | 0.9991 pass | 0.9923 pass | n/a | Checked state is inapplicable. |
| table-grid | 0.7946 fail | n/a | n/a | n/a | n/a | n/a | Structural or display-only sample. |
| section-break | 0.8089 fail | n/a | n/a | n/a | n/a | n/a | Structural or display-only sample. |
| column-break | 0.8316 fail | n/a | n/a | n/a | n/a | n/a | Structural or display-only sample. |
| tab-break | 0.6988 fail | 0.6988 fail | 0.7141 fail | n/a | n/a | n/a | Checked state is inapplicable. |
| field-button | 0.6895 fail | 0.6776 fail | 0.6456 fail | 0.6895 fail | n/a | n/a | Checked state is inapplicable. |
| html | 0.8651 fail | n/a | n/a | n/a | n/a | n/a | Structural or display-only sample. |
| page-head | 0.7574 fail | 0.7574 fail | n/a | n/a | n/a | n/a | Required and checked states are inapplicable. |
| list-row | 0.7687 fail | 0.7802 fail | n/a | n/a | n/a | n/a | Required and checked states are inapplicable. |
| list-header | 0.7542 fail | 0.7470 fail | n/a | n/a | n/a | n/a | Required and checked states are inapplicable. |
| filter-bar | 0.8788 fail | 0.8788 fail | n/a | n/a | n/a | n/a | Required and checked states are inapplicable. |
| sidebar-item | 0.8535 fail | missing | missing | n/a | n/a | n/a | Required and checked states are inapplicable. |
| breadcrumb | 0.4223 fail | 0.3439 fail | 0.4012 fail | n/a | n/a | n/a | Required and checked states are inapplicable. |
| indicator-pill | 0.3963 fail | 0.3963 fail | n/a | n/a | n/a | n/a | Required and checked states are inapplicable. |
| primary-button | 0.7710 fail | 0.7827 fail | 0.7697 fail | 0.9555 fail | n/a | n/a | Required and checked states are inapplicable. |
| secondary-button | 0.9890 pass | 0.9709 fail | 0.9447 fail | 0.9665 fail | n/a | n/a | Required and checked states are inapplicable. |
| ghost-button | 0.9656 fail | 0.9598 fail | 0.8030 fail | 0.9802 pass | n/a | n/a | Required and checked states are inapplicable. |
| dropdown-menu | 0.6246 fail | 0.6202 fail | n/a | n/a | n/a | n/a | Required and checked states are inapplicable. |
| modal | 0.8909 fail | 0.8909 fail | n/a | n/a | n/a | n/a | Required and checked states are inapplicable. |
| alert-toast | 0.9530 fail | 0.9530 fail | n/a | n/a | n/a | n/a | Required and checked states are inapplicable. |
| form-timeline-item | 0.9198 fail | 0.9198 fail | n/a | n/a | n/a | n/a | Required and checked states are inapplicable. |
| form-sidebar-block | 0.3653 fail | 0.3653 fail | n/a | n/a | n/a | n/a | Required and checked states are inapplicable. |
| grid-row | 0.7394 fail | 0.7492 fail | n/a | n/a | n/a | n/a | Required and checked states are inapplicable. |
| number-card | 0.5623 fail | missing | n/a | n/a | n/a | n/a | Required and checked states are inapplicable. |
| shortcut-card | 0.7378 fail | missing | n/a | n/a | n/a | n/a | Required and checked states are inapplicable. |
| chart-card | 0.6157 fail | missing | n/a | n/a | n/a | n/a | Required and checked states are inapplicable. |

## Dark

43/43 components captured. 44/124 scored states passed. 72 improved after tuning. Mean SSIM rose from 0.8603 to 0.8704.

| Component | default | hover | focus | disabled | required | checked | State notes |
|---|---:|---:|---:|---:|---:|---:|---|
| data | 0.9920 pass | 0.9920 pass | 0.9919 pass | missing | 0.9888 pass | n/a | Checked state is inapplicable. |
| int | 0.9983 pass | 0.9983 pass | 0.9988 pass | missing | 0.9914 pass | n/a | Checked state is inapplicable. |
| float | 0.9541 fail | 0.9541 fail | missing | 0.9541 fail | missing | n/a | Checked state is inapplicable. |
| currency | 0.8735 fail | 0.8735 fail | 0.8702 fail | 0.8896 fail | 0.8481 fail | n/a | Checked state is inapplicable. |
| percent | 0.9993 pass | 0.9993 pass | 0.9993 pass | 0.9984 pass | 0.9891 pass | n/a | Checked state is inapplicable. |
| date | 0.9076 fail | 0.9076 fail | missing | 0.9076 fail | missing | n/a | Checked state is inapplicable. |
| datetime | 0.9720 fail | 0.9720 fail | 0.9837 pass | missing | 0.9720 fail | n/a | Checked state is inapplicable. |
| time | 0.9347 fail | 0.9347 fail | missing | 0.9347 fail | missing | n/a | Checked state is inapplicable. |
| select | 0.9851 pass | 0.9851 pass | 0.9856 pass | 0.9045 fail | 0.9851 pass | n/a | Checked state is inapplicable. |
| link | 0.9887 pass | 0.9887 pass | 0.9878 pass | missing | 0.9887 pass | n/a | Checked state is inapplicable. |
| dynamic-link | 0.9978 pass | 0.9978 pass | 0.9982 pass | missing | 0.9907 pass | n/a | Checked state is inapplicable. |
| check | 0.7603 fail | 0.7603 fail | 0.7463 fail | 0.7602 fail | 0.7603 fail | 0.7486 fail | Boolean checked state. |
| small-text | 0.9953 pass | 0.9953 pass | 0.9973 pass | missing | 0.9953 pass | n/a | Checked state is inapplicable. |
| text | 0.9966 pass | 0.9966 pass | 0.9951 pass | missing | 0.9958 pass | n/a | Checked state is inapplicable. |
| text-editor | 0.9582 fail | 0.9583 fail | 0.9500 fail | missing | 0.9581 fail | n/a | Checked state is inapplicable. |
| code | 0.9827 pass | 0.9827 pass | missing | missing | 0.9824 pass | n/a | Checked state is inapplicable. |
| read-only | 0.9872 pass | n/a | n/a | 0.9872 pass | n/a | n/a | Structural or display-only sample. |
| attach | 0.9926 pass | 0.9931 pass | 0.9273 fail | 0.9994 pass | 0.9929 pass | n/a | Checked state is inapplicable. |
| table-grid | 0.7778 fail | n/a | n/a | n/a | n/a | n/a | Structural or display-only sample. |
| section-break | 0.8060 fail | n/a | n/a | n/a | n/a | n/a | Structural or display-only sample. |
| column-break | 0.8182 fail | n/a | n/a | n/a | n/a | n/a | Structural or display-only sample. |
| tab-break | 0.6823 fail | 0.6823 fail | 0.7014 fail | n/a | n/a | n/a | Checked state is inapplicable. |
| field-button | 0.6731 fail | 0.6629 fail | 0.4789 fail | 0.6731 fail | n/a | n/a | Checked state is inapplicable. |
| html | 0.8204 fail | n/a | n/a | n/a | n/a | n/a | Structural or display-only sample. |
| page-head | 0.7441 fail | 0.7441 fail | n/a | n/a | n/a | n/a | Required and checked states are inapplicable. |
| list-row | 0.7817 fail | 0.7999 fail | n/a | n/a | n/a | n/a | Required and checked states are inapplicable. |
| list-header | 0.7848 fail | 0.7789 fail | n/a | n/a | n/a | n/a | Required and checked states are inapplicable. |
| filter-bar | 0.8526 fail | 0.8526 fail | n/a | n/a | n/a | n/a | Required and checked states are inapplicable. |
| sidebar-item | 0.8762 fail | missing | missing | n/a | n/a | n/a | Required and checked states are inapplicable. |
| breadcrumb | 0.4697 fail | 0.3566 fail | 0.4515 fail | n/a | n/a | n/a | Required and checked states are inapplicable. |
| indicator-pill | 0.4560 fail | 0.4560 fail | n/a | n/a | n/a | n/a | Required and checked states are inapplicable. |
| primary-button | 0.7997 fail | 0.8061 fail | 0.7985 fail | 0.9598 fail | n/a | n/a | Required and checked states are inapplicable. |
| secondary-button | 0.9849 pass | 0.9575 fail | 0.6045 fail | 0.9669 fail | n/a | n/a | Required and checked states are inapplicable. |
| ghost-button | 0.9616 fail | 0.9466 fail | 0.8215 fail | 0.9741 fail | n/a | n/a | Required and checked states are inapplicable. |
| dropdown-menu | 0.6436 fail | 0.6436 fail | n/a | n/a | n/a | n/a | Required and checked states are inapplicable. |
| modal | 0.9042 fail | 0.9042 fail | n/a | n/a | n/a | n/a | Required and checked states are inapplicable. |
| alert-toast | 0.9728 fail | 0.9728 fail | n/a | n/a | n/a | n/a | Required and checked states are inapplicable. |
| form-timeline-item | 0.9145 fail | 0.9145 fail | n/a | n/a | n/a | n/a | Required and checked states are inapplicable. |
| form-sidebar-block | 0.4350 fail | 0.4350 fail | n/a | n/a | n/a | n/a | Required and checked states are inapplicable. |
| grid-row | 0.7490 fail | 0.6468 fail | n/a | n/a | n/a | n/a | Required and checked states are inapplicable. |
| number-card | 0.9004 fail | missing | n/a | n/a | n/a | n/a | Required and checked states are inapplicable. |
| shortcut-card | 0.7403 fail | missing | n/a | n/a | n/a | n/a | Required and checked states are inapplicable. |
| chart-card | 0.8649 fail | missing | n/a | n/a | n/a | n/a | Required and checked states are inapplicable. |
