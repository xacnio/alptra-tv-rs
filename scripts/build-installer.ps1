# Builds AlptraTV_<version>_<arch>_setup.exe (Inno Setup 6) from target\package\AlptraTV (build-portable.ps1).
# The installer contains the same files as the portable zip and upgrades 1.x installs.
param(
    [string]$Output = (Join-Path $PSScriptRoot '..\artifacts'),
    [string]$Source,
    [ValidateSet('x64', 'arm64')]
    [string]$Arch = 'x64'
)
$ErrorActionPreference = 'Stop'
$root = (Resolve-Path (Join-Path $PSScriptRoot '..')).Path
if (-not $Source) { $Source = "$root\target\package\AlptraTV" }
if (-not (Test-Path "$Source\alptra-tv-app.exe")) { throw "No alptra-tv-app.exe in $($Source): run build-portable.ps1 first." }

$version = (Select-String -Path "$root\Cargo.toml" -Pattern '^version = "(.+)"').Matches[0].Groups[1].Value
if ($version -notmatch '^\d+\.\d+\.\d+$') { throw "The version in Cargo.toml is '$version', not three numbers." }

$iscc = (Get-Command ISCC.exe -ErrorAction SilentlyContinue).Source
if (-not $iscc) {
    $iscc = @("${env:ProgramFiles(x86)}\Inno Setup 6\ISCC.exe", "$env:ProgramFiles\Inno Setup 6\ISCC.exe") |
        Where-Object { Test-Path $_ } | Select-Object -First 1
}
if (-not $iscc) { throw 'Inno Setup 6 (ISCC.exe) is not installed: winget install JRSoftware.InnoSetup' }

New-Item -ItemType Directory -Force $Output | Out-Null
$Output = (Resolve-Path $Output).Path
& $iscc /Qp "/DAppVersion=$version" "/DArch=$Arch" "/DSourceDir=$Source" "/DOutputDir=$Output" "$root\packaging\setup\alptra-tv.iss"
if ($LASTEXITCODE -ne 0) { throw "ISCC failed ($LASTEXITCODE)" }
$setup = Join-Path $Output "AlptraTV_${version}_${Arch}_setup.exe"
if (-not (Test-Path $setup)) { throw "$setup was not made." }
Write-Output $setup
