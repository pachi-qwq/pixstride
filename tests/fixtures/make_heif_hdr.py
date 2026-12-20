"""生成 Pixstride 原创的 BT.2020 PQ 渐变与色条，按 MIT OR Apache-2.0 分发。

运行 python -B tests/fixtures/make_heif_hdr.py tests/fixtures。
本机使用 pillow-heif 1.9.0、libheif 1.23.7 和 FFmpeg 的 libaom-av1。
上方是 512 个连续的 10 位灰阶，下方是 RGB 和亮灰色块。
8 位对照保留 PQ 标记，用来验证解码器不会误判源位深。
"""

from pathlib import Path
import struct
import subprocess
import sys

import pillow_heif

WIDTH, HEIGHT = 512, 64
BARS = [(800, 180, 180), (180, 800, 180), (180, 180, 800), (900, 900, 900)]


def make(directory):
    directory.mkdir(exist_ok=True, parents=True)
    row = [(x + 256,) * 3 for x in range(WIDTH)]
    bars = [BARS[x // 128] for x in range(WIDTH)]
    pixels = row * 32 + bars * 32
    raw = b"".join(struct.pack("<HHH", *pixel) for pixel in pixels)
    heif = pillow_heif.from_bytes("RGB;10", (WIDTH, HEIGHT), raw)
    heif.save(directory / "pq10.heic", quality=-1, chroma="420", save_nclx_profile=True,
              full_range_flag=1, color_primaries=9, transfer_characteristics=16, matrix_coefficients=9)
    planar = b"".join(struct.pack("<H", p[i]) for i in (1, 2, 0) for p in pixels)
    subprocess.run([
        "ffmpeg", "-v", "error", "-y", "-f", "rawvideo", "-pix_fmt", "gbrp10le",
        "-s", f"{WIDTH}x{HEIGHT}", "-i", "pipe:0", "-frames:v", "1",
        "-vf", "scale=out_color_matrix=bt2020:out_range=full,format=yuv420p10le,"
        "setparams=color_primaries=bt2020:color_trc=smpte2084:colorspace=bt2020nc:range=full",
        "-c:v", "libaom-av1", "-threads", "3", "-crf", "0", "-still-picture", "1",
        "-colorspace", "bt2020nc", "-color_primaries", "bt2020", "-color_trc", "smpte2084",
        "-color_range", "pc", str(directory / "pq10.avif"),
    ], input=planar, check=True)
    low = bytes(x // 2 for x in range(WIDTH) for _ in range(3)) * HEIGHT
    control = pillow_heif.from_bytes("RGB", (WIDTH, HEIGHT), low)
    control.save(directory / "pq8.heic", quality=-1, chroma="420", save_nclx_profile=True,
                 full_range_flag=1, color_primaries=9, transfer_characteristics=16, matrix_coefficients=9)
    for name in ("pq10.avif", "pq10.heic", "pq8.heic"):
        path = directory / name
        data = path.read_bytes()
        nclx = bytes.fromhex("6e636c7800090010000980")
        depth = 8 if name == "pq8.heic" else 10
        assert nclx in data and b"pixi" + bytes([0, 0, 0, 0, 3, depth, depth, depth]) in data
        fields = subprocess.check_output([
            "ffprobe", "-v", "error", "-show_entries",
            "stream=width,height,codec_name,pix_fmt,color_transfer,color_primaries,color_space,color_range",
            "-of", "compact", str(path),
        ], text=True).strip()
        print(name, len(data), fields)
        assert "color_transfer=smpte2084" in fields and "color_primaries=bt2020" in fields
        if depth == 10:
            assert "pix_fmt=yuv420p10le" in fields
        else:
            assert "pix_fmt=yuv420p|" in fields or "pix_fmt=yuvj420p|" in fields


if __name__ == "__main__":
    make(Path(sys.argv[1]))
