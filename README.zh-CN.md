[English](README.md) | [简体中文](README.zh-CN.md)

<!-- doc-id: readme; revision: 23; status: active -->

# Pixstride

用 Rust 编写的 Windows 原生图片查看器。目标平台 Windows 10 和 11 x64。技术栈为 Rust
Stable（edition 2024，最低 1.85）、通过 `windows-rs` 0.62 调用 Win32、Direct3D 11、
DXGI Flip Model 交换链。没有 Electron，没有 WebView，没有跨平台层。

## 能做什么

- Win32 原生 UI，D3D11 硬件渲染。
- JPEG、PNG、BMP 浏览：后台 WIC 解码、目录导航、CPU 与 GPU 缓存、相邻文件预载。
- 大图行流式解码：PNG、JPEG、TIFF。磁盘瓦片金字塔存储已解码区域，视口渲染瓦片，
  支持缩放与平移。
- 一张 48000×32000 的 PNG 能打开（源文件 2,071,102,933 字节，约 1.93 GiB，我们叫它万萝图）。
  第一次开它会先问一句要不要为它建磁盘缓存，同意后金字塔还在长的时候就能缩放和平移那张渐进粗览。
  实测耗时与判据在 `docs/zh-CN/large-images.md`。
- GIF、动图 WebP、APNG 播放：自动播放、`Space` 暂停/恢复、`.` / `,` 逐帧步进。
- 静态 WebP、ICO、TIFF 走有上限的 WIC 路径。
- 瓦片路径的 EXIF 方向校正。
- 鼠标指针锚点的滚轮缩放、左键拖拽平移、Fit 和 100% 视图模式。
- 无边框全屏（F11 和 Esc）。
- 双页漫画阅读与边缘翻页。
- 跳转到图片对话框，可选集成 Everything 搜索。
- Per Monitor V2 每显示器 DPI 感知。

## 还没做到的事

- AVIF、HEIC、HEIF 在浏览器中可见但不能解码。
- 设备丢失（Device Lost）后没有重建通路。
- 部分 PNG、JPEG、TIFF 编码与 ICC 或 HDR 配置不支持。
- 冷热启动延迟、Input-to-Photon 延迟、长时间稳定性未测。

## 状态

首个公开发布是 v0.2.0，Windows x64 便携 ZIP，附 `SHA256SUMS.txt` 校验。版本 0.2.0。许可证：MIT OR Apache-2.0。

## 文档

- [概述](docs/zh-CN/overview.md)
- [架构](docs/zh-CN/architecture.md)
- [构建与测试](docs/zh-CN/building.md)
- [支持的格式](docs/zh-CN/formats.md)
- [大图](docs/zh-CN/large-images.md)
- [查看器界面](docs/zh-CN/viewer.md)
- [动画](docs/zh-CN/animation.md)
- [验证](docs/zh-CN/verification.md)
- [贡献指南](CONTRIBUTING.zh-CN.md)
- [变更日志](CHANGELOG.zh-CN.md)

## 文档工具

Python 3.11 或更高，仅需标准库：

```sh
python -B scripts/check_docs.py
python -B -m unittest discover -s scripts/tests
```
