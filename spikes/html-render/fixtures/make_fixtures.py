#!/usr/bin/env python3
"""Build self-contained HTML fixtures so every renderer gets identical input.

    python make_fixtures.py [dir-with printview.html + print.bundle.css]

Real invoice fixtures go to fixtures/private/ (git-ignored: ERP data).
The synthetic island fixture (rich.html) needs no server.
"""
from __future__ import annotations

import base64
import io
import re
import sys
from pathlib import Path

from PIL import Image, ImageDraw

HERE = Path(__file__).resolve().parent
FONTS = HERE.parents[2] / "desktop-frontend/crates/khitmee-desktop/ui/fonts"


def data_url(mime: str, payload: bytes) -> str:
    return f"data:{mime};base64,{base64.b64encode(payload).decode()}"


def logo() -> bytes:
    img = Image.new("RGBA", (240, 120), (0, 0, 0, 0))
    draw = ImageDraw.Draw(img)
    draw.rounded_rectangle((0, 0, 239, 119), 24, fill=(36, 94, 168, 255))
    draw.ellipse((24, 24, 96, 96), fill=(255, 196, 0, 255))
    draw.polygon([(130, 96), (175, 24), (220, 96)], fill=(255, 255, 255, 220))
    out = io.BytesIO()
    img.save(out, "PNG")
    return out.getvalue()


def inter_face() -> str:
    font = data_url("font/ttf", (FONTS / "Inter-VariableFont.ttf").read_bytes())
    return (
        "<style>@font-face{font-family:'InterVariable';"
        f"src:url({font}) format('truetype');font-weight:100 900;}}</style>"
    )


def column_shim(page: str) -> str:
    """Candidate embedder workaround: Frappe emits pixel `th` widths that exceed
    the table. Browsers shrink them; rewrite to proportional fixed layout."""

    def table(match: re.Match) -> str:
        html = match.group(0)
        widths = [int(w) for w in re.findall(r"<th[^>]*style=\"width:\s*(\d+)px", html)]
        if not widths:
            return html
        total = sum(widths)
        html = re.sub(
            r"(<th[^>]*style=\"width:\s*)(\d+)px",
            lambda m: f"{m.group(1)}{int(m.group(2)) * 100 / total:.3f}%",
            html,
        )
        return html.replace("<table ", '<table style="table-layout:fixed;width:100%" ', 1)

    return re.sub(r"<table(?:(?!</table>).)*</table>", table, page, flags=re.S)


def private_invoice(src: Path) -> None:
    page = (src / "printview.html").read_text(encoding="utf-8")
    css = (src / "print.bundle.css").read_text(encoding="utf-8")
    page = re.sub(r"<script\b.*?</script>", "", page, flags=re.S)
    page = re.sub(r'<div class="action-banner print-hide">.*?</div>', "", page, count=1, flags=re.S)
    page, n = re.subn(r"<link[^>]+print\.bundle[^>]+>", lambda _: f"<style>{css}</style>", page)
    assert n == 1, "print bundle link not found"
    out = HERE / "private"
    out.mkdir(exist_ok=True)
    (out / "invoice.html").write_text(page, encoding="utf-8")
    (out / "invoice_shim.html").write_text(column_shim(page), encoding="utf-8")
    (out / "invoice_inter.html").write_text(page.replace("</head>", inter_face() + "</head>"), encoding="utf-8")

    # Multi-page stress: ~100 item rows and explicit page breaks.
    body = re.search(r"<tbody>(?:(?!</tbody>).)*?data-fieldname=.item_(?:code|name).*?</tbody>", page, re.S)
    if body is None:
        body = max(re.finditer(r"<tbody>.*?</tbody>", page, re.S), key=lambda m: m.group(0).count("<tr"))
    rows = re.findall(r"<tr\b.*?</tr>", body.group(0), re.S)
    long_rows = "".join((rows * (100 // max(len(rows), 1) + 1))[:100])
    long = page[: body.start()] + f"<tbody>{long_rows}</tbody>" + page[body.end() :]
    extra = (
        '<div class="page-break"></div><div class="page-break"><h3>Terms and Conditions</h3>'
        + "<p>Goods once sold are not returnable. Payment is due within fourteen days.</p>" * 30
        + "</div><div class='page-break'><h3>Annex</h3><p>Third page.</p></div>"
    )
    marker = long.rindex("</body>")
    marker = long.rindex("</div>", 0, long.rindex("</div>", 0, marker))
    long = long[:marker] + extra + long[marker:]
    (out / "long.html").write_text(long, encoding="utf-8")
    (out / "long_shim.html").write_text(column_shim(long), encoding="utf-8")
    print("private fixtures:", len(rows), "source item rows")


RICH = """<!DOCTYPE html>
<html><head><meta charset="utf-8">{inter}<style>
body {{ margin:0; padding:24px; font-family:'InterVariable','Segoe UI',sans-serif; font-size:14px; color:#171717; background:#fff; line-height:1.5; }}
h1,h2,h3 {{ margin:12px 0 8px; }}
.card {{ border:1px solid #e2e2e2; border-radius:8px; padding:16px; margin-bottom:16px; }}
.ql-editor p {{ margin:0 0 8px; }}
.ql-align-center {{ text-align:center; }}
.ql-align-right {{ text-align:right; }}
.ql-align-justify {{ text-align:justify; }}
.ql-indent-1 {{ padding-left:3em; }}
blockquote {{ border-left:4px solid #ccc; margin:5px 0; padding-left:16px; }}
pre {{ background:#23241f; color:#f8f8f2; border-radius:3px; padding:5px 10px; font-family:Consolas,monospace; }}
table {{ border-collapse:collapse; width:100%; }}
td,th {{ border:1px solid #d1d8dd; padding:6px 8px; text-align:left; }}
tr:nth-child(even) td {{ background:#f8f8f8; }}
.shortcuts {{ display:flex; gap:12px; flex-wrap:wrap; }}
.tile {{ flex:1 1 220px; border-radius:12px; padding:16px; color:#fff; background:linear-gradient(135deg,#2490ef,#7b3fe4); box-shadow:0 4px 12px rgba(0,0,0,.18); }}
.tile b {{ display:block; font-size:28px; }}
.grid {{ display:grid; grid-template-columns:repeat(3,1fr); gap:12px; margin-top:12px; }}
.grid div {{ background:#f3f3f3; border-radius:8px; padding:12px; text-transform:uppercase; letter-spacing:.04em; }}
.badge {{ display:inline-block; padding:2px 8px; border-radius:999px; background:#e4faeb; color:#16794c; font-size:12px; }}
</style></head><body>
<div class="card"><div class="ql-editor read-mode">
<h1>Delivery instructions</h1>
<p>Please <strong>verify the seal</strong> and <em>count every carton</em> before you <u>sign</u>. <s>Cash only</s> <a href="#">See policy</a>.</p>
<p class="ql-align-center"><span style="color: rgb(230, 0, 0);">Handle with care</span> &middot; <span style="background-color: rgb(255, 255, 0);">Fragile</span></p>
<h2>Checklist</h2>
<ol><li>Check the invoice number</li><li>Match quantities<ul><li>Cartons</li><li>Loose units</li></ul></li><li class="ql-indent-1">Photograph damage</li></ol>
<blockquote>Goods remain our property until paid in full.</blockquote>
<pre class="ql-syntax">total = sum(row.amount for row in items)</pre>
<p class="ql-align-justify">Distribution routes are planned each evening for the following day, and a rider may be reassigned when a township road is closed; the counter should confirm the new window with the customer before releasing stock.</p>
<p>&#4121;&#4156;&#4116;&#4154;&#4121;&#4140;&#4101;&#4140; &middot; 1,250,000 MMK &middot; <span class="badge">Paid</span></p>
</div></div>
<div class="card"><h3>Custom HTML block</h3>
<div class="shortcuts"><div class="tile">Sales today<b>128</b></div><div class="tile">Outstanding<b>4.2M</b></div><div class="tile">Low stock<b>17</b></div></div>
<div class="grid"><div>Counter</div><div>Warehouse</div><div>Accounts</div></div></div>
<div class="card"><h3>HTML field: images and tables</h3>
<p><img src="{logo}" width="160" alt="data url logo"> <img src="files/spike-logo.png" width="120" alt="relative file logo">
<svg width="64" height="64" viewBox="0 0 16 16" fill="none" stroke="#1f272e" stroke-width="2"><path d="M2 9.7L5.3 13L14 3" stroke-linecap="round" stroke-linejoin="round"/></svg></p>
<table><thead><tr><th>Item</th><th style="text-align:right">Qty</th><th style="text-align:right">Rate</th><th style="text-align:right">Amount</th></tr></thead>
<tbody><tr><td>Premier Coffee 3in1 (30 sticks)</td><td style="text-align:right">12</td><td style="text-align:right">6,500</td><td style="text-align:right">78,000</td></tr>
<tr><td>Royal-D Electrolyte</td><td style="text-align:right">4</td><td style="text-align:right">9,200</td><td style="text-align:right">36,800</td></tr>
<tr><td colspan="3"><strong>Grand total</strong></td><td style="text-align:right"><strong>114,800</strong></td></tr></tbody></table></div>
</body></html>
"""


def main() -> None:
    png = logo()
    (HERE / "private/assets/files").mkdir(parents=True, exist_ok=True)
    (HERE / "private/assets/files/spike-logo.png").write_bytes(png)
    rich = RICH.format(inter="<!--inter-->", logo=data_url("image/png", png))
    (HERE / "rich.html").write_text(rich, encoding="utf-8", newline="\r\n")
    (HERE / "private").mkdir(exist_ok=True)
    (HERE / "private/rich_inter.html").write_text(rich.replace("<!--inter-->", inter_face()), encoding="utf-8")
    (HERE / "private/paged.html").write_text("""<!doctype html>
<html><head><meta charset="utf-8"><style>
@page { size: A4; margin: 16mm; }
body { font: 16px 'Segoe UI', sans-serif; margin: 24px; color: #171717; }
.letterhead { border-bottom: 3px solid #245ea8; }
.page { margin-bottom: 24px; }
.print-only { display: none; }
@media print {
    body { margin: 0; }
    .page + .page { break-before: page; page-break-before: always; }
    .print-only { display: block; }
}
</style></head><body>
<div class="page"><div class="letterhead"><img src="files/spike-logo.png" width="120" height="60">
<strong>Sample letterhead</strong></div><h1>First page</h1></div>
<div class="page"><h1>Second page</h1><p class="print-only">Print media applied</p></div>
<div class="page"><h1>Third page</h1></div>
</body></html>
""", encoding="utf-8")
    if len(sys.argv) > 1:
        private_invoice(Path(sys.argv[1]))


if __name__ == "__main__":
    main()
