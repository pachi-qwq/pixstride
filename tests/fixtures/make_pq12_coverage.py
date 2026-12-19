"""生成 Pixstride 原创的 12 位 HEIC 覆盖率夹具，按 MIT OR Apache-2.0 分发。

运行 python -B tests/fixtures/make_pq12_coverage.py 输出目录。
生成环境为 pillow-heif 1.9.0、libheif 1.23.7（x265 编码）。
测试直接读取生成的文件，无需安装 Python 编码器。
"""

import hashlib
from pathlib import Path
import struct
import sys

import pillow_heif


def encode(path, height, *, gray, wpp, slices=1):
    width = 512
    raw = bytearray()
    for y in range(height):
        for x in range(width):
            value = 2048 if gray else x * 3600 // (width - 1) + 128 + (y // 8) % 128
            raw.extend(struct.pack("<HHH", value, value, value))
    image = pillow_heif.from_bytes("RGB;12", (width, height), bytes(raw))
    params = {
        "x265:pools": "2" if wpp else "none",
        "x265:frame-threads": "1",
    }
    if wpp:
        params.update({"x265:slices": str(slices), "x265:sao": "1"})
    else:
        params["x265:wpp"] = "0"
        if not gray:
            params.update({"x265:slices": "1", "x265:sao": "0"})
    image.save(
        path, quality=88 if slices == 2 else -1, chroma="420",
        save_nclx_profile=True, full_range_flag=1, color_primaries=9,
        transfer_characteristics=16, matrix_coefficients=9, enc_params=params,
    )
    return path.read_bytes()


def first_slice(data):
    start = data.index(b"mdat") + 4
    size = int.from_bytes(data[start:start + 4], "big")
    return data[start:start + 4 + size]


def keep_slice(container, payload):
    # 夹具为单一主图及单 extent，末四字节记录 extent 的长度。
    start = container.index(b"mdat") + 4
    iloc = container.index(b"iloc") - 4
    end = iloc + int.from_bytes(container[iloc:iloc + 4], "big")
    copy = bytearray(container[:start]) + payload
    copy[end - 4:end] = len(payload).to_bytes(4, "big")
    copy[start - 8:start - 4] = (len(payload) + 8).to_bytes(4, "big")
    return bytes(copy)


def main(directory):
    from tempfile import TemporaryDirectory

    directory.mkdir(parents=True, exist_ok=True)
    names = {
        "pq12-ctb-nonwpp-gray.heic": (False, "102bd001023d58c7f7b8b3807a38d819199d8ac6307f02558e7735efe546aa70"),
        "pq12-ctb-wpp-gray.heic": (True, "c77ddad1d9b4e9da65955bb4fc88b76e45c5943d791b67f040161a9bdd24846f"),
    }
    samples = {}
    with TemporaryDirectory(dir=directory) as scratch_name:
        scratch = Path(scratch_name) / "encoded.heic"
        for name, (wpp, checksum) in names.items():
            samples[name] = (encode(scratch, 512, gray=True, wpp=wpp), checksum)
        whole = encode(scratch, 512, gray=False, wpp=False)
        half = encode(scratch, 256, gray=False, wpp=False)
        # 同一 PPS。保留整图的 512 行声明，只放入编码了前 32 个 CTB 的首片。
        payload = first_slice(half)
        assert payload[6:9] == bytes.fromhex("ac16e0")
        samples["pq12-ctb-nonwpp-missing.heic"] = (
            keep_slice(whole, payload),
            "4b331b72b37fee1864581943f2c710b88980e0dd7eaf7caea93474f41610d974",
        )
        whole = encode(scratch, 512, gray=False, wpp=True, slices=2)
        payload = first_slice(whole)
        assert len(whole) > whole.index(b"mdat") + 4 + len(payload)
        samples["pq12-ctb-wpp-missing.heic"] = (
            keep_slice(whole, payload),
            "279176883b01432c1f54e25be6d425efcb9c78a199c05facfa2326ec0995e5ff",
        )

    for name, (data, checksum) in samples.items():
        actual = hashlib.sha256(data).hexdigest()
        if actual != checksum:
            raise ValueError(f"{name} 不符合已验证样本的 SHA-256，生成结果为 {actual}")
    for name, (data, _) in samples.items():
        (directory / name).write_bytes(data)
        print(name, len(data))


if __name__ == "__main__":
    main(Path(sys.argv[1]))

