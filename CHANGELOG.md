[English](CHANGELOG.md) | [简体中文](CHANGELOG.zh-CN.md)

<!-- doc-id: changelog; revision: 12; status: active -->

# Changelog

## 1.0.1 - Unreleased

- Fixed a console window flashing when opening an image from File Explorer or using Pixstride as
  the default app.

## 1.0.0 - 2026-12-20

- Windows file properties now show the file and product versions for `pixstride.exe`.
- Pixstride now plays supported APNG animations with either the `.png` or `.apng` extension.
  Version 0.4.1 played `.apng` files but showed only the default image for `.png` files.
  You can now browse pages in TIFF and BigTIFF files that previously opened on the first page only.
- The viewer opens still JPEG XL, QOI, and TGA images, as well as static SVG files that use the
  supported SVG features. For camera RAW files, it shows the embedded preview when available.
  Developing the full image requires Microsoft Raw Image Extension with support for the camera model.
- The viewer preserves 16-bit samples in regular-size still PNGs and reads supported Display P3,
  PQ, and HLG tags. HDR output requires Windows HDR to be enabled. For some 12-bit PQ HEIC stills,
  Pixstride can use its built-in decoder if Windows Imaging Component (WIC) fails to copy HDR10 pixels.
- The Pixstride application icon appears in the title bar, on the taskbar, and in Alt+Tab. JPEG,
  PNG, GIF, WebP, BMP, TIFF, and APNG associations each have a format-specific icon. Windows
  continues to show each ICO or CUR file’s own image.
- When a window changes DPI, Pixstride refreshes the fullscreen view. The information dialog
  updates its fonts and row height and keeps the current file selected.
- After a D3D11 device loss, Pixstride attempts to restore the current image in the same window,
  even without further input. Recovery tests cover the WARP software adapter and simulated
  failures. They do not cover physical adapter removal or a system driver reset.
- Windows MSVC builds (`*-pc-windows-msvc`) require the Windows SDK resource compiler
  `rc.exe`. The build script, `build.rs`, uses it to embed the icons in the executable.

Pixstride registers file types for the current user only when you open Windows **Default apps**
settings from Pixstride. You choose the default application for each extension in Windows.
Re-registering preserves existing defaults, including associations that already use Pixstride.

The registered extensions are `.jpg`, `.jpeg`, `.png`, `.bmp`, `.gif`, `.webp`, `.apng`, `.ico`,
`.cur`, `.tif`, and `.tiff`. Registration excludes HEIC, AVIF, JPEG XL, QOI, TGA, SVG, and
archive formats. See [Viewer UI](docs/en/viewer.md) for icon sizes and registry entries, and
[Supported formats](docs/en/formats.md) for decoder requirements and image limits.

## 0.4.1 - 2026-12-19

### Fixed in this release

- A WIC open failure carrying `WINCODEC_ERR_COMPONENTINITIALIZEFAILURE 0x88982F8B` now gets its own
  message. In 0.4.0 that code fell into the generic "could not open this image" hint, so on a machine
  where the HEIF/AVIF package is installed but its component fails to start, the wording sent people to
  install something they already had. The new text says the decode component failed to start and offers
  installing **or reinstalling** it. It stays separate from `WINCODEC_ERR_COMPONENTNOTFOUND` and
  `REGDB_E_CLASSNOTREG`, which keep the "missing system codec" wording: the SDK defines `0x88982F8B` as
  an initialisation failure, and a component that is present but will not start returns it too, so the
  evidence does not support narrowing the cause to "not installed".

### Known limits carried over from 0.4.0

- AVIF, HEIC and HEIF still depend on a system codec, and only on the single-frame path.
- Device Lost recovery is still not verified against a real adapter removal or a driver reset. What
  changed in this release is the evidence around it, not that boundary - see the verification notes.
- Input-to-photon latency, PresentMon capture, the first launch after an actual reboot, and displays at
  a DPI other than 168 remain unmeasured.

### Verification

One sentence of user-facing text changed. No behaviour, no dependency, no format support moved. The
rest of this release is tests, gate steps and documentation:

- The PR gate went from 23 steps to 25. Two probes that previously could not fail became gate steps.
  The AVIF/HEIC codec probe now pins both shapes: with a codec installed it must report a decoder
  identity (CLSID plus a non-empty friendly name) and the visible `64x48` geometry, and with none it
  accepts only the three recorded failure codes - a fourth code fails the step instead of being
  excused. The device-lost rebuild probe is gated with its own seam environment and six required
  printed fields.
- Wheel zoom, drag pan and the reset key now have published numbers, from a probe that fails closed
  unless the picture really decoded: `wheel_in` 176 us, `wheel_out` 182 us, `pan_drag` 100 us,
  `key_reset` 186 us - median across four independent runs, 400 samples per bucket, application-side
  wall clock from delivering the input to the UI thread observing a new `Present`. That is not
  input-to-photon, and it is not addable with cross-thread intervals.
- A claim from 0.4.0 was withdrawn by measurement. While the old swap chain is still referenced,
  `CreateSwapChainForHwnd` on the same window returns `0x80070005`; the earlier note that a retained
  COM reference stops blocking creation after `ClearState`+`Flush` came from a surviving mutation whose
  diff was never kept. It is now an asserted, printed negative control inside a gated probe.
- The device-loss loop wiring, previously covered by no test at all, now has two default tests over a
  two-constant decision type and a window probe that injects the loss, delivers no further input, and
  waits for the redraw.
- First launch was approximated on the only two axes reachable without rebooting: a brand-new
  `%LOCALAPPDATA%`, and a fresh byte-identical copy of the same binary. In same-window alternating A/B
  runs both deltas (+3.3 ms and +9.7 ms at the median) stayed inside the spread of a single arm, so no
  difference is measurable here; the reboot-dependent parts stay listed as unmeasured.
- Default suite: 580 passed, 0 failed, 72 ignored. The PR gate runs 25 steps, 19 of them named probes,
  each pinned to `running 1 test`, green at this release commit.

## 0.4.0 - 2026-12-19

### New in this release

- The viewer recovers from a lost graphics device. Until now a `Present` failure was terminal: the
  render thread returned the error, the thread ended, and the window kept showing the last frame
  forever. When DXGI reports `DXGI_ERROR_DEVICE_REMOVED` or `DXGI_ERROR_DEVICE_RESET`, the render
  thread now releases every object bound to the old device - back-buffer view, image shader-resource
  views and their LRU, animation textures, the tile pyramid, the current-selection references, GPU
  byte accounting, the swap chain and its frame-latency handle - forces the destruction with
  `ClearState` and `Flush`, then rebuilds device and a new Flip Model swap chain on the same window
  and brings the picture back: the visible page is re-uploaded through the decode layer, and a large
  image re-issues its last tile-build request on the new device. Retry is bounded at three attempts
  at least 250 ms apart, and a success returns the budget, so a long-running session is not slowly
  disarmed by past recoveries. When the attempts run out you get one readable card naming the attempt
  count, the `Present` code, the device removal reason and what to do next.
- A device **hang** is deliberately not rebuilt. `DXGI_ERROR_DEVICE_HUNG` means this process sent a
  malformed command; recreating the device would resend it and dress a real defect up as a flaky card
  that recovered on its own, which is the case you can never reproduce again. Hung is reported.
- Performance is measured instead of declared. A new Performance page in both languages records:
  cold start (process anchor to first `Present`) p50 208.5 ms over nine launches, of which
  `D3D11CreateDevice` is 190.4 ms = 91.3%; warm selection to `Present` p50 184 us over 174 flips,
  186/173 us with p95 235/210 us once caches are warm; and a 29.8-minute mixed run of 1480 posted
  inputs where working set, private bytes, handles, threads and GDI/USER object counts stop moving
  from t=308 s to the last sample. Segments that overlap across threads are marked non-additive, and
  the numbers this machine cannot produce yet - input-to-photon, PresentMon, first launch after a
  reboot - stay listed as unmeasured.

### Fixed in this release

- The documentation said AVIF, HEIC and HEIF appear in the browser but do not decode. That was never
  true of a build carrying `29ace46`: those three extensions go through the same WIC path as ICO, CUR
  and TIFF, and decode whenever the system has a matching codec. Measured here, one component serves
  both containers (`Microsoft HEIF Decoder 1.0.0.0`, container GUID `{E1E62521-...}`, decoding both
  `.avif` and `.heic`). Two traps that produced the wrong belief are written into the format docs
  instead of being rediscovered: a Store-packaged codec does not register under `HKCR\CLSID`, and
  `System32\avifil32.dll` is the legacy Audio Video Interleave decoder, unrelated to AVIF.
- Removed a Known-limits entry that claimed a tiled super-large JPEG with EXIF orientation 2 to 8 is
  refused before allocation. The refusal was deleted in `085778e` on 2026-12-08, nine days before the
  0.2.0 release notes were written and inside the same document that already stated directions 1
  through 8 apply on both paths, so the sentence described the shipped build incorrectly. The
  capability now names its two guards: the default-suite
  `exif_oriented_jpegs_stream_in_decode_order_and_match_the_baked_reference` and the gate step
  `probe-tile-exif-gpu-readback`, both covering codes 1 through 8.
- Two original 64x48 fixtures (`formats-avif-64x48.avif`, `formats-heic-64x48.heic`) with a generator
  that checks container brand, `ispe` dimensions and the HEVC clean-aperture crop, and distinguishes a
  broken file from a changed toolchain by exit code. Nine negative self-test cases prove the checks
  discriminate.

### Known limits

- Device Lost recovery has not been exercised against a real adapter removal, a driver reset, or a
  GPU switch. The seam replaces the `Present` return code, so these changes prove how this process
  reacts to the code, not what the driver does when it truly goes away. The debug layer that could
  simulate removal (`D3D11RemoveDevice`) is not installable on the machine this was verified on:
  `d3d11SDKLayers.dll` is absent.
- AVIF, HEIC and HEIF still need a system codec, and only on the single-frame path. A machine without
  the package answers `WINCODEC_ERR_COMPONENTINITIALIZEFAILURE 0x88982F8B` - measured on the CI
  runner - which currently surfaces as the generic "could not open" hint rather than naming the
  missing component.
- Input-to-photon latency, PresentMon capture and WPA analysis, first launch after a reboot, and
  displays other than 168 DPI remain unmeasured. Per-driver wheel and drag latency has no trustworthy
  figure yet: the probe written for it was withdrawn before merging rather than published on a
  reading taken from a canvas where the image had not decoded.

### Verification

The default suite is 577 passed, 0 failed, 70 ignored. The PR gate runs 23 steps, 17 of them named
GPU probes each pinned to `running 1 test`, green at the release commit. Mutation evidence for this
release: four removals on the AVIF/HEIC contract tests (extension admission, wrong byte channel,
product-side pixel format, container brand) and three on the rebuild path each failed exactly their
own assertion; one mutation - keeping the old swap chain alive across the rebuild - stayed green, and
that gap is recorded in the release commit instead of being left out.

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
