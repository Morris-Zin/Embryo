# Desk component SSIM

Microsoft Edge at 1366 × 768 and scale 1 compared with Slint 1.19.1 headless snapshots.
The fixed diagnostic threshold is **0.98** in both themes. The repository comparator uses a 7 × 7 luminance window and blur sigma 1.5.
Multi-start coordinate search used up to 2 passes with bounded changes to text padding and position, font size, line height, letter spacing, label spacing, borders, corner radii and icon geometry. Crops already above 0.985 or below 0.88 are not searched. SSIM ranks candidates first, followed by mean channel delta. Each local side-by-side image shows Edge on the left and Slint on the right.

Compiled all registered components using the Slint 1.19.1 compiler through `slint-build` in the scratch `khitmee-desk-codegen-preview` crate.

Cells show tuned SSIM and outcome. **Missing** means capture produced no matching reference crop. **n/a** means the state is outside the component's interaction surface. **†** marks a state where the structural preview outscored the flat component. Composite chrome is scored with its preview content and may require the adopting screen's native children.

## Light

43/44 components captured. 84/138 scored states passed. 101 improved after tuning. Mean SSIM rose from 0.8801 to 0.9487.

The flat renderer passed 63/138 states with mean SSIM 0.8973. The structural renderer improved 64 states.

| Component | default | hover | focus | disabled | required | checked | State notes |
|---|---:|---:|---:|---:|---:|---:|---|
| data | 0.9916 pass | 0.9916 pass | 0.9915 pass | 0.9841 pass | 0.9877 pass | n/a | Checked state is inapplicable. |
| int | 0.9986 pass | 0.9986 pass | 0.9974 pass | 0.9981 pass | 0.9913 pass | n/a | Checked state is inapplicable. |
| float | 0.9921 pass | 0.9921 pass | 0.9894 pass | 0.9986 pass | 0.9865 pass | n/a | Checked state is inapplicable. |
| currency | 0.9806 pass † | 0.9806 pass † | 0.9641 fail † | 0.9772 fail † | 0.8761 fail † | n/a | Checked state is inapplicable. |
| percent | 0.9907 pass | 0.9907 pass | 0.9889 pass | 0.9979 pass | 0.9898 pass † | n/a | Checked state is inapplicable. |
| date | 0.9934 pass | 0.9934 pass | 0.9929 pass | 0.9934 pass | 0.9934 pass | n/a | Checked state is inapplicable. |
| datetime | 0.9908 pass † | 0.9908 pass † | 0.9767 fail | 0.9885 pass † | 0.9886 pass † | n/a | Checked state is inapplicable. |
| time | missing | missing | missing | missing | missing | n/a | Checked state is inapplicable. |
| select | 0.9857 pass | 0.9857 pass | 0.9849 pass | 0.9869 pass | 0.9857 pass | n/a | Checked state is inapplicable. |
| link | 0.9915 pass † | 0.9915 pass † | 0.9927 pass | 0.9883 pass † | 0.9883 pass † | n/a | Checked state is inapplicable. |
| dynamic-link | 0.9981 pass | 0.9981 pass | 0.9968 pass | 0.9981 pass | 0.9907 pass | n/a | Checked state is inapplicable. |
| check | 0.8587 fail | 0.8587 fail | 0.8529 fail | 0.8556 fail | 0.8587 fail | 0.8491 fail | Boolean checked state. |
| small-text | 0.9962 pass † | 0.9962 pass † | 0.9939 pass | 0.9950 pass † | 0.9962 pass † | n/a | Checked state is inapplicable. |
| text | 0.9979 pass | 0.9979 pass | 0.9895 pass | 0.9965 pass | 0.9970 pass | n/a | Checked state is inapplicable. |
| text-editor | 0.9801 pass † | 0.9801 pass † | 0.9800 pass † | 0.9801 pass † | 0.9798 fail † | n/a | Checked state is inapplicable. |
| code | 0.9950 pass † | 0.9950 pass † | 0.9949 pass † | 0.9950 pass † | 0.9946 pass † | n/a | Checked state is inapplicable. |
| read-only | 0.9963 pass | n/a | n/a | 0.9963 pass | n/a | n/a | Structural or display-only sample. |
| attach | 0.9924 pass | 0.9927 pass | 0.9851 pass | 0.9991 pass | 0.9925 pass | n/a | Checked state is inapplicable. |
| table-grid | 0.9882 pass † | n/a | n/a | n/a | n/a | n/a | Structural or display-only sample. |
| section-break | 0.9785 fail † | n/a | n/a | n/a | n/a | n/a | Structural or display-only sample. |
| column-break | 0.9683 fail † | n/a | n/a | n/a | n/a | n/a | Structural or display-only sample. |
| tab-break | 0.9917 pass † | 0.9917 pass † | 0.9845 pass † | n/a | n/a | n/a | Checked state is inapplicable. |
| field-button | 0.8420 fail | 0.8311 fail | 0.7892 fail | 0.8420 fail | n/a | n/a | Checked state is inapplicable. |
| html | 0.8753 fail † | n/a | n/a | n/a | n/a | n/a | Structural or display-only sample. |
| page-head | 0.9782 fail † | 0.9782 fail † | n/a | n/a | n/a | n/a | Required and checked states are inapplicable. |
| list-row | 0.9541 fail † | 0.9457 fail † | n/a | n/a | n/a | n/a | Required and checked states are inapplicable. |
| list-header | 0.9703 fail † | 0.9520 fail † | n/a | n/a | n/a | n/a | Required and checked states are inapplicable. |
| tree-row | 0.9853 pass † | 0.9690 fail † | n/a | n/a | n/a | n/a | Required and checked states are inapplicable. |
| filter-bar | 0.9506 fail † | 0.9508 fail † | n/a | n/a | n/a | n/a | Required and checked states are inapplicable. |
| sidebar-item | 0.9601 fail † | 0.9591 fail † | missing | n/a | n/a | n/a | Required and checked states are inapplicable. |
| breadcrumb | 0.8621 fail † | 0.8450 fail † | 0.8405 fail † | n/a | n/a | n/a | Required and checked states are inapplicable. |
| indicator-pill | 0.9816 pass † | 0.9816 pass † | n/a | n/a | n/a | n/a | Required and checked states are inapplicable. |
| primary-button | 0.8390 fail | 0.6995 fail | 0.8353 fail | 0.8077 fail | n/a | n/a | Required and checked states are inapplicable. |
| secondary-button | 0.8387 fail | 0.8317 fail | 0.7945 fail | 0.8877 fail | n/a | n/a | Required and checked states are inapplicable. |
| ghost-button | 0.9656 fail | 0.9591 fail | 0.8030 fail | 0.9816 pass | n/a | n/a | Required and checked states are inapplicable. |
| dropdown-menu | 0.9777 fail † | 0.9778 fail † | n/a | n/a | n/a | n/a | Required and checked states are inapplicable. |
| modal | 0.9813 pass † | 0.9813 pass † | n/a | n/a | n/a | n/a | Required and checked states are inapplicable. |
| alert-toast | 0.9530 fail | 0.9530 fail | n/a | n/a | n/a | n/a | Required and checked states are inapplicable. |
| form-timeline-item | 0.9948 pass † | 0.9948 pass † | n/a | n/a | n/a | n/a | Required and checked states are inapplicable. |
| form-sidebar-block | 0.7525 fail † | 0.7525 fail † | n/a | n/a | n/a | n/a | Required and checked states are inapplicable. |
| grid-row | 0.9672 fail † | 0.9646 fail † | n/a | n/a | n/a | n/a | Required and checked states are inapplicable. |
| number-card | 0.5826 fail † | missing | n/a | n/a | n/a | n/a | Required and checked states are inapplicable. |
| shortcut-card | 0.7378 fail | missing | n/a | n/a | n/a | n/a | Required and checked states are inapplicable. |
| chart-card | 0.6511 fail † | missing | n/a | n/a | n/a | n/a | Required and checked states are inapplicable. |

## Dark

43/44 components captured. 78/138 scored states passed. 95 improved after tuning. Mean SSIM rose from 0.8795 to 0.9477.

The flat renderer passed 61/138 states with mean SSIM 0.8970. The structural renderer improved 58 states.

| Component | default | hover | focus | disabled | required | checked | State notes |
|---|---:|---:|---:|---:|---:|---:|---|
| data | 0.9920 pass | 0.9920 pass | 0.9919 pass | 0.9838 pass † | 0.9888 pass | n/a | Checked state is inapplicable. |
| int | 0.9983 pass | 0.9983 pass | 0.9989 pass | 0.9994 pass | 0.9915 pass | n/a | Checked state is inapplicable. |
| float | 0.9917 pass | 0.9917 pass | 0.9872 pass | 0.9987 pass | 0.9866 pass | n/a | Checked state is inapplicable. |
| currency | 0.9775 fail † | 0.9775 fail † | 0.9739 fail † | 0.9854 pass † | 0.9530 fail † | n/a | Checked state is inapplicable. |
| percent | 0.9993 pass | 0.9993 pass | 0.9993 pass | 0.9984 pass | 0.9905 pass † | n/a | Checked state is inapplicable. |
| date | 0.9950 pass | 0.9950 pass | 0.9947 pass | 0.9950 pass | 0.9950 pass | n/a | Checked state is inapplicable. |
| datetime | 0.9891 pass † | 0.9891 pass † | 0.9837 pass | 0.9890 pass † | 0.9891 pass † | n/a | Checked state is inapplicable. |
| time | missing | missing | missing | missing | missing | n/a | Checked state is inapplicable. |
| select | 0.9851 pass | 0.9851 pass | 0.9856 pass | 0.9878 pass | 0.9851 pass | n/a | Checked state is inapplicable. |
| link | 0.9887 pass | 0.9887 pass | 0.9889 pass | 0.9886 pass † | 0.9887 pass | n/a | Checked state is inapplicable. |
| dynamic-link | 0.9978 pass | 0.9978 pass | 0.9983 pass | 0.9978 pass | 0.9909 pass | n/a | Checked state is inapplicable. |
| check | 0.8567 fail | 0.8567 fail | 0.8418 fail | 0.8566 fail | 0.8567 fail | 0.8446 fail | Boolean checked state. |
| small-text | 0.9953 pass | 0.9953 pass | 0.9973 pass | 0.9976 pass | 0.9953 pass | n/a | Checked state is inapplicable. |
| text | 0.9966 pass | 0.9966 pass | 0.9951 pass | 0.9994 pass | 0.9958 pass | n/a | Checked state is inapplicable. |
| text-editor | 0.9802 pass † | 0.9802 pass † | 0.9801 pass † | 0.9802 pass † | 0.9799 fail † | n/a | Checked state is inapplicable. |
| code | 0.9934 pass † | 0.9934 pass † | 0.9933 pass † | 0.9934 pass † | 0.9929 pass † | n/a | Checked state is inapplicable. |
| read-only | 0.9923 pass † | n/a | n/a | 0.9923 pass † | n/a | n/a | Structural or display-only sample. |
| attach | 0.9926 pass | 0.9931 pass | 0.9276 fail | 0.9994 pass | 0.9931 pass | n/a | Checked state is inapplicable. |
| table-grid | 0.9794 fail † | n/a | n/a | n/a | n/a | n/a | Structural or display-only sample. |
| section-break | 0.9764 fail † | n/a | n/a | n/a | n/a | n/a | Structural or display-only sample. |
| column-break | 0.9674 fail † | n/a | n/a | n/a | n/a | n/a | Structural or display-only sample. |
| tab-break | 0.9608 fail † | 0.9608 fail † | 0.9249 fail † | n/a | n/a | n/a | Checked state is inapplicable. |
| field-button | 0.8431 fail | 0.8263 fail | 0.6355 fail | 0.8431 fail | n/a | n/a | Checked state is inapplicable. |
| html | 0.8757 fail † | n/a | n/a | n/a | n/a | n/a | Structural or display-only sample. |
| page-head | 0.9766 fail † | 0.9766 fail † | n/a | n/a | n/a | n/a | Required and checked states are inapplicable. |
| list-row | 0.9503 fail † | 0.9437 fail † | n/a | n/a | n/a | n/a | Required and checked states are inapplicable. |
| list-header | 0.9662 fail † | 0.9538 fail † | n/a | n/a | n/a | n/a | Required and checked states are inapplicable. |
| tree-row | 0.9800 pass † | 0.9515 fail † | n/a | n/a | n/a | n/a | Required and checked states are inapplicable. |
| filter-bar | 0.9751 fail † | 0.9751 fail † | n/a | n/a | n/a | n/a | Required and checked states are inapplicable. |
| sidebar-item | 0.7952 fail † | missing | 0.8685 fail | n/a | n/a | n/a | Required and checked states are inapplicable. |
| breadcrumb | 0.8763 fail † | 0.8498 fail † | 0.8581 fail † | n/a | n/a | n/a | Required and checked states are inapplicable. |
| indicator-pill | 0.9822 pass † | 0.9822 pass † | n/a | n/a | n/a | n/a | Required and checked states are inapplicable. |
| primary-button | 0.8556 fail | 0.8503 fail | 0.8547 fail | 0.5134 fail | n/a | n/a | Required and checked states are inapplicable. |
| secondary-button | 0.8683 fail | 0.8663 fail | 0.4891 fail | 0.9169 fail | n/a | n/a | Required and checked states are inapplicable. |
| ghost-button | 0.9616 fail | 0.9019 fail | 0.8136 fail | 0.9757 fail | n/a | n/a | Required and checked states are inapplicable. |
| dropdown-menu | 0.9697 fail † | 0.9697 fail † | n/a | n/a | n/a | n/a | Required and checked states are inapplicable. |
| modal | 0.9931 pass † | 0.9931 pass † | n/a | n/a | n/a | n/a | Required and checked states are inapplicable. |
| alert-toast | 0.9728 fail | 0.9728 fail | n/a | n/a | n/a | n/a | Required and checked states are inapplicable. |
| form-timeline-item | 0.9946 pass † | 0.9946 pass † | n/a | n/a | n/a | n/a | Required and checked states are inapplicable. |
| form-sidebar-block | 0.7502 fail † | 0.7502 fail † | n/a | n/a | n/a | n/a | Required and checked states are inapplicable. |
| grid-row | 0.9602 fail † | 0.9620 fail † | n/a | n/a | n/a | n/a | Required and checked states are inapplicable. |
| number-card | 0.8693 fail | missing | n/a | n/a | n/a | n/a | Required and checked states are inapplicable. |
| shortcut-card | 0.7925 fail | missing | n/a | n/a | n/a | n/a | Required and checked states are inapplicable. |
| chart-card | 0.9646 fail † | missing | n/a | n/a | n/a | n/a | Required and checked states are inapplicable. |
