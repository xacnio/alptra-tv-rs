#!/usr/bin/env bash
# Builds AlptraTV_<version>_universal.dmg (macOS 13+): app, FFmpeg, receiver daemon + firmware, yt-dlp, licences.
# Needs: Xcode CLT, Rust with aarch64-apple-darwin and x86_64-apple-darwin, cmake, pkg-config, nasm (x86_64 FFmpeg).
set -euo pipefail

root="$(cd "$(dirname "$0")/.." && pwd)"
cache="${CACHE:-$HOME/Library/Caches/alptra-build}"
output="${OUTPUT:-$root/artifacts}"
target="${CARGO_TARGET_DIR:-$root/target}"
archs="${ARCHS:-arm64 x86_64}"
min_macos='13.0'
ffmpeg_version='8.0'
libusb_version='1.0.29'
yt_dlp_version='2026.08.19'
bundle_id='dev.xacnio.alptratv'

export MACOSX_DEPLOYMENT_TARGET="$min_macos"
mkdir -p "$cache" "$output"
[ -f "$root/driver/CMakeLists.txt" ] || { echo 'driver/ is empty: run git submodule update --init' >&2; exit 1; }
jobs="$(sysctl -n hw.ncpu)"
arch_flags=""
for arch in $archs; do arch_flags="$arch_flags -arch $arch"; done
key="$(echo "$archs" | tr ' ' '-')"

rust_target() {
    case "$1" in
        arm64) echo aarch64-apple-darwin ;;
        x86_64) echo x86_64-apple-darwin ;;
    esac
}

# libusb (universal)
libusb="$cache/libusb-$libusb_version-$key"
if [ ! -f "$libusb/lib/libusb-1.0.0.dylib" ]; then
    work="$cache/libusb-$libusb_version-src"
    rm -rf "$work" && mkdir -p "$work"
    curl -fsSL "https://github.com/libusb/libusb/releases/download/v$libusb_version/libusb-$libusb_version.tar.bz2" \
        | tar -xj -C "$work" --strip-components 1
    (cd "$work" && ./configure --prefix="$libusb" --disable-static \
        CFLAGS="$arch_flags -mmacosx-version-min=$min_macos" LDFLAGS="$arch_flags -mmacosx-version-min=$min_macos" \
        && make -j "$jobs" && make install)
    install_name_tool -id @rpath/libusb-1.0.0.dylib "$libusb/lib/libusb-1.0.0.dylib"
    rm -rf "$work"
fi

# FFmpeg (LGPL), built per architecture and merged with lipo
ffmpeg="$cache/ffmpeg-$ffmpeg_version-$key"
if [ ! -f "$ffmpeg/lib/libavcodec.dylib" ]; then
    src="$cache/ffmpeg-$ffmpeg_version-src"
    if [ ! -f "$src/configure" ]; then
        rm -rf "$src" && mkdir -p "$src"
        curl -fsSL "https://github.com/FFmpeg/FFmpeg/archive/refs/tags/n$ffmpeg_version.tar.gz" | tar -xz -C "$src" --strip-components 1
    fi
    tls='--enable-securetransport'
    "$src/configure" --help | grep -q securetransport || tls=''
    rm -rf "$ffmpeg"
    for arch in $archs; do
        prefix="$cache/ffmpeg-$ffmpeg_version-$arch"
        build="$cache/ffmpeg-build-$arch"
        rm -rf "$build" "$prefix" && mkdir -p "$build"
        ffarch="$arch"; [ "$arch" = arm64 ] && ffarch=aarch64
        (cd "$build" && "$src/configure" --prefix="$prefix" --install-name-dir='@rpath' \
            --enable-shared --disable-static --disable-programs --disable-doc --disable-debug \
            --disable-avdevice --disable-avfilter \
            --disable-autodetect --enable-videotoolbox --enable-audiotoolbox --enable-zlib --enable-bzlib --enable-iconv \
            $tls --enable-cross-compile --target-os=darwin --arch="$ffarch" \
            --cc="clang -arch $arch" --extra-cflags="-mmacosx-version-min=$min_macos" \
            --extra-ldflags="-mmacosx-version-min=$min_macos" --extra-libs=-liconv \
            && make -j "$jobs" && make install)
        rm -rf "$build"
    done
    first="${archs%% *}"
    cp -R "$cache/ffmpeg-$ffmpeg_version-$first" "$ffmpeg"
    for library in "$ffmpeg"/lib/*.dylib; do
        [ -L "$library" ] && continue
        name="$(basename "$library")"
        parts=()
        for arch in $archs; do parts+=("$cache/ffmpeg-$ffmpeg_version-$arch/lib/$name"); done
        lipo -create "${parts[@]}" -output "$library"
    done
    for arch in $archs; do rm -rf "$cache/ffmpeg-$ffmpeg_version-$arch"; done
fi

# yt-dlp, verified against the release checksums
yt_dlp="$cache/yt-dlp-$yt_dlp_version-macos"
if [ ! -x "$yt_dlp/yt-dlp" ]; then
    base="https://github.com/yt-dlp/yt-dlp/releases/download/$yt_dlp_version"
    mkdir -p "$yt_dlp"
    curl -fsSL -o "$yt_dlp/yt-dlp.partial" "$base/yt-dlp_macos"
    expected="$(curl -fsSL "$base/SHA2-256SUMS" | awk '$2 == "yt-dlp_macos" { print $1 }')"
    actual="$(shasum -a 256 "$yt_dlp/yt-dlp.partial" | cut -d' ' -f1)"
    if [ -z "$expected" ] || [ "$expected" != "$actual" ]; then
        rm -f "$yt_dlp/yt-dlp.partial"
        echo "yt-dlp_macos has SHA-256 $actual, not '$expected'" >&2
        exit 1
    fi
    chmod 755 "$yt_dlp/yt-dlp.partial"
    mv "$yt_dlp/yt-dlp.partial" "$yt_dlp/yt-dlp"
fi
printf '%s' "$yt_dlp_version" > "$yt_dlp/alptra-version.txt"

# Daemon and firmware
driver_build="$target/driver-macos-$key"
PKG_CONFIG_PATH="$libusb/lib/pkgconfig" cmake -S "$root/driver" -B "$driver_build" -DCMAKE_BUILD_TYPE=Release \
    -DCMAKE_OSX_ARCHITECTURES="$(echo "$archs" | tr ' ' ';')" -DCMAKE_OSX_DEPLOYMENT_TARGET="$min_macos" \
    -DCMAKE_BUILD_RPATH="@executable_path/../Frameworks;$libusb/lib" \
    -DCMAKE_PREFIX_PATH="$libusb"
cmake --build "$driver_build" --target usb-dvbs2-daemon usb-dvbs2 usb-dvbs2-firmware -j "$jobs"

# App, built per architecture and merged with lipo
export FFMPEG_DIR="$ffmpeg"
export LIBCLANG_PATH="${LIBCLANG_PATH:-$(xcode-select -p)/Toolchains/XcodeDefault.xctoolchain/usr/lib}"
[ -f "$LIBCLANG_PATH/libclang.dylib" ] || export LIBCLANG_PATH="$(xcode-select -p)/usr/lib"
export RUSTFLAGS="${RUSTFLAGS:-} -C link-arg=-Wl,-rpath,@executable_path/../Frameworks"
programs=()
browsers=()
for arch in $archs; do
    triple="$(rust_target "$arch")"
    (cd "$root" && cargo build --release --locked --target "$triple" -p alptra-tv -p alptra-web)
    programs+=("$target/$triple/release/alptra-tv-app")
    browsers+=("$target/$triple/release/alptra-web")
done

# Bundle
version="$(tr -d '\r' < "$root/Cargo.toml" | sed -n 's/^version = "\(.*\)"/\1/p' | head -n1)"
stage="$target/package/macos"
app="$stage/Alptra TV.app"
contents="$app/Contents"
rm -rf "$stage"
mkdir -p "$contents/MacOS" "$contents/Frameworks" "$contents/Resources/firmware" "$contents/Resources/licenses" \
    "$contents/Resources/yt-dlp" "$contents/Resources/Assets"
lipo -create "${programs[@]}" -output "$contents/MacOS/alptra-tv-app"
lipo -create "${browsers[@]}" -output "$contents/MacOS/alptra-web"
cp "$driver_build/usb-dvbs2-daemon" "$contents/MacOS/"
install_name_tool -add_rpath @executable_path/../Frameworks "$contents/MacOS/usb-dvbs2-daemon" 2>/dev/null || true
cp "$driver_build"/firmware/*.fw "$contents/Resources/firmware/"
cp "$yt_dlp/yt-dlp" "$yt_dlp/alptra-version.txt" "$contents/Resources/yt-dlp/"
cp "$root/assets/logos.dat" "$contents/Resources/Assets/"
cp "$libusb/lib/libusb-1.0.0.dylib" "$contents/Frameworks/"
for library in "$ffmpeg"/lib/*.dylib; do
    # Copy the versioned install names (e.g. libavcodec.62.dylib) as real files.
    name="$(basename "$library")"
    if echo "$name" | grep -qE '^lib[a-z]+\.[0-9]+\.dylib$'; then cp -L "$library" "$contents/Frameworks/$name"; fi
done
cp "$root/driver/LICENSE" "$contents/Resources/licenses/usb-dvbs2-daemon-GPL-2.0.txt"
cp "$root"/third_party/licenses/*.txt "$contents/Resources/licenses/"
src_licence="$cache/ffmpeg-$ffmpeg_version-src/COPYING.LGPLv2.1"
[ -f "$src_licence" ] && cp "$src_licence" "$contents/Resources/licenses/FFmpeg-LGPL-2.1.txt"

# Icon, from the largest image in the Windows .ico
iconset="$stage/AppIcon.iconset"
mkdir -p "$iconset"
python3 - "$root/assets/alptra-icon.ico" "$stage/icon.ico-image" <<'PY'
import struct, sys
data = open(sys.argv[1], 'rb').read()
count = struct.unpack('<H', data[4:6])[0]
entries = [struct.unpack('<BBBBHHII', data[6 + i * 16:22 + i * 16]) for i in range(count)]
best = max(entries, key=lambda e: e[0] or 256)
open(sys.argv[2], 'wb').write(data[best[7]:best[7] + best[6]])
PY
sips -s format png "$stage/icon.ico-image" --out "$stage/icon.png" >/dev/null
rm -f "$stage/icon.ico-image"
for side in 16 32 128 256; do
    sips -z "$side" "$side" "$stage/icon.png" --out "$iconset/icon_${side}x${side}.png" >/dev/null
    double=$((side * 2))
    sips -z "$double" "$double" "$stage/icon.png" --out "$iconset/icon_${side}x${side}@2x.png" >/dev/null
done
iconutil -c icns "$iconset" -o "$contents/Resources/AppIcon.icns"
rm -rf "$iconset" "$stage/icon.png"

cat > "$contents/Info.plist" <<EOF
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>CFBundleName</key><string>Alptra TV</string>
  <key>CFBundleDisplayName</key><string>Alptra TV</string>
  <key>CFBundleIdentifier</key><string>$bundle_id</string>
  <key>CFBundleExecutable</key><string>alptra-tv-app</string>
  <key>CFBundleIconFile</key><string>AppIcon</string>
  <key>CFBundlePackageType</key><string>APPL</string>
  <key>CFBundleShortVersionString</key><string>$version</string>
  <key>CFBundleVersion</key><string>$version</string>
  <key>LSMinimumSystemVersion</key><string>$min_macos</string>
  <key>LSApplicationCategoryType</key><string>public.app-category.entertainment</string>
  <key>NSHighResolutionCapable</key><true/>
  <key>NSSupportsAutomaticGraphicsSwitching</key><true/>
</dict>
</plist>
EOF

# Ad-hoc sign every binary and library (no developer identity), then the bundle.
for code in "$contents"/Frameworks/*.dylib "$contents/MacOS/usb-dvbs2-daemon" "$contents/MacOS/alptra-web" "$contents/MacOS/alptra-tv-app"; do
    codesign --force --sign - --timestamp=none "$code"
done
codesign --force --sign - --timestamp=none "$app"

# Check that all non-system dependencies are inside the bundle.
for code in "$contents/MacOS/alptra-tv-app" "$contents/MacOS/usb-dvbs2-daemon" "$contents/MacOS/alptra-web"; do
    if otool -L "$code" | grep -E '^[[:space:]]' | awk '{print $1}' | grep -v -E '^(/usr/lib/|/System/|@rpath/)'; then
        echo "$code needs a library from outside the bundle" >&2
        exit 1
    fi
done

file="$output/AlptraTV_${version}_universal.dmg"
[ "$key" = "arm64-x86_64" ] || file="$output/AlptraTV_${version}_${key}.dmg"
rm -f "$file"
ln -s /Applications "$stage/Applications"
hdiutil create -volname "Alptra TV" -srcfolder "$stage" -fs HFS+ -format UDZO -ov "$file" >/dev/null
echo "$file"

# Standalone receiver tools archive: CLI, daemon, firmware and libusb.
tools="$target/package/usb-dvbs2-macos"
rm -rf "$tools" && mkdir -p "$tools/firmware"
cp "$driver_build/usb-dvbs2" "$driver_build/usb-dvbs2-daemon" "$tools/"
cp "$driver_build"/firmware/*.fw "$tools/firmware/"
cp "$libusb/lib/libusb-1.0.0.dylib" "$tools/"
cp "$root/driver/LICENSE" "$tools/LICENSE-GPL-2.0.txt"
for program in "$tools/usb-dvbs2" "$tools/usb-dvbs2-daemon"; do
    install_name_tool -add_rpath @executable_path "$program"
done
for code in "$tools/libusb-1.0.0.dylib" "$tools/usb-dvbs2" "$tools/usb-dvbs2-daemon"; do
    codesign --force --sign - --timestamp=none "$code"
done
tools_file="$output/usb-dvbs2-macos-${key}.tar.gz"
tar -czf "$tools_file" -C "$target/package" usb-dvbs2-macos
echo "$tools_file"
