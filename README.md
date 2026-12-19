[English](README.md) | [简体中文](README.zh-CN.md)

<!-- doc-id: readme; revision: 34; status: active -->

# Pixstride

A native Windows image viewer written in Rust. Targets Windows 10 and 11 on x64. The statically
imported `SetProcessDpiAwarenessContext` and the Per Monitor V2 awareness it selects require at
least Windows 10 version 1703, which is therefore the load-time API minimum. Windows 10 has not
been verified on real hardware; this states an API requirement, not a compatibility promise. The stack is
Rust Stable (edition 2024, minimum 1.88), Win32 through `windows-rs` 0.62, Direct3D 11, and a
DXGI Flip Model swap chain. No Electron, no web view, no cross-platform layer.

## What it does

This list describes the source tree. The new format support is not in the v0.4.1 download.

- Native Win32 UI with D3D11 hardware rendering.
- JPEG, PNG, BMP browsing through background WIC decoding, directory navigation, CPU and GPU
  caches, and adjacent-file preloading.
- Large-image row streaming for PNG, JPEG, and TIFF. A disk tile pyramid stores decoded
  regions. The viewport renders tiles with zoom and pan.
- GIF, animated WebP, and APNG playback with autoplay, `Space` pause and resume, and `.` / `,`
  frame stepping.
- Multi-page TIFF, BigTIFF, still JPEG XL, QOI, TGA and a subset of static SVG.
- Camera RAW previews and development where the installed decoder supports the camera.
- Regular-size still PNG with 16-bit samples, Display P3 and tagged PQ or HLG. HDR output requires Windows HDR.
- Static WebP, ICO, and TIFF through the bounded WIC path. AVIF, HEIC and HEIF also decode
  through WIC, using the image codec installed on the system; on tested builds some 12-bit
  PQ HEIC images fall back to a bounded built-in decoder when the WIC HDR10 copy fails.
- EXIF orientation correction for tiled images.
- Recovery from a lost device: when `Present` reports the adapter was removed or reset, or when
  the render thread's registered device-removal event fires while the window is idle, the render
  thread releases its D3D11 objects, rebuilds device and swap chain on the same window, and brings
  back the current picture and, for a large image, re-issues the tile build.
- Cursor-anchored wheel zoom, left-drag pan, Fit and 100% view modes.
- Borderless fullscreen (F11 and Esc).
- Two-page comic reading with edge turns.
- Jump to Image dialog with optional Everything search.
- Per-monitor DPI awareness (Per Monitor V2).

## What it does not do yet

- Device Lost recovery has not been exercised against a real adapter removal or a driver reset
  (TDR); it is verified through an injected failure with GPU readback.
- Some PNG, JPEG, and TIFF encodings and ICC or HDR profiles are unsupported.
- Cold start, warm-path input-to-Present and a 30-minute stability run are measured
  ([Performance](docs/en/performance.md)); input-to-photon is not — that needs PresentMon/ETW or
  external capture, which this machine does not have.

## Status

First public release: v0.2.0, a portable Windows x64 ZIP with a `SHA256SUMS.txt` checksum. Version 0.4.1.
License: MIT OR Apache-2.0.

## Documentation

- [Overview](docs/en/overview.md)
- [Architecture](docs/en/architecture.md)
- [Building and testing](docs/en/building.md)
- [Supported formats](docs/en/formats.md)
- [Large images](docs/en/large-images.md)
- [Viewer UI](docs/en/viewer.md)
- [Animation](docs/en/animation.md)
- [Verification](docs/en/verification.md)
- [Performance](docs/en/performance.md)
- [Contributing](CONTRIBUTING.md)
- [Changelog](CHANGELOG.md)

## Documentation tooling

Python 3.11 or later with the standard library:

```sh
python -B scripts/check_docs.py
python -B -m unittest discover -s scripts/tests
```
