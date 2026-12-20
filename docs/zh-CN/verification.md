[English](../en/verification.md) | [简体中文](verification.md)

<!-- doc-id: verification; revision: 8; status: active -->

# 验证

## 默认测试套件

```sh
cargo test --locked
```

核对当前提交时，以该提交的测试摘要为准。早期一次运行记录为 580 项通过、0 项失败、
72 项跳过。带 `#[ignore]` 的用例各有运行条件，列出和单独运行这些用例的方法见
[构建与测试](building.md)。

## PR 门禁

`scripts/verify_pr.ps1` 先按顺序执行六项检查，再运行 release 探针。

| 步骤 | 检查内容 |
|---|---|
| `cargo-fmt` | 整个工作区的 Rust 格式 |
| `cargo-clippy` | 检查所有目标，警告视为错误 |
| `cargo-test` | 按锁定的依赖运行默认测试 |
| `docs-check` | 公开文档及双语文档目录 |
| `docs-tests` | `scripts/tests` 下的测试 |
| `cargo-build-release` | 检查 Cargo 报告的可执行文件中的图标和版本资源 |

接下来的 19 步各运行一个默认跳过的 release 用例。名称匹配不到用例时，Cargo 也可能返回
0。门禁会把成功测试摘要中的通过数相加，每个探针至少要有一个用例通过。仅凭
`running 1 test` 无法判断结果。完整门禁共 25 步，带 `-SkipReleaseProbes` 时只检查前六步。

| 探针 | 核对的证据 |
|---|---|
| `probe-a1-recovery` | 缓存预热后取 30 个样本，中位数 `warm_p50_us` 不超过 1000 微秒 |
| `probe-a1-unattended-viewer` | 多次启动查看器，缓存命中顺序为 `false,true,false,false,false,true` |
| `probe-tile-gpu-readback` | 从 GPU 纹理读回的分块像素与预期相同 |
| `probe-checker-background-gpu-pixels` | 核对棋盘格像素数、平移与缩放结果，以及调整窗口大小后两幅画面重叠的部分 |
| `probe-view-transform-gpu-pixels` | 读回的像素符合视图变换的预期结果 |
| `probe-fullscreen-gpu-pixels` | 读回并核对全屏渲染的像素 |
| `probe-fullscreen-viewer` | 在实际窗口上进入和退出全屏 |
| `probe-tile-rotation-gpu-readback` | 顺时针旋转 90° 时，着色器交换 UV 轴 |
| `probe-tile-jpeg-gpu-readback` | 原图、最近邻采样、水平镜像和旋转 90° 四种显示方式均以 Windows 图像处理组件（WIC）的整图解码结果为参照，各颜色通道差值为零 |
| `probe-tile-exif-gpu-readback` | 32 种组合覆盖全部八种 EXIF 方向，包括原图就需要交换坐标轴的情形，像素差值均为零 |
| `probe-webp-gpu-frames` | 两份 WebP 样本的帧像素均与预期一致，帧额度峰值为二，结束时全部归还 |
| `probe-webp-animation-memory` | 帧额度和队列长度的峰值均为二，结束时无占用额度 |
| `probe-apng-animation-memory` | 核对三种情况下的帧额度和内存峰值，含 `DISPOSE_OP_PREVIOUS` 恢复快照占用的 524288 字节 |
| `probe-apng-gpu-frames` | 三种情况下读回的帧与预期一致，包含透明像素 |
| `probe-streaming-memory` | 两种图片尺寸下，逐行解码缓冲区占用的字节数 |
| `probe-wic-band-memory` | 不同图片尺寸与方向下，WIC 条带缓冲区占用的字节数 |
| `probe-jump-resize` | 四档窗口大小下，十个控件均在客户区内。窗口越大，列表越高，计数行的位置越靠下 |
| `probe-avif-heic-wic-codec` | 两份样本各自的 WIC 解码器身份及可见尺寸，或已记录的失败码 |
| `probe-device-lost-rebuild` | 注入故障后在同一窗口重建设备和交换链，读回的 1024 个像素与新建渲染器的结果完全相同 |

WIC 探针通过 `CreateDecoderFromFilename` 打开 AVIF 和 HEIC 样本。解码成功时，探针要求取得
解码器的 CLSID 和非空显示名称，以及 `64x48` 的可见帧。编码图像为 64 × 64 像素，
容器中的 `clap` 指定裁剪区域。

此前，安装了 HEIF 扩展的开发机成功解码了样本，`windows-latest` 运行器则记录了解码器错误。
解码失败时，仅接受 `WINCODEC_ERR_COMPONENTNOTFOUND`、`REGDB_E_CLASSNOTREG` 和
`WINCODEC_ERR_COMPONENTINITIALIZEFAILURE`。其他 HRESULT 会导致用例失败。默认用例
`image::formats_tests::avif_heic_failure_codes_map_to_recorded_shapes` 检查错误码映射。
此前将无效数据命名为 `bogus.avif` 交给 WIC，也得到过 `0x88982F50`。仅凭这个码无法判断安装了哪些解码组件。

## 探针模式

读探针日志时要看具体断言。像素测试从 GPU 纹理读回数据，内存测试报告缓冲区大小，窗口测试则可直接测量控件矩形。
门禁要求输出证据字段时，即使用例正常退出，缺少字段仍会导致检查失败。

例如，`probe-checker-background-gpu-pixels` 要求输出以下结果。

- `exact_pixels=N`，其中 N 至少为 20000。
- `pan_invariant=[...]`，方括号内至少有五个字符。
- `zoom2_pan32_identical=true` 和 `resize_overlap_identical=true`。
- `cell_screen_px_measured=100%:32x32 150%:32x32 200%:32x32`。百分比表示查看器的图像缩放比例。

## 内存探针演变

`large::stream::tests::release_wic_band_memory_probe` 检查 `owned_row_bytes`，即程序为条带缓冲区持有的字节数。
图片边长为 1024 像素时，预期为 `524288` 字节。边长为 3072 像素时，整帧为 37,748,736 字节，
两种受测 EXIF 方向的条带缓冲区均为 `1572864` 字节。从全新的 target 目录开始连续运行十二次，缓冲区读数相同。

旧判据使用子进程的峰值工作集 `PeakWorkingSet64`。同一份代码，首次运行曾读到 25,169,920 字节，
后续约为 13,800,000 字节。现在仍记录工作集，内存判据只看缓冲区。另一个逐行解码探针检查的
`owned_row_bytes` 分别为 `4161536` 和 `12615680` 字节。

## 文档检查

```sh
python -B scripts/check_docs.py
python -B -m unittest discover -s scripts/tests
```

检查器要求文件采用无 BOM 的 UTF-8 编码、LF 行尾和末尾换行。每页须有且仅有一个一级标题，标题不能跳级。
它还会检查本地链接目标和私有路径，并按 `docs/document-pairs.json` 核对双语文档的元数据和共享技术字面量。
第二条命令运行文档工具的测试。

## CI

每次推送或提交拉取请求时，`docs.yml` 都会运行上述两条文档检查命令。`rust.yml` 检查格式，
运行 Clippy 和默认测试，通过 `scripts/verify_icons.ps1 -Build` 构建并检查 release 程序，
再运行 `cargo doc --no-deps --locked`。本地完整门禁还会运行 19 个 release 探针。

两个 Windows 打包流程都使用静态 C 运行库，为 `x86_64-pc-windows-msvc` 运行测试并构建。
两者都会解压 ZIP，确认包内恰有 `pixstride.exe`、`LICENSE-APACHE`、`LICENSE-MIT` 和
`THIRD-PARTY-NOTICES.txt` 四项，再将解包后的程序交给 `scripts/verify_icons.ps1 -Executable`
检查，并为 ZIP 生成 SHA-256 校验值。`windows-package.yml` 将校验值写入 `SHA256SUMS`，还会逐个比对打包前后的文件哈希。
`release.yml` 核对标签、Cargo 版本和应用清单版本，然后创建含 `SHA256SUMS.txt` 的发布草稿。
检查脚本将程序内的 PNG 帧与源图标逐帧比对，并核对文件版本和产品版本是否与 Cargo 包版本一致。
脚本不检查 Windows 桌面上实际显示的图标。

## 未验证的部分

**物理设备丢失。** 门禁为 `renderer::d3d11::tests::release_device_lost_rebuild_gpu_readback`
设置 `PIXSTRIDE_TEST_DEVICE_LOST_AT_FRAME=1`。探针要求设置该变量，并将首次 `Present`
的返回值替换为 `DXGI_ERROR_DEVICE_REMOVED`。2026-12-19 实测，在同一窗口上创建第二条翻转模型交换链时，
只要原交换链仍在使用，或执行 `ClearState` 和 `Flush` 后仍持有一份旧链的 COM 引用，
创建就返回 `0x80070005`。释放旧链后才能创建替代的交换链。

`renderer::device_lost::tests` 中的默认测试涵盖错误归类、重试预算、耗尽后的提示，以及重建后重新绘制和读取新快照的要求。
`renderer::d3d11::tests::present_failure_mapping_hands_rebuild_to_the_loop_and_reports_the_rest`
检查哪些错误应交给恢复循环。另一个窗口探针
`renderer::d3d11::tests::release_device_lost_loop_presents_again_probe` 在注入错误后停止投递输入，
等待渲染线程再次成功调用 `Present`。另有可单独运行的测试，移除测试进程自己的 WARP 软件设备。
物理显卡移除和系统驱动重置仍未验证。

**显示与桌面行为。** [性能测量](performance.md) 记录了启动查看器、在已运行的查看器中选图、滚轮缩放、拖拽平移和复位的耗时，
以及一次持续 29.8 分钟的混合操作。这些计时都在查看器内完成。输入到屏幕发光的延迟、
PresentMon 采集和 Windows Performance Analyzer（WPA）分析仍未验证。实机显示器只覆盖了 168 DPI。
动画 WebP 与 APNG 播放的人工目检、跨程序 Ctrl+V 粘贴也尚未验收。
