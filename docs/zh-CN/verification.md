[English](../en/verification.md) | [简体中文](verification.md)

<!-- doc-id: verification; revision: 3; status: active -->

# 验证

Pixstride 用分层验证策略。单元测试在进程内跑。GPU 探针需要真实 D3D11 设备和 release
构建。PR 门禁脚本把两者合成一次无人值守运行。

## 默认测试套件

```sh
cargo test --locked
```

默认套件写作时报告 492 passed、0 failed、67 ignored。被忽略的用例是标了 `#[ignore]`
的 GPU 探针，需要 `cargo test --release` 和真实 GPU。

## PR 门禁

门禁脚本 `scripts/verify_pr.ps1` 按顺序跑 23 步。每步必须在输出中看到
`running 1 test`。`cargo test` 在名字过滤器匹配零用例时仍退出 0，所以门禁脚本强制
真正执行。这是对本仓库踩过的假绿形状的防护。

23 步：

| 步骤 | 类型 |
|---|---|
| `cargo-fmt` | 静态 |
| `cargo-clippy` | 静态 |
| `cargo-test` | 单元测试 |
| `docs-check` | 文档 |
| `docs-tests` | 文档工具 |
| `cargo-build-release` | 构建 |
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

- 真实拔卡或驱动重置下的设备丢失（Device Lost）恢复。重建通路本身是有证据的：9 条默认用例
  （`renderer::device_lost::tests::*` 与
  `renderer::d3d11::tests::present_failure_mapping_hands_rebuild_to_the_loop_and_reports_the_rest`）
  钉住错误码归类、有界重试预算和超限文案；`#[ignore]` 探针
  `renderer::d3d11::tests::release_device_lost_rebuild_gpu_readback` 断言注入一次
  `DXGI_ERROR_DEVICE_REMOVED` 之后，重建出的渲染线程交回的那一帧与"同内容新建的渲染器"**逐字节相等**。
  没有任何测试能在这里替代"驱动真的没了"：测试缝改的是 `Present` 的返回码，而本机的调试层
  `D3D11RemoveDevice` 用不了（`d3d11SDKLayers.dll` 不存在）。
- Input-to-Photon 延迟（已经量到的那部分——冷启动与暖态选择路径的对照、以及 29.8 分钟混跑——
  记在[性能](performance.md)）。
- PresentMon 实抓与 WPA 分析。
- 除 168 DPI 之外的显示器与缩放档位。
- 动图 WebP 与 APNG 播放的人工目检。
- 跨程序 Ctrl+V 粘贴验收。
