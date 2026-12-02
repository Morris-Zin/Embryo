# Desk component SSIM

Microsoft Edge at 1366 × 768 and scale 1 compared with Slint 1.19.1 headless snapshots.
The fixed diagnostic threshold is **0.98** in both themes. The repository comparator uses a 7 × 7 luminance window and blur sigma 1.5.
Coordinate search used up to 2 passes with bounded whole-pixel changes to text padding, vertical position, font size and corner radius. SSIM ranks candidates first, followed by mean channel delta. Each local side-by-side image shows Edge on the left and Slint on the right.

Compiled all registered components using the Slint 1.19.1 compiler through `slint-build` in the scratch `khitmee-desk-codegen-preview` crate.

Cells show tuned SSIM and outcome. **Missing** means capture produced no matching reference crop. **n/a** means the state is outside the component's interaction surface. Composite chrome is scored with its preview content and may require the adopting screen's native children.

## Light

34/43 components captured. 24/95 scored states passed. 92 improved after tuning. Mean SSIM rose from 0.8310 to 0.8560.

| Component | default | hover | focus | disabled | required | checked | State notes |
|---|---:|---:|---:|---:|---:|---:|---|
| data | 0.9669 fail | 0.9669 fail | 0.9440 fail | missing | 0.9264 fail | n/a | Checked state is inapplicable. |
| int | 0.9989 pass | 0.9989 pass | 0.9984 pass | missing | 0.9949 pass | n/a | Checked state is inapplicable. |
| float | 0.8341 fail | 0.8341 fail | missing | 0.8341 fail | missing | n/a | Checked state is inapplicable. |
| currency | 0.3895 fail | 0.8164 fail | missing | 0.8164 fail | missing | n/a | Checked state is inapplicable. |
| percent | missing | missing | missing | missing | missing | n/a | Checked state is inapplicable. |
| date | 0.8373 fail | 0.8373 fail | missing | 0.8373 fail | missing | n/a | Checked state is inapplicable. |
| datetime | 0.9682 fail | 0.9682 fail | 0.9759 fail | missing | 0.9677 fail | n/a | Checked state is inapplicable. |
| time | 0.8620 fail | 0.8620 fail | missing | 0.8620 fail | missing | n/a | Checked state is inapplicable. |
| select | 0.9464 fail | 0.9463 fail | 0.9451 fail | 0.7711 fail | 0.9464 fail | n/a | Checked state is inapplicable. |
| link | 0.9921 pass | 0.9921 pass | 0.9824 pass | missing | 0.9903 pass | n/a | Checked state is inapplicable. |
| dynamic-link | 0.9984 pass | 0.9984 pass | 0.9979 pass | missing | 0.9943 pass | n/a | Checked state is inapplicable. |
| check | 0.6343 fail | 0.6343 fail | 0.6299 fail | 0.6307 fail | 0.6363 fail | 0.6260 fail | Boolean checked state. |
| small-text | 0.9973 pass | 0.9973 pass | 0.9962 pass | missing | 0.9973 pass | n/a | Checked state is inapplicable. |
| text | 0.9986 pass | 0.9986 pass | 0.9913 pass | missing | 0.9981 pass | n/a | Checked state is inapplicable. |
| text-editor | 0.9628 fail | 0.9603 fail | 0.9482 fail | missing | 0.9625 fail | n/a | Checked state is inapplicable. |
| code | 0.9892 pass | 0.9892 pass | missing | missing | 0.9887 pass | n/a | Checked state is inapplicable. |
| read-only | missing | n/a | n/a | missing | n/a | n/a | Structural or display-only sample. |
| attach | missing | missing | missing | missing | missing | n/a | Checked state is inapplicable. |
| table-grid | 0.7946 fail | n/a | n/a | n/a | n/a | n/a | Structural or display-only sample. |
| section-break | 0.8020 fail | n/a | n/a | n/a | n/a | n/a | Structural or display-only sample. |
| column-break | 0.8379 fail | n/a | n/a | n/a | n/a | n/a | Structural or display-only sample. |
| tab-break | 0.6988 fail | 0.6988 fail | 0.7141 fail | n/a | n/a | n/a | Checked state is inapplicable. |
| field-button | 0.6895 fail | 0.6776 fail | 0.6456 fail | 0.6895 fail | n/a | n/a | Checked state is inapplicable. |
| html | 0.8624 fail | n/a | n/a | n/a | n/a | n/a | Structural or display-only sample. |
| page-head | 0.7561 fail | 0.7561 fail | n/a | n/a | n/a | n/a | Required and checked states are inapplicable. |
| list-row | 0.7646 fail | 0.7762 fail | n/a | n/a | n/a | n/a | Required and checked states are inapplicable. |
| list-header | 0.7400 fail | 0.7329 fail | n/a | n/a | n/a | n/a | Required and checked states are inapplicable. |
| filter-bar | 0.8562 fail | 0.8562 fail | n/a | n/a | n/a | n/a | Required and checked states are inapplicable. |
| sidebar-item | 0.8535 fail | missing | missing | n/a | n/a | n/a | Required and checked states are inapplicable. |
| breadcrumb | missing | missing | missing | n/a | n/a | n/a | Required and checked states are inapplicable. |
| indicator-pill | missing | missing | n/a | n/a | n/a | n/a | Required and checked states are inapplicable. |
| primary-button | 0.7195 fail | 0.7359 fail | 0.7182 fail | 0.8351 fail | n/a | n/a | Required and checked states are inapplicable. |
| secondary-button | missing | missing | missing | missing | n/a | n/a | Required and checked states are inapplicable. |
| ghost-button | 0.9656 fail | 0.9598 fail | 0.8030 fail | 0.9802 pass | n/a | n/a | Required and checked states are inapplicable. |
| dropdown-menu | missing | missing | n/a | n/a | n/a | n/a | Required and checked states are inapplicable. |
| modal | 0.8901 fail | 0.8901 fail | n/a | n/a | n/a | n/a | Required and checked states are inapplicable. |
| alert-toast | missing | missing | n/a | n/a | n/a | n/a | Required and checked states are inapplicable. |
| form-timeline-item | 0.9268 fail | 0.9268 fail | n/a | n/a | n/a | n/a | Required and checked states are inapplicable. |
| form-sidebar-block | missing | missing | n/a | n/a | n/a | n/a | Required and checked states are inapplicable. |
| grid-row | 0.7356 fail | 0.7435 fail | n/a | n/a | n/a | n/a | Required and checked states are inapplicable. |
| number-card | 0.5652 fail | missing | n/a | n/a | n/a | n/a | Required and checked states are inapplicable. |
| shortcut-card | 0.7382 fail | missing | n/a | n/a | n/a | n/a | Required and checked states are inapplicable. |
| chart-card | 0.6160 fail | missing | n/a | n/a | n/a | n/a | Required and checked states are inapplicable. |

## Dark

34/43 components captured. 23/95 scored states passed. 93 improved after tuning. Mean SSIM rose from 0.8381 to 0.8627.

| Component | default | hover | focus | disabled | required | checked | State notes |
|---|---:|---:|---:|---:|---:|---:|---|
| data | 0.9605 fail | 0.9605 fail | 0.9665 fail | missing | 0.9235 fail | n/a | Checked state is inapplicable. |
| int | 0.9989 pass | 0.9989 pass | 0.9992 pass | missing | 0.9947 pass | n/a | Checked state is inapplicable. |
| float | 0.8312 fail | 0.8312 fail | missing | 0.8312 fail | missing | n/a | Checked state is inapplicable. |
| currency | 0.8158 fail | 0.8158 fail | missing | 0.8158 fail | missing | n/a | Checked state is inapplicable. |
| percent | missing | missing | missing | missing | missing | n/a | Checked state is inapplicable. |
| date | 0.8349 fail | 0.8349 fail | missing | 0.8349 fail | missing | n/a | Checked state is inapplicable. |
| datetime | 0.9702 fail | 0.9702 fail | 0.9825 pass | missing | 0.9702 fail | n/a | Checked state is inapplicable. |
| time | 0.8592 fail | 0.8592 fail | missing | 0.8592 fail | missing | n/a | Checked state is inapplicable. |
| select | 0.9494 fail | 0.9494 fail | 0.9499 fail | 0.7776 fail | 0.9494 fail | n/a | Checked state is inapplicable. |
| link | 0.9896 pass | 0.9896 pass | 0.9818 pass | missing | 0.9896 pass | n/a | Checked state is inapplicable. |
| dynamic-link | 0.9984 pass | 0.9984 pass | 0.9987 pass | missing | 0.9941 pass | n/a | Checked state is inapplicable. |
| check | 0.6185 fail | 0.6185 fail | 0.6049 fail | 0.6160 fail | 0.6216 fail | 0.6081 fail | Boolean checked state. |
| small-text | 0.9970 pass | 0.9970 pass | 0.9980 pass | missing | 0.9970 pass | n/a | Checked state is inapplicable. |
| text | 0.9981 pass | 0.9981 pass | 0.9954 pass | missing | 0.9975 pass | n/a | Checked state is inapplicable. |
| text-editor | 0.9577 fail | 0.9579 fail | 0.9455 fail | missing | 0.9575 fail | n/a | Checked state is inapplicable. |
| code | 0.9805 pass | 0.9805 pass | missing | missing | 0.9800 fail | n/a | Checked state is inapplicable. |
| read-only | missing | n/a | n/a | missing | n/a | n/a | Structural or display-only sample. |
| attach | missing | missing | missing | missing | missing | n/a | Checked state is inapplicable. |
| table-grid | 0.7778 fail | n/a | n/a | n/a | n/a | n/a | Structural or display-only sample. |
| section-break | 0.7990 fail | n/a | n/a | n/a | n/a | n/a | Structural or display-only sample. |
| column-break | 0.8259 fail | n/a | n/a | n/a | n/a | n/a | Structural or display-only sample. |
| tab-break | 0.6823 fail | 0.6823 fail | 0.7014 fail | n/a | n/a | n/a | Checked state is inapplicable. |
| field-button | 0.6731 fail | 0.6629 fail | 0.4789 fail | 0.6731 fail | n/a | n/a | Checked state is inapplicable. |
| html | 0.8181 fail | n/a | n/a | n/a | n/a | n/a | Structural or display-only sample. |
| page-head | 0.7431 fail | 0.7431 fail | n/a | n/a | n/a | n/a | Required and checked states are inapplicable. |
| list-row | 0.7772 fail | 0.7957 fail | n/a | n/a | n/a | n/a | Required and checked states are inapplicable. |
| list-header | 0.7731 fail | 0.7672 fail | n/a | n/a | n/a | n/a | Required and checked states are inapplicable. |
| filter-bar | 0.8404 fail | 0.8404 fail | n/a | n/a | n/a | n/a | Required and checked states are inapplicable. |
| sidebar-item | 0.8765 fail | missing | missing | n/a | n/a | n/a | Required and checked states are inapplicable. |
| breadcrumb | missing | missing | missing | n/a | n/a | n/a | Required and checked states are inapplicable. |
| indicator-pill | missing | missing | n/a | n/a | n/a | n/a | Required and checked states are inapplicable. |
| primary-button | 0.7564 fail | 0.7663 fail | 0.7552 fail | 0.8496 fail | n/a | n/a | Required and checked states are inapplicable. |
| secondary-button | missing | missing | missing | missing | n/a | n/a | Required and checked states are inapplicable. |
| ghost-button | 0.9616 fail | 0.9466 fail | 0.8215 fail | 0.9741 fail | n/a | n/a | Required and checked states are inapplicable. |
| dropdown-menu | missing | missing | n/a | n/a | n/a | n/a | Required and checked states are inapplicable. |
| modal | 0.9036 fail | 0.9036 fail | n/a | n/a | n/a | n/a | Required and checked states are inapplicable. |
| alert-toast | missing | missing | n/a | n/a | n/a | n/a | Required and checked states are inapplicable. |
| form-timeline-item | 0.9201 fail | 0.9201 fail | n/a | n/a | n/a | n/a | Required and checked states are inapplicable. |
| form-sidebar-block | missing | missing | n/a | n/a | n/a | n/a | Required and checked states are inapplicable. |
| grid-row | 0.7453 fail | 0.6408 fail | n/a | n/a | n/a | n/a | Required and checked states are inapplicable. |
| number-card | 0.8919 fail | missing | n/a | n/a | n/a | n/a | Required and checked states are inapplicable. |
| shortcut-card | 0.7436 fail | missing | n/a | n/a | n/a | n/a | Required and checked states are inapplicable. |
| chart-card | 0.8655 fail | missing | n/a | n/a | n/a | n/a | Required and checked states are inapplicable. |
