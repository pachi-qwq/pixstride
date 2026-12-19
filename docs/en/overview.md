[English](overview.md) | [简体中文](../zh-CN/overview.md)

<!-- doc-id: overview; revision: 13; status: active -->

# Overview

Pixstride is a native Windows image viewer written in Rust. It targets Windows 10 and 11 on x64.
The statically imported `SetProcessDpiAwarenessContext` and the Per Monitor V2 awareness it
selects require at least Windows 10 version 1703, which is therefore the load-time API minimum.
Windows 10 has not been verified on real hardware; this states an API requirement, not a
compatibility promise.
The project prioritises fast startup, responsive input during large-image decoding, and bounded
resource use.

The stack is Rust Stable (edition 2024, minimum rust 1.88), Win32 through `windows-rs` 0.62,
Direct3D 11, and a DXGI Flip Model swap chain. There is no Electron, no web view, and no cross-platform
abstraction layer.

## What the current build can do

This list describes the source tree. The new format support is not in the v0.4.1 download.

- A native Win32 UI with D3D11 hardware rendering.
- JPEG, PNG, and BMP browsing through background WIC decoding, directory navigation, CPU and GPU
  caches, and adjacent-file preloading.
- Large-image row streaming for PNG, JPEG, and TIFF above the WIC single-frame limit. A disk tile
  pyramid stores decoded regions. The viewport renders tiles from that pyramid with zoom and pan.
- GIF decoding and playback with autoplay, `Space` pause and resume, and `.` / `,` frame stepping.
- Animated WebP playback through the same bounded animation pipeline.
- APNG decoding and playback.
- Multi-page TIFF, BigTIFF, still JPEG XL, QOI, TGA and a subset of static SVG.
- Camera RAW previews and development where the installed decoder supports the camera.
- Regular-size still PNG with 16-bit samples, Display P3 and tagged PQ or HLG. HDR output requires Windows HDR.
- Static WebP, ICO, and TIFF through the bounded WIC path. AVIF, HEIC and HEIF decode through
  WIC as well, provided the system has an image codec for them; on tested builds some 12-bit
  PQ HEIC images fall back to a bounded built-in decoder when the WIC HDR10 copy fails.
- EXIF orientation correction for tiled images.
- Cursor-anchored wheel zoom, left-drag pan, and Fit / 100% view modes shared across ordinary
  images, GIF frames, and tiles.
- Borderless fullscreen via F11 and Esc.
- Two-page comic reading with edge turns.
- A Jump to Image dialog with optional Everything search integration.
- Per-monitor DPI awareness (Per Monitor V2).
- Device Lost recovery: on `DXGI_ERROR_DEVICE_REMOVED` or `DXGI_ERROR_DEVICE_RESET`, or on the
  registered device-removal event while the window is idle, the render thread releases every
  device-bound object, rebuilds device and swap chain on the same window, and re-attaches the
  visible content (see [Verification](verification.md) for what is proven).

## What the current build does not do

These gaps are known and unverified. They are not planned in this document set.

- Some PNG, JPEG, and TIFF encodings and ICC or HDR profiles are unsupported.
- Animated WebP and APNG playback has not passed a human visual inspection.
- Cross-program Ctrl+V paste has not passed human acceptance.
- Input-to-photon latency is unmeasured. The measured side of latency - cold start, warm-path
  input to `Present`, and a 30-minute stability run - is in [Performance](performance.md).
- PresentMon capture and WPA analysis are not done.
- Monitors and scaling factors other than the development machine at 168 DPI are not covered.

## Project status

The first public release is v0.2.0, published as a portable Windows x64 ZIP with a `SHA256SUMS.txt` checksum
file built by CI from the tag. The license is MIT OR Apache-2.0. The version is 0.4.1.
