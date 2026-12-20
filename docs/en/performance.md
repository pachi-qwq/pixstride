[English](performance.md) | [简体中文](../zh-CN/performance.md)

<!-- doc-id: performance; revision: 4; status: active -->

# Measured performance

Every number on this page is a measurement from this machine, published with its round count (n),
its spread (min / p50 / p95 / max), its sample, and the exact events that start and stop the
clock. A single reading with no round count does not belong here. Numbers from earlier rounds stay in the decision ledger as
context, and this page does not cite them across rounds. The same machine showed a round-to-round
spread of ±25% on the hard-disk volume.

None of these readings is a promise about your hardware. They describe one machine, one build, and
the workloads named in each section.

## Conditions

| Item | Value |
|---|---|
| Date | 2026-12-19 |
| Machine | RTX 4080 SUPER, 4K panel at 168 DPI (175% scaling), Windows 11 build 26300 |
| Build | `cargo build --release --locked`, branch `main` = `b67c528` |
| Sample volume | system drive C: (NVMe), cache directory redirected by `PIXSTRIDE_TEST_ROOT` |
| Tools | `scripts/bench_cold_start.ps1`, probe `app::tests::release_flip_throughput_profile`, probe `app::tests::release_input_to_present_profile` |
| Foreground | `LSFW_LOCK` held throughout (on this machine the lock call returns failure, a known environment fact), input delivered by message post only |

## Cold start, from process creation to the first Present

A cold start lands around 209 ms on this machine, and device creation is almost all of it. The
benchmark launches real processes, one new process per round, and writes the timeline through
`PIXSTRIDE_COLD_START_PROBE`. The inline renderer inside tests is not used here.

| Case | n | p50 | min | max |
|---|---|---|---|---|
| 900×620 PNG with 40 sibling images in the directory | 9 | 208.5 ms | 203.6 ms | 230.8 ms |
| 150×103 BMP (small sensitivity arm) | 7 | 214.2 ms | 202.3 ms | 219.6 ms |
| 3000×2200 PNG (large sensitivity arm) | 7 | 212.7 ms | 206.9 ms | 222.2 ms |

Segment breakdown for the 900×620 group, medians, share of the total:

| Segment | p50 | Share |
|---|---|---|
| `D3D11CreateDevice` (`device_creation_us`) | 190.4 ms | 91.3% |
| D3D initialisation total (`d3d_init_us`, device plus swap chain) | 195.5 ms | 93.7% |
| Window creation (`window_startup_us`) | 8.79 ms | 4.2% |
| Swap chain creation and frame-latency setup | 3.92 ms | 1.9% |
| Shader and render-state setup | 0.31 ms | 0.1% |
| Decode (`decode_us`) | 5.66 ms | 2.7% |
| Present call return | 0.98 ms | 0.5% |

Read the two sensitivity arms together. Decode differs by 44× between them, 0.33 ms against
14.58 ms, while the totals differ by 0.7%. Decode is therefore not on the startup critical path.
It runs in parallel, hidden inside `D3D11CreateDevice`. The `upload_present_us` segment
(p50 161.7 ms, 77.5%) is a cross-thread span that overlaps device creation. Do not add the
segments together. By design they sum past 100%.

Repeat launches warm up slightly. In the 900×620 group the first launch took 230.8 ms and the
median of the remaining eight was 207.2 ms.

### Two approximations of the first launch

These two arms answer what a first launch costs when the machine cannot be rebooted
(decision ledger goal5 W4, measured 2026-12-19). The tested exe came from `main` = `fb29cb5`, a
different build from the `b67c528` cold-start group above, so compare the shape across the two,
not the absolute numbers. Both arms run `bench_cold_start.ps1` in alternating A/B mode inside the
same window, so thermal drift cannot favour either arm, with the same workload of a 900x620 PNG and
40 siblings in the directory:

| Comparison | n per arm | Ready arm p50 | "First time" arm p50 | Delta | Spread inside the ready arm |
|---|---|---|---|---|---|
| A brand-new `%LOCALAPPDATA%` (first creation of `settings.ini` and the navigation state) | 6 pairs | 204.8 ms | 208.1 ms | +3.3 ms (+1.6%) | 19.7 ms |
| A fresh copy of the same exe (this binary executed for the first time, scanned as a new file) | 5 pairs | 214.6 ms | 224.3 ms | +9.7 ms (+4.5%) | 65.0 ms |

Both deltas sit inside the spread of the ready arm itself, so nothing distinguishable is measurable
on this machine. Creating the user-state directory, and the first-execution scan of a new binary,
are not where this part of startup is spent. `D3D11CreateDevice` stays in the 178–206 ms band in
all four arms and remains the dominant term, on the same basis as the segment table above.

What these approximations cannot replace: the first launch after an actual reboot, and the first
launch while no process has touched the GPU driver. Those differ by system file cache, cold driver
state, and the boot-time scan, and they need a reboot, which is outside this round.

## Warm path, from input to Present (application side)

A cached flip costs about 184 µs of application-side wall clock from the moment the input message
is handled to the moment `Present` returns. Every number in this section is application-side wall
clock, not input-to-photon. The moment the display scans out the frame needs PresentMon, ETW, or an
external capture, which this machine cannot provide. See [Not measured](#not-measured).

Sample: 30 synthetic 1920×1080 images alternating JPEG and PNG, direction keys delivered on a
16 ms cadence, 3 round trips, 174 flips in total, all through the real window procedure and render
thread.

| Metric | n | min | p50 | p95 | max |
|---|---|---|---|---|---|
| Selection scheduled → Present returned (all passes) | 174 | 121 µs | 184 µs | 19,816 µs | 24,434 µs |
| Same, pass 1 (cold decodes included) | 58 | 121 µs | 224 µs | 23,135 µs | 24,434 µs |
| Same, pass 2 (caches warm) | 58 | 161 µs | 186 µs | 235 µs | 284 µs |
| Same, pass 3 | 58 | 149 µs | 173 µs | 210 µs | 261 µs |
| 64×64 control arm | 174 | 133 µs | 179 µs | 608 µs | 2,469 µs |

Segment readings from the same run (application-side metric report):

| Segment | n | p50 | p95 | max |
|---|---|---|---|---|
| Win32 input handled → state published | 180 | 0 µs | 0 µs | 21 µs |
| State published → render thread started | 205 | 139 µs | 18,854 µs | 195,271 µs |
| Render command preparation | 205 | 5 µs | 6 µs | 22 µs |
| The `Present` call itself | 205 | 39 µs | 56 µs | 979 µs |
| GPU cache hit: selection → Present returned | 147 | 180 µs | 224 µs | 2,711 µs |
| First-time decode service (per image) | 29 | 10.68 ms | 12.58 ms | 17.43 ms |

The p95 column reaches tens of milliseconds in pass 1 only, and that is cold decode, not slow
rendering. Split by pass, p95 is 235 µs and 210 µs. Cache behaviour over the run: 146 GPU hits and
29 misses, 100 CPU cache hits, 101 preloads finished. The 29 misses are exactly one cold decode per
image.

## Viewport inputs: wheel zoom, drag pan, reset key

Wheel, drag, and reset inputs answer between 100 µs and 186 µs per bucket median, on the same
application-side basis as the flip section. The probe
`app::tests::release_input_to_present_profile` stays `#[ignore]` and runs explicitly for evidence,
outside the gate. The build for this section is `main` at `96d2352` plus the probe itself. The
probe adds test code only, with zero product-code changes. The sample is one synthetic 1920×1080
PNG. The probe opens it, waits until that image is genuinely on screen, and then leaves a 60 ms
quiet window after every input, so one sample maps to exactly one input. The table covers
4 independent runs of 20 samples per bucket per round, 400 samples per bucket:

| Bucket | p50 per round (4 rounds) | Median p50 | p95 range | Max range |
|---|---|---|---|---|
| `wheel_in` | 178 / 175 / 181 / 151 µs | 176 µs | 312–338 µs | 784–4,640 µs |
| `wheel_out` | 166 / 204 / 189 / 176 µs | 182 µs | 321–337 µs | 366–5,074 µs |
| `pan_drag` | 76 / 125 / 123 / 78 µs | 100 µs | 97–166 µs | 133–318 µs |
| `key_reset` (key `0`) | 185 / 188 / 196 / 172 µs | 186 µs | 304–401 µs | 368–1,972 µs |

How to read it. Every point below can be falsified.

- Start is the moment the input message is delivered to the probe's own window. End is the UI side
  observing that the `Present` sample count increased. This is application-side wall clock, the
  same basis as the flip section above, and it cannot be added to cross-thread intervals such as
  `upload_present_us`.
- All four runs record n=1 for the three precondition counters in the metrics report: directory
  scan, WIC open-and-decode including failure paths, and first image `Present` returned. The probe
  fails closed when those counters are zero. The two withdrawn versions from the previous round
  measured repaints on an empty canvas instead.
- Each sample is checked on its own. The wheel buckets must move `zoom` in the direction their
  label claims, the pan bucket must change `pan`, and the reset bucket must land back on
  `zoom=1.0, pan=(0,0)`. Across all four runs the count of one input producing more than one
  `Present` was 0.
- The `control_idle` bucket sends `WM_MOUSEMOVE` while no button is held, so it cannot change the
  view. Across the four runs its 200 quiet 120 ms windows produced 0 new `Present` calls. The
  latencies above are therefore not a case of some frame arriving eventually.
- Round-to-round spread is 14–23% for the wheel and reset buckets, the same band as the cached
  direction-key flip (180 µs). Drag pan is clearly cheaper at a 100 µs median. Its four p50 values
  fall into two clusters, 76–78 and 123–125 µs, while p95 within a single round stays 20–40 µs
  above p50, so this is not an outlier effect. The difference is unattributed this round.
- Individual samples of 1.4–5 ms appeared in every round set. They are unattributed and not used
  as a conclusion. The p95 column stays within 0.1–0.4 ms.

The earlier figures in the decision ledger (142/148 µs from 2026-12-06) are not cited here, per the
no-cross-round-citation rule at the top of the page.

## Continuous flip throughput

Same 30 images, 3 round trips. All 174 deliveries produced a frame (`missed=0`), none were
superseded without being presented, and the delivery cadence measured 16.011 ms p50 against a
16 ms target. At that cadence the render side of a 1920×1080 flip costs under 0.2 ms.

## Long-run stability (29.8 minutes, 88 samples)

Memory, handles, and GDI/USER objects stop growing after the first two minutes and hold flat for
the rest of the run. A real release process opened a directory of 40 synthetic 1920×1080 PNGs while
inputs were delivered on a 1.2 s cadence mixing `RIGHT / + / - / 0 / wheel`, 1480 deliveries in
total, with process metrics sampled every 20 s. Driver `t4-stability-driver.ps1`, summary
`analyze-stability.py`, raw data `stability.csv`.

| t | Working set | Private bytes | Handles | Threads | GDI objects | USER objects |
|---|---|---|---|---|---|---|
| 0 s | 70.8 MiB | 96.3 MiB | 443 | 27 | 10 | 22 |
| 62 s | 206.1 | 367.9 | 452 | 26 | 10 | 24 |
| 123 s | 348.7 | 655.1 | 452 | 26 | 10 | 24 |
| 308 s | 366.6 | 696.5 | 450 | 26 | 13 | 35 |
| 596 s | 366.6 | 696.4 | 448 | 25 | 13 | 35 |
| 904 s | 366.6 | 696.4 | 448 | 25 | 13 | 35 |
| 1192 s | 366.6 | 696.4 | 448 | 25 | 13 | 35 |
| 1501 s | 366.6 | 696.4 | 448 | 25 | 13 | 35 |
| 1788 s | 366.6 | 696.4 | 448 | 25 | 13 | 35 |

All growth happens in the first two minutes, which is cache fill. The working set reaches 95% of
its final value at t=123 s. From t=308 s to the last sample none of the six readings moves.
Second-half slopes: working set +0.000 MiB/min, private bytes -0.000 MiB/min, handles -0.043/min,
threads -0.011/min. The process stayed alive and responsive throughout, with no crash and no
stall.

Under this mixed cadence there is no observable growth in memory, handles, or GDI/USER objects. The
caches hold the process at budget, which is the point of having a budget. The final 696 MiB of
private bytes exceeds the 512 MiB CPU cache ceiling because it also carries GPU textures, the
WIC/DXGI driver-side allocations, and the process heap. This page does not attribute that further,
because it was not measured.

Limits: this is not display-side frame-rate stability, which needs PresentMon or ETW, and dedicated
GPU memory was not sampled per point (`nvidia-smi`'s per-process figure excludes shared memory).
Inputs were message-posted. No real cursor or keyboard was touched.

## Not measured

- Input-to-photon. It needs PresentMon, ETW, or an external capture. On this machine
  `presentmon.exe` does not exist and the Windows Performance Toolkit is not installed
  (`wpa.exe` missing, only `wpr.exe` is present), so this round neither captured nor analysed.
  Unlocking it needs two things: downloading `presentmon`, a new external tool, and running the
  capture elevated for ETW. What it would buy is the moment a frame reaches the display plus
  per-frame present intervals, which turns every "Present returned" figure on this page into an
  end-to-end one. Both are outside this round's boundaries (no installs, no elevation).
- First launch after an actual reboot, and cold driver state. The two approximations above cover a
  freshly created user-state directory and a first-executed binary. They cannot stand in for the
  system file cache, cold driver state, or the boot-time scan. A reboot is required, which is
  outside scope.
- Monitors and scaling factors other than 168 DPI. This machine has a single 4K panel at 175%
  scaling (168 DPI). What is missing is hardware, not permission: there is no second display and no
  other scaling step to switch to. Covering this needs a box where scaling can change or a
  different-DPI monitor attached, to check window metrics, checker cell width, and the tile
  viewport against 96/120/144/192 DPI.
- Attribution of viewport tail latency, and anything on the display side of Present. Wheel, pan,
  and reset latency per bucket are measured in the section above. Their 1.4–5 ms extremes and the
  two-cluster `pan_drag` p50 are still unattributed.

## Re-running

```powershell
# Cold start: real processes, per-round JSON under -TestRoot
pwsh -NoProfile -File scripts\bench_cold_start.ps1 -Runs 9 -Sensitivity

# Continuous flips and the segment report
cargo test --release --locked -- --exact --ignored app::tests::release_flip_throughput_profile --nocapture

# Wheel / pan / reset latency per bucket (20 samples per bucket per round; run it 4 times to
# reproduce the round-to-round spread in the table above)
cargo test --release --locked -- --exact --ignored app::tests::release_input_to_present_profile --nocapture
```

The probe prints `PERF_METRIC name=input_<bucket> ...` lines plus `INPUT_ROUND` and
`INPUT_CONTROL` lines carrying per-round p50, max, and the idle-frame control count.
