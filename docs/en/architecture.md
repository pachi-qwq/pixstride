[English](architecture.md) | [简体中文](../zh-CN/architecture.md)

<!-- doc-id: architecture; revision: 2; status: active -->

# Architecture

Pixstride keeps the Win32 message loop on the UI thread and D3D11 submission on the Render Thread.
File I/O and CPU decoding run on workers. The split lets the UI dispatch input while a decoder
or a driver call is blocked.

## Thread ownership

- The UI thread owns the window and publishes the requested view and pending work through `Shared`
  in `src/app.rs`. It waits for the Render Thread to exit before destroying the window.
- The Render Thread takes pending work under the shared-state lock. It owns the D3D11 device,
  immediate context, textures, and DXGI swap chain. It uploads pixels and calls `Present`.
- `ImageLoader` starts a decode worker and a separate file-identity worker. The decode worker
  returns CPU pixels and uses WIC or a format-specific decoder. The file-identity worker resolves
  selections without waiting for a decode to finish. See `src/image/worker.rs`.

Animation can start a worker for frame decoding. The first large-image request creates a Tile
Worker for builds and disk reads. Non-interlaced PNG streaming can run row decoding on a separate
thread. The workers hand CPU pixels back to the renderer and hold no GPU resources.
See [Large images](large-images.md) and [Animation](animation.md).

On systems that offer device removal notifications, the renderer registers an event on the
D3D11 device. That event wakes an idle renderer. A failed `Present` can also trigger recovery
and remains the fallback when event registration is unavailable. The renderer unregisters the
old device event and closes the removal and frame latency handles before releasing the old swap
chain during a rebuild. It recreates resources on the same window. Recovery allows three rebuild
attempts spaced at least 250 ms apart. After a rebuild, the first `S_OK` from `Present` restores
the budget only if the device reports that it is healthy. See `src/renderer/d3d11.rs`,
`src/renderer/device_lost.rs`, and [Verification](verification.md).

## Shared state and generation tagging

A `RenderSnapshot` describes the latest requested view. UI changes advance the snapshot sequence.
Navigation advances the selection generation. The renderer and workers use the selection generation
to reject obsolete results before those results can replace the current image. `SourceIdentity`
is the cache key for the path, length, modification time, and content tag. A file edited in place
with the same metadata can still match that key. See `src/app.rs` and `src/image.rs`.

`src/diagnostics.rs` counts GPU probe claims with `GpuProbeClaimAttempt`, `GpuProbeClaimRejected`,
and `GpuProbeClaimRejectedWithWork`. A development-machine probe recorded 310 attempts and no
rejections. Those runs observed no stale claims and cannot establish that the race never occurs.

## Resource budgets

These values are application defaults. Format and decoder limits also apply.

| Budget or layout | Value | Source |
| --- | --- | --- |
| CPU pixel pool | 512 MiB | `src/image.rs` and `src/image/memory.rs` |
| GPU image cache | 512 MiB | `src/image.rs` |
| Ordinary decode, per image | 16,384 pixels per side and 256 MiB decoded | `src/image.rs` |
| Spread GPU budget for primary, companion, and preload textures | 256 MiB | `src/view_transform.rs` |
| Tile edge | 1024 pixels by default. The cache accepts 512 and 2048. | `src/large/cache.rs` |
| Tile index | `PXSTILE1` magic bytes, version 3 | `src/large/cache.rs` |

The CPU pool charges pixel allocations while their owners still hold them. Cache eviction removes
a cache reference and frees the allocation once its last owner releases it. Large-image construction
uses separate builder and disk budgets. The Render Thread uploads viewport tiles to a
`Texture2DArray` atlas and draws the tile content in one `DrawInstanced` call per frame.
See `src/renderer/tiles.rs`.

## Pixel contract

The ordinary WIC path usually requests `GUID_WICPixelFormat32bppPBGRA`, which yields 8-bit
premultiplied BGRA. Other decoders can produce the same layout without WIC. The ordinary path also
has 16-bit RGBA formats with explicit sRGB, BT.2020 PQ, BT.2020 HLG, and Display P3 encodings.
The large-image path builds its tiles from premultiplied BGRA8. See [Image formats](formats.md)
for the conditions that select a high-precision output.

Content tags describe what the pixels represent. `Static`, `RawPreview`, and `TiffPage` identify
a still image, a raw preview, and a selected TIFF page, respectively. `GifPosterV1` identifies
a GIF poster. `GifAnimationV1`, `WebPAnimationV1`, and `ApngAnimationV1` identify composited
animation frames. The cache includes the tag in the key, so a poster and an animation frame
cannot share an entry merely because they came from the same file.

## View geometry

`ViewTransform` maps image bounds to physical pixels in the window's client area. It computes
a base scale from the view mode, then applies the user's zoom and pan in client-area pixels.
Pixel centres sit at `(x + 0.5, y + 0.5)`. The user zoom multiplier ranges from 0.01 to 64.0.
The pan bound of 10^15 limits numerical accumulation while allowing the view to move past the
image edges. See `src/view_transform.rs`.
