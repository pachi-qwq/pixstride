[English](../en/animation.md) | [简体中文](animation.md)

<!-- doc-id: animation; revision: 2; status: active -->

# 动画

打开受支持的 GIF、WebP 或 APNG 时，Pixstride 先显示一张静态预览图（海报帧）。
如果检测到多个动画帧，程序就会自动播放。

按 `Space` 暂停或继续播放。按 `.` 前进一帧，按 `,` 后退一帧。播放时按任一逐帧键，程序会先暂停。
到达首帧或末帧后，继续向外翻不会跳到另一端。连续按键时，如果上一次请求还没处理，程序只保留最后一次按下的方向。

**播放过程。** 界面记录操作请求。一个后台工作线程独占解码器和画布，逐帧更新画布，
每次都把完整的 8 位预乘 Alpha BGRA 图像交给渲染线程。渲染线程核对播放会话、源文件版本和帧顺序后，
再把图像上传到 GPU。

暂停时，[播放时钟](../../src/renderer/playback_clock.rs) 会记下当前帧还应停留多久。
时长为 0 ms 或 10 ms 的帧按 100 ms 播放。如果到了换帧时间下一帧还没准备好，
程序会等这一帧就绪并提交，再从 `Present` 返回时开始计时。播放时钟负责安排提交时间，无法测出屏幕何时显示这一帧。

## Credit 系统

**设计目的。** 渲染线程还在等下一帧的显示时间，解码器就可能已经解出许多帧，占满内存。
因此 Pixstride 限制了可以提前准备的帧数。为了节省内存，程序也不保留每一帧的完整画布，所以后退一帧有时比前进一帧更慢。

**当前实现。** [动画工作线程](../../src/image/animation/mod.rs) 最多同时发放两个 `Credit`。
每个 `Credit` 代表一帧输出额度。工作线程准备输出一帧时，先申请额度再解码。
渲染线程从队列取走帧后，这一帧仍占用额度。直到最后一个 `Arc<FrameOutput>` 引用释放，额度才会归还。

例如，渲染线程持有一帧，队列里还有一帧，工作线程就得等。两帧上限只适用于 CPU 端的输出帧。
合成画布、刚解码的局部帧和恢复快照都要另占内存。上传时复制完像素后，即使 CPU 端已归还额度，
GPU 也可能仍在处理这帧图像。

暂停后，只有逐帧操作才允许工作线程申请额度或将新帧放入队列。
前进一帧时，[渲染线程](../../src/renderer/animation.rs) 可以直接取出已排队的帧，也可以允许工作线程再放入一帧。
后退一帧时，程序会新建播放会话。工作线程从第 0 帧开始重新合成画布，只交出目标帧，之前的帧不占输出额度。

## GIF

Pixstride 先 [检查 GIF 文件结构](../../src/image/gif.rs)，在透明画布上合成首帧。
[播放期间](../../src/image/animation/decoder.rs)，Windows 图像处理组件（WIC）解码每帧的局部矩形。
工作线程读取帧时长和循环次数，按文件指定的规则处理上一帧留下的像素。

缓存用 `GifPosterV1` 标识海报帧，用 `GifAnimationV1` 标识动画帧。
正常播放时，海报帧已经显示了第 0 帧的内容，渲染线程会跳过这次上传。手动退回第 0 帧时，渲染线程会重新上传。

## 动图 WebP

对于后缀为 `.webp` 且文件头符合 WebP 格式的图片，[加载器](../../src/image.rs) 使用内置的
`image-webp` 0.2.5 解码静态图和动图的海报帧。两者都不需要安装 Windows WebP 扩展。静态图不会启动动画播放。

播放时，[WebP 解码器](../../src/image/animation/webp.rs) 用同一个库解码每帧的局部矩形。
如果上一帧要求恢复背景，合成器会先把上一帧的矩形区域清为透明。接着，合成器用新帧覆盖对应区域，
或把新帧与画布上的像素混合。工作线程给合成结果标上 `WebPAnimationV1`。

WebP 和 APNG 的海报帧都可能与合成后的动画首帧不同。即使已显示海报帧，渲染线程仍会上传第 0 帧。

## APNG

[APNG 读取器](../../src/image/animation/apng.rs) 检查 PNG 数据块，用 `png` 库解码局部帧。
如果 `IDAT` 出现在第一个 `fcTL` 之前，默认图只用作海报帧。动画从第一个 `fcTL` 描述的帧开始播放。
合成后的动画帧标记为 `ApngAnimationV1`。

画下一帧之前，合成器按上一帧指定的规则处理画布。

| 处理规则 | 对画布的影响 |
|---|---|
| `DISPOSE_OP_NONE` | 保留上一帧画出的像素。 |
| `DISPOSE_OP_BACKGROUND` | 将上一帧的矩形区域清为全透明黑色。 |
| `DISPOSE_OP_PREVIOUS` | 将该区域恢复到绘制上一帧之前的状态。如果上一帧是第一个 `fcTL` 描述的帧，就将该区域清为全透明黑色。 |

只要有一帧要求 `DISPOSE_OP_PREVIOUS`，播放前检查内存时就按一整幅画布估算恢复快照的大小。
实际播放时，合成器只保存受影响的矩形区域，保存新快照前先释放旧快照。
如果估算的最大像素内存用量超过动画预算，动画无法开始播放，静态预览图仍可保留在屏幕上。

## 像素和内存检查

[Release 测试](../../scripts/verify_pr.ps1) 从 GPU 纹理读回像素，逐个与预期值比较。
表中每行统计该样本所有播放轮次、所有帧中完全匹配的像素数。

| 测试项 | 样本 | 完全匹配的像素数 |
|---|---|---|
| `probe-webp-gpu-frames` | `webp-anim-basic.webp` | 2 轮 × 3 帧 × 16 像素 = 96 |
| `probe-webp-gpu-frames` | `webp-anim-dispose.webp` | 3 帧 × 8 像素 = 24 |
| `probe-apng-gpu-frames` | `blend-alpha` | 3 帧 × 8 像素 = 24 |
| `probe-apng-gpu-frames` | `opaque-background` | 2 轮 × 3 帧 × 8 像素 = 48 |
| `probe-apng-gpu-frames` | `large-rectangles` | 3 帧 × 256 × 128 像素 = 98304 |

每个 GPU 样本和两项内存测试都要求 `credit_peak=2`、`final_credits=0`。
WebP 内存测试 `probe-webp-animation-memory` 还要求 `queued_peak=2`。

`probe-apng-animation-memory` 比较了两份 512 × 256 像素、各 64 帧的样本。
`medium` 的记录为 `animation_peak=2097152`，`medium-previous` 为 `animation_peak=2621440`。
两者相差 524288 字节，正好够保存一整幅画布的快照（每像素 4 字节）。
`animation_peak` 只统计计入动画预算的像素内存，不含进程的其他内存。

## 已知缺口

从 GPU 纹理读回像素，无法判断屏幕上的动画播放是否流畅。动图 WebP 和 APNG 的播放效果仍需人工检查。
在其他程序中按 `Ctrl+V` 能否粘贴动画帧，也还没有经过人工验收。
