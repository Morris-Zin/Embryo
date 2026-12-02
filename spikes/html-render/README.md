# Native HTML rendering spike

This standalone Windows MSVC harness links the app's Slint 1.19.1 with either
Blitz and Vello CPU, or litehtml with a tiny-skia pixel container. The baseline
uses the same Slint defaults and presents a white image of the same dimensions.
The harness omits the desktop's MCP feature. The viewer uploads each opaque
RGBA frame with `slint::Image::from_rgba8`.

## Reproduce

1. Install Python dependencies with `python -m pip install Pillow playwright numpy scipy psutil`.
   Playwright uses the installed Edge via `channel="msedge"`.
2. Run `python fixtures/capture_invoice.py --env-file <path-to-khitmee.env>` against
   the local site on port 18086. The script attempts one login and accepts an
   optional `--invoice`. If Frappe returns HTTP 429, wait for the server's retry
   window before attempting another login. To regenerate from the captured HTML
   and CSS without a network request, run `python fixtures/make_fixtures.py fixtures/private/raw`.
3. Run `bash build.sh` from Git Bash. It invokes the repo's MSVC wrapper with four
   Cargo build jobs by default and uses the checked-in lockfile.
4. Run `python run.py --engines blitz litehtml`. For a shorter run, add
   `--fixtures invoice rich_inter paged --memory-fixtures invoice`.
5. To include the print-oriented comparison, extract the [WeasyPrint 70.0
   Windows onedir release](https://github.com/Kozea/WeasyPrint/releases/tag/v70.0)
   into `out/`, install `pypdfium2==5.15.2`, and pass
   `--weasyprint <path-to-weasyprint.exe>`. Use only controlled local fixtures
   with this CLI.

The captures, assets, comparison images, PDFs and executables stay in ignored
directories. The private invoice contents are never written to stdout.
Open the synthetic letterhead in the Slint viewer with the command below.

```powershell
.\out\bin\blitz.exe blitz fixtures/private/paged.html 1366 --assets fixtures/private/assets --ui-ms 15000
```

## Measurements

- Edge uses JS-disabled, device-scale 1, 900 px tall viewports at widths of
  1366 and 1920. Each capture uses a fresh browser. Its private commit is the
  sum of the Edge process tree after the full-page screenshot.
- SSIM uses the repo's oracle comparator. Short images are padded with white.
  Invoice scores also use the centered 797 px print column to reduce the
  influence of empty side margins. The hidden-content control shows how
  much each score is driven by its background.
- Native cold timing is one parse, layout and paint in a fresh process. Warm
  timing is the median of seven rerenders within that process. PNG writing
  and Slint upload are outside these timings. Viewer idle memory is the
  median of three fresh runs, with the renderer and document dropped and the
  image kept. The matching baseline subtracts the Slint window and bitmap.
- WeasyPrint timing includes a fresh CLI process, PDF creation and PDFium
  rasterization. The memory sample covers the CLI's peak private commit.
  The screen comparison uses a PDF page with Edge's canvas dimensions and
  screen CSS. The separate print test uses the authored A4 `@page` and rules
  inside `@media print`.

## Integration boundaries

- Print preview state already receives `html` and `style` from
  `frappe.www.printview.get_html_and_style` in `frappe_views/print_preview.rs`.
  An image experiment can use that pair plus the print bundle and resolved
  assets. Keep ERPNext's PDF download as the source for print pagination and
  letterhead repetition. A PDF-based preview could raster visible pages on
  demand and feed the same Slint image path.
- In `frappe_core/form.rs`, use rendering only for read-only HTML and Text
  Editor display. The native editor remains responsible for edits, selection,
  focus and writes. The same display component can host static workspace HTML
  with no script execution. Interactive workspace actions need native
  bindings. A bitmap has no accessible text, links or selection unless the
  app supplies them separately.
- Render on demand off the Slint UI thread and cache by content, theme, scale
  and width. Use the authenticated ERP client for approved same-origin assets
  with bounded input, decode and raster sizes. Drop buffers when their view
  closes. Long documents multiply RGBA allocation by width × height × 4
  across intermediate render buffers, so prefer page-sized or viewport tiles.

## Findings

Keep the native form UI and ERPNext's PDF path. Blitz is the strongest candidate
for a bounded, read-only HTML preview. The fixture preserved the flexbox and grid
layout, raster images, inline SVG, Inter and Burmese fallback. Table columns
and italic synthesis differed from Edge. The Standard invoice had seven
pixel-width table headers. The percentage-width shim did not improve its
score. The invoice column scored 0.9540 at both widths, against 0.9447 with
content hidden, so the screenshot score alone is insufficient to qualify it.

The litehtml embedder laid out basic tables and the sample letterhead. In the
rich fixture, grid stacked into a column, flex gaps disappeared and the
pixel container clipped both scaled PNGs and omitted inline SVG. The patched
font registration changed the Inter rendering, with residual metric differences.
Its timings measure the spike's image-discovery and height prepasses in addition
to the final paint.

Edge and WeasyPrint each produced three pages with the expected section
headings. The live invoice had no letterhead image, so the image check used the
synthetic fixture. The native renderers produce a continuous bitmap and can
apply print media styles. They do not split the document into printed pages.
WeasyPrint's screen approximation needed two pages for the rich fixture even
when given the Edge canvas size.

## Dependency risks

- Blitz 0.3.0-beta.4 and anyrender 0.14.0 / anyrender_vello_cpu 0.18.0 were
  all released in October 2026. Stylo 0.22.0 (MPL-2.0), Taffy 0.15.1 (MIT),
  Parley 0.12.0 and Vello CPU 0.3.0 (MIT or Apache-2.0) also meet the two-week
  age requirement. Slint is pinned to the app's version. Budget for pre-release
  API churn and preserve license notices for the entire locked tree.
- litehtml-rs 0.2.6 is MIT. Its litehtml-sys 0.2.5 dependency combines MIT,
  BSD-3-Clause and Apache-2.0 components. The pinned wrapper needs Windows
  compatibility code for vendored Gumbo and a C++ template symbol. The
  patched pixel container also carries source maintenance cost.
- WeasyPrint uses BSD-3-Clause. Its standalone Windows bundle includes
  Python and Pango dependencies. PDFium adds its own notices and update
  requirements. The bundle size measurement includes the PDFium DLL.
