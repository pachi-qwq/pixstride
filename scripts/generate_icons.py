"""Rebuild Pixstride's ICO files with Python 3.10+ and ImageMagick 7 (RSVG).

Run python -B scripts/generate_icons.py from a checkout. Edit assets/pixstride.svg
for the main mark and the paths below for small sizes and document artwork.
The SVGs in assets/icons are generated. No fonts, downloads, or build hooks.
Reference rasterizer: ImageMagick 7.1.2-38 Q16-HDRI with librsvg 2.40.21.
"""

from pathlib import Path
import struct
import subprocess

ASSETS = Path(__file__).resolve().parents[1] / "assets"
SIZES = (16, 20, 24, 28, 32, 40, 48, 56, 64, 128, 256)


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


# File name, legend, background, ink. The order matches resources 102 to 109.
FILES = (
    ("image", "", "", ""),
    ("jpeg", "JPG", "#D84621", "#FFFFFF"),
    ("png", "PNG", "#1067CB", "#FFFFFF"),
    ("gif", "GIF", "#8240CD", "#FFFFFF"),
    ("webp", "WEBP", "#007C5D", "#FFFFFF"),
    ("bmp", "BMP", "#FFB532", "#482505"),
    ("tiff", "TIFF", "#39CFE5", "#07354C"),
    ("apng", "APNG", "#C92771", "#FFFFFF"),
)

# Bespoke 8-unit capitals. The first number is the ink width, without tracking.
LETTERS = {
    "A": (7, "M0 8L2.4 0H4.6L7 8H5L4.6 6.4H2.4L2 8Z M2.8 4.8H4.2L3.5 2Z"),
    "B": (6, "M0 0H3.4Q5.8 0 5.8 2Q5.8 3.3 4.8 3.8Q6 4.2 6 5.7Q6 8 3.5 8H0Z "
          "M2 1.6V3.1H3.1Q3.9 3.1 3.9 2.35T3.1 1.6Z M2 4.7V6.4H3.2Q4 6.4 4 5.55T3.2 4.7Z"),
    "E": (5, "M0 0H5V1.7H2V3.1H4.7V4.8H2V6.3H5V8H0Z"),
    "F": (5, "M0 0H5V1.8H2V3.3H4.7V5.1H2V8H0Z"),
    "G": (6, "M6 2.6H4Q4 1.7 3 1.7T2 2.9V5.1Q2 6.3 3.1 6.3Q3.8 6.3 4.1 6.1V5H3V3.5H6V7.2"
          "Q5 8 3 8Q0 8 0 5.1V2.9Q0 0 3 0Q6 0 6 2.6Z"),
    "I": (2, "M0 0H2V8H0Z"),
    "J": (5, "M1 0H5V5.2Q5 8 2.1 8Q.9 8 0 7.5L.4 5.8Q1.1 6.2 2 6.2Q3 6.2 3 5V1.8H1Z"),
    "M": (8, "M0 8V0H2.2L4 4L5.8 0H8V8H6V3.9L4.6 6.9H3.4L2 3.9V8Z"),
    "N": (6, "M0 8V0H1.9L4.1 4.3V0H6V8H4.1L1.9 3.7V8Z"),
    "P": (6, "M0 8V0H3.1Q6 0 6 2.8T3.1 5.6H2V8Z M2 1.7V3.9H3Q4 3.9 4 2.8T3 1.7Z"),
    "T": (6, "M0 0H6V1.8H4V8H2V1.8H0Z"),
    "W": (9, "M0 0H2L3 5.2L3.8 1H5.2L6 5.2L7 0H9L7.2 8H5.1L4.5 4.8L3.9 8H1.8Z"),
}


# Five pixels high on the 16 px grid. Leave the counters at least one pixel wide.
INITIALS = {
    "J": "M6 9H11V12Q11 14 8 14T5 12H7Q7 13 8 13T9 12V10H6Z",
    "P": "M5 9H9Q11 9 11 10.5T9 12H7V14H5Z M7 10V11H8.5Q9 11 9 10.5T8.5 10Z",
    "G": "M11 10.5H9Q9 10 8 10T7 11V12Q7 13 8 13H9.3V12H8V11.2H11V13.5Q10 14 8 14"
         "Q5 14 5 12V11Q5 9 8 9Q11 9 11 10.5Z",
    "W": "M4 9H6L6.5 12L7.3 9.5H8.7L9.5 12L10 9H12L10.6 14H8.8L8 11.7L7.2 14H5.4Z",
    "B": "M5 9H9Q12 9 10.4 11.4Q12.3 14 9 14H5Z M7 10V11H9V10Z M7 12V13H9V12Z",
    "T": "M5 9H11V10.25H9V14H7V10.25H5Z",
    "A": "M4.5 14L6.7 9H9.3L11.5 14H9.4L9 13H7L6.6 14Z M7.3 12H8.7L8 10Z",
}


def miniature(label, color, ink, size):
    # Snap both edges of the label and the top of the initial to whole pixels.
    if size == 16:
        mark = f'<path fill="{ink}" fill-rule="evenodd" d="{INITIALS[label[0]]}"/>'
    else:
        width, path = LETTERS[label[0]]
        mark = (f'<path transform="translate({10 - width / 2:g} 11) scale(1 .875)" '
                f'fill="{ink}" fill-rule="evenodd" d="{path}"/>')
    return svg(size, f"""  <g transform="scale({size / 16:g})">
    <path fill="#F2FBFF" stroke="#41617A" stroke-linejoin="round"
          d="M2.5 10 V2.5 Q2.5 1 4 1 H10 L13.5 4.5 V10 Z"/>
    <path fill="#91B7CB" d="M10 1.5 V4.5 H13 Z"/>
    <circle fill="#FF9229" cx="5.5" cy="4" r="1.5"/>
    <path fill="#073C56" d="M5 9L9.5 4.5L13 7.5V10Z"/>
    <path fill="#00C5A0" d="M3 8L6 5.8L10 9H3Z"/>
  </g>
  <rect x="1" y="{size // 2}" width="{size - 2}" height="{size // 2 - 1}" rx="1.5" fill="{color}"/>
  {mark}""")


# Pixel widths at 24 px and 28 px (175% Explorer list). Allow a clear column
# between capitals, even for the four-letter labels.
HINTS = {
    "JPG": ((4, 5, 5), (6, 6, 6)),
    "PNG": ((5, 6, 5), (6, 6, 6)),
    "GIF": ((6, 2, 6), (7, 2, 7)),
    "WEBP": ((6, 3, 4, 4), (6, 4, 4, 5)),
    "BMP": ((5, 6, 5), (6, 8, 6)),
    "TIFF": ((5, 2, 4, 4), (5, 2, 5, 5)),
    "APNG": ((5, 4, 4, 4), (5, 5, 5, 4)),
}


# Wider counters keep the strokes separate at Explorer list sizes.
NARROW = {
    "W": (6, "M0 0H1.2L1.45 6L2.25 2H3.75L4.55 6L4.8 0H6L5.4 8H3.6L3 5L2.4 8H.6Z"),
    "B": (4, "M0 0H2.3Q4 0 4 2Q4 3.5 3.2 3.9Q4 4.3 4 6Q4 8 2.3 8H0Z "
          "M1.2 1.5V3.1H2.2Q2.8 3.1 2.8 2.3T2.2 1.5Z M1.2 4.7V6.5H2.2Q2.8 6.5 2.8 5.6T2.2 4.7Z"),
    "G": (4, "M4 2.4H2.8Q2.8 1.5 2 1.5T1.2 2.5V5.5Q1.2 6.5 2 6.5H2.8V5H2V3.6H4V7.5"
          "Q3.3 8 2 8Q0 8 0 5.5V2.5Q0 0 2 0Q4 0 4 2.4Z"),
}


def legend(text, ink, size):
    if size in (24, 28):
        widths = HINTS[text][0 if size == 24 else 1]
        gap = 1
        y, height = (15, 6) if size == 24 else (17, 8)
        grid = size
    else:
        grid, y, height = 32, 20, 8
        gap = 1.3 if text == "GIF" else 1
        widths = [LETTERS[c][0] for c in text]
        scale = min(26 / (sum(widths) + gap * (len(text) - 1)), 1.15)
        gap *= scale
        widths = [w * scale for w in widths]
    x = (grid - sum(widths) - gap * (len(text) - 1)) / 2
    paths = [f'  <g fill="{ink}" fill-rule="evenodd" transform="scale({32 / grid:g})">']
    for c, box in zip(text, widths):
        w, path = LETTERS[c]
        if c in NARROW and box <= NARROW[c][0]:
            w, path = NARROW[c]
        transform = f"translate({x:g} {y}) scale({box / w:g} {height / 8:g})"
        paths.append(f'    <path transform="{transform}" d="{path}"/>')
        x += box + gap
    paths.append("  </g>")
    return "\n".join(paths)


def document(label, color, ink, size):
    if label and size <= 20:
        return miniature(label, color, ink, size)
    edge = {16: 1.8, 20: 1.6, 24: 1.35}.get(size, 1.1)
    sheet = f"""  <path fill="#F2FBFF" stroke="#41617A" stroke-width="{edge}" stroke-linejoin="round"
        d="M4 5 Q4 1.5 7.5 1.5 H20.5 L28 9 V27 Q28 30.5 24.5 30.5 H7.5 Q4 30.5 4 27 Z"/>
  <path fill="#B4D5E6" stroke="#41617A" stroke-width="{edge}" stroke-linejoin="round"
        d="M20.5 1.5 V6.5 Q20.5 9 23 9 H28 Z"/>"""
    if not label:
        return svg(32, sheet + """
  <circle fill="#FF9229" cx="11.5" cy="10" r="3.5"/>
  <path fill="#073C56" d="M6.5 23 L18.6 12.5 Q19.4 11.8 20.2 12.5 L25.5 17 V26 Q25.5 28 23.5 28 H8.5 Q6.5 28 6.5 26 Z"/>
  <path fill="#00C5A0" d="M6.5 20.5 L11 17 Q11.8 16.4 12.6 17 L25.5 26 Q25.5 28 23.5 28 H8.5 Q6.5 28 6.5 26 Z"/>""")
    scene = """
  <circle fill="#FF9229" cx="10" cy="7.5" r="2.8"/>
  <path fill="#073C56" d="M7 20 L17.5 10.2 Q18.3 9.5 19.1 10.2 L27.45 17 V21 H7 Z"/>
  <path fill="#00C5A0" d="M4.55 16.5 L10.6 11.8 Q11.4 11.2 12.2 11.8 L24 21 H4.55 Z"/>"""
    band = ('  <rect x="1" y="17" width="30" height="14" rx="3" '
            f'fill="{color}" stroke="#FFFFFF" stroke-width=".6"/>')
    return svg(32, f"{sheet}{scene}\n{band}\n{legend(label, ink, size)}")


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
    for name, label, color, ink in FILES:
        source = document(label, color, ink, 256)
        (ASSETS / "icons" / f"{name}.svg").write_text(source, encoding="utf-8", newline="\n")
        write_icon(name, lambda size: document(label, color, ink, size))
