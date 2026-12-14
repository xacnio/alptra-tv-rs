<p align="center">
  <img src="assets/alptra-logo.png" alt="Alptra TV" width="96">
</p>

<h1 align="center">Alptra TV</h1>

<p align="center">
  Satellite and IPTV player for Windows, Linux and macOS.<br>
  <a href="https://alptra.xacnio.dev">Website</a> ·
  <a href="https://github.com/xacnio/alptra-tv-rs/releases/latest">Download</a> ·
  <a href="https://apps.microsoft.com/detail/9NX6G6PXDHKC">Microsoft Store</a> ·
  <a href="#building">Building</a>
</p>

<p align="center">
  <img src="docs/screenshots/watching.webp" width="49%" alt="Watching a channel">
  <img src="docs/screenshots/guide.webp" width="49%" alt="Programme guide">
</p>

<details>
<summary>More screenshots</summary>
<p align="center">
  <img src="docs/screenshots/films.webp" width="49%" alt="Films and series">
  <img src="docs/screenshots/channel-manager.webp" width="49%" alt="Channel manager">
  <img src="docs/screenshots/radio.webp" width="49%" alt="Radio">
  <img src="docs/screenshots/recordings.webp" width="49%" alt="Recordings">
</p>
</details>

<p align="center">
  <a href="https://github.com/xacnio/alptra-tv-rs/releases/latest"><img src="docs/screenshots/badge-github.png" height="60" alt="Get it on GitHub"></a>
  <a href="https://apps.microsoft.com/detail/9NX6G6PXDHKC"><img src="docs/screenshots/badge-store-en-us.svg" height="60" alt="Get it from Microsoft"></a>
</p>

## Features

| Feature | Windows | Linux | macOS |
|---|:---:|:---:|:---:|
| Satellite TV from a USB receiver (DVB-S/S2, channel scan, blind scan) | ✅ | ✅ | ✅ |
| SAT>IP receivers | ✅ | ✅ | ✅ |
| Sharing your USB receiver on your home network or over the internet | ✅ | ✅ | ✅ |
| M3U and Xtream Codes playlists, in one list with satellite channels | ✅ | ✅ | ✅ |
| Programme guide (broadcast and XMLTV) and teletext | ✅ | ✅ | ✅ |
| Several channels at once | ✅ | ✅ | ✅ |
| Recording, scheduled recording, pausing and rewinding live TV | ✅ | ✅ | ✅ |
| Film and series library, radio, channel manager | ✅ | ✅ | ✅ |
| YouTube, Twitch and Kick channels | ✅ | ✅ | ✅ |
| YouTube's "not a robot" check inside the app | ✅ | ✅ ¹ | ✅ |
| Text subtitles in your own design | ✅ | ✅ | ✅ |
| Picture subtitles in your own design | ✅ | ❌ ² | ❌ ² |
| Remote controls (USB IR receivers) | ✅ | ✅ | ❌ |
| Hardware video decoding | ✅ | ✅ | ✅ |
| Picture in picture, window without a frame | ✅ | ⚠️ ³ | ⚠️ ³ |
| Sync through Google Drive | ✅ | ✅ | ✅ |
| Icon in the notification area / menu bar, starting with the system | ✅ | ✅ | ✅ |
| Installing an update in one click | ✅ | ✅ | ✅ |

✅ available · ⚠️ limited · ❌ not available

1. Needs WebKitGTK 4.1 (`libwebkit2gtk-4.1`).
2. Subtitles broadcast as pictures can't be turned into text there, so they keep their own look.
3. Only the picture is shown; the window isn't made small, kept on top or kept in the picture's shape.

The app is in English, Turkish and German.

## Download

Get the files from the [latest release](https://github.com/xacnio/alptra-tv-rs/releases/latest):

| File | For |
|---|---|
| `AlptraTV_<version>_x64_setup.exe` | Windows 10 (2004) or later, most PCs (Intel, AMD). **Not sure? Take this one.** |
| `AlptraTV_<version>_arm64_setup.exe` | Windows on ARM (Snapdragon) |
| `AlptraTV_<version>_x86_64.AppImage` | 64-bit Linux |
| `AlptraTV_<version>_universal.dmg` | macOS 13 or later, Apple silicon and Intel |

**Windows:** the installer doesn't need administrator rights. The files aren't code-signed, so SmartScreen
may block the first start: click **More info**, then **Run anyway**.

**Linux:** make the file executable (`chmod +x AlptraTV_*.AppImage`) and run it. The first time a USB
receiver is plugged in, the app offers to install a device rule; this asks for your password once.

**macOS:** open the DMG and drag Alptra TV into Applications. The first start needs right click → **Open**
(on macOS 15: System Settings → Privacy & Security → **Open Anyway**).

Every release lists SHA-256 checksums and VirusTotal scans. The app checks for updates by itself
(Settings → Updates) and installs them in one click.

## Supported receivers

Satellite TV needs a USB receiver supported by
[usb-dvbs2-driver](https://github.com/xacnio/usb-dvbs2-driver) (included here as the `driver` submodule).
Internet channels work without one.

## Building

Clone with the submodule:

```sh
git clone --recursive https://github.com/xacnio/alptra-tv-rs.git
```

Requirements:

- Rust (stable)
- FFmpeg 8 shared libraries and headers (`FFMPEG_DIR` on Windows)
- LLVM/clang for bindgen (`LIBCLANG_PATH` if not on `PATH`)
- CMake and libusb for the receiver daemon

Local settings can go in `.cargo/config.toml` (ignored by git):

```toml
[env]
FFMPEG_DIR = "C:/path/to/ffmpeg"
LIBCLANG_PATH = "C:/Program Files/LLVM/bin"
```

Run in development:

```sh
cargo run
cargo test --workspace
```

Release packages are built by scripts that fetch and verify their own dependencies:

| Script | Output |
| --- | --- |
| `scripts/build-portable.ps1 -Arch x64\|arm64` | Windows portable zip (needs [llvm-mingw](https://github.com/mstorsjo/llvm-mingw)) |
| `scripts/build-installer.ps1 -Arch x64\|arm64` | Windows installer (needs Inno Setup 6) |
| `scripts/build-linux.sh` | Linux AppImage |
| `scripts/build-macos.sh` | macOS universal dmg |

Output goes to `artifacts/`. [`.github/workflows/release.yml`](.github/workflows/release.yml) shows the full CI setup.

### Google Drive sync

Sync needs a Google OAuth client of type *Desktop app*. Provide it at build time:

```sh
ALPTRA_GOOGLE_CLIENT_ID=... ALPTRA_GOOGLE_CLIENT_SECRET=... cargo build
```

Without them the app builds and runs normally, with sync turned off.

## Project layout

| Path | Contents |
| --- | --- |
| `src/` | The app: window, UI, settings |
| `crates/alptra-engine` | Channels, IPTV, guide, recording, sharing, sync |
| `crates/alptra-player` | FFmpeg-based player |
| `crates/alptra-frames` | CPU frames from decoder to renderer |
| `crates/alptra-web` | Browser window helper (Linux, macOS) |
| `driver/` | USB receiver driver and daemon (submodule) |
| `vendor/` | Patched third-party crates |
| `packaging/`, `scripts/` | Installers and build scripts |

## Credits

Alptra TV is built on these projects:

| Project | Used for | License |
| --- | --- | --- |
| [GPUI](https://github.com/zed-industries/zed) | UI framework | Apache-2.0 |
| [FFmpeg](https://ffmpeg.org) ([builds](https://github.com/BtbN/FFmpeg-Builds)) | Demuxing and decoding | LGPL |
| [yt-dlp](https://github.com/yt-dlp/yt-dlp) | YouTube streams | Unlicense |
| [bgutil-ytdlp-pot-provider](https://github.com/Brainicism/bgutil-ytdlp-pot-provider) | YouTube PO tokens | GPL-3.0 |
| [usb-dvbs2-driver](https://github.com/xacnio/usb-dvbs2-driver) | USB receiver driver and daemon | GPL-2.0 |
| [libusb](https://github.com/libusb/libusb) | USB access | LGPL-2.1 |
| [libwdi](https://github.com/pbatard/libwdi) | Windows driver install | LGPL-3.0 |
| [libdvbcsa](https://code.videolan.org/videolan/libdvbcsa) | Descrambling | GPL-2.0 |
| [SQLite](https://sqlite.org) | Databases | Public domain |
| [Lucide](https://github.com/lucide-icons/lucide) | Icons | ISC |
| [Manrope](https://github.com/sharanda/manrope) | Font | OFL-1.1 |
| [tv-logos](https://github.com/tv-logo/tv-logos) | Channel logos | CC BY-SA / CC BY-NC-SA |
| [iptv-org](https://github.com/iptv-org/api) | Channel database | Unlicense |

Data services: [TMDB](https://www.themoviedb.org) and [OMDb](https://www.omdbapi.com) for film details,
[SponsorBlock](https://sponsor.ajay.app) for skipping sponsored segments.
This product uses the TMDB API but is not endorsed or certified by TMDB.

Channel logos are trademarks of their owners and are shown only to identify channels.
Alptra TV is not affiliated with any broadcaster or platform it can play.

## Contributing

Issues and pull requests are welcome. Please run `cargo test --workspace` before opening a pull request.

Questions or ideas: [open an issue](https://github.com/xacnio/alptra-tv-rs/issues) or write to
[alptra@xacnio.dev](mailto:alptra@xacnio.dev). Support the project: [Buy Me a Coffee](https://buymeacoffee.com/xacnio)

## License

Alptra TV is licensed under the [GNU General Public License v3.0](LICENSE).

The receiver driver is GPL-2.0, FFmpeg is LGPL, and vendored crates keep their own licenses
(see [`third_party/licenses`](third_party/licenses) and each folder in [`vendor/`](vendor)).
