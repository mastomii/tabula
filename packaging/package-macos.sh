#!/usr/bin/env bash
# Builds the macOS downloads into dist/, on a Mac (Apple silicon or Intel):
#   tabula-<version>-macos-universal.dmg   Tabula.app for both Apple silicon and Intel
#   tabula-<version>-macos-universal.zip   the same app, zipped
# The app is signed ad hoc, not with a Developer ID, so on first launch macOS asks the user
# to open it from the context menu (or System Settings > Privacy & Security > Open Anyway).
# Usage: packaging/package-macos.sh
set -euo pipefail
cd "$(dirname "$0")/.."

version=$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -n 1)
export MACOSX_DEPLOYMENT_TARGET=11.0
rustup target add aarch64-apple-darwin x86_64-apple-darwin
cargo build --release --locked --target aarch64-apple-darwin
cargo build --release --locked --target x86_64-apple-darwin

dist=dist
app="$dist/Tabula.app"
mkdir -p "$dist"
rm -rf "$app" "$dist"/tabula-*-macos-*
mkdir -p "$app/Contents/MacOS" "$app/Contents/Resources"
lipo -create -output "$app/Contents/MacOS/tabula" \
  target/aarch64-apple-darwin/release/tabula \
  target/x86_64-apple-darwin/release/tabula
lipo -info "$app/Contents/MacOS/tabula"
sed "s/@VERSION@/$version/g" packaging/macos/Info.plist > "$app/Contents/Info.plist"

# App icon, made from assets/icon.png (256 px) at the sizes Finder and the Dock ask for.
work=$(mktemp -d)
iconset="$work/tabula.iconset"
mkdir -p "$iconset"
for size in 16 32 128 256; do
  sips -z "$size" "$size" assets/icon.png --out "$iconset/icon_${size}x${size}.png" >/dev/null
done
sips -z 32 32 assets/icon.png --out "$iconset/icon_16x16@2x.png" >/dev/null
sips -z 64 64 assets/icon.png --out "$iconset/icon_32x32@2x.png" >/dev/null
sips -z 256 256 assets/icon.png --out "$iconset/icon_128x128@2x.png" >/dev/null
iconutil -c icns "$iconset" -o "$app/Contents/Resources/tabula.icns"
rm -rf "$work"

cp LICENSE "$app/Contents/Resources/LICENSE.txt"
cp assets/fonts/LICENSES.txt "$app/Contents/Resources/FONT-LICENSES.txt"
codesign --force --sign - "$app"
codesign --verify --verbose "$app"

# Disk image: the app and a link to /Applications to drag it onto.
stage=$(mktemp -d)
cp -R "$app" "$stage/"
ln -s /Applications "$stage/Applications"
hdiutil create -volname "Tabula $version" -srcfolder "$stage" -ov -format UDZO "$dist/tabula-$version-macos-universal.dmg"
rm -rf "$stage"
(cd "$dist" && ditto -c -k --keepParent Tabula.app "tabula-$version-macos-universal.zip")
ls -l "$dist"
