[English](overview.md) | [简体中文](../zh-CN/overview.md)

<!-- doc-id: overview; revision: 16; status: active -->

# Overview

Pixstride is a native image viewer for Windows 10 and 11 on x64. Start with the
[viewer controls](viewer.md) for shortcuts or [supported formats](formats.md) to check
whether a file needs a Windows codec.

## What the current build can do

| What you want to do | Where to look |
|---|---|
| Browse a folder or find a file | [Jump to Image](viewer.md#jump-to-image) lists the current folder. With Everything running, you can also search its index for images and archives outside the current folder. |
| Inspect a detail | See [View modes](viewer.md#view-modes) for **Fit to Window** and **Actual Pixels 1:1** (100%). With the default controls, scroll to zoom around the pointer in ordinary browsing. In comic reading mode, hold `Ctrl` while scrolling to zoom. Drag with the left button to pan, even on animation frames and tiles. |
| Read a comic | [Two-page reading](viewer.md#two-page-reading) explains how to turn pages at the edges of a ZIP or CBZ spread. Press `F11` for borderless fullscreen and `Esc` to leave it. |
| Check an extension or codec | Check [format support](formats.md) for multi-page TIFF, BigTIFF, still JPEG XL, QOI, TGA and the supported subset of static SVG. |
| Check why a RAW preview stays on screen | Full development requires Microsoft Raw Image Extension and a supported camera model. If development fails, Pixstride keeps the embedded JPEG visible when available. See [Camera RAW](formats.md#camera-raw). |
| View wide-gamut or HDR photos | See [Colour and display](formats.md#colour-and-display) for regular-size 16-bit still PNGs, Display P3, tagged PQ and HLG, gain maps and HEIF limits. HDR output requires Windows HDR and an scRGB-capable swap chain. |
| Zoom into a large scan | See [Large images](large-images.md) for row decoding, disk caching and EXIF orientation for tiled images. |
| Inspect a moving image frame by frame | GIF, animated WebP and APNG [play automatically](animation.md). Press `Space` to pause or resume, `.` to step forward or `,` to step back. |
| Update file icons after moving Pixstride | See [Windows icons](viewer.md#windows-icons) for registration and default apps. At 175% scaling (168 DPI), the main window and dialogs use 28 × 28 and 56 × 56 icons. |

For a local build, follow [Building and testing](building.md). To trace a file from disk to the
screen, see the [architecture](architecture.md). The background loader preloads nearby files
in the direction you browse. The CPU cache holds decoded pixels and the GPU cache holds textures.

Windows Imaging Component (WIC) handles ordinary JPEG, PNG, ICO and classic TIFF files.
Pixstride can decode uncompressed 24-bit BMP directly and uses WIC for other supported BMP
files. It includes its own WebP decoder. For supported PNG, JPEG and TIFF files above the
single-frame limit, Pixstride reads rows in batches and builds a tile pyramid on disk.

AVIF, HEIC and HEIF need a system codec that can open the file. If WIC recognises a
12-bit PQ HEIC image but fails to copy its HDR10 pixels, Pixstride can try a built-in decoder
for a [limited set of files](formats.md#colour-and-display).

## What the current build does not do

Pixstride supports only [certain PNG, JPEG and TIFF encodings](formats.md#encoding-and-size-limits)
and a subset of ICC and HDR profiles. Animation frames and large-image tiles use 8-bit pixels.
On an SDR display, Pixstride tone maps supported HDR stills.

**What remains unverified.** The project still needs a visual review of animated WebP and APNG
playback and a manual test of pasting into another application with `Ctrl+V`.
The display tests cover one 4K panel at 168 DPI. Other monitors and scaling factors remain unverified.

[Performance](performance.md) reports time from process creation to the first `Present`, input
to `Present` with the viewer already running, and a 29.8-minute stability run. These measurements
end on the application side. The project has yet to measure input-to-photon latency,
capture events with PresentMon or analyse traces in Windows Performance Analyzer (WPA).

## Project status

The source version is 1.0.1. For the first public release, v0.2.0, continuous integration (CI)
built a portable Windows x64 ZIP and `SHA256SUMS.txt` from the release tag.
The licence is MIT OR Apache-2.0.

Pixstride uses Rust Stable (edition 2024, minimum 1.88), Win32 through `windows-rs` 0.62,
Direct3D 11 (D3D11) hardware rendering and a DXGI flip-model swap chain. It uses no Electron,
web view or cross-platform UI layer. The design aims to keep startup short, limit memory use
and let you keep navigating while a large image decodes.

The executable imports `SetProcessDpiAwarenessContext` at load time and selects Per Monitor V2
DPI awareness. This sets the minimum Windows API version at Windows 10 version 1703.
The project has yet to verify Windows 10 on real hardware.

On `DXGI_ERROR_DEVICE_REMOVED`, `DXGI_ERROR_DEVICE_RESET` or a registered device-removal
notification while idle, the render thread releases device resources, rebuilds the device and
swap chain on the same window and tries to restore the visible image.
[Verification](verification.md) describes the injected failures the tests cover. Physical adapter
removal and a real driver reset remain unverified.
