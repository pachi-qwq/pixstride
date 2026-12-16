[English](architecture.md) | [简体中文](../zh-CN/architecture.md)

<!-- doc-id: architecture; revision: 1; status: active -->

# Architecture

Pixstride runs three threads. The UI thread owns the Win32 message loop. The Render Thread owns
all D3D11 resources and the swap chain. A Loader thread decodes images through WIC. Large images
add a Tile Worker that reads from the disk tile pyramid.

## Thread ownership

The UI thread creates windows, dispatches input, and posts intents to the Render Thread through
a shared state struct (`src/app.rs:215`). The Render Thread reads those intents under a single
lock and drives `Present`. The Loader thread receives file paths and returns decoded pixels.
No thread other than the Render Thread touches a D3D11 resource.

## Shared state and generation tagging

The UI and Render Thread share a `Shared` struct. Images carry a generation counter. When the
user opens a new file, the generation increments. The Render Thread rejects work that arrives
with a stale generation. Three counters in `src/diagnostics.rs` track GPU probe claim attempts,
rejections, and rejections that carried work. On the development machine the probe recorded
310 claim attempts with zero rejections, so the stale-work path is judged unobserved in
practice (`src/diagnostics.rs`, counters `GpuProbeClaimAttempt`, `GpuProbeClaimRejected`,
`GpuProbeClaimRejectedWithWork`).

## Resource budgets

The default budgets are engineering starting values, not format or WIC limits.

| Budget | Default | Source |
|---|---|---|
| CPU image cache | 512 MiB | `src/image.rs:97` |
| GPU image cache | 512 MiB | `src/image.rs:98` |
| Spread GPU budget (primary, companion, preload textures) | 256 MiB | `src/view_transform.rs:11` |
| Tile edge | 1024 px (also 512, 2048) | `src/large/cache.rs:55` |
| Disk tile pyramid format | `PXSTILE1` magic | `src/large/cache.rs:19` |

Large images have a separate budget. The tile pyramid lives on disk. The Render Thread uploads
tiles into a `Texture2DArray` atlas with one `DrawInstanced` per frame
(`src/renderer/tiles.rs:1-7`).

## Pixel contract

All decoded pixels go through `GUID_WICPixelFormat32bppPBGRA` (32-bit premultiplied BGRA).
Each content type has a distinct tag: `Static`, `GifPosterV1`, `GifAnimationV1`,
`WebPAnimationV1`, `ApngAnimationV1` (`src/image.rs:109-122`). A frame from one pipeline
cannot enter the cache under another pipeline's tag.

## View geometry

`ViewTransform` (`src/view_transform.rs`) unifies image bounds and client-area physical pixels.
It computes a base fit zoom, applies user zoom on top, then adds pan in client-area pixels.
Pixel centres sit at `(x + 0.5, y + 0.5)`. Zoom range is 0.01 to 64.0
(`src/view_transform.rs:7-8`). Pan is clamped to 10^15 to prevent accumulation without
limiting visible edges.
