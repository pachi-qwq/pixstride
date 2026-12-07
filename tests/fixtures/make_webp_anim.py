"""生成 tests/fixtures 下的动图 WebP 夹具，并可用 --check 复核字节完全一致。

这些图片全部由本脚本自行构造（纯色矩形与色块，无任何摄影内容或第三方样本）。
补这个脚本的原因很直白：上一轮只提交了两个静态 WebP 的字节而没有提交生成方法，
后来的人只能相信"文件存在"，无法复核，也无法在 Pillow 改版后重跑。

生成方式（每一处都对照过 WebP 容器规范与 libwebp 自己写出的文件）：

* 帧内的位流交给 Pillow 12.3.0 内置的 libwebp 编码（``lossless=True``）。脚本把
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

    python -B tests/fixtures/make_webp_anim.py           # 重新生成（覆盖写）
    python -B tests/fixtures/make_webp_anim.py --check   # 只校验现有字节是否漂移

依赖：Pillow 12.3.0，且 ``from PIL import features; features.check("webp")`` 为 True。
Rust 侧 ``src/image/animation/webp_tests.rs`` 断言这些文件的字节数与 sha256。
"""

from __future__ import annotations

import hashlib
import io
import struct
import sys
from pathlib import Path

from PIL import Image

HERE = Path(__file__).resolve().parent


def u24(value: int) -> bytes:
    assert 0 <= value <= 0xFFFFFF, value
    return struct.pack("<I", value)[:3]


def chunk(fourcc: bytes, payload: bytes) -> bytes:
    assert len(fourcc) == 4
    out = fourcc + struct.pack("<I", len(payload)) + payload
    if len(payload) & 1:
        # RIFF：奇数长度的块补一个 0 字节，补位不计入 Chunk Size。
        out += b"\x00"
    return out


def image_chunks(im: Image.Image) -> bytes:
    """把一张 RGBA 图编成 WebP 图像块序列（剥掉 RIFF/WEBP 外层）。"""
    buf = io.BytesIO()
    im.convert("RGBA").save(buf, "WEBP", lossless=True, quality=100, method=0)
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
          background: tuple[int, int, int, int]) -> bytes:
    """拼出 VP8X + ANIM + ANMF* 的动画 WebP。

    frames 每项：img / x / y / duration / blend / dispose。
    ``x``/``y`` 是**像素**偏移（必须偶数，容器按 2 像素单位存）；``duration`` 是毫秒；
    ``blend=0`` 用 alpha 混合（source-over），``blend=1`` 直接覆盖矩形；
    ``dispose=0`` 保留画布，``dispose=1`` 在本帧结束后把它的矩形恢复成 ANIM 背景色。
    ``background`` 直接按 **PBGRA**（即 [Blue, Green, Red, Alpha]）给出，与 ANIM 的
    Background Color 字段同序，也和本仓库全站的像素契约同序，省掉一次通道换位。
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
        body += chunk(b"ANMF", header + image_chunks(img))
    return b"RIFF" + struct.pack("<I", 4 + len(body)) + b"WEBP" + body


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


def fixtures() -> list[tuple[str, bytes]]:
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


def main() -> int:
    check = "--check" in sys.argv
    for name, data in fixtures():
        path = HERE / name
        digest = hashlib.sha256(data).hexdigest()
        if check:
            if not path.is_file():
                print("MISSING %s" % name)
                return 1
            on_disk = path.read_bytes()
            if on_disk != data:
                print("DRIFT %s：磁盘 sha256 %s，重算 %s"
                      % (name, hashlib.sha256(on_disk).hexdigest(), digest))
                return 1
        else:
            path.write_bytes(data)
        print("%s bytes=%d sha256=%s" % (name, len(data), digest))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
