#!/usr/bin/env bash
# Build a release binary and wrap it in a minimal macOS app bundle: target/Magnetite.app
# With a target triple (as the release workflow does): target/<triple>/Magnetite.app
set -euo pipefail
cd "$(dirname "$0")/.."
TARGET="${1:-}"
if [ -n "$TARGET" ]; then
  cargo build --release --locked --target "$TARGET"
  BIN="target/$TARGET/release/magnetite"
  APP="target/$TARGET/Magnetite.app"
else
  cargo build --release --locked
  BIN=target/release/magnetite
  APP=target/Magnetite.app
fi
mkdir -p "$APP/Contents/MacOS" "$APP/Contents/Resources"
# Replace the executable by rename so rebuilding an open app leaves the
# running process's code pages intact.
STAGED=$(mktemp "$APP/Contents/MacOS/.magnetite.XXXXXX")
trap 'rm -f "$STAGED"' EXIT
install -m 755 "$BIN" "$STAGED"
mv -f "$STAGED" "$APP/Contents/MacOS/magnetite"
# The Finder and Launchpad icon. While Magnetite runs, the Dock shows the
# colourway chosen in Settings.
cp packaging/icons/Magnetite.icns "$APP/Contents/Resources/Magnetite.icns"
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
  <key>CFBundleIconFile</key><string>Magnetite</string>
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
