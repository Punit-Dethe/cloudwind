param(
    [string]$Exe = 'target/release/cloudwind.exe',
    [int]$Runs = 10,
    [int]$LanPort = 48815,
    [int]$DashboardPort = 48816,
    [int]$WarmupMs = 4000,
    [int]$QuitBudgetMs = 1500
)

# Regression test for "Quit from the tray aborts the process" (fatal runtime error: thread local
# panicked on drop). Drives the real shutdown path: starts `cloudwind run` with a throwaway
# USERPROFILE/HOME, then posts the tray menu's Quit command (WM_COMMAND) to that process's own
# tray window, exactly what clicking Quit does. It never moves the mouse, sends input or takes
# focus, and only touches the process it started.
#
# Build first: cargo build --release -p cloudwind-agent --features shelf
# Run:         powershell -File crates/cloudwind-agent/tests/tray_quit.ps1
$ErrorActionPreference = 'Stop'
$Exe = (Resolve-Path $Exe).Path

Add-Type -TypeDefinition @'
using System;
using System.Runtime.InteropServices;

public static class TrayQuit {
    [DllImport("user32.dll", CharSet=CharSet.Unicode)]
    static extern IntPtr FindWindowEx(IntPtr parent, IntPtr after, string cls, string title);
    [DllImport("user32.dll")] static extern uint GetWindowThreadProcessId(IntPtr hwnd, out int pid);
    [DllImport("user32.dll")] public static extern bool PostMessage(IntPtr hwnd, uint msg, IntPtr w, IntPtr l);

    public static IntPtr TrayWindow(int pid) {
        var hwnd = IntPtr.Zero;
        while ((hwnd = FindWindowEx(IntPtr.Zero, hwnd, "tray_icon_app", null)) != IntPtr.Zero) {
            int owner;
            GetWindowThreadProcessId(hwnd, out owner);
            if (owner == pid) return hwnd;
        }
        return IntPtr.Zero;
    }
}
'@

# muda hands out WM_COMMAND ids from 1000 in creation order: Open (1000), Open shelf (1001),
# Send (1002), Quit (1003). See tray.rs.
$WM_COMMAND = 0x0111
$QuitCommand = 1003

$root = Join-Path ([IO.Path]::GetTempPath()) ("cloudwind-tray-quit-" + [Guid]::NewGuid().ToString('N'))
New-Item -ItemType Directory -Force $root | Out-Null
$failures = 0
try {
    $env:USERPROFILE = $root
    $env:HOME = $root
    $env:RUST_BACKTRACE = '1'
    & $Exe init | Out-Null
    if ($LASTEXITCODE -ne 0) { throw "init failed" }
    $config = Join-Path $root '.config/cloudwind/config.json'
    $settings = Get-Content $config -Raw | ConvertFrom-Json
    # A cursor in the hover band must not focus the test agent's shelf.
    $settings.shelf.hover_open_enabled = $false
    $settings | Add-Member -Force NoteProperty receive_dir (Join-Path $root 'received')
    [IO.File]::WriteAllText($config, ($settings | ConvertTo-Json -Depth 16))
    $db = Join-Path $root '.config/cloudwind/state'

    for ($run = 1; $run -le $Runs; $run++) {
        $stdout = Join-Path $root "run$run.out.txt"
        $stderr = Join-Path $root "run$run.err.txt"
        $proc = Start-Process -FilePath $Exe -PassThru -WindowStyle Hidden `
            -RedirectStandardOutput $stdout -RedirectStandardError $stderr `
            -ArgumentList @('run', '--bind', '127.0.0.1', '--port', "$LanPort", '--ui-port', "$DashboardPort")
        $null = $proc.Handle # keep the handle open so ExitCode is readable after exit
        $hwnd = [IntPtr]::Zero
        $deadline = (Get-Date).AddSeconds(20)
        while ($hwnd -eq [IntPtr]::Zero -and -not $proc.HasExited -and (Get-Date) -lt $deadline) {
            Start-Sleep -Milliseconds 100
            $hwnd = [TrayQuit]::TrayWindow($proc.Id)
        }
        if ($hwnd -eq [IntPtr]::Zero) {
            if (-not $proc.HasExited) { Stop-Process -Id $proc.Id -Force }
            Write-Host "run ${run}: FAIL no tray window"; Get-Content $stderr; $failures++; continue
        }
        Start-Sleep -Milliseconds $WarmupMs
        $sw = [Diagnostics.Stopwatch]::StartNew()
        [void][TrayQuit]::PostMessage($hwnd, $WM_COMMAND, [IntPtr]$QuitCommand, [IntPtr]::Zero)
        $exited = $proc.WaitForExit(10000)
        $ms = $sw.ElapsedMilliseconds
        if (-not $exited) {
            Stop-Process -Id $proc.Id -Force
            Write-Host "run ${run}: FAIL still running 10 s after Quit"; $failures++; continue
        }
        $proc.WaitForExit()
        $code = $proc.ExitCode
        $err = Get-Content $stderr -Raw
        $bad = $code -ne 0 -or $ms -gt $QuitBudgetMs -or ($err -match 'panicked|fatal runtime error')
        Write-Host ("run {0}: exit {1} after {2} ms {3}" -f $run, $code, $ms, $(if ($bad) { 'FAIL' } else { 'ok' }))
        if ($bad) { $failures++; if ($err) { Write-Host $err } }
    }

    # Settings must still parse; every run above reopened the shelf database, so it opens too.
    $null = Get-Content $config -Raw | ConvertFrom-Json
    # No leftover hot rollback journal from an abort.
    $wal = Get-ChildItem -Path $db -Recurse -Filter '*.db-journal' -ErrorAction SilentlyContinue
    if ($wal) { Write-Host "FAIL leftover rollback journal: $($wal.FullName)"; $failures++ }
}
finally {
    Remove-Item -Recurse -Force $root -ErrorAction SilentlyContinue
}

if ($failures -gt 0) { Write-Host "$failures of $Runs runs failed"; exit 1 }
Write-Host "all $Runs runs quit cleanly"
