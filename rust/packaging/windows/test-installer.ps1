# The Windows installer's runner test (CI runners only: it installs, starts and removes real programs and writes the
# user's registry and data folder; never run it on a real PC).
#   1. the Electron TurboDL 0.13.0 installed silently and started (its data, launchers and browser registration);
#      while it runs, the check that keeps the new app off its folder (D10): its lockfile can't be opened to write
#      (shared as the new app opens it), and the new app (`-ReleaseApp`, the release build, started as an installed run:
#      no TURBODL_USER_DATA) refuses to start, leaving the folder as it was (no marker, no electron-backup,
#      state.json unchanged);
#   2. the new installer run silently while that copy runs: Electron's folder, keys and processes gone; the new
#      folder, uninstall entry and Start Menu shortcut (AppUserModelID com.turbodl.app); the app started by the
#      installer took over the data (marker), the native-host manifest names the new exe, bin\turbodl.exe is the new
#      command; the data folder is still there;
#   3. the installer run again over the running new app (an update);
#   4. a silent uninstall: folder, entry, shortcut, Run value and processes gone, the data folder kept.
# Every failed check is listed; the script exits 1 if there was one.
param(
  [Parameter(Mandatory)] [string] $ElectronSetup,
  [Parameter(Mandatory)] [string] $Setup,
  [Parameter(Mandatory)] [string] $ReleaseApp
)
$ErrorActionPreference = "Continue"

$script:failures = @()
function Check([bool] $ok, [string] $what) {
  if ($ok) { Write-Host "  ok    $what" } else { Write-Host "  FAIL  $what"; $script:failures += $what }
}
function Wait-For([scriptblock] $condition, [int] $seconds) {
  foreach ($i in 1..($seconds * 2)) {
    if (& $condition) { return $true }
    Start-Sleep -Milliseconds 500
  }
  return [bool](& $condition)
}
# waits for the program itself, not for what it starts (Start-Process -Wait would wait for the app the installer
# starts, too); fails a run that takes more than 5 minutes
function Run-Setup([string] $file, [string[]] $arguments) {
  $p = Start-Process -FilePath $file -ArgumentList $arguments -PassThru
  $null = $p.Handle # keeps the exit code readable after the process ends
  if (-not $p.WaitForExit(300000)) { Write-Host "  $file is still running after 5 minutes"; return -1 }
  return $p.ExitCode
}
function Processes-In([string] $dir, [string] $name) {
  @(Get-Process -Name $name -ErrorAction SilentlyContinue | Where-Object { $_.Path -and $_.Path.StartsWith("$dir\", "OrdinalIgnoreCase") })
}
function Shortcut-Id([string] $folder, [string] $name) {
  $item = (New-Object -ComObject Shell.Application).Namespace($folder).ParseName($name)
  if ($item) { $item.ExtendedProperty("System.AppUserModel.ID") } else { $null }
}

$electronGuid = "f67a3020-5c30-52e0-9f65-f2281b3c0783"
$uninstall = "HKCU:\Software\Microsoft\Windows\CurrentVersion\Uninstall"
$electronDir = Join-Path $env:LOCALAPPDATA "Programs\@turbodldesktop"
$app = Join-Path $env:LOCALAPPDATA "Programs\TurboDL"
$exe = Join-Path $app "turbodl-app.exe"
$data = Join-Path $env:APPDATA "TurboDL"
$programs = Join-Path $env:APPDATA "Microsoft\Windows\Start Menu\Programs"
$lnk = Join-Path $programs "TurboDL.lnk"
$runKey = "HKCU:\Software\Microsoft\Windows\CurrentVersion\Run"
$newKey = Get-Item "$uninstall\*" -ErrorAction SilentlyContinue | Where-Object { $_.PSChildName -like "*_is1" }
if ($newKey -or (Test-Path $app) -or (Test-Path $data)) { throw "This runner already has a TurboDL: the test needs a clean user." }
# the release app for step 1b, copied aside before anything is installed (with its folder's name, so it finds nothing
# else of the build next to it)
$appCopy = Join-Path $env:RUNNER_TEMP "turbodl-d10\turbodl-app.exe"
New-Item -ItemType Directory -Force (Split-Path $appCopy) | Out-Null
Copy-Item -LiteralPath $ReleaseApp -Destination $appCopy
Write-Host "the release app for step 1b: $ReleaseApp ($((Get-Item -LiteralPath $ReleaseApp).Length) bytes), copied to $appCopy"

Write-Host "== 1. the Electron TurboDL 0.13.0"
Check ((Run-Setup $ElectronSetup @("/S")) -eq 0) "Electron's installer exited 0"
Check (Test-Path (Join-Path $electronDir "TurboDL.exe")) "Electron installed in $electronDir"
Check (Test-Path "$uninstall\$electronGuid") "Electron's uninstall key"
Start-Process -FilePath (Join-Path $electronDir "TurboDL.exe") | Out-Null
$manifest = Join-Path $data "native-host\com.turbodl.host.json"
Check (Wait-For { (Test-Path (Join-Path $data "Local State")) -and (Test-Path $manifest) -and (Test-Path (Join-Path $data "bin\turbodl.cfg")) } 90) "Electron made its data folder, browser launcher and command"
Start-Sleep 3
$electronFiles = @(Get-ChildItem $data -Name)
Write-Host "  Electron's data folder: $($electronFiles -join ', ')"
Write-Host "  Electron's manifest: $(Get-Content $manifest -Raw)"
Check ((Processes-In $electronDir "TurboDL").Count -gt 0) "Electron is running (the installer must stop it)"

Write-Host "== 1b. while Electron runs, the new app keeps off its folder (D10)"
$marker = Join-Path $data "rust-migrated.json"
$lock = Join-Path $data "lockfile"
$held = $false
try {
  $stream = [IO.File]::Open($lock, 'Open', 'Write', 'ReadWrite, Delete')
  $stream.Close()
} catch {
  $e = $_.Exception
  while ($e.InnerException) { $e = $e.InnerException }
  # ERROR_SHARING_VIOLATION (32), as HRESULT 0x80070020
  $held = ($e.HResult -band 0xFFFF) -eq 32
  Write-Host "  lockfile: $($e.Message)"
}
Check $held "Electron's lockfile can't be opened to write (a sharing violation)"
$stateFile = Join-Path $data "state.json"
$stateBefore = if (Test-Path $stateFile) { (Get-FileHash $stateFile).Hash } else { "none" }
Write-Host "  starting $appCopy (there: $(Test-Path -LiteralPath $appCopy))"
# an installed run: no TURBODL_USER_DATA, so the folder is %APPDATA%\TurboDL, Electron's (a disposable runner)
$start = [Diagnostics.ProcessStartInfo]::new($appCopy)
foreach ($arg in "--headless", "--port", "0") { $start.ArgumentList.Add($arg) }
$start.UseShellExecute = $false
$start.RedirectStandardOutput = $true
$start.RedirectStandardError = $true
$start.WorkingDirectory = Split-Path $appCopy
$null = $start.Environment.Remove("TURBODL_USER_DATA")
$ended = $false
$said = ""
try {
  $refused = [Diagnostics.Process]::Start($start)
  $out = $refused.StandardOutput.ReadToEndAsync()
  $err = $refused.StandardError.ReadToEndAsync()
  $ended = $refused.WaitForExit(60000)
  if (-not $ended) { $refused.Kill($true) }
  $said = $err.Result + $out.Result
} catch {
  Write-Host "  couldn't start it: $($_.Exception.Message)"
}
Write-Host "  the new app said: $said"
Check ($ended -and $refused.ExitCode -eq 1) "the new app refused to start (exit $(if ($ended) { $refused.ExitCode } else { 'none' }))"
Check ($said -like "*The old TurboDL is still running*") "it said the old TurboDL is still running"
Check (-not (Test-Path $marker)) "no takeover marker"
Check (-not (Test-Path (Join-Path $data "electron-backup"))) "no electron-backup"
$stateAfter = if (Test-Path $stateFile) { (Get-FileHash $stateFile).Hash } else { "none" }
Check ($stateAfter -eq $stateBefore) "state.json unchanged ($stateBefore)"
Check (Test-Path (Join-Path $data "native-host\turbodl-host.bat")) "Electron's browser launcher is still there"
Check ((Processes-In $electronDir "TurboDL").Count -gt 0) "Electron still runs"

Write-Host "== 2. the new installer, silent, over the running Electron app"
$log = Join-Path $env:RUNNER_TEMP "turbodl-install.log"
Check ((Run-Setup $Setup @("/VERYSILENT", "/SUPPRESSMSGBOXES", "/NORESTART", "/LOG=`"$log`"")) -eq 0) "the installer exited 0"
Get-Content $log -ErrorAction SilentlyContinue | Select-String -Pattern "Electron|Stopping|uninstaller|Removed|Not an" | ForEach-Object { Write-Host "  log: $($_.Line)" }
Check ((Processes-In $electronDir "TurboDL").Count -eq 0) "no Electron process left"
Check (-not (Test-Path $electronDir)) "Electron's folder is gone"
Check (-not (Test-Path "$uninstall\$electronGuid")) "Electron's uninstall key is gone"
Check (-not (Test-Path "HKCU:\Software\$electronGuid")) "Electron's own key is gone"
$desktop = [Environment]::GetFolderPath("Desktop")
$desktopLnk = Join-Path $desktop "TurboDL.lnk"
# Electron's desktop shortcut is replaced by the new app's (the task is checked over an Electron install)
Check ((Test-Path $desktopLnk) -and (New-Object -ComObject WScript.Shell).CreateShortcut($desktopLnk).TargetPath -eq $exe) "the desktop shortcut starts the new app"
Check ((Shortcut-Id $desktop "TurboDL.lnk") -eq "com.turbodl.app") "the desktop shortcut's AppUserModelID is com.turbodl.app"
foreach ($file in "turbodl-app.exe", "turbodl.exe", "ffmpeg.exe", "ffmpeg.exe.LICENSE", "ffmpeg.exe.README", "LICENSE.NotoSansSymbols2.txt", "extension\manifest.json", "unins000.exe") {
  Check (Test-Path (Join-Path $app $file)) "installed $file"
}
$entry = Get-Item "$uninstall\*" -ErrorAction SilentlyContinue | Where-Object { $_.PSChildName -like "*_is1" } | Get-ItemProperty
Check ($entry -and $entry.DisplayName -eq "TurboDL" -and $entry.InstallLocation -eq "$app\") "uninstall entry ($($entry.PSChildName): $($entry.DisplayName) $($entry.DisplayVersion))"
Check (Test-Path $lnk) "Start Menu TurboDL.lnk"
$id = Shortcut-Id $programs "TurboDL.lnk"
Check ($id -eq "com.turbodl.app") "the shortcut's AppUserModelID is com.turbodl.app ($id)"
$target = (New-Object -ComObject WScript.Shell).CreateShortcut($lnk).TargetPath
Check ($target -eq $exe) "the shortcut starts $exe ($target)"

Check (Wait-For { (Processes-In $app "turbodl-app").Count -gt 0 } 30) "the installer started the new app"
Check (Wait-For { Test-Path $marker } 60) "the app took over the data folder (rust-migrated.json)"
if (Test-Path $marker) { Write-Host "  marker: $(Get-Content $marker -Raw)" }
Check (Wait-For { (Test-Path $manifest) -and ((Get-Content $manifest -Raw | ConvertFrom-Json).path -eq $exe) } 30) "the native-host manifest names $exe"
$chrome = (Get-ItemProperty "HKCU:\Software\Google\Chrome\NativeMessagingHosts\com.turbodl.host" -ErrorAction SilentlyContinue)."(default)"
Check ($chrome -eq $manifest) "Chrome's native-host key names the manifest ($chrome)"
Check (-not (Test-Path (Join-Path $data "native-host\turbodl-host.bat"))) "Electron's browser launcher is gone"
Check (-not (Test-Path (Join-Path $data "bin\turbodl.cfg"))) "Electron's command config is gone"
$command = Join-Path $data "bin\turbodl.exe"
Check ((Test-Path $command) -and ((Get-FileHash $command).Hash -eq (Get-FileHash (Join-Path $app "turbodl.exe")).Hash)) "bin\turbodl.exe is the new command"
Check (Test-Path (Join-Path $data "electron-backup")) "electron-backup holds Electron's stores"
# not kept: the sealed files (moved aside by the takeover) and Chromium's lockfile (it goes with the Electron process)
$missing = @($electronFiles | Where-Object { $_ -notin @("instagram-session.bin", "telegram-token.bin", "lockfile") -and -not (Test-Path (Join-Path $data $_)) })
Check ($missing.Count -eq 0) "the data folder kept Electron's files (missing: $($missing -join ', '))"
& (Join-Path $app "turbodl.exe") --version
Get-Content (Join-Path $data "crash.log") -ErrorAction SilentlyContinue | ForEach-Object { Write-Host "  crash.log: $_" }

Write-Host "== 3. the installer again, over the running new app (an update)"
$stale = Join-Path $app "extension\dropped-in-a-later-version.js"
Set-Content $stale "//"
$before = @(Processes-In $app "turbodl-app" | ForEach-Object { $_.Id })
Check ((Run-Setup $Setup @("/VERYSILENT", "/SUPPRESSMSGBOXES", "/NORESTART")) -eq 0) "the update exited 0"
Check (Wait-For { @(Processes-In $app "turbodl-app" | Where-Object { $_.Id -notin $before }).Count -gt 0 } 30) "the update stopped the app and started the new one"
Check (@(Processes-In $app "turbodl-app" | Where-Object { $_.Id -in $before }).Count -eq 0) "the old process is gone"
Check (-not (Test-Path $stale)) "the update replaced the extension folder whole"
Check (Test-Path (Join-Path $app "extension\manifest.json")) "the extension is there after the update"

Write-Host "== 4. silent uninstall"
# as "Start TurboDL when the computer starts" writes it
Set-ItemProperty $runKey -Name "TurboDL" -Value "`"$exe`" --hidden"
$unins = Join-Path $app "unins000.exe"
Check ((Run-Setup $unins @("/VERYSILENT", "/SUPPRESSMSGBOXES", "/NORESTART")) -eq 0) "the uninstaller exited 0"
# it goes on in a copy of itself from the temp folder
Check (Wait-For { -not (Test-Path $app) } 60) "the install folder is gone"
Check ((Processes-In $app "turbodl-app").Count -eq 0) "no TurboDL process left"
Check (-not (Get-Item "$uninstall\*" -ErrorAction SilentlyContinue | Where-Object { $_.PSChildName -like "*_is1" })) "the uninstall entry is gone"
Check (-not (Test-Path $lnk)) "the Start Menu shortcut is gone"
Check (-not (Test-Path $desktopLnk)) "the desktop shortcut is gone"
Check ($null -eq (Get-ItemProperty $runKey -Name "TurboDL" -ErrorAction SilentlyContinue)) "the Run value is gone"
Check ((Test-Path $marker) -and (Test-Path (Join-Path $data "Local State")) -and (Test-Path $manifest)) "the data folder is kept"

if ($script:failures.Count -gt 0) {
  Write-Host "`n$($script:failures.Count) check(s) failed:"
  $script:failures | ForEach-Object { Write-Host "  - $_" }
  exit 1
}
Write-Host "`nAll checks passed."
