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
        while ((window = FindWindowEx(IntPtr.Zero, window, "Tauri Window", null)) != IntPtr.Zero) {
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
        if ($window -ne [IntPtr]::Zero -and [GitBoostWindow]::IsWindowVisible($window) -eq $Visible) {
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
    $original = Wait-GitBoostWindow $false
    Start-SecondGitBoost $true
    if ([GitBoostWindow]::IsWindowVisible($original)) { throw 'Background launch raised the window' }
    Start-SecondGitBoost $false
    if ((Wait-GitBoostWindow $true) -ne $original) { throw 'Main window was replaced' }
    # WM_CLOSE should send the existing main window to the tray.
    if (![GitBoostWindow]::PostMessage($original, 0x10, [IntPtr]::Zero, [IntPtr]::Zero)) {
        throw 'Could not close main window'
    }
    $null = Wait-GitBoostWindow $false
    Start-SecondGitBoost $false
    if ((Wait-GitBoostWindow $true) -ne $original) { throw 'Tray instance was replaced' }
    Write-Host "Verified background launch and tray reactivation on PID $($owner.Id)"
} finally {
    if (!$owner.HasExited) { $owner.Kill(); $owner.WaitForExit() }
}
