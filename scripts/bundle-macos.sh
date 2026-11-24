#!/usr/bin/env bash
# Build a release binary and wrap it in a minimal macOS app bundle: target/Magnetite.app
set -euo pipefail
cd "$(dirname "$0")/.."
cargo build --release --locked
APP=target/Magnetite.app
mkdir -p "$APP/Contents/MacOS" "$APP/Contents/Resources"
# Replace the executable by rename so rebuilding an open app leaves the
# running process's code pages intact.
STAGED=$(mktemp "$APP/Contents/MacOS/.magnetite.XXXXXX")
trap 'rm -f "$STAGED"' EXIT
install -m 755 target/release/magnetite "$STAGED"
mv -f "$STAGED" "$APP/Contents/MacOS/magnetite"
VERSION=$(grep -m1 '^version' Cargo.toml | cut -d '"' -f2)
cat > "$APP/Contents/Info.plist" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>CFBundleName</key><string>Magnetite</string>
  <key>CFBundleDisplayName</key><string>Magnetite</string>
  <key>CFBundleIdentifier</key><string>app.magnetite.Magnetite</string>
  <key>CFBundleVersion</key><string>${VERSION}</string>
  <key>CFBundleShortVersionString</key><string>${VERSION}</string>
  <key>CFBundleExecutable</key><string>magnetite</string>
  <key>CFBundlePackageType</key><string>APPL</string>
  <key>LSMinimumSystemVersion</key><string>11.0</string>
  <key>NSHighResolutionCapable</key><true/>
  <key>LSApplicationCategoryType</key><string>public.app-category.productivity</string>
</dict>
</plist>
PLIST
# Bind the finished bundle and its metadata with a local ad-hoc signature.
codesign --force --sign - "$APP"
codesign --verify --strict "$APP"
echo "Built $APP  (drag it to /Applications to install)"
