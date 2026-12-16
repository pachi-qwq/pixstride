[English](CHANGELOG.md) | [简体中文](CHANGELOG.zh-CN.md)

<!-- doc-id: changelog; revision: 1; status: active -->

# Changelog

## 0.1.0

Initial documented baseline. The project is not publicly released.

### Merged capabilities

- Native Win32 UI with D3D11 hardware rendering.
- JPEG, PNG, BMP browsing through WIC decoding with CPU and GPU caches.
- Large-image row streaming for PNG, JPEG, and TIFF with disk tile pyramid.
- Progressive preview during large-image cache construction.
- GIF, animated WebP, and APNG playback with bounded credit system.
- Static WebP, ICO, and TIFF through the WIC path.
- EXIF orientation correction for tiled images.
- Cursor-anchored zoom, drag pan, Fit and 100% view modes.
- Borderless fullscreen (F11 and Esc).
- Two-page comic reading with edge turns.
- Jump to Image dialog with Everything search integration.
- Per-monitor DPI awareness (Per Monitor V2).
- 23-step PR verification gate with 17 named GPU probes.

### Known gaps

- Device Lost recovery has no rebuild path.
- AVIF, HEIC, and HEIF do not decode.
- Some PNG, JPEG, and TIFF encodings and ICC or HDR profiles are unsupported.
- Cold-start latency, input-to-photon latency, and long-duration stability are unmeasured.
- Animated WebP and APNG playback has not passed human visual inspection.

License: MIT OR Apache-2.0.
