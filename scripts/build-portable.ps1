# Builds the x64 or arm64 portable zip: app, FFmpeg, receiver daemon, yt-dlp and licences.
param(
    [string]$Cache = "$env:LOCALAPPDATA\AlptraTV\build-cache",
    [string]$Output = (Join-Path $PSScriptRoot '..\artifacts'),
    [string]$Compiler,
    [ValidateSet('x64', 'arm64')]
    [string]$Arch = 'x64'
)
$ErrorActionPreference = 'Stop'
$ProgressPreference = 'SilentlyContinue'
$root = (Resolve-Path (Join-Path $PSScriptRoot '..')).Path
$tar = "$env:SystemRoot\System32\tar.exe"

$arm = $Arch -eq 'arm64'
$ffmpegName = "ffmpeg-n8.1.3-9-g29e619e767-$(if ($arm) { 'winarm64' } else { 'win64' })-lgpl-shared-8.1"
$ffmpegUrl = "https://github.com/BtbN/FFmpeg-Builds/releases/download/autobuild-2026-09-30-13-08/$ffmpegName.zip"
$ffmpegSha = if ($arm) { '7674d11915c95c8f65eeec36b329917c3023f6bae5786549cc47aed52cc1cea7' } else { '3e47bda1607740550141e37c0e49d1e5182b34699f15adfd137ee266d346811a' }
$libusbVersion = '1.0.29'
$libusbFolder = if ($arm) { 'MinGW-llvm-aarch64' } else { 'MinGW64' }
$ytDlpVersion = '2026.08.19'
$ytDlpAsset = if ($arm) { 'yt-dlp_win_arm64' } else { 'yt-dlp_win' }
$ytDlpSha = if ($arm) { '2ad49db7429a6204721f711a44199a8c9fa8d5df2183dd7fedc4ef6c9e2e50d3' } else { '30b4c14aafab6082becff7881e41b76df46dc43ea7633479410a91e29da492bf' }
$rustTarget = if ($arm) { 'aarch64-pc-windows-msvc' } else { 'x86_64-pc-windows-msvc' }
if (-not $Compiler) { $Compiler = if ($arm) { 'aarch64-w64-mingw32-clang' } else { 'clang' } }

function Invoke-Native([string]$exe, [string[]]$arguments) {
    & $exe @arguments
    if ($LASTEXITCODE -ne 0) { throw "$exe failed ($LASTEXITCODE)" }
}

function Get-Verified([string]$url, [string]$file, [string]$sha) {
    if (-not (Test-Path $file)) { Invoke-WebRequest -Uri $url -OutFile $file }
    if ($sha) {
        $got = (Get-FileHash $file -Algorithm SHA256).Hash.ToLowerInvariant()
        if ($got -ne $sha) { Remove-Item $file; throw "$(Split-Path $file -Leaf) has SHA-256 $got, not $sha" }
    }
}

New-Item -ItemType Directory -Force $Cache, $Output | Out-Null
if (-not (Test-Path "$root\driver\CMakeLists.txt")) { throw 'driver/ is empty: run git submodule update --init' }

# FFmpeg
$ffmpeg = Join-Path $Cache $ffmpegName
if (-not (Test-Path "$ffmpeg\bin\avcodec-62.dll")) {
    $zip = "$Cache\$ffmpegName.zip"
    Get-Verified $ffmpegUrl $zip $ffmpegSha
    Invoke-Native $tar @('-xf', $zip, '-C', $Cache)
    Remove-Item $zip
}

# libusb
$libusb = "$Cache\libusb-$libusbVersion-$Arch"
if (-not (Test-Path "$libusb\lib\libusb-1.0.dll.a")) {
    $archive = "$Cache\libusb-$libusbVersion.7z"
    $extracted = "$Cache\libusb-$libusbVersion"
    Get-Verified "https://github.com/libusb/libusb/releases/download/v$libusbVersion/libusb-$libusbVersion.7z" $archive ''
    New-Item -ItemType Directory -Force $extracted, "$libusb\lib" | Out-Null
    Invoke-Native $tar @('-xf', $archive, '-C', $extracted)
    Copy-Item "$root\driver\third_party\libusb\libusb.h" $libusb
    Copy-Item "$extracted\$libusbFolder\dll\libusb-1.0.dll", "$extracted\$libusbFolder\static\libusb-1.0.dll.a", "$extracted\$libusbFolder\static\libusb-1.0.a" "$libusb\lib"
}

# yt-dlp
$ytDlp = "$Cache\yt-dlp-$ytDlpVersion-$Arch"
if (-not (Test-Path "$ytDlp\yt-dlp.exe")) {
    $zip = "$Cache\$ytDlpAsset-$ytDlpVersion.zip"
    Get-Verified "https://github.com/yt-dlp/yt-dlp/releases/download/$ytDlpVersion/$ytDlpAsset.zip" $zip $ytDlpSha
    New-Item -ItemType Directory -Force $ytDlp | Out-Null
    Invoke-Native $tar @('-xf', $zip, '-C', $ytDlp)
    Remove-Item $zip
    # The arm64 build ships yt-dlp_arm64.exe; the app expects yt-dlp.exe.
    if (Test-Path "$ytDlp\yt-dlp_arm64.exe") { Rename-Item "$ytDlp\yt-dlp_arm64.exe" 'yt-dlp.exe' }
    if (-not (Test-Path "$ytDlp\yt-dlp.exe")) { throw "No yt-dlp.exe in $ytDlpAsset.zip" }
}
Set-Content "$ytDlp\alptra-version.txt" $ytDlpVersion -Encoding ascii

# Daemon and firmware
$driverBuild = "$root\target\driver-$Arch"
if (-not (Test-Path "$driverBuild\CMakeCache.txt")) {
    $cross = if ($arm) { @('-DCMAKE_SYSTEM_NAME=Windows', '-DCMAKE_SYSTEM_PROCESSOR=ARM64') } else { @() }
    Invoke-Native cmake (@('-S', "$root\driver", '-B', $driverBuild, '-G', 'MinGW Makefiles', '-DCMAKE_BUILD_TYPE=Release',
        "-DCMAKE_C_COMPILER=$Compiler", '-DCMAKE_EXE_LINKER_FLAGS_RELEASE=-s', "-DUSB_DVBS2_LIBUSB_DIR:PATH=$libusb") + $cross)
}
Invoke-Native cmake @('--build', $driverBuild, '--target', 'usb-dvbs2-daemon', 'usb-dvbs2-firmware', '-j', '8')

# App
$env:FFMPEG_DIR = $ffmpeg
if (-not $env:BINDGEN_EXTRA_CLANG_ARGS) { $env:BINDGEN_EXTRA_CLANG_ARGS = "--target=$rustTarget" }
# Static CRT so VCRUNTIME140.dll is not required.
if ($env:RUSTFLAGS -notmatch 'crt-static') { $env:RUSTFLAGS = "$env:RUSTFLAGS -C target-feature=+crt-static".Trim() }
Push-Location $root
try { Invoke-Native cargo @('build', '--release', '--locked', '--target', $rustTarget) } finally { Pop-Location }
$objdump = Get-Command llvm-objdump -ErrorAction SilentlyContinue
if ($objdump) {
    $imports = & $objdump.Source -p "$root\target\$rustTarget\release\alptra-tv-app.exe" | Select-String 'DLL Name: (.+)' |
        ForEach-Object { $_.Matches[0].Groups[1].Value.Trim() }
    $runtime = $imports | Where-Object { $_ -match '^(vcruntime|msvcp)' }
    if ($runtime) { throw "alptra-tv-app.exe still needs $($runtime -join ', ')" }
}

# Package
$version = (Select-String -Path "$root\Cargo.toml" -Pattern '^version = "(.+)"').Matches[0].Groups[1].Value
$stage = "$root\target\package\AlptraTV"
if (Test-Path $stage) { Remove-Item $stage -Recurse -Force }
New-Item -ItemType Directory -Force $stage, "$stage\firmware", "$stage\licenses", "$stage\Assets" | Out-Null
Copy-Item "$root\target\$rustTarget\release\alptra-tv-app.exe" $stage
# Skip avdevice and avfilter (unused).
Copy-Item "$ffmpeg\bin\*.dll" $stage -Exclude 'avdevice-*.dll', 'avfilter-*.dll'
Copy-Item "$driverBuild\usb-dvbs2-daemon.exe", "$driverBuild\libusb-1.0.dll", "$root\third_party\libwdi\bin\dtv-driver-install.exe" $stage
Copy-Item "$driverBuild\firmware\*.fw" "$stage\firmware"
Copy-Item "$root\assets\logos.dat" "$stage\Assets"
Copy-Item $ytDlp "$stage\yt-dlp" -Recurse
Copy-Item "$ffmpeg\LICENSE.txt" "$stage\licenses\FFmpeg-LGPL-3.0.txt"
Copy-Item "$root\driver\LICENSE" "$stage\licenses\usb-dvbs2-daemon-GPL-2.0.txt"
Copy-Item "$root\third_party\libwdi\COPYING-LGPL.txt" "$stage\licenses\libwdi-LGPL-3.0.txt"
Copy-Item "$root\third_party\libwdi\SOURCE.txt" "$stage\licenses\libwdi-SOURCE.txt"
Copy-Item "$root\third_party\licenses\*.txt" "$stage\licenses"

$zipPath = Join-Path (Resolve-Path $Output) "AlptraTV_${version}_$Arch.zip"
if (Test-Path $zipPath) { Remove-Item $zipPath }
Compress-Archive -Path $stage -DestinationPath $zipPath -CompressionLevel Optimal
Write-Output $zipPath
