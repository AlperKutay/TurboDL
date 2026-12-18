# Packaging spike, CI runner only (never on a real PC): installs the Inno Setup installer silently, prints what it
# made (folder, uninstall entry, Start Menu shortcut and its AppUserModelID), starts the installed app --headless with
# a temp data folder, then uninstalls silently and prints what is left.
param([Parameter(Mandatory)] [string] $Setup)
$ErrorActionPreference = "Continue"

$app = Join-Path $env:LOCALAPPDATA "Programs\TurboDL"
$programs = Join-Path $env:APPDATA "Microsoft\Windows\Start Menu\Programs"
$uninstallKeys = "HKCU:\Software\Microsoft\Windows\CurrentVersion\Uninstall"
# the data folder an uninstall must keep (made here, as a user's would be)
$data = Join-Path $env:APPDATA "TurboDL"
New-Item -ItemType Directory -Force $data | Out-Null
Set-Content (Join-Path $data "settings.json") "{}"

function Show-State([string] $title) {
  Write-Host "== $title"
  Write-Host "install folder $app exists: $(Test-Path $app)"
  if (Test-Path $app) { Get-ChildItem $app | ForEach-Object { Write-Host "  $($_.Name)" } }
  Get-ChildItem $uninstallKeys -ErrorAction SilentlyContinue | Where-Object { $_.PSChildName -like "*_is1" } | ForEach-Object {
    $p = Get-ItemProperty $_.PSPath
    Write-Host "uninstall entry $($_.PSChildName): DisplayName=$($p.DisplayName) DisplayVersion=$($p.DisplayVersion) InstallLocation=$($p.InstallLocation)"
    Write-Host "  UninstallString=$($p.UninstallString) QuietUninstallString=$($p.QuietUninstallString)"
  }
  $lnk = Join-Path $programs "TurboDL.lnk"
  Write-Host "Start Menu shortcut $lnk exists: $(Test-Path $lnk)"
  if (Test-Path $lnk) {
    $shell = New-Object -ComObject Shell.Application
    $item = $shell.Namespace($programs).ParseName("TurboDL.lnk")
    Write-Host "  AppUserModelID: $($item.ExtendedProperty('System.AppUserModel.ID'))"
    $target = (New-Object -ComObject WScript.Shell).CreateShortcut($lnk).TargetPath
    Write-Host "  target: $target"
  }
  Write-Host "data folder $data kept: $(Test-Path (Join-Path $data 'settings.json'))"
}

Write-Host "== silent install: $Setup"
$log = Join-Path $env:RUNNER_TEMP "inno-install.log"
$p = Start-Process -FilePath $Setup -ArgumentList "/VERYSILENT", "/SUPPRESSMSGBOXES", "/NORESTART", "/LOG=`"$log`"" -Wait -PassThru
Write-Host "installer exit code $($p.ExitCode)"
Get-Content $log -ErrorAction SilentlyContinue | Select-Object -Last 25
Show-State "after the install"

Write-Host "== the installed app, --headless with a temp data folder"
$temp = Join-Path $env:RUNNER_TEMP "turbodl-spike-data"
New-Item -ItemType Directory -Force $temp | Out-Null
$env:TURBODL_USER_DATA = $temp
$out = Join-Path $env:RUNNER_TEMP "app.out"
$err = Join-Path $env:RUNNER_TEMP "app.err"
$run = Start-Process -FilePath (Join-Path $app "turbodl-app.exe") -ArgumentList "--headless", "--port", "0" -RedirectStandardOutput $out -RedirectStandardError $err -PassThru
foreach ($i in 1..30) {
  if (Test-Path (Join-Path $temp "api.json")) { break }
  Start-Sleep 1
}
Write-Host "running: $(-not $run.HasExited); data folder: $((Get-ChildItem $temp).Name -join ', ')"
Stop-Process -Id $run.Id -Force -ErrorAction SilentlyContinue
$run.WaitForExit()
Get-Content $out, $err -ErrorAction SilentlyContinue
& (Join-Path $app "turbodl.exe") --version
& (Join-Path $app "ffmpeg.exe") -hide_banner -version | Select-Object -First 1
Remove-Item Env:TURBODL_USER_DATA

Write-Host "== silent uninstall"
$unins = Join-Path $app "unins000.exe"
$p = Start-Process -FilePath $unins -ArgumentList "/VERYSILENT", "/SUPPRESSMSGBOXES", "/NORESTART" -Wait -PassThru
Write-Host "uninstaller exit code $($p.ExitCode)"
# the uninstaller runs a copy of itself from the temp folder: wait for it to finish
foreach ($i in 1..30) {
  if (-not (Test-Path $unins)) { break }
  Start-Sleep 1
}
Show-State "after the uninstall"
