# /// script
# requires-python = ">=3.11"
# dependencies = ["pillow"]
# ///
import subprocess
import sys
import tempfile
from pathlib import Path

from PIL import Image, ImageDraw

CANVAS = 1024
SHAPE = 824
RADIUS = int(SHAPE * 0.2237)
SIZES = [16, 32, 128, 256, 512]


def squircle_mask(size: int, radius: int) -> Image.Image:
    scale = 4
    mask = Image.new("L", (size * scale, size * scale), 0)
    ImageDraw.Draw(mask).rounded_rectangle(
        (0, 0, size * scale - 1, size * scale - 1), radius=radius * scale, fill=255
    )
    return mask.resize((size, size), Image.LANCZOS)


def save(image: Image.Image, path: Path) -> None:
    image.quantize(colors=256, method=Image.Quantize.FASTOCTREE).save(path, optimize=True)


def build(source: Path, out: Path) -> None:
    art = Image.open(source).convert("RGBA")
    side = min(art.size)
    left = (art.width - side) // 2
    top = (art.height - side) // 2
    art = art.crop((left, top, left + side, top + side)).resize((SHAPE, SHAPE), Image.LANCZOS)
    art.putalpha(squircle_mask(SHAPE, RADIUS))
    canvas = Image.new("RGBA", (CANVAS, CANVAS), (0, 0, 0, 0))
    offset = (CANVAS - SHAPE) // 2
    canvas.alpha_composite(art, (offset, offset))

    with tempfile.TemporaryDirectory() as tmp:
        iconset = Path(tmp) / "ogre.iconset"
        iconset.mkdir()
        for size in SIZES:
            save(canvas.resize((size, size), Image.LANCZOS), iconset / f"icon_{size}x{size}.png")
            save(
                canvas.resize((size * 2, size * 2), Image.LANCZOS),
                iconset / f"icon_{size}x{size}@2x.png",
            )
        subprocess.run(["iconutil", "-c", "icns", str(iconset), "-o", str(out)], check=True)
    save(canvas.resize((512, 512), Image.LANCZOS), out.with_suffix(".png"))


if __name__ == "__main__":
    build(Path(sys.argv[1]), Path(sys.argv[2]))
