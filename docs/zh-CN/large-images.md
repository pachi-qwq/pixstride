[English](../en/large-images.md) | [简体中文](large-images.md)

<!-- doc-id: large-images; revision: 1; status: active -->

# 大图

超过 WIC 单帧上限的图片走独立路径。解码器按批读行，写入磁盘瓦片金字塔，渲染线程把
可见瓦片上传到 `Texture2DArray` 图集。

## 瓦片金字塔

磁盘缓存使用 `PXSTILE1` 格式（`src/large/cache.rs:19`）。默认瓦片边长 1024 像素，也
支持 512 和 2048（`src/large/cache.rs:107`）。每块瓦片是源图在某个金字塔层级的一块区域。

Tile Worker（`src/large/worker.rs`）接收渲染线程的请求，通过流式解码器从源文件读行，
把完成的瓦片写到磁盘。渲染线程从磁盘读回瓦片并上传到 GPU。

## 行条带流式解码

流式解码器（`src/large/stream.rs`）按批读行。内存判据看的是产品自己报出来的条带字节数
（`owned_row_bytes`，`src/large/stream.rs:138`），不是进程工作集。

门禁里有两步读这个字段：

- `probe-streaming-memory` 要求两个夹具分别交出 `owned_row_bytes=4161536` 和
  `owned_row_bytes=12615680`。
- `probe-wic-band-memory` 在 1024 边长夹具交出 `524288`，在 3072 边长夹具的两种 EXIF 方向都
  交出 `1572864`。这一步要求每个值都低于 `StreamBudget::row_bytes`，两倍之后仍小于一整幅
  （3072 边长为 37,748,736 字节），从 1024 到 3072 只涨 3 倍而不是 9 倍，并且两种方向逐字节
  相同。全新 target 目录连跑 12 轮全绿。

WIC 那一步原来判的是子进程峰值工作集。冷 target 目录首次运行读到 25,169,920，同一份代码后续
运行只读到 13,800,000 上下，说明它量的是进程而不是条带路径。峰值仍然打印出来，采样失败看得见，
但不再决定这一步的成败。

## 渐进预览

大图在建瓦片金字塔期间显示渐进预览。概览缓冲（`src/large/overview.rs`）写入一块固定
CPU 缓冲，达到发布阈值时快照成 `OverviewFrame`。渲染线程接收 `Reply::PreviewGrow`
消息（`src/renderer/tiles.rs:788`），在棋盘底上画逐渐生长的预览带。

### 探针读数（48000x32000 PNG，冷缓存）

以下数字来自探针
`renderer::d3d11::preview_evidence_tests::release_large_preview_progressive_evidence`，
分支 `feat/large-preview-evidence`。

- 概览首次发布到达画面 17 ms，但那一帧只有 1 行概览（1 屏幕像素，肉眼不可见）。
- 用户能辨认画面的首帧在 728、731、743 ms（三轮，探针时钟）。
- 缓存建完在 10.93、11.26、11.04 s。
- 按真实 Viewer 进程的屏幕量法：首帧 729、766 ms，建完 12.3、12.6、14.7 s。差值
  来自 UI 侧路由。

建图期间画面是棋盘底、进度卡和一块自顶向下生长的预览带。预览带共 17 级台阶，每级
加 32 概览行（约 43 屏幕像素），间隔 0.65 到 0.75 s。17/17 次发布的带边与
`ViewTransform` 算出的位置对上（最差 1.3 像素）。

建图期间的输入是即时生效的，不用等建完。平移跟手，滚轮缩放从粗览带出现在屏幕上那一刻起也跟手：
`zoom_at` 会先把已发布的粗览帧登记成当前视图的像素源（`src/app.rs` 的
`register_preview_source`），不再等 Ready 分支，因为那一帧本身就带着图的原生尺寸和原生方向。
构建期放大的那一档也会保留到瓦片接管——Ready 复用已登记的代际，不会把视图复位成适应窗口。

探针把两半都钉住了：`pan_follows=true`，以及 `zoom_during_build_applied=true`，后者靠对比手势前后
发布的带几何得出，缩放锚点取实测到的带中心。初稿锚在客户区中心，当场判红——第一次可辨认发布时
带只有 44 像素高、贴着图像顶边，绕客户区中心放大 2 倍会把整块带推出屏幕。

## 已知缺口

- 设备丢失（Device Lost）后瓦片金字塔没有重建通路。
- 首次完整建缓存慢（48000x32000 PNG 需 10 到 15 s）。
- 视口尾部延迟没有归因。
- 长时间稳定性未测。
