[English](CHANGELOG.md) | [简体中文](CHANGELOG.zh-CN.md)

<!-- doc-id: changelog; revision: 5; status: active -->

# Changelog

## 0.3.1 - 2026-12-19

No product code changed since 0.3.0. This release carries the test-suite closure recorded right after
the 0.3.0 tag: the last five scratch-directory helpers that still named themselves from the bare wall
clock (`image/exif.rs`, `formats_tests`, `orientation_tests` twice, `recycle_share_tests`) now share one
exclusive-naming utility with the rest of the suite - pid + clock tick + sequence, exclusive creation,
bounded retry. Two tests starting inside the same 100 ns tick can no longer silently land on the same
directory and delete each other's fixtures. Rendering, formats and behavior are identical to 0.3.0;
the shipped build is a fresh compile from this tag.

### Verification

The default suite is 566 passed, 0 failed, 68 ignored. The PR gate runs 23 steps, 17 of them named GPU
probes, green at the release commit. Each of the five converted helpers has a barrier test, and the two
mutations (reverting one call site, reverting the shared formula) each failed exactly their own
assertion.

## 0.3.0 - 2026-12-19

### New in this release

- The big-image cache became something you can see and change. A settings page carries the cache location
  (folder picker, showing the root actually in effect), the size budget (2/4/8/10 GiB, default 2, with any
  out-of-band configured value still displayed honestly), an age-based auto-clean (never/30/90/180 days,
  judged by build time), the current owned-cache usage, and a clear-cache button behind a confirmation that
  defaults to No. Clearing and auto-clean only ever touch directories this product can prove it owns;
  foreign members are left alone and counted in the report.
- The first time an image needs more cache than the budget allows, a task dialog asks instead of failing:
  build at a recommended one-shot budget, open the settings page, or skip this time, with a don't-ask-again
  checkbox. With asking off, the app builds on its own at the recommended volume instead of returning a
  failure card for every oversized image. Budget resolution is environment > this build > settings >
  default, so gate probes keep their environment injection.
- Every volume is probed for media type (solid state, spinning disk, external bus) and free space through
  storage IOCTLs - no admin rights, no guessing from RemovableMedia, which misses USB SSDs. Ranking prefers
  a solid-state LOCALAPPDATA disk first, needs 1.25x the required free space, and never calls an unknown
  medium "SSD". The over-budget dialog and the failure card share one set of facts, and both quote your own
  numbers: needed bytes, current limit, cache directory, remaining free space.

### Fixed in this release

- Reopening a cached oversized image could fail with "big image cache build failed" purely because the
  current budget was smaller than the finished cache on disk - lowering the limit used to invalidate a
  working cache ("build once, cannot open the second time"). A finished cache now still hits; the budget
  only decides new builds. Verified end to end against the real 48000x32000 image with its ~8.2 GiB cache,
  after both a graceful exit and a hard kill.
- While a pyramid was still cold-building, the progressive overview was drawn with the previous image's
  zoom, pan and orientation, and pressing `0` reset to identity instead of this image's native direction.
  The overview now registers against this image's own fit geometry - measured 0 px off the Ready frame on
  every edge - and gestures made during the build survive tile takeover.
- The title bar's zoom percentage went stale on every path except switching images: `+`/`-`, wheel zoom,
  Fit, 100%, rotation, window resize, and the settings page's startup view and pixel-grid choices now all
  refresh it. Mirroring intentionally does not change the number, because mirroring does not change the
  effective scale.
- Publishing a finished tile cache could lose a whole multi-second build to a momentary `Access is denied
  (os error 5)` when an external scanner handle briefly sat on the just-written build directory. The rename
  and the half-build cleanup now ride out transient denials (os error 5/32) with a bounded 8 x 25 ms retry
  and still report the original error after the budget.
- Tests: two helpers still named their scratch directories from the bare wall clock, so suites whose tests
  started inside one 100 ns tick collided on `AlreadyExists (os error 183)` and turned the run
  intermittently red. This is the remaining part of the class documented under 0.2.0; both helpers now use
  the same pid + tick + sequence discipline with exclusive creation.

### Verification

The default suite is 561 passed, 0 failed, 68 ignored. The PR gate runs 23 steps, of which 17 are named GPU
probes pinned to `running 1 test`. The fixes above carry per-site mutation evidence recorded in the branch
commits: each refresh site, each retry loop, and each renamed helper was removed or reverted on its own and
made exactly its own test fail.

## 0.2.0 - 2026-12-17

First public release. The project had no tag and no download page before this, so these notes describe what
the shipped build does rather than what changed since a previous release. The Windows x64 portable ZIP is
built by CI from this tag; check it against `SHA256SUMS.txt` before the first run.

### What it does

- Native Win32 window rendered with Direct3D 11 and a DXGI flip-model swap chain. One executable, no
  installer, no runtime redistributable.
- JPEG, PNG and BMP decode through Windows Imaging Component into separate CPU and GPU caches, with adjacent
  preloading and a GPU-cache-hit path that presents without touching a decoder.
- Images larger than the single-frame limit take a separate path: row-band streaming, a disk tile pyramid
  (`PXSTILE1`, tile edges 512, 1024 or 2048), viewport tile rendering, and a coarse overview that grows
  downward while the pyramid is built. On a 48000x32000 PNG with an empty cache the first readable frame
  arrives at about 0.71 s and tiles take over at about 10.7 s.
- Wheel zoom and drag pan both respond during that build, and a zoom set during the build survives tile
  takeover.
- Animated GIF, animated WebP and APNG play through one bounded credit system: at most two frames in flight
  across both containers combined. Disposal and blending are handled per container because the two formats
  disagree about both.
- Static WebP, ICO and TIFF decode through the WIC path. ICO takes the largest frame, multi-page TIFF takes
  page 0, and a missing codec returns a message carrying the HRESULT instead of failing.
- EXIF orientation 1 through 8 applies on both the tiled and the band path.
- Cursor-anchored zoom, drag pan, Fit and 100% modes, two-page comic spread with edge turns, borderless
  fullscreen on F11 and Esc, drag-and-drop open including a folder opening its first image, and a title bar
  that carries file name, dimensions, zoom, index and state.
- Jump to Image dialog resizes, maximises, and remembers its size in DIPs under `jump_window`. With
  Everything running, the same dialog searches the whole disk.
- Settings window of five pages taking effect immediately, each with a restore-defaults action behind a
  confirmation, and overlay text drawn without subpixel colour fringing.
- Per-monitor DPI awareness v2, with relayout on `WM_DPICHANGED`.

### Fixed in this release

- Two tests could be handed the same fixture directory when they started inside the same 100 ns clock tick,
  which deleted each other's data and turned the suite intermittently red. Fixture names now carry a
  sequence and directories are created exclusively.
- A cache directory still in the Windows delete-pending state reported access denied, so the code treated a
  cleared cache as an unusable one. It now checks whether the path can still be opened as a cache directory
  and waits at most 300 ms before returning an error.
- The band-memory gate step judged a whole-process peak working set, which reads high on the first run after
  a cold build no matter what the band path allocates. It now judges the bytes the product reports for its
  own band buffers.
- The Jump to Image dialog was built from a non-resizable modal frame and landed 435 px wide at 175%
  scaling. It now shares one anchor model between the template and runtime, with a minimum client area of
  352x300 DIP.

### Verification

The default suite is 492 passed, 0 failed, 67 ignored. The PR gate runs 23 steps, of which 17 are named GPU
probes, and each of those must report `running 1 test` so a mistyped test name cannot pass as a green step.

### Known limits

- Device Lost has no rebuild path: after a removed or reset adapter the viewer does not recreate its D3D11
  resources.
- AVIF, HEIC and HEIF decode only when the system has a matching WIC codec installed, and only on the
  single-frame path. Some PNG, JPEG and TIFF encodings, and ICC or HDR profiles, are not covered.
- A tiled super-large JPEG with EXIF orientation 2 to 8 is refused before allocation, with a message naming a
  workaround.
- Only `.apng` animates. An `acTL` chunk inside a `.png` shows the static default image, which the format
  allows, and the large-image path rejects animated PNG outright.
- Measured on one machine only: 4K panel at 168 DPI (175% scaling), RTX 4080 SUPER, Windows 11 build 26300.
  Other displays, scaling modes and GPUs are untested.

### Not measured

There is no cold-start versus warm-start comparison, no input-to-photon figure, no long-duration stability
run, and no PresentMon capture with WPA analysis. Viewport tail latency is not attributed. Animated WebP and
APNG playback, and pasting into other applications with Ctrl+V, have automated probes but no human
acceptance yet.

## 0.1.0 (unreleased)

Internal baseline before the first tag. No build of it was ever published, so it carries no notes of its own:
everything it contained is described under 0.2.0.

License: MIT OR Apache-2.0.
