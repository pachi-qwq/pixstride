[English](README.md) | [简体中文](README.zh-CN.md)

<!-- doc-id: readme; revision: 36; status: active -->

# Pixstride

<img src="assets/pixstride.svg" alt="Pixstride 程序图标" width="48">

用 Rust 编写的 Windows 原生图片查看器。目标平台 Windows 10 和 11 x64。可执行文件静态导入了
`SetProcessDpiAwarenessContext`，它与所选的 Per Monitor V2 感知要求至少 Windows 10 1703 版，
因此加载期 API 下限为 1703。Windows 10 实机仍未验证；此句陈述的是 API 必要条件，不构成兼容性承诺。技术栈为 Rust
Stable（edition 2024，最低 1.88）、通过 `windows-rs` 0.62 调用 Win32、Direct3D 11、
DXGI Flip Model 交换链。没有 Electron，没有 WebView，没有跨平台层。

## 能做什么

- Win32 原生 UI，D3D11 硬件渲染。
- JPEG、PNG、BMP 浏览：后台 WIC 解码、目录导航、CPU 与 GPU 缓存、相邻文件预载。
- 大图行流式解码：PNG、JPEG、TIFF。磁盘瓦片金字塔存储已解码区域，视口渲染瓦片，
  支持缩放与平移。
- 能打开万萝图。
- GIF、动图 WebP、APNG 播放：自动播放、`Space` 暂停/恢复、`.` / `,` 逐帧步进。
- 支持多页 TIFF、BigTIFF、静态 JPEG XL、QOI、TGA 和部分静态 SVG。
- 相机 RAW 可先看内嵌预览。显影需要系统解码器支持对应机型。
- 常规尺寸静态 PNG 支持 16 位采样、Display P3 和带标记的 PQ、HLG。HDR 输出需要 Windows 开启 HDR。
- 静态 WebP、ICO、TIFF 走有上限的 WIC 路径。AVIF、HEIC、HEIF 同样由 WIC 解码，
  用的是系统里装的图像编解码组件；在已验证的构建上，部分 12 位 PQ HEIC 在 WIC 的
  HDR10 拷贝失败时可回退到内置的有界解码。
- 瓦片路径的 EXIF 方向校正。
- 设备丢失后自动恢复：`Present` 报告显卡被收回或重置，或空闲时渲染线程注册的设备移除事件
  到达时，渲染线程释放全部 D3D11 对象，在同一个窗口上重建设备与交换链，并把当前图片接回来；
  大图还会重发瓦片构建任务。
- 鼠标指针锚点的滚轮缩放、左键拖拽平移、Fit 和 100% 视图模式。
- 无边框全屏（F11 和 Esc）。
- 双页漫画阅读与边缘翻页。
- 跳转到图片对话框，可选集成 Everything 搜索。
- Per Monitor V2 每显示器 DPI 感知。

## 还没做到的事

- 设备丢失（Device Lost）恢复没有对真实拔卡或驱动重置（TDR）验证过；目前是用注入失败
  加 GPU 回读证明的。
- 部分 PNG、JPEG、TIFF 编码与 ICC 或 HDR 配置不支持。
- 冷启动、暖态输入到 Present、30 分钟长时间稳定性已实测（见[性能](docs/zh-CN/performance.md)）；
  Input-to-Photon 仍未测——那需要 PresentMon/ETW 或外接采集，本机没有这条通路。

## 状态

首个公开发布是 v0.2.0，Windows x64 便携 ZIP，附 `SHA256SUMS.txt` 校验。版本 1.0.0。许可证：MIT OR Apache-2.0。

## 文档

- [概述](docs/zh-CN/overview.md)
- [架构](docs/zh-CN/architecture.md)
- [构建与测试](docs/zh-CN/building.md)
- [支持的格式](docs/zh-CN/formats.md)
- [大图](docs/zh-CN/large-images.md)
- [查看器界面](docs/zh-CN/viewer.md)
- [动画](docs/zh-CN/animation.md)
- [验证](docs/zh-CN/verification.md)
- [性能](docs/zh-CN/performance.md)
- [贡献指南](CONTRIBUTING.zh-CN.md)
- [变更日志](CHANGELOG.zh-CN.md)

## 文档工具

Python 3.11 或更高，仅需标准库：

```sh
python -B scripts/check_docs.py
python -B -m unittest discover -s scripts/tests
```
