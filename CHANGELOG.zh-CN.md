[English](CHANGELOG.md) | [简体中文](CHANGELOG.zh-CN.md)

<!-- doc-id: changelog; revision: 1; status: active -->

# 变更日志

## 0.1.0

初始文档基线。项目未公开发布。

### 已合并能力

- Win32 原生 UI，D3D11 硬件渲染。
- JPEG、PNG、BMP 浏览，WIC 解码，CPU 与 GPU 缓存。
- 大图行流式解码：PNG、JPEG、TIFF，磁盘瓦片金字塔。
- 大图缓存构建期间的渐进预览。
- GIF、动图 WebP、APNG 播放，有上限的 credit 系统。
- 静态 WebP、ICO、TIFF 走 WIC 路径。
- 瓦片路径的 EXIF 方向校正。
- 鼠标指针锚点缩放、拖拽平移、Fit 和 100% 视图模式。
- 无边框全屏（F11 和 Esc）。
- 双页漫画阅读与边缘翻页。
- 跳转到图片对话框，集成 Everything 搜索。
- Per Monitor V2 每显示器 DPI 感知。
- 23 步 PR 门禁，含 17 个命名 GPU 探针。

### 已知缺口

- 设备丢失（Device Lost）后没有重建通路。
- AVIF、HEIC、HEIF 不能解码。
- 部分 PNG、JPEG、TIFF 编码与 ICC 或 HDR 配置不支持。
- 冷热启动延迟、Input-to-Photon 延迟、长时间稳定性未测。
- 动图 WebP 与 APNG 播放未通过人工目检。

许可证：MIT OR Apache-2.0。
