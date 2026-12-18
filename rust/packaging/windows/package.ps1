# Builds TurboDL-Setup-<version>.exe from the release build. Run from the checkout's root after
# `cargo build --release -p turbodl-app`, `pnpm install` (ffmpeg-static) and the extension's build.
# Inno Setup 6 is on GitHub's Windows images; elsewhere it is installed with Chocolatey.
param(
  [Parameter(Mandatory)] [string] $Version,
  [string] $OutDir = "packaging-out"
)
$ErrorActionPreference = "Stop"

$pkg = Join-Path $OutDir "pkg"
if (Test-Path $pkg) { Remove-Item -Recurse -Force $pkg }
New-Item -ItemType Directory -Force $pkg | Out-Null
Copy-Item rust/target/release/turbodl-app.exe, rust/target/release/turbodl.exe $pkg
Copy-Item rust/crates/app/assets/fonts/OFL.txt (Join-Path $pkg "LICENSE.NotoSansSymbols2.txt")
Copy-Item apps/extension/dist (Join-Path $pkg "extension") -Recurse
$ff = "node_modules/ffmpeg-static"
# ffmpeg-static only warns when it could not fetch the licence files: the package must not ship without them
Copy-Item "$ff/ffmpeg.exe", "$ff/ffmpeg.exe.LICENSE", "$ff/ffmpeg.exe.README" $pkg
Get-ChildItem $pkg | Format-Table Name, Length | Out-String | Write-Host

$iscc = (Get-Command iscc -ErrorAction SilentlyContinue).Source
if (-not $iscc) { $iscc = Join-Path ${env:ProgramFiles(x86)} "Inno Setup 6\ISCC.exe" }
if (-not (Test-Path $iscc)) {
  Write-Host "Inno Setup is not installed: choco install innosetup"
  choco install innosetup -y --no-progress
  if ($LASTEXITCODE -ne 0) { throw "choco install innosetup failed" }
}
Write-Host "Inno Setup: $iscc"
$out = (Resolve-Path $OutDir).Path
& $iscc /Q "/DAppVersion=$Version" "/DPackageDir=$((Resolve-Path $pkg).Path)" "/DOutputDir=$out" (Join-Path $PSScriptRoot "turbodl.iss")
if ($LASTEXITCODE -ne 0) { throw "ISCC failed with $LASTEXITCODE" }
$setup = Join-Path $out "TurboDL-Setup-$Version.exe"
if (-not (Test-Path $setup)) { throw "$setup was not made" }
Write-Host "Built $setup ($((Get-Item $setup).Length) bytes)"
