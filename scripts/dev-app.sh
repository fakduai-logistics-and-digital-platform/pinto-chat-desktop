#!/usr/bin/env bash
# Wraps the debug build in "Pinto Desktop Dev.app" so macOS system notifications
# work locally (UserNotifications is disabled outside an app bundle), then
# opens it. Extra environment (PINTO_PREVIEW=..., RUST_LOG=...) is passed on.
#   scripts/dev-app.sh
#   PINTO_PREVIEW=notify scripts/dev-app.sh
set -euo pipefail
cd "$(dirname "$0")/.."

cargo build
APP="target/debug/Pinto Desktop Dev.app"
rm -rf "$APP"
mkdir -p "$APP/Contents/MacOS" "$APP/Contents/Resources"
cp target/debug/pinto-chat "$APP/Contents/MacOS/pinto-chat"
cp assets/icons/icon.icns "$APP/Contents/Resources/AppIcon.icns"
cat > "$APP/Contents/Info.plist" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>CFBundleName</key><string>Pinto Desktop Dev</string>
  <key>CFBundleIdentifier</key><string>com.pinto.chat-desktop.dev</string>
  <key>CFBundleExecutable</key><string>pinto-chat</string>
  <key>CFBundleIconFile</key><string>AppIcon</string>
  <key>CFBundlePackageType</key><string>APPL</string>
  <key>CFBundleShortVersionString</key><string>0.0.0-dev</string>
  <key>CFBundleVersion</key><string>0</string>
  <key>NSHighResolutionCapable</key><true/>
</dict>
</plist>
PLIST
codesign --force --deep --sign - "$APP" >/dev/null 2>&1
# The .env lookup is relative to the working directory, so run from the repo.
exec "$APP/Contents/MacOS/pinto-chat"
