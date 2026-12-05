# Starts the Windows app, waits for its window, photographs it, measures it, and closes it the
# way a person closes it. One row of measurements goes to shots/rows.jsonl.
#
#   shoot.ps1 -Program BitSpringTorrent.exe -Name 1-main -Arguments --demo,--select,Ubuntu
#
# Used by .github/workflows/windows.yml; fails when the app stops by itself or its log says it
# crashed, could not find a resource of its markup, or could not start the engine.
param(
  [Parameter(Mandatory)] [string] $Program,
  [Parameter(Mandatory)] [string] $Name,
  [string[]] $Arguments = @(),
  [int] $Seconds = 8
)
$ErrorActionPreference = "Stop"
Add-Type -AssemblyName System.Drawing
if (-not ("Win" -as [type])) {
  Add-Type @"
using System;
using System.Runtime.InteropServices;
public static class Win {
  [StructLayout(LayoutKind.Sequential)] public struct Rect { public int Left, Top, Right, Bottom; }
  [DllImport("dwmapi.dll")] public static extern int DwmGetWindowAttribute(IntPtr hwnd, int attribute, out Rect rect, int size);
  [DllImport("user32.dll")] public static extern bool SetForegroundWindow(IntPtr hwnd);
  [DllImport("user32.dll")] public static extern bool SetCursorPos(int x, int y);
}
"@
}
$shots = Join-Path (Get-Location) "shots"
New-Item -ItemType Directory $shots -Force | Out-Null
$log = Join-Path $shots "$Name.log"

# Windows PowerShell joins the arguments with spaces as they are: one with a space in it is quoted.
$quoted = ($Arguments + @("--log", $log)) | ForEach-Object { if ("$_" -match '\s') { '"' + "$_" + '"' } else { "$_" } }
$p = Start-Process $Program -ArgumentList $quoted -PassThru
$deadline = (Get-Date).AddSeconds(40)
do { Start-Sleep -Milliseconds 250; $p.Refresh() } while ($p.MainWindowHandle -eq 0 -and -not $p.HasExited -and (Get-Date) -lt $deadline)
Start-Sleep -Seconds $Seconds
$p.Refresh()
if ($p.HasExited) {
  if (Test-Path $log) { Get-Content $log | Write-Host }
  throw "$Name stopped by itself (exit code $($p.ExitCode))"
}
[Win]::SetCursorPos(1910, 1070) | Out-Null
[Win]::SetForegroundWindow($p.MainWindowHandle) | Out-Null
Start-Sleep -Seconds 1
$r = New-Object Win+Rect
# The window as seen, without its invisible resize border.
[Win]::DwmGetWindowAttribute($p.MainWindowHandle, 9, [ref]$r, 16) | Out-Null
$w = $r.Right - $r.Left; $h = $r.Bottom - $r.Top
$bmp = New-Object System.Drawing.Bitmap $w, $h
[System.Drawing.Graphics]::FromImage($bmp).CopyFromScreen($r.Left, $r.Top, 0, 0, $bmp.Size)
$bmp.Save((Join-Path $shots "$Name.png"))
$p.Refresh()
$ready = if (Test-Path $log) { (Select-String -Path $log -Pattern 'Ready: (\d+)').Matches | ForEach-Object { $_.Groups[1].Value } | Select-Object -First 1 } else { "" }
$row = [ordered]@{
  name = $Name; window = "${w}x${h}"; ready_ms = $ready
  working_set_mb = [math]::Round($p.WorkingSet64 / 1MB, 1)
  private_mb = [math]::Round($p.PrivateMemorySize64 / 1MB, 1)
}
# Closed the way a person closes it, so the engine writes its state.
[void]$p.CloseMainWindow()
if (-not $p.WaitForExit(10000)) { Write-Host "$Name did not close when asked"; Stop-Process -Id $p.Id -Force }
Write-Host "::group::$Name"
Write-Host ($row | Out-String)
if (Test-Path $log) { Get-Content $log | Write-Host }
Write-Host "::endgroup::"
($row | ConvertTo-Json -Compress) | Add-Content (Join-Path $shots "rows.jsonl")
if (Test-Path $log) {
  $bad = Select-String -Path $log -Pattern '^\S+ (Crash|Markup|Engine):'
  if ($bad) { throw "$Name`: $($bad -join "`n")" }
}
