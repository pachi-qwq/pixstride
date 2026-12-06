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
    $null = Invoke-GateStep 'cargo-build-release' 'cargo' @('build', '--release', '--locked')

    if (-not $SkipReleaseProbes) {
        $a1Probe = Invoke-GateStep 'probe-a1-recovery' 'cargo' @('test', '--release', '--locked', 'large::cache::recovery_tests::release_a1_recovery_probe', '--', '--exact', '--ignored', '--nocapture')
        if ($a1Probe -notmatch 'warm_p50_us=(\d+)') { throw 'probe-a1-recovery missing warm_p50_us' }
        if ([int]$Matches[1] -gt 1000) { throw "probe-a1-recovery warm_p50_us regressed: $($Matches[1]) us > 1000 us" }

        $a1Cache = Join-Path $run 'tiles-a1-viewer'
        $null = New-Item -ItemType Directory -Path $a1Cache
        $a1Viewer = Invoke-GateStep 'probe-a1-unattended-viewer' 'cargo' @('test', '--release', '--locked', 'app::fullscreen_tests::release_a1_unattended_viewer_recovery', '--', '--exact', '--ignored', '--nocapture') @{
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
