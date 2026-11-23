#!/bin/sh
# Give an iOS app bundle its icon: compile packaging/icons/teas-ios-1024.png into the
# bundle as an asset catalog and add the icon keys to the bundle's Info.plist.
#
#   scripts/ios-icon.sh APP PLATFORM      PLATFORM is iphoneos or iphonesimulator
#
# Called by ios-device-app.sh and ios-sim-app.sh after they write Info.plist and before
# they sign.
set -eu

ROOT=$(cd "$(dirname "$0")/.." && pwd)
APP=$1
PLATFORM=$2
TMP=$(mktemp -d)
trap 'rm -rf "$TMP"' EXIT

SET="$TMP/Assets.xcassets/AppIcon.appiconset"
mkdir -p "$SET"
cp "$ROOT/packaging/icons/teas-ios-1024.png" "$SET/icon.png"
printf '{"info":{"author":"xcode","version":1}}\n' >"$TMP/Assets.xcassets/Contents.json"
cat >"$SET/Contents.json" <<'JSON'
{
	"images": [{"filename": "icon.png", "idiom": "universal", "platform": "ios", "size": "1024x1024"}],
	"info": {"author": "xcode", "version": 1}
}
JSON

xcrun actool "$TMP/Assets.xcassets" --compile "$APP" --platform "$PLATFORM" \
	--minimum-deployment-target 17.0 --target-device iphone --target-device ipad \
	--app-icon AppIcon --output-partial-info-plist "$TMP/icon.plist" \
	--errors --warnings >"$TMP/actool.log" || { cat "$TMP/actool.log" >&2; exit 1; }
/usr/libexec/PlistBuddy -c "Merge $TMP/icon.plist" "$APP/Info.plist"
[ -f "$APP/Assets.car" ] || { echo "actool wrote no Assets.car into $APP" >&2; cat "$TMP/actool.log" >&2; exit 1; }
