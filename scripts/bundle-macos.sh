#!/usr/bin/env bash
# Build a release binary and wrap it in a minimal macOS app bundle: target/Tempo.app
set -euo pipefail
cd "$(dirname "$0")/.."
cargo build --release
APP=target/Tempo.app
rm -rf "$APP"
mkdir -p "$APP/Contents/MacOS" "$APP/Contents/Resources"
cp target/release/tempo "$APP/Contents/MacOS/tempo"
VERSION=$(grep -m1 '^version' Cargo.toml | cut -d '"' -f2)
cat > "$APP/Contents/Info.plist" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>CFBundleName</key><string>Tempo</string>
  <key>CFBundleDisplayName</key><string>Tempo</string>
  <key>CFBundleIdentifier</key><string>app.tempo.Tempo</string>
  <key>CFBundleVersion</key><string>${VERSION}</string>
  <key>CFBundleShortVersionString</key><string>${VERSION}</string>
  <key>CFBundleExecutable</key><string>tempo</string>
  <key>CFBundlePackageType</key><string>APPL</string>
  <key>LSMinimumSystemVersion</key><string>11.0</string>
  <key>NSHighResolutionCapable</key><true/>
  <key>LSApplicationCategoryType</key><string>public.app-category.productivity</string>
</dict>
</plist>
PLIST
echo "Built $APP  (drag it to /Applications to install)"
