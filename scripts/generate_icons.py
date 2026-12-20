"""Rebuild Pixstride's ICO files with Python 3.10+ and ImageMagick 7 (RSVG).

Run python -B scripts/generate_icons.py from a checkout. No fonts, downloads,
or build hooks. All artwork, including the lettering, is drawn for Pixstride.
"""

from pathlib import Path
import struct
import subprocess

ASSETS = Path(__file__).resolve().parents[1] / "assets"
SIZES = (16, 20, 24, 32, 40, 48, 64, 128, 256)


def svg(size, body):
    return (f'<svg xmlns="http://www.w3.org/2000/svg" width="256" height="256" '
            f'viewBox="0 0 {size} {size}">\n{body}\n</svg>\n')


def brand(size):
    if size > 24:
        return (ASSETS / "pixstride.svg").read_text(encoding="utf-8")
    # At small sizes widen the step, enlarge the sun and align the top edge.
    return svg(16, """  <path fill="#00C5A0" stroke="#93E1D6" stroke-width=".66" stroke-linejoin="round"
        d="M2.5 3.5 Q3 1 5.2 1 H12 Q16 1 15 5.5 L14.5 8.5 Q14 11.5 11 11.5
           H7.5 L10 9 H7.5 L5 14 Q4.5 15 3.4 15 H2 Q.6 15 1 13 Z"/>
  <path fill="#073C56" d="M1 13 L2.5 3.5 Q3 1 5.2 1 H12 Q16 1 15 5.5 L14.583 8
                         L10.75 5 L4.5 9.5 Z"/>
  <path fill="#EEFFFA" d="M4.5 9.5 L5.5 4 Q5.6 3.5 6.2 3.5 H11.5 Q13.5 3.5 13 5.5
                         L12.84 6.64 L10.75 5 Z"/>
  <circle fill="#FF8B17" cx="7.4" cy="5.5" r="1.32"/>""")


def rasterize(source, size):
    # Render on an 8x grid and average coverage before writing straight alpha.
    pixels = size * 8
    source = source.replace('width="256" height="256"', f'width="{pixels}" height="{pixels}"')
    return subprocess.run(
        ["magick", "-background", "none", "RSVG:-", "-filter", "Box",
         "-resize", f"{size}x{size}", "-depth", "8", "-strip",
         "-define", "png:compression-level=9", "PNG32:-"],
        input=source.encode(), stdout=subprocess.PIPE, check=True,
    ).stdout


def write_icon(name, artwork):
    frames = [rasterize(artwork(size), size) for size in SIZES]
    directory = bytearray(struct.pack("<HHH", 0, 1, len(frames)))
    offset = 6 + 16 * len(frames)
    for size, frame in zip(SIZES, frames):
        if struct.unpack_from(">IIBB", frame, 16) != (size, size, 8, 6):
            raise ValueError(f"{name}: expected {size}px RGBA")
        side = size % 256  # In an ICO directory, zero denotes 256 pixels.
        directory.extend(struct.pack("<BBBBHHII", side, side, 0, 0, 1, 32, len(frame), offset))
        offset += len(frame)
    path = ASSETS / "icons" / f"{name}.ico"
    path.write_bytes(directory + b"".join(frames))
    print(f"{path.name}: {offset} bytes")


if __name__ == "__main__":
    (ASSETS / "icons").mkdir(parents=True, exist_ok=True)
    write_icon("pixstride", brand)
