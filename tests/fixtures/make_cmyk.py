from pathlib import Path
import argparse
import struct
import subprocess
from PIL import Image, ImageChops, ImageDraw, TiffImagePlugin

COLORS = [(0, 0, 0, 0), (255, 0, 0, 0), (0, 255, 0, 0),
          (0, 0, 255, 0), (0, 0, 0, 255), (40, 100, 180, 64)]


def marker_info(path, expected_transform):
    data = path.read_bytes()
    offset = 2
    sof = adobe = None
    while data[offset + 1] != 0xDA:
        assert data[offset] == 0xFF
        marker = data[offset + 1]
        size, = struct.unpack_from(">H", data, offset + 2)
        body = data[offset + 4:offset + 2 + size]
        if marker in (0xC0, 0xC1, 0xC2):
            sof = (hex(marker), body[0], body[5], body[6::3].hex())
        if marker == 0xEE and body.startswith(b"Adobe"):
            adobe = body[11]
        offset += size + 2
    print(path.name, "SOF", sof, "APP14", adobe)
    assert sof is not None and sof[1:3] == (8, 4)
    assert adobe == expected_transform


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("output", type=Path)
    parser.add_argument("--large", action="store_true")
    args = parser.parse_args()
    root = args.output
    if args.large and root.resolve().is_relative_to(Path(__file__).resolve().parents[2]):
        parser.error('--large output must be outside the repository')
    root.mkdir(parents=True, exist_ok=True)
    width, height = (8192, 8256) if args.large else (96, 80)
    im = Image.new("CMYK", (width, height))
    draw = ImageDraw.Draw(im)
    for i, color in enumerate(COLORS):
        x, y = i % 3, i // 3
        draw.rectangle((x * width // 3, y * height // 2,
                        (x + 1) * width // 3 - 1,
                        (y + 1) * height // 2 - 1), fill=color)
    exif = Image.Exif()
    exif[274] = 6
    directory = TiffImagePlugin.ImageFileDirectory_v2()
    directory[274] = 6
    jpeg = root / "adobe-cmyk.jpg"
    im.save(jpeg, quality=100, subsampling=0, exif=exif)
    marker_info(jpeg, 0)
    tiff = root / "cmyk-raw.tif"
    im.save(tiff, compression="raw", tiffinfo=directory)
    progressive = root / "adobe-cmyk-progressive.jpg"
    im.save(progressive, quality=100, subsampling=0, progressive=True)
    marker_info(progressive, 0)
    im.save(root / "cmyk-lzw.tif", compression="tiff_lzw", tiffinfo=directory,
            strip_size=width * 4 * 8)
    ycck = root / "adobe-ycck.jpg"
    subprocess.run(["magick", str(tiff), "-sampling-factor", "1x1",
                    "-quality", "100", str(ycck)], check=True)
    marker_info(ycck, 2)
    if args.large:
        return
    # Pillow 写 JPEG 时反相 CMYK。先反相输入，再移除 APP14，得到正向墨量。
    direct = root / "direct-cmyk.jpg"
    ImageChops.invert(im).save(direct, quality=100, subsampling=0)
    data = direct.read_bytes()
    assert data[2:6] == b"\xff\xee\x00\x0e"
    direct.write_bytes(data[:2] + data[18:])
    marker_info(direct, None)


if __name__ == "__main__":
    main()
