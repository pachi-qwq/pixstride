[English](README.md) | [简体中文](README.zh-CN.md)

<!-- doc-id: readme; revision: 37; status: active -->

# Pixstride

<img src="assets/pixstride.svg" alt="Pixstride 程序图标" width="48">

Pixstride 是一款免安装的看图软件，适用于 x64 版 Windows 10 和 Windows 11。
打开一张照片，就能接着翻看同一文件夹里的其他图片。遇到大幅扫描件，可以放大看细节。
读 ZIP 或 CBZ 漫画时，还可以把两页并排显示。

程序用到的系统 API 要求 Windows 10 至少为 1703 版。目前只在 Windows 11 上做过实机测试。

## 打开第一张图片

1. 在 [GitHub 发布页](https://github.com/pachi-qwq/pixstride/releases) 下载同一版本的
   `pixstride-windows-x64.zip` 和 `SHA256SUMS.txt`。
2. 在下载目录打开 PowerShell，运行
   `(Get-FileHash .\pixstride-windows-x64.zip -Algorithm SHA256).Hash`。
   将结果与 `SHA256SUMS.txt` 里的校验值比较，忽略字母大小写。两者一致再继续。
3. 解压 ZIP，双击解压目录里的 `pixstride.exe`。
4. 按 `Ctrl+O` 打开图片或压缩包，也可以把文件拖进窗口。

## 能做什么

| 要做的事 | 默认操作 |
| --- | --- |
| 浏览当前文件夹 | 按左方向键看上一张，按右方向键看下一张。 |
| 查找图片 | 在「浏览」菜单选择「跳转到图片…」。也可以用 Everything 搜索。 |
| 查看细节 | 把指针移到想看的位置，用滚轮缩放。按住鼠标左键拖动可平移图片。 |
| 切换显示比例 | 按 `F` 让图片适应窗口，按 `1` 以 100% 显示。 |
| 全屏看图 | 按 `F11` 进入无边框全屏，按 `Esc` 退出。 |
| 控制动图 | GIF、动态 WebP 和 APNG 会自动播放。按 `Space` 暂停或继续，按 `.` 看下一帧，按 `,` 看上一帧。 |
| 阅读漫画 | 在「阅读」菜单选择阅读方向，按 `D` 切换双页阅读。滚到页顶或页底后继续滚动即可翻页。按住 `Ctrl` 用滚轮缩放。 |

要把 Pixstride 设为默认看图软件，在菜单栏选择「设置 → Windows 默认应用…」。Pixstride 会为当前账户
登记程序路径和图标，然后打开 Windows 设置。也可以打开 Pixstride 的设置窗口，切到「默认应用」页，
点击「前往 Windows 设置设为默认…」。登记本身不会改变默认应用。请在 Windows 设置中为想更改的扩展名
选定 Pixstride。升级或移动 `pixstride.exe` 后，重复以上步骤。

图形设备失效时，Pixstride 可以在原窗口恢复当前图片。测试已覆盖注入故障后的恢复，
实机拔卡和驱动重置尚未验证。见 [恢复测试](docs/zh-CN/verification.md)。

### 图片格式

Pixstride 能打开 JPEG、PNG、BMP、静态 WebP、ICO、CUR、多页 TIFF、BigTIFF、静态 JPEG XL、
QOI、TGA 和部分静态 SVG。翻图时，程序会在后台预先解码相邻图片，并将图片缓存在内存和显存中。

- 打开支持分块的 **PNG、JPEG 或 TIFF 大图** 时，程序会先显示预览，同时在磁盘上建立缓存。
  这时就能缩放和平移。程序分批读取图像行，按解码顺序保存不同分辨率的分块，
  绘制时再应用 JPEG 和 TIFF 的方向信息。
  [大图测试](docs/zh-CN/large-images.md) 用过一张 48,000 × 32,000 像素的 PNG。
- **相机 RAW** 文件里如果有可读的内嵌 JPEG，Pixstride 会先显示这张预览图。
  完整显影需要安装 Microsoft Raw Image Extension，且该扩展须支持相应机型。显影失败时，预览图会保留。
  没有可读的内嵌预览时，只有显影成功后才能看到图片。
- 要打开 **AVIF、HEIC 或 HEIF** 文件，系统须装有相应的 Windows 图像处理组件（WIC）解码器。
  在已测试的版本中，如果 WIC 复制 HDR10 像素失败，内置解码器仍可读取部分 12 位 PQ HEIC
  文件，具体取决于图片尺寸和编码格式。
- 常规尺寸的 **静态 PNG** 支持 16 位采样、Display P3 和带标记的 PQ 或 HLG。
  要以 HDR 显示，请先在 Windows 中开启 HDR。

## 还没做到的事

有的 PNG、JPEG 或 TIFF 编码无法打开，部分 ICC 或 HDR 配置也不支持。
遇到文件打不开或颜色不对时，可查阅 [格式限制](docs/zh-CN/formats.md)。

普通图片默认每条边最多 16,384 像素，解码后的像素缓冲最多 256 MiB。
静态 WebP 用内置解码器，ICO 和经典 TIFF 用 WIC。两条路径解码像素时都遵守 Pixstride 的图片预算。

测试记录了冷启动、缓存预热后的输入延迟，以及一次 29.8 分钟的稳定性测试。
延迟计时到程序提交画面为止，屏幕实际显示新画面所需的时间尚未测量。见 [性能报告](docs/zh-CN/performance.md)。

## 状态

本仓库的源码版本为 1.0.0，首个公开发布的版本为 v0.2.0。许可证为 `MIT OR Apache-2.0`。

构建 Pixstride 需要 Rust Stable 1.88 或更高版本（edition 2024）。原生 Win32 界面使用
`windows-rs` 0.62，不依赖 Electron、WebView 或跨平台界面框架。Pixstride 用 Direct3D 11（D3D11）
渲染图片，通过 DXGI 翻转模型交换链显示画面。

程序静态导入 `SetProcessDpiAwarenessContext` 来启用 Per Monitor V2，让界面跟随各显示器的
缩放比例调整。这决定了程序对 Windows 10 版本的最低要求。

## 文档

- [查看器操作](docs/zh-CN/viewer.md) 和 [动图播放](docs/zh-CN/animation.md)
- [支持的格式](docs/zh-CN/formats.md) 和 [大图](docs/zh-CN/large-images.md)
- [项目概述](docs/zh-CN/overview.md) 和 [架构](docs/zh-CN/architecture.md)
- [构建与测试](docs/zh-CN/building.md)
- [验证](docs/zh-CN/verification.md) 和 [性能实测](docs/zh-CN/performance.md)
- [贡献指南](CONTRIBUTING.zh-CN.md) 和 [变更日志](CHANGELOG.zh-CN.md)

## 文档工具

在仓库根目录运行以下两条命令。需要 Python 3.11 或更高版本，只用标准库。

```sh
python -B scripts/check_docs.py
python -B -m unittest discover -s scripts/tests
```
