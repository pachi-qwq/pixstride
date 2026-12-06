#requires -Version 7.0
# Deterministic multi-round benchmark harness for Pixstride performance PRs.
[CmdletBinding()]
param(
    [string]$TestRoot = '',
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
    throw 'Benchmark root must be outside this repository.'
}

$run = Join-Path $base ('bench-' + [guid]::NewGuid().ToString('N'))
$null = New-Item -ItemType Directory -Path $run
$saved = @{}
$overrides = @{
    PIXSTRIDE_TEST_ROOT = $run
    PIXSTRIDE_TILE_CACHE_GIB = '2'
    PIXSTRIDE_STRESS_IMAGE = $null
    PIXSTRIDE_APPROVED_LARGE_CACHE = $null
}

$metrics = [ordered]@{}

function Run-BenchProbe([string]$Label, [string]$TestPath, [hashtable]$ExtraEnv = @{}) {
    $log = Join-Path $run ($Label + '.log')
    $prev = @{}
    foreach ($k in $ExtraEnv.Keys) {
        $prev[$k] = [Environment]::GetEnvironmentVariable($k, 'Process')
        [Environment]::SetEnvironmentVariable($k, $ExtraEnv[$k], 'Process')
    }
    try {
        & cargo test --release --locked $TestPath -- --exact --ignored --nocapture *> $log
        if ($LASTEXITCODE -ne 0) { throw "Benchmark probe failed: $Label. See $log" }
    } finally {
        foreach ($k in $prev.Keys) {
            [Environment]::SetEnvironmentVariable($k, $prev[$k], 'Process')
        }
    }
    return (Get-Content -LiteralPath $log -Raw)
}

function Parse-PerfMetrics([string]$Text) {
    foreach ($line in ($Text -split "`r?`n")) {
        if ($line -match '^PERF_METRIC name=(\S+) n=(\d+) min_us=(\d+) p50_us=(\d+) p95_us=(\d+) max_us=(\d+)(.*)$') {
            $name = $Matches[1]
            $entry = [ordered]@{
                n = [int]$Matches[2]
                min_us = [long]$Matches[3]
                p50_us = [long]$Matches[4]
                p95_us = [long]$Matches[5]
                max_us = [long]$Matches[6]
            }
            $rest = $Matches[7].Trim()
            if ($rest -match 'write_calls=(\d+)') { $entry.write_calls = [long]$Matches[1] }
            if ($rest -match 'builder_owned_bytes=(\d+)') { $entry.builder_owned_bytes = [long]$Matches[1] }
            $metrics[$name] = $entry
        }
    }
}

function Parse-ViewSteps([string]$Prefix, [string]$Text) {
    $round0 = @()
    $round1 = @()
    foreach ($line in ($Text -split "`r?`n")) {
        if ($line -match '^VIEWSTEP round=(\d+) pan=.*total_us=Some\((\d+)\)') {
            if ([int]$Matches[1] -eq 0) { $round0 += [long]$Matches[2] }
            else { $round1 += [long]$Matches[2] }
        }
    }
    foreach ($pair in @(@('cold_pan', $round0), @('gpu_reuse_pan', $round1))) {
        $label = $pair[0]
        $vals = @($pair[1] | Sort-Object)
        if ($vals.Count -gt 0) {
            $p50Idx = [math]::Max(0, [int][math]::Ceiling($vals.Count * 0.5) - 1)
            $p95Idx = [math]::Max(0, [int][math]::Ceiling($vals.Count * 0.95) - 1)
            $metrics["${Prefix}_${label}"] = [ordered]@{
                n = $vals.Count
                min_us = $vals[0]
                p50_us = $vals[$p50Idx]
                p95_us = $vals[$p95Idx]
                max_us = $vals[$vals.Count - 1]
            }
        }
    }
}

Push-Location $repo
try {
    foreach ($key in $overrides.Keys) {
        $saved[$key] = [Environment]::GetEnvironmentVariable($key, 'Process')
        [Environment]::SetEnvironmentVariable($key, $overrides[$key], 'Process')
    }
    $commit = (& git rev-parse HEAD).Trim()
    $branch = (& git rev-parse --abbrev-ref HEAD).Trim()
    Write-Host "Running Pixstride perf suite at $branch ($commit) -> $run"

    $largeOut = Run-BenchProbe 'large-build' 'large::cache::tests::release_perf_large_build_suite'
    Parse-PerfMetrics $largeOut

    $decodeOut = Run-BenchProbe 'regular-decode' 'image::orientation_tests::release_perf_regular_decode_suite'
    Parse-PerfMetrics $decodeOut

    $pan0Cache = Join-Path $run 'tiles-pan-0ms'
    $null = New-Item -ItemType Directory -Path $pan0Cache
    $pan0Out = Run-BenchProbe 'tile-pan-0ms' 'app::tests::release_tile_viewport_profile' @{
        PIXSTRIDE_TILE_CACHE = $pan0Cache
        PIXSTRIDE_TILE_TEST_READ_DELAY_MS = $null
    }
    Parse-ViewSteps 'tile_pan_0ms' $pan0Out

    $pan20Cache = Join-Path $run 'tiles-pan-20ms'
    $null = New-Item -ItemType Directory -Path $pan20Cache
    $pan20Out = Run-BenchProbe 'tile-pan-20ms' 'app::tests::release_tile_viewport_profile' @{
        PIXSTRIDE_TILE_CACHE = $pan20Cache
        PIXSTRIDE_TILE_TEST_READ_DELAY_MS = '20'
    }
    Parse-ViewSteps 'tile_pan_20ms' $pan20Out

    $flipCache = Join-Path $run 'tiles-flip-throughput'
    $null = New-Item -ItemType Directory -Path $flipCache
    $flipOut = Run-BenchProbe 'flip-throughput' 'app::tests::release_flip_throughput_profile' @{
        PIXSTRIDE_TILE_CACHE = $flipCache
        PIXSTRIDE_TILE_TEST_READ_DELAY_MS = $null
    }
    Parse-PerfMetrics $flipOut

    $payload = [ordered]@{
        Commit = $commit
        Branch = $branch
        RunDirectory = $run
        Metrics = $metrics
    }
    $jsonPath = Join-Path $run 'bench-report.json'
    $payload | ConvertTo-Json -Depth 6 | Set-Content -LiteralPath $jsonPath -Encoding utf8
    if ($SaveBaseline) {
        $payload | ConvertTo-Json -Depth 6 | Set-Content -LiteralPath $SaveBaseline -Encoding utf8
        Write-Host "Saved baseline to $SaveBaseline"
    }

    $baselineData = $null
    if ($CompareBaseline -and (Test-Path -LiteralPath $CompareBaseline)) {
        $baselineData = Get-Content -LiteralPath $CompareBaseline -Raw | ConvertFrom-Json
    }

    Write-Host ""
    Write-Host ("{0,-38} {1,4} {2,10} {3,10} {4,10} {5,10}" -f 'Metric', 'n', 'P50(us)', 'P95(us)', 'Max(us)', 'Speedup')
    Write-Host ('-' * 88)
    foreach ($k in $metrics.Keys) {
        $m = $metrics[$k]
        $speedup = '-'
        if ($null -ne $baselineData -and $null -ne $baselineData.Metrics.$k) {
            $baseP50 = [double]$baselineData.Metrics.$k.p50_us
            if ($m.p50_us -gt 0 -and $baseP50 -gt 0) {
                $speedup = ('{0:F2}x' -f ($baseP50 / [double]$m.p50_us))
            }
        }
        $extra = if ($m.Contains('write_calls')) { " calls=$($m.write_calls)" } else { '' }
        Write-Host ("{0,-38} {1,4} {2,10} {3,10} {4,10} {5,10}{6}" -f $k, $m.n, $m.p50_us, $m.p95_us, $m.max_us, $speedup, $extra)
    }
    Write-Host ""
    Write-Host "Benchmark JSON: $jsonPath"
} finally {
    foreach ($key in $saved.Keys) {
        [Environment]::SetEnvironmentVariable($key, $saved[$key], 'Process')
    }
    Pop-Location
}
