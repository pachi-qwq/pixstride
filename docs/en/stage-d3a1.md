[English](stage-d3a1.md) | [简体中文](../zh-CN/stage-d3a1.md)

<!-- doc-id: view-transform; revision: 7; status: view-transform-merged -->

# D3-a1: shared zoom, pan and view geometry

D3-a1 is merged through [PR #10](https://github.com/pachi-qwq/pixstride/pull/10), Squash Commit
`614ce9fcf2303b8b9ea3266c096c4c921b0a6948`. Ordinary images, GIF posters/frames and large-PNG Tiles
share the geometry described below. The project owner reported all 10/10 Windows manual checks passed.
This page retains the original validation, controlled performance data and limits.

## Original defect and implementation boundary

At baseline `751023f06d255427614db837fb68f227e80676a4`, `RenderSnapshot` carries `zoom` and `pan`,
but ordinary `Renderer::draw` calls `fit_viewport` with only dimensions and mode. Its centered
Viewport ignores those two fields. GIF playback uses the same ordinary draw path. In contrast,
`large::view::pieces` consumes both fields through its own scale/offset formulas.
Wheel input already retains fractional Delta, but it does not read the cursor position.

`src/view_transform.rs` now holds the pure f64 `ViewTransform`. The ordinary renderer reuses the existing
Tile Quad shader with one 32-byte constant buffer and a full-client D3D11 Viewport. It clips the
image rectangle and matching UVs before converting to f32 NDC, so negative pan or very large
image coordinates never become an invalid D3D11 Viewport. Tile selection uses the same transform,
while retaining its LOD, gutters, fallback, bounded requests and disk format.

## Coordinates and view rules

Source coordinates describe pixel boundaries: `[0, width] × [0, height]`. Pixel centers are at
`(x + 0.5, y + 0.5)`. Client coordinates are physical pixels. EXIF uses the decoded, oriented
dimensions; GIF uses the Logical Screen; Tiles always use the original image dimensions.

| State | Rule |
|---|---|
| Fit base | `min(client_width / image_width, client_height / image_height)`; fits the whole image and may enlarge small images. |
| NativePixels base | 1.0, independent of display DPI. At reset, boundaries are integer-aligned; an odd spare pixel stays on the right/bottom. |
| Effective scale | Base multiplied by extra Zoom, whose unchanged range is 0.01–64. Fit itself is not clamped to that range. |
| Pan | Translation in physical client pixels, applied after scaling. No image-edge clamp; F/1 recenters. A ±10^15 numerical guard prevents unlimited accumulation. |
| Invalid geometry | Zero sizes, non-finite values and invalid zoom return `None`; drawing/Tile selection skips invalid geometry. |
| F / 1 | Select mode, reset extra Zoom/Pan, stop the current drag. |
| New image | Keep mode; reset extra Zoom/Pan when the new image/preview is accepted. During loading, the old image keeps its view. |
| GIF frame/Loop | Keep view, selection Generation and Session; geometry input does not restart playback. |
| Resize | Recompute Fit base and keep the source point under the previous client center under the new center. |
| Minimize | Retain the last nonzero client size. Restoring the same size preserves pan exactly. |

The transform is `p = offset + u × scale`. Wheel zoom first finds `u = (p − offset) / scale`,
then computes `new_offset = p − u × new_scale`. The actual clamped new scale determines Pan;
scrolling farther at a limit does not move the image. The same rule applies over blank space.
Fractional pan after anchored zoom can place pixel boundaries between client pixels; pressing `1`
restores integer alignment and one source pixel per physical client pixel.

Win32 wheel coordinates are signed screen coordinates. `window.rs` sign-extends both components,
uses `ScreenToClient`, and applies `1.2^(Delta/120)` without dropping sub-120 Delta. Left-drag
remains the pan gesture. Capture loss, focus loss, cancellation, DPI migration, F/1, a file switch,
or closing clears the drag origin. See Microsoft's [WM_MOUSEWHEEL](https://learn.microsoft.com/en-us/windows/win32/inputdev/wm-mousewheel)
and [ScreenToClient](https://learn.microsoft.com/en-us/windows/win32/api/winuser/nf-winuser-screentoclient) contracts.

## State and resource ownership

`Shared::activate_view` acknowledges the accepted Generation and final dimensions under the existing
pending-state mutex. It reuses the navigation watermark and progress range, rejects stale candidates,
and returns the latest snapshot to avoid restoring old input after an upload. It transfers only
dimensions; UI math performs no file I/O and never receives COM resources. GIF frame updates do not
call this method. Static GPU cache hits use it without decoding or uploading the image again.

The existing Render Thread still owns every D3D11 object. Geometry updates only change Quad constants;
they do not replace the current SRV or introduce a new worker, timer or render loop. Ordinary-image
limits remain 256 MiB per image and shared CPU/GPU limits remain 512 MiB each. Animation still uses
256 MiB CPU and 128 MiB GPU subquotas within those totals. Stage C budgets and cache format are unchanged
*by this change*: the view work touched neither. Later work in this repository did change the Stage C disk
layout, and [Stage C](stage-c.md#c2-disk-pyramid) is the authority for the current format. The fixed 32-byte
pipeline buffer is not an image-payload allocation.

## Presentation during a continuous pan gesture

The two-buffer Flip Discard Swap Chain, the frame-latency waitable object, and maximum frame latency 1 were
already in place before this round; nothing about them is new. What changed is which `Present` arguments a
frame uses.

At creation the renderer queries `DXGI_FEATURE_PRESENT_ALLOW_TEARING`. When the factory reports support, the
Swap Chain is created with `DXGI_SWAP_CHAIN_FLAG_ALLOW_TEARING`, and `ResizeBuffers` re-passes the negotiated
creation flags so the waitable-object and tearing bits survive a resize. A frame inside a continuous pan
gesture then calls `Present(0, DXGI_PRESENT_ALLOW_TEARING)`. Every other frame still calls `Present(1, 0)`, so
zoom, image switching, GIF scheduling, and the first frame present at vsync. The gesture test is a pure
predicate: tearing must be supported, a previous content `Present` must exist, the Snapshot sequence must have
advanced, `pan` must have changed since that Present, and no more than `PAN_GESTURE_GAP` (100 ms, about a 10 fps
floor) may have elapsed. When the movement stops, the next change is discrete and returns to vsync. Where
tearing was not negotiated the flag is never passed, because passing it without support returns
`DXGI_ERROR_INVALID_CALL`, and presentation is identical to the previous behaviour. The run's negotiation
result is printed as `DXGI tearing negotiation: supported=...`.

The gain is one blanking interval. With a waitable object at maximum frame latency 1, a vsync-presented change
can wait up to one vblank between input and photons. While the image is moving a tear is not visible, so
presenting out of vsync removes that wait. This is a negotiated option, not a guarantee: this round measured no
displayed-frame timing and no Input-to-Photon latency, and `Present` return remains an application-side event.

## Viewer transparency background

Transparent client regions used to be cleared to a single solid color, so a pan or zoom over them gave no
visual feedback. The renderer now fills the viewport with a checkerboard before any content is drawn: one
full-screen triangle through `PSChecker`, no texture, no SRV or sampler change and no constant buffer, in two
dark grays (`#262626` and `#2e2e2e`) so the pattern does not compete with the image for contrast. The clear
color is the dark checker level, so no frame can expose undefined content.

The cell is a constant 32 screen pixels (`CHECKER_CELL_SCREEN_PX`) anchored at the top-left corner of the
client area, and the shader reads nothing except `SV_Position`: panning does not shift the pattern and zooming
does not scale it. The board only answers "this pixel is transparent"; it deliberately does not track the
view. That is the final semantics, and every step to it was measured rather than argued: the first version
anchored the pattern to image space and measured 32 screen pixels at 100% against 64 at 200%, i.e. cells grew
with zoom, so it was replaced by a fixed screen-space size that still followed the pan; the remaining pan
coupling was then dropped as well, because a checkerboard that moves with the image competes with the image.
Removing the coupling removed code rather than adding it — `CheckerAffine`, its `cbuffer`, the buffer, the
per-frame `UpdateSubresource` and the "geometry is invalid, fall back to a solid clear" branch are all gone,
the three touched files lost 147 lines net, 106 of them implementation and 41 test, and the background draw
is now unconditional. The accepted cost
is that the checkerboard is no longer a feedback channel for pan or zoom at all; the image's own motion and
scaling carry that signal.

The background is drawn, not baked. Transparent areas of a GIF keep alpha 0 and are composited over the
checkerboard on the GPU, and `CanvasBackground::Viewer` is the composition state that means “leave this to
the viewer background”: it must not carry a solid color. The Logical Screen background, the GIF transparent index,
and this viewer background remain three separate concepts, as [D1-b1](stage-d1b1.md) already states. The CPU
reference formula in `src/checker.rs` mirrors the shader so readback tests do not each keep a private copy,
and assertions pin the HLSL constants to the Rust ones and forbid any view quantity from re-entering
`PSChecker`. GPU readback over a 200 × 120 viewport is byte-identical after pans of (32, 0), (0, 32),
(37, −11) and (1000, −987.5), after 100% / 150% / 200% zoom (whose view offsets all differ), and after a
resize to 164 × 100; the cell boundaries stay on multiples of 32 from the client origin. What the draw costs
was measured by a paired A/B on the same binary: skipping it entirely moved warm GPU-reuse pan by −4 µs at a
0 ms read delay and by −22 µs at 20 ms, against a per-pair spread of ±50 µs, so this extra `Draw(3)` is not
the cause of the warm-pan gap recorded in
[development](development.md#synthetic-performance-suite-results).

## Verification evidence

Automated tests use generated public-safe fixtures and actual Windows WIC/D3D11 resources. They do
not read the private extreme PNG or its cache, and hidden-window tests are not manual acceptance.

| Check | Evidence |
|---|---|
| Pure geometry | Fit/native, oriented non-square sizes, corners, pan, internal/external cursor anchors, fractional Delta, limits, resize and 2,000 zoom round trips. Coordinate tolerance is 10^-7 pixels. |
| Selection state | Same-image acknowledgment keeps view; new accepted/progress images reset it; old Generation cannot reset newer geometry. Minimize/restore and physical-client size changes preserve the observed center. |
| GPU geometry | 7,869 render-target pixels checked against independent bilinear/alpha formulas: six ordinary view cases and ten WIC-composed GIF frames over two passes. Channel tolerance is two RGBA8 units. SRV identity and texture payload remain unchanged. |
| Win32 integration | Negative screen coordinates, Delta 15, left drag and capture/focus cancellation, six ordinary/GIF/Tile selections, GIF Loop/pause/resume, minimize/dialog flags, and 120 transform steps. Those steps add no WIC CopyPixels or image texture upload; a gated 220 ms static-idle observation adds no Present or render wake. |
| Existing paths | All 17 selected Release probes pass, covering EXIF, GIF poster/playback/Delay/Loop/Credit, stale results, cache hits, navigation, synthetic large PNG, Tile seams and shutdown. Tile GPU readback checks another 17,425 pixels. |

The first GPU probe incorrectly interpreted the initial HWND-sized back buffer using the requested
test width. Explicit buffer-size synchronization corrected the probe; the pixel oracle and tolerance
were unchanged. This was a probe setup failure, not evidence of a driver defect.

Long-hold regression also exposed an existing presentation-wait defect on both this branch and the
unchanged baseline. A timeout snapshot showed Generation 31 accepted and uploaded while the last
Present remained at 25–27. If a candidate became stale after consuming a DXGI frame-availability
notification, skipping Present discarded that admission and the next image could wait indefinitely.
The Render Thread now retains one acquired admission until Present. Work notifications remain
higher priority, and idle still waits indefinitely. A deterministic unsignaled-event test and 20
consecutive slow-decode hold runs pass. No timeout was enlarged. This admission is not a GPU fence;
see [GetFrameLatencyWaitableObject](https://learn.microsoft.com/en-us/windows/win32/api/dxgi1_3/nf-dxgi1_3-idxgiswapchain2-getframelatencywaitableobject).

## Controlled Release measurements

The same machine (RTX 4080 SUPER, Feature Level 11.1, Rust 1.96.0) alternated baseline and branch
processes three times for each workload. Both used `--release --locked`, identical generated
fixtures and the same input sequence. Entries below are ranges of per-run P50/P95, not pooled
percentiles. OS/driver caches and desktop scheduling were not isolated.

| Workload / metric | Samples per run | Baseline P50 / P95 (ms) | Branch P50 / P95 (ms) |
|---|---|---|---|
| Static GPU hit, selection → Present return | 110 | 0.300–0.322 / 5.787–5.917 | 0.279–0.342 / 6.311–6.816 |
| Static CPU hit, selection → Present return | 100 | 0.480–0.491 / 5.380–6.694 | 0.440–0.518 / 5.383–6.714 |
| Partial-frame GIF Deadline Lateness | 60 | 7.401–8.112 / 14.279–14.673 | 7.385–8.208 / 14.241–15.016 |
| Medium GIF Deadline Lateness | 60 | 6.270–7.983 / 14.268–14.803 | 7.107–7.836 / 14.649–14.789 |
| Partial-frame GIF GPU upload submission | 60 | 0.049 / 0.067–0.072 | 0.049–0.053 / 0.063–0.083 |

The static GPU-hit P95 is 0.394–0.905 ms higher in paired runs; three runs do not establish
its cause. Static command preparation P95 rises from 6–8 to 8–10 µs. Cache-hit assertions still confirm
no repeated WIC decode. GIF profiles report no Underflow/failure and retain bounded output/resources.
These results support functional regression coverage, not a latency improvement claim.

The separate 8193 × 4097 Tile probe traverses five positions twice. Its five warm GPU-hit viewports
complete at 113/123 µs P50/P95 without additional Tile reads/uploads. Peak Tile CPU residency is
63,197,532 bytes and GPU payload 93,206,000 bytes, within existing limits. This run includes a cold
build and is not a strict comparison with historical Stage C timings.

This round's synthetic pan comparison, cold pan included, is recorded with its warm GPU-reuse regression in
[development](development.md#synthetic-performance-suite-results). The real-sample 53-viewport pan figure was
not re-measured after these changes, so neither the historical 4.433 ms P50 nor the sub-1.5 ms target is
updated here; [Stage C](stage-c.md#re-measured-extreme-sample-build) states that boundary.

## Static GPU-hit latency follow-up

The five paired untraced runs did not reproduce a consistent D3-a1 increase ([Issue #11](https://github.com/pachi-qwq/pixstride/issues/11)).
The paired D3-a1 minus baseline P95 differences were +275, +2, −604, +124, and −162 µs.
The original comparison above remains a separate observation.

The retest used the same RTX 4080 SUPER and D3D11 Feature Level 11.1. Each run started a fresh
Release process with generated BMPs, warmed its GPU cache, then measured 110 GPU-hit selections.
Cold startup is excluded from this selection metric. Build order rotated across the baseline
`751023f`, D3-a1 `614ce9f`, and current code `70c9ade`. Both historical builds used
`SW_SHOWNOACTIVATE`. The original probe used the default window show behavior. Its
foreground state, refresh rate, and desktop scheduling were not logged.

| Untraced build | P50 range (µs) | P95 range (µs) | Median run P95 (µs) |
|---|---:|---:|---:|
| `751023f` | 312–350 | 6397–6859 | 6650 |
| `614ce9f` | 318–369 | 6252–6697 | 6652 |
| `70c9ade` | 285–944 | 6497–6771 | 6679 |

Two additional historical builds logged monotonic timestamps by selection Generation. Each ran
five times in alternating order with 110 complete records per run. The table gives the ranges
of each run's nearest-rank P50 and P95 in µs.

| Stage | `751023f` P50 / P95 | `614ce9f` P50 / P95 |
|---|---:|---:|
| Selection start to UI publication | 151–177 / 257–356 | 165–190 / 270–409 |
| UI publication to Render Thread wake return | 6–7 / 9–12 | 6–7 / 10–12 |
| Render Thread wake to accepted work | 5 / 7–9 | 5 / 8–10 |
| Accepted work to draw start | 2–3 / 5972–6754 | 3 / 6329–6602 |
| DXGI wait that returned FrameReady | 1 / 5970–6752 | 1 / 6326–6599 |
| Draw start to Present call | 4 / 6–7 | 4–5 / 7–10 |
| Present call to post-Present sample | 71–78 / 110–174 | 73–85 / 108–171 |
| Selection start to post-Present sample | 318–338 / 6379–7004 | 330–356 / 6647–6919 |

The post-Present sample is taken after return and the success check, at the existing Present metric site.
The DXGI row is part of accepted-work-to-draw. The wait records the kernel call that returned
FrameReady. A retained admission skips waiting for a new FrameReady signal. Its nonblocking
check remains in the pre-draw interval.
Across 30 tail selections per build, the median DXGI wait share was 95.6% on the baseline and
95.9% on D3-a1. This locates the retest's tail. It leaves the cause of the original difference open.
With tracing, the median run P95 shifted by −35 µs and +93 µs respectively. Those differences also
include run-to-run variation, so they give no fixed estimate of trace overhead.

[Per-run data](../../scripts/issue-11/measurements.tsv) includes both series. Use fresh checkouts and
apply the matching test-only patch for [the baseline](../../scripts/issue-11/751023f.patch) or
[D3-a1](../../scripts/issue-11/614ce9f.patch). For the untraced series, apply only
`src/window.rs` from each patch with `git apply --include=src/window.rs <patch>`.
Set `PIXSTRIDE_TEST_ROOT` to a writable directory outside the checkout and run:

```powershell
cargo test --release --locked app::tests::release_navigation_cache_probe -- --exact --ignored --nocapture
```

Interleave fresh processes on the same display. For the next experiment, alternate default
window show and no activation on each revision. Record actual foreground state, refresh rate, and
occlusion. Separate held admission from new FrameReady waits in every trace. This tests whether
the old difference depends on window state.

The current probe checks that 100 warmed selections issue no repeated WIC decode or texture
upload. The separate DXGI admission and long-hold probes cover stale selection rejection, retained
admission, and progress. The static-idle probe checks that no periodic Present or render wake occurs.
The follow-up changes only test code and evidence. Timing ends at the app-side Present return.

## Manual acceptance and remaining limits

The project owner confirmed that all ten checklist items behaved normally: **10/10 passed**.
These are owner-provided Windows desktop observations, not new automated measurements or pixel-level proofs:

1. Zoom/pan ordinary JPEG, PNG and BMP with the wheel and left drag.
2. Keep a chosen detail under the cursor while zooming in/out, including blank-space anchors.
3. Alternate F/1; check 100% pixel mapping at 100%, 150% and 200% DPI.
4. Navigate different dimensions/aspect ratios; retain mode and reset extra view on the accepted image.
5. Zoom/pan a playing GIF; check its Logical Screen remains stable.
6. Pause/resume and let a GIF loop; verify the view does not jump.
7. Use a generated Tile PNG; inspect its four corners, center and seams at Fit/100% and other scales.
8. Resize, minimize/restore, Alt+Tab and move between monitors/DPI settings.
9. Hold/reverse navigation, Ctrl+O/cancel, lose capture during dragging, and close while loading.
10. Leave a static image idle; confirm no sustained abnormal CPU use or periodic refresh.

The specific monitor/DPI combinations were not separately recorded. Full coverage of display/DPI
combinations, extreme physical input devices and long-duration stability remains unverified.
Free pan can move an image completely outside the window; F/1 recovers it. WIC cancellation,
Device Lost recovery, resource-exhaustion and Stage C first-build/viewport-tail limits remain as documented.
All timings are application-side; Present return is not screen completion or Input-to-Photon.

`release_view_transform_gpu_pixels` and `release_view_transform_input_and_playback` use
`PIXSTRIDE_TEST_ROOT` for generated inputs. Reproduction commands and fixture locations are in
[development](development.md#d3-a1-view-regression).
