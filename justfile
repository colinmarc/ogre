app := "target/release/Ogre.app"
version := `grep '^version' Cargo.toml | head -1 | cut -d'"' -f2`

# List the recipes.
default:
    @just --list

# Build a release Ogre.app in target/release.
bundle:
    #!/bin/sh
    set -eu
    cargo build --release
    rm -rf "{{app}}"
    mkdir -p "{{app}}/Contents/MacOS" "{{app}}/Contents/Resources"
    cp target/release/ogre "{{app}}/Contents/MacOS/ogre"
    cp assets/ogre.icns "{{app}}/Contents/Resources/ogre.icns"
    cat > "{{app}}/Contents/Info.plist" <<PLIST
    <?xml version="1.0" encoding="UTF-8"?>
    <!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
    <plist version="1.0">
    <dict>
      <key>CFBundleName</key><string>Ogre</string>
      <key>CFBundleDisplayName</key><string>Ogre</string>
      <key>CFBundleIdentifier</key><string>dev.colinmarc.ogre</string>
      <key>CFBundleVersion</key><string>{{version}}</string>
      <key>CFBundleShortVersionString</key><string>{{version}}</string>
      <key>CFBundlePackageType</key><string>APPL</string>
      <key>CFBundleExecutable</key><string>ogre</string>
      <key>CFBundleIconFile</key><string>ogre</string>
      <key>CFBundleURLTypes</key>
      <array>
        <dict>
          <key>CFBundleURLName</key><string>dev.colinmarc.ogre</string>
          <key>CFBundleTypeRole</key><string>Viewer</string>
          <key>CFBundleURLSchemes</key><array><string>ogre</string></array>
        </dict>
      </array>
      <key>NSHighResolutionCapable</key><true/>
      <key>LSMinimumSystemVersion</key><string>13.0</string>
    </dict>
    </plist>
    PLIST
    echo "{{app}}"

# Build the bundle and copy it into a folder, /Applications by default.
install dir="/Applications": bundle
    rm -rf "{{dir}}/Ogre.app"
    cp -R "{{app}}" "{{dir}}/Ogre.app"
