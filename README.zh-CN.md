[English](README.md) | [简体中文](README.zh-CN.md)

<!-- doc-id: readme; revision: 20; status: fullscreen-review -->

# Pixstride

Pixstride 是一个 Windows 原生图片查看器项目，目标是快速启动、低延迟交互和有界的资源占用。

项目受 MassiGra 轻量化界面和快速交互体验启发，阶段 A–C 均已完成并合并。
[阶段 C PR #4](https://github.com/pachi-qwq/pixstride/pull/4) 记录了负责人提供的六项 Windows 人工验收，结果全部通过。
项目尚无公开发行版。阶段 D 已合并 EXIF 修正、GIF 播放及统一视口几何，后续范围仍需负责人批准。

## 当前基础

已选定 Rust Stable、通过 windows-rs 调用的 Win32、Direct3D 11 和 DXGI Flip Model
交换链（DXGI Swap Chain），目标平台为 Windows 10/11 x64。已合并的实现包括：

- Win32 原生 UI 和 D3D11 硬件渲染。
- JPEG/PNG/BMP 浏览、WIC 后台解码、同目录导航、CPU/GPU 缓存、相邻预加载及 GPU 缓存命中快速切换。
- 超大 PNG、JPEG 与 TIFF 的行流式解码、磁盘 Tile Pyramid、视口分块渲染、缩放和平移。
- Generation 过期任务保护、有界 CPU/GPU 缓存驻留，以及独立的大图资源预算。

[D1-a GIF 首帧](docs/zh-CN/stage-d1a.md)已通过 [PR #7](https://github.com/pachi-qwq/pixstride/pull/7) 合并：
先进行有界结构校验，再将首个图像帧合成到透明画布，负责人五项 Windows 人工验收全部通过。
[D1-b1 动画后台 Worker](docs/zh-CN/stage-d1b1.md) 已合并；
[D1-b2 D3D11 GIF 播放](docs/zh-CN/stage-d1b2.md)通过 PR #9 合并，包括有界帧交接、Delay/Loop 调度及 Space 暂停/恢复。
负责人报告 D1-b2 八项 Windows 人工验收全部通过。

本分支补齐了日常主力格式：WebP（静态）、ICO 与 TIFF 走同一条有界 WIC 解码路径与同一
`Bgra8Premultiplied` 契约——ICO 取文件内面积最大的帧而不是目录首项，多页 TIFF 取第 0 页。
AVIF、HEIC、HEIF 会出现在目录里，系统缺少对应图像扩展时给出可读中文提示并保留原始 HRESULT，
不崩溃也不静默过滤。动图 WebP 现在能播：走 GIF 同一条有界动画管线，支持自动播放、`Space` 暂停/恢复和
`.`/`,` 逐帧，但用自己的整幅画布合成器与独立的 `WebPAnimationV1` 内容标签；静态 WebP 仍走单帧路径。
这部分只有像素、内存与窗口自动化探针的证据，负责人尚未做过 Windows 人工验收，因此此处不作人工验证声明。

[D3-a1 统一视口几何](docs/zh-CN/stage-d3a1.md) 已通过 PR #10 合并：鼠标锚点滚轮缩放、左键拖动，以及普通图、GIF 帧和 Tile 一致的
Fit/100% 行为。负责人报告 D3-a1 Windows 人工验收 10/10 项通过。
本地分支增加 [D3-a2 无边框全屏](docs/zh-CN/stage-d3a2.md)，支持 F11/Esc、原生窗口恢复及大图构建进度。
自动化验证通过；负责人反馈已执行的全屏场景正常，五项进度检查通过。未覆盖的显示器/DPI 场景仍未验证，PR 审核及合并待完成。

目前由独立渲染线程管理 GPU 资源，通过有界后台任务解码图片，并为超大图片设置独立路径。
线程方案、缓存预算和分块尺寸仍需实验验证；测试计划中列出的格式不代表已经支持。

超大图片首次完整缓存构建较慢，尚无渐进式预览；历史视口长尾尚未完全归因。Device Lost、实际磁盘耗尽、分配失败和
长期稳定性仍需更全面的测试。部分 PNG、JPEG 与 TIFF 编码及 ICC/HDR 尚未支持，具体见[阶段 C 限制](docs/zh-CN/stage-c.md)。
Present 返回不代表画面已经显示到屏幕。

## 阅读和参与

- [阶段 A 实现与验证](docs/zh-CN/stage-a.md)
- [阶段 B 图片浏览实现与限制](docs/zh-CN/stage-b.md)
- [阶段 C 超大图片流式实现与验证](docs/zh-CN/stage-c.md)
- [架构范围与评审整改](docs/zh-CN/architecture.md)
- [开发状态与文档检查](docs/zh-CN/development.md)
- [跨格式压力测试计划](docs/zh-CN/stress-testing.md)
- [写作规范](docs/STYLE_GUIDE.zh-CN.md)与[术语表](docs/TERMINOLOGY.zh-CN.md)
- [贡献指南](CONTRIBUTING.zh-CN.md)
- [GitHub 工作流、许可证与发布计划](docs/zh-CN/maintenance.md)

文档工具仅使用 Python 3.11 及以上版本的标准库：

```sh
python -B scripts/check_docs.py
python -B -m unittest discover -s scripts/tests
```

私人样本、设计草稿、机器检测报告和生成的缓存应保存在仓库外。通过本地配置或环境变量提供
测试路径，不要在 Issue 中附加私人图片或未经脱敏的诊断信息。

## 许可证

Pixstride 采用 MIT 或 Apache-2.0 双许可证，使用者可以自行选择其中一种许可证。
完整条款见 [LICENSE-MIT](LICENSE-MIT) 和 [LICENSE-APACHE](LICENSE-APACHE)。
SPDX 许可证表达式为 `MIT OR Apache-2.0`。

第三方组件保留各自的许可证和声明要求。
