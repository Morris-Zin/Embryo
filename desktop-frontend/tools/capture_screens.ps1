# Launch khitmee-desktop once per screen and save a screenshot of each.
# Usage: pwsh desktop-frontend/tools/capture_screens.ps1 -Exe <path\khitmee-desktop.exe> -EnvFile <khitmee.env> -OutDir <dir> [-Screens home,login,...]
# Screens are KHITMEE_INITIAL_SCREEN values (see frappe_core/integration.rs).
param(
  [string]$Exe = "$PSScriptRoot\..\target\release\khitmee-desktop.exe",
  [string]$EnvFile = "$PSScriptRoot\..\dist\Khitmee-Desktop-win64\khitmee.env",
  [Parameter(Mandatory)][string]$OutDir,
  [string[]]$Screens = @('login','home','sales','transfer','invoice-list','invoice-detail','frappe-list','frappe-form','frappe-tree','report','dashboard','kanban','calendar','print'),
  [int]$WaitSeconds = 9
)
Add-Type -AssemblyName System.Windows.Forms,System.Drawing
Add-Type @'
using System;using System.Runtime.InteropServices;
public class KhitmeeCapWin{[DllImport("user32.dll")]public static extern bool SetForegroundWindow(IntPtr h);[DllImport("user32.dll")]public static extern bool ShowWindow(IntPtr h,int c);}
'@
New-Item -ItemType Directory -Force $OutDir | Out-Null
if (Test-Path $EnvFile) { Get-Content $EnvFile | ForEach-Object { if ($_ -match '^([^#=]+)=(.*)$') { Set-Item "env:$($matches[1])" $matches[2] } } }
$exeDir = Split-Path -Parent (Resolve-Path $Exe)
$env:PATH = "$exeDir;$env:PATH"
foreach ($s in $Screens) {
  $env:KHITMEE_INITIAL_SCREEN = $s
  $start = Get-Date
  $p = Start-Process (Resolve-Path $Exe) -WorkingDirectory $exeDir -PassThru
  Start-Sleep $WaitSeconds
  $p.Refresh()
  if ($p.HasExited) { "$s CRASHED exit=$($p.ExitCode)"; continue }
  try {
  [KhitmeeCapWin]::ShowWindow($p.MainWindowHandle,3) | Out-Null; [KhitmeeCapWin]::SetForegroundWindow($p.MainWindowHandle) | Out-Null; Start-Sleep 2
  $b = [System.Windows.Forms.Screen]::PrimaryScreen.WorkingArea
  $bmp = New-Object System.Drawing.Bitmap $b.Width,$b.Height
  [System.Drawing.Graphics]::FromImage($bmp).CopyFromScreen($b.Location,[System.Drawing.Point]::Empty,$bmp.Size)
  $bmp.Save((Join-Path $OutDir "$s.png")); "$s ok"
  } finally {
    # Only stop the instance this script started; never the user's own window.
    Stop-Process -Id $p.Id -Force -ErrorAction SilentlyContinue; Start-Sleep 1
  }
}
