[English](../en/animation.md) | [简体中文](animation.md)

<!-- doc-id: animation; revision: 1; status: active -->

# 动画

Pixstride 播放 GIF、动图 WebP 和 APNG。三种格式共用同一套有上限的动画管线：后台
Worker 生产帧，credit 系统把并发帧持有量限制为 2，渲染线程把帧上传到 GPU 显示。

## Credit 系统

动画模块（`src/image/animation/mod.rs`）最多同时发两个 `Credit` 令牌。一帧持有一个
credit 直到生命周期结束。最后一个 `Arc` 释放时归还 credit。这个上限对 GIF、WebP、
APNG 同等适用。暂停封住新 credit 申领，唯一例外是渲染线程放行的一帧步进额度
（`src/image/animation/mod.rs:242-250`）。

## GIF

GIF 用内置解码器（`src/image/gif.rs`）。解码器产出海报帧（`GifPosterV1`）和动画流
（`GifAnimationV1`）。海报是透明画布上的合成首帧。动画流携带帧延迟和循环次数。

播放控制：

- 加载后自动播放。
- `Space` 暂停和恢复。
- `.` 和 `,` 前进和后退一帧。

GIF 海报与动画是不同的内容标签。海报帧不能在缓存中被误认为动画帧。

## 动图 WebP

动图 WebP 用 `image-webp` 0.2.5 crate（`src/image/animation/webp.rs`），产出
`WebPAnimationV1` 内容。合成器把每帧合成到整幅画布上。静态 WebP 走单帧 WIC 路径，
不进动画管线。

门禁探针 `probe-webp-gpu-frames` 和 `probe-webp-animation-memory` 确认：

- GPU 帧回读与手算像素数一致（两条夹具分别 96 和 24 精确像素）。
- Credit 峰值 2，最终 credit 0。
- 队列峰值 2。

## APNG

APNG 用内置解码器直接读 PNG chunk 流（`src/image/animation/apng.rs`），产出
`ApngAnimationV1` 内容。解码器处理全部三种 dispose 操作：

- `DISPOSE_OP_NONE.` 帧后画布保持不变。
- `DISPOSE_OP_BACKGROUND.` 帧区域清为透明。
- `DISPOSE_OP_PREVIOUS.` 画布恢复到帧前状态。

`DISPOSE_OP_PREVIOUS` 需要恢复快照。快照在动画额度中占一整幅画布。门禁探针
`probe-apng-animation-memory` 确认：`medium-previous` 夹具报
`animation_peak=2621440`，比 `medium` 夹具的 `animation_peak=2097152` 正好多
524288 字节（一整幅画布）。这证明恢复快照进了额度而不是白拿内存。

门禁探针 `probe-apng-gpu-frames` 确认三条夹具的 GPU 帧回读：

- `blend-alpha`：24 精确像素（3 帧，每帧 8 像素）。
- `opaque-background`：48 精确像素（2 轮，3 帧，每帧 8 像素）。
- `large-rectangles`：98304 精确像素（256×128，3 帧）。

三条夹具都报 `credit_peak=2`、`final_credits=0`。

## 已知缺口

- 动图 WebP 与 APNG 播放未通过负责人的人工目检。探针确认了像素正确性和内存上限，
  但没人在屏幕上看过播放效果。
- 跨程序 Ctrl+V 粘贴动画帧未通过人工验收。
