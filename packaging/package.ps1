# Builds the release binary and both Windows downloads into dist\:
#   tabula-<version>-setup.exe           installer (Inno Setup 6)
#   tabula-<version>-windows-x64-portable.zip   unzip and run; settings stay in its data\ folder
# Usage: powershell -ExecutionPolicy Bypass -File packaging\package.ps1 [-SkipBuild]

param([switch]$SkipBuild)
$ErrorActionPreference = "Stop"
$root = Split-Path -Parent $PSScriptRoot
Set-Location $root

$version = (Select-String -Path Cargo.toml -Pattern '^version = "(.+)"' | Select-Object -First 1).Matches[0].Groups[1].Value
if (-not $SkipBuild) { cargo build --release; if ($LASTEXITCODE) { exit $LASTEXITCODE } }
$exe = Join-Path $root "target\release\tabula.exe"
$dist = Join-Path $root "dist"
New-Item -ItemType Directory -Force $dist | Out-Null

# Portable zip: the exe, an empty data\ folder (which switches Tabula to portable mode) and licenses.
$stage = Join-Path $dist "Tabula"
if (Test-Path $stage) { Remove-Item -Recurse -Force $stage }
New-Item -ItemType Directory -Force (Join-Path $stage "data") | Out-Null
Copy-Item $exe $stage
Copy-Item LICENSE (Join-Path $stage "LICENSE.txt")
Copy-Item assets\fonts\LICENSES.txt (Join-Path $stage "FONT-LICENSES.txt")
Set-Content -Encoding utf8 (Join-Path $stage "data\README.txt") @"
Tabula keeps its saved connections and settings in this folder while it exists, so the whole
Tabula folder can be moved or carried on a USB drive. Delete this folder to use %APPDATA%\Tabula
instead. Passwords are stored in the Windows Credential Manager, not here.
"@
$zip = Join-Path $dist "tabula-$version-windows-x64-portable.zip"
if (Test-Path $zip) { Remove-Item -Force $zip }
Compress-Archive -Path $stage -DestinationPath $zip -CompressionLevel Optimal
Remove-Item -Recurse -Force $stage

# Installer.
$iscc = @("$env:LOCALAPPDATA\Programs\Inno Setup 6\ISCC.exe", "${env:ProgramFiles(x86)}\Inno Setup 6\ISCC.exe") |
    Where-Object { Test-Path $_ } | Select-Object -First 1
if (-not $iscc) { throw "Inno Setup 6 not found: winget install --id JRSoftware.InnoSetup -e" }
& $iscc /Q "/DAppVersion=$version" "/DExe=$exe" "/DOutDir=$dist" packaging\tabula.iss
if ($LASTEXITCODE) { exit $LASTEXITCODE }

Get-ChildItem $dist -File | Where-Object Name -like "tabula-*" | ForEach-Object {
    $hash = (Get-FileHash $_.FullName -Algorithm SHA256).Hash.ToLower()
    "{0}  {1}" -f $hash, $_.Name
} | Set-Content -Encoding ascii (Join-Path $dist "SHA256SUMS.txt")
Get-ChildItem $dist -File | Format-Table Name, @{n = "MB"; e = { [math]::Round($_.Length / 1MB, 1) } }
