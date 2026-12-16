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

流式解码器（`src/large/stream.rs`）按批读行。内存判据使用产品自报的 `owned_row_bytes`
字段（`src/large/stream.rs:138`），不用进程工作集。条带内存探针
（`scripts/verify_pr.ps1` 中的 `probe-streaming-memory`）报告三个夹具大小的
`owned=[524288, 1572864, 1572864]`。12 轮连跑全绿。

旧判据用全进程峰值工作集。冷启动首轮跳到 25,169,920，与条带路径无关。WIC 条带探针
（`probe-wic-band-memory`）确认条带路径占用低于整幅的一半（3072 边长夹具为
37,748,736 字节）。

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

构建期平移跟手。滚轮缩放当前不生效。根因是 `Shared::zoom_at` 要 `view_image`
（`src/app.rs:750-752`），大图路径只在 Ready 分支调 `activate_view`
（`src/renderer/tiles.rs:715`）。另有一支在修。

## 已知缺口

- 设备丢失（Device Lost）后瓦片金字塔没有重建通路。
- 首次完整建缓存慢（48000x32000 PNG 需 10 到 15 s）。
- 视口尾部延迟没有归因。
- 长时间稳定性未测。
