#requires -Version 7.0
# Single unattended verification gate for Pixstride PRs: static checks, unit tests,
# documentation checks, release build, and real-HWND / D3D11 SwapChain probes.
[CmdletBinding()]
param(
    [string]$TestRoot = '',
    [switch]$SkipReleaseProbes
)

$ErrorActionPreference = 'Stop'
Set-StrictMode -Version Latest

$repo = [IO.Path]::GetFullPath((Join-Path $PSScriptRoot '..'))
$resolvedBase = if ($TestRoot) {
    $TestRoot
} elseif ($env:PIXSTRIDE_TEST_ROOT) {
    $env:PIXSTRIDE_TEST_ROOT
} else {
    [IO.Path]::GetFullPath((Join-Path $repo '..\..\logs\pixstride-verify'))
}
if (-not (Test-Path -LiteralPath $resolvedBase)) {
    $null = New-Item -ItemType Directory -Path $resolvedBase -Force
}
$base = (Get-Item -LiteralPath $resolvedBase).FullName
if ($base -eq $repo -or $base.StartsWith($repo + [IO.Path]::DirectorySeparatorChar, [StringComparison]::OrdinalIgnoreCase)) {
    throw 'Verification root must be outside this repository.'
}
for ($parent = Get-Item -LiteralPath $base; $null -ne $parent; $parent = $parent.Parent) {
    if ($parent.Attributes -band [IO.FileAttributes]::ReparsePoint) {
        throw 'Verification root must not contain reparse points.'
    }
}

$run = Join-Path $base ('verify-' + [guid]::NewGuid().ToString('N'))
$null = New-Item -ItemType Directory -Path $run
$saved = @{}
$overrides = @{
    PIXSTRIDE_TEST_ROOT = $run
    PIXSTRIDE_TILE_CACHE = (Join-Path $run 'tiles-default')
    PIXSTRIDE_TILE_CACHE_GIB = '2'
    PIXSTRIDE_STRESS_IMAGE = $null
    PIXSTRIDE_APPROVED_LARGE_CACHE = $null
}

$report = [ordered]@{
    Commit = ''
    RunDirectory = $run
    Status = 'Running'
    Steps = @()
}

function Save-Report {
    $report | ConvertTo-Json -Depth 5 | Set-Content -LiteralPath (Join-Path $run 'verify-report.json') -Encoding utf8
}

function Invoke-GateStep([string]$Name, [string]$Exe, [string[]]$CommandArguments, [hashtable]$StepEnv = @{}, [switch]$RequireTested) {
    $log = Join-Path $run ($Name + '.log')
    $prev = @{}
    foreach ($k in $StepEnv.Keys) {
        $prev[$k] = [Environment]::GetEnvironmentVariable($k, 'Process')
        [Environment]::SetEnvironmentVariable($k, $StepEnv[$k], 'Process')
    }
    $sw = [Diagnostics.Stopwatch]::StartNew()
    try {
        & $Exe @CommandArguments *> $log
        $code = $LASTEXITCODE
    } finally {
        $sw.Stop()
        foreach ($k in $prev.Keys) {
            [Environment]::SetEnvironmentVariable($k, $prev[$k], 'Process')
        }
    }
    $entry = [ordered]@{
        Name = $Name
        ExitCode = $code
        ElapsedMs = [math]::Round($sw.Elapsed.TotalMilliseconds, 1)
        Log = $log
    }
    $report.Steps += $entry
    Save-Report
    Write-Host ("[{0}] {1} ({2} ms)" -f ($(if ($code -eq 0) { 'PASS' } else { 'FAIL' }), $Name, $entry.ElapsedMs))
    if ($code -ne 0) {
        $report.Status = 'Failed'
        Save-Report
        throw "Verification step failed: $Name. Inspect $log"
    }
    $text = Get-Content -LiteralPath $log -Raw
    if ($RequireTested) {
        # 过滤器打错时 cargo test 跑 0 个用例仍退出 0；探针步骤必须真的执行了用例。
        $m = [regex]::Matches($text, 'test result: ok\. (\d+) passed')
        $total = 0
        foreach ($g in $m) { $total += [int]$g.Groups[1].Value }
        if ($total -lt 1) {
            $report.Status = 'Failed'
            Save-Report
            throw "Verification step $Name executed zero tests. Check the test path in this script."
        }
    }
    return $text
}

# 探针"跑过了"不等于"证明了东西"：过滤器打错、断言被删、或者只跑了恒等档，都能让
# test result: ok 照样出现。所以每个探针步骤还要按名字核它自己打印的判别字段。
function Require-Pattern([string]$Text, [string]$Pattern, [int]$Minimum, [string]$Step) {
    $found = @([regex]::Matches($Text, $Pattern))
    if ($found.Count -lt $Minimum) {
        $report.Status = 'Failed'
        Save-Report
        $count = $found.Count
        throw "Verification step $Step printed $count match(es) for /$Pattern/, expected at least $Minimum."
    }
    return $found
}

Push-Location $repo
try {
    foreach ($key in $overrides.Keys) {
        $saved[$key] = [Environment]::GetEnvironmentVariable($key, 'Process')
        [Environment]::SetEnvironmentVariable($key, $overrides[$key], 'Process')
    }
    $report.Commit = (& git rev-parse HEAD).Trim()
    Save-Report
    Write-Host "Pixstride unattended PR verification: $run"

    $null = Invoke-GateStep 'cargo-fmt' 'cargo' @('fmt', '--all', '--', '--check')
    $null = Invoke-GateStep 'cargo-clippy' 'cargo' @('clippy', '--all-targets', '--locked', '--', '-D', 'warnings')
    $null = Invoke-GateStep 'cargo-test' 'cargo' @('test', '--locked')
    $null = Invoke-GateStep 'docs-check' 'python' @('-B', 'scripts/check_docs.py')
    $null = Invoke-GateStep 'docs-tests' 'python' @('-B', '-m', 'unittest', 'discover', '-s', 'scripts/tests')
    $null = Invoke-GateStep 'cargo-build-release' 'pwsh' @('-NoProfile', '-File', 'scripts/verify_icons.ps1', '-Build')

    if (-not $SkipReleaseProbes) {
        $a1Probe = Invoke-GateStep 'probe-a1-recovery' 'cargo' @('test', '--release', '--locked', 'large::cache::recovery_tests::release_a1_recovery_probe', '--', '--exact', '--ignored', '--nocapture') -RequireTested
        if ($a1Probe -notmatch 'warm_p50_us=(\d+)') { throw 'probe-a1-recovery missing warm_p50_us' }
        if ([int]$Matches[1] -gt 1000) { throw "probe-a1-recovery warm_p50_us regressed: $($Matches[1]) us > 1000 us" }

        $a1Cache = Join-Path $run 'tiles-a1-viewer'
        $null = New-Item -ItemType Directory -Path $a1Cache
        $a1Viewer = Invoke-GateStep 'probe-a1-unattended-viewer' 'cargo' @('test', '--release', '--locked', 'app::fullscreen_tests::release_a1_unattended_viewer_recovery', '--', '--exact', '--ignored', '--nocapture') -RequireTested @{
            PIXSTRIDE_TILE_CACHE = $a1Cache
        }
        $hits = @([regex]::Matches($a1Viewer, 'Tile cache: hit=(true|false)') | ForEach-Object { $_.Groups[1].Value })
        if (($hits -join ',') -ne 'false,true,false,false,false,true') {
            throw "Unexpected A1 cache hit sequence: $($hits -join ',')"
        }

        $null = Invoke-GateStep 'probe-tile-gpu-readback' 'cargo' @('test', '--release', '--locked', 'renderer::d3d11::tests::release_tile_gpu_readback', '--', '--exact', '--ignored', '--nocapture') -RequireTested
        # 棋盘背景的不变性守卫：探针自己打印的三条判据必须出现，否则等于没验。
        # 此前它只能靠人工显式运行，删掉背景绘制或让棋盘重新跟回视图都不会让门禁变红。
        $checkerProbe = Invoke-GateStep 'probe-checker-background-gpu-pixels' 'cargo' @('test', '--release', '--locked', 'renderer::d3d11::view_tests::release_checker_background_gpu_pixels', '--', '--exact', '--ignored', '--nocapture') -RequireTested
        if ($checkerProbe -notmatch 'exact_pixels=(\d+)') { throw 'probe-checker-background-gpu-pixels missing exact_pixels' }
        if ([int]$Matches[1] -lt 20000) { throw "probe-checker-background-gpu-pixels exact_pixels too small: $($Matches[1])" }
        if ($checkerProbe -notmatch 'pan_invariant=\[[^\]]{5,}\]') { throw 'probe-checker-background-gpu-pixels missing pan_invariant evidence' }
        if ($checkerProbe -notmatch 'zoom2_pan32_identical=true') { throw 'probe-checker-background-gpu-pixels zoom/pan invariance not proven' }
        if ($checkerProbe -notmatch 'resize_overlap_identical=true') { throw 'probe-checker-background-gpu-pixels resize anchor not proven' }
        if ($checkerProbe -notmatch 'cell_screen_px_measured=100%:32x32 150%:32x32 200%:32x32') { throw 'probe-checker-background-gpu-pixels cell width not a constant 32 screen pixels at all three zooms' }
        $null = Invoke-GateStep 'probe-view-transform-gpu-pixels' 'cargo' @('test', '--release', '--locked', 'renderer::d3d11::view_tests::release_view_transform_gpu_pixels', '--', '--exact', '--ignored', '--nocapture') -RequireTested
        $null = Invoke-GateStep 'probe-fullscreen-gpu-pixels' 'cargo' @('test', '--release', '--locked', 'renderer::d3d11::view_tests::release_fullscreen_gpu_pixels', '--', '--exact', '--ignored', '--nocapture') -RequireTested
        $fullscreenCache = Join-Path $run 'tiles-fullscreen-viewer'
        $null = New-Item -ItemType Directory -Path $fullscreenCache
        $null = Invoke-GateStep 'probe-fullscreen-viewer' 'cargo' @('test', '--release', '--locked', 'app::fullscreen_tests::release_fullscreen_viewer', '--', '--exact', '--ignored', '--nocapture') -RequireTested @{
            PIXSTRIDE_TILE_CACHE = $fullscreenCache
        }

        # 以下六步是本轮（P5 任务 3）纳入的关键回归防线。候选探针在纳入前各实测三轮，
        # 18/18 绿且读数一致（receipt-gate-candidates.txt），且都不写宿主剪贴板/回收站。
        # 瓦片 90° 的 GPU 回读：曾经只能人工显式跑，删掉 shader 的 uv 轴交换不会让门禁变红。
        $tileRotation = Invoke-GateStep 'probe-tile-rotation-gpu-readback' 'cargo' @('test', '--release', '--locked', 'renderer::d3d11::tests::release_tile_rotation_gpu_readback', '--', '--exact', '--ignored', '--nocapture') -RequireTested
        $null = Require-Pattern $tileRotation 'orientation=90CW' 1 'probe-tile-rotation-gpu-readback'
        $null = Require-Pattern $tileRotation 'uv_axis_swap=shader' 1 'probe-tile-rotation-gpu-readback'
        $null = Require-Pattern $tileRotation 'blended=\d+ passed' 1 'probe-tile-rotation-gpu-readback'

        # 超大 JPEG 瓦片回读：四档都必须逐像素等值，bad_channels 是 RGBA 四通道全比而不是单通道。
        $tileJpeg = Invoke-GateStep 'probe-tile-jpeg-gpu-readback' 'cargo' @('test', '--release', '--locked', 'renderer::d3d11::tests::release_tile_jpeg_gpu_readback', '--', '--exact', '--ignored', '--nocapture') -RequireTested
        $null = Require-Pattern $tileJpeg 'worst_delta=0 bad_channels=0' 4 'probe-tile-jpeg-gpu-readback'

        # 带 EXIF 方向的超大 JPEG 瓦片回读：32 档 = EXIF 1..8 全部 × native/R/H/H+R。
        # 八档都要：5/7（transpose/transverse）是唯一"换轴且镜像"同时置位的组合，
        # 只测 1/2/3/6/8 会漏掉 destination 符号与 swap_uv 同真这条分支（异厂商审阅 P5-E2）。
        # 只数 20 档还不够：必须至少有一档是**源方向自己**把轴换了（EXIF 6/8 的 native 档 swap=true），
        # 否则探针退化成"只有按键能换轴"就白跑了。
        $tileExif = Invoke-GateStep 'probe-tile-exif-gpu-readback' 'cargo' @('test', '--release', '--locked', 'renderer::d3d11::tests::release_tile_exif_orientation_gpu_readback', '--', '--exact', '--ignored', '--nocapture') -RequireTested
        $null = Require-Pattern $tileExif 'worst_delta=0' 32 'probe-tile-exif-gpu-readback'
        $null = Require-Pattern $tileExif 'EXIF [68] native:.*swap=true' 1 'probe-tile-exif-gpu-readback'
        $null = Require-Pattern $tileExif 'EXIF 1 native:.*swap=false' 1 'probe-tile-exif-gpu-readback'

        # 动图 WebP 的 GPU 帧回读：两条夹具各自的精确像素数 + 额度守恒。
        $webpGpu = Invoke-GateStep 'probe-webp-gpu-frames' 'cargo' @('test', '--release', '--locked', 'renderer::d3d11::animation::tests::release_webp_gpu_frames', '--', '--exact', '--ignored', '--nocapture') -RequireTested
        $null = Require-Pattern $webpGpu 'exact_pixels=96' 1 'probe-webp-gpu-frames'
        $null = Require-Pattern $webpGpu 'exact_pixels=24' 1 'probe-webp-gpu-frames'
        $null = Require-Pattern $webpGpu 'credit_peak=2 final_credits=0' 2 'probe-webp-gpu-frames'

        # 动图 WebP 的内存上界：两 Credit 是 GIF 与 WebP 共享的前提，所以这里同时是 GIF 的防线。
        $webpMemory = Invoke-GateStep 'probe-webp-animation-memory' 'cargo' @('test', '--release', '--locked', 'image::animation::webp_tests::release_webp_animation_memory', '--', '--exact', '--ignored', '--nocapture') -RequireTested
        $null = Require-Pattern $webpMemory 'credit_peak=2' 1 'probe-webp-animation-memory'
        $null = Require-Pattern $webpMemory 'queued_peak=2' 1 'probe-webp-animation-memory'
        $null = Require-Pattern $webpMemory 'final_credits=0' 1 'probe-webp-animation-memory'

        # 动图 APNG 的内存上界：约 2,100 行 APNG 代码此前在门禁里零守卫（P5-REVIEW-C1）。
        # medium 与 medium-previous 是同一画布/帧数的两份字节，差别只在有没有 DISPOSE_OP_PREVIOUS，
        # 于是 animation_peak 的差额 524288 正好一整幅画布，证明"恢复快照进了预算而不是白拿"。
        $apngMemory = Invoke-GateStep 'probe-apng-animation-memory' 'cargo' @('test', '--release', '--locked', 'image::animation::apng_tests::release_apng_animation_memory', '--', '--exact', '--ignored', '--nocapture') -RequireTested
        $null = Require-Pattern $apngMemory 'credit_peak=2' 3 'probe-apng-animation-memory'
        $null = Require-Pattern $apngMemory 'final_credits=0' 3 'probe-apng-animation-memory'
        # 三个 case 各报一次 animation_peak；medium-previous 比 medium 多整整一幅画布（524288），
        # 这就是"DISPOSE_OP_PREVIOUS 的恢复快照进了预算而不是白拿"的证据。
        $null = Require-Pattern $apngMemory 'case=medium ' 1 'probe-apng-animation-memory'
        $null = Require-Pattern $apngMemory 'case=medium-previous ' 1 'probe-apng-animation-memory'
        $null = Require-Pattern $apngMemory 'animation_peak=2097152' 1 'probe-apng-animation-memory'
        $null = Require-Pattern $apngMemory 'animation_peak=2621440' 1 'probe-apng-animation-memory'
        $null = Require-Pattern $apngMemory 'animation_peak=33554432' 1 'probe-apng-animation-memory'

        # 动图 APNG 的 GPU 帧回读：帧走生产上传函数进 D3D11，回读纹理与手写像素表逐字节比对，
        # 两条夹具都必须出现 alpha 0 像素（一条来自 SOURCE 擦除、一条来自 BACKGROUND 恢复）。
        $apngGpu = Invoke-GateStep 'probe-apng-gpu-frames' 'cargo' @('test', '--release', '--locked', 'renderer::d3d11::animation::tests::release_apng_gpu_frames', '--', '--exact', '--ignored', '--nocapture') -RequireTested
        # blend-alpha 3 帧 × 8 像素 = 24；opaque-background 2 轮 × 3 帧 × 8 像素 = 48；
        # large-rectangles 256×128 × 3 帧 = 98304（P6 审阅 F5 并入本步，此前无人钉住）。
        $null = Require-Pattern $apngGpu 'case=blend-alpha ' 1 'probe-apng-gpu-frames'
        $null = Require-Pattern $apngGpu 'case=opaque-background ' 1 'probe-apng-gpu-frames'
        $null = Require-Pattern $apngGpu 'case=large-rectangles ' 1 'probe-apng-gpu-frames'
        $null = Require-Pattern $apngGpu 'exact_pixels=24' 1 'probe-apng-gpu-frames'
        $null = Require-Pattern $apngGpu 'exact_pixels=48' 1 'probe-apng-gpu-frames'
        $null = Require-Pattern $apngGpu 'exact_pixels=98304' 1 'probe-apng-gpu-frames'
        $null = Require-Pattern $apngGpu 'credit_peak=2 final_credits=0' 3 'probe-apng-gpu-frames'
        $null = Require-Pattern $apngGpu 'transparent_pixels=' 2 'probe-apng-gpu-frames'

        # 行批流式内存（P6 重写后纳入）：改用产品自报的 owned_row_bytes（路径级、确定量），不再用
        # 子进程 PeakWorkingSet64 差值（全进程指标，P4 审阅记过它方差近 90%）。三轮实测逐字节一致
        # （4161536→12615680，见 receipt-p6-streaming-memory.txt），无窗口、无宿主副作用。
        $streamMemory = Invoke-GateStep 'probe-streaming-memory' 'cargo' @('test', '--release', '--locked', 'large::stream::tests::release_streaming_memory_probe', '--', '--exact', '--ignored', '--nocapture') -RequireTested
        $null = Require-Pattern $streamMemory 'owned_row_bytes=4161536' 1 'probe-streaming-memory'
        $null = Require-Pattern $streamMemory 'owned_row_bytes=12615680' 1 'probe-streaming-memory'

        # 条带内存契约：判据是产品自报的条带字节数，不是子进程峰值工作集。3072 边长整幅 37,748,736
        # 字节，条带缓冲按 `stride × min(128, row_bytes/stride)` 的设计恰为 1,572,864（12,288 × 128），
        # 1024 档为 524,288（4,096 × 128）；两档行数同被 128 夹住，所以面积 9 倍只让条带涨 3 倍。
        # peak_working_set 仍然打印，但它是**全进程**指标、首轮与后续轮差一个量级（台账 P5），
        # 只作为信息核对"采样脚本确实跑起来了"，不再对它的数值设门。
        $bandMemory = Invoke-GateStep 'probe-wic-band-memory' 'cargo' @('test', '--release', '--locked', 'large::stream::tests::release_wic_band_memory_probe', '--', '--exact', '--ignored', '--nocapture') -RequireTested
        $null = Require-Pattern $bandMemory 'full_frame_bytes=37748736' 2 'probe-wic-band-memory'
        $null = Require-Pattern $bandMemory 'owned_row_bytes=524288' 1 'probe-wic-band-memory'
        $null = Require-Pattern $bandMemory 'owned_row_bytes=1572864' 2 'probe-wic-band-memory'
        $null = Require-Pattern $bandMemory 'edge=3072 full_frame_bytes=37748736 owned_row_bytes=1572864 peak_working_set=\d+' 2 'probe-wic-band-memory'
        $null = Require-Pattern $bandMemory 'edge=1024 full_frame_bytes=4194304 owned_row_bytes=524288 peak_working_set=\d+' 1 'probe-wic-band-memory'
        $null = Require-Pattern $bandMemory 'peak_working_set=' 3 'probe-wic-band-memory'

        # 跳转框拉伸契约（负责人反馈「太小，而且不支持拉伸」）。探针把一扇真窗口按最小、1.5 倍、
        # 2 倍、工作区四档改尺寸，逐控件回读矩形并断言都在客户区内。门禁这里只核对两件与 DPI、
        # 系统字体无关的事实：四档都确实量到 10 个控件，且列表高度逐档严格增加。具体像素数随
        # 字体度量浮动，不进断言——把 352 这种数字写死会变成第二台"随机变红的机器"。
        $jumpResize = Invoke-GateStep 'probe-jump-resize' 'cargo' @('test', '--release', '--locked', 'window::choice::tests::release_jump_resize_probe', '--', '--exact', '--ignored', '--nocapture') -RequireTested
        $null = Require-Pattern $jumpResize '控件数=10' 4 'probe-jump-resize'
        $bodies = @(Require-Pattern $jumpResize '列表=\(\d+,\d+\) (\d+)x(\d+)' 4 'probe-jump-resize' | ForEach-Object { [int]$_.Groups[2].Value })
        $anchors = @(Require-Pattern $jumpResize '计数行 y=(\d+)' 4 'probe-jump-resize' | ForEach-Object { [int]$_.Groups[1].Value })
        for ($index = 1; $index -lt $bodies.Count; $index++) {
            if ($bodies[$index] -le $bodies[$index - 1]) {
                $report.Status = 'Failed'
                Save-Report
                throw "probe-jump-resize 列表高度没有逐档增加：$($bodies -join ' -> ')"
            }
        }
        for ($index = 1; $index -lt $anchors.Count; $index++) {
            if ($anchors[$index] -le $anchors[$index - 1]) {
                $report.Status = 'Failed'
                Save-Report
                throw "probe-jump-resize 底部锚点没有随窗口下移：$($anchors -join ' -> ')"
            }
        }

        # AVIF/HEIC 的 WIC 取证（goal4 T1 备好的探针，goal5 W3 纳管为第 24 步）。
        # CI 上这条走的是「缺组件」分支：windows-latest 镜像不装 HEIF/AVIF 商店包，探针把失败码
        # 折算成三种已认账形状之一，第四种当场报错。那张码表由默认用例
        # avif_heic_failure_codes_map_to_recorded_shapes 在 CI 每轮守住，所以不担心这条步空转。
        # 门禁只核对与「组件在不在」无关的三件事：两份夹具各被处理一次、汇总行的计数自洽。
        $avifProbe = Invoke-GateStep 'probe-avif-heic-wic-codec' 'cargo' @('test', '--release', '--locked', 'image::formats_tests::release_avif_heic_wic_codec_probe', '--', '--exact', '--ignored', '--nocapture') -RequireTested
        $null = Require-Pattern $avifProbe 'SAMPLE formats-avif-64x48\.avif open=' 1 'probe-avif-heic-wic-codec'
        $null = Require-Pattern $avifProbe 'SAMPLE formats-heic-64x48\.heic open=' 1 'probe-avif-heic-wic-codec'
        $null = Require-Pattern $avifProbe 'WIC-CODEC-PROBE samples=2 decoded=(\d+) missing_codec=(\d+)' 1 'probe-avif-heic-wic-codec'

        # 设备丢失后的像素级证据（goal4 T3 备好的探针，goal5 W3 纳管为第 25 步）。
        # 缝只改第 1 次 Present 的返回码：探针必须交出「重建后与同内容新建路径逐字节相同」的对照，
        # 并换出新的 device 与 swap chain。缝位置由本步自带的环境变量给出——没有缝就没有这条通路，
        # 探针自己会在缺变量时拒绝运行（不是静默跳过）。
        $deviceLost = Invoke-GateStep 'probe-device-lost-rebuild' 'cargo' @('test', '--release', '--locked', 'renderer::d3d11::tests::release_device_lost_rebuild_gpu_readback', '--', '--exact', '--ignored', '--nocapture') -RequireTested @{
            PIXSTRIDE_TEST_DEVICE_LOST_AT_FRAME = '1'
        }
        $null = Require-Pattern $deviceLost 'pixels_compared=1024 equal_against_fresh_renderer=true' 1 'probe-device-lost-rebuild'
        $null = Require-Pattern $deviceLost 'seam_fired=1 present=0x887A0005' 1 'probe-device-lost-rebuild'
        $null = Require-Pattern $deviceLost 'Device lost recovery: rebuilt device and swap chain on the same HWND after 1 attempt' 1 'probe-device-lost-rebuild'
        # 「旧链必须先销毁」这句话的可读回证据（goal5 W2a）：本侧仍持有一条 flip 链时，
        # 走同一条 build_device_objects 必须被 DXGI 拒绝，并交出原始 HRESULT。
        # 这条断言之外的半边由本步已有的成功读数承担——真实重建先释放旧链，所以它建得出来、
        # 像素对照才存在。留一份引用跨过重建会直接把新建打成 E_ACCESSDENIED（见 verification 篇）。
        $null = Require-Pattern $deviceLost 'SECOND_CHAIN_ON_LIVE_HWND rejected 0x' 1 'probe-device-lost-rebuild'
        $null = Require-Pattern $deviceLost 'RETAINED_OLD_CHAIN_BLOCKS_CREATE rejected 0x' 1 'probe-device-lost-rebuild'
        $null = Require-Pattern $deviceLost 'NEW_CHAIN_BACK_BUFFER ok=1' 1 'probe-device-lost-rebuild'
    }

    $report.Status = 'Passed'
    Save-Report
    Write-Host "PR verification passed. Report: $(Join-Path $run 'verify-report.json')"
} finally {
    foreach ($key in $saved.Keys) {
        [Environment]::SetEnvironmentVariable($key, $saved[$key], 'Process')
    }
    Pop-Location
}
