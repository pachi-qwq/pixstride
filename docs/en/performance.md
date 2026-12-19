[English](performance.md) | [简体中文](../zh-CN/performance.md)

<!-- doc-id: performance; revision: 1; status: active -->

# Measured performance

This page carries **measured numbers only**. Every number comes with its round count (n), its
spread (min / p50 / p95 / max), the sample and the definition. A single-shot reading without a
round count and a spread does not belong here. Numbers from earlier rounds are context, not
citations - the same machine showed ±25% round-to-round spread on the hard-disk volume.

## Conditions

| Item | Value |
|---|---|
| Date | 2026-12-19 |
| Machine | RTX 4080 SUPER, 4K panel at 168 DPI (175% scaling), Windows 11 build 26300 |
| Build | `cargo build --release --locked`, branch `main` = `b67c528` |
| Sample volume | system drive C: (NVMe); cache directory redirected by `PIXSTRIDE_TEST_ROOT` |
| Tools | `scripts/bench_cold_start.ps1`, probe `app::tests::release_flip_throughput_profile` |
| Foreground | `LSFW_LOCK` held throughout (on this machine the lock call returns failure, a known environment fact); input is message-posted only |

## Cold start: process creation to first Present

Real process launches (not an in-test inline renderer), one new process per round, timeline written
through `PIXSTRIDE_COLD_START_PROBE`.

| Case | n | p50 | min | max |
|---|---|---|---|---|
| 900×620 PNG with 40 sibling images in the directory | 9 | **208.5 ms** | 203.6 ms | 230.8 ms |
| 150×103 BMP (small sensitivity arm) | 7 | 214.2 ms | 202.3 ms | 219.6 ms |
| 3000×2200 PNG (large sensitivity arm) | 7 | 212.7 ms | 206.9 ms | 222.2 ms |

Segments (900×620 group, medians, share of the total):

| Segment | p50 | share |
|---|---|---|
| `D3D11CreateDevice` (`device_creation_us`) | 190.4 ms | **91.3%** |
| D3D initialisation total (`d3d_init_us`, device plus swap chain) | 195.5 ms | 93.7% |
| Window creation (`window_startup_us`) | 8.79 ms | 4.2% |
| Swap chain creation and frame-latency setup | 3.92 ms | 1.9% |
| Shader and render-state setup | 0.31 ms | 0.1% |
| Decode (`decode_us`) | 5.66 ms | 2.7% |
| Present call return | 0.98 ms | 0.5% |

**The point of this table**: decode time differs by 44× between the small and large arm
(0.33 ms against 14.58 ms) while the totals differ by 0.7%. Decode is not on the startup critical
path - it runs in parallel, hidden inside `D3D11CreateDevice`. The `upload_present_us` segment
(p50 161.7 ms, 77.5%) is a cross-thread span that overlaps device creation: **do not add the
segments**, they sum past 100% by design.

Repeat launches do warm up slightly: in the 900×620 group the first launch was 230.8 ms, the
median of the remaining eight was 207.2 ms.

**Not measured**: the first launch after a reboot, and the first launch when no process has touched
the GPU driver yet. Both need a reboot, which is outside this round.

## Warm path: input to Present (app-side proxy)

Everything below is **application-side wall clock**, not input-to-photon. When the display actually
scans out the frame needs PresentMon/ETW or external capture, which this machine cannot do (last
section).

Sample: 30 synthetic 1920×1080 images (alternating JPEG and PNG), direction keys delivered on a
16 ms cadence, 3 round trips, 174 flips in total, all through the real window procedure and render
thread.

| Metric | n | min | p50 | p95 | max |
|---|---|---|---|---|---|
| selection scheduled → Present returned (all passes) | 174 | 121 µs | **184 µs** | 19,816 µs | 24,434 µs |
| same, pass 1 (cold decodes included) | 58 | 121 µs | 224 µs | 23,135 µs | 24,434 µs |
| same, pass 2 (caches warm) | 58 | 161 µs | 186 µs | 235 µs | 284 µs |
| same, pass 3 | 58 | 149 µs | 173 µs | 210 µs | 261 µs |
| 64×64 control arm | 174 | 133 µs | 179 µs | 608 µs | 2,469 µs |

The same run's segment readings (app-side metric report):

| Segment | n | p50 | p95 | max |
|---|---|---|---|---|
| Win32 input handled → state published | 180 | 0 µs | 0 µs | 21 µs |
| state published → render thread started | 205 | 139 µs | 18,854 µs | 195,271 µs |
| render command preparation | 205 | 5 µs | 6 µs | 22 µs |
| the `Present` call itself | 205 | 39 µs | 56 µs | 979 µs |
| GPU cache hit: selection → Present returned | 147 | 180 µs | 224 µs | 2,711 µs |
| first-time decode service (per image) | 29 | 10.68 ms | 12.58 ms | 17.43 ms |

The p95 column is pushed to tens of milliseconds by pass 1 only, and that is cold decode, not slow
rendering: split by pass, p95 is 235 µs and 210 µs. Cache behaviour over the run: 146 GPU hits and
29 misses, 100 CPU cache hits, 101 preloads finished - the 29 misses are exactly one cold decode per
image.

Wheel zoom and drag pan have **no trustworthy readings this round**: the probe written for them hung
during teardown and was withdrawn before merging (see the ticket's "not shipped" section). Historical
pan/zoom figures live in the decision ledger (142/148 µs from 2026-12-06) and are not cited here, per
the no-cross-round-citation rule above.

## Continuous flip throughput

Same 30 images, 3 round trips: all 174 deliveries produced a frame (`missed=0`), none were superseded
without being presented, and the delivery cadence measured 16.011 ms p50 against a 16 ms target. At
that cadence the render side of a 1920×1080 flip costs under 0.2 ms.

## Long-run stability (29.8 minutes, 88 samples)

A real release process opened a directory of 40 synthetic 1920×1080 PNGs while inputs were delivered
on a 1.2 s cadence mixing `RIGHT / + / - / 0 / wheel` - **1480 deliveries** in total - with process
metrics sampled every 20 s. Driver `t4-stability-driver.ps1`, summary `analyze-stability.py`, raw
data `stability.csv`.

| t | working set | private bytes | handles | threads | GDI objects | USER objects |
|---|---|---|---|---|---|---|
| 0 s | 70.8 MiB | 96.3 MiB | 443 | 27 | 10 | 22 |
| 62 s | 206.1 | 367.9 | 452 | 26 | 10 | 24 |
| 123 s | 348.7 | 655.1 | 452 | 26 | 10 | 24 |
| 308 s | **366.6** | **696.5** | 450 | 26 | 13 | 35 |
| 596 s | 366.6 | 696.4 | 448 | 25 | 13 | 35 |
| 904 s | 366.6 | 696.4 | 448 | 25 | 13 | 35 |
| 1192 s | 366.6 | 696.4 | 448 | 25 | 13 | 35 |
| 1501 s | 366.6 | 696.4 | 448 | 25 | 13 | 35 |
| 1788 s | 366.6 | 696.4 | 448 | 25 | 13 | 35 |

All the growth happens in the first ~2 minutes (cache fill; the working set reaches 95% of its final
value at t=123 s). From t=308 s to the last sample **none of the six readings moves**. Second-half
slopes: working set +0.000 MiB/min, private bytes -0.000 MiB/min, handles -0.043/min,
threads -0.011/min. The process stayed alive and responsive throughout, no crash and no stall.

Reading: under this mixed cadence there is no observable growth in memory, handles or GDI/USER
objects - the caches hold it at budget, which is the point of having a budget. The final 696 MiB of
private bytes exceeds the 512 MiB CPU cache ceiling because it also carries GPU textures, the
WIC/DXGI driver-side allocations and the process heap; this page does not attribute that further
(not measured).

Limits: this is not display-side frame-rate stability (that needs PresentMon/ETW), and dedicated GPU
memory was not sampled per point (`nvidia-smi`'s per-process figure excludes shared memory). Inputs
were message-posted; no real cursor or keyboard was touched.

## Not measured

- **Input-to-photon.** Needs PresentMon/ETW or an external capture. On this machine `presentmon.exe`
  does not exist, the Windows Performance Toolkit is not installed (`wpa.exe` missing; only
  `wpr.exe` is present), so this round neither captured nor analysed.
- First launch after a reboot, and cold driver state.
- Attribution of viewport tail latency, and anything on the display side of Present.
- Wheel and pan latency (probe withdrawn).

## Re-running

```powershell
# Cold start: real processes, per-round JSON under -TestRoot
pwsh -NoProfile -File scripts\bench_cold_start.ps1 -Runs 9 -Sensitivity

# Continuous flips and the segment report
cargo test --release --locked -- --exact --ignored app::tests::release_flip_throughput_profile --nocapture
```
