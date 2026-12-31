#!/bin/bash
# Build Rustream.app as a universal binary (Intel + Apple Silicon).
# Needs Xcode Command Line Tools: xcode-select --install
set -euo pipefail
cd "$(dirname "$0")"

APP="build/Rustream.app"
rm -rf build
mkdir -p "$APP/Contents/MacOS" "$APP/Contents/Resources"

echo "Compiling arm64 (Apple Silicon)..."
swiftc -O -target arm64-apple-macosx13.0 Sources/main.swift -o build/Rustream-arm64
echo "Compiling x86_64 (Intel)..."
swiftc -O -target x86_64-apple-macosx13.0 Sources/main.swift -o build/Rustream-x86_64

echo "Merging into universal binary..."
lipo -create build/Rustream-arm64 build/Rustream-x86_64 -output "$APP/Contents/MacOS/Rustream"
cp Info.plist "$APP/Contents/Info.plist"

# Icon is stored base64-encoded so the repo stays text-only
if [ ! -f icon.png ] && [ -f icon.png.b64 ]; then
  base64 -D -i icon.png.b64 -o icon.png
fi

# App icon from icon.png (best effort)
if [ -f icon.png ]; then
  ICONSET="build/AppIcon.iconset"
  mkdir -p "$ICONSET"
  for size in 16 32 64 128 256 512; do
    sips -z $size $size icon.png --out "$ICONSET/icon_${size}x${size}.png" >/dev/null
    double=$((size * 2))
    sips -z $double $double icon.png --out "$ICONSET/icon_${size}x${size}@2x.png" >/dev/null
  done
  iconutil -c icns "$ICONSET" -o "$APP/Contents/Resources/AppIcon.icns" || true
fi

# Ad-hoc signature so it runs locally / on a friend's Mac
codesign --force --deep --sign - "$APP"

echo "Zipping..."
ditto -c -k --keepParent "$APP" build/Rustream-macOS.zip
echo "Done: $APP (universal) + build/Rustream-macOS.zip"
lipo -info "$APP/Contents/MacOS/Rustream"
