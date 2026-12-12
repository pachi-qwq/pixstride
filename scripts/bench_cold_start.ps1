#requires -Version 7.0
# 冷启动首帧测量杠杆：真实启动 release 进程（不是 cfg(test) 内联），加载仓库外生成的
# 小图，采样 "进程锚点 -> 首帧图片 Present 返回" 的墙钟，跑 N 次取中位数，并按
# PERF_METRIC 行输出，供 scripts/bench_perf.ps1 与 decision.tsv 直接引用。
#
# 应用侧探针由 PIXSTRIDE_COLD_START_PROBE 环境变量启用（值为结果文件路径）。
# 未设置该变量时应用行为与本探针完全无关，正式运行不受影响。
[CmdletBinding()]
param(
    [int]$Runs = 15,
    [string]$TestRoot = '',
    [int]$Width = 900,
    [int]$Height = 620,
    [ValidateSet('png', 'bmp')]
    [string]$ImageKind = 'png',
    # 目标图所在目录里的其它图片数量（只按扩展名占位，不会被打开）。0 = 空目录场景。
    [int]$SiblingCount = 40,
    [int]$TimeoutMs = 25000,
    [switch]$SkipBuild,
    # A/B 交替采样：给出两个 exe 路径后，本轮 Runs 次启动按 a、b 交替进行，结果分列 a / b 两个 workload。
    # 用于"同一时间窗内对比改动前后"，避免分两次跑被机器温漂污染。
    [string]$ExeA = '',
    [string]$ExeB = '',
    # stdout 汇聚点：nul = 丢弃（最接近用户带控制台启动）；file = 写文件（会掺入磁盘/杀软 I/O 成本）。
    # 双臂对比时可用 SinkA/SinkB 分别指定，用来验证 I/O 本身在指标里占多少。
    [ValidateSet('file', 'nul')]
    [string]$StdoutSink = 'nul',
    [ValidateSet('file', 'nul')]
    [string]$SinkA = '',
    [ValidateSet('file', 'nul')]
    [string]$SinkB = '',
    # 每臂附加环境变量，形如 'PIXSTRIDE_SOMETHING=1'（可多条）。用于 A/B 运行时开关。
    [string[]]$EnvA = @(),
    [string[]]$EnvB = @(),
    # 灵敏度自检：再各跑若干次更小/更大的图，确认指标能区分工作量差异。
    [switch]$Sensitivity,
    [string]$SaveBaseline = '',
    [string]$CompareBaseline = ''
)

$ErrorActionPreference = 'Stop'
Set-StrictMode -Version Latest

$repo = [IO.Path]::GetFullPath((Join-Path $PSScriptRoot '..'))
$resolvedBase = if ($TestRoot) {
    $TestRoot
} elseif ($env:PIXSTRIDE_TEST_ROOT) {
    $env:PIXSTRIDE_TEST_ROOT
} else {
    [IO.Path]::GetFullPath((Join-Path $repo '..\..\logs\pixstride-bench'))
}
if (-not (Test-Path -LiteralPath $resolvedBase)) {
    $null = New-Item -ItemType Directory -Path $resolvedBase -Force
}
$base = (Get-Item -LiteralPath $resolvedBase).FullName
if ($base -eq $repo -or $base.StartsWith($repo + [IO.Path]::DirectorySeparatorChar, [StringComparison]::OrdinalIgnoreCase)) {
    throw 'Cold-start probe root must be outside this repository.'
}

$run = Join-Path $base ('cold-' + [guid]::NewGuid().ToString('N'))
$null = New-Item -ItemType Directory -Path $run
$workload = Join-Path $run 'workload'
$null = New-Item -ItemType Directory -Path $workload

$exe = Join-Path $repo 'target\release\pixstride.exe'

# 与 gate_nofocus.ps1 同样的前台锁：十几次真实启动会短暂显示窗口，但不抢键盘焦点。
Add-Type -Language CSharp @'
using System;
using System.Runtime.InteropServices;
public static class ForegroundLock {
    [DllImport("user32.dll")] public static extern bool LockSetForegroundWindow(uint uLockCount);
    public const uint LSFW_LOCK = 1;
    public const uint LSFW_UNLOCK = 2;
}
'@

Add-Type -AssemblyName System.Drawing

function New-SampleImage {
    param([string]$Path, [int]$W, [int]$H, [int]$Seed)
    $bmp = New-Object System.Drawing.Bitmap $W, $H, ([System.Drawing.Imaging.PixelFormat]::Format24bppRgb)
    try {
        $g = [System.Drawing.Graphics]::FromImage($bmp)
        try {
            $rect = New-Object System.Drawing.Rectangle 0, 0, $W, $H
            $brush = New-Object System.Drawing.Drawing2D.LinearGradientBrush(
                $rect,
                [System.Drawing.Color]::FromArgb(255, 22, 30, 46),
                [System.Drawing.Color]::FromArgb(255, 236, 220, 192),
                [System.Drawing.Drawing2D.LinearGradientMode]::ForwardDiagonal)
            $null = $g.FillRectangle($brush, $rect)
            $brush.Dispose()
            $rng = New-Object System.Random $Seed
            for ($i = 0; $i -lt 260; $i++) {
                $color = [System.Drawing.Color]::FromArgb(
                    $rng.Next(140, 256), $rng.Next(0, 256), $rng.Next(0, 256), $rng.Next(0, 256))
                $block = New-Object System.Drawing.SolidBrush $color
                $x = $rng.Next(0, [math]::Max(1, $W - 60))
                $y = $rng.Next(0, [math]::Max(1, $H - 60))
                $null = $g.FillRectangle($block, $x, $y, $rng.Next(6, 80), $rng.Next(6, 80))
                $block.Dispose()
            }
        }
        finally { $g.Dispose() }
        $fmt = if ($Path.EndsWith('.bmp')) {
            [System.Drawing.Imaging.ImageFormat]::Bmp
        }
        else {
            [System.Drawing.Imaging.ImageFormat]::Png
        }
        $bmp.Save($Path, $fmt)
    }
    finally { $bmp.Dispose() }
}

function Get-Percentile {
    param([long[]]$SortedValues, [double]$Fraction)
    if ($SortedValues.Count -eq 0) { return 0 }
    $index = [math]::Max(0, [int][math]::Ceiling($SortedValues.Count * $Fraction) - 1)
    return [long]$SortedValues[$index]
}

# 每次启动都重新采样的分段：进程锚点 -> 各里程碑（微秒，取自进程内单调时钟）。
$segmentMap = [ordered]@{
    window_startup_us       = @('process_start', 'window_created')
    render_thread_launch_us = @('render_spawned', 'render_thread_start')
    device_creation_us      = @('render_thread_start', 'device_ready')
    swap_chain_us           = @('device_ready', 'swapchain_ready')
    shader_setup_us         = @('swapchain_ready', 'shaders_ready')
    test_texture_us         = @('shaders_ready', 'test_textures_ready')
    renderer_finish_us      = @('test_textures_ready', 'renderer_ready')
    d3d_init_us             = @('render_thread_start', 'renderer_ready')
    identity_read_us        = @('open_requested', 'identity_read')
    probe_roundtrip_us      = @('probe_requested', 'probe_miss_ui')
    gate_to_decode_us       = @('identity_resolved', 'decode_queued')
    decode_queue_wait_us    = @('decode_queued', 'decode_started')
    decode_us               = @('decode_started', 'decode_done')
    decode_to_ui_us         = @('decode_done', 'decode_returned')
    upload_present_us       = @('decode_returned', 'first_image_present')
    blank_present_us        = @('render_thread_start', 'first_blank_present')
    scan_us                 = @('scan_started', 'scan_done')
    wait_first_work_us      = @('render_loop_start', 'work_taken')
    resize_buffers_us       = @('resize_buffers_start', 'resize_buffers_done')
    draw_call_us            = @('content_drawn', 'present_call_start')
    present_wait_us         = @('present_call_start', 'present_returned')
    present_tail_us         = @('present_returned', 'first_blank_present')
    startup_log_us          = @('first_blank_present', 'startup_log_done')
    # 首帧里与 D3D 初始化无关的那一段：改动探针往返/预解码类假设只看这里，避免被
    # D3D11CreateDevice 每次 ±10ms 的抖动淹没（同二进制对照实测）。
    post_init_tail_us       = @('renderer_ready', 'first_image_present')
    total_us                = @('process_start', 'first_image_present')
}

function Set-ArmEnv {
    param([string[]]$Pairs)
    foreach ($pair in $Pairs) {
        $index = $pair.IndexOf('=')
        if ($index -lt 1) { throw "Env 项必须是 KEY=VALUE：$pair" }
        [Environment]::SetEnvironmentVariable($pair.Substring(0, $index), $pair.Substring($index + 1), 'Process')
    }
}

function Clear-ArmEnv {
    param([string[]]$Pairs)
    foreach ($pair in $Pairs) {
        $index = $pair.IndexOf('=')
        if ($index -lt 1) { continue }
        [Environment]::SetEnvironmentVariable($pair.Substring(0, $index), $null, 'Process')
    }
}

function Measure-ColdStart {
    param([string]$ExePath, [string]$ImagePath, [string]$MarkerPath, [int]$LimitMs, [string]$OutFile, [string]$Sink = 'nul', [string[]]$ExtraEnv = @())

    $env:PIXSTRIDE_COLD_START_PROBE = $MarkerPath
    Set-ArmEnv $ExtraEnv
    # stdout 汇聚点会掺入写盘/杀软成本，正式采样默认丢到 NUL；stderr 始终留文件便于排障。
    $stdoutTarget = if ($Sink -eq 'nul') { 'NUL' } else { $OutFile }
    $sw = [Diagnostics.Stopwatch]::StartNew()
    $proc = Start-Process -FilePath $ExePath -ArgumentList @($ImagePath) `
        -RedirectStandardOutput $stdoutTarget -RedirectStandardError ($OutFile + '.err') `
        -PassThru
    $wall_us = -1
    try {
        while (-not (Test-Path -LiteralPath $MarkerPath)) {
            if ($proc.HasExited) { return $null }
            if ($sw.ElapsedMilliseconds -gt $LimitMs) { return $null }
            Start-Sleep -Milliseconds 1
        }
        $wall_us = [long]($sw.Elapsed.TotalMilliseconds * 1000)
    }
    finally {
        $sw.Stop()
        Clear-ArmEnv $ExtraEnv
        Remove-Item Env:PIXSTRIDE_COLD_START_PROBE -ErrorAction SilentlyContinue
    }

    $marks = @{}
    foreach ($line in (Get-Content -LiteralPath $MarkerPath)) {
        if ($line -match '^COLDSTART ([a-z0-9_]+)_us=(\d+)$') {
            $marks[$Matches[1]] = [long]$Matches[2]
        }
    }
    if (-not $marks.ContainsKey('first_image_present')) { return $null }

    # 探针写出时间线后已请求关闭；进程滞留说明退出路径有问题。
    $lingered = -not $proc.WaitForExit(8000)
    if ($lingered) {
        try { $null = $proc.Kill(); $null = $proc.WaitForExit(3000) } catch { }
    }

    $row = [ordered]@{
        wall_us   = $wall_us
        lingered  = $lingered
        open_file = $MarkerPath
    }
    foreach ($key in $segmentMap.Keys) {
        $pair = $segmentMap[$key]
        if ($key -eq 'renderer_finish_us' -and !$marks.ContainsKey('test_textures_ready')) {
            # 新版本无演示纹理；旧二进制仍按原分段汇总。
            $pair = @('shaders_ready', 'renderer_ready')
        }
        if ($marks.ContainsKey($pair[0]) -and $marks.ContainsKey($pair[1])) {
            $row[$key] = [long]($marks[$pair[1]] - $marks[$pair[0]])
        }
        else {
            $row[$key] = $null
        }
    }
    # 用户看到的第一帧：GDI 抢画与 D3D11 Present 取更早的那个。
    $endings = @()
    if ($marks.ContainsKey('first_image_present')) { $endings += $marks['first_image_present'] }
    if ($marks.ContainsKey('gdi_frame_painted')) { $endings += $marks['gdi_frame_painted'] }
    $row['first_content_us'] = if ($endings.Count -gt 0) {
        [long](($endings | Measure-Object -Minimum).Minimum - $marks['process_start'])
    }
    else {
        $null
    }
    return [pscustomobject]$row
}

# 汇总顺序：先主指标 first_content_us，再各分段（含 total_us = D3D11 Present 口径）。
$metricKeys = @('first_content_us') + @($segmentMap.Keys)

$results = [ordered]@{}

function Add-Aggregate {
    param([string]$Label, [object[]]$Samples, [int]$Errors, [int]$Lingered, [string]$ExePath)
    if ($Samples.Count -eq 0) {
        throw "Cold-start workload $Label produced no samples. See $run"
    }
    $agg = [ordered]@{
        samples  = $Samples.Count
        errors   = $Errors
        lingered = $Lingered
        exe      = $ExePath
        metrics  = [ordered]@{}
    }
    foreach ($key in $metricKeys) {
        $values = @($Samples | ForEach-Object { $_.$key } | Where-Object { $null -ne $_ } | ForEach-Object { [long]$_ })
        if ($values.Count -eq 0) { continue }
        $sorted = @($values | Sort-Object)
        $agg.metrics[$key] = [ordered]@{
            n        = $values.Count
            min_us   = $sorted[0]
            p50_us   = Get-Percentile $sorted 0.5
            p95_us   = Get-Percentile $sorted 0.95
            max_us   = $sorted[$sorted.Count - 1]
            first_us = $values[0]
        }
    }
    $results[$Label] = $agg
    return $agg
}

function Measure-Workload {
    param([string]$Label, [string]$ImagePath, [int]$Count, [string]$ExePath, [string]$Sink = 'nul', [string[]]$ExtraEnv = @())
    $samples = @()
    $errors = 0
    $lingered = 0
    for ($i = 1; $i -le $Count; $i++) {
        $marker = Join-Path $run ("{0}-{1}.markers.txt" -f $Label, $i)
        $out = Join-Path $run ("{0}-{1}.out.txt" -f $Label, $i)
        Remove-Item -LiteralPath $marker -ErrorAction SilentlyContinue
        $row = Measure-ColdStart -ExePath $ExePath -ImagePath $ImagePath -MarkerPath $marker -LimitMs $TimeoutMs -OutFile $out -Sink $Sink -ExtraEnv $ExtraEnv
        if ($null -eq $row) {
            $errors++
            Write-Host ("[{0} {1,2}/{2}] FAIL 未取得首帧时间线（见 {3}）" -f $Label, $i, $Count, $out)
            continue
        }
        if ($row.lingered) { $lingered++ }
        $samples += $row
        Write-Host ("[{0} {1,2}/{2}] first_present={3,8} us  device={4,7} us  probe_rt={5,7} us  decode={6,6} us{7}" -f `
                $Label, $i, $Count, $row.total_us, $row.device_creation_us, $row.probe_roundtrip_us, $row.decode_us,
                $(if ($row.lingered) { '  LINGERED' } else { '' }))
    }
    return (Add-Aggregate -Label $Label -Samples $samples -Errors $errors -Lingered $lingered -ExePath $ExePath)
}

# A/B 交替采样：同一时间窗内两个 exe 轮流启动，机器温漂对两边同等作用，中位数差即为改动效果。
function Measure-Pair {
    param([string]$ImagePath, [int]$Count, [string]$ExeA, [string]$ExeB, [string]$SinkA, [string]$SinkB,
          [string[]]$EnvA = @(), [string[]]$EnvB = @())
    $listA = @()
    $listB = @()
    $errA = 0
    $errB = 0
    $lingA = 0
    $lingB = 0
    $rounds = [int][math]::Ceiling($Count / 2)
    for ($i = 1; $i -le $rounds; $i++) {
        foreach ($pair in @(@('a', $ExeA, $SinkA, $EnvA), @('b', $ExeB, $SinkB, $EnvB))) {
            $tag = $pair[0]
            $exePath = $pair[1]
            $sink = $pair[2]
            $marker = Join-Path $run ("{0}-{1}.markers.txt" -f $tag, $i)
            $out = Join-Path $run ("{0}-{1}.out.txt" -f $tag, $i)
            Remove-Item -LiteralPath $marker -ErrorAction SilentlyContinue
            $row = Measure-ColdStart -ExePath $exePath -ImagePath $ImagePath -MarkerPath $marker -LimitMs $TimeoutMs -OutFile $out -Sink $sink -ExtraEnv $pair[3]
            if ($null -eq $row) {
                Write-Host ("[{0} r{1}] FAIL 未取得首帧时间线（见 {2}）" -f $tag, $i, $out)
                if ($tag -eq 'a') { $errA++ } else { $errB++ }
                continue
            }
            if ($tag -eq 'a') { $listA += $row; if ($row.lingered) { $lingA++ } }
            else { $listB += $row; if ($row.lingered) { $lingB++ } }
            Write-Host ("[{0} r{1,2}] first_present={2,8} us  device={3,7} us  d3d_init={4,7} us  probe_rt={5,7} us  decode={6,6} us{7}" -f `
                    $tag, $i, $row.total_us, $row.device_creation_us, $row.d3d_init_us, $row.probe_roundtrip_us, $row.decode_us,
                    $(if ($row.lingered) { '  LINGERED' } else { '' }))
        }
    }
    $null = Add-Aggregate -Label 'a' -Samples $listA -Errors $errA -Lingered $lingA -ExePath "$ExeA [$SinkA]"
    $null = Add-Aggregate -Label 'b' -Samples $listB -Errors $errB -Lingered $lingB -ExePath "$ExeB [$SinkB]"
}

Push-Location $repo
try {
    $commit = (& git rev-parse HEAD).Trim()
    $branch = (& git rev-parse --abbrev-ref HEAD).Trim()
    Write-Host "Pixstride cold-start probe: $branch ($commit) -> $run"

    if (-not $SinkA) { $SinkA = $StdoutSink }
    if (-not $SinkB) { $SinkB = $StdoutSink }
    $pairMode = [bool]$ExeA -or [bool]$ExeB -or ($SinkA -ne $SinkB)
    if ($pairMode) {
        # A/B 模式跑的是两个已构建好的 exe，不再触发构建，避免构建本身改动其中一个。
        if (-not $ExeA) { $ExeA = $exe }
        if (-not $ExeB) { $ExeB = $exe }
        foreach ($candidate in @($ExeA, $ExeB)) {
            if (-not (Test-Path -LiteralPath $candidate)) { throw "exe not found: $candidate" }
        }
        Write-Host ("A/B pair: a={0} [{1}]  b={2} [{3}]" -f $ExeA, $SinkA, $ExeB, $SinkB)
    }
    else {
        if (-not $SkipBuild) {
            Write-Host 'cargo build --release --locked ...'
            & cargo build --release --locked
            if ($LASTEXITCODE -ne 0) { throw 'Release build failed.' }
        }
        if (-not (Test-Path -LiteralPath $exe)) { throw "Release exe not found: $exe" }
        $ExeA = $exe
        $ExeB = $exe
    }

    # 瓦片缓存落在本次运行目录内，避免历史缓存影响冷启动读数。
    $tileCache = Join-Path $run 'tiles'
    $null = New-Item -ItemType Directory -Path $tileCache
    $env:PIXSTRIDE_TILE_CACHE = $tileCache
    $env:PIXSTRIDE_TILE_CACHE_GIB = '2'
    Remove-Item Env:PIXSTRIDE_STRESS_IMAGE -ErrorAction SilentlyContinue
    Remove-Item Env:PIXSTRIDE_APPROVED_LARGE_CACHE -ErrorAction SilentlyContinue

    $sample = Join-Path $workload "sample.$ImageKind"
    New-SampleImage -Path $sample -W $Width -H $Height -Seed 20261207
    $sampleBytes = (Get-Item -LiteralPath $sample).Length
    Write-Host ("Fixture: {0}x{1} {2}, {3} KiB, {4} sibling image files beside it" -f `
            $Width, $Height, $ImageKind, [math]::Round($sampleBytes / 1KB, 1), $SiblingCount)
    for ($i = 1; $i -le $SiblingCount; $i++) {
        $null = New-Item -ItemType File -Path (Join-Path $workload ('sibling-{0:d4}.png' -f $i)) -Force
    }

    $locked = [ForegroundLock]::LockSetForegroundWindow([ForegroundLock]::LSFW_LOCK)
    if (-not $locked) {
        Write-Warning 'LSFW_LOCK 未生效；探针窗口可能短暂抢前台。'
    }
    try {
        if ($pairMode) {
            Measure-Pair -ImagePath $sample -Count $Runs -ExeA $ExeA -ExeB $ExeB -SinkA $SinkA -SinkB $SinkB
        }
        else {
            $null = Measure-Workload -Label 'cold' -ImagePath $sample -Count $Runs -ExePath $ExeA -Sink $SinkA
        }
        if ($Sensitivity) {
            $small = Join-Path $workload 'sample-small.bmp'
            New-SampleImage -Path $small -W ([math]::Max(64, [int]($Width / 6))) -H ([math]::Max(64, [int]($Height / 6))) -Seed 7
            $null = Measure-Workload -Label 'small' -ImagePath $small -Count ([math]::Min($Runs, 7)) -ExePath $ExeA -Sink $SinkA
            $big = Join-Path $workload 'sample-large.png'
            New-SampleImage -Path $big -W ([math]::Max($Width, 3000)) -H ([math]::Max($Height, 2200)) -Seed 11
            $null = Measure-Workload -Label 'large' -ImagePath $big -Count ([math]::Min($Runs, 7)) -ExePath $ExeA -Sink $SinkA
        }
    }
    finally {
        [ForegroundLock]::LockSetForegroundWindow([ForegroundLock]::LSFW_UNLOCK) | Out-Null
    }

    $baselineData = $null
    if ($CompareBaseline -and (Test-Path -LiteralPath $CompareBaseline)) {
        $baselineData = Get-Content -LiteralPath $CompareBaseline -Raw | ConvertFrom-Json
    }

    Write-Host ''
    Write-Host '=== Cold-start timeline (microseconds per launch, median of n) ==='
    foreach ($label in $results.Keys) {
        $agg = $results[$label]
        $total = $agg.metrics['total_us'].p50_us
        Write-Host ("--- {0} (n={1}, errors={2}, lingered={3}) ---" -f $label, $agg.samples, $agg.errors, $agg.lingered)
        foreach ($key in $agg.metrics.Keys) {
            if ($key -eq 'total_us') { continue }
            $m = $agg.metrics[$key]
            $share = if ($total -gt 0) { '{0,5:F1}%' -f (100.0 * $m.p50_us / $total) } else { '    -' }
            Write-Host ("{0,-26} p50={1,9} us  min={2,9}  max={3,9}  share_of_total={4}" -f `
                    $key, $m.p50_us, $m.min_us, $m.max_us, $share)
        }
        if ($agg.metrics.Contains('first_content_us')) {
            $f = $agg.metrics['first_content_us']
            Write-Host ("{0,-26} p50={1,9} us  min={2,9}  max={3,9}  first_launch={4}  spread={5:F2}x" -f `
                    'FIRST CONTENT (target)', $f.p50_us, $f.min_us, $f.max_us, $f.first_us,
                    $(if ($f.min_us -gt 0) { $f.max_us / $f.min_us } else { 0 }))
        }
        $m = $agg.metrics['total_us']
        Write-Host ("{0,-26} p50={1,9} us  min={2,9}  max={3,9}  first_launch={4}  spread={5:F2}x" -f `
                'D3D present total', $m.p50_us, $m.min_us, $m.max_us, $m.first_us,
                $(if ($m.min_us -gt 0) { $m.max_us / $m.min_us } else { 0 }))
        $baseTotal = $null
        if ($null -ne $baselineData -and $null -ne $baselineData.workloads) {
            $node = $baselineData.workloads.PSObject.Properties[$label]
            if ($null -ne $node -and $null -ne $node.Value.metrics) {
                $baseTotal = $node.Value.metrics.PSObject.Properties['total_us']
            }
        }
        if ($null -ne $baseTotal -and [double]$baseTotal.Value.p50_us -gt 0) {
            $b = [double]$baseTotal.Value.p50_us
            Write-Host ("vs baseline p50: {0} us -> {1} us ({2:+#.#;-#.#}%) speedup {3:F2}x" -f `
                    $b, $m.p50_us, (100.0 * ($m.p50_us - $b) / $b), ($b / $m.p50_us))
        }
    }

    if ($results.Contains('a') -and $results.Contains('b')) {
        Write-Host ''
        Write-Host '=== A -> B (per-segment median delta, negative = B faster) ==='
        foreach ($key in $results['b'].metrics.Keys) {
            if (-not $results['a'].metrics.Contains($key)) { continue }
            $va = [double]$results['a'].metrics[$key].p50_us
            $vb = [double]$results['b'].metrics[$key].p50_us
            $pct = if ($va -gt 0) { 100.0 * ($vb - $va) / $va } else { 0 }
            Write-Host ("{0,-26} a={1,9} us  b={2,9} us  delta={3,9} us ({4:+#.#;-#.#}%)" -f `
                    $key, $va, $vb, ($vb - $va), $pct)
        }
    }

    Write-Host ''
    foreach ($label in $results.Keys) {
        foreach ($key in $results[$label].metrics.Keys) {
            $m = $results[$label].metrics[$key]
            $primary = $key -eq 'first_content_us'
            $name = if ($primary) {
                if ($label -eq 'a') { 'baseline_cold_start_first_present_us' } else { 'cold_start_first_present_us' }
            }
            elseif ($label -eq 'cold') { $key }
            else { "${label}_${key}" }
            Write-Host ("PERF_METRIC name={0} n={1} min_us={2} p50_us={3} p95_us={4} max_us={5} first_us={6}" -f `
                    $name, $m.n, $m.min_us, $m.p50_us, $m.p95_us, $m.max_us, $m.first_us)
        }
    }

    $payload = [ordered]@{
        Commit       = $commit
        Branch       = $branch
        RunDirectory = $run
        Fixture      = [ordered]@{ width = $Width; height = $Height; kind = $ImageKind; bytes = $sampleBytes; siblings = $SiblingCount }
        Runs         = $Runs
        Workloads    = $results
        SegmentMap   = @($segmentMap.GetEnumerator() | ForEach-Object { [ordered]@{ name = $_.Key; from = $_.Value[0]; to = $_.Value[1] } })
    }
    $jsonPath = Join-Path $run 'cold-start.json'
    $payload | ConvertTo-Json -Depth 8 | Set-Content -LiteralPath $jsonPath -Encoding utf8
    if ($SaveBaseline) {
        $payload | ConvertTo-Json -Depth 8 | Set-Content -LiteralPath $SaveBaseline -Encoding utf8
        Write-Host "Saved cold-start baseline to $SaveBaseline"
    }
    Write-Host "Cold-start JSON: $jsonPath"
    $hardErrors = 0
    $samples = 0
    foreach ($label in $results.Keys) {
        $hardErrors += $results[$label].errors
        $samples += $results[$label].samples
    }
    Write-Host ("Samples={0}  error count={1}" -f $samples, $hardErrors)
    if ($hardErrors -gt 0) { exit 1 }
}
finally {
    Remove-Item Env:PIXSTRIDE_TILE_CACHE -ErrorAction SilentlyContinue
    Remove-Item Env:PIXSTRIDE_TILE_CACHE_GIB -ErrorAction SilentlyContinue
    Remove-Item Env:PIXSTRIDE_COLD_START_PROBE -ErrorAction SilentlyContinue
    Pop-Location
}
