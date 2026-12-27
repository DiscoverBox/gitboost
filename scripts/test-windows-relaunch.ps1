# Run on a clean Windows CI desktop with the actual GitBoost executable.
param([Parameter(Mandatory)][string]$Executable)
$ErrorActionPreference = 'Stop'
if (Get-Process -Name GitBoost -ErrorAction SilentlyContinue) {
    throw 'An existing GitBoost session would interfere with the relaunch test.'
}
Add-Type @'
using System;
using System.Runtime.InteropServices;
public static class GitBoostWindow {
    [DllImport("user32.dll", CharSet=CharSet.Unicode)]
    static extern IntPtr FindWindowEx(IntPtr parent, IntPtr after, string cls, string title);
    [DllImport("user32.dll")]
    static extern uint GetWindowThreadProcessId(IntPtr hwnd, out uint process);
    [DllImport("user32.dll")]
    public static extern bool IsWindowVisible(IntPtr hwnd);
    [DllImport("user32.dll")]
    public static extern bool PostMessage(IntPtr hwnd, uint msg, IntPtr w, IntPtr l);
    public static IntPtr Find(uint owner) {
        IntPtr window = IntPtr.Zero;
        while ((window = FindWindowEx(IntPtr.Zero, window, null, "GitBoost")) != IntPtr.Zero) {
            uint process;
            GetWindowThreadProcessId(window, out process);
            if (process == owner) return window;
        }
        return IntPtr.Zero;
    }
}
'@

function Wait-GitBoostWindow([bool]$Visible) {
    $deadline = [DateTime]::UtcNow.AddSeconds(30)
    do {
        if ($owner.HasExited) { throw "Original process exited with code $($owner.ExitCode)" }
        $window = [GitBoostWindow]::Find($owner.Id)
        if (($Visible -and [GitBoostWindow]::IsWindowVisible($window)) -or
            (!$Visible -and $window -eq [IntPtr]::Zero)) {
            Write-Host "Verified window $window on PID $($owner.Id) with visibility $Visible"
            return $window
        }
        Start-Sleep -Milliseconds 100
    } while ([DateTime]::UtcNow -lt $deadline)
    throw "Timed out waiting for visibility $Visible on PID $($owner.Id), last window $window"
}

function Start-SecondGitBoost([bool]$Background) {
    $options = @{ FilePath = $Executable; PassThru = $true; NoNewWindow = $true }
    if ($Background) { $options.ArgumentList = '--background' }
    Write-Host "Starting second process with background flag $Background"
    $child = Start-Process @options
    if (!$child.WaitForExit(20000)) {
        $child.Kill()
        throw 'Second instance did not exit'
    }
    if ($child.ExitCode -ne 0) { throw "Second instance returned $($child.ExitCode)" }
}

$env:GIT_CONFIG_GLOBAL = Join-Path $env:RUNNER_TEMP 'relaunch.gitconfig'
$env:GIT_CONFIG_NOSYSTEM = '1'
$owner = Start-Process -FilePath $Executable -ArgumentList '--background' -PassThru -NoNewWindow
try {
    # Iced creates its first window on demand. Wait for the profile before relaunching.
    $lock = Join-Path $env:APPDATA 'pro.gitboost.desktop\instance.lock'
    $deadline = [DateTime]::UtcNow.AddSeconds(30)
    while (!(Test-Path $lock)) {
        if ($owner.HasExited -or [DateTime]::UtcNow -ge $deadline) { throw 'Background launch failed' }
        Start-Sleep -Milliseconds 100
    }
    $null = Wait-GitBoostWindow $false
    Start-SecondGitBoost $true
    Start-Sleep -Milliseconds 500
    if ([GitBoostWindow]::IsWindowVisible([GitBoostWindow]::Find($owner.Id))) { throw 'Background launch raised the window' }
    Start-SecondGitBoost $false
    $window = Wait-GitBoostWindow $true
    # WM_CLOSE destroys the Iced window. The tray process must survive and recreate it.
    if (![GitBoostWindow]::PostMessage($window, 0x10, [IntPtr]::Zero, [IntPtr]::Zero)) {
        throw 'Could not close main window'
    }
    $null = Wait-GitBoostWindow $false
    Start-SecondGitBoost $false
    $null = Wait-GitBoostWindow $true
    Write-Host "Verified background launch and tray reactivation on PID $($owner.Id)"
} finally {
    if (!$owner.HasExited) { $owner.Kill(); $owner.WaitForExit() }
}
