[English](README.md) | [简体中文](README.zh-CN.md)

<!-- doc-id: readme; revision: 38; status: active -->

# Pixstride

<img src="assets/pixstride.svg" alt="Pixstride application icon" width="48">

Pixstride is a portable image viewer for Windows 10 and 11 on x64. Open a photo to browse its
folder, zoom in on a large scan, or read a ZIP or CBZ comic two pages at a time.

The system APIs require Windows 10 version 1703 or later. We tested Pixstride on Windows 11
but haven't verified it on a Windows 10 PC.

## Open your first image

1. Download `pixstride-windows-x64.zip` and `SHA256SUMS.txt` from the same
   [GitHub release](https://github.com/pachi-qwq/pixstride/releases).
2. Open PowerShell in the download folder and run
   `(Get-FileHash .\pixstride-windows-x64.zip -Algorithm SHA256).Hash`.
   Continue only if the result matches the hash in `SHA256SUMS.txt`. Ignore letter case.
3. Extract the ZIP. Double-click `pixstride.exe` in the extracted folder.
4. Press `Ctrl+O` to open an image or archive. You can also drop a file onto the window.

## What it does

| Task | Default controls |
| --- | --- |
| Browse the current folder | Press the left arrow for the previous image or the right arrow for the next. |
| Find a file | Choose **Browse** > **Jump to Image…**. Everything search is optional. |
| Inspect detail | Scroll to zoom around the pointer. Drag with the left mouse button to pan. |
| Change the view | Press `F` to fit the image to the window or `1` to view it at 100%. |
| Switch to fullscreen | Press `F11` to enter borderless fullscreen and `Esc` to leave. |
| Control an animation | GIF, animated WebP, and APNG play automatically. Press `Space` to pause or resume. Use `.` for the next frame and `,` for the previous one. |
| Read a comic | Choose a direction under **Reading**. Press `D` to toggle double-page view. Keep scrolling at the top or bottom to turn the page. Hold `Ctrl` while scrolling to zoom. |

To make Pixstride the default viewer, choose **Settings** > **Windows default apps…** from the
menu bar. This registers Pixstride and its icons for your account and opens Windows Settings.
You can also open the Pixstride settings window, select the **Default apps** tab, and click
**Open Windows Default apps…**. Registration alone leaves your defaults unchanged. In Windows
Settings, choose Pixstride for each extension you want to change. Repeat these steps
if you upgrade or move `pixstride.exe`.

If the graphics device is lost, Pixstride can restore the current image in the same window.
Tests cover recovery from injected failures. Physical adapter removal and driver resets
remain untested. See the [recovery tests](docs/en/verification.md).

### Image formats

Pixstride opens JPEG, PNG, BMP, static WebP, ICO, CUR, multi-page TIFF, BigTIFF, still JPEG XL,
QOI, TGA, and a subset of static SVG. As you browse, Pixstride decodes nearby images in the
background and caches images in system and GPU memory.

- **Large images.** Zoom and pan across the preview while Pixstride builds a disk cache for
  supported PNG, JPEG, and TIFF files. Pixstride reads rows in batches and stores tiles at
  several resolutions in decode order. It applies JPEG and TIFF orientation when drawing. The
  [large image tests](docs/en/large-images.md) include a 48,000 × 32,000 PNG.
- **Camera RAW.** If Pixstride finds a readable embedded JPEG, it shows that preview first.
  Full development requires Microsoft Raw Image Extension to be installed and to support your
  camera model. If development fails, the preview stays visible. Without a readable
  embedded preview, the image appears only after successful RAW development.
- **AVIF, HEIC, and HEIF.** You need a compatible Windows Imaging Component (WIC) codec.
  On tested builds, if WIC fails to copy HDR10 pixels, a built-in decoder can handle some
  12-bit PQ HEIC files within its size and format limits.
- **Colour and HDR.** Regular-size still PNGs support 16-bit samples, Display P3, and tagged
  PQ or HLG. For HDR output, turn on HDR in Windows.

## What it does not do yet

If a file fails to open or its colours look wrong, check the [format limits](docs/en/formats.md).
Some PNG, JPEG, and TIFF encodings and some ICC or HDR profiles are unsupported.

For ordinary images, Pixstride caps each side at 16,384 pixels and the decoded pixel buffer
at 256 MiB by default. Both the built-in static WebP decoder and the WIC path for ICO and
classic TIFF use this budget.

The tests cover cold startup, input latency with warm caches, and a 29.8-minute stability
run. The timing ends when the app finishes submitting a frame. Screen response time remains
unmeasured. See the [performance report](docs/en/performance.md).

## Status

This source tree is version 1.0.1. The first public release was v0.2.0.
Pixstride is licensed under `MIT OR Apache-2.0`.

Pixstride requires Rust Stable 1.88 or later (edition 2024) to build. The native Win32 interface
uses `windows-rs` 0.62 without Electron, a web view, or a cross-platform UI layer. Pixstride
renders images with Direct3D 11 (D3D11) and a DXGI flip model swap chain.

Pixstride statically imports `SetProcessDpiAwarenessContext` to enable Per Monitor V2 so the
interface follows each display's scale. This sets the minimum Windows 10 version.

## Documentation

- [Viewer controls](docs/en/viewer.md) and [animation playback](docs/en/animation.md)
- [Supported formats](docs/en/formats.md) and [large images](docs/en/large-images.md)
- [Project overview](docs/en/overview.md) and [architecture](docs/en/architecture.md)
- [Build and test Pixstride](docs/en/building.md)
- [Verification](docs/en/verification.md) and [performance measurements](docs/en/performance.md)
- [Contributing](CONTRIBUTING.md) and [changelog](CHANGELOG.md)

## Documentation tooling

Run both checks from the repository root with Python 3.11 or later. They use only the standard library.

```sh
python -B scripts/check_docs.py
python -B -m unittest discover -s scripts/tests
```
