[English](large-images.md) | [简体中文](../zh-CN/large-images.md)

<!-- doc-id: large-images; revision: 1; status: active -->

# Large images

Images above the WIC single-frame limit use a separate path. The decoder reads rows in batches,
writes them into a disk tile pyramid, and the Render Thread uploads visible tiles into a
`Texture2DArray` atlas.

## Tile pyramid

The disk cache uses the `PXSTILE1` format (`src/large/cache.rs:19`). The default tile edge is
1024 pixels. The cache also accepts 512 and 2048 (`src/large/cache.rs:107`). Each tile is a
region of the source image at a specific pyramid level.

The Tile Worker (`src/large/worker.rs`) receives requests from the Render Thread, reads rows
from the source file through the streaming decoder, and writes completed tiles to disk. The
Render Thread reads tiles back from disk and uploads them to the GPU.

## Row-band streaming

The streaming decoder (`src/large/stream.rs`) reads rows in batches. The memory judgement uses
the product-reported `owned_row_bytes` field (`src/large/stream.rs:138`), not the process
working set. The band memory probe (`probe-streaming-memory` in `scripts/verify_pr.ps1`)
reports `owned=[524288, 1572864, 1572864]` across three fixture sizes. Twelve consecutive runs
all pass.

The old judgement used per-process peak working set. Cold-start round one jumped to 25,169,920,
which has nothing to do with the band path. The WIC band probe (`probe-wic-band-memory`)
confirms the band path stays below half the full frame size (37,748,736 bytes for a 3072-edge
fixture).

## Progressive preview

A large image shows a progressive preview while the tile pyramid builds. The overview buffer
(`src/large/overview.rs`) writes into a fixed CPU buffer and snapshots into an `OverviewFrame`
when it reaches a publish threshold. The Render Thread receives `Reply::PreviewGrow` messages
(`src/renderer/tiles.rs:788`) and draws the growing preview band on top of the checker
background.

### Probe measurements (48000x32000 PNG, cold cache)

These numbers come from the probe
`renderer::d3d11::preview_evidence_tests::release_large_preview_progressive_evidence` on
branch `feat/large-preview-evidence`.

- Overview first publish reached the surface at 17 ms, but that frame carried only 1 overview
  row (1 screen pixel, invisible to the eye).
- The first frame the user can recognise the image in arrived at 728, 731, and 743 ms across
  three runs (probe clock).
- Cache construction completed at 10.93, 11.26, and 11.04 s.
- Measured from the real Viewer process surface: first frame at 729 and 766 ms, construction
  complete at 12.3, 12.6, and 14.7 s. The difference comes from UI-side routing.

During construction the screen shows the checker background, a progress card, and a preview
band that grows from top to bottom. The band advances in 17 steps, each adding 32 overview
rows (about 43 screen pixels), at 0.65 to 0.75 s intervals. All 17 published band edges match
the position computed by `ViewTransform` (worst case 1.3 pixels).

Panning during construction tracks the input. Scroll-wheel zoom does not take effect during
construction. The root cause is that `Shared::zoom_at` requires `view_image`
(`src/app.rs:750-752`), and the large-image path only calls `activate_view` in the Ready
branch (`src/renderer/tiles.rs:715`). A separate branch is fixing this.

## Known gaps

- Device Lost has no rebuild path for the tile pyramid.
- First full cache construction is slow (10 to 15 s for a 48000x32000 PNG).
- Viewport tail latency is not attributed.
- Long-duration stability is untested.
