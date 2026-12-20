[English](performance.md) | [简体中文](../zh-CN/performance.md)

<!-- doc-id: performance; revision: 4; status: active -->

# Measured performance

On 2026-12-19, Pixstride took a median of 208.5 ms to start and present a 900×620 PNG on the
test machine. For 174 image changes, the median time from requesting an image change to the
return of `Present` was 184 µs. Neither measurement records when the screen emitted light.

## Conditions

| Item | Value |
|---|---|
| Date | 2026-12-19 |
| Machine | RTX 4080 SUPER, 4K panel at 168 DPI (175% scaling), Windows 11 build 26300 |
| Default build | `cargo build --release --locked`, branch `main` = `b67c528` |
| Sample volume | system drive C: (NVMe), test files and cache under `PIXSTRIDE_TEST_ROOT` |
| Tools | `scripts/bench_cold_start.ps1`, probe `app::tests::release_flip_throughput_profile`, probe `app::tests::release_input_to_present_profile` |
| Foreground | The script called `LockSetForegroundWindow` with `LSFW_LOCK`. The call failed on this machine. |

The input tests sent window messages. The first-launch comparisons and viewport tests used
different builds, identified in their sections. Compare results within each test. A difference
between builds or separate runs cannot by itself establish the effect of a change. In earlier
tests on the same machine, results on a hard disk varied by ±25% between runs.

In the tables, n counts observations of the stated event. The median is p50 and the 95th
percentile is p95. Individual launch times and process samples describe a particular run.

## Cold start, from process creation to the first Present

The benchmark launched a new release process for each sample. It used the application renderer
and wrote the timeline to the file specified by `PIXSTRIDE_COLD_START_PROBE`. The interval
`total_us` starts at `process_start` inside `app::run` and ends at `first_image_present`, after
`Present` returns for the first frame containing the image. It excludes time before the startup
marker. Here, a cold start means a new process, with no reboot between launches.

| Case | n | p50 | min | max |
|---|---|---|---|---|
| 900×620 PNG with 40 other images in the directory | 9 | 208.5 ms | 203.6 ms | 230.8 ms |
| 150×103 BMP (small image) | 7 | 214.2 ms | 202.3 ms | 219.6 ms |
| 3000×2200 PNG (large image) | 7 | 212.7 ms | 206.9 ms | 222.2 ms |

For the 900×620 PNG, the median time to create the device with `D3D11CreateDevice` was
190.4 ms, or 91.3% of the median startup time. The table expresses each segment median as
a percentage of 208.5 ms.

| Segment | p50 | Share |
|---|---|---|
| `D3D11CreateDevice` (`device_creation_us`) | 190.4 ms | 91.3% |
| D3D initialization (`d3d_init_us`, including device and swap chain creation) | 195.5 ms | 93.7% |
| Window creation (`window_startup_us`) | 8.79 ms | 4.2% |
| Swap chain creation and frame-latency setup | 3.92 ms | 1.9% |
| Shader and render-state setup | 0.31 ms | 0.1% |
| Decode (`decode_us`) | 5.66 ms | 2.7% |
| Time in `Present` | 0.98 ms | 0.5% |

Some intervals overlap. D3D initialization includes device creation. The cross-thread interval
`upload_present_us` runs from `decode_returned` to `first_image_present`.
Its p50 was 161.7 ms (77.5% of the startup median), including time that overlapped device
creation. The shares add up to more than 100% because they count some time twice.

Decoding ran in parallel with device creation. The large PNG took 14.58 ms to decode,
about 44 times the 0.33 ms for the small BMP. Median startup times differed by only 0.7%
between these two tests.

In the 900×620 group, the first launch took 230.8 ms. The other eight had a median of 207.2 ms.

### Two approximations of the first launch

On 2026-12-19, two additional tests used a release executable from `main` at `fb29cb5`.
Each test compared two conditions on that build. The `b67c528` results above are separate.
Both tests opened a 900×620 PNG with 40 other images in the directory.

In each run, `bench_cold_start.ps1` alternated between the two conditions to reduce
the effect of changes in temperature over time. The first test used an existing user state
directory as the control. The second used an executable that had already run.

| First launch condition | Pairs | Control p50 | First launch p50 | Difference in p50 | Control spread |
|---|---|---|---|---|---|
| New `%LOCALAPPDATA%` directory, including creation of `settings.ini` and navigation state | 6 pairs | 204.8 ms | 208.1 ms | +3.3 ms (+1.6%) | 19.7 ms |
| First run of a copy of the same executable, scanned as a new file | 5 pairs | 214.6 ms | 224.3 ms | +9.7 ms (+4.5%) | 65.0 ms |

Both differences in medians fell within the variation observed in their respective controls.
These tests could not distinguish the effects of creating user state or scanning a new file
from that variation. Neither test measured the cost of a scan separately. Device creation took
178–206 ms across the four conditions and remained the largest measured part of startup.

Neither test reproduced the first launch after a reboot or a launch before any process
had used the GPU driver.

## Warm path, from input to Present (application side)

For 174 image changes, the time from requesting an image change to the return of `Present` had
a p50 of 184 µs. For the 147 GPU cache hit samples, p50 was 180 µs. Both timers start when the
application timestamps the request before handing it to the image loader. The flip probe stops
when it observes that `Present` has returned for the selected image. The renderer records GPU
hit times after `Present` returns.
The application measures Win32 message handling separately. For display timing, see
[Not measured](#not-measured).

The probe opened the first of 30 synthetic 1920×1080 images, alternating JPEG and PNG. It sent
arrow key messages at a target interval of 16 ms through the application's window procedure.
The render thread presented the images. Each of 3 round trips produced 58 image changes.
The probe repeated the test with 64×64 images as a control.

| Metric | n | min | p50 | p95 | max |
|---|---|---|---|---|---|
| Image change requested → `Present` returned (all passes) | 174 | 121 µs | 184 µs | 19,816 µs | 24,434 µs |
| Same, pass 1 (cold decodes included) | 58 | 121 µs | 224 µs | 23,135 µs | 24,434 µs |
| Same, pass 2 (caches warm) | 58 | 161 µs | 186 µs | 235 µs | 284 µs |
| Same, pass 3 | 58 | 149 µs | 173 µs | 210 µs | 261 µs |
| 64×64 control | 174 | 133 µs | 179 µs | 608 µs | 2,469 µs |

The application also recorded the following intervals. Each metric counts its own events.
The report includes activity outside the 174 image changes.

| Segment | n | p50 | p95 | max |
|---|---|---|---|---|
| Win32 input handled → state published | 180 | 0 µs | 0 µs | 21 µs |
| State published → render thread began processing the request | 205 | 139 µs | 18,854 µs | 195,271 µs |
| Render command preparation | 205 | 5 µs | 6 µs | 22 µs |
| The `Present` call itself | 205 | 39 µs | 56 µs | 979 µs |
| Image change requested → `Present` returned on a GPU cache hit | 147 | 180 µs | 224 µs | 2,711 µs |
| Worker time per initial decode request, including cache lookup | 29 | 10.68 ms | 12.58 ms | 17.43 ms |

The first pass included initial decodes and had a p95 of 23,135 µs. With warm caches, p95 fell
to 235 µs and 210 µs in passes 2 and 3. These figures do not isolate the cause of each delay.

Before a final verification pass, the counters recorded 146 GPU hits, 29 GPU misses, 100 CPU
cache hits, and 101 completed preloads. The probe printed the timing report after that pass.
The 147 GPU hit timings and the 146 hits on the counter cover different intervals.

## Viewport inputs: wheel zoom, drag pan, reset key

For each input type, the table reports the median of four p50 values, one per run.
Drag pan had the lowest median (100 µs) and reset had the highest (186 µs).
This probe starts its timer just before sending the input message to its own window. It stops
when the UI thread observes an increase in the `Present` sample count. The flip probe uses
different start and end events. Keep these durations separate from cross-thread startup
intervals such as `upload_present_us`.

The test build used `main` at `96d2352` with only the test probe added.
`app::tests::release_input_to_present_profile` has the `#[ignore]` attribute and runs only
when explicitly requested. Each of 4 independent runs included 5 rounds of 20 samples per
input type. Each run therefore contributed 100 samples per input type, for a total of 400.
The last two columns show how p95 and the maximum varied across runs.

| Input | p50 per run (4 runs) | Median of the four p50 values | p95 range | Max range |
|---|---|---|---|---|
| `wheel_in` | 178 / 175 / 181 / 151 µs | 176 µs | 312–338 µs | 784–4,640 µs |
| `wheel_out` | 166 / 204 / 189 / 176 µs | 182 µs | 321–337 µs | 366–5,074 µs |
| `pan_drag` | 76 / 125 / 123 / 78 µs | 100 µs | 97–166 µs | 133–318 µs |
| `key_reset` (key `0`) | 185 / 188 / 196 / 172 µs | 186 µs | 304–401 µs | 368–1,972 µs |

The probe used one synthetic 1920×1080 PNG. Two earlier versions measured repaints of an empty
canvas, so those results were withdrawn. The probe now checks the image and each input.

- Before timing, the probe waits for the first `Present` of the selected image to return.
  Each run recorded one directory scan, one WIC open and decode, and one first image
  `Present` return. The decode metric includes failures. The probe fails if any prerequisite
  count is zero or if loading or decoding fails.
- For each wheel input, the probe checks the direction of the change in `zoom`. A drag must
  change `pan`. The reset key must restore `zoom=1.0, pan=(0,0)`. The probe monitors each
  response for another 60 ms. It recorded no extra `Present` calls in those intervals.
- For `control_idle`, the probe sent `WM_MOUSEMOVE` with no button held. It recorded no new
  `Present` calls in 200 observation periods of 120 ms each across the four runs.

The p50 values for wheel zoom and reset varied by 14–23% across runs. For drag pan, two runs
had p50 values of 76–78 µs and two had 123–125 µs. Within each run, p95 for drag pan was about
20–40 µs above p50. Across all input types, p95 ranged from about 0.1 to 0.4 ms. Individual
samples of 1.4–5 ms occurred in every run. The tests did not identify the cause of those delays
or the difference between the two groups of drag timings.

The earlier readings of 142 and 148 µs on 2026-12-06 are historical observations. They do not
contribute to the four-run summary.

## Continuous flip throughput

In the 1920×1080 test, the probe observed a frame for all 174 selections over 3 round trips
through 30 images (`missed=0`). No selection went unpresented because a later one replaced it.
During key repeats, `key_repeat_gap` measures the interval between successive image change requests in
the same direction. Its p50 was 16.011 ms against a target of 16 ms. At that rate, the median
time from requesting an image change to the return of `Present` was under 0.2 ms. The test did
not measure display refreshes.

## Long-run stability (29.8 minutes, 88 samples)

A release process opened a directory of 40 synthetic 1920×1080 PNGs. The test sent 1480 inputs
(`RIGHT / + / - / 0 / wheel`) as window messages at 1.2 s intervals. It used no physical
mouse or keyboard input. The process remained responsive, with no observed crash or stall.

`t4-stability-driver.ps1` sampled the process every 20 s. `analyze-stability.py` summarized
the 88 samples in `stability.csv`. The table shows selected samples. Both memory columns use MiB.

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

The working set grew as the cache filled. At 123 s it reached 95% of its final value.
At 308 s and 596 s it was 366.6 MiB. Between those samples, private bytes fell from 696.5
to 696.4 MiB, handles from 450 to 448, and threads from 26 to 25. All six readings match
at the points shown from 596 s through 1788 s.

Over the second half of the run, the slopes were +0.000 MiB/min for the working set,
-0.000 MiB/min for private bytes, -0.043/min for handles, and -0.011/min for threads.
The samples showed no sustained growth in these resources or in GDI and USER object counts
during that period.

The final private byte count was about 696 MiB. The 512 MiB CPU cache limit applies only to
the cache. The test did not separate process heap use, texture storage, or WIC and DXGI
allocations. It did not sample dedicated GPU memory at each interval. The per-process reading
from `nvidia-smi` excludes shared memory. The test did not measure frame intervals at the display.

## Not measured

- **Display events.** PresentMon and Event Tracing for Windows (ETW) can provide frame timing
  events and intervals between frames. This machine lacked `presentmon.exe` and the Windows
  Performance Toolkit. Only `wpr.exe` was available, without `wpa.exe`. The proposed capture
  required downloading `presentmon` and running an elevated ETW session. The tests allowed
  neither installation nor elevation, so no trace was captured or analyzed.
- **Input to light output.** Neither a `Present` return nor a `Displayed` trace event measures
  when pixels emit light. Measuring that interval requires external equipment that records
  the input and the screen's light output. The tests used no such equipment.
- **First launch after reboot.** The tests did not reproduce the state of the system file cache
  or the boot-time scan after a reboot. They did not measure a launch before any process had
  used the GPU driver.
- **Other displays and scaling settings.** The only available display was a 4K panel at 175%
  scaling (168 DPI). No other scaling setting was available.
  Checking window dimensions, checkerboard cell width, and the tile viewport
  at 96/120/144/192 DPI requires another scaling setting or a different display.
- **Causes of long viewport delays.** The 1.4–5 ms samples and the two groups of `pan_drag`
  medians remain unexplained.

## Re-running

Set `PIXSTRIDE_TEST_ROOT` to a test directory outside the repository. The startup script
accepts `-TestRoot` to override that location. The commands below open windows. The attempt
to lock the foreground window failed on the test machine.

```powershell
# Start a new process for each sample and save each timeline as JSON.
pwsh -NoProfile -File scripts\bench_cold_start.ps1 -Runs 9 -Sensitivity

# Measure continuous image changes and report the individual intervals.
cargo test --release --locked -- --exact --ignored app::tests::release_flip_throughput_profile --nocapture

# Run this command four times for four independent viewport measurements.
cargo test --release --locked -- --exact --ignored app::tests::release_input_to_present_profile --nocapture
```

The viewport probe prints `PERF_METRIC name=input_<bucket> ...` for each input type over
one run. `INPUT_ROUND` gives p50 and the maximum for each round. `INPUT_CONTROL` reports
the number of new frames during the idle checks.
