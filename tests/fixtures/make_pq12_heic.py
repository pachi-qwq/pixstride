"""生成 Pixstride 原创的 12 位 HEIC 夹具，按 MIT OR Apache-2.0 分发。

运行 python -B tests/fixtures/make_pq12_heic.py 输出目录。
生成环境为 pillow-heif 1.9.0、libheif 1.23.7。只在重新生成测试图时需要。
原图由 make_heif_hdr.py 的灰阶和色条码值乘以四得到，未使用外部图像。
"""

from pathlib import Path
import struct
import sys

import pillow_heif


def make(directory):
    directory.mkdir(exist_ok=True, parents=True)
    row = [(4 * (x + 256),) * 3 for x in range(512)]
    bars = [(3200, 720, 720), (720, 3200, 720), (720, 720, 3200), (3600,) * 3]
    colors = [bars[x // 128] for x in range(512)]
    raw = b"".join(struct.pack("<HHH", *pixel) for pixel in row * 32 + colors * 32)
    image = pillow_heif.from_bytes("RGB;12", (512, 64), raw)
    image.save(directory / "pq12.heic", quality=-1, chroma="420",
               save_nclx_profile=True, full_range_flag=1, color_primaries=9,
               transfer_characteristics=16, matrix_coefficients=9)


if __name__ == "__main__":
    make(Path(sys.argv[1]))
