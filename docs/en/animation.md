[English](animation.md) | [简体中文](../zh-CN/animation.md)

<!-- doc-id: animation; revision: 2; status: active -->

# Animation

Pixstride first shows a still preview (the poster). If it detects more than one animation
frame in a supported GIF, WebP or APNG, playback starts automatically.

Press `Space` to pause or resume. Press `.` to go forward one frame or `,` to go back one.
Either key pauses playback first. Stepping stops at the first or last frame. If you press
the keys faster than the viewer can respond, it keeps only the latest pending direction.

**How playback works.** The UI records your request. A single background worker owns the
decoder and canvas. It applies each frame's changes to that canvas and sends a complete
8-bit BGRA image with premultiplied alpha to the render thread. The render thread checks
the session, source revision and frame order before it uploads the image to the GPU.

The [playback clock](../../src/renderer/playback_clock.rs) saves the remaining delay on pause.
It treats delays of 0 ms or 10 ms as 100 ms. If the next frame is missing at its deadline,
the viewer waits for it and counts the next delay from the return of `Present`.
This clock schedules frames. It cannot measure when the monitor shows them.

## Credit system

**Design goal.** A fast decoder could fill memory while the render thread waits for the next
frame deadline. Pixstride limits how far the worker can run ahead. It also avoids keeping a
history of full canvases, so stepping back can take longer than stepping forward.

**Current implementation.** The [animation worker](../../src/image/animation/mod.rs) has two
output slots. Before decoding a frame for delivery, it reserves a slot with a `Credit`.
The frame keeps that slot while it waits in the queue and while the render thread holds it.
Removing the frame from the queue does not free the slot. The worker can use it again only
after the last `Arc<FrameOutput>` reference drops.

For example, if the render thread holds one frame and the queue holds another, the worker
must wait. The two slots limit CPU output frames. The working canvas, decoded frame rectangle
and any restore snapshot also consume memory. GPU work can continue after the upload has
copied the pixels and the CPU frame has released its slot.

While paused, the worker cannot reserve a slot or queue a frame unless you step.
The [render thread](../../src/renderer/animation.rs) can take a queued frame for a forward step
or let the worker queue one. A backward step starts a new session. The worker rebuilds the canvas
from frame zero and sends only the requested frame. Intermediate frames need no output slots.

## GIF

Pixstride [checks the GIF structure](../../src/image/gif.rs) and composites the first frame
on a transparent canvas. Windows Imaging Component (WIC) decodes the individual frame
rectangles for [playback](../../src/image/animation/decoder.rs). The worker reads frame
delays and the loop count and applies each frame's disposal instructions.

The cache identifies the poster as `GifPosterV1` and the animation as `GifAnimationV1`.
During normal playback the poster already contains frame zero, so the render thread skips
that upload. When you step back to frame zero, it uploads the frame again.

## Animated WebP

For a `.webp` file with a WebP signature, the [loader](../../src/image.rs) uses the built-in
`image-webp` 0.2.5 decoder for both stills and animation posters. Neither requires the Windows
WebP extension. Static images stop there.

During playback the [WebP decoder](../../src/image/animation/webp.rs) uses the same library
for each frame rectangle. If the previous frame requests background disposal, the compositor
clears its rectangle to transparent. It then replaces the new rectangle or blends it over
the canvas. The worker tags the result `WebPAnimationV1`.

For both WebP and APNG, the poster can differ from the first composited frame. The render
thread therefore uploads frame zero even if the poster is already visible.

## APNG

The [APNG reader](../../src/image/animation/apng.rs) checks the PNG chunks and uses the `png`
crate to decode frame rectangles. If `IDAT` comes before the first `fcTL`, the default image
serves only as the poster. Playback begins with the first frame described by `fcTL`.
Pixstride tags the composited frames `ApngAnimationV1`.

Before drawing the next frame, the compositor applies the previous frame's disposal rule.

| Rule | Effect on the canvas |
|---|---|
| `DISPOSE_OP_NONE` | Keep the pixels as drawn. |
| `DISPOSE_OP_BACKGROUND` | Clear the frame rectangle to transparent black. |
| `DISPOSE_OP_PREVIOUS` | Restore the pixels saved before drawing that rectangle. For the first frame with `fcTL`, clear the rectangle to transparent black instead. |

If any frame requests `DISPOSE_OP_PREVIOUS`, the memory check allows for one full canvas of
restore data. During playback the compositor saves only the affected rectangle. It releases
the previous snapshot before saving another. If the worst-case pixel allocation exceeds the
animation budget, playback cannot start. The still poster can remain visible.

## What the tests check

The [Release probes](../../scripts/verify_pr.ps1) compare pixels read back from GPU textures
with expected values. Each row counts all pixels checked across all frames and passes.

| Probe | Test image | Exact pixel matches |
|---|---|---|
| `probe-webp-gpu-frames` | `webp-anim-basic.webp` | 2 passes × 3 frames × 16 pixels = 96 |
| `probe-webp-gpu-frames` | `webp-anim-dispose.webp` | 3 frames × 8 pixels = 24 |
| `probe-apng-gpu-frames` | `blend-alpha` | 3 frames × 8 pixels = 24 |
| `probe-apng-gpu-frames` | `opaque-background` | 2 passes × 3 frames × 8 pixels = 48 |
| `probe-apng-gpu-frames` | `large-rectangles` | 3 frames × 256 × 128 pixels = 98304 |

Each GPU case requires `credit_peak=2` and `final_credits=0`. Both memory probes require
the same values. The WebP probe `probe-webp-animation-memory` also requires `queued_peak=2`.

The `probe-apng-animation-memory` test compares two 512 × 256 images with 64 frames each.
`medium` reports `animation_peak=2097152` and `medium-previous` reports `animation_peak=2621440`.
The difference is 524288 bytes, exactly one full-frame snapshot at four bytes per pixel.
`animation_peak` tracks pixel memory charged to the animation budget. It excludes other process memory.

## Known gaps

Texture readback cannot tell you how smoothly frames play on screen. The project still needs
a visual review of animated WebP and APNG playback and a manual check that `Ctrl+V` pastes
an animation frame into another application.
