[English](large-images.md) | [简体中文](../zh-CN/large-images.md)

<!-- doc-id: large-images; revision: 6; status: active -->

# Large images

Pixstride tries ordinary decoding first. The default limit is 16,384 pixels per side and 256 MiB
of decoded pixels per image. If the loader returns a `BudgetRejection` for the current selection
and the extension is `.png`, `.jpg`, `.jpeg`, `.tif`, or `.tiff`, the viewer requests a disk tile
pyramid. The streaming decoder then checks the file header and, for TIFF, the selected page.
Compressed file size alone cannot predict whether an image needs this path.
`src/image/worker.rs` contains the routing rule. See [Image formats](formats.md) for ordinary decoding.

## Tile pyramid

Each tile covers a region at one resolution. The full-resolution level keeps the source dimensions.
Each successive level halves both dimensions, rounding up. The disk index has the magic bytes
`PXSTILE1` and currently uses version 3. The default tile edge is 1024 pixels. The cache code also
accepts 512 and 2048. A valid cache must match the source revision, geometry, orientation, and tile
edge. A mismatch triggers a new build. See `src/large/cache.rs`.

The Render Thread requests builds and viewport tiles from the Tile Worker. The worker reads the
source in row batches, builds the pyramid, and reads requested tiles back from disk. The Render
Thread uploads the returned pixels to its `Texture2DArray` atlas. A selection change cancels old
work at the worker's cancellation checks and prevents stale results from taking over the view.
See `src/large/worker.rs` and `src/renderer/tiles.rs`.

## Row-band streaming

The Tile Builder works with premultiplied BGRA8 rows. It avoids allocating a full decoded bitmap
for the pyramid. The streaming path has separate limits for row storage and decoder allocations under
its control. WIC may allocate memory inside its codec. See `src/large/stream.rs`.

| Input | Streaming support |
| --- | --- |
| Still PNG | The Rust decoder accepts 16-bit input and reduces it to 8-bit output for tiles. Adam7 uses temporary disk storage to assemble complete rows. APNG is rejected by the streaming path. |
| JPEG | WIC decodes 8-bit grayscale and three-component JPEG with SOF0, SOF1, or SOF2. Four-component JPEG requires baseline SOF0, all four components in the first scan, and one Adobe APP14 marker with transform 0 (CMYK) or 2 (YCCK). |
| Classic TIFF | WIC decodes the selected page. Preflight accepts 8-bit or 16-bit samples with one, three, or four components. CMYK requires standard 8-bit interleaved strips with no compression or LZW. The layout check excludes extra samples, separate planes, and tiled CMYK. |
| BigTIFF | The Rust decoder reads uncompressed or Deflate strips and tiles with 8-bit or 16-bit unsigned grayscale, interleaved RGB, or interleaved RGBA samples with declared alpha. The decoder accepts normal bit order and either no predictor or horizontal differencing. |

JPEG preflight examines up to 128 KiB after SOI and looks for EOI in the last 4096 bytes.
JPEG and classic TIFF use WIC's default color conversion for the tile path, including CMYK.
The tile path does not apply embedded ICC profiles. JPEG and TIFF orientation stays with the image
geometry through the cache and into the view. The decoder can therefore return rows in source order.

The default `StreamBudget` sets a 4 MiB row limit and a 64 MiB decoder allowance. The WIC band
fits within the row limit. Non-interlaced PNG accounts for its row-batch pool separately.
The default 128 MiB builder budget accounts for the decoder allowance, row and tile buffers, the
index and run tables, the preview, and a safety margin. The disk check includes pixel data, the
index, and Adam7 staging if needed. Cache admission checks both the configured limit and free space
before it starts a new build.

The memory probes check `owned_row_bytes`, the scan's own row buffers. The metric excludes the
builder's other allocations, WIC's internal allocations, and the rest of the process.

- `probe-streaming-memory` requires `owned_row_bytes=4161536` and `owned_row_bytes=12615680` for
  its two PNG fixtures.
- `probe-wic-band-memory` reports 524288 bytes at edge 1024 and 1572864 at edge 3072. Both EXIF
  orientations of the larger fixture report the same value. The probe checks the row budget and
  requires twice the buffer size to stay below a full frame (37,748,736 bytes at edge 3072).
  Tripling the edge triples the buffer size. A fresh target directory passed 12 consecutive runs.

The old WIC check read the child process peak working set. The first run in a fresh target directory
reported 25,169,920 bytes. Later runs of the same code reported about 13,800,000 bytes. The probe still
logs working-set samples, but only the row-buffer checks determine the result.
See [Verification](verification.md) for the gate steps.

## Progressive preview

During a cold build, the worker fills a bounded CPU overview buffer and publishes `OverviewFrame`
snapshots as more rows become available. The Render Thread responds to `Reply::PreviewGrow` by
drawing the preview over the checkerboard. The progress card remains visible until the result
is ready. A cache hit can open the completed pyramid without repeating the build.

The viewer handles pan and wheel zoom during construction. On zoom, `zoom_at` calls
`register_preview_source` to use the published overview's native dimensions and orientation.
When the completed tiles take over, the viewer keeps the zoom and pan for that selection.

### Probe measurements (48000x32000 PNG, cold cache)

The following values describe one sample and a particular build. They do not set latency targets.
The probe was `renderer::d3d11::preview_evidence_tests::release_large_preview_progressive_evidence`
on `feat/large-preview-evidence`.

| Event | Observed times |
| --- | --- |
| First overview drawn by the probe | 17 ms. The preview contained one overview row, about one screen pixel high. |
| First recognisable preview on the probe clock | 728, 731, and 743 ms across three runs. |
| Complete cache on the probe clock | 10.93, 11.26, and 11.04 s. |
| Viewer process, measured on screen | First recognisable preview at 729 and 766 ms. Cache complete at 12.3, 12.6, and 14.7 s. These timings include UI routing. |

Over the checkerboard, the band grew from top to bottom in 17 steps. Each step added 32 overview
rows, about 43 screen pixels, at intervals of 0.65 to 0.75 s. All 17 edges agreed with
`ViewTransform` within 1.3 pixels. The probe required `pan_follows=true` and
`zoom_during_build_applied=true`. It compared the band geometry before and after a gesture around
the observed band centre. The earlier client-centre test failed because a 2× zoom around that point
pushed the first recognisable band, 44 pixels high at the top edge, off screen.

## Disk cache location, limit and retention

In **Settings**, open **Large-image cache**. Pixstride saves the settings in
`%LOCALAPPDATA%\Pixstride\settings.ini`.

| Key | Values | Default | Meaning |
| --- | --- | --- | --- |
| `large_cache_dir` | Absolute path or absent | Absent | Cache root. Pixstride writes this key when you choose a folder. With no key, the root follows the Windows account at `%LOCALAPPDATA%\Pixstride\tiles-v1`. |
| `large_cache_gib` | 1 to 10 GiB | 2 GiB | Disk limit for new builds in the cache root. Valid entries remain readable above the limit. |
| `cache_expiry` | `never`, `30d`, `90d`, `180d` | `90d` | Age limit for managed entries, based on the cache directory's last-write time. |

Invalid settings fall back to defaults. The parser rejects relative paths, paths with forbidden
characters, nonnumeric or out-of-range limits, and unrecognised expiry values.
The worker resolves the effective root and limit for each build. `PIXSTRIDE_TILE_CACHE` overrides
the directory setting. `PIXSTRIDE_TILE_CACHE_GIB` takes precedence over a one-build limit and
the stored limit. The environment limit must be an integer from 1 to 10 GiB. See `src/settings.rs`
and `resolve` in `src/large/worker.rs`.

The limit applies when Pixstride needs to write a cache. For example, an 8 GiB pyramid built with
a one-time allowance can still open after a restart with the 2 GiB default. Lowering the limit
leaves existing files on disk. **Clear cache** reclaims space from managed entries, and the next
build can evict old entries to stay within the limit.

When a build exceeds the limit, the failure card uses `OverBudget` to report the space needed,
the current limit and root, and available space there when known. The card can also name a volume
that fits and direct you to the setting. The first eligible rejection for a path and selection
generation can open a dialog with the same figures.

- **Build as suggested** retries the current image with the required bytes rounded up to GiB.
  The retry keeps the current cache root and leaves `large_cache_gib` as saved.
- **Open settings** opens the **Large-image cache** tab.
- **Not this time** and `Esc` leave the failure card in place.

Use **Don't ask again** to turn off future prompts and the cache tab to turn them back on.
With prompts off, Pixstride retries only when it can read free space on the current volume and that
space covers 1.25 times the need, rounded down to whole bytes. Otherwise the card remains. With prompts
on, an open modal delays the question without marking it as asked. Repeated replies for the same
path and generation are handled once. If the dialog fails to open, the card remains and a later
selection can prompt again.

### Choosing a volume

`src/large/volume.rs` opens `\\.\X:` and `\\.\PhysicalDriveN` with access set to 0 and queries
local storage properties without requesting elevation. A `BusTypeNvme` result identifies solid-state
storage. Otherwise the code classifies the medium by the `StorageDeviceSeekPenaltyProperty` result
from `IOCTL_STORAGE_QUERY_PROPERTY`. `IncursSeekPenalty == FALSE` identifies solid-state storage.
If the queries cannot establish the medium, the code records it as unknown.
`STORAGE_DEVICE_DESCRIPTOR` has no rotation-rate field.

The ranker prefers solid-state volumes, then unknown media, then rotational disks. The solid-state
volume that holds `%LOCALAPPDATA%` ranks first if eligible. Within a tier, the ranker sorts by free
space in descending order. A volume must report at least 1.25 times the required space, rounded
down to whole bytes, to qualify. Before writing, the builder requires free space to exceed the
required bytes plus 1 GiB.
Removable media and network shares are excluded. So are volumes on USB, SD, MMC, or 1394 buses.
`GetDriveTypeW` can report a USB SSD as `DRIVE_FIXED` and the descriptor can report
`RemovableMedia` as false. The ranker uses `BusType` to recognise the external connection.

### Expiry cleanup

The Tile Worker takes the startup cleanup plan once per process, before waiting for its first job.
`purge_expired` uses the same `managed_entries` ownership rules as `clean_for_build`. It leaves
unknown entries and entries with future timestamps in place. Both policies use the cache
directory's last-write time. NTFS last-access updates have been disabled by default since Vista,
so the last-access value is unsuitable for this policy. The worker logs cleanup failures and
continues to accept image requests.

## Known gaps

- After device loss, Pixstride recreates the GPU tile resources and reissues the current build or
  read request. A valid disk pyramid remains available. Software-device tests cover recovery before
  the first preview. Physical adapter removal and driver reset remain unverified.
- The cold 48000x32000 PNG took about 10 to 15 s to build its full pyramid in the runs above. Those
  runs do not establish a general build-time bound.
- The source of viewport tail latency is unknown. Long-duration stability remains untested.
