[English](../en/overview.md) | [简体中文](overview.md)

<!-- doc-id: overview; revision: 13; status: active -->

# 概述

Pixstride 是一个用 Rust 编写的 Windows 原生图片查看器，目标平台为 Windows 10 和 11 x64。
可执行文件静态导入了 `SetProcessDpiAwarenessContext`，它与所选的 Per Monitor V2 感知要求至少
Windows 10 1703 版，因此加载期 API 下限为 1703。Windows 10 实机仍未验证；此句陈述的是 API
必要条件，不构成兼容性承诺。
项目优先保证启动快、大图解码时输入跟手、资源占用有上限。

技术栈为 Rust Stable（edition 2024，最低 rust 1.88）、通过 `windows-rs` 0.62 调用 Win32、
Direct3D 11、DXGI Flip Model 交换链。没有 Electron，没有 WebView，没有跨平台抽象层。

## 当前版本能做什么

以下功能以本分支源码为准。v0.4.1 下载包不含新增格式。

- Win32 原生 UI，D3D11 硬件渲染。
- JPEG、PNG、BMP 浏览：后台 WIC 解码、目录导航、CPU 与 GPU 缓存、相邻文件预载。
- 大图行流式解码：PNG、JPEG、TIFF 超过 WIC 单帧上限时启用。磁盘瓦片金字塔存储已解码区域，
  视口从金字塔中取瓦片渲染，支持缩放与平移。
- GIF 解码与播放：自动播放、`Space` 暂停/恢复、`.` / `,` 逐帧步进。
- 动图 WebP 播放，走同一套有上限的动画管线。
- APNG 解码与播放。
- 支持多页 TIFF、BigTIFF、静态 JPEG XL、QOI、TGA 和部分静态 SVG。
- 相机 RAW 可先看内嵌预览。显影需要系统解码器支持对应机型。
- 常规尺寸静态 PNG 支持 16 位采样、Display P3 和带标记的 PQ、HLG。HDR 输出需要 Windows 开启 HDR。
- 静态 WebP、ICO、TIFF 走有上限的 WIC 路径。AVIF、HEIC、HEIF 也走 WIC，
  前提是系统装了能解这类图像的编解码组件；在已验证的构建上，部分 12 位 PQ HEIC
  在 WIC 的 HDR10 拷贝失败时可回退到内置的有界解码。
- 瓦片路径的 EXIF 方向校正。
- 鼠标指针锚点的滚轮缩放、左键拖拽平移、Fit / 100% 视图模式，普通图片、GIF 帧、瓦片共用。
- F11 进入无边框全屏，Esc 退出。
- 双页漫画阅读与边缘翻页。
- 跳转到图片对话框，可选集成 Everything 搜索。
- Per Monitor V2 每显示器 DPI 感知。
- 设备丢失恢复：`Present` 报 `DXGI_ERROR_DEVICE_REMOVED` 或 `DXGI_ERROR_DEVICE_RESET`，
  或空闲窗口收到已注册的设备移除事件时，渲染线程释放全部设备绑定对象，在同一窗口重建
  device 与交换链，再把画面接回来（证明了什么、没证明什么见[验证](verification.md)）。

## 当前版本做不到的事

以下缺口已查明，未验证。本文档集不包含它们的计划。

- 部分 PNG、JPEG、TIFF 编码与 ICC 或 HDR 配置不支持。
- 动图 WebP 与 APNG 播放未通过人工目检。
- 跨程序 Ctrl+V 粘贴未通过人工验收。
- Input-to-Photon 延迟未测。量到的那部分——冷启动、暖态输入到 `Present`、30 分钟长时间稳定性——
  写在[性能](performance.md)。
- PresentMon 实抓与 WPA 分析未做。
- 除开发机 168 DPI 之外的显示器与缩放档位未覆盖。

## 项目状态

首个公开发布是 v0.2.0，以 Windows x64 便携 ZIP 提供，附 `SHA256SUMS.txt` 校验文件，由 CI 从这个 tag 构建。
许可证为 MIT OR Apache-2.0。版本 0.4.1。
