"""生成 tests/fixtures 下的全部 WebP 夹具，并可用 --check 逐字节复核。

一共十份，全部由本脚本自行构造（纯色矩形与色块，无任何摄影内容或第三方样本），
声明原创并随仓库许可证分发：

* 两份**静态**图 `formats-webp-lossy-32.webp` 与 `formats-webp-lossless-alpha-16.webp`。
  像素由闭式公式给出（有损那份是 `((x*8)&255, (y*8)&255, ((x+y)*4)&255)`，无损那份是
  每第 4 个对角像素留透明条、其余走 `255-x*8 / 40+y*6 / 128` 渐变），整幅文件交给
  Pillow 内置的 libwebp 编码（有损 `quality=80 method=4`，无损 `method=4`）。它们存在的
  目的是"有损图全程不透明"与"无损透明条必须落到 alpha 0 且满足预乘契约"，
  并被 `static_webp_never_enters_the_animation_pipeline` 当作静态样本。
* 八份**动图** `webp-anim-*.webp`。

生成方式（每一处都对照过 WebP 容器规范与 libwebp 自己写出的文件）：

* 动图帧内的位流交给 Pillow 12.3.0 内置的 libwebp 编码（``lossless=True``）。脚本把
  ``RIFF....WEBP`` 外层剥掉，只留下帧自己的图像块（``VP8L``，必要时含 ``ALPH``），
  再按规范包进 ``ANMF``。于是帧像素是真 WebP 位流，而偏移、尺寸、时长、
  blending、disposal、loop 全部由脚本逐字节决定。
* ``VP8X`` 的 flags 用 MSB0 编号：Animation 在 bit6（0x02），Alpha 在 bit3（0x10）。
* ``ANIM`` 是 4 字节背景色（按 [Blue, Green, Red, Alpha] 排列）加 uint16 的 Loop Count，
  0 表示无限循环——和 GIF 的 NETSCAPE 扩展同义。
* ``ANMF`` 头 16 字节：Frame X、Frame Y、Frame Width-1、Frame Height-1、Frame Duration(ms)
  各 3 字节小端，再加 1 字节 flags（bit6=Blending、bit7=Disposal，其余保留且 MUST 为 0，
  写非零保留位会被 libwebp 直接拒收）。
* **Frame X / Frame Y 以 2 像素为单位**：规范原文是 "the X coordinate ... is Frame X * 2"，
  实测（libwebp 读 field=1 的帧落在像素 2 上；libwebp 自己编码 x=3 的脏矩形时写 field=1、
  宽度扩到 2）确认这一点。所以本脚本的 ``x``/``y`` 用像素语义，写文件时除以 2，
  并要求偶数偏移。Rust 侧读到的也是这个单位，见 ``webp.rs`` 的注释。

用法::

    python -B tests/fixtures/make_webp.py             # 重新生成全部十份（覆盖写）
    python -B tests/fixtures/make_webp.py --check    # 只校验字节，不写任何文件
    python -B tests/fixtures/make_webp.py --selftest # 证明 --check 的三类判定真有区分力

退出码把四种情形分开，免得"环境不对"和"文件坏了"长成同一个样子：

===  -------------------------------------------------------------
0    十份全部逐字节一致
1    缺失、损坏、多余（磁盘上有脚本不认识的 ``.webp``）
2    环境不满足：没装 Pillow，或该 Pillow 构建没有 WebP 支持
3    编码器漂移：字节变了，但仍是同一张图（几乎总是 libwebp 版本变了）
4    ``--selftest`` 自己的期望不成立

判定"漂移"还是"损坏"靠**结构指纹**（``structure_of``）：容器块序列、画布尺寸、ANIM 背景与
Loop、逐帧偏移/尺寸/时长/两个 flags 位，以及位流无损时可比的像素。字节不同而指纹相同，差异
就只能出在位流编码本身；指纹取不到或不同，就是文件被截断、改坏或换成了别的图。

**这条判据的边界要说清**：有损位流没有可比对的像素参照（解码结果本就不等于源图），所以有损
夹具的指纹只到"尺寸 + 还能不能解出图"为止。截断到伤及解码会被判 CORRUPT（``--selftest``
的 6b 条实测钉住），而落在位流深处、既不改尺寸又不打断解码的位翻转只能判 DRIFT。真正把字节
钉死的是 Rust 侧 ``webp_tests.rs::webp_fixtures_are_committed_and_byte_stable`` 的 SHA-256
表——`--check` 回答的是"为什么不一样"，不是"有没有不一样"。

依赖：Pillow 12.3.0（见 ``PINNED_PILLOW``），且 ``features.check("webp")`` 为 True。
"""

from __future__ import annotations

import hashlib
import io
import struct
import sys
from pathlib import Path

try:  # 缺 Pillow 时要给一条能读懂的环境错误，而不是 ImportError 回溯。
    from PIL import Image, features
except ImportError:  # pragma: no cover - 由 preconditions() 负责报告
    Image = None
    features = None

HERE = Path(__file__).resolve().parent

PINNED_PILLOW = "12.3.0"

EXIT_OK = 0
EXIT_BAD = 1
EXIT_ENV = 2
EXIT_DRIFT = 3
EXIT_SELFTEST = 4


def preconditions(required: str = PINNED_PILLOW) -> tuple[bool, list[str]]:
    """运行前置断言，返回（是否可继续, 要打印的行）。

    「没装 Pillow / 没有 WebP 支持」是硬失败：编不出任何字节。
    「版本与钉住值不同」不是硬失败：只提示，让 ``classify`` 去分损坏还是漂移。
    这个区分是 ``--selftest`` 里唯一被负例钉住的行为。
    """
    if Image is None:
        return False, ["环境不满足：没有安装 Pillow（import PIL 失败），无法生成或复核 WebP 夹具。"]
    try:
        webp_ok = bool(features.check("webp"))
    except Exception as exc:  # pragma: no cover - 取决于 Pillow 内部
        return False, [f"环境不满足：查询 WebP 支持时出错：{exc!r}"]
    if not webp_ok:
        return False, [f"环境不满足：Pillow {_pillow_version()} 这个构建没有 WebP 支持"
                       "（features.check('webp') 为 False）。"]
    version = _pillow_version()
    if version != required:
        return True, [f"提示：当前 Pillow {version}，钉住的编码版本是 {required}；"
                      "字节漂移会被判成 DRIFT 而不是损坏。"]
    return True, [f"环境满足：Pillow {version}，WebP 支持可用。"]


def _pillow_version() -> str:
    import PIL

    return PIL.__version__


# ---------------------------------------------------------------- 容器构造


def u24(value: int) -> bytes:
    assert 0 <= value <= 0xFFFFFF, value
    return struct.pack("<I", value)[:3]


def u24le(raw: bytes) -> int:
    return int.from_bytes(raw, "little")


def chunk(fourcc: bytes, payload: bytes) -> bytes:
    assert len(fourcc) == 4
    out = fourcc + struct.pack("<I", len(payload)) + payload
    if len(payload) & 1:
        # RIFF：奇数长度的块补一个 0 字节，补位不计入 Chunk Size。
        out += b"\x00"
    return out


def image_chunks(im: Image.Image, *, quality: int = 100, method: int = 0) -> bytes:
    """把一张 RGBA 图编成 WebP 图像块序列（剥掉 RIFF/WEBP 外层）。"""
    buf = io.BytesIO()
    im.convert("RGBA").save(buf, "WEBP", lossless=True, quality=quality, method=method)
    data = buf.getvalue()
    assert data[:4] == b"RIFF" and data[8:12] == b"WEBP", data[:12]
    return data[12:]


def read_chunks(payload: bytes) -> list[tuple[bytes, bytes]]:
    out = []
    pos = 0
    while pos + 8 <= len(payload):
        fourcc = payload[pos:pos + 4]
        size = struct.unpack("<I", payload[pos + 4:pos + 8])[0]
        out.append((fourcc, payload[pos + 8:pos + 8 + size]))
        pos += 8 + size + (size & 1)
    return out


def solid(w: int, h: int, color: tuple[int, int, int, int]) -> Image.Image:
    return Image.new("RGBA", (w, h), color)


def build(canvas: tuple[int, int], frames: list[dict], loop: int,
          background: tuple[int, int, int, int], *, quality: int = 100,
          method: int = 0) -> bytes:
    """拼出 VP8X + ANIM + ANMF* 的动画 WebP。

    frames 每项：img / x / y / duration / blend / dispose。
    ``x``/``y`` 是**像素**偏移（必须偶数，容器按 2 像素单位存）；``duration`` 是毫秒；
    ``blend=0`` 用 alpha 混合（source-over），``blend=1`` 直接覆盖矩形；
    ``dispose=0`` 保留画布，``dispose=1`` 在本帧结束后把它的矩形恢复成 ANIM 背景色。
    ``background`` 直接按 **PBGRA**（即 [Blue, Green, Red, Alpha]）给出，与 ANIM 的
    Background Color 字段同序，也和本仓库全站的像素契约同序，省掉一次通道换位。
    ``quality``/``method`` 只影响帧位流，默认值就是已提交夹具用的那一套。
    """
    w, h = canvas
    has_alpha = any(b != 255 for f in frames
                    for b in f["img"].convert("RGBA").tobytes()[3::4])
    flags = 0x02 | (0x10 if has_alpha else 0)
    vp8x = bytes([flags]) + b"\x00\x00\x00" + u24(w - 1) + u24(h - 1)
    anim = bytes(bytearray(background)) + struct.pack("<H", loop)
    body = chunk(b"VP8X", vp8x) + chunk(b"ANIM", anim)
    for f in frames:
        img = f["img"].convert("RGBA")
        fw, fh = img.size
        assert f["x"] % 2 == 0 and f["y"] % 2 == 0, f["x"]
        assert f["x"] + fw <= w and f["y"] + fh <= h, (f["x"], fw, canvas)
        header = (u24(f["x"] // 2) + u24(f["y"] // 2) + u24(fw - 1) + u24(fh - 1)
                  + u24(f["duration"]) + bytes([(f["blend"] << 1) | f["dispose"]]))
        body += chunk(b"ANMF", header + image_chunks(img, quality=quality, method=method))
    return b"RIFF" + struct.pack("<I", 4 + len(body)) + b"WEBP" + body


# ---------------------------------------------------------------- 静态夹具
#
# 这两份在上一轮只提交了字节没提交方法（decision.tsv 的 P4-REVIEW-FIXTURE-DEBT），
# 而 formats-webp-lossy-32.webp 正被 static_webp_never_enters_the_animation_pipeline 当静态
# 样本使用。下面两个函数按闭式公式重造源图，实测与已提交文件逐字节相同。


def static_lossy(quality: int = 80, method: int = 4) -> tuple[int, bytes]:
    """32x32 全不透明的有损 WebP：验证"有损图不该冒出 alpha"。"""
    size = 32
    img = Image.new("RGB", (size, size))
    px = img.load()
    for y in range(size):
        for x in range(size):
            px[x, y] = ((x * 8) & 0xFF, (y * 8) & 0xFF, ((x + y) * 4) & 0xFF)
    buf = io.BytesIO()
    img.save(buf, format="WEBP", lossless=False, quality=quality, method=method)
    return size, buf.getvalue()


def static_lossless(method: int = 4, step: int = 4) -> tuple[int, bytes]:
    """16x16 无损 WebP：每第 ``step`` 个对角像素是全透明条，其余是不透明渐变。

    透明条的存在让"alpha 0 的三个通道也必须是 0"这条预乘契约可测，判据写在
    ``formats_tests::webp_fixtures_decode_and_keep_transparency``。
    """
    size = 16
    img = Image.new("RGBA", (size, size), (0, 0, 0, 0))
    px = img.load()
    for y in range(size):
        for x in range(size):
            if (x + y) % step == 0:
                px[x, y] = (0, 0, 0, 0)  # 透明条，必须透出棋盘
            else:
                px[x, y] = (255 - x * 8, 40 + y * 6, 128, 255)
    buf = io.BytesIO()
    img.save(buf, format="WEBP", lossless=True, method=method)
    return size, buf.getvalue()


def static_fixtures() -> list[tuple[str, bytes]]:
    _, lossy = static_lossy()
    _, lossless = static_lossless()
    return [
        ("formats-webp-lossy-32.webp", lossy),
        ("formats-webp-lossless-alpha-16.webp", lossless),
    ]


# ---------------------------------------------------------------- 动图夹具

# 颜色只用不透明纯色和全透明（alpha 0/255）。WIC 会把解码结果转成预乘 PBGRA，
# 二进制 alpha 下预乘就是原值，于是 Rust 侧的手工期望表可以写死精确四元组。
RED = (255, 0, 0, 255)      # Pillow RGBA；PBGRA 是 [0, 0, 255, 255]
GREEN = (0, 255, 0, 255)    # Pillow RGBA；PBGRA 是 [0, 255, 0, 255]
BLUE = (0, 0, 255, 255)     # Pillow RGBA；PBGRA 是 [255, 0, 0, 255]
CLEAR = (0, 0, 0, 0)        # 全透明，PBGRA 同样是 [0, 0, 0, 0]
YELLOW = (255, 255, 0, 255)  # Pillow RGBA；PBGRA 是 [0, 255, 255, 255]
# ANIM 的背景色按 PBGRA 写：B=10、G=20、R=30、A=255，即 RGB (30,20,10)。
BG = (10, 20, 30, 255)


def left_right(w: int, h: int, left: tuple, right: tuple) -> Image.Image:
    im = solid(w, h, left)
    for x in range(w // 2, w):
        for y in range(h):
            im.putpixel((x, y), right)
    return im


def animated_fixtures() -> list[tuple[str, bytes]]:
    out: list[tuple[str, bytes]] = []

    # basic：4x4，3 帧，loop=0（无限）。第 0 帧整幅红；第 1 帧在像素 (2,0) 画 2x2 绿；
    # 第 2 帧在像素 (0,2) 画 2x2 蓝并 dispose=1（本帧矩形在下一帧前恢复成背景）。
    out.append(("webp-anim-basic.webp", build((4, 4), [
        dict(img=solid(4, 4, RED), x=0, y=0, duration=100, blend=0, dispose=0),
        dict(img=solid(2, 2, GREEN), x=2, y=0, duration=200, blend=0, dispose=0),
        dict(img=solid(2, 2, BLUE), x=0, y=2, duration=150, blend=0, dispose=1),
    ], loop=0, background=CLEAR)))

    # alpha：blend=0 的帧里那半边透明像素必须"透出"底下的红。若合成器把 source-over
    # 写成覆盖，期望表立刻变红——这正是这条夹具存在的目的。
    out.append(("webp-anim-alpha.webp", build((4, 2), [
        dict(img=solid(4, 2, RED), x=0, y=0, duration=10, blend=0, dispose=0),
        dict(img=left_right(4, 2, CLEAR, GREEN), x=0, y=0, duration=20, blend=0, dispose=0),
    ], loop=0, background=CLEAR)))

    # overwrite：同一张图，blend=1（不做混合，直接覆盖矩形）——左半边因此变成全透明。
    out.append(("webp-anim-overwrite.webp", build((4, 2), [
        dict(img=solid(4, 2, RED), x=0, y=0, duration=10, blend=0, dispose=0),
        dict(img=left_right(4, 2, CLEAR, GREEN), x=0, y=0, duration=30, blend=1, dispose=0),
    ], loop=1, background=CLEAR)))

    # dispose：ANIM 背景是不透明的 [10,20,30,255]，第 1 帧 dispose=1。
    # 恢复背景这一条写错，第 2 帧的期望表就对不上（左边会是绿而不是背景色）。
    out.append(("webp-anim-dispose.webp", build((4, 2), [
        dict(img=solid(4, 2, RED), x=0, y=0, duration=10, blend=0, dispose=0),
        dict(img=solid(2, 2, GREEN), x=0, y=0, duration=20, blend=0, dispose=1),
        dict(img=solid(2, 2, BLUE), x=2, y=0, duration=30, blend=0, dispose=0),
    ], loop=2, background=BG)))

    # single：VP8X 有 Animation 标记但只有 1 帧，容器判定与"帧数<=1 不起播"都要覆盖。
    out.append(("webp-anim-single.webp", build((2, 2), [
        dict(img=solid(2, 2, GREEN), x=0, y=0, duration=1000, blend=0, dispose=0),
    ], loop=0, background=CLEAR)))

    # slow：4 帧、每帧 1 秒以上、loop=0 无限。给查看器集成探针用——播放不会在自己被
    # 暂停之前就自己跑完，于是 Space / `.` / `,` 的判据不靠运气。
    out.append(("webp-anim-slow.webp", build((4, 2), [
        dict(img=solid(4, 2, RED), x=0, y=0, duration=1000, blend=0, dispose=0),
        dict(img=solid(2, 2, GREEN), x=0, y=0, duration=1500, blend=0, dispose=1),
        dict(img=solid(2, 2, BLUE), x=2, y=0, duration=2000, blend=0, dispose=0),
        dict(img=solid(4, 2, YELLOW), x=0, y=0, duration=1200, blend=1, dispose=0),
    ], loop=0, background=CLEAR)))

    # 内存探针用的两条：全画布帧、纯色，因此每帧位流只有几十字节，
    # 但解码后的画布字节数与 GIF 的 medium/large 同量级，能压出真实的额度峰值。
    medium = [dict(img=solid(512, 256, c), x=0, y=0, duration=10 * (i % 5 + 1),
                   blend=0, dispose=i % 2)
              for i, c in enumerate([RED, GREEN, BLUE, CLEAR] * 32)]
    out.append(("webp-anim-medium.webp", build((512, 256), medium, loop=1,
                                               background=CLEAR)))
    large = [dict(img=solid(2048, 1024, c), x=0, y=0, duration=[40, 60, 20, 80][i],
                  blend=0, dispose=0)
             for i, c in enumerate([RED, GREEN, BLUE, YELLOW])]
    out.append(("webp-anim-large.webp", build((2048, 1024), large, loop=0,
                                              background=CLEAR)))
    return out


def generated() -> list[tuple[str, bytes]]:
    """本脚本负责的全部夹具。Rust 侧的 SHA-256 表必须与这里同名同数。"""
    return static_fixtures() + animated_fixtures()


# ---------------------------------------------------------------- 结构指纹


def unwrap(data: bytes) -> bytes | None:
    """剥掉 RIFF/WEBP 外层，返回块序列的起点；外层不对就是"不是 WebP"。"""
    if len(data) < 12 or data[:4] != b"RIFF" or data[8:12] != b"WEBP":
        return None
    return data[12:]


def still_pixels(region: bytes) -> tuple | None:
    """把一段**含块头**的 WebP 区域包回独立文件并解出像素；解不出返回 None。

    调用方传的是 `RIFF`/`WEBP` 之后、或 `ANMF` 16 字节头之后的原始字节（保留
    ``VP8L``/``ALPH``/``VP8`` 的块头），不是 `read_chunks` 剥过块头的负载——早先在这里传错
    过一次，结果是所有无损夹具的像素参照都变成 ``None``，"同尺寸换了内容"被误判成 DRIFT；
    ``--selftest`` 的第 5 条负例抓的就是这个。
    """
    body = b"RIFF" + struct.pack("<I", 4 + len(region)) + b"WEBP" + region
    try:
        im = Image.open(io.BytesIO(body))
        im.load()
    except Exception:
        return None
    rgba = im.convert("RGBA")
    return (rgba.size, im.mode, rgba.tobytes())


def structure_of(data: bytes) -> tuple | None:
    """结构指纹：足以区分"换了一张图"与"同一张图被不同版本的编码器重写"。

    有损位流（``VP8``）取不到可比的像素参照，指纹只到尺寸为止——这个边界写在模块 docstring
    里，并由 ``--selftest`` 的两条负例分别钉住"能分开"与"分不开时判什么"。
    """
    inner = unwrap(data)
    if inner is None:
        return None
    chunks = read_chunks(inner)
    kinds = [fourcc for fourcc, _ in chunks]
    if not chunks:
        return None
    if b"VP8X" in kinds:
        vp8x = next(p for c, p in chunks if c == b"VP8X")
        canvas = (1 + u24le(vp8x[4:7]), 1 + u24le(vp8x[7:10]))
        anim = next((p for c, p in chunks if c == b"ANIM"), None)
        frames = []
        for fourcc, payload in chunks:
            if fourcc != b"ANMF":
                continue
            if len(payload) < 16:
                return ("anim-truncated", len(frames))
            header = payload[:16]
            pixels = still_pixels(payload[16:])
            frames.append((
                u24le(header[0:3]) * 2, u24le(header[3:6]) * 2,
                u24le(header[6:9]) + 1, u24le(header[9:12]) + 1,
                u24le(header[12:15]), (header[15] >> 1) & 1, header[15] & 1,
                pixels,
            ))
        return ("anim", canvas, anim, tuple(kinds), tuple(frames))
    if b"VP8 " in kinds:
        payload = next(p for c, p in chunks if c == b"VP8 ")
        if len(payload) < 10:
            return ("lossy-truncated", tuple(kinds))
        dims = (struct.unpack("<H", payload[6:8])[0] & 0x3FFF,
                struct.unpack("<H", payload[8:10])[0] & 0x3FFF)
        # 有损位流没有可比的像素参照（解码结果本就不等于源图），因此这里只留"还能不能
        # 解出来"一位：位翻转打断解码 ⇒ CORRUPT，打断不了 ⇒ DRIFT。这个上限写在 docstring。
        return ("lossy", dims, tuple(kinds), still_pixels(inner) is not None)
    if b"VP8L" in kinds:
        return ("still", tuple(kinds), still_pixels(inner))
    return ("unknown", tuple(kinds))


def classify(expected: bytes | None, actual: bytes | None) -> tuple[str, str]:
    """给出 OK / CORRUPT / DRIFT 之一。判定标准见模块 docstring。"""
    if actual is None:
        return "MISSING", "磁盘上没有这个文件"
    if expected is not None and actual == expected:
        return "OK", ""
    want = structure_of(expected) if expected is not None else None
    got = structure_of(actual)
    if got is None or want is None:
        return "CORRUPT", "不是可解析的 WebP 容器"
    if got != want:
        return "CORRUPT", f"结构指纹不同：期望 {want}，实际 {got}"
    return "DRIFT", "结构完全相同但字节不同（多半是 libwebp 版本变了）"


# ---------------------------------------------------------------- 命令行


def report(name: str, status: str, note: str, data: bytes | None,
           on_disk: bytes | None) -> None:
    size = len(on_disk) if on_disk is not None else (len(data) if data else 0)
    digest = hashlib.sha256(on_disk).hexdigest() if on_disk is not None else "-"
    print("%-8s %-38s bytes=%d sha256=%s %s" % (status, name, size, digest, note))


def run_check() -> int:
    ok, lines = preconditions()
    for line in lines:
        print(line)
    if not ok:
        return EXIT_ENV
    expected = dict(generated())
    failures = {"MISSING": 0, "CORRUPT": 0, "DRIFT": 0}
    for name, data in generated():
        path = HERE / name
        on_disk = path.read_bytes() if path.is_file() else None
        status, note = classify(data, on_disk)
        report(name, status, note, data, on_disk)
        if status != "OK":
            failures[status] += 1
    for stray in sorted(p.name for p in HERE.glob("*.webp") if p.name not in expected):
        print("%-8s %-38s" % ("STRAY", stray))
        failures["CORRUPT"] += 1
    if failures["MISSING"] or failures["CORRUPT"]:
        return EXIT_BAD
    if failures["DRIFT"]:
        return EXIT_DRIFT
    return EXIT_OK


def run_write() -> int:
    ok, lines = preconditions()
    for line in lines:
        print(line)
    if not ok:
        return EXIT_ENV
    for name, data in generated():
        path = HERE / name
        path.write_bytes(data)
        report(name, "WROTE", "", data, data)
    return EXIT_OK


def selftest() -> int:
    """负例自测：证明三态判定不是摆设。

    每条都造**真实**的输入（重编码、截断、改容器字段），不靠 mock。
    只在内存里比，绝不碰 tests/fixtures 下的文件。
    """
    ok, lines = preconditions()
    for line in lines:
        print(line)
    if not ok:
        return EXIT_ENV
    fixtures = dict(generated())
    checks: list[tuple[str, bool, str]] = []

    def expect(label: str, got: tuple[str, str], want: str) -> None:
        checks.append((label, got[0] == want, f"期望 {want}，实得 {got[0]}（{got[1]}）"))

    # 1) 自身必须判 OK——这条同时就是十份夹具的字节一致性检查。
    for name, data in generated():
        expect(f"自身一致 {name}", classify(data, data), "OK")

    basic = fixtures["webp-anim-basic.webp"]
    lossy = fixtures["formats-webp-lossy-32.webp"]
    lossless = fixtures["formats-webp-lossless-alpha-16.webp"]

    # 2) 缺失与不可解析必须判 CORRUPT/MISSING，绝不能悄悄放行。
    expect("文件缺失", classify(basic, None), "MISSING")
    expect("不是 WebP", classify(basic, b"not a webp file at all"), "CORRUPT")
    expect("截断到外层头", classify(basic, basic[:12]), "CORRUPT")
    expect("只剩 RIFF 空壳", classify(basic, b"RIFF\x04\x00\x00\x00WEBP"), "CORRUPT")

    # 3) 改容器字段（画布从 4x4 变成 5x5）= 换了一张图，必须 CORRUPT。
    tampered = bytearray(basic)
    at = basic.index(b"VP8X") + 8 + 4  # flags(1) + 保留(3) 之后是 canvas width-1
    tampered[at] = (tampered[at] + 1) & 0xFF
    expect("VP8X 画布被改", classify(basic, bytes(tampered)), "CORRUPT")

    # 4) 真·编码器漂移：同一张动图、同一套容器字段，只把帧位流换成另一种编码强度。
    #    实测（本机 Pillow 12.3.0）纯色 2x2/4x4 无损位在 method 0..2 下逐字节相同，
    #    只有 method=6 会改写位流，所以漂移模拟用 6；静态无损那份相反，method=0 就已经
    #    给出不同字节（298 对 288）。下面三条 assert 就是把这些实测钉住，将来任何一个
    #    方向变得"改不动字节"，自测会直接红，而不是悄悄退化成空负例。
    drifted_anim = build((4, 4), [
        dict(img=solid(4, 4, RED), x=0, y=0, duration=100, blend=0, dispose=0),
        dict(img=solid(2, 2, GREEN), x=2, y=0, duration=200, blend=0, dispose=0),
        dict(img=solid(2, 2, BLUE), x=0, y=2, duration=150, blend=0, dispose=1),
    ], loop=0, background=CLEAR, method=6)
    assert drifted_anim != basic, "自测前提失效：method=6 没能改变帧位流字节，这条负例是空的"
    expect("同图换编码器参数（动图）", classify(basic, drifted_anim), "DRIFT")

    # 5) 无损静态图：同一张图换 method ⇒ DRIFT；换像素（透明条步长 4→5）⇒ CORRUPT。
    same_pixels = static_lossless(method=0)[1]
    assert same_pixels != lossless, "自测前提失效：method=0 没能改变字节，这条负例是空的"
    expect("同图换编码器参数（无损静态）", classify(lossless, same_pixels), "DRIFT")
    other_pixels = static_lossless(step=5)[1]
    assert other_pixels != lossless
    expect("同尺寸换了内容（无损静态）", classify(lossless, other_pixels), "CORRUPT")

    # 6) 有损静态图：换 quality ⇒ 尺寸与块序列不变 ⇒ 判 DRIFT。这条钉住的是"有损位流
    #    只能到尺寸为止"这个已知边界，不是"它比无损更准"。
    other_quality = static_lossy(quality=60)[1]
    assert other_quality != lossy, "自测前提失效：quality=60 没能改变字节，这条负例是空的"
    expect("同尺寸有损重编", classify(lossy, other_quality), "DRIFT")

    # 6b) 同尺寸的有损位流**被截断**（头部与尺寸字段完好）必须判 CORRUPT。这条是给
    #     `structure_of` 里那个"还能不能解出来"的位用的：去掉它，这条会和上一条一样退成
    #     DRIFT，有损夹具的损坏就再也分不出来。实测（本机 libwebp）：VP8 负载填零会让尺寸
    #     字段一起变 0，能被指纹抓到；把负载砍掉一半只伤解码，靠的就是这一位。
    cut = lossy[:len(lossy) // 4]
    expect("有损位流被截断（头部完好）", classify(lossy, cut), "CORRUPT")

    # 7) 前置断言本身：版本钉错时必须是"提示 + 可继续"，而不是硬失败或静默通过。
    forced_ok, forced = preconditions(required="0.0.0-not-installed")
    checks.append(("版本不同只提示不硬失败",
                   forced_ok and any("钉住的编码版本" in line for line in forced),
                   f"preconditions(required='0.0.0-not-installed') -> {forced_ok} {forced}"))

    bad = 0
    for label, passed, detail in checks:
        print("%-6s %s%s" % ("PASS" if passed else "FAIL", label,
                             "" if passed else " —— " + detail))
        bad += 0 if passed else 1
    print("selftest: %d checks, %d failed" % (len(checks), bad))
    return EXIT_SELFTEST if bad else EXIT_OK


def main() -> int:
    if "--selftest" in sys.argv:
        return selftest()
    if "--check" in sys.argv:
        return run_check()
    return run_write()


if __name__ == "__main__":
    raise SystemExit(main())
