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

The streaming decoder (`src/large/stream.rs`) reads rows in batches, and memory is judged on the
bytes the product reports for itself (`owned_row_bytes`, `src/large/stream.rs:138`) instead of the
process working set.

Two gate steps read that field:

- `probe-streaming-memory` requires `owned_row_bytes=4161536` and `owned_row_bytes=12615680` for
  its two fixtures.
- `probe-wic-band-memory` reports `524288` for its 1024-edge fixture and `1572864` for both EXIF
  orientations of the 3072-edge fixture. The step requires each value to stay under
  `StreamBudget::row_bytes`, to stay below half of one full frame when doubled (37,748,736 bytes
  at edge 3072), to grow by a factor of 3 rather than 9 from edge 1024 to edge 3072, and to be
  byte-identical across orientations. Twelve consecutive runs on a fresh target directory pass.

The WIC step used to assert on the child process peak working set. On a cold target directory its
first run read 25,169,920 while later runs of the same code read about 13,800,000, so it measured
the process rather than the band path. The peak is still printed, so a failed sample is visible,
but it no longer decides the outcome.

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

Input during construction is live, not queued behind the build. Panning tracks the pointer, and
wheel zoom works from the moment the overview band is on screen: `zoom_at` registers the published
overview frame as the pixel source (`register_preview_source` in `src/app.rs`) instead of waiting for
the Ready branch, because that frame already carries the image's native size and orientation. The zoom
reached during the build also survives tile takeover — Ready reuses the registered generation rather
than resetting the view back to fit.

The probe asserts both halves: `pan_follows=true`, and `zoom_during_build_applied=true` measured by
comparing published band geometry before and after the gesture, with the zoom anchor taken from the
observed band centre. An earlier draft anchored at the client-area centre and went red, because at the
first readable publish the band is 44 px tall against the top edge and a 2× zoom about the centre moves
it off screen.

## Known gaps

- Device Lost has no rebuild path for the tile pyramid.
- First full cache construction is slow (10 to 15 s for a 48000x32000 PNG).
- Viewport tail latency is not attributed.
- Long-duration stability is untested.
