[English](../en/building.md) | [简体中文](building.md)

<!-- doc-id: building; revision: 9; status: active -->

# 构建与测试

## 前置条件

在 x64 版 Windows 10 或 11 上构建。安装 MSVC 链接器和 Windows 10 或 11 SDK。
用 `rustup toolchain install stable` 安装 Rust 稳定版，最低版本为 1.88，目标选择
`x86_64-pc-windows-msvc`。要运行完整的拉取请求（PR）检查，还需要 Rust 的
`rustfmt` 和 `clippy` 组件、PowerShell 7，以及 Python 3.11 或更高版本。

构建需要两个 SDK 工具。着色器由 `fxc.exe` 编译。如果找不到它，把 `PIXSTRIDE_FXC`
设为该程序的路径。MSVC 构建用 `rc.exe` 编译图标和版本信息。构建脚本先在
`fxc.exe` 所在目录查找 `rc.exe`，再查 SDK 目录。

## 构建

在仓库根目录运行以下命令。

```sh
cargo build --release --locked
```

使用默认输出目录且未显式指定目标平台时，产物为 `target/release/pixstride.exe`。
构建时会把应用清单、`assets/icons/` 下的 ICO 和 Windows 版本资源（`RT_VERSION`）嵌入程序。
PR 门禁会从生成的程序中读取文件版本（`FileVersion`）和产品版本（`ProductVersion`），
检查两者是否都与 `Cargo.toml` 中的包版本一致。

PR 门禁和 ZIP 验证都会检查程序是否使用 Windows GUI 子系统（`Subsystem = 2`），
这样从文件资源管理器打开图片时就不会弹出控制台窗口。要记录查看器的诊断信息，
请将 stdout 和 stderr 重定向到文件。测试程序保留控制台，探针仍可用 `--nocapture` 输出结果。

程序图标排在首位，资源号为 101。102 至 109 依次对应通用图片、JPEG、PNG、GIF、WebP、BMP、TIFF 和 APNG。

平时构建直接使用仓库内的 ICO。改过图稿后，才需要安装支持 RSVG 的 ImageMagick 7，
并运行 `python -B scripts/generate_icons.py`。每个 ICO 含 11 帧正方形 PNG，
边长分别为 16、20、24、28、32、40、48、56、64、128 和 256 像素。

要按 Windows 打包流程构建，在同一个 PowerShell 会话里运行以下命令。打包时显式指定
x64 目标，并静态链接 C 运行库。

```powershell
$env:RUSTFLAGS = '-C target-feature=+crt-static'
cargo +stable test --release --locked --target x86_64-pc-windows-msvc
cargo +stable build --release --locked --target x86_64-pc-windows-msvc
```

这次构建的默认产物为 `target/x86_64-pc-windows-msvc/release/pixstride.exe`。
要检查已有程序的图标和版本信息，把程序路径传给检查脚本。检查 ZIP 时，传入解包后的程序路径。

```powershell
pwsh -File scripts/verify_icons.ps1 -Executable target/x86_64-pc-windows-msvc/release/pixstride.exe
```

脚本直接读取程序资源，无需启动查看器。它检查程序图标是否排在首位、九个图标组的编号是否正确，
并将全部 99 帧与源 ICO 逐帧比对。ZIP 的文件清单和校验方式见 [CI](verification.md#ci)。

## 跑默认测试套件

```sh
cargo test --locked
```

这条命令运行默认的单元测试和进程内集成测试。用 `cargo test --locked -- --list --ignored`
列出需要单独运行的用例。先看用例的运行条件。有的需要 D3D11 设备，有的需要特定解码器或本地样本。
运行默认跳过的 release 探针时，用完整测试名替换下面的占位符。

```sh
cargo test --release --locked <full-test-name> -- --exact --ignored --nocapture
```

查看测试摘要，确认至少有一个用例通过。即使名称一个也没匹配到，Cargo 仍可能正常退出。

## 跑 PR 门禁

选择能运行 D3D11 和窗口测试的 Windows 机器。用 `PIXSTRIDE_TEST_ROOT` 或 `-TestRoot`
指定测试数据和日志的存放目录。目录必须在仓库外，自身和各级父目录都不能是重解析点。
默认位置相对于仓库根目录为 `..\..\logs\pixstride-verify`。

```powershell
pwsh -File scripts/verify_pr.ps1
```

完整检查共 25 步，其中 19 步是按名称运行的 release 探针。运行目录里的 `verify-report.json`
列出提交号、各步结果和日志路径。排查失败时，既要看通过数，也要看该探针要求的输出。
`running 1 test` 只表示测试已经开始。各项判据见 [PR 门禁](verification.md#pr-门禁)。

## 文档检查

```sh
python -B scripts/check_docs.py
python -B -m unittest discover -s scripts/tests
```

改过正文后运行第一条命令，检查编码、Markdown 结构、本地链接和双语文档目录。
改过文档工具后，两条命令都要运行。
