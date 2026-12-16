[English](CHANGELOG.md) | [简体中文](CHANGELOG.zh-CN.md)

<!-- doc-id: changelog; revision: 2; status: active -->

# Changelog

## 0.2.0 - 2026-12-17

First public release. The project had no tag and no download page before this, so these notes describe what
the shipped build does rather than what changed since a previous release. The Windows x64 portable ZIP is
built by CI from this tag; check it against `SHA256SUMS.txt` before the first run.

### What it does

- Native Win32 window rendered with Direct3D 11 and a DXGI flip-model swap chain. One executable, no
  installer, no runtime redistributable.
- JPEG, PNG and BMP decode through Windows Imaging Component into separate CPU and GPU caches, with adjacent
  preloading and a GPU-cache-hit path that presents without touching a decoder.
- Images larger than the single-frame limit take a separate path: row-band streaming, a disk tile pyramid
  (`PXSTILE1`, tile edges 512, 1024 or 2048), viewport tile rendering, and a coarse overview that grows
  downward while the pyramid is built. On a 48000x32000 PNG with an empty cache the first readable frame
  arrives at about 0.71 s and tiles take over at about 10.7 s.
- Wheel zoom and drag pan both respond during that build, and a zoom set during the build survives tile
  takeover.
- Animated GIF, animated WebP and APNG play through one bounded credit system: at most two frames in flight
  across both containers combined. Disposal and blending are handled per container because the two formats
  disagree about both.
- Static WebP, ICO and TIFF decode through the WIC path. ICO takes the largest frame, multi-page TIFF takes
  page 0, and a missing codec returns a message carrying the HRESULT instead of failing.
- EXIF orientation 1 through 8 applies on both the tiled and the band path.
- Cursor-anchored zoom, drag pan, Fit and 100% modes, two-page comic spread with edge turns, borderless
  fullscreen on F11 and Esc, drag-and-drop open including a folder opening its first image, and a title bar
  that carries file name, dimensions, zoom, index and state.
- Jump to Image dialog resizes, maximises, and remembers its size in DIPs under `jump_window`. With
  Everything running, the same dialog searches the whole disk.
- Settings window of five pages taking effect immediately, each with a restore-defaults action behind a
  confirmation, and overlay text drawn without subpixel colour fringing.
- Per-monitor DPI awareness v2, with relayout on `WM_DPICHANGED`.

### Fixed in this release

- Two tests could be handed the same fixture directory when they started inside the same 100 ns clock tick,
  which deleted each other's data and turned the suite intermittently red. Fixture names now carry a
  sequence and directories are created exclusively.
- A cache directory still in the Windows delete-pending state reported access denied, so the code treated a
  cleared cache as an unusable one. It now checks whether the path can still be opened as a cache directory
  and waits at most 300 ms before returning an error.
- The band-memory gate step judged a whole-process peak working set, which reads high on the first run after
  a cold build no matter what the band path allocates. It now judges the bytes the product reports for its
  own band buffers.
- The Jump to Image dialog was built from a non-resizable modal frame and landed 435 px wide at 175%
  scaling. It now shares one anchor model between the template and runtime, with a minimum client area of
  352x300 DIP.

### Verification

The default suite is 492 passed, 0 failed, 67 ignored. The PR gate runs 23 steps, of which 17 are named GPU
probes, and each of those must report `running 1 test` so a mistyped test name cannot pass as a green step.

### Known limits

- Device Lost has no rebuild path: after a removed or reset adapter the viewer does not recreate its D3D11
  resources.
- AVIF, HEIC and HEIF are not decoded. Some PNG, JPEG and TIFF encodings, and ICC or HDR profiles, are not
  covered.
- A tiled super-large JPEG with EXIF orientation 2 to 8 is refused before allocation, with a message naming a
  workaround.
- Only `.apng` animates. An `acTL` chunk inside a `.png` shows the static default image, which the format
  allows, and the large-image path rejects animated PNG outright.
- Measured on one machine only: 4K panel at 168 DPI (175% scaling), RTX 4080 SUPER, Windows 11 build 26300.
  Other displays, scaling modes and GPUs are untested.

### Not measured

There is no cold-start versus warm-start comparison, no input-to-photon figure, no long-duration stability
run, and no PresentMon capture with WPA analysis. Viewport tail latency is not attributed. Animated WebP and
APNG playback, and pasting into other applications with Ctrl+V, have automated probes but no human
acceptance yet.

## 0.1.0 (unreleased)

Internal baseline before the first tag. No build of it was ever published, so it carries no notes of its own:
everything it contained is described under 0.2.0.

License: MIT OR Apache-2.0.
