# Packs a GitHub release's CI-built zip as an MSIX for the Microsoft Store.
# The Store signs the package; -Sign uses a local test certificate instead.
param(
    [string]$Tag,
    [string]$Repository = 'xacnio/alptra-tv-desktop',
    [string]$Zip,
    [string]$OutputDir,
    [switch]$Sign,
    [ValidateSet('x64', 'arm64')]
    [string]$Arch = 'x64'
)

$ErrorActionPreference = 'Stop'
$root = Split-Path -Parent $PSScriptRoot
$packaging = Join-Path $root 'packaging\msix'
if (-not $OutputDir) { $OutputDir = Join-Path $root 'artifacts' }

function Find-SdkTool([string]$Name) {
    $command = Get-Command $Name -ErrorAction SilentlyContinue
    if ($command) { return $command.Source }
    $found = Get-ChildItem "${env:ProgramFiles(x86)}\Windows Kits\10\bin" -Recurse -Filter $Name -ErrorAction SilentlyContinue |
        Where-Object { $_.FullName -match '\\x64\\' } | Sort-Object FullName -Descending | Select-Object -First 1
    if (-not $found) { throw "$Name not found. Install the Windows SDK." }
    $found.FullName
}

function Invoke-Native([string]$File, [string[]]$Arguments) {
    & $File @Arguments
    if ($LASTEXITCODE -ne 0) { throw "$File failed with exit code $LASTEXITCODE" }
}

function Escape-Xml([string]$Text) { [System.Security.SecurityElement]::Escape($Text) }

# Windows publisher id: 13 base-32 digits of SHA-256 over the UTF-16 publisher string.
function Get-PublisherId([string]$Publisher) {
    $sha = [System.Security.Cryptography.SHA256]::Create()
    try { $hash = $sha.ComputeHash([System.Text.Encoding]::Unicode.GetBytes($Publisher)) } finally { $sha.Dispose() }
    $bits = (-join ($hash[0..7] | ForEach-Object { [Convert]::ToString($_, 2).PadLeft(8, '0') })) + '0'
    $digits = '0123456789abcdefghjkmnpqrstvwxyz'
    -join (0..12 | ForEach-Object { $digits[[Convert]::ToInt32($bits.Substring($_ * 5, 5), 2)] })
}

$work = Join-Path $root 'target\msix'
if (Test-Path $work) { Remove-Item $work -Recurse -Force }
New-Item -ItemType Directory -Path $work | Out-Null

if (-not $Zip) {
    if (-not $Tag) {
        $toml = Get-Content (Join-Path $root 'Cargo.toml') -Raw
        if ($toml -notmatch '(?m)^version\s*=\s*"([^"]+)"') { throw 'No version in Cargo.toml.' }
        $Tag = "v$($Matches[1])"
    }
    Write-Host "==> Downloading the $Arch zip of $Tag from $Repository" -ForegroundColor Cyan
    Invoke-Native 'gh' @('release', 'download', $Tag, '--repo', $Repository, '--pattern', "*_$Arch.zip", '--dir', $work)
    $Zip = (Get-ChildItem $work -Filter "*_$Arch.zip" | Select-Object -First 1).FullName
    if (-not $Zip) { throw "The release $Tag has no $Arch zip." }

    # Verify against the release checksums.
    Invoke-Native 'gh' @('release', 'download', $Tag, '--repo', $Repository, '--pattern', 'SHA256SUMS.txt', '--dir', $work)
    $name = Split-Path $Zip -Leaf
    $line = Get-Content (Join-Path $work 'SHA256SUMS.txt') | Where-Object { $_ -match [regex]::Escape($name) + '$' } | Select-Object -First 1
    if (-not $line) { throw "SHA256SUMS.txt has no line for $name." }
    $expected = ($line -split '\s+')[0].ToLowerInvariant()
    $actual = (Get-FileHash $Zip -Algorithm SHA256).Hash.ToLowerInvariant()
    if ($expected -ne $actual) { throw "$name does not match SHA256SUMS.txt." }
}

$name = Split-Path $Zip -Leaf
if ($name -notmatch "_(\d+\.\d+\.\d+)_$Arch\.zip$") { throw "Cannot read the version from $name." }
$version = $Matches[1]
$packageVersion = "$version.0"

Write-Host '==> Unpacking' -ForegroundColor Cyan
$unpacked = Join-Path $work 'unpacked'
Expand-Archive -Path $Zip -DestinationPath $unpacked
$content = Join-Path $unpacked 'AlptraTV'
if (-not (Test-Path (Join-Path $content 'alptra-tv-app.exe'))) { throw 'The zip has no AlptraTV\alptra-tv-app.exe.' }
# Older zips include unused FFmpeg libraries.
Get-ChildItem $content -Filter '*.dll' | Where-Object Name -match '^(avdevice|avfilter)-' | Remove-Item

$config = Get-Content (Join-Path $packaging 'package.json') -Raw | ConvertFrom-Json
$manifest = (Get-Content (Join-Path $packaging 'Package.appxmanifest') -Raw).
    Replace('{{IDENTITY_NAME}}', (Escape-Xml $config.identityName)).
    Replace('{{PUBLISHER}}', (Escape-Xml $config.publisher)).
    Replace('{{VERSION}}', $packageVersion).
    Replace('{{PROCESSOR_ARCHITECTURE}}', $Arch).
    Replace('{{DISPLAY_NAME}}', (Escape-Xml $config.displayName)).
    Replace('{{PUBLISHER_DISPLAY_NAME}}', (Escape-Xml $config.publisherDisplayName)).
    Replace('{{APP_DISPLAY_NAME}}', (Escape-Xml $config.appDisplayName)).
    Replace('{{DESCRIPTION}}', (Escape-Xml $config.description))
[System.IO.File]::WriteAllText((Join-Path $content 'AppxManifest.xml'), $manifest, [System.Text.UTF8Encoding]::new($false))
Copy-Item (Join-Path $packaging 'Images') (Join-Path $content 'Images') -Recurse

# Scaled logos are resolved via resources.pri.
Write-Host '==> Indexing resources' -ForegroundColor Cyan
$makepri = Find-SdkTool 'makepri.exe'
$priConfig = Join-Path $work 'priconfig.xml'
Invoke-Native $makepri @('createconfig', '/cf', $priConfig, '/dq', 'en-US_tr-TR_de-DE', '/pv', '10.0.0', '/o')
# Single package, not a bundle: keep all resources in the main resources.pri.
$xml = [xml](Get-Content $priConfig -Raw)
$xml.SelectNodes('//packaging') | ForEach-Object { [void]$_.ParentNode.RemoveChild($_) }
$xml.Save($priConfig)
Invoke-Native $makepri @('new', '/pr', $content, '/cf', $priConfig, '/mn', (Join-Path $content 'AppxManifest.xml'), '/of', (Join-Path $content 'resources.pri'), '/o')

New-Item -ItemType Directory -Path $OutputDir -Force | Out-Null
$msix = Join-Path $OutputDir "$($config.identityName)_${packageVersion}_${Arch}__$(Get-PublisherId $config.publisher).msix"
Write-Host '==> Packing' -ForegroundColor Cyan
Invoke-Native (Find-SdkTool 'makeappx.exe') @('pack', '/d', $content, '/p', $msix, '/o')

if ($Sign) {
    $certDir = Join-Path $env:LOCALAPPDATA 'AlptraTV\build-cache\msix-certificate'
    $safeName = ($config.publisher -replace '[^A-Za-z0-9]', '_')
    $pfx = Join-Path $certDir "$safeName.pfx"
    $password = 'alptra-test'
    if (-not (Test-Path $pfx)) {
        New-Item -ItemType Directory -Path $certDir -Force | Out-Null
        $cert = New-SelfSignedCertificate -Type Custom -Subject $config.publisher -KeyUsage DigitalSignature `
            -FriendlyName 'Alptra TV MSIX test certificate' -CertStoreLocation 'Cert:\CurrentUser\My' `
            -TextExtension @('2.5.29.37={text}1.3.6.1.5.5.7.3.3', '2.5.29.19={text}false')
        Export-PfxCertificate -Cert $cert -FilePath $pfx -Password (ConvertTo-SecureString $password -Force -AsPlainText) | Out-Null
        Export-Certificate -Cert $cert -FilePath (Join-Path $certDir "$safeName.cer") | Out-Null
    }
    Invoke-Native (Find-SdkTool 'signtool.exe') @('sign', '/fd', 'SHA256', '/f', $pfx, '/p', $password, $msix)
}

Write-Host "==> Done: $msix" -ForegroundColor Green
