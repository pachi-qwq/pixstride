[English](verification.md) | [简体中文](../zh-CN/verification.md)

<!-- doc-id: verification; revision: 8; status: active -->

# Verification

## Default test suite

```sh
cargo test --locked
```

Use the test summary from the commit under review. An earlier run recorded 580 passed,
0 failed, and 72 ignored. Tests marked `#[ignore]` have individual setup requirements.
The [build instructions](building.md) show how to list and run them.

## The PR verification gate

`scripts/verify_pr.ps1` runs six checks before the release probes, in this order.

| Step | What the gate checks |
|---|---|
| `cargo-fmt` | Rust formatting across the workspace |
| `cargo-clippy` | All targets, with warnings treated as errors |
| `cargo-test` | Default tests with the locked dependencies |
| `docs-check` | Public documents and their bilingual catalog |
| `docs-tests` | Tests under `scripts/tests` |
| `cargo-build-release` | Icon and version resources in the executable reported by Cargo |

Each of the next 19 steps runs a named, ignored release test. Cargo can return exit code 0 when
a filter matches nothing. The gate sums the passed counts in the successful test summaries and
requires at least one pass per probe. The line `running 1 test` cannot establish the result.
The full gate runs 25 steps. With `-SkipReleaseProbes`, a pass covers the first six only.

| Probe | Evidence |
|---|---|
| `probe-a1-recovery` | Median of 30 warm cache samples, `warm_p50_us` at most 1000 microseconds |
| `probe-a1-unattended-viewer` | Cache hits across viewer sessions in the order `false,true,false,false,false,true` |
| `probe-tile-gpu-readback` | GPU texture readback matches the expected tile pixels |
| `probe-checker-background-gpu-pixels` | Pixel count, pan and zoom checks, and overlap after resize |
| `probe-view-transform-gpu-pixels` | Readback matches the expected view transform |
| `probe-fullscreen-gpu-pixels` | Pixel readback from the fullscreen renderer |
| `probe-fullscreen-viewer` | The viewer enters and leaves fullscreen with a real window |
| `probe-tile-rotation-gpu-readback` | The shader swaps the UV axes for a 90° clockwise rotation |
| `probe-tile-jpeg-gpu-readback` | Four comparisons against full-image Windows Imaging Component (WIC) decoding. Identity, nearest-neighbor sampling, horizontal mirror, and 90° rotation must all match in every channel. |
| `probe-tile-exif-gpu-readback` | Zero pixel difference in 32 configurations spanning all eight EXIF orientations, including native axis swaps |
| `probe-webp-gpu-frames` | Exact pixels for both WebP fixtures, peak frame credits of two, and zero credits left at the end |
| `probe-webp-animation-memory` | Peak credit and queue counts of two, with all credits returned |
| `probe-apng-animation-memory` | Credit counts and peak memory for three cases, including the 524288-byte restore snapshot for `DISPOSE_OP_PREVIOUS` |
| `probe-apng-gpu-frames` | Readback matches the expected frames in three cases, including transparent pixels |
| `probe-streaming-memory` | Bytes owned by the row-streaming path for two image sizes |
| `probe-wic-band-memory` | Bytes owned by WIC band buffers across image sizes and orientations |
| `probe-jump-resize` | Ten controls fit at four window sizes. The list grows taller and the count moves down. |
| `probe-avif-heic-wic-codec` | WIC decoder identity and visible dimensions, or a recorded failure code, for both fixtures |
| `probe-device-lost-rebuild` | A new device and swap chain on the same window, with 1024 pixels identical to a fresh render after an injected failure |

The WIC probe opens the AVIF and HEIC fixtures with `CreateDecoderFromFilename`. For a successful
decode it requires the decoder's CLSID, a nonempty friendly name, and a visible frame of
`64x48`. The encoded picture is 64 by 64 pixels. The container's `clap` box specifies the crop.

Earlier runs decoded the fixtures on a developer machine with the HEIF extension and recorded codec failures on a `windows-latest` runner.
On failure, the probe accepts only `WINCODEC_ERR_COMPONENTNOTFOUND`, `REGDB_E_CLASSNOTREG`, or
`WINCODEC_ERR_COMPONENTINITIALIZEFAILURE`. Any other HRESULT fails the test.
`image::formats_tests::avif_heic_failure_codes_map_to_recorded_shapes` checks that mapping
in the default suite. A malformed file named `bogus.avif` also returned `0x88982F50` in a
recorded test. That code alone cannot identify which codec packages are installed.

## Probe pattern

Read the named step's log alongside its assertions. A GPU pixel test reads back a texture.
A memory test reports buffer sizes. A window test can measure control rectangles without
reading pixels. Where the gate requires output fields, a successful exit with missing evidence fails.

For example, `probe-checker-background-gpu-pixels` must report all of the following.

- `exact_pixels=N` with N at least 20000.
- `pan_invariant=[...]` with at least five characters inside the brackets.
- `zoom2_pan32_identical=true` and `resize_overlap_identical=true`.
- `cell_screen_px_measured=100%:32x32 150%:32x32 200%:32x32`. These percentages are viewer zoom levels.

## Memory probe evolution

`large::stream::tests::release_wic_band_memory_probe` measures `owned_row_bytes`, the bytes the
product owns for its band buffers. At an edge of 1024 pixels the expected value is `524288`.
At 3072 pixels both tested EXIF orientations require `1572864` bytes for a full frame of
37,748,736 bytes. Twelve consecutive runs starting with a fresh target directory recorded those same buffer sizes.

The older check used `PeakWorkingSet64` for the whole child process. One first run recorded
25,169,920 bytes, compared with about 13,800,000 on later runs of the same code. The probe
still reports peak working set, but the gate applies its memory limits to the buffers.
The separate row-streaming probe checks `owned_row_bytes` values of `4161536` and `12615680`.

## Documentation checks

```sh
python -B scripts/check_docs.py
python -B -m unittest discover -s scripts/tests
```

The checker requires UTF-8 without a BOM, LF line endings, a final newline, one H1, and no
skipped heading levels. It checks local link targets, flags private paths, and checks each
language pair's metadata and shared literals against `docs/document-pairs.json`. The second
command runs the documentation tooling tests.

## CI

On each push and pull request, `docs.yml` runs the two documentation commands above.
`rust.yml` checks formatting, runs Clippy and the default tests, builds the release executable
with `scripts/verify_icons.ps1 -Build`, and runs `cargo doc --no-deps --locked`. The full
local gate additionally runs the 19 release probes.

Both Windows package workflows test and build for `x86_64-pc-windows-msvc` with a static C
runtime. Each extracts its ZIP and checks for exactly four files,
`pixstride.exe`,
`LICENSE-APACHE`, `LICENSE-MIT`, and `THIRD-PARTY-NOTICES.txt`. Each passes the extracted
executable to `scripts/verify_icons.ps1 -Executable` and writes a SHA-256 checksum for the ZIP.
`windows-package.yml` writes `SHA256SUMS` and compares each extracted file with its input by hash.
`release.yml` checks the tag against the Cargo and manifest versions and creates a draft
release with `SHA256SUMS.txt`. The verifier compares the embedded PNG frames with the source
icons and checks the file and product versions against the Cargo package version. It does not
inspect how the Windows shell displays the icons.

## What is not verified

**Physical device loss.** The gate sets `PIXSTRIDE_TEST_DEVICE_LOST_AT_FRAME=1` for
`renderer::d3d11::tests::release_device_lost_rebuild_gpu_readback`. The probe requires this
setting. It substitutes `DXGI_ERROR_DEVICE_REMOVED` for the first `Present` result.
A second flip-model swap chain on the same window failed with `0x80070005` on 2026-12-19,
both with the original chain active and with an extra COM reference retained after
`ClearState` and `Flush`. Releasing the old chain allowed creation of the replacement.

Default tests in `renderer::device_lost::tests` cover error classification, the retry budget,
the message on exhaustion, and the need to redraw and fetch a new snapshot.
`renderer::d3d11::tests::present_failure_mapping_hands_rebuild_to_the_loop_and_reports_the_rest`
checks which failures reach the recovery loop. The separate window probe
`renderer::d3d11::tests::release_device_lost_loop_presents_again_probe` waits for the render
thread to present again after the injected error, without further input. Other opt-in tests
remove a process-local WARP software device. Physical adapter removal and a system driver
reset remain unverified.

**Display and desktop behavior.** The [performance measurements](performance.md) cover
application-side time for cold start and warm image selection, wheel zoom, drag, reset, and
a 29.8-minute mixed run. These timings end inside the viewer. Input-to-photon
latency, PresentMon capture, and Windows Performance Analyzer (WPA) analysis remain unverified.
Physical monitor coverage is limited to 168 DPI. Human inspection of animated WebP and APNG
playback and cross-application Ctrl+V paste acceptance also remain open.
