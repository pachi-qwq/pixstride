[English](animation.md) | [简体中文](../zh-CN/animation.md)

<!-- doc-id: animation; revision: 1; status: active -->

# Animation

Pixstride plays GIF, animated WebP, and APNG. All three formats share the same bounded
animation pipeline: a background worker produces frames, a credit system limits concurrent
frame ownership to two, and the Render Thread uploads frames to the GPU for display.

## Credit system

The animation module (`src/image/animation/mod.rs`) issues at most two `Credit` tokens at
a time. A frame holds one credit for its lifetime. The last `Arc` drop returns the credit.
This bound applies to GIF, WebP, and APNG equally. Pausing blocks new credit issuance, with
one exception: a single step advance allowed by the Render Thread while paused
(`src/image/animation/mod.rs:242-250`).

## GIF

GIF uses a built-in decoder (`src/image/gif.rs`). The decoder produces a poster frame
(`GifPosterV1`) and an animation stream (`GifAnimationV1`). The poster is a composed first
frame on a transparent canvas. The animation stream carries frame delays and loop counts.

Playback controls:

- Autoplay on load.
- `Space` pauses and resumes.
- `.` and `,` step forward and backward one frame.

The GIF poster and animation are distinct content tags. A poster frame cannot be mistaken for
an animation frame in the cache.

## Animated WebP

Animated WebP uses the `image-webp` 0.2.5 crate (`src/image/animation/webp.rs`). It produces
`WebPAnimationV1` content. The compositor synthesises each frame onto the full canvas. Static
WebP stays on the single-frame WIC path and never enters the animation pipeline.

The gate probes `probe-webp-gpu-frames` and `probe-webp-animation-memory` confirm:

- GPU frame readback matches hand-computed pixel counts (96 and 24 exact pixels across two
  fixtures).
- Credit peak is 2, final credits are 0.
- Queue peak is 2.

## APNG

APNG uses a built-in decoder that reads the PNG chunk stream directly
(`src/image/animation/apng.rs`). It produces `ApngAnimationV1` content. The decoder handles
all three dispose operations:

- `DISPOSE_OP_NONE.` The canvas is left as-is after the frame.
- `DISPOSE_OP_BACKGROUND.` The frame region is cleared to transparent.
- `DISPOSE_OP_PREVIOUS.` The canvas is restored to the state before the frame.

`DISPOSE_OP_PREVIOUS` requires a restore snapshot. The snapshot costs one full canvas in the
animation budget. The gate probe `probe-apng-animation-memory` confirms: the `medium-previous`
fixture reports `animation_peak=2621440`, which is exactly 524288 bytes (one canvas) more than
the `medium` fixture at `animation_peak=2097152`. This proves the restore snapshot enters the
budget rather than getting memory for free.

The gate probe `probe-apng-gpu-frames` confirms GPU frame readback for three fixtures:

- `blend-alpha`: 24 exact pixels (3 frames, 8 pixels each).
- `opaque-background`: 48 exact pixels (2 rounds, 3 frames, 8 pixels each).
- `large-rectangles`: 98304 exact pixels (256 by 128, 3 frames).

All three fixtures report `credit_peak=2` and `final_credits=0`.

## Known gaps

- Animated WebP and APNG playback has not passed a human visual inspection by the project
  owner. The probes confirm pixel correctness and memory bounds, but no one has watched the
  playback on screen.
- Cross-program Ctrl+V paste of animation frames has not passed human acceptance.
