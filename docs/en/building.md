[English](building.md) | [简体中文](../zh-CN/building.md)

<!-- doc-id: building; revision: 9; status: active -->

# Building and testing

## Prerequisites

Use Windows 10 or 11 on x64 with the MSVC linker and the Windows 10 or 11 SDK.
Install stable Rust 1.88 or later with `rustup toolchain install stable`. Select the
`x86_64-pc-windows-msvc` target. For the full pull request (PR) check, install the Rust
components `rustfmt` and `clippy`, PowerShell 7, and Python 3.11 or later.

The build needs two SDK tools. `fxc.exe` compiles the shaders. If the build cannot find it,
set `PIXSTRIDE_FXC` to the executable's path. The MSVC build uses `rc.exe` to compile the icons and
version information. It looks for `rc.exe` beside `fxc.exe` first, then searches the SDK.

## Build

Run this command from the repository root.

```sh
cargo build --release --locked
```

With the default target directory and no explicit target triple, the executable is
`target/release/pixstride.exe`. The build embeds the application manifest, the ICO files
from `assets/icons/`, and a Windows version resource (`RT_VERSION`). The PR gate reads
`FileVersion` and `ProductVersion` from the executable and checks both against the package
version in `Cargo.toml`.

The PR gate and ZIP checks require the Windows GUI subsystem (`Subsystem = 2`) so opening an
image from File Explorer does not start a console. Redirect the viewer's stdout and stderr to
files to capture diagnostics. Test executables keep the console so probes can use `--nocapture`.

The first icon group (101) is the application icon. Groups 102 through
109 are the generic image, JPEG, PNG, GIF, WebP, BMP, TIFF, and APNG icons, respectively.

Use the checked-in ICO files for a normal build. If you change the artwork, regenerate them with
`python -B scripts/generate_icons.py` using ImageMagick 7 with RSVG support. Each file contains
11 square PNG frames with sides of 16, 20, 24, 28, 32, 40, 48, 56, 64, 128, and 256 pixels.

To reproduce the Windows package build, run the following in a PowerShell session. The workflows
select the x64 target explicitly and link the C runtime statically.

```powershell
$env:RUSTFLAGS = '-C target-feature=+crt-static'
cargo +stable test --release --locked --target x86_64-pc-windows-msvc
cargo +stable build --release --locked --target x86_64-pc-windows-msvc
```

The default output for this build is `target/x86_64-pc-windows-msvc/release/pixstride.exe`.
To check the icons and version information in an existing executable, pass its path to the
verifier. For a ZIP, extract the executable first and pass the path to that copy.

```powershell
pwsh -File scripts/verify_icons.ps1 -Executable target/x86_64-pc-windows-msvc/release/pixstride.exe
```

The verifier reads the executable's resources without starting the viewer. It checks the order
of the application icon, the nine group IDs, and all 99 frames against the source ICO files.
See [what the package workflows check](verification.md#ci) for the ZIP contents and checksums.

## Run the default test suite

```sh
cargo test --locked
```

This runs the default unit and in-process integration tests. List the opt-in cases with
`cargo test --locked -- --list --ignored`. Check the named test's requirements before running
it. Some need a D3D11 device, a particular codec, or a local sample. For an ignored release
probe, use its full test name in place of the placeholder.

```sh
cargo test --release --locked <full-test-name> -- --exact --ignored --nocapture
```

Check the test summary for a pass. Cargo can exit successfully when a name matches zero tests.

## Run the PR verification gate

Use a Windows machine that can run the D3D11 and window tests. To choose where the gate writes
its test data and logs, set `PIXSTRIDE_TEST_ROOT` or pass `-TestRoot`. The path must be outside
the repository and have no reparse points in its ancestry. The default is
`..\..\logs\pixstride-verify` relative to the repository root.

```powershell
pwsh -File scripts/verify_pr.ps1
```

A full run has 25 steps, including 19 named release probes. Open `verify-report.json` in the
run directory for the commit, step results, and log paths. When investigating a failure, look
for both a passing test summary and the evidence required for that probe. A line such as
`running 1 test` only reports the start. See the [probe requirements](verification.md#the-pr-verification-gate).

## Documentation checks

```sh
python -B scripts/check_docs.py
python -B -m unittest discover -s scripts/tests
```

Run the first command after editing prose. It checks file encoding, Markdown structure, local
links, and the bilingual catalog. Run both commands after changing documentation tools.
