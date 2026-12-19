"""生成 tests/fixtures 下的 AVIF 与 HEIC 夹具，并可用 --check 复核结构与字节。

两份夹具（64x48，各约 0.5 KB）都由本脚本自行构造：纯色块加一条渐变，没有摄影内容、
没有第三方样本，声明原创并随仓库许可证（MIT OR Apache-2.0）分发。

像素由闭式公式给出，Rust 侧的判据全部建立在这三个量上：

    R = 255 if x < 32 else 20      # 竖直分界，左亮右暗
    G = 255 if y < 24 else 40      # 水平分界，上亮下暗
    B = (x * 4) & 255              # 沿 x 单调递增的横向渐变

于是"左右有没有被换过来""上下有没有被翻""图是不是这张图"三件事各自对应一个通道，
不需要拿解码后的精确字节当判据——AVIF/HEIC 都是**有损**编码，字节本来就不该逐位相等。

编码方式与版本（2026-12-19 本机实测记录）：

* AVIF：Pillow 13.0.0 内置的 libavif + AV1 编码器（``features.check('avif')`` 为真才可用），
  ``quality=90``，容器 ``ftyp`` 品牌 ``avif mif1 miaf MA1B``。
* HEIC：pillow-heif 1.9.0（内含 libheif 1.23.7）+ x265，按扩展名 ``.heic`` 落品牌
  ``mif1 heic miaf``，图像项属性块里是 ``hvcC`` 而不是 ``av01``——这两点是 --check 的硬判据。

**有损编码不可跨版本复现字节**，所以本脚本把提交进仓库的那两份文件的 SHA-256 记在
``RECORDED`` 里：升级 Pillow / libheif / libavif 之后重跑 ``--write``，结构判据仍应全过
（``--verify-structure``），字节判据会主动报出差异（退出码 4），由人决定是否把新指纹
重新记进本文件。差异出现时不许悄悄改掉指纹当没发生。

用法::

    python -B tests/fixtures/make_avif_heic.py --write              # 重新生成两份（覆盖写）
    python -B tests/fixtures/make_avif_heic.py --check              # 结构 + 字节指纹
    python -B tests/fixtures/make_avif_heic.py --verify-structure   # 只查结构
    python -B tests/fixtures/make_avif_heic.py --selftest           # 证明上面两条判据真有区分力

退出码把四种情形分开，免得"环境不对""文件坏了""工具链换了"长成同一个样子::

    0  通过
    1  环境或用法问题（缺 Pillow / 缺 AVIF 或 HEIF 编码能力 / 参数错）
    2  夹具文件不存在
    3  结构不符（品牌、ispe 声明尺寸、hvcC/av01 归属、截断）
    4  结构对但字节与 RECORDED 指纹不同（工具链换版，需要人来重新记录）
"""

from __future__ import annotations

import argparse
import hashlib
import struct
import sys
import tempfile
from pathlib import Path

FIXTURE_DIR = Path(__file__).resolve().parent
WIDTH = 64
HEIGHT = 48

AVIF_NAME = "formats-avif-64x48.avif"
HEIC_NAME = "formats-heic-64x48.heic"

# 提交进仓库的那两份字节的 SHA-256（--write 在同版本工具链下重跑应逐字节复现）。
RECORDED = {
    AVIF_NAME: "edf98976029c5da642b2e46abad64a0e2d7a2fe7533754b43a0f6fc91ff9aaea",
    HEIC_NAME: "380b43b0388477ac77fe37ab8e18e3106283047a24c18e2d2ea59d2382b4d1b4",
}

# 结构判据：ftyp 的 major brand、必需的 compatible brands、图像项属性块里必须出现的编码配置盒。
EXPECTED_MAJOR = {AVIF_NAME: "avif", HEIC_NAME: "heic"}
EXPECTED_COMPAT = {
    AVIF_NAME: ("avif", "mif1", "miaf", "MA1B"),
    HEIC_NAME: ("mif1", "heic", "miaf"),
}
EXPECTED_CODEC_BOX = {AVIF_NAME: b"av01", HEIC_NAME: b"hvcC"}
FORBIDDEN_CODEC_BOX = {AVIF_NAME: b"hvcC", HEIC_NAME: b"av01"}


def source_pixels() -> list[int]:
    """按闭式公式生成 64x48 的 RGB 字节串。"""
    data = bytearray()
    for y in range(HEIGHT):
        for x in range(WIDTH):
            data += bytes(
                (
                    255 if x < WIDTH // 2 else 20,
                    255 if y < HEIGHT // 2 else 40,
                    (x * 4) & 0xFF,
                )
            )
    return list(data)


def build_image():
    from PIL import Image

    image = Image.new("RGB", (WIDTH, HEIGHT))
    image.putdata(
        [
            (255 if x < WIDTH // 2 else 20, 255 if y < HEIGHT // 2 else 40, (x * 4) & 0xFF)
            for y in range(HEIGHT)
            for x in range(WIDTH)
        ]
    )
    return image


def require_capabilities() -> None:
    """环境不满足时以退出码 1 退出，不写任何文件、也不让 --check 假装通过。"""
    try:
        import PIL  # noqa: F401
    except ImportError as error:  # pragma: no cover - 环境问题的分支
        raise SystemExit(f"1|需要 Pillow：{error}")
    from PIL import features

    if not features.check("avif"):
        raise SystemExit("1|本机 Pillow 没有 AVIF 编码能力（features.check('avif') 为假）")
    try:
        import pillow_heif
    except ImportError as error:
        raise SystemExit(f"1|需要 pillow-heif 才能产出 HEIC：{error}")
    # 注册之后 .heic 才进 Pillow 的扩展名表——守卫必须在注册之后查，否则会把"能用"读成"没有"。
    pillow_heif.register_heif_opener()
    from PIL import Image

    if ".heic" not in Image.EXTENSION:
        raise SystemExit("1|pillow-heif 已注册但 .heic 仍不在 Image.EXTENSION 里")


def write_fixtures(directory: Path) -> list[Path]:
    require_capabilities()
    import pillow_heif

    pillow_heif.register_heif_opener()
    directory.mkdir(parents=True, exist_ok=True)
    written = []
    avif = directory / AVIF_NAME
    build_image().save(avif, format="AVIF", quality=90)
    written.append(avif)
    heic = directory / HEIC_NAME
    build_image().save(heic)  # 只给扩展名：pillow-heif 按 .heic 落 HEVC + heic 品牌
    written.append(heic)
    return written


# --------------------------------------------------------------------------------------
# ISOBMFF 结构读取（只读需要的三类信息：ftyp 品牌、ispe 声明尺寸、编码配置盒是否出现）
# --------------------------------------------------------------------------------------


def top_level_brands(data: bytes) -> tuple[str, tuple[str, ...]]:
    """返回 (major_brand, compatible_brands)。

    `ftyp` 的布局是 `size(4) | 'ftyp'(4) | major_brand(4) | minor_version(4) | compatible_brands*`。
    **中间那 4 字节 minor_version 通常是 0**，把它当成品牌读就会得出"第一个品牌是 `\\0\\0\\0\\0`"，
    并把真正的品牌集往后挪一格——本函数初版就错在这里，`--check` 当时对任何品牌改动都不敏感，
    是 --selftest 的"改品牌应红"那一条把它逼出来的。
    """
    if len(data) < 16 or data[4:8] != b"ftyp":
        return "", ()
    size = struct.unpack(">I", data[:4])[0]
    if size < 16 or size > len(data):
        return "", ()
    major = data[8:12].decode("latin-1")
    count = (size - 16) // 4
    compatible = tuple(data[16 + 4 * index : 20 + 4 * index].decode("latin-1") for index in range(count))
    return major, compatible


def declared_size(data: bytes) -> tuple[int, int] | None:
    """在文件里找 `ispe`（Image Spatial Extents）盒，取它声明的编码面尺寸。

    盒布局是 `size(4) | 'ispe'(4) | version(1)+flags(3) | width(4) | height(4)`，整盒恒 20 字节，
    宽度从 `'ispe'` 之后**第 4 字节**起（前 4 字节是 version+flags）。初版把偏移少算一个字段，
    读到的是"高度 + 下一盒的长度"，于是自测里"改宽度"那条也一起错位、绿灯骗人——所以这里
    同时核对盒长必须为 20，并在 --selftest 里用真实改动去验证偏移。
    """
    marker = b"ispe"
    index = data.find(marker)
    while index != -1:
        box_size = struct.unpack(">I", data[index - 4 : index])[0] if index >= 4 else 0
        body = index + len(marker)
        if box_size == 20 and body + 12 <= len(data):
            width, height = struct.unpack(">II", data[body + 4 : body + 12])
            if 0 < width <= 16384 and 0 < height <= 16384:
                return int(width), int(height)
        index = data.find(marker, index + 1)
    return None


def structure_problems(name: str, data: bytes) -> list[str]:
    problems: list[str] = []
    if len(data) < 16:
        return [f"{name}: 文件过小（{len(data)} 字节），不是 ISOBMFF 容器"]
    major, compatible = top_level_brands(data)
    if not major:
        problems.append(f"{name}: 开头不是合法 ftyp 盒")
    else:
        if major != EXPECTED_MAJOR[name]:
            problems.append(f"{name}: major brand 是 {major!r}，应为 {EXPECTED_MAJOR[name]!r}")
        for brand in EXPECTED_COMPAT[name]:
            if brand not in compatible:
                problems.append(f"{name}: compatible brands 缺 {brand}（实际 {compatible}）")
    if EXPECTED_CODEC_BOX[name] not in data:
        problems.append(f"{name}: 缺编码配置盒 {EXPECTED_CODEC_BOX[name]!r}")
    if FORBIDDEN_CODEC_BOX[name] in data:
        problems.append(f"{name}: 出现了另一条编码路径 {FORBIDDEN_CODEC_BOX[name]!r}")
    size = declared_size(data)
    if size is None:
        problems.append(f"{name}: 找不到 ispe 盒，容器没有声明尺寸")
    elif size == (WIDTH, HEIGHT):
        pass
    elif name == HEIC_NAME and size[0] == WIDTH and size[1] > HEIGHT and b"clap" in data:
        # HEVC 按编码块取整：x265 交出 64x64 的编码面，可见区由 `clap`（clean aperture）裁回 64x48。
        # 所以 HEIC 的 ispe 可以比可见尺寸高，但**必须**同时存在 clap，否则就是真错了。
        # 解码侧（WIC / libheif）报的都是裁剪后的 64x48，Rust 用例按那个口径断言。
        print(f"INFO {name}: ispe 是编码面 {size}，可见区由 clap 裁到 {(WIDTH, HEIGHT)}")
    else:
        problems.append(f"{name}: ispe 声明 {size}，应为 {(WIDTH, HEIGHT)}（或 HEIC 的 clap 取整）")
    return problems


def check_files(directory: Path, *, bytes_too: bool) -> int:
    failures: list[str] = []
    fingerprint_drift: list[str] = []
    missing: list[str] = []
    for name in (AVIF_NAME, HEIC_NAME):
        path = directory / name
        if not path.is_file():
            missing.append(name)
            continue
        data = path.read_bytes()
        problems = structure_problems(name, data)
        failures += problems
        if bytes_too and not problems:
            digest = hashlib.sha256(data).hexdigest()
            if digest != RECORDED[name]:
                fingerprint_drift.append(f"{name}: 实际 {digest} != 记录 {RECORDED[name]}")
    for line in missing:
        print(f"MISSING {line}")
    for line in failures:
        print(f"STRUCTURE {line}")
    for line in fingerprint_drift:
        print(f"FINGERPRINT {line}")
    if missing:
        return 2
    if failures:
        return 3
    if fingerprint_drift:
        return 4
    print("ALL_OK")
    return 0


def selftest() -> int:
    """把每种坏形状各造一份，确认 --check 与 --verify-structure 会红在该点上。"""
    with tempfile.TemporaryDirectory() as raw:
        directory = Path(raw)
        for name in (AVIF_NAME, HEIC_NAME):
            (directory / name).write_bytes((FixturesDir / name).read_bytes())
        cases: list[tuple[str, str, int]] = []

        good = check_files(directory, bytes_too=True)
        cases.append(("原样", "两份都应当通过", good))

        # 删掉一份 -> 必须是 2（缺文件），不能被结构判定吞掉。
        (directory / HEIC_NAME).unlink()
        cases.append(("缺 HEIC", "退出码应为 2", check_files(directory, bytes_too=True)))
        (directory / HEIC_NAME).write_bytes((FixturesDir / HEIC_NAME).read_bytes())

        # 改 major brand -> 3（偏移 8 起那 4 字节才是 major brand，12 起是 minor_version）
        data = bytearray((directory / AVIF_NAME).read_bytes())
        data[8:12] = b"xxxx"
        (directory / AVIF_NAME).write_bytes(bytes(data))
        cases.append(("AVIF major brand 被换", "退出码应为 3", check_files(directory, bytes_too=True)))
        (directory / AVIF_NAME).write_bytes((FixturesDir / AVIF_NAME).read_bytes())

        # 把 compatible brands 截掉（ftyp 长度收到只剩 major+minor）-> 3
        data = bytearray((directory / AVIF_NAME).read_bytes())
        data[0:4] = struct.pack(">I", 16)
        (directory / AVIF_NAME).write_bytes(bytes(data))
        cases.append(("AVIF compatible brands 被截光", "退出码应为 3", check_files(directory, bytes_too=True)))
        (directory / AVIF_NAME).write_bytes((FixturesDir / AVIF_NAME).read_bytes())

        # ispe 声明尺寸被改 -> 3（要改宽度字段，即 'ispe' 之后第 8 字节起）
        data = bytearray((directory / HEIC_NAME).read_bytes())
        index = data.find(b"ispe") + 8
        data[index : index + 4] = struct.pack(">I", 32)
        (directory / HEIC_NAME).write_bytes(bytes(data))
        cases.append(("ispe 宽度被改成 32", "退出码应为 3", check_files(directory, bytes_too=True)))
        (directory / HEIC_NAME).write_bytes((FixturesDir / HEIC_NAME).read_bytes())

        # 把 clap 盒名改掉 -> HEVC 取整就没有依据，应红在 3。
        # 前提是当前记录的夹具确实带取整（ispe 64x64 + clap）；换工具链若给出精确 64x48，
        # 字节指纹那条会先红在 4，由人重记指纹时一并复核这条自测的预期。
        data = bytearray((directory / HEIC_NAME).read_bytes())
        index = data.find(b"clap")
        if index == -1:
            raise AssertionError("夹具里没有 clap 盒，无法构造该负例")
        data[index : index + 4] = b"XXXX"
        (directory / HEIC_NAME).write_bytes(bytes(data))
        cases.append(("clap 盒名被改掉", "退出码应为 3", check_files(directory, bytes_too=True)))
        (directory / HEIC_NAME).write_bytes((FixturesDir / HEIC_NAME).read_bytes())

        # 截断到一半 -> 3（结构不完整，不是"字节不同"）
        truncated = (FixturesDir / AVIF_NAME).read_bytes()[: 24]
        (directory / AVIF_NAME).write_bytes(truncated)
        cases.append(("AVIF 截断", "退出码应为 3", check_files(directory, bytes_too=True)))
        (directory / AVIF_NAME).write_bytes((FixturesDir / AVIF_NAME).read_bytes())

        # 只动一个像素编码后的字节（模拟工具链换版）：结构应过、字节应红在 4。
        data = bytearray((directory / HEIC_NAME).read_bytes())
        data[-1] ^= 0x01
        (directory / HEIC_NAME).write_bytes(bytes(data))
        cases.append(("末字节翻转（模拟换版）", "退出码应为 4", check_files(directory, bytes_too=True)))
        cases.append(
            ("末字节翻转但只查结构", "退出码应为 0", check_files(directory, bytes_too=False))
        )
        (directory / HEIC_NAME).write_bytes((FixturesDir / HEIC_NAME).read_bytes())

        failed = 0
        for label, expectation, code in cases:
            verdict = "OK" if _case_passes(label, code) else "BAD"
            print(f"{verdict} {label}: got={code} ({expectation})")
            if verdict == "BAD":
                failed += 1
        return 1 if failed else 0


# 期望：原样=0、缺文件=2、结构破坏（brand / compatible / ispe / clap / 截断）=3、
# 换字节=4、只查结构时换字节=0
_EXPECTED = {
    "原样": (0,),
    "缺 HEIC": (2,),
    "AVIF major brand 被换": (3,),
    "AVIF compatible brands 被截光": (3,),
    "ispe 宽度被改成 32": (3,),
    "clap 盒名被改掉": (3,),
    "AVIF 截断": (3,),
    "末字节翻转（模拟换版）": (4,),
    "末字节翻转但只查结构": (0,),
}


def _case_passes(label: str, code: int) -> bool:
    return code in _EXPECTED[label]


FixturesDir = FIXTURE_DIR


def main(argv: list[str]) -> int:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    group = parser.add_mutually_exclusive_group(required=True)
    group.add_argument("--write", action="store_true", help="重新生成两份夹具（覆盖写）")
    group.add_argument("--check", action="store_true", help="结构 + 字节指纹")
    group.add_argument("--verify-structure", action="store_true", help="只查结构")
    group.add_argument("--selftest", action="store_true", help="证明判据有区分力")
    args = parser.parse_args(argv)

    if args.selftest:
        return selftest()
    if args.write:
        for path in write_fixtures(FIXTURE_DIR):
            print(f"WROTE {path.name} {path.stat().st_size} bytes sha256={hashlib.sha256(path.read_bytes()).hexdigest()}")
        return 0
    return check_files(FIXTURE_DIR, bytes_too=args.check)


if __name__ == "__main__":
    try:
        raise SystemExit(main(sys.argv[1:]))
    except SystemExit as exit_info:
        if isinstance(exit_info.code, str) and "|" in exit_info.code:
            code, _, message = exit_info.code.partition("|")
            print(f"ENVIRONMENT {message}")
            raise SystemExit(int(code))
        raise
