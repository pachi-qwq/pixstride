[English](../en/verification.md) | [简体中文](verification.md)

<!-- doc-id: verification; revision: 6; status: active -->

# 验证

Pixstride 用分层验证策略。单元测试在进程内跑。GPU 探针需要真实 D3D11 设备和 release
构建。PR 门禁脚本把两者合成一次无人值守运行。

## 默认测试套件

```sh
cargo test --locked
```

默认套件写作时报告 580 passed、0 failed、72 ignored。被忽略的用例是标了 `#[ignore]`
的 GPU 探针，需要 `cargo test --release` 和真实 GPU。

## PR 门禁

门禁脚本 `scripts/verify_pr.ps1` 按顺序跑 25 步。每步必须在输出中看到
`running 1 test`。`cargo test` 在名字过滤器匹配零用例时仍退出 0，所以门禁脚本强制
真正执行。这是对本仓库踩过的假绿形状的防护。

25 步：

| 步骤 | 类型 |
|---|---|
| `cargo-fmt` | 静态 |
| `cargo-clippy` | 静态 |
| `cargo-test` | 单元测试 |
| `docs-check` | 文档 |
| `docs-tests` | 文档工具 |
| `cargo-build-release` | 构建并比对嵌入的图标资源与源 ICO 文件 |
| `probe-a1-recovery` | GPU 探针 |
| `probe-a1-unattended-viewer` | GPU 探针 |
| `probe-tile-gpu-readback` | GPU 探针 |
| `probe-checker-background-gpu-pixels` | GPU 探针 |
| `probe-view-transform-gpu-pixels` | GPU 探针 |
| `probe-fullscreen-gpu-pixels` | GPU 探针 |
| `probe-fullscreen-viewer` | GPU 探针 |
| `probe-tile-rotation-gpu-readback` | GPU 探针 |
| `probe-tile-jpeg-gpu-readback` | GPU 探针 |
| `probe-tile-exif-gpu-readback` | GPU 探针 |
| `probe-webp-gpu-frames` | GPU 探针 |
| `probe-webp-animation-memory` | GPU 探针 |
| `probe-apng-animation-memory` | GPU 探针 |
| `probe-apng-gpu-frames` | GPU 探针 |
| `probe-streaming-memory` | GPU 探针 |
| `probe-wic-band-memory` | GPU 探针 |
| `probe-jump-resize` | GPU 探针 |
| `probe-avif-heic-wic-codec` | 解码组件探针 |
| `probe-device-lost-rebuild` | GPU 探针 |

`probe-device-lost-rebuild` 是唯一自带环境变量的步骤：它设
`PIXSTRIDE_TEST_DEVICE_LOST_AT_FRAME=1`。没有这条缝就没有可观察的掉卡通路，探针在缺该变量时
拒绝运行，而不是静默通过。

`probe-avif-heic-wic-codec` 必须在两种机器上都成立。装了 HEIF 商店包的开发机走「解得开」分支，
探针在那里要求解码器身份（CLSID 与非空友好名）以及可见首帧几何 `64x48`——夹具的编码面是
64x64，可见区由 ISOBMFF 的 `clap` 裁出。GitHub 的 `windows-latest` 没有该商店包，走「缺组件」
分支，此时失败码必须落在探针认账的三种之内（`WINCODEC_ERR_COMPONENTNOTFOUND`、
`REGDB_E_CLASSNOTREG`、`WINCODEC_ERR_COMPONENTINITIALIZEFAILURE`）；出现第四种码算回归，
不能当成「这台机器没装组件」。反过来说，认账的也只是 WIC 交出哪个码：本机把一段垃圾字节命名成
`bogus.avif` 丢给同一个 `CreateDecoderFromFilename`，回的同样是 `0x88982F50`——容器认不出来时
WIC 给的就是这个码，所以不能用它断言安装状态。这张码表另有默认用例
`image::formats_tests::avif_heic_failure_codes_map_to_recorded_shapes` 守着，CI 每轮都会跑到，
所以即使在永不解码的 runner 上，这一步也不会烂成空转。

## 探针模式

每个 GPU 探针走同一套路。测试名以 `release_` 开头，后跟描述性后缀。测试创建真实
HWND 或 D3D11 设备，执行操作，回读 GPU 纹理数据，把结构化键值证据打印到 stdout。
门禁脚本匹配输出中的特定模式，确认探针确实证明了它声称的东西。

例如 `probe-checker-background-gpu-pixels` 必须打印：

- `exact_pixels=N`，N 至少 20000。
- `pan_invariant=[...]`，至少 5 个字符的证据。
- `zoom2_pan32_identical=true`。
- `resize_overlap_identical=true`。
- `cell_screen_px_measured=100%:32x32 150%:32x32 200%:32x32`。

任何模式缺失，即使测试本身退出 0，门禁也会失败。

## 内存探针演变

`probe-wic-band-memory`（`large::stream::tests::release_wic_band_memory_probe`）换了判据。
它原来读子进程峰值工作集（`PeakWorkingSet64`），那是全进程数字，还包含测试二进制底噪。全新
target 目录第一次运行读到 25,169,920，同一份代码后面只读到 13,800,000 上下——条带路径什么都没
变，首轮就能把门禁打红。

新判据看产品自己报出来的条带缓冲字段（`owned_row_bytes`，`src/large/stream.rs:138`）：1024
边长是 `524288`，3072 边长在两种 EXIF 方向都是 `1572864`。全新 target 目录连跑 12 轮全绿，
数字一致。同一模块里的 `probe-streaming-memory` 一直用的是它自己的 `owned_row_bytes` 读数
（`4161536` 和 `12615680`），没有依赖进程内存。

## 文档检查

```sh
python -B scripts/check_docs.py
python -B -m unittest discover -s scripts/tests
```

第一条命令校验：

- UTF-8 无 BOM、LF 行尾、末尾换行。
- 标题结构（一个 H1，不跳级）。
- 链接目标存在且不是私有路径。
- 文档对与 `docs/document-pairs.json` 中的目录条目匹配。
- 共享技术字面量在英文和中文版本中都出现。

第二条测试检查器自身。

## CI

两个 GitHub Actions 工作流在每次 push 和 pull request 时运行：

- `docs.yml` 跑 `check_docs.py` 和文档单元测试。
- `rust.yml` 跑 `cargo fmt`、`cargo clippy`、`cargo test`、`cargo build --release`、
  `cargo doc`。

完整门禁脚本（`verify_pr.ps1`）在本地跑。需要带 GPU 的 Windows 机器。

## 未验证的部分

以下领域目前没有自动化或人工验证：

- 真实拔卡或驱动重置下的设备丢失（Device Lost）恢复。重建通路本身是有证据的：11 条默认用例
  （`renderer::device_lost::tests::*` 与
  `renderer::d3d11::tests::present_failure_mapping_hands_rebuild_to_the_loop_and_reports_the_rest`）
  钉住错误码归类、有界重试预算、超限文案，以及重建留下的两件事（欠一次重画、欠一次快照重取）；
  门禁里的探针 `renderer::d3d11::tests::release_device_lost_rebuild_gpu_readback` 断言注入一次
  `DXGI_ERROR_DEVICE_REMOVED` 之后，重建出的渲染线程交回的那一帧与"同内容新建的渲染器"**逐字节相等**。
  这条探针还打印两个设备侧反向对照：同一 HWND 上已有 flip 链在用时再建一套会被拒；本侧只是**多留一份
  旧链引用**再走同一条新建，同样被拒（`0x80070005`，2026-12-19 实测）。后一条替换上一轮的一个推断——
  当时写的是"`ClearState`+`Flush` 之后留一份 COM 引用就不再阻塞新建"，那句话来自一条存活的变异，
  而它的改动没有留档、不可复现；本轮直接量，结果相反。至于"循环到底有没有补那一帧"（此前任何用例
  都没走过的一段接线）由窗口探针
  `renderer::d3d11::tests::release_device_lost_loop_presents_again_probe` 守：它跑真渲染线程，在第 1 次
  `Present` 上注入掉卡，之后**不再投任何输入**，只等第一次成功的 `Present`——那个样本只能来自补画。
  仍然没有任何测试能在这里替代"驱动真的没了"：测试缝改的只是 `Present` 的返回码。要看到真移除，
  需要 D3D11 调试层（`d3d11SDKLayers.dll`，随 Windows SDK 的可选功能 Graphics Tools 安装，本机没有）
  再加上 `D3D11RemoveDevice` 的绑定，或者用机器级驱动设置逼一次 TDR。两条都要管理员、都要改系统状态，
  所以留在本轮边界之外。
- Input-to-Photon 延迟。量到的是应用侧墙钟：冷启动与暖态选择路径的对照、滚轮缩放、拖拽平移、
  复位键，以及 29.8 分钟混跑——都记在[性能](performance.md)。`Present` 之后显示器那一侧没有任何观测。
- PresentMon 实抓与 WPA 分析。
- 除 168 DPI 之外的显示器与缩放档位。
- 动图 WebP 与 APNG 播放的人工目检。
- 跨程序 Ctrl+V 粘贴验收。
