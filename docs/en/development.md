[English](development.md) | [简体中文](../zh-CN/development.md)

<!-- doc-id: development; revision: 50; status: fullscreen-review -->

# Development status and checks

The repository contains a single Cargo package for a Win32/D3D11 viewer. Merged Stage B provides WIC decoding for
JPEG, PNG, and BMP, directory navigation, and bounded CPU/GPU caches. The project owner has confirmed
real-image display, zoom, keyboard navigation, the native file dialog, and window resizing.
Stages A–C are merged. Stage C provides separately budgeted streaming for very large PNG, JPEG, and TIFF —
the container is taken from the file's magic bytes — plus disk Tile Pyramid construction,
and viewport rendering with zoom/pan. Its six owner-run Windows manual acceptance scenarios passed.
See [Stage C](stage-c.md) for cache variables, build measurements, supported encodings, and manual checks.
There is no public release. Stage D has merged EXIF 1–8 correction, static GIF posters and
[D1-b2 GIF playback](stage-d1b2.md), including all eight owner-reported Windows manual scenarios.
[D3-a1 shared view geometry](stage-d3a1.md) is merged through PR #10; the owner reports all ten
Windows manual checks passed. [D3-a2 borderless fullscreen](stage-d3a2.md) merged through
[PR #12](https://github.com/pachi-qwq/pixstride/pull/12) (2026-10-27): its automated verification
passes, and the owner reported normal behaviour in the exercised fullscreen cases with all five
build-progress checks passed. Uncovered monitor/DPI combinations remain unverified.
[PR #13](https://github.com/pachi-qwq/pixstride/pull/13) then brought in A1 cache recovery and
[PR #14](https://github.com/pachi-qwq/pixstride/pull/14) the large-image performance and format
close-out (2026-12-08). Further Stage D scope remains subject to approval.

Format coverage on this branch goes past the Stage B list. `is_supported_path` accepts jpg, jpeg, png,
bmp, gif, webp, apng, ico, cur, tif, tiff, avif, heic and heif; that list controls what the directory shows and
what the ordinary decoder may open. It is not the large-image gate: `large::stream` routes png, jpg, jpeg,
tif and tiff by extension, then decides the actual container from magic bytes, so a file whose extension
disagrees with its content is streamed as its content and not as its name. WebP still-image and animation
decoding no longer goes through WIC: the `.webp` entry uses the pure-Rust `image-webp` 0.2.5 (see
[Animated WebP playback](#animated-webp-playback)), and the intercept keys on the `RIFF….WEBP` magic
bytes — a byte stream that is really PNG/JPEG under a `.webp` name still falls back to the content-sniffing
WIC path instead of regressing from "viewable" to "error". So a machine without the Microsoft Store WebP Image
Extension — such as windows-latest CI — works out of the box. ICO and TIFF decode through the existing WIC
path and budgets: ICO takes the largest frame in the container because frame 0 is not reliably the biggest,
and a multi-page TIFF uses page 0. AVIF, HEIC and HEIF depend on the system's optional image extensions;
when no decoder is registered the viewer returns a Chinese hint naming the missing component or the corrupt
header and keeps the original HRESULT, and it never panics or records a failure as a result. Measured on
Windows 11 build 10.0.26300 with WebpImageExtension 1.2.47.0, HEIFImageExtension 1.2.70.0 and
AV1VideoExtension 2.0.35.0 installed; WebP no longer needs that extension, so this host is not evidence
for the remaining formats on machines without those packages. Animated WebP now plays: it goes through
the same bounded animation pipeline as GIF but with its own whole-canvas compositor, and it does not reuse
GIF's local-patch semantics. A static WebP still decodes through the ordinary single-frame path and never
enters the animation pipeline. See [Animated WebP playback](#animated-webp-playback). Animated APNG plays
the same way through a third compositor: the `.apng` extension selects it, and — deliberately, this round —
an APNG saved with a `.png` suffix is not sniffed and stays a static default image. See
[Animated APNG playback](#animated-apng-playback).

All ten WebP fixtures are committed under `tests/fixtures`, are synthetic and original to this repository,
and are covered by its license: two static ones (144 B lossy 32×32 and 288 B lossless 16×16 with a
transparent band) and eight animated ones from 92 B to 6,124 B. Every one of them is produced by
`tests/fixtures/make_webp.py`: Pillow 12.3.0, pinned in the script, encodes the bit streams, and for the
animated files the script writes the `RIFF`/`VP8X`/`ANIM`/`ANMF` container itself.
`python -B tests/fixtures/make_webp.py --check` regenerates all ten in memory and compares bytes; on a
mismatch it separates *missing* from *corrupt* from *encoder drift* using a structural fingerprint (chunk
sequence, canvas, `ANIM` background and loop count, per-frame offset/duration/flags, plus decoded pixels
whenever the bit stream is lossless), so a different libwebp version no longer looks like a broken file.
Exit codes are 0 identical, 1 missing or corrupt (including a `.webp` the script does not know),
2 environment (no Pillow, or a Pillow built without WebP), 3 encoder drift, 4 the script's own check failed.
`python -B tests/fixtures/make_webp.py --selftest` shows those labels are not decoration: it feeds the
classifier real inputs — a re-encode at another `method`, a same-size image with different pixels, a
tampered `VP8X` canvas, a truncated bit stream — and fails if any one of them is mislabelled. Its stated
limit is tested too: lossy bit streams have no pixel reference, so bit rot that leaves the header and
decoding intact can only be reported as drift. `image::animation::webp_tests` pins every file's byte size
and SHA-256, and `webp_fixture_table_covers_every_committed_webp` turns an unpinned `.webp` in that
directory red instead of leaving it to be noticed by hand. ICO and TIFF fixtures are written byte-wise
inside the tests, so no other image format needs a committed binary. Real photographs and user files stay
out of the repository.

## Animated WebP playback

`src/image/animation/` is one bounded producer per animated container. `Metadata`, `FrameOutput`, `Request`,
`Snapshot` and `Phase` carry no container-specific field; `Producer` picks the implementation from the entry
extension, and the Worker keeps owning Credits, queueing, pause and publication for both. GIF keeps
`decoder.rs` plus `compose.rs` with unchanged behaviour. WebP has `webp.rs`: it parses the container itself,
wraps each `ANMF` frame's own bit stream into a standalone still WebP decoded by the pure-Rust `image-webp`,
and composites whole-canvas rectangles using source-over alpha, plain overwrite, or restore-to-background
disposal, with the per-frame duration and loop count read from `ANMF`/`ANIM`. `ImageContent::WebPAnimationV1`
is a distinct content tag, so a WebP frame can never be admitted in GIF's place.

Two measured facts set that shape. On Windows 11 build 10.0.26300 WIC's WebP decoder does report one frame per
`ANMF`, but each frame it hands back is an already-composited bitmap of the whole canvas rather than the
frame's own rectangle, and a frame marked restore-to-background is cleared to transparent even when the `ANIM`
chunk carries an opaque background colour. `image::animation::webp_tests::release_webp_wic_frame_shape` prints
all of this. Reading the raw frame bit stream keeps composition, background policy and memory ownership inside
this repository instead of inside the codec.

Frame decoding is now decoupled from WIC: `webp::Decoder::decoded_frame` wraps the bare image chunk from each
`ANMF` back into a complete RIFF container and hands it to `image-webp`, so frame pixels decode on any machine
without the WebP Image Extension. WIC is used only as a cross-check of the container GUID and frame count when
the extension is installed locally (`webp_compositor_matches_wic_canvas`); when it is absent that check is
skipped and correctness rests entirely on the hand-written reference table. `PIXSTRIDE_WEBP_NO_WIC` reproduces
the no-extension path on a host that has it.

The degradation rule is an **environment-independent** code table (`webp::webp_wic_from_hresult`), because CI
reports `0x88982F8B` (`WINCODEC_ERR_COMPONENTINITIALIZEFAILURE`), not `0x88982F50`
(`WINCODEC_ERR_COMPONENTNOTFOUND`) — matching only the latter would raise an error on real CI instead of
degrading, and the seven WebP cases would stay red even with the built-in decoder in place. Each of the three
codes (`0x88982F50` / `0x80040154` / `0x88982F8B`) was checked against the SDK `winerror.h` text rather than by
name, and `0x88982F60` (`BADIMAGE`, a genuinely corrupt file) is deliberately *not* treated as "no extension",
which would let the cross-check disappear silently because of one bad file. The verdict is stored on
`Decoder::wic` and printed whenever the cross-check is skipped, so the degradation is visible rather than
silent. The same verification corrected a pre-existing mislabel in `wic_open_hint`: it treated `0x88982F51` as
`WINCODEC_ERR_WRONGHEADER`, a symbol that does not exist in the SDK — `0x88982F51` is
`WINCODEC_ERR_IMAGESIZEOUTOFRANGE`, and header damage is really `0x88982F61` (`BADHEADER`); the old mapping
reported "image too large for WIC" as "your file is corrupt".
`all_ten_webp_fixtures_decode_without_touching_wic` additionally pins "did not go through WIC" structurally:
the still-image decode must not record `WicFactoryCreation` / `WicDecoderOpen` / `WicGetFrame` (the real WIC
path records those unconditionally), so it yields the same verdict on this host, which has the extension, and
on CI, which does not — instead of relying on the switch to simulate it.

Named bounds live in `webp.rs`: `MAX_FILE_BYTES` (64 MiB of container scan), `MAX_FRAMES` (10000, rejected
outright rather than truncated), `MAX_FRAME_BYTES` (64 MiB of decoded pixels for one frame) and
`MAX_FRAME_DATA_BYTES` (16 MiB of compressed frame payload). The in-flight limit is the existing one — two
Credits — and the admitted worst case is `3 × canvas + largest frame`, the same shape GIF checks. Measured on
the committed fixtures, `webp-anim-medium.webp` (512×256, 128 frames) reaches `animation_peak=2097152` and
`webp-anim-large.webp` (2048×1024, 4 frames) reaches `animation_peak=33554432`, each with `credit_peak=2` and
`final_credits=0`, identical to the peaks the GIF `medium` and `large` cases record. Run
`image::animation::webp_tests::release_webp_animation_memory`.

Playback reuses the existing controls: autoplay, `Space` pause and resume, `.` and `,` single-frame stepping,
loop handling and the title-bar state (the paused segment names the animation, not the container). Forward
stepping keeps the session; backward starts a fresh session that silently composes up to the target frame.
WebP deliberately does **not** cache previous canvases for backward steps: one canvas is `width × height × 4`
bytes, and holding them would break the two-Credit bound the memory contract rests on.
`app::webp_tests::release_webp_playback_viewer` drives the real window with `webp-anim-slow.webp` (at least one
second per frame, infinite loop), and `renderer::d3d11::animation::tests::release_webp_gpu_frames` uploads a
WebP frame through the production uploader and reads the texture back against the hand-written pixel table.

## Animated APNG playback

APNG is the third container on the same seam: `src/image/animation/apng.rs` parses the chunk stream itself
for the preflight and hands the bit stream to the already-pinned `png` dependency for decoding. It owns a
third compositor rather than reusing `compose.rs` (GIF) or `webp.rs` (WebP), because all three differ on the
same questions: `fcTL` offsets are plain pixels, `BLEND_OP` defaults to 0 = SOURCE overwrite (the opposite
direction to WebP's default), `DISPOSE_OP_BACKGROUND` clears the frame rectangle to fully transparent black
`[0,0,0,0]` — not the file's `bKGD`, not the viewer background — and `DISPOSE_OP_PREVIOUS` reverts a snapshot
of that region. Frames arrive as straight-alpha samples and are premultiplied into the repository-wide PBGRA
contract at the decode boundary.

Both frame-data layouts are supported, each with its own fixture: with an `fcTL` before `IDAT` the `IDAT`
data *is* frame 0 and the frame count equals `acTL.num_frames`; without one, `IDAT` is only the fallback
image for non-animated viewers, so the session still yields exactly `acTL.num_frames` frames - the fallback
picture is not an animation frame (png-3 §4.9.1: "Otherwise, the static image is not part of the animation").
`fcTL` and `fdAT` share one
sequence counter starting at 0, so a gap is an error. Delay conversion is this module's own rule, recorded in
`apng::centiseconds`: `den == 0` reads as 100, `num == 0` records 0 and the existing playback clock supplies
its floor, otherwise round-half-up with a clamp at `u16::MAX`; WebP's round-up is a different semantic and is
not reused. `Metadata.raw_loop` became `Option<u32>` because acTL's `num_plays` is 4 bytes, and the
`num_plays = 70000` fixture shows the value reaching the clock unclamped.

`ImageContent::ApngAnimationV1` is a distinct content tag; `is_supported_path` and the file-dialog filter both
list `.apng`, and the render gate accepts only the three animation tags. The large-image path still rejects
`acTL` (`large::stream`), and an APNG renamed to `.png` is not sniffed: it shows its static default image and
never starts a session, which `apng_tests::apng_png_suffix_container_is_not_sniffed` pins.

Named bounds live in `apng.rs`: `MAX_FILE_BYTES` (64 MiB of container scan), `MAX_FRAMES` (10000, rejected
rather than truncated), `MAX_FRAME_BYTES` (64 MiB of decoded pixels for one frame) and
`MAX_FRAME_DATA_BYTES` (16 MiB of compressed payload for one frame). The in-flight limit is the shared
two-Credit rule the GIF and WebP pipelines already measured, not a third allowance, and the admitted worst
case is `3 × canvas + max_patch + max_restore`. `release_apng_animation_memory` measures the same 512×256
× 64-frame sample twice, with and without a `DISPOSE_OP_PREVIOUS` frame: `animation_peak=2097152` without
and `animation_peak=2621440` with, i.e. exactly one extra canvas, which is the evidence that the restore
snapshot is charged rather than free; `large` (2048×1024, 4 frames) reaches `animation_peak=33554432`. Both
report `credit_peak=2` and `final_credits=0`.

Fixtures are generated inside the tests with the `png` crate's own APNG writing API — unlike
`tests/fixtures/make_webp.py`, which exists because real libwebp bit streams cannot be reproduced here.
APNG bit streams are zlib plus chunk structure, so a second generator would only add a second source of
truth. Determinism is pinned twice over: generating every fixture twice yields identical bytes, and
`apng_tests::GENERATED` records each fixture's byte size and SHA-256 (reusing the SHA-256 already implemented
in `webp_tests.rs` rather than adding a dependency), with
`apng_generated_table_covers_every_fixture` failing if the manifest and the generator's name set stop being
mutual supersets. Probe fixtures embed their content digest in the file name, so stale bytes cannot be read
by a later run.

## Build and run

Use Windows 10/11 x64, Rust Stable with `x86_64-pc-windows-msvc`, MSVC C++ Build Tools, the Windows SDK,
and `fxc.exe`. The build script compiles HLSL into DXBC in Cargo's `OUT_DIR`; set `PIXSTRIDE_FXC` to
the compiler's full path if SDK discovery fails. No shader compiler runs during normal application use.

```powershell
cargo fmt --all -- --check
cargo clippy --all-targets --locked -- -D warnings
cargo test --locked
cargo build --release --locked
cargo doc --no-deps --locked
cargo run --release
```

With no argument, the program opens an empty canvas with a gray checkerboard. Pass one image path to open
JPEG, PNG, BMP, GIF or animated WebP (multi-frame playback, Space to pause/resume, `.`/`,` single-frame stepping), static WebP, ICO or TIFF; `Ctrl+O` opens the native file dialog, Left/Right navigate the current directory,
`F` selects Fit, and `1` selects 1:1 physical pixels. This branch adds F11 fullscreen toggle and Esc
fullscreen exit, and the everyday navigation and zoom controls: `Home`/`End` jump to the first and last
image, `PageUp`/`PageDown` move ten, `+`/`-` step the zoom by 1.25x around the viewport centre, `0`
resets to Fit, double-click maximizes or restores the window by default, and dropping one image or a folder opens it through
`WM_DROPFILES` (a folder takes the first image in browsing order). The title bar shows
`file | width×height | zoom% | index/total`, omitting any part that is not known yet.
While a GIF is playing, Space pauses it and then `.` steps one frame forward, `,` one frame back
(`WindowAction::FrameStepForward` / `FrameStepBackward`). The UI holds only a **single-slot latest-intent** mailbox
(`PendingState.animation_step`): it stores no frame number, queues nothing, and is cleared on take, so which frame we are on
remains owned solely by the bounded `image::animation` pipeline — there is no second frame queue. Resuming playback or
switching pictures discards an unconsumed intent, and `take_animation_step` also re-checks the paused state; these two
mechanisms are deliberately redundant, and measurement showed that removing either one alone is invisible (the other covers
it) while removing both turns `frame_step_intent_is_a_single_slot_mailbox` red. Forward reuses the current session and releases
exactly one frame (`allow_step` refuses to stack when a credit is already out, so repeated presses cannot raise the in-flight
count); backward must restart a session from the target frame (`worker.seek`), which is why a stepped frame is
**byte-identical** to the same frame from sequential playback — the test starts a separate purely sequential session as the
oracle rather than comparing against internal state. Endpoints clamp instead of wrapping.
`Delete` moves the current picture **to the recycle bin** (`WindowAction::DeleteImage`); it is not a permanent delete.
`SHFileOperationW` is called with `FOF_ALLOWUNDO | FOF_SILENT | FOF_NOCONFIRMATION` (plus `FOF_NOERRORUI`, because the
program reports failures itself in Chinese and a second, modal system dialog would both duplicate the message and stall the
message loop). This key has the strictest gate in the branch: no modifiers and first press only — Ctrl and Shift are left to
the host and auto-repeat is ignored, so holding the key cannot walk a stack of photos into the bin. The order is fixed as
**remove from the listing → quiesce live handles → attempt the shell delete → schedule the new target**; inverting the first
step would make any rescan mid-flight report "the current image was deleted externally", which is misleading. The quiesce
step is not optional: a live animation session (GIF/WebP/APNG) and a running large-picture build hold handles to the source
file, and WIC's own decoder handle grants no delete sharing — measured in `image::recycle_share_tests`, renaming a file over
which an `OnDemand` WIC decoder is still alive fails with `ERROR_SHARING_VIOLATION`. The order itself is encoded in the
injectable executor `window::recycle_with_quiesce` (quiesce → up to 20 attempts, 25 ms apart), so a call site cannot
express "recycle without quiescing"; unit tests observe the ordering through the closures without touching the shell.
The three silence steps themselves now live in one named function, `app::quiesce_delete_target` (generation
invalidation → cancel pending preloads → cancel the animation session), and a pure default-suite test
(`quiesce_delete_target_wires_all_three_silence_steps`) pins that a single call performs all three — the executor test
pins the order, it cannot pin the closure contents. The oversized JPEG/TIFF band scan (`stream::scan_wic_bands`) sits
inside the same boundary: while its `OnDemand` decoder lives, WIC's internal handle also lacks `DELETE`, so a Delete
pressed mid-scan converges through generation invalidation ending the scan at band boundaries plus the 20 × 25 ms
retry window; if one band's `CopyPixels` outlasts that ~500 ms budget, the delete fails safely — the entry is restored
and rescheduled — and no state corrupts.
Session file guards therefore open with `FILE_SHARE_READ | FILE_SHARE_DELETE` (constant `image::SOURCE_SHARE_MODE`), which
still forbids content changes while a handle lives but lets the shell rename or remove the name. After a delete the viewer
lands on the **next** picture, or on the previous one if the last was deleted (never back to the start), and deleting the
only picture enters an explicit empty-directory state. A failed recycle restores the entry in place **and re-schedules the
same picture** (the session was quiesced, so resuming playback is required) so the listing cannot silently lose a file.
The context menu's 移入回收站 item is the same action as the key. The real-shell test
`window::tests::release_recycle_removes_a_synthetic_file_without_abort` is marked `#[ignore]`: **the default `cargo test`
never touches a real file and never writes to the host recycle bin**, and when run explicitly it only handles a synthetic
file that the test itself created. The default suite instead pins the mechanism with same-volume renames of temp files it
created — no recycle bin involved. `show_error` also echoes to stderr, so manual-acceptance console logs keep the code.
A right click opens a context menu (`WM_CONTEXTMENU` through `CreatePopupMenu`/`AppendMenuW`/`TrackPopupMenu`). Its items come
from one table, `menu_commands()`, where each row is a command id, a label and an **existing** `WindowAction`; both the
`WM_COMMAND` route and `TrackPopupMenu`'s return value go through the same `action_for_command` function, so the menu cannot
invent a second set of action semantics — adding an item requires an action that already exists. Ids are derived from the
table position and must be contiguous from 1, which a test pins (a duplicate or a gap turns it red). The implementation uses
`TPM_NONOTIFY | TPM_RETURNCMD` instead of the classic route, because that one needs `SetForegroundWindow` first and would
take the foreground away from whatever the user is working in. `lparam` carries screen coordinates, and a `(0,0)` (the keyboard
Menu key and similar sources) falls back to the real cursor position. Dismissing the menu returns 0 and produces no action.
`N` toggles magnification sampling between bilinear and nearest (`WindowAction::ToggleSampling`). The implementation is a
**second sampler object** (`point_sampler`, differing from the default one only in `Filter`); the creation and binding of the
default sampler are untouched, so switching to nearest cannot alter the default path. The current mode is shown in the title
bar state segment (the Chinese labels 双线性 and 最近邻) because the switch is otherwise silent. Sampling is a display preference and does
**not** reset when the image changes, so comparing pixels across several pictures is not interrupted. Pixel evidence: with a
2×2 source magnified 4×, the two modes differ in 48 of 64 pixels, the bilinear side shows 48 grey levels that do not exist in
the source, the nearest side has zero foreign levels, and at 1:1 the two readbacks are byte-identical across 144 bytes.
`Ctrl+C` puts the currently displayed decoded image on the clipboard as the format set mainstream viewers ship —
`CF_BITMAP`, `CF_DIB` and the registered `"PNG"` format (`WindowAction::CopyImage`). It copies the picture, not a
screenshot: the checkerboard, the zoom and any display mirror are all excluded. The earlier release shipped only a
top-down `CF_DIB`; manual acceptance on 2026-12-09 measured exactly the predicted split — Paint pasted it, QQ refused.
So the DIB now carries the canonical **bottom-up** layout — a 40-byte BITMAPINFOHEADER with positive `biHeight` and rows
flipped on copy; the HBITMAP is a `CreateDIBSection` filled from those same bytes, so the two bitmap formats are
pixel-identical by construction — and the
PNG payload un-premultiplies back to straight alpha, which is what PNG's spec requires (`(c*255 + a/2)/a`, rounding;
fully transparent pixels become `[0,0,0,0]`, opaque pixels pass through unchanged). The DIB itself keeps the decoder's
premultiplied semantics — Windows never defined how a 32-bit CF_DIB alpha should be read, and receivers that actually
want alpha read the PNG format instead. A PNG-encoding failure degrades to the two bitmap formats rather than failing
the copy. When there is nothing to copy (no image up yet, a large picture still building, or the cache having dropped
those pixels) or another program holds the clipboard, an actionable Chinese message appears instead of silently leaving
the previous picture there. The test that really touches the clipboard is marked `#[ignore]`: it reads the `CF_DIB` and
registered `"PNG"` payloads back byte-for-byte and verifies `CF_BITMAP` is present with a non-null handle (the two bitmap
formats carry identical pixels by construction, not by read-back). Its section-building guards — header parse, positive
geometry, payload length, and the `BITMAPINFO` handed to `CreateDIBSection` — are now a pure function
(`window::clipboard_dib_section_info`) pinned by default-suite tests `clipboard_dib_section_info_pins_bottom_up_geometry`
and `clipboard_dib_section_info_rejects_bad_inputs`: **the default `cargo test` never writes to the host clipboard**.
`H` mirrors the current picture along the screen's vertical axis (`WindowAction::FlipHorizontal`), and `R`/`Shift+R`
turn it 90° clockwise / counter-clockwise (`RotateClockwise` / `RotateCounterClockwise`); the context menu offers the
same three actions, so a menu row and its key are one meaning, not two. All three are display-only transforms: nothing
is written to disk, nothing is re-decoded, the texture is untouched, and only how the UV is read changes. `0` resets the
orientation together with any extra zoom and pan, and opening another image returns to the orientation the picture
arrives with, because `Shared::activate_view` takes that start value with the pixel size and treats a new selection as a
fresh view. The ordinary path passes the identity — its pixels already have EXIF baked in — while the tile path passes
the direction stored with the pyramid, so a portrait phone JPEG opens upright and is not spun back to landscape by `0`.
Rotate before a large picture finishes activating and the rotation is still legitimately cleared, which the tile
readback probes have to sequence around.
`ViewOrientation::from_exif` is the single point where an EXIF code becomes a view element, and it returns `None`
outside 1..=8 rather than defaulting a bad code to upright. Keys compose on top of the start value with the existing
`composed(outer = user, inner = current)`, so the result is `user ∘ base`. The other order, `base ∘ user`, draws the
wrong picture, and every older interaction sequence starts from the identity where the two agree — so
`app::interaction_tests::user_keys_compose_over_the_native_direction_not_under_it` starts from EXIF 2, where
`user ∘ base` is 7 and `base ∘ user` is 5.
The full D4 model (signed permutation matrices, the same group as EXIF Orientation 1..=8) lives in
`src/view_transform.rs`. A 90°/270° turn needs more than a reversed rectangle: `VSTile` and `VSTileArray` interpolate
position and uv from the same `corner`, and for those two elements the uv axes must also swap. The constant buffers
therefore carry one extra slot each — `QuadConstants::swap_uv` (48 bytes, up from 32) for a single picture and
`TileInstance::swap_uv` for tiles, which sits in the alignment padding after `slice` so the 48-byte stride does not
move — filled from `ViewOrientation::swaps_axes()`, with the shader interpolating uv from `corner.yx` when it is set.
Before that slot existed, wiring the key up rendered an axis-transposed blend (a texel expected at level 170 measured
173), which is why the key was withheld rather than shipped half-right. Now
`renderer::d3d11::interaction_tests::orientation_reaches_the_screen_as_reordered_pixels` pins six key sequences
(0/90/180/270/360 plus mirror-then-rotate and rotate-then-mirror, which differ because D4 is not abelian) bit-exactly on
all four channels, including the zoom anchor re-checked at 2× with nearest sampling while rotated; and the ignored
release probe `renderer::d3d11::tests::release_tile_rotation_gpu_readback` reads back 34,833 pixels of the tile path at
90° with a client sized to the rotated display, so the expectation contains no centering arithmetic.
`renderer::d3d11::tests::release_tile_exif_orientation_gpu_readback` is the orientation-carrying twin: it generates
1025 × 769 JPEGs with all eight EXIF orientations 1..8, lets the pyramid reach Ready so the native direction is applied, then reads all
four channels back at native, `R`, `H` and `H`-then-`R`, comparing each screen pixel against the already-baked
`decode_wic` frame through per-key definition formulas instead of the matrix under test. Both are now gate steps
(`probe-tile-rotation-gpu-readback` and `probe-tile-exif-gpu-readback`), so neither depends on someone remembering
to run it by hand.
The window remembers its position and size in `state.json` under `%LOCALAPPDATA%\Pixstride`: four integers
(`x`, `y`, `width`, `height`) written by hand instead of through a serialization dependency, so writer and parser stay
one rule. On exit the rectangle comes from `GetWindowPlacement`'s normal-position field, so closing the program while
maximized does not store a fullscreen rectangle. On startup the stored rectangle is clamped back onto the current
virtual desktop with 48 pixels kept visible, which is what makes a window left behind on a detached monitor reachable
again; a size of zero, or one larger than the desktop, is discarded rather than restored. A missing, truncated or
non-numeric file is not an error — startup falls back to the default window position. Test builds neither read nor
write the file, so no probe leaves anything on the host. Ordinary images, GIF and eligible
large-image Tiles (PNG, JPEG, TIFF) share cursor-anchored wheel zoom and left-drag pan. New images retain the mode and
reset extra Zoom/Pan; GIF frame changes retain the view. Resize keeps the image point under the client center. On exit, stdout prints bounded timing samples and cache
counters. The Release executable is `target/release/pixstride.exe`. Feature details and limits are in
[Stage B](stage-b.md) and [Stage C](stage-c.md).

## D3-a1 view regression

From the repository root, use a dedicated directory outside Git for generated fixtures and Tile data.
These probes use synthetic inputs and do not open private stress images:

```powershell
$env:PIXSTRIDE_TEST_ROOT = [IO.Path]::GetFullPath('..\..\logs\pixstride-d3a1\samples')
$env:PIXSTRIDE_TILE_CACHE = [IO.Path]::GetFullPath('..\..\logs\pixstride-d3a1\tile-cache')
cargo test --release --locked release_view_transform_gpu_pixels -- --ignored --nocapture
cargo test --release --locked release_view_transform_input_and_playback -- --ignored --nocapture
cargo test --release --locked release_frame_admission_survives_stale_selection -- --ignored --nocapture
cargo test --release --locked release_animation_prepare -- --ignored --nocapture
cargo test --release --locked release_prepare_gif_poster_samples -- --ignored --nocapture
cargo test --release --locked release_prepare_gui_samples -- --ignored --nocapture
```

The geometry probe reports `pixels_checked=7869`; the input probe reports 120 transform steps with
no additional decode/upload. Generators print their retained output directories. Each animation
measurement probe creates the fixture it needs on demand, so `release_animation_prepare` is a report
rather than a prerequisite, and no probe rewrites a file another probe is decoding; the fixture set
lives under `animation-fixtures/<generator digest>/`, which `release_animation_prepare` prints as
`fixture root`. For manual checks,
open that directory's `partial.gif`, the poster directory's JPEG/PNG/BMP and `wide.png` under the
printed large-image sample directory. Use Ctrl+O to switch between those directories. Keep the dedicated
Tile cache; never point these probes at an existing private cache. Acceptance criteria are in
[D3-a1](stage-d3a1.md#manual-acceptance-and-remaining-limits).

## D3-a2 fullscreen regression

Run each diagnostic in a separate process from the repository root with a dedicated generated-fixture
and cache directory. Do not run an unrestricted ignored-test filter, which also includes private probes.

```powershell
$env:PIXSTRIDE_TEST_ROOT = [IO.Path]::GetFullPath('..\..\logs\pixstride-d3a2\samples')
$env:PIXSTRIDE_TILE_CACHE = [IO.Path]::GetFullPath('..\..\logs\pixstride-d3a2\tile-cache')
cargo test --release --locked release_fullscreen_window_lifecycle -- --ignored --nocapture
cargo test --release --locked release_fullscreen_gpu_pixels -- --ignored --nocapture
cargo test --release --locked release_fullscreen_viewer -- --ignored --nocapture
cargo test --release --locked release_fullscreen_hold_navigation -- --ignored --nocapture
cargo test --release --locked release_fullscreen_gif_hold_navigation -- --ignored --nocapture
cargo test --release --locked release_prepare_fullscreen_samples -- --ignored --nocapture
cargo build --release --locked
& '.\target\release\pixstride.exe' (Join-Path $env:PIXSTRIDE_TEST_ROOT 'fullscreen-gui\infinite.gif')
```

The generator retains JPEG/PNG/BMP, finite/infinite GIF and a synthetic 20000×65 Tile PNG in
`fullscreen-gui`. Use Ctrl+O to select those files. Keep the generated cache separate from private data.
The owner reports normal operation in the exercised fullscreen cases and passed all five progress
checks. Uncovered monitor/DPI scenarios remain unverified; see the
[D3-a2 acceptance record](stage-d3a2.md#windows-manual-acceptance-and-remaining-coverage).

## Run the current checks

Use Git and Python 3.11 or later. No Python package installation is required. From the repository root:

```sh
python -B scripts/check_docs.py
python -B -m unittest discover -s scripts/tests
```

The checker examines tracked and non-ignored candidate files, including tracked files that later became
ignored. It checks Markdown structure, local links/fragments, bilingual entries/revisions/shared literals,
file size and known private-path/credential patterns. Diagnostics do not echo matched secrets.
Images up to 1 MiB may be included in `assets/` and `tests/fixtures/` after manual provenance, privacy,
and license review. The checker bounds their file size without decoding or scanning binary metadata;
images elsewhere, private data, generated-large files, and caches are not public inputs.

Prose checks understand fenced/indented code, inline code, link destinations, API identifiers, quoted
rewrite examples, and HTML comments. Chinese spacing/punctuation, suspicious terminology spelling and
selected filler phrases are advisory. Review the sentence instead of replacing words mechanically.
Privacy checks still inspect code and comments. This is a documented GFM subset, not a complete parser
or secret scanner; unusual constructs need manual review.

External links are opt-in:

```sh
python -B scripts/check_docs.py --external-links
```

The network check validates HTTP(S) reachability, not external page fragments or technical claims.
Definite 404/410 responses fail; authentication/rate limits, timeouts and blocked requests need review.
Use normal CI for deterministic local checks; run the optional network step manually when useful.

Tests use temporary files only. Set `PIXSTRIDE_DOC_TEST_ROOT` to an existing repository-external folder
if the platform's default temporary directory is unsuitable. Keep reports outside the repository.
The `-B` option avoids Python bytecode output in the working tree.

## Unattended verification gate

Run the whole gate through one entry point:

```powershell
pwsh7 scripts/gate_nofocus.ps1
```

`scripts/gate_nofocus.ps1` holds `LSFW_LOCK` for the duration of the run and starts
`scripts/verify_pr.ps1` as a child process, so probe windows cannot move the foreground away from the
user's application. Windows may still flash briefly in the Z order, but keyboard focus stays where the
user put it; the lock is released when the process exits. Pass `-SkipReleaseProbes` to run the static and
test steps only. `scripts/verify_pr.ps1` remains usable on its own when no foreground protection is
needed.

The gate has 23 steps: `cargo-fmt`, `cargo-clippy`, `cargo-test`, `docs-check`, `docs-tests`,
`cargo-build-release`, and seventeen Release probes (`probe-a1-recovery`, `probe-a1-unattended-viewer`,
`probe-tile-gpu-readback`, `probe-checker-background-gpu-pixels`, `probe-view-transform-gpu-pixels`,
`probe-fullscreen-gpu-pixels`, `probe-fullscreen-viewer`, `probe-tile-rotation-gpu-readback`,
`probe-tile-jpeg-gpu-readback`, `probe-tile-exif-gpu-readback`, `probe-webp-gpu-frames`,
`probe-webp-animation-memory`, `probe-apng-animation-memory`, `probe-apng-gpu-frames`,
`probe-streaming-memory`, `probe-wic-band-memory`, `probe-jump-resize`). The last one joined with the
resizable jump dialog: it resizes a real dialog through four sizes and reads every control back, and the
gate only pins the three readings that cannot drift with DPI or the message font - all ten controls found
at every size, a list height that strictly increases, and the bottom row moving down with the window. Six of them joined the previous round, so the tile
rotation, large-JPEG and animated-WebP readbacks that used to be manual-only now fail the gate on their
own; this round adds the two APNG probes, closing the "about 2,100 lines of APNG code have zero gate
coverage" gap recorded as P5-REVIEW-C1, plus `probe-streaming-memory` — admitted only after it was
rewritten. The old version measured the difference of a child process's `PeakWorkingSet64` across two
heights, a **whole-process** metric whose run-to-run variance was near 90% (recorded by the P4 review),
so putting it in the unattended gate would be installing a machine that turns red at random. The rewrite
reads the product's own `owned_row_bytes` (the row-batch pool plus one premultiplied row buffer; same
process, deterministic, recomputable), stable byte-for-byte across three rounds (`4161536 → 12615680`).
Before being admitted, each candidate ran three rounds with identical readings; they write only into the
run directory and none of them touches the host clipboard or recycle bin, which stay `#[ignore]` and
outside the gate by the owner's standing rule.

A probe step is not accepted on `test result: ok` alone. Every one of the probes also has to print the
fields that carry the claim, checked by name: the rotation probe must show `orientation=90CW`,
`uv_axis_swap=shader` and a `blended=… passed` line; the JPEG tile probe needs four tiers each with
`worst_delta=0 bad_channels=0` (all four channels compared, not one byte); the EXIF tile probe needs
thirty-two `worst_delta=0` tiers (all eight EXIF codes, because 5 and 7 are the only ones where axis exchange
and mirroring are set at the same time) **and** at least one native tier where `swap=true` comes from the source
orientation rather than a key press; the WebP GPU probe needs `exact_pixels=96`, `exact_pixels=24` and
two `credit_peak=2 final_credits=0` lines; the WebP memory probe needs `credit_peak=2`, `queued_peak=2`
and `final_credits=0`; the APNG memory probe needs three `credit_peak=2` and three `final_credits=0`,
plus one `animation_peak` per case (medium `2097152`, medium-previous `2621440`, large `33554432`) —
medium and medium-previous are the same canvas and frame count, differing only in `DISPOSE_OP_PREVIOUS`,
so the `524288` gap in `animation_peak` is exactly one whole canvas and proves the restore snapshot is
charged, not free; the APNG GPU probe needs `exact_pixels=24`, `exact_pixels=48`, two
`credit_peak=2 final_credits=0` and two `transparent_pixels` readings (both fixtures must show an alpha-0
pixel, one from a SOURCE wipe and one from a BACKGROUND restore); the row-batch memory probe needs two
deterministic readings `owned_row_bytes=4161536` and `owned_row_bytes=12615680` (the latter, once the
batch-row ceiling binds, is still under a tenth of that 134,217,728-byte full frame); and the band-memory
probe needs `full_frame_bytes=37748736` plus three `peak_working_set` readings whose maximum stays below
half of that frame. That last bound is stated as a ceiling on a **whole-process** metric on purpose: peak
working set includes the test binary's own footprint, so the gate reads it as "no full frame is
materialised", never as "this path costs exactly this much". `scripts/tests/test_gate_contract.py`
pins the step list, the `-RequireTested` guard on every probe step, and these printed patterns, so
renaming a step or dropping an evidence check goes red even when the gate itself still prints 22/22.

The checkerboard probe is not just run and
trusted: the step also requires its printed evidence (`exact_pixels` at least 20000, a non-empty
`pan_invariant` list, `zoom2_pan32_identical=true`, `resize_overlap_identical=true`, and a measured
32x32 cell at 100, 150 and 200 percent). Before that step existed the board's invariants were only
checked when someone ran the probe by hand, so removing the background draw or re-coupling it to the
view could not fail the gate. It creates a GUID-named run directory outside the repository, points
`PIXSTRIDE_TEST_ROOT` and `PIXSTRIDE_TILE_CACHE` at it, clears `PIXSTRIDE_STRESS_IMAGE` and
`PIXSTRIDE_APPROVED_LARGE_CACHE`, keeps a per-step log plus `verify-report.json`, and restores the
environment on exit. The verification root may not be inside the repository or contain reparse points.

Two defects in the gate were fixed in this round. The first decides how much weight an older green run
carries: `probe-view-transform-gpu-pixels` and `probe-fullscreen-gpu-pixels` named `renderer::view_tests::*`,
a module path that does not exist, and because `cargo test` exits successfully when a filter matches nothing,
both steps reported PASS while executing zero cases. The paths now name `renderer::d3d11::view_tests::*`, and
a `RequireTested` guard fails the gate outright when a Release probe runs no test. The second defect was the
foreground: viewer probes run the real start path, and `show_main_window` used `SW_SHOW`, activating the probe
window on the user's desktop. Under `cfg(test)` it now shows with `SW_SHOWNOACTIVATE`, the production
executable is unchanged, and the gate holds `LSFW_LOCK` for the whole run.

## Performance measurement levers

`scripts/bench_perf.ps1` runs the synthetic suite in deterministic multi-round order and can store or
compare a JSON baseline with `-SaveBaseline` / `-CompareBaseline`. Inputs are generated under a root
outside the repository; the private extreme sample is never an input.

`scripts/bench_cold_start.ps1` measures cold-start first-frame latency by starting the real Release
executable as a separate process, opening a generated small image, and timing the process anchor through
the first content `Present` return over repeated runs. The in-application timeline is gated by
`PIXSTRIDE_COLD_START_PROBE`: when set, the app writes 21 marks as `COLDSTART key=value` lines covering
device creation, Swap Chain, identity read, GPU probe, decode, upload, and first Present; when unset, the
probe is inert and normal runs are unaffected. The script supports alternating two executables in one
session, a stdout-sink control, and a sensitivity check that confirms the metric can distinguish workloads.

Two measured results from that lever, on this machine, single samples of the recorded runs: run-to-run
noise is about ±8.8 ms, and `D3D11CreateDevice` accounts for 91.2% of the cold-start total. A 25–40 ms
cold-start goal was carried in the round's handoff list. That goal assumed application-side trimming
dominates first-frame latency; the measurement does not support the assumption, and no 25–40 ms result was
achieved. This round's actual startup change is narrower and is a result: a cache that has never been warm
skips the GPU-cache probe whose answer is necessarily a miss
(`Shared::gpu_cache_ever_warm`, set once by the Render Thread on its first `image_cache` insert and never
cleared), which removes one UI → Render → UI round trip ahead of decode on the first image.

A build-script freshness defect drove one guard. When `build.rs` is judged fresh and skipped, which
happened when worktrees shared a `target` directory, the embedded DXBC could be older than the HLSL source:
GPU readback then reported the old shader while every source-level assertion stayed green. `build.rs` now
writes an FNV-1a 64-bit digest of the shader source next to the compiled output, and a test recomputes the
digest and compares. If the build script did not re-run, the two values disagree and the test fails. The
guard then gained a second comparison, because comparing only those two turned out to be escapable: restoring
an edited shader with its original mtime makes cargo consider everything fresh, so `include_str!` and the
digest file move together and stay consistent while both describe a source that is no longer on disk. The
test therefore also reads the file at run time and fails if the compiled-in copy differs from it. Both
failure directions were reproduced by hand. The two copies of `fnv1a64`, in `build.rs` and `src/checker.rs`,
must stay byte-identical.

## Synthetic performance suite results

These values come from `scripts/bench_perf.ps1` at Head `117c20e` against the stored `baseline-trunk.json`:
p50 per workload on the same host, generated fixtures only. The last column divides the stored trunk median
by this round's median, so a value below 1.00× marks a row worth investigating.

Read the table as what it is: one pass of a non-paired regression screen, not an experiment. Two rows moved
between rounds with no change to the code they measure, `decode_1080p_png_total` from 0.94× to 0.98× and
`decode_1080p_bmp_total` from 1.25× to 1.37×, so a single ratio carries noise of that order. Any claim that
one specific change caused a row therefore needs a same-session paired A/B, which is how the two warm-pan
rows below were settled, and the branch rule is to measure rather than to quote a stored baseline.

| Workload | p50 (µs) | Relative to trunk |
| --- | --- | --- |
| `large_build_4097x2049_total` | 347,471 | 3.37× |
| `large_build_4097x2049` write stage | 9,103 | 89.48× (91 calls) |
| `large_build_4097x2049` visitor stage | 13,952 | 59.94× |
| `large_build_8193x4097_total` | 1,398,958 | 3.32× |
| `large_build_8193x4097` write stage | 36,694 | 95.87× (284 calls) |
| `decode_1080p_jpg_exif6_total` | 14,178 | 1,184.69× (trunk 16,796,553) |
| `decode_1080p_png_total` | 3,836 | 0.98× |
| `decode_1080p_bmp_total` | 2,982 | 1.37× |
| `tile_pan_0ms_cold_pan` | 3,963 | 1.80× |
| `tile_pan_20ms_cold_pan` | 24,339 | 3.54× |
| `tile_pan_0ms_gpu_reuse_pan` | 136 | 0.82× |
| `tile_pan_20ms_gpu_reuse_pan` | 128 | 0.77× |

Both warm GPU-reuse pan rows are still below trunk, at 136 µs (0.82×) and 128 µs (0.77×), and are recorded as
such. The explanation previously written next to them — the transparency checkerboard's extra full-screen
`Draw(3)` — has now been measured and does not hold. A paired A/B on one binary, with the background draw
switched off through a temporary environment gate, moved the metric by −4 µs at a 0 ms read delay (median of
12 pairs, sign split 5/12) and by −22 µs at 20 ms (10 pairs, 3/10), against a per-pair spread of ±50 µs.
Deleting the draw changes nothing measurable, so it cannot be the cause of a gap of this size, and no
"skip the background when an opaque image covers the viewport" optimisation was added: the probe's own
synthetic fixture is one third semi-transparent, so the checkerboard is visible there, and the gate condition
would not be met even if the draw were expensive. The gap stays open as an unattributed observation.

`decode_1080p_png_total` at 0.98× is likewise below trunk. This round recorded no controlled attribution for
it, so it stays a measured shortfall rather than an explained one.

Sample counts, per-run ranges, and the workload definitions live in the harness output, which is kept
outside the repository. The suite is a regression screen on generated inputs: it does not measure the
private extreme sample, does not isolate OS/driver caches or desktop scheduling, and does not establish
displayed-frame or Input-to-Photon latency. The 48000 × 32000 measurements are recorded separately in
[Stage C](stage-c.md#re-measured-extreme-sample-build).

## Verified local toolchain and limits

The current validation environment has Rust/Cargo 1.96.0, target `x86_64-pc-windows-msvc`, Visual Studio
Build Tools 2022 with MSVC 14.44, and Windows SDK 10.0.26100.0. The project pins `windows` 0.62.2 and
uses `anyhow` 1.0.104. `Cargo.lock` records the resolved dependency graph. The Release build compiles six
HLSL entries from `shaders/test_pattern.hlsl` with the SDK's FXC: the Stage A vertex/pixel pair, the Stage C
Tile vertex entry, the Tile atlas instanced pair `VSTileArray`/`PSTile` at `vs_4_1`/`ps_4_1`, and the
transparency background `PSChecker`. No shader compiler runs during normal application use.

A project-owner manual Release run on an NVIDIA GeForce RTX 4080 SUPER using the Hardware Driver at
Feature Level 11.1 confirmed the generated Stage A checkerboard test texture, Left/Right texture switching,
maximize/minimize/restore, repeated resize, and Alt+F4 shutdown. That Stage A texture is a different thing
from the [viewer transparency background](stage-d3a1.md#viewer-transparency-background). The owner recorded
D3D11 initialization at 183.236 ms and device creation at 177.742 ms. See [Stage A verification](stage-a.md) for the full timings and their limits.
Cold-start first-frame latency is no longer only a hand-read figure: `scripts/bench_cold_start.ps1` repeats
the real process start and reports the measured noise, as described in
[Performance measurement levers](#performance-measurement-levers). Controlled warm/cold startup comparisons
across versions, Input-to-Photon, Device Lost stress, and long-duration stability remain unverified.
Compilation alone does not establish GUI behavior.

The earlier environment probe's debug-device creation returned `0x887A002D` (missing SDK debug
component). The current application does not request the D3D11 debug layer. Installing Graphics Tools
may require administrator permission and needs separate approval. PresentMon 2.6.0's CLI help, official
digest, and signature were previously verified locally; live capture and WPA trace analysis remain
unverified. Raw probe logs stay outside the repository.

Use [Rust's Windows MSVC guidance](https://doc.rust-lang.org/rustc/platform-support/windows-msvc.html),
[windows-rs](https://github.com/microsoft/windows-rs),
[Microsoft Graphics Tools guidance](https://learn.microsoft.com/en-us/windows/ai/directml/dml-debug-layer),
[WPA](https://learn.microsoft.com/en-us/windows-hardware/test/wpt/windows-performance-analyzer), and
[PresentMon](https://github.com/GameTechDev/PresentMon) as installation/research sources.

## CI and performance validation

The `Rust` workflow uses a Windows runner and a `rust` job. It runs formatting, Clippy, tests, Release
build, and Rustdoc with the checked-in lockfile. The workflow has read-only repository permissions and
does not publish releases. This task did not change required status checks or repository protection.

Application timings use `std::time::Instant` and retain at most 4096 recent samples per category.
Percentiles use nearest rank. Startup ends at `CreateWindowExW` return, not first display. `Present`
duration is not display latency. Use PresentMon/ETW for displayed-frame events and an external method
for Input-to-Photon measurement. See [Stage A verification](stage-a.md), [Stage B](stage-b.md), [Stage C](stage-c.md), [architecture](architecture.md),
and [maintenance](maintenance.md) for the current implementation and limits.
