"""Generate original tray symbols and an amber angular hex-fan app icon.

Run: python tools/gen_icons.py
Writes raw 32x32 tray and 256x256 app RGBA plus the multi-size ICO to assets/;
review montages are written only to the ignored artifacts/ directory.
"""

import math
import os
from PIL import Image, ImageDraw, ImageFont

SIZE = 32

# Runtime Band order is fixed: Cold / Warm / Hot.
STATES = ("cold", "warm", "hot")

BODY = (56, 44, 23, 255)       # Softer amber-brown tile
AMBER = (230, 196, 101, 255)   # Muted gold fan, not bright yellow
OUTLINE = (12, 10, 6, 255)     # Deep outline separates each blade
FONT = "C:/Windows/Fonts/seguiemj.ttf"
GLYPHS = {"cold": "\u2744\uFE0F", "warm": "\U0001F4A8", "hot": "\U0001F525"}
TRANSPARENT = (0, 0, 0, 0)

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
ASSETS = os.path.join(ROOT, "assets")
ARTIFACTS = os.path.join(ROOT, "artifacts")


def render(state, size=SIZE):
    """Preserve the original snowflake, steam and flame artwork byte-for-byte."""
    canvas = SIZE * 16
    image = Image.new("RGBA", (canvas, canvas), TRANSPARENT)
    draw = ImageDraw.Draw(image)
    font = ImageFont.truetype(FONT, SIZE * 4)
    origin = canvas // 4
    try:
        draw.text((origin, origin), GLYPHS[state], font=font, embedded_color=True)
    except TypeError:
        draw.text((origin, origin), GLYPHS[state], font=font)
    bbox = image.getbbox()
    if bbox:
        image = image.crop(bbox)
    width, height = image.size
    scale = SIZE / max(width, height)
    width, height = max(1, round(width * scale)), max(1, round(height * scale))
    image = image.resize((width, height), Image.Resampling.LANCZOS)
    tile = Image.new("RGBA", (SIZE, SIZE), TRANSPARENT)
    tile.paste(image, ((SIZE - width) // 2, (SIZE - height) // 2), image)
    return tile if size == SIZE else tile.resize((size, size), Image.Resampling.LANCZOS)


def render_app_icon(size=256):
    """Render an outlined, three-blade hex fan on the amber-brown tile."""
    oversample = 4
    scale = size * oversample
    image = Image.new("RGBA", (scale, scale), TRANSPARENT)
    draw = ImageDraw.Draw(image)
    draw.rounded_rectangle(
        [0, 0, scale - 1, scale - 1], radius=int(scale * 0.22), fill=BODY
    )
    center = scale / 2
    points = (
        (0, -0.14), (0.11, -0.075), (0.11, 0.035),
        (0, 0.14), (-0.11, 0.035), (-0.11, -0.075),
    )
    stroke = max(0.85, size * 0.018) * oversample
    for angle in (0, 120, 240):
        radians = math.radians(angle)
        cosine, sine = math.cos(radians), math.sin(radians)
        blade = []
        for x, y in points:
            x, y = x * size, (y - 0.3) * size
            blade.append((
                center + (x * cosine - y * sine) * oversample,
                center + (x * sine + y * cosine) * oversample,
            ))
        draw.polygon(blade, fill=AMBER, outline=OUTLINE, width=round(stroke))

    def hexagon(radius):
        return [
            (center + math.cos(math.radians(angle)) * radius * size * oversample,
             center + math.sin(math.radians(angle)) * radius * size * oversample)
            for angle in (-90, -30, 30, 90, 150, 210)
        ]

    draw.polygon(hexagon(0.09), fill=OUTLINE)
    draw.polygon(hexagon(0.052), fill=AMBER)
    return image.resize((size, size), Image.Resampling.LANCZOS)


def render_size_preview():
    """Native 1x plus nearest-neighbor 3x on dark and light shell surfaces."""
    image = Image.new("RGB", (720, 800), BODY[:3])
    draw = ImageDraw.Draw(image)
    draw.text((12, 10), "PAVECONEL / ORIGINAL SYMBOLS / ANGULAR HEX FAN",
              fill=AMBER[:3])
    for row, size in enumerate((16, 16, 24, 24, 32, 32)):
        top = 32 + row * 128
        dark = row % 2 == 0
        background = BODY[:3] if dark else (228, 219, 198)
        ink = AMBER[:3] if dark else BODY[:3]
        draw.rectangle((0, top, 719, top + 127), fill=background)
        for col, name in enumerate(("app", "cold", "warm", "hot")):
            draw.text((col * 180 + 12, top + 8), f"{name.upper()} / {size} PX", fill=ink)
            icon = render_app_icon(size) if name == "app" else render(name, size)
            for scale, left in ((1, 12), (3, 64)):
                scaled = icon.resize((size * scale, size * scale), Image.Resampling.NEAREST)
                image.paste(scaled, (col * 180 + left, top + 78 - size * scale // 2), scaled)
    return image


def main():
    os.makedirs(ASSETS, exist_ok=True)
    os.makedirs(ARTIFACTS, exist_ok=True)
    tiles = []
    for name in STATES:
        img = render(name)
        raw = img.tobytes()  # RGBA, row-major, top-down
        path = os.path.join(ASSETS, f"icon_{name}.rgba")
        with open(path, "wb") as fh:
            fh.write(raw)
        print(f"{name:5} original   -> {path}  {len(raw)} bytes")
        tiles.append((name, img))

    # 4x montage on a checkerboard so transparency and colour are both visible.
    scale = 4
    pad = 8
    tile = SIZE * scale
    width = len(tiles) * (tile + pad) + pad
    height = tile + 2 * pad
    prev = Image.new("RGB", (width, height), (255, 255, 255))
    d = ImageDraw.Draw(prev)
    for i in range(0, width, 8):
        for j in range(0, height, 8):
            if (i // 8 + j // 8) % 2 == 0:
                d.rectangle([i, j, i + 7, j + 7], fill=(220, 220, 220))
    for idx, (name, img) in enumerate(tiles):
        big = img.resize((tile, tile), Image.NEAREST)
        prev.paste(big, (pad + idx * (tile + pad), pad), big)
    out = os.path.join(ARTIFACTS, "icon_preview.png")
    prev.save(out)
    print("preview ->", out)

    # Keep the high-resolution source for the live panel; embed the multi-size .ico for shell use.
    app = render_app_icon()
    app_path = os.path.join(ASSETS, "app.rgba")
    with open(app_path, "wb") as fh:
        fh.write(app.tobytes())
    print(f"app   fan-tile   -> {app_path}  {256 * 256 * 4} bytes")

    ico_path = os.path.join(ASSETS, "paveconel.ico")
    ico_sizes = [(n, n) for n in (16, 24, 32, 48, 64, 128, 256)]
    app.save(
        ico_path,
        sizes=ico_sizes,
        append_images=[render_app_icon(w) for w, _ in ico_sizes[:-1]],
    )
    print("app   icon       ->", ico_path)

    app.save(os.path.join(ARTIFACTS, "app_icon_preview.png"))
    size_preview = os.path.join(ARTIFACTS, "icon_sizes_preview.png")
    render_size_preview().save(size_preview)
    print("shell-size preview ->", size_preview)


if __name__ == "__main__":
    main()
