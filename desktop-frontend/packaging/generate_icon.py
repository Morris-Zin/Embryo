"""Generate the multi-resolution Windows icon (khitmee.ico) for Khitmee Desktop."""

from __future__ import annotations

from pathlib import Path
from PIL import Image, ImageDraw

# Brand colors from desktop-frontend/crates/khitmee-desktop/ui/theme.slint
ACCENT_BG = (20, 108, 67, 255)        # #146c43
ACCENT_BORDER = (15, 81, 50, 255)     # #0f5132
ACCENT_HIGHLIGHT = (28, 134, 84, 255) # subtle top highlight
WHITE = (255, 255, 255, 255)
SOFT_MINT = (231, 246, 238, 255)      # #e7f6ee

ICO_SIZES = [(16, 16), (24, 24), (32, 32), (48, 48), (64, 64), (128, 128), (256, 256)]


def render_master(size: int = 512) -> Image.Image:
    """Render a crisp geometric 'K' emblem on an emerald rounded-square badge."""
    img = Image.new("RGBA", (size, size), (0, 0, 0, 0))
    draw = ImageDraw.Draw(img)

    pad = int(size * 0.06)
    radius = int(size * 0.20)
    border_w = max(2, int(size * 0.025))

    # Rounded emerald badge
    draw.rounded_rectangle(
        [pad, pad, size - pad, size - pad],
        radius=radius,
        fill=ACCENT_BG,
        outline=ACCENT_BORDER,
        width=border_w,
    )

    # Subtle inner top bevel bar
    inner_pad = pad + int(size * 0.06)
    draw.rounded_rectangle(
        [inner_pad, inner_pad, size - inner_pad, int(size * 0.44)],
        radius=int(radius * 0.65),
        fill=ACCENT_HIGHLIGHT,
    )
    # Blend bottom half back to ACCENT_BG so only subtle upper sheen remains
    draw.rectangle(
        [inner_pad, int(size * 0.24), size - inner_pad, int(size * 0.46)],
        fill=ACCENT_BG,
    )

    # Bold geometric 'K' monogram
    left = int(size * 0.29)
    stem_w = int(size * 0.115)
    top = int(size * 0.23)
    bottom = int(size * 0.77)
    mid_y = int(size * 0.50)
    right = int(size * 0.73)

    # Vertical stem
    draw.rounded_rectangle(
        [left, top, left + stem_w, bottom],
        radius=int(size * 0.025),
        fill=WHITE,
    )

    # Upper diagonal arm
    arm_w = int(size * 0.125)
    draw.polygon(
        [
            (left + stem_w - int(size * 0.01), mid_y + int(size * 0.01)),
            (right - arm_w, top),
            (right, top),
            (left + stem_w + int(size * 0.085), mid_y + int(size * 0.04)),
        ],
        fill=WHITE,
    )

    # Lower diagonal leg (soft mint tint for depth)
    draw.polygon(
        [
            (left + stem_w + int(size * 0.01), mid_y - int(size * 0.04)),
            (left + stem_w + int(size * 0.115), mid_y - int(size * 0.075)),
            (right + int(size * 0.01), bottom),
            (right - arm_w, bottom),
        ],
        fill=SOFT_MINT,
    )

    return img


def generate_ico(output_path: Path) -> Path:
    output_path.parent.mkdir(parents=True, exist_ok=True)
    master = render_master(512)
    master.save(output_path, format="ICO", sizes=ICO_SIZES)
    return output_path


def main() -> None:
    desktop_root = Path(__file__).resolve().parent.parent
    ico_path = desktop_root / "crates" / "khitmee-desktop" / "assets" / "khitmee.ico"
    generate_ico(ico_path)
    print(f"Generated {ico_path} ({ico_path.stat().st_size} bytes)")


if __name__ == "__main__":
    main()
