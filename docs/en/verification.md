[English](verification.md) | [简体中文](../zh-CN/verification.md)

<!-- doc-id: verification; revision: 6; status: active -->

# Verification

Pixstride uses a layered verification strategy. Unit tests run in process. GPU probes need a
real D3D11 device and a release build. The PR gate script combines both into a single
unattended run.

## Default test suite

```sh
cargo test --locked
```

The default suite reports 580 passed, 0 failed, 72 ignored at the time of writing. The
ignored tests are GPU probes marked `#[ignore]` that need `cargo test --release` and a real
GPU.

## The PR verification gate

The gate script `scripts/verify_pr.ps1` runs 25 steps in sequence. Each step must see
`running 1 test` in the output. `cargo test` exits 0 when a name filter matches zero tests,
so the gate script enforces real execution. This is a guard against a false-green shape the
repository has hit before.

The 25 steps are:

| Step | Type |
|---|---|
| `cargo-fmt` | Static |
| `cargo-clippy` | Static |
| `cargo-test` | Unit tests |
| `docs-check` | Documentation |
| `docs-tests` | Documentation tooling |
| `cargo-build-release` | Build and compare the embedded icon resources with the source ICO files |
| `probe-a1-recovery` | GPU probe |
| `probe-a1-unattended-viewer` | GPU probe |
| `probe-tile-gpu-readback` | GPU probe |
| `probe-checker-background-gpu-pixels` | GPU probe |
| `probe-view-transform-gpu-pixels` | GPU probe |
| `probe-fullscreen-gpu-pixels` | GPU probe |
| `probe-fullscreen-viewer` | GPU probe |
| `probe-tile-rotation-gpu-readback` | GPU probe |
| `probe-tile-jpeg-gpu-readback` | GPU probe |
| `probe-tile-exif-gpu-readback` | GPU probe |
| `probe-webp-gpu-frames` | GPU probe |
| `probe-webp-animation-memory` | GPU probe |
| `probe-apng-animation-memory` | GPU probe |
| `probe-apng-gpu-frames` | GPU probe |
| `probe-streaming-memory` | GPU probe |
| `probe-wic-band-memory` | GPU probe |
| `probe-jump-resize` | GPU probe |
| `probe-avif-heic-wic-codec` | Codec probe |
| `probe-device-lost-rebuild` | GPU probe |

`probe-device-lost-rebuild` is the only step that carries its own environment: it sets
`PIXSTRIDE_TEST_DEVICE_LOST_AT_FRAME=1`, because without the seam there is no device-loss path to
observe. The probe refuses to run rather than passing quietly when the variable is absent.

`probe-avif-heic-wic-codec` has to survive two different machines. A developer box with the HEIF
store package takes the decoded branch, where the probe requires the decoder identity (CLSID plus a
non-empty friendly name) and the visible frame geometry `64x48` - the fixture's coded picture is
64x64 and the visible area is cropped by an ISOBMFF `clap`. GitHub's `windows-latest` runners have no
such package and take the missing-codec branch, where the failure HRESULT must be one of the three
codes the probe records (`WINCODEC_ERR_COMPONENTNOTFOUND`, `REGDB_E_CLASSNOTREG`,
`WINCODEC_ERR_COMPONENTINITIALIZEFAILURE`); a fourth code is a regression, not "this machine lacks a
codec". The table records which HRESULT WIC returned, nothing more: feeding the same
`CreateDecoderFromFilename` a file of garbage bytes named `bogus.avif` on this machine also returns
`0x88982F50`, because an unrecognisable container produces the same code - so a recorded code cannot be
read as proof about installed packages. That code table is itself covered by a default test,
`image::formats_tests::avif_heic_failure_codes_map_to_recorded_shapes`, which CI runs on every push,
so the gate step cannot rot into a no-op on runners that never decode.

## Probe pattern

Each GPU probe follows the same pattern. The test name starts with `release_` and ends with
a descriptive suffix. The test creates a real HWND or D3D11 device, runs the operation,
reads back GPU texture data, and prints structured key-value evidence to stdout. The gate
script matches specific patterns in the output to confirm the probe actually proved what it
claims.

For example, `probe-checker-background-gpu-pixels` must print:

- `exact_pixels=N` where N is at least 20000.
- `pan_invariant=[...]` with at least 5 characters of evidence.
- `zoom2_pan32_identical=true`.
- `resize_overlap_identical=true`.
- `cell_screen_px_measured=100%:32x32 150%:32x32 200%:32x32`.

If any pattern is missing, the gate fails even if the test itself exits 0.

## Memory probe evolution

`probe-wic-band-memory` (`large::stream::tests::release_wic_band_memory_probe`) changed its
judgement criterion. It used to read the child process peak working set (`PeakWorkingSet64`), a
whole-process figure that also carries test-binary overhead. On a fresh target directory its first
run read 25,169,920 while the same code read roughly 13,800,000 in later runs, so the first round
could turn the gate red without anything in the band path changing.

The criterion is now the field the product reports for the band buffers
(`owned_row_bytes`, `src/large/stream.rs:138`): `524288` at edge 1024 and `1572864` for both EXIF
orientations at edge 3072. Twelve consecutive runs on a fresh target directory pass with identical
figures. `probe-streaming-memory` in the same module has always used its own `owned_row_bytes`
readings (`4161536` and `12615680`) rather than process memory.

## Documentation checks

```sh
python -B scripts/check_docs.py
python -B -m unittest discover -s scripts/tests
```

The first command validates:

- UTF-8 without BOM, LF line endings, final newline.
- Heading structure (one H1, no skipped levels).
- Link targets exist and are not private paths.
- Document pairs match their catalog entry in `docs/document-pairs.json`.
- Shared technical literals appear in both English and Chinese versions.

The second command tests the checker itself.

## CI

Two GitHub Actions workflows run on every push and pull request:

- `docs.yml` runs `check_docs.py` and the documentation unit tests.
- `rust.yml` runs `cargo fmt`, `cargo clippy`, `cargo test`, `cargo build --release`, and
  `cargo doc`.

The full gate script (`verify_pr.ps1`) runs locally. It needs a Windows machine with a GPU.

## What is not verified

These areas have no automated or manual verification at this time:

- Device Lost recovery against a real adapter removal or driver reset. The rebuild path itself is
  covered: eleven default tests (`renderer::device_lost::tests::*` and
  `renderer::d3d11::tests::present_failure_mapping_hands_rebuild_to_the_loop_and_reports_the_rest`)
  pin the code classification, the bounded retry budget, the give-up wording and the two obligations a
  rebuild leaves behind, and the gated probe
  `renderer::d3d11::tests::release_device_lost_rebuild_gpu_readback` asserts that after an injected
  `DXGI_ERROR_DEVICE_REMOVED` the rebuilt renderer returns a frame **byte-identical** to a freshly
  created renderer on the same content. That probe also prints two device-side negative controls:
  building another flip-model chain while one is live on the HWND is rejected, and building one while
  the renderer merely holds an **extra reference** to the old chain is rejected the same way
  (`0x80070005`, measured 2026-12-19). The second reading replaces an inference from the previous
  round, which claimed a retained COM reference stops blocking creation after `ClearState`+`Flush`;
  that claim came from a surviving mutation whose diff was never kept, and measuring it came out the
  other way. Whether the loop really redraws after a rebuild - the part no test covered before - is
  checked by the window probe `renderer::d3d11::tests::release_device_lost_loop_presents_again_probe`:
  it runs the actual render thread, injects the device loss on the first `Present`, then delivers no
  further input and waits for the first successful `Present`, which can only come from the redraw the
  rebuild owes. What no test can show here is the driver actually going away: the seam only replaces
  the `Present` return code. Seeing a real removal needs the D3D11 debug layer (`d3d11SDKLayers.dll`,
  shipped by the Windows SDK "Graphics Tools" optional feature; absent on this machine) plus a binding
  for `D3D11RemoveDevice`, or a TDR forced through machine-wide driver settings. Both need an
  administrator and change system state, so they stay outside this round's boundaries.
- Input-to-photon latency. What is measured is application-side wall clock: cold start against the warm
  selection path, wheel zoom, drag pan, the reset key, and a 29.8-minute mixed run - recorded in
  [Performance](performance.md). Nothing on the display side of `Present` is observed.
- PresentMon capture and WPA analysis.
- Monitors and scaling factors other than 168 DPI.
- Human visual inspection of animated WebP and APNG playback.
- Cross-program Ctrl+V paste acceptance.
