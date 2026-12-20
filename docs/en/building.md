[English](building.md) | [简体中文](../zh-CN/building.md)

<!-- doc-id: building; revision: 6; status: active -->

# Building and testing

## Prerequisites

- Windows 10 or 11, x64.
- Rust Stable 1.88 or later. Install with `rustup toolchain install stable`.
- The `x86_64-pc-windows-msvc` target.
- Windows 10 or 11 SDK with the shader compiler (`fxc.exe`) and resource compiler (`rc.exe`).
  The MSVC build looks for `rc.exe` beside `fxc.exe` first, then in the SDK.
- PowerShell 7 for the verification gate and Python 3.11 or later for documentation checks.

## Build

```sh
cargo build --release --locked
```

The binary lands in `target/release/pixstride.exe` by default. The build embeds the Windows icons
from `assets/icons/`. The application icon is the first group (101). Groups 102–109 are the
generic image, JPEG, PNG, GIF, WebP, BMP, TIFF and APNG icons, in that order.

Each ICO contains square frames at 16, 20, 24, 28, 32, 40, 48, 56, 64, 128 and 256 pixels.
The build uses the checked-in files. Only artwork changes require regeneration with
`python -B scripts/generate_icons.py` and ImageMagick 7 with RSVG support.

The PR gate and the Windows package workflows check the embedded groups and their frames against
the source ICO files. The portable ZIP carries the icons inside `pixstride.exe`.

## Run the default test suite

```sh
cargo test --locked
```

The default suite runs unit and in-process integration tests. Some tests need a D3D11 device,
an optional system codec or a specific sample. List them with `cargo test --locked -- --list --ignored`,
run them individually by name and check that at least one test passed.

## Run the PR verification gate

The gate script `scripts/verify_pr.ps1` runs 25 steps: static checks, unit tests, documentation
checks, release build, and 19 named probes (18 GPU probes plus one WIC codec probe). Each probe
step requires at least one test to execute. `cargo test` exits 0 even when a name filter matches
zero tests, so the gate script checks the `running 1 test` line itself.

```powershell
pwsh -File scripts/verify_pr.ps1
```

The probe steps need a test fixture directory outside the repository. Set `PIXSTRIDE_TEST_ROOT`
or let the script create one under `..\..\logs\pixstride-verify` relative to the repo.

The 19 named probes are:

| Step name | What it proves |
|---|---|
| `probe-a1-recovery` | Tile cache warm path under 1000 us p50 |
| `probe-a1-unattended-viewer` | Cache hit sequence across viewer sessions |
| `probe-tile-gpu-readback` | Tile pixels reach the GPU texture |
| `probe-checker-background-gpu-pixels` | Checker background pixel count, pan and zoom invariance, resize anchor |
| `probe-view-transform-gpu-pixels` | ViewTransform output matches GPU readback |
| `probe-fullscreen-gpu-pixels` | Fullscreen render produces correct pixels |
| `probe-fullscreen-viewer` | Fullscreen viewer window lifecycle |
| `probe-tile-rotation-gpu-readback` | 90-degree tile rotation swaps UV in shader |
| `probe-tile-jpeg-gpu-readback` | Large JPEG tiles match across four quality levels |
| `probe-tile-exif-gpu-readback` | All 8 EXIF orientations produce correct tiles, 32 configurations |
| `probe-webp-gpu-frames` | WebP animation frames reach the GPU with correct pixels |
| `probe-webp-animation-memory` | WebP animation credit and queue bounds |
| `probe-apng-animation-memory` | APNG animation credit bounds and DISPOSE_OP_PREVIOUS snapshot cost |
| `probe-apng-gpu-frames` | APNG frames reach the GPU with correct pixels and alpha |
| `probe-streaming-memory` | Row-streaming memory uses `owned_row_bytes`, not process working set |
| `probe-wic-band-memory` | WIC band path stays below half the full frame size |
| `probe-jump-resize` | Jump dialog controls stay inside the client area across four resize steps |
| `probe-avif-heic-wic-codec` | Which WIC component decodes AVIF/HEIC and whether it reports the visible geometry; with no codec installed only the three recorded failure codes are accepted |
| `probe-device-lost-rebuild` | After one injected device loss the rebuilt frame is byte-identical to a freshly created renderer on the same content |

## Documentation checks

```sh
python -B scripts/check_docs.py
python -B -m unittest discover -s scripts/tests
```

The first command validates UTF-8 without BOM, LF line endings, final newlines, heading
structure, link targets, and the document-pairs catalog. The second tests the checker itself.
