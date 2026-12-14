#!/usr/bin/env bash
# Builds the x86_64 AppImage: app, FFmpeg, receiver daemon + firmware, udev rule, yt-dlp and licences.
# Needs: cargo, cmake, clang, pkg-config, and dev packages for FFmpeg, libusb, xkbcommon, wayland, x11,
# vulkan, fontconfig, alsa, dbus, GTK 3 and WebKitGTK 4.1.
# alptra-web uses the system WebKitGTK, which is not bundled.
set -euo pipefail

root="$(cd "$(dirname "$0")/.." && pwd)"
cache="${CACHE:-${XDG_CACHE_HOME:-$HOME/.cache}/alptra-build}"
output="${OUTPUT:-$root/artifacts}"
target="${CARGO_TARGET_DIR:-$root/target}"
yt_dlp_version='2026.08.19'
linuxdeploy_url='https://github.com/linuxdeploy/linuxdeploy/releases/download/continuous/linuxdeploy-x86_64.AppImage'
appimagetool_url='https://github.com/AppImage/appimagetool/releases/download/continuous/appimagetool-x86_64.AppImage'

mkdir -p "$cache" "$output"
[ -f "$root/driver/CMakeLists.txt" ] || { echo 'driver/ is empty: run git submodule update --init' >&2; exit 1; }

# yt-dlp, verified against the release checksums
yt_dlp="$cache/yt-dlp-$yt_dlp_version-linux"
if [ ! -x "$yt_dlp/yt-dlp" ]; then
    base="https://github.com/yt-dlp/yt-dlp/releases/download/$yt_dlp_version"
    mkdir -p "$yt_dlp"
    curl -fsSL -o "$yt_dlp/yt-dlp.partial" "$base/yt_dlp_linux" 2>/dev/null \
        || curl -fsSL -o "$yt_dlp/yt-dlp.partial" "$base/yt-dlp_linux"
    expected="$(curl -fsSL "$base/SHA2-256SUMS" | awk '$2 == "yt-dlp_linux" { print $1 }')"
    actual="$(sha256sum "$yt_dlp/yt-dlp.partial" | cut -d' ' -f1)"
    if [ -z "$expected" ] || [ "$expected" != "$actual" ]; then
        rm -f "$yt_dlp/yt-dlp.partial"
        echo "yt-dlp_linux has SHA-256 $actual, not '$expected'" >&2
        exit 1
    fi
    chmod 755 "$yt_dlp/yt-dlp.partial"
    mv "$yt_dlp/yt-dlp.partial" "$yt_dlp/yt-dlp"
fi
printf '%s' "$yt_dlp_version" > "$yt_dlp/alptra-version.txt"

# Packaging tools
for tool in linuxdeploy appimagetool; do
    if [ ! -x "$cache/$tool" ]; then
        url_var="${tool}_url"
        curl -fsSL -o "$cache/$tool" "${!url_var}"
        chmod 755 "$cache/$tool"
    fi
done
# Run without FUSE (containers).
export APPIMAGE_EXTRACT_AND_RUN=1

# Daemon and firmware
driver_build="$target/driver-linux"
if [ ! -f "$driver_build/CMakeCache.txt" ]; then
    cmake -S "$root/driver" -B "$driver_build" -DCMAKE_BUILD_TYPE=Release -DCMAKE_EXE_LINKER_FLAGS_RELEASE=-s
fi
cmake --build "$driver_build" --target usb-dvbs2-daemon usb-dvbs2-firmware -j "$(nproc)"

# App
(cd "$root" && cargo build --release --locked -p alptra-tv -p alptra-web)

# Package
version="$(tr -d '\r' < "$root/Cargo.toml" | sed -n 's/^version = "\(.*\)"/\1/p' | head -n1)"
appdir="$target/package/AlptraTV.AppDir"
bin="$appdir/usr/bin"
rm -rf "$appdir"
mkdir -p "$bin/firmware" "$bin/licenses" "$bin/yt-dlp" "$bin/Assets"
install -m 755 "$target/release/alptra-tv-app" "$bin/"
install -m 755 "$driver_build/usb-dvbs2-daemon" "$bin/"
cp "$driver_build"/firmware/*.fw "$bin/firmware/"
cp "$root/driver/packaging/linux/60-usb-dvbs2.rules" "$bin/"
cp "$root/assets/logos.dat" "$bin/Assets/"
cp "$yt_dlp/yt-dlp" "$yt_dlp/alptra-version.txt" "$bin/yt-dlp/"
cp "$root/driver/LICENSE" "$bin/licenses/usb-dvbs2-daemon-GPL-2.0.txt"
cp "$root"/third_party/licenses/*.txt "$bin/licenses/"
for licence in /usr/share/doc/libavcodec*/copyright; do
    [ -f "$licence" ] && cp "$licence" "$bin/licenses/FFmpeg-copyright.txt" && break
done

cat > "$appdir/alptra-tv.desktop" <<EOF
[Desktop Entry]
Type=Application
Name=Alptra TV
Comment=Satellite TV, IPTV and YouTube
Exec=alptra-tv-app
Icon=alptra-tv
Categories=AudioVideo;Video;TV;Player;
StartupWMClass=alptra-tv-app
Terminal=false
EOF
cp "$root/assets/alptra-logo.png" "$cache/alptra-tv.png"

# Bundle shared libraries for both binaries (system graphics and C libraries excluded).
"$cache/linuxdeploy" --appdir "$appdir" \
    --executable "$bin/alptra-tv-app" \
    --executable "$bin/usb-dvbs2-daemon" \
    --desktop-file "$appdir/alptra-tv.desktop" \
    --icon-file "$cache/alptra-tv.png"

# Added after linuxdeploy so alptra-web uses the system GTK and WebKitGTK.
install -m 755 "$target/release/alptra-web" "$bin/"

file="$output/AlptraTV_${version}_x86_64.AppImage"
rm -f "$file"
ARCH=x86_64 "$cache/appimagetool" --no-appstream "$appdir" "$file"
echo "$file"
