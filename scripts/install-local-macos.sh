#!/bin/sh
# Release build of this fork, installed to /Applications/Brysk.app.
# Updates are turned off so upstream's feed cannot replace the fork with stock Brysk.
# CODESIGN_ID: a local code signing identity keeps macOS privacy grants across rebuilds.
set -eu
cd "$(dirname "$0")/.."
PROFILE=release ./scripts/build-macos.sh
APP=target/release/Brysk.app
ID="${CODESIGN_ID:--}"
P="$APP/Contents/Info.plist"
/usr/libexec/PlistBuddy -c "Set :SUFeedURL https://github.com/0risin/brysk/releases/latest/download/appcast.xml" "$P"
/usr/libexec/PlistBuddy -c "Set :SUEnableAutomaticChecks false" "$P" 2>/dev/null ||
    /usr/libexec/PlistBuddy -c "Add :SUEnableAutomaticChecks bool false" "$P"
codesign --force --sign "$ID" "$APP/Contents/Frameworks/Sparkle.framework"
codesign --force --sign "$ID" "$APP/Contents/Helpers/DirectLook.app"
codesign --force --sign "$ID" --identifier com.rexmont.brysk.finder-agent "$APP/Contents/MacOS/brysk-finder-agent"
codesign --force --sign "$ID" "$APP"
codesign --verify --deep --strict "$APP"
rm -rf /Applications/Brysk.app
ditto "$APP" /Applications/Brysk.app
echo "installed /Applications/Brysk.app"
