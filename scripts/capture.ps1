<#
.SYNOPSIS
    Captures app screenshots in every language from the running window.

.DESCRIPTION
    Starts the app once per language on an isolated data folder (ALPTRA_TV_DATA)
    and drives it through a named pipe (--capture-pipe, src/app/capture.rs).
    After each step only the app window is rendered (PrintWindow).

    --copyright-mode makes the app blur broadcast video, teletext and subtitles;
    no post-processing is done.

    The data folder is copied once from the capture profile prepared by the
    C# repository's website/scripts/capture.ps1, and reset before each language
    with its reset-profile.py.

    Output: <OutputRoot>/<language>/<name>.png

    -Tour also writes the tour screens as WebP into assets/tour (used by the
    in-app tour and what's new pages).

.EXAMPLE
    ./scripts/capture.ps1
    ./scripts/capture.ps1 -Languages tr -Only guide,settings-iptv
#>
param(
    [string[]]$Languages = @('en', 'tr', 'de'),
    [string[]]$Only,
    [string]$PreviewChannel = 'TRT 1 HD',
    [string]$RadioChannel = 'TRT FM',
    [string]$SourceProfile = (Join-Path $env:LOCALAPPDATA 'AlptraTV-capture'),
    [string]$DataFolder = (Join-Path $env:LOCALAPPDATA 'AlptraTV-capture-rs'),
    [string]$CsharpRepository = (Join-Path $PSScriptRoot '..\..\dtv-cs'),
    [string]$OutputRoot = (Join-Path $PSScriptRoot '..\target\screenshots'),
    [switch]$Tour,
    # Shown ~560 px wide in the tour; extra resolution keeps text sharp when enlarged.
    [int]$TourWidth = 1365,
    [int]$TourQuality = 90
)

$ErrorActionPreference = 'Stop'

$repository = (Resolve-Path (Join-Path $PSScriptRoot '..')).Path
$executable = Join-Path $repository 'target\release\alptra-tv-app.exe'
$siteScripts = Join-Path (Resolve-Path $CsharpRepository).Path 'website\scripts'

# App language indices.
$languageIndex = @{ tr = 0; en = 1; de = 2 }

# --- screens ---------------------------------------------------------------
# Each: pipe commands to reach the screen and a settle time (ms).
# Screens run in order in one window, so each lists only the steps it adds.

$screens = [ordered]@{
    'watching-channel-list' = @{ Steps = @('pages', 'list satellite', 'channel-list', 'controls'); Settle = 1500 }
    'watching-full-screen'  = @{ Steps = @('pages', 'fullscreen', 'controls'); Settle = 2000 }
    'guide'                 = @{ Steps = @('pages', 'guide'); Settle = 2000 }
    'teletext'              = @{ Steps = @('pages', 'channel-list', 'teletext 100'); Settle = 6000 }
    'iptv-channel-list'     = @{ Steps = @('pages', 'list iptv', 'channel-list', 'controls'); Settle = 2500 }
    'mixed-channel-list'    = @{ Steps = @('pages', 'list mixed', 'channel-list', 'controls'); Settle = 2500 }
    'channel-manager'       = @{ Steps = @('pages', 'list satellite', 'manager'); Settle = 3000 }
    'recordings'            = @{ Steps = @('pages', 'recordings'); Settle = 1200 }
    'settings-subtitles'    = @{ Steps = @('pages', 'settings Subtitles'); Settle = 2500 }
    'settings-general'      = @{ Steps = @('settings General'); Settle = 800 }
    'settings-appearance'   = @{ Steps = @('settings Appearance'); Settle = 800 }
    'settings-picture'      = @{ Steps = @('settings Picture'); Settle = 800 }
    'settings-playback'     = @{ Steps = @('settings Playback'); Settle = 800 }
    'settings-recording'    = @{ Steps = @('settings Recording'); Settle = 800 }
    'settings-receiver'     = @{ Steps = @('settings Receiver'); Settle = 1500 }
    'settings-sharing'      = @{ Steps = @('settings Receiver sharing'); Settle = 1200 }
    'settings-satellite'    = @{ Steps = @('settings Satellite'); Settle = 800 }
    'channel-search'        = @{ Steps = @('settings Channel search'); Settle = 800 }
    'settings-tkgs'         = @{ Steps = @('settings TKGS'); Settle = 800 }
    'settings-iptv'         = @{ Steps = @('settings IPTV playlists'); Settle = 1200 }
    'settings-iptv-groups'  = @{ Steps = @('settings IPTV groups'); Settle = 1200 }
    'settings-shortcuts'    = @{ Steps = @('settings Shortcuts'); Settle = 800 }
    'settings-backup'       = @{ Steps = @('settings Backup and restore'); Settle = 800 }
    'settings-about'        = @{ Steps = @('settings About'); Settle = 800 }
    'radio'                 = @{ Steps = @('pages', 'list satellite', 'channel-list', "play $RadioChannel", 'controls'); Settle = 2500 }
    'whats-new'             = @{ Steps = @('pages', 'whatsnew'); Settle = 2500 }
    'tour'                  = @{ Steps = @('pages', 'tour welcome'); Settle = 2500 }
    'setup'                 = @{ Steps = @('pages', 'setup'); Settle = 1200 }
    'setup-usage'           = @{ Steps = @('setup usage'); Settle = 800 }
    'setup-receiver'        = @{ Steps = @('setup receiver'); Settle = 2500 }
    'setup-satellite'       = @{ Steps = @('setup satellite'); Settle = 1500 }
    'setup-channels'        = @{ Steps = @('setup channels'); Settle = 1500 }
    'setup-internet'        = @{ Steps = @('setup internet'); Settle = 800 }
    'setup-done'            = @{ Steps = @('setup done'); Settle = 800 }
    'timeshift'             = @{
        Steps = @('pages', 'list satellite', 'channel-list', "play $PreviewChannel", 'timeshift back', 'controls')
        Settle = 2000
    }
    'multi-view'            = @{
        Steps = @('pages', 'list satellite', 'multiview on', 'tile same', 'tile same', 'tile same', 'focus 0', 'controls')
        Settle = 5000
    }
    'vod-home'              = @{ Steps = @('pages', 'vod'); Settle = 5000 }
    'ambient'               = @{
        Steps = @('pages', 'list satellite', 'channel-list', "play $PreviewChannel", 'ambient on', 'controls')
        Settle = 2500
    }
}

# Tour slides generated from each screen.
$tourSlides = @{
    'watching-channel-list' = @('channel-list', 'welcome')
    'mixed-channel-list'    = @('all-list')
    'iptv-channel-list'     = @('playlists', 'my-lists')
    'channel-manager'       = @('manager')
    'guide'                 = @('guide')
    'recordings'            = @('recordings')
    'teletext'              = @('sound-subtitles')
    'radio'                 = @('radio')
    'watching-full-screen'  = @('picture')
    'settings-satellite'    = @('satellite')
    'settings-shortcuts'    = @('keyboard', 'remote-device')
    'settings-backup'       = @('backup')
    'settings-appearance'   = @('customise', 'effects')
    'setup'                 = @('setup')
    'timeshift'             = @('timeshift')
    'multi-view'            = @('multi-view')
    'ambient'               = @('ambient')
    'vod-home'              = @('vod')
}
$tourFolder = Join-Path $repository 'assets\tour'
if ($Tour) {
    $ffmpegCommand = Get-Command ffmpeg -ErrorAction SilentlyContinue
    if (-not $ffmpegCommand) { throw 'ffmpeg is needed for -Tour; it turns the screens into WebP.' }
    $ffmpeg = $ffmpegCommand.Source
}

$wanted = if ($Only) { @($Only | ForEach-Object { $_ -split ',' } | ForEach-Object { $_.Trim() -replace '\.png$', '' }) } else { @() }
$names = @($screens.Keys | Where-Object { $wanted.Count -eq 0 -or $wanted -contains $_ })
if ($names.Count -eq 0) { throw "Nothing to capture for '$Only'." }

# --- setup -----------------------------------------------------------------

if (Get-Process -Name 'alptra-tv-app' -ErrorAction SilentlyContinue) {
    throw 'Close Alptra TV before capturing: the script starts and closes it itself.'
}
if (-not (Test-Path -LiteralPath $executable)) { throw "Build the release first: $executable" }

if (-not (Test-Path -LiteralPath (Join-Path $DataFolder 'dtv.db'))) {
    if (-not (Test-Path -LiteralPath (Join-Path $SourceProfile 'dtv.db'))) {
        throw "No capture profile in ${SourceProfile}: prepare it with the C# capture (npm run capture:build -- -RefreshProfile)."
    }
    Write-Output "Copying the capture data folder to $DataFolder"
    Copy-Item -LiteralPath $SourceProfile -Destination $DataFolder -Recurse
}

$demoVod = Join-Path $siteScripts 'demo_vod.py'
$vodServer = $null
if (Test-Path -LiteralPath $demoVod) {
    $vodServer = Start-Process -FilePath python -ArgumentList "`"$demoVod`" serve `"$DataFolder`"" -PassThru -WindowStyle Hidden
}

Add-Type -AssemblyName System.Drawing
if (-not ('AlptraCapture' -as [type])) {
    Add-Type @'
using System;
using System.Runtime.InteropServices;

public static class AlptraCapture
{
    [StructLayout(LayoutKind.Sequential)] public struct Rect { public int Left, Top, Right, Bottom; }
    [StructLayout(LayoutKind.Sequential)] public struct Point { public int X, Y; }

    [DllImport("user32.dll")] public static extern bool GetWindowRect(IntPtr window, out Rect rect);
    [DllImport("user32.dll")] public static extern bool GetClientRect(IntPtr window, out Rect rect);
    [DllImport("user32.dll")] public static extern bool ClientToScreen(IntPtr window, ref Point point);
    [DllImport("user32.dll")] public static extern bool ShowWindow(IntPtr window, int command);
    [DllImport("user32.dll")] public static extern bool PrintWindow(IntPtr window, IntPtr target, uint flags);
}
'@
}

# Captures the window's client area.
function Get-WindowFrame([IntPtr]$Window) {
    $bounds = New-Object AlptraCapture+Rect
    [AlptraCapture]::GetWindowRect($Window, [ref]$bounds) | Out-Null
    $client = New-Object AlptraCapture+Rect
    [AlptraCapture]::GetClientRect($Window, [ref]$client) | Out-Null
    $origin = New-Object AlptraCapture+Point
    [AlptraCapture]::ClientToScreen($Window, [ref]$origin) | Out-Null
    $windowWidth = $bounds.Right - $bounds.Left
    $windowHeight = $bounds.Bottom - $bounds.Top
    $crop = New-Object System.Drawing.Rectangle ($origin.X - $bounds.Left), ($origin.Y - $bounds.Top), $client.Right, $client.Bottom

    $whole = New-Object System.Drawing.Bitmap $windowWidth, $windowHeight, ([System.Drawing.Imaging.PixelFormat]::Format32bppArgb)
    $graphics = [System.Drawing.Graphics]::FromImage($whole)
    $dc = $graphics.GetHdc()
    # PW_RENDERFULLCONTENT: renders only this window, not the desktop.
    $ok = [AlptraCapture]::PrintWindow($Window, $dc, 2)
    $graphics.ReleaseHdc($dc)
    $graphics.Dispose()
    if (-not $ok) { $whole.Dispose(); throw 'Windows could not render the window.' }

    $frame = $whole.Clone($crop, [System.Drawing.Imaging.PixelFormat]::Format24bppRgb)
    $whole.Dispose()
    return $frame
}

# --- one app instance per language -----------------------------------------

$failures = 0
try {
foreach ($language in $Languages) {
    if (-not $languageIndex.ContainsKey($language)) { throw "Unknown language '$language': en, tr or de." }
    $folder = Join-Path $OutputRoot $language
    New-Item -ItemType Directory -Path $folder -Force | Out-Null
    $clock = [System.Diagnostics.Stopwatch]::StartNew()

    # Recopy the databases each run; the app migrates them to its own schema.
    foreach ($file in 'dtv.db', 'iptv.db') {
        foreach ($suffix in '', '-wal', '-shm') {
            Remove-Item -LiteralPath (Join-Path $DataFolder "$file$suffix") -ErrorAction SilentlyContinue
            $from = Join-Path $SourceProfile "$file$suffix"
            if (Test-Path -LiteralPath $from) { Copy-Item -LiteralPath $from -Destination $DataFolder }
        }
    }
    python (Join-Path $siteScripts 'reset-profile.py') $DataFolder $language
    if ($LASTEXITCODE -ne 0) { throw 'The capture data folder could not be reset.' }

    $pipeName = "alptra-capture-$PID-$language"
    $env:ALPTRA_TV_DATA = $DataFolder
    try {
        $process = Start-Process -FilePath $executable -PassThru -ArgumentList "--language $($languageIndex[$language]) --copyright-mode --capture-pipe $pipeName"
    }
    finally {
        Remove-Item Env:\ALPTRA_TV_DATA -ErrorAction SilentlyContinue
    }

    $pipe = $null
    try {
        $pipe = New-Object System.IO.Pipes.NamedPipeClientStream('.', $pipeName, [System.IO.Pipes.PipeDirection]::InOut)
        $pipe.Connect(30000)
        $reader = New-Object System.IO.StreamReader($pipe)
        $writer = New-Object System.IO.StreamWriter($pipe)
        $writer.AutoFlush = $true

        function Send([string]$Command) {
            $writer.WriteLine($Command)
            $reply = $reader.ReadLine()
            if (-not $reply -or ($reply -ne 'ok' -and -not $reply.StartsWith('ok '))) {
                throw "$Command -> $reply"
            }
        }

        $process.Refresh()
        while ($process.MainWindowHandle -eq 0) { Start-Sleep -Milliseconds 200; $process.Refresh() }
        [AlptraCapture]::ShowWindow($process.MainWindowHandle, 9) | Out-Null

        Send 'ready'
        # Ambient light would tint the other screens.
        Send 'ambient off'
        Send "play $PreviewChannel"
        # Let the guide catch up with playback.
        Start-Sleep -Seconds 3

        foreach ($name in $names) {
            try {
                foreach ($step in $screens[$name].Steps) { Send $step }
                Start-Sleep -Milliseconds $screens[$name].Settle
                $frame = Get-WindowFrame $process.MainWindowHandle
                $frame.Save((Join-Path $folder "$name.png"), [System.Drawing.Imaging.ImageFormat]::Png)
                $frame.Dispose()
                Write-Output "$language/$name.png"
                if ($name -eq 'ambient') { Send 'ambient off' }

                if ($Tour -and $tourSlides.ContainsKey($name)) {
                    foreach ($slide in $tourSlides[$name]) {
                        $out = Join-Path $tourFolder "$slide-$language.webp"
                        & $ffmpeg -y -loglevel error -i (Join-Path $folder "$name.png") -vf "scale=${TourWidth}:-2:flags=lanczos" -c:v libwebp -quality $TourQuality -compression_level 6 $out
                        if ($LASTEXITCODE -eq 0) { Write-Output "  tour/$slide-$language.webp" }
                        else { Write-Warning "  tour/${slide}: ffmpeg would not write it" }
                    }
                }
            }
            catch {
                $failures++
                Write-Warning "$language/${name}: $($_.Exception.Message)"
            }
        }

        Send 'quit'
    }
    catch {
        $failures++
        Write-Warning "${language}: $($_.Exception.Message)"
    }
    finally {
        if ($pipe) { $pipe.Dispose() }
        if (-not $process.WaitForExit(15000)) { Stop-Process -Id $process.Id -Force }
        Start-Sleep -Seconds 2
        # Kill any receiver daemon left behind so it releases the device.
        Get-CimInstance Win32_Process -Filter "Name='usb-dvbs2-daemon.exe'" |
            Where-Object { $_.ParentProcessId -eq $process.Id } |
            ForEach-Object { Stop-Process -Id $_.ProcessId -Force -ErrorAction SilentlyContinue }
    }

    Write-Output "$language done in $([Math]::Round($clock.Elapsed.TotalSeconds)) s"
}
}
finally {
    if ($vodServer -and -not $vodServer.HasExited) { Stop-Process -Id $vodServer.Id -Force -ErrorAction SilentlyContinue }
}

if ($failures -gt 0) {
    Write-Warning "$failures capture(s) failed."
    exit 1
}
