[English](large-images.md) | [简体中文](../zh-CN/large-images.md)

<!-- doc-id: large-images; revision: 5; status: active -->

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

## Disk cache location, limit and retention

Three settings control the on-disk pyramid. They live in
`%LOCALAPPDATA%\Pixstride\settings.ini` and are edited in Settings → Large-image cache.

| Key | Values | Default | Meaning |
| --- | --- | --- | --- |
| `large_cache_dir` | absolute path, or absent | absent | Cache root. Absent means `%LOCALAPPDATA%\Pixstride\tiles-v1`. The line is only written once you pick a folder, so the default keeps following your Windows account. |
| `large_cache_gib` | 1 to 10 | 2 | Disk budget for the whole cache root. It gates new builds and further writes. A cache that is already on disk still opens. |
| `cache_expiry` | `never`, `30d`, `90d`, `180d` | `90d` | How long a cache entry is kept, counted from the moment it was built. |

Invalid values are treated as unset rather than clamped: a relative path, a path containing a
character Windows forbids, a non-numeric or out-of-range limit, and an unrecognised expiry key all
fall back to the default. `parse_large_cache_dir` in `src/settings.rs` holds the rules and the
reason for each.

`PIXSTRIDE_TILE_CACHE` and `PIXSTRIDE_TILE_CACHE_GIB` still work and still win. Precedence is
**environment, then settings, then default**, resolved per build task by `resolve` in
`src/large/worker.rs`, so changing a setting takes effect on the next image without a restart.
The environment variables keep their original validation (positive integer, 1 to 10) because the
gate and benchmark scripts depend on injecting an isolated cache root and budget.

When an image needs more than the current limit, the error names the four numbers you can act on —
bytes needed, current limit, cache root, and free space on that volume — plus which volume would
fit it and where to change the setting. An earlier wording reported only the budget and told the
reader that caches above 2 GiB required maintainer approval, which is no longer true.

A smaller limit does not make an existing cache unreadable. The limit gates new work. Build as
suggested raises it for one image and never writes `large_cache_gib`, so the next launch is back at
2 GiB while that same image still reads its 8 GiB pyramid from disk. Lowering the limit frees
nothing by itself. To reclaim space, use Clear cache on the same tab, or let the next build evict
old entries until the numbers fit.

The first time an image is rejected this way, the viewer asks instead of only failing. The dialog
states both GiB figures, names the disk it would suggest and how much is free there, and offers
Build as suggested, Open settings and Not this time, plus a Do not ask again checkbox.
Build as suggested raises the budget for **this image only**: it never writes `large_cache_gib` and
never moves the cache folder, so the next oversized image asks again. Open settings jumps straight
to the Large-image cache tab. Esc and Not this time change nothing and leave the failure card up.
The card and the dialog render the same `OverBudget` facts, so their numbers cannot drift apart.

Three cases do not ask: the checkbox has been cleared, another modal dialog already owns the UI
thread, or this image at this generation was already asked about, because a rejected build can
report twice and a second copy of the same question is noise. A skip caused by a modal is not
recorded, so the next time you actually look at that image it still asks. A dialog that could not
be created is not treated as an answer either: the card stays and the next attempt asks again.
Turning the question back on lives in Settings to the Large-image cache tab, where the same option
is a checkbox row; a switch that only turns one way would be a trap. With the question switched off,
later oversized images are cached on their own at the recommended size, but only when the free space
on that volume can be read and covers 1.25 times the need: an uncountable disk must not be written
to blindly, and in that case the card with the numbers is shown instead.

### Choosing a volume

`src/large/volume.rs` probes local volumes and ranks them. Probing opens `\\.\X:` and
`\\.\PhysicalDriveN` with a desired access of 0, which queries device properties only and needs no
elevation. Solid state is established from `IOCTL_STORAGE_QUERY_PROPERTY`: a `BusType` of
`BusTypeNvme`, or `StorageDeviceSeekPenaltyProperty` reporting `IncursSeekPenalty == FALSE`.
`STORAGE_DEVICE_DESCRIPTOR` has no rotation-rate field, so no such check exists. If any IOCTL
fails the medium is recorded as unknown and is never guessed to be solid state.

Ranking is a pure function, so the rules are unit-testable without that hardware: solid state
before unknown before rotational; the volume holding `%LOCALAPPDATA%` first when it is already
solid state, so an existing habit is not disturbed; within a tier, descending free space; and a
volume only qualifies when its free space reaches 1.25 times what is needed. That headroom matches
the extra 1 GiB the build path reserves on the volume. Removable media, network shares, and drives
on a detachable bus (USB, SD, MMC, 1394) are rejected with their own reason. `GetDriveTypeW`
reports a USB solid-state drive as `DRIVE_FIXED` and its descriptor reports `RemovableMedia` as
false, so only `BusType` identifies it as external.

### Expiry cleanup

`purge_expired` runs once per process, on the large-image I/O thread before it waits for its first
task, so it happens while that thread is idle and adds no thread. Ownership is decided by the same
`managed_entries` rules the build path uses, and unknown members are always kept. An entry whose
timestamp cannot be trusted — a last-write time later than now — is skipped rather than deleted.
The timestamp is the cache directory's last-write time, the same one `clean_for_build` evicts by.
NTFS last-access time is not used: updating it is off by default since Vista, so it can report a
value that has not moved in years. A cleanup failure is logged and never blocks viewing an image.

## Known gaps

- After a device loss the tile pyramid is rebuilt: the last build request is kept and re-issued on
  the new device. Not exercised against a real adapter removal or driver reset.
- First full cache construction is slow (10 to 15 s for a 48000x32000 PNG).
- Viewport tail latency is not attributed.
- Long-duration stability is untested.
