#requires -Version 7.0
# 免焦点门禁入口：运行 scripts/verify_pr.ps1 期间持有前台锁（LSFW_LOCK），
# 阻止测试窗口把前台焦点从用户当前应用抢走。窗口仍会短暂可见（Z 序置顶），
# 但键盘焦点留在用户手里。锁由本进程持有，进程退出自动失效，故用子进程跑门禁。
param([switch]$SkipReleaseProbes)
$ErrorActionPreference = 'Stop'
Set-StrictMode -Version Latest

Add-Type -Language CSharp @'
using System;
using System.Runtime.InteropServices;
public static class ForegroundLock {
    [DllImport("user32.dll")] public static extern bool LockSetForegroundWindow(uint uLockCount);
    public const uint LSFW_LOCK = 1;
    public const uint LSFW_UNLOCK = 2;
}
'@

if (-not [ForegroundLock]::LockSetForegroundWindow([ForegroundLock]::LSFW_LOCK)) {
    Write-Warning 'LSFW_LOCK 未生效（本进程可能持有窗口或已拥有前台）；门禁仍会运行，但焦点可能短暂被探针窗口拿走。'
}
try {
    $pwsh = (Get-Process -Id $PID).Path
    $script = Join-Path $PSScriptRoot 'verify_pr.ps1'
    $args = @('-NoProfile', '-ExecutionPolicy', 'Bypass', '-File', $script)
    if ($SkipReleaseProbes) { $args += '-SkipReleaseProbes' }
    & $pwsh @args
    $code = $LASTEXITCODE
} finally {
    [ForegroundLock]::LockSetForegroundWindow([ForegroundLock]::LSFW_UNLOCK) | Out-Null
}
exit $code
