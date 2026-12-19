#!/bin/sh
set -eu
cd "$(dirname "$0")/.."
cargo build --release
app=target/release/Ogre.app
rm -rf "$app"
mkdir -p "$app/Contents/MacOS" "$app/Contents/Resources"
cp target/release/ogre "$app/Contents/MacOS/ogre"
cp assets/ogre.icns "$app/Contents/Resources/ogre.icns"
cat > "$app/Contents/Info.plist" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>CFBundleName</key><string>Ogre</string>
  <key>CFBundleDisplayName</key><string>Ogre</string>
  <key>CFBundleIdentifier</key><string>dev.colinmarc.ogre</string>
  <key>CFBundleVersion</key><string>$(grep '^version' Cargo.toml | head -1 | cut -d'"' -f2)</string>
  <key>CFBundleShortVersionString</key><string>$(grep '^version' Cargo.toml | head -1 | cut -d'"' -f2)</string>
  <key>CFBundlePackageType</key><string>APPL</string>
  <key>CFBundleExecutable</key><string>ogre</string>
  <key>CFBundleIconFile</key><string>ogre</string>
  <key>NSHighResolutionCapable</key><true/>
  <key>LSMinimumSystemVersion</key><string>13.0</string>
</dict>
</plist>
PLIST
echo "$app"
