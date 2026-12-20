[English](../en/building.md) | [简体中文](building.md)

<!-- doc-id: building; revision: 6; status: active -->

# 构建与测试

## 前置条件

- Windows 10 或 11，x64。
- Rust Stable 1.88 或更高。用 `rustup toolchain install stable` 安装。
- `x86_64-pc-windows-msvc` 目标。
- Windows 10 或 11 SDK，包含着色器编译器 `fxc.exe` 和资源编译器 `rc.exe`。
  MSVC 构建先在 `fxc.exe` 同目录查找 `rc.exe`，再查找 SDK 目录。
- 验证门禁需要 PowerShell 7，文档检查需要 Python 3.11 或更高版本。

## 构建

```sh
cargo build --release --locked
```

产物默认在 `target/release/pixstride.exe`。构建时会嵌入 `assets/icons/` 下的 Windows 图标。
首组 101 是程序图标，102 至 109 依次是通用图片、JPEG、PNG、GIF、WebP、BMP、TIFF 和 APNG 图标。

每个 ICO 含 11 档正方形图像，边长为 16、20、24、28、32、40、48、56、64、128 和 256 像素。
构建直接使用仓库里的 ICO。只有修改图稿后才需要用支持 RSVG 的 ImageMagick 7 和
`python -B scripts/generate_icons.py` 重新生成图标。

PR 门禁和 Windows 打包流程会比对嵌入的图标组、各帧和源 ICO 文件。便携 ZIP 的图标包含在
`pixstride.exe` 中。

## 跑默认测试套件

```sh
cargo test --locked
```

默认套件包含单元测试和进程内集成测试。部分测试需要真实 D3D11 设备、可选的系统解码器或指定的样本。
用 `cargo test --locked -- --list --ignored` 查看这些测试，按名称单独运行，并确认通过数量大于零。

## 跑 PR 门禁

门禁脚本 `scripts/verify_pr.ps1` 跑 25 步：静态检查、单元测试、文档检查、release 构建、
19 个命名探针（18 个 GPU 探针加 1 个 WIC 解码组件探针）。每个探针步骤要求至少执行一个用例。
`cargo test` 在名字过滤器匹配零用例时仍退出 0，所以门禁脚本自己检查 `running 1 test` 行。

```powershell
pwsh -File scripts/verify_pr.ps1
```

探针步骤需要一个仓库外的测试夹具目录。设置 `PIXSTRIDE_TEST_ROOT` 环境变量，或让脚本
在仓库的 `..\..\logs\pixstride-verify` 下自动创建。

19 个命名探针：

| 步骤名 | 证明什么 |
|---|---|
| `probe-a1-recovery` | 瓦片缓存热路径 p50 低于 1000 us |
| `probe-a1-unattended-viewer` | 查看器跨会话的缓存命中序列 |
| `probe-tile-gpu-readback` | 瓦片像素到达 GPU 纹理 |
| `probe-checker-background-gpu-pixels` | 棋盘背景像素数、平移缩放不变性、缩放锚点 |
| `probe-view-transform-gpu-pixels` | ViewTransform 输出与 GPU 回读一致 |
| `probe-fullscreen-gpu-pixels` | 全屏渲染产出正确像素 |
| `probe-fullscreen-viewer` | 全屏查看器窗口生命周期 |
| `probe-tile-rotation-gpu-readback` | 90 度瓦片旋转在 shader 中交换 UV 轴 |
| `probe-tile-jpeg-gpu-readback` | 大 JPEG 瓦片在四档质量下逐像素一致 |
| `probe-tile-exif-gpu-readback` | 全部 8 种 EXIF 方向产出正确瓦片，32 种配置 |
| `probe-webp-gpu-frames` | WebP 动画帧到达 GPU，像素正确 |
| `probe-webp-animation-memory` | WebP 动画 credit 与队列上限 |
| `probe-apng-animation-memory` | APNG 动画 credit 上限与 DISPOSE_OP_PREVIOUS 恢复快照开销 |
| `probe-apng-gpu-frames` | APNG 帧到达 GPU，像素与 alpha 正确 |
| `probe-streaming-memory` | 行流式内存用 `owned_row_bytes`，不用进程工作集 |
| `probe-wic-band-memory` | WIC 条带路径占用低于整幅的一半 |
| `probe-jump-resize` | 跳转对话框控件在四档缩放下保持在客户区内 |
| `probe-avif-heic-wic-codec` | AVIF/HEIC 由哪个 WIC 组件解、交出的是可见几何还是编码面；缺组件时只认账已记录的三种失败码 |
| `probe-device-lost-rebuild` | 注入一次掉卡后重建出的那一帧与同内容新建渲染器逐字节相等 |

## 文档检查

```sh
python -B scripts/check_docs.py
python -B -m unittest discover -s scripts/tests
```

第一条命令校验 UTF-8 无 BOM、LF 行尾、末尾换行、标题结构、链接目标和文档对目录。
第二条测试检查器自身。
