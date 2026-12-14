<p align="center">
  <img src="assets/alptra-logo.png" alt="Alptra TV" width="96">
</p>

<h1 align="center">Alptra TV</h1>

<p align="center">
  A desktop TV app for satellite and internet channels: Windows, Linux and macOS.
</p>

<p align="center">
  <a href="https://github.com/xacnio/alptra-tv-desktop/releases/latest">Download</a> ·
  <a href="#building">Building</a> ·
  <a href="#license">License</a>
</p>

![Live TV](docs/screenshots/live-tv.png)

## Features

- **Satellite TV** on a USB DVB-S/S2 receiver: channel scan, TKGS, CAM/CAMD, teletext, DVB subtitles, signal meter.
- **Internet TV**: M3U and Xtream Codes lists, XMLTV guide, catch-up, timeshift.
- **YouTube, Twitch and Kick** channels as live channels, with quality selection.
- **Films and series** from Xtream sources, with TMDB/OMDb details.
- **Programme guide**, quick search and favourites across every source.
- **Recording**, scheduled from the guide or started by hand.
- **Multi-view** and picture-in-picture.
- **Sharing**: watch another computer's receiver over the local network.
- **Sync** of favourites, lists and settings through Google Drive (app data folder only).
- **Remote control** and keyboard navigation for living-room use.
- English, Turkish and German.

![Guide](docs/screenshots/guide.png)

## Download

Releases are published at [alptra-tv-desktop](https://github.com/xacnio/alptra-tv-desktop/releases/latest):

| System | Package |
| --- | --- |
| Windows 10/11 (x64, arm64) | Installer or portable zip |
| Linux (x86_64) | AppImage |
| macOS 13+ (Apple silicon, Intel) | Universal dmg |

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

## License

Alptra TV is licensed under the [GNU General Public License v3.0](LICENSE).

The receiver driver is GPL-2.0, FFmpeg is LGPL, and vendored crates keep their own licenses
(see [`third_party/licenses`](third_party/licenses) and each folder in [`vendor/`](vendor)).
