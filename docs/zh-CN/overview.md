[English](../en/overview.md) | [简体中文](overview.md)

<!-- doc-id: overview; revision: 15; status: active -->

# 概述

Pixstride 是一款 Windows 原生看图软件，面向 x64 版 Windows 10 和 11。
查快捷键请看 [查看器界面](viewer.md)。想知道打开某种图片是否需要安装 Windows 解码器，
请查 [支持的格式](formats.md)。

## 当前版本能做什么

| 想做什么 | 去哪里查 |
|---|---|
| 浏览文件夹、查找图片 | [跳转到图片](viewer.md#跳转到图片) 列出当前目录中的文件。Everything 运行时，还能从它的索引中查找当前目录之外的图片和压缩包。 |
| 查看局部细节 | [视图模式](viewer.md#视图模式) 包括 **适应窗口** 和 **原始像素 1:1**（100%）。默认设置下，普通浏览时滚动滚轮可围绕指针缩放，漫画阅读时要按住 `Ctrl` 再滚动。按住左键拖动可平移。动画帧和大图分块也支持这些操作。 |
| 看漫画 | [双页阅读](viewer.md#双页阅读) 介绍如何在 ZIP 或 CBZ 漫画的页面边缘翻页。按 `F11` 进入无边框全屏，按 `Esc` 退出。 |
| 查文件后缀和解码器 | [支持的格式](formats.md) 列出了多页 TIFF、BigTIFF、静态 JPEG XL、QOI、TGA，以及静态 SVG 支持的部分功能。 |
| RAW 一直显示预览图 | 完整显影需要 Microsoft Raw Image Extension 支持该机型。显影失败时，Pixstride 会保留已提取的内嵌 JPEG 预览。详见 [相机 RAW](formats.md#相机-raw)。 |
| 查看广色域或 HDR 照片 | [色彩与显示](formats.md#色彩与显示) 介绍常规尺寸的 16 位静态 PNG、Display P3、带标记的 PQ 和 HLG，以及增益图，也列出了 HEIF 的额外限制。输出 HDR 需要开启 Windows HDR，交换链也要支持 scRGB。 |
| 放大扫描件 | [大图](large-images.md) 介绍如何分批读取图像行、在磁盘上缓存分块，以及按 EXIF 方向显示分块。 |
| 逐帧查看动图 | GIF、动图 WebP 和 APNG 会 [自动播放](animation.md)。按 `Space` 暂停或继续，按 `.` 前进一帧，按 `,` 后退一帧。 |
| 移动 Pixstride 后更新文件图标 | [Windows 图标](viewer.md#windows-图标) 介绍如何登记程序和选择默认应用。在 175% 缩放（168 DPI）下，主窗口和对话框使用 28 × 28 和 56 × 56 像素的图标。 |

在本机编译请看 [构建与测试](building.md)。想了解一张图从读取到显示的过程，请看 [架构](architecture.md)。
后台加载器会沿翻图方向预载相邻文件。CPU 缓存保存解码后的像素，GPU 缓存保存已上传的纹理。

常规 JPEG、PNG、ICO 和传统 TIFF 由 Windows 图像处理组件（WIC）解码。Pixstride 可以直接解码
24 位无压缩 BMP，其他受支持的 BMP 交给 WIC。WebP 使用内置解码器。
对于超出单帧上限且编码受支持的 PNG、JPEG 和 TIFF，Pixstride 会分批读取图像行，在磁盘上构建分块金字塔。

打开 AVIF、HEIC 和 HEIF 需要系统提供能识别相应文件的解码器。如果 WIC 能识别 12 位 PQ HEIC，
却无法复制 HDR10 像素，Pixstride 可以尝试用内置解码器处理 [部分符合条件的文件](formats.md#色彩与显示)。

## 当前版本做不到的事

部分 PNG、JPEG 和 TIFF 编码超出 [支持范围](formats.md#编码及大小限制)，ICC 和 HDR 配置文件也只支持一部分。
动画帧和大图分块使用 8 位像素。使用 SDR 显示器时，Pixstride 会对支持的 HDR 静态图做色调映射。

**仍待验证的项目。** 动图 WebP 和 APNG 的屏幕播放效果还需人工检查，在其他程序中按 `Ctrl+V` 粘贴图片也待人工验收。
显示测试只覆盖一台 168 DPI 的 4K 显示器，其他显示器和缩放比例尚未验证。

[性能](performance.md) 记录了从创建进程到首次 `Present` 的耗时、程序运行中从输入到 `Present` 的耗时，
以及一次 29.8 分钟的稳定性测试。这些测量只覆盖应用端。从输入到屏幕发光的延迟尚未测量，
也没有用 PresentMon 采集事件或用 Windows Performance Analyzer（WPA）分析跟踪记录。

## 项目状态

当前源码版本为 1.0.0。首个公开版本是 v0.2.0，持续集成系统（CI）根据发布标签构建了
Windows x64 便携 ZIP 包和校验文件 `SHA256SUMS.txt`。许可证为 MIT OR Apache-2.0。

Pixstride 使用 Rust Stable（Rust 2024 版，最低要求 1.88），通过 `windows-rs` 0.62 调用 Win32，
由 Direct3D 11（D3D11）提供硬件渲染，使用 DXGI 翻转模型交换链。程序不依赖 Electron、WebView
或跨平台界面层。设计目标是缩短启动时间、限制内存占用，让你在大图解码期间仍能翻图。

可执行文件在加载时静态导入 `SetProcessDpiAwarenessContext`，并采用 Per Monitor V2 模式感知每台显示器的 DPI。
因此，加载程序所需的最低系统版本为 Windows 10 1703。项目尚未在 Windows 10 实机上验证兼容性。

遇到 `DXGI_ERROR_DEVICE_REMOVED` 或 `DXGI_ERROR_DEVICE_RESET`，或窗口空闲时收到已注册的设备移除通知，
渲染线程会释放与设备绑定的资源，在同一窗口重建设备和交换链，再尝试恢复原有画面。
[验证](verification.md) 列出了测试注入的故障。实际移除显卡和驱动重置仍未验证。
