#!/bin/bash
set -euo pipefail
root="$(cd "$(dirname "$0")/.." && pwd)"
cd "$root"
version="$(tr -d '\r' < Cargo.toml | sed -nE 's/^version = "([^"]+)"$/\1/p')"
IFS=. read -r major minor patch <<< "$version"
build=$((major * 10000 + minor * 100 + patch))
arch="$(uname -m)"
app="$root/dist/Map AI.app"
mkdir -p "$app/Contents/MacOS" "$app/Contents/Resources"
cargo build --release --locked
install -m 755 "${CARGO_TARGET_DIR:-target}/release/mach" "$app/Contents/MacOS/mach"
scratch="$(mktemp -d "${TMPDIR:-/tmp}/mach-package.XXXXXX")"
trap 'test -z "$scratch" || rm -r "$scratch"' EXIT
iconset="$scratch/MapAI.iconset"
mkdir -p "$iconset"
swift scripts/icon.swift "$iconset"
app_icon="MapAI-$build.icns"
for old_icon in "$app"/Contents/Resources/MapAI*.icns; do
    if [[ -f "$old_icon" ]]; then rm -- "$old_icon"; fi
done
iconutil -c icns "$iconset" -o "$app/Contents/Resources/$app_icon"
cat > "$app/Contents/Info.plist" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict>
<key>CFBundleIdentifier</key><string>local.mach.desktop</string>
<key>CFBundleName</key><string>Map AI</string>
<key>CFBundleDisplayName</key><string>Map AI</string>
<key>CFBundlePackageType</key><string>APPL</string>
<key>CFBundleExecutable</key><string>mach</string>
<key>CFBundleIconFile</key><string>$app_icon</string>
<key>CFBundleVersion</key><string>$build</string>
<key>CFBundleShortVersionString</key><string>$version</string>
<key>LSMinimumSystemVersion</key><string>12.0</string>
<key>NSMicrophoneUsageDescription</key><string>Map AI dùng micrô khi bạn yêu cầu ghi âm hoặc quay màn hình có tiếng.</string>
<key>NSHighResolutionCapable</key><true/>
</dict></plist>
PLIST
codesign --force --sign "${MAPAI_SIGN_IDENTITY:--}" "$app"
codesign --verify --deep --strict "$app"
touch "$app"
background="$scratch/background.png"
swift scripts/dmg-background.swift "$background"
dmg="$root/dist/MapAI-$version-$arch.dmg"
built_dmg="$scratch/${dmg##*/}"
"${DMGBUILD_BIN:-dmgbuild}" -s scripts/dmg-layout.py \
    -D "app=$app" -D "background=$background" -D "icon=$app/Contents/Resources/$app_icon" "Map AI" "$built_dmg"
hdiutil verify "$built_dmg"
swift scripts/finder-icon.swift "$app/Contents/Resources/$app_icon" "$built_dmg"
mv -f "$built_dmg" "$dmg"
# Publish only a verified build to the personal update feed.
feed="${MACH_DATA_DIR:-$HOME/Library/Application Support/Mach}/updates"
mkdir -p -m 700 "$feed"
pending="$(mktemp -d "$feed/.publishing.XXXXXX")"
trap 'rm -r "$scratch" "$pending"' EXIT
ditto "$dmg" "$pending/${dmg##*/}"
chmod 600 "$pending/${dmg##*/}"
mv -f "$pending/${dmg##*/}" "$feed/"
printf '%s\n' "$version" > "$pending/latest-version"
mv -f "$pending/latest-version" "$feed/latest-version"
cp "$iconset/icon_256x256@2x.png" "$root/dist/MapAI-icon.png"
# Prune known generated DMGs only after the latest release has been published.
for directory in "$root/dist" "$feed"; do
    for previous in "$directory"/MapAI-*.dmg "$directory"/Mach-*.dmg; do
        [[ -f "$previous" ]] || continue
        [[ "${previous##*/}" =~ ^(MapAI|Mach)-[0-9]+\.[0-9]+\.[0-9]+-(arm64|x86_64)\.dmg$ ]] || continue
        [[ "${previous##*/}" == "${dmg##*/}" ]] || rm -- "$previous"
    done
done
printf '%s\n' "$dmg"
