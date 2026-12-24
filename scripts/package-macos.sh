#!/bin/sh
# Build Teas for macOS as a universal app (Apple silicon and Intel) in a .dmg.
#
#   scripts/package-macos.sh     → target/dist/Teas-<label>-macos-universal.dmg
#
# Without signing settings the app is signed ad hoc: it runs on this Mac, and elsewhere only
# after System Settings → Privacy & Security → Open Anyway, and macOS resets permissions on
# every update. With a persistent certificate (Developer ID Application or a self-signed code
# signing certificate), macOS keeps permissions across updates. Developer ID builds also get
# the hardened runtime, a timestamp, and notarisation when the notary settings are set.
#
#   TEAS_SIGN_IDENTITY      certificate name or SHA-1 hash in the keychain (default: ad hoc `-`)
#   TEAS_SIGN_KEYCHAIN      optional keychain path holding TEAS_SIGN_IDENTITY
#   TEAS_SIGN_DEVELOPER_ID  set to 1 for Developer ID (auto-detected if identity starts with
#                           "Developer ID Application:")
#   TEAS_NOTARY_APPLE_ID    Apple ID, team id and an app-specific password
#   TEAS_NOTARY_TEAM_ID     (appleid.apple.com → Sign-In and Security → App-Specific
#   TEAS_NOTARY_PASSWORD     Passwords); notarisation runs for Developer ID when all three are set
#   TEAS_ARCHS              default "aarch64 x86_64"; one arch gives a thin app
#
# The x86_64 build is a cross build, so pkg-config ignores Homebrew's arm64 Opus and Opus is
# built from source with CMake.
set -eu

ROOT=$(cd "$(dirname "$0")/.." && pwd)
. "$ROOT/scripts/package-common.sh"

BUNDLE_ID=me.kaifink.teas
IDENTITY=${TEAS_SIGN_IDENTITY:--}
KEYCHAIN=${TEAS_SIGN_KEYCHAIN:-}
IS_DEVELOPER_ID=${TEAS_SIGN_DEVELOPER_ID:-0}
case "$IDENTITY" in
	"Developer ID Application:"*) IS_DEVELOPER_ID=1 ;;
esac
ARCHS=${TEAS_ARCHS:-aarch64 x86_64}
WORK="$ROOT/target/package-macos"
APP="$WORK/Teas.app"
rm -rf "$WORK"
mkdir -p "$WORK"

# ---- Build ---------------------------------------------------------------------------------
for arch in $ARCHS; do
	cargo build --manifest-path "$ROOT/Cargo.toml" --release --locked \
		--target "$arch-apple-darwin" -p teas-ui --bin teas
done

# ---- Bundle --------------------------------------------------------------------------------
mkdir -p "$APP/Contents/MacOS" "$APP/Contents/Resources"
# The binaries as positional parameters: paths may contain spaces.
set --
for arch in $ARCHS; do set -- "$@" "$ROOT/target/$arch-apple-darwin/release/teas"; done
lipo -create -output "$APP/Contents/MacOS/teas" "$@"
cp "$ROOT/packaging/teas.icns" "$APP/Contents/Resources/teas.icns"
cat > "$APP/Contents/Info.plist" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
	<key>CFBundleDevelopmentRegion</key><string>en</string>
	<key>CFBundleDisplayName</key><string>Teas</string>
	<key>CFBundleExecutable</key><string>teas</string>
	<key>CFBundleIconFile</key><string>teas</string>
	<key>CFBundleIdentifier</key><string>$BUNDLE_ID</string>
	<key>CFBundleInfoDictionaryVersion</key><string>6.0</string>
	<key>CFBundleName</key><string>Teas</string>
	<key>CFBundlePackageType</key><string>APPL</string>
	<key>CFBundleShortVersionString</key><string>$NUMERIC_VERSION</string>
	<key>CFBundleVersion</key><string>$BUILD</string>
	<key>LSApplicationCategoryType</key><string>public.app-category.social-networking</string>
	<key>LSMinimumSystemVersion</key><string>${MACOSX_DEPLOYMENT_TARGET:-12.3}</string>
	<key>NSHighResolutionCapable</key><true/>
	<key>NSSupportsAutomaticGraphicsSwitching</key><true/>
	<key>NSMicrophoneUsageDescription</key><string>Teas uses the microphone for voice chat.</string>
	<key>NSScreenCaptureUsageDescription</key><string>Teas captures your screen or windows when you share your screen.</string>
	<key>NSHumanReadableCopyright</key><string>Teas contributors, Apache-2.0</string>
</dict>
</plist>
PLIST
plutil -lint "$APP/Contents/Info.plist" >/dev/null

# ---- Sign ----------------------------------------------------------------------------------
if [ "$IDENTITY" = "-" ]; then
	codesign --force --sign - "$APP"
elif [ "$IS_DEVELOPER_ID" = "1" ]; then
	if [ -n "$KEYCHAIN" ]; then
		codesign --force --timestamp --options runtime --keychain "$KEYCHAIN" \
			--entitlements "$ROOT/packaging/macos/entitlements.plist" --sign "$IDENTITY" "$APP"
	else
		codesign --force --timestamp --options runtime \
			--entitlements "$ROOT/packaging/macos/entitlements.plist" --sign "$IDENTITY" "$APP"
	fi
else
	if [ -n "$KEYCHAIN" ]; then
		codesign --force --keychain "$KEYCHAIN" --sign "$IDENTITY" "$APP"
	else
		codesign --force --sign "$IDENTITY" "$APP"
	fi
fi
codesign --verify --strict "$APP"

# ---- Disk image ----------------------------------------------------------------------------
# shellcheck disable=SC2086
set -- $ARCHS
if [ $# -gt 1 ]; then KIND=universal; else KIND=$1; fi
DMG="$DIST/Teas-$LABEL-macos-$KIND.dmg"
STAGE="$WORK/dmg"
mkdir -p "$STAGE"
cp -R "$APP" "$STAGE/"
ln -s /Applications "$STAGE/Applications"
rm -f "$DMG"
hdiutil create -quiet -volname "Teas" -srcfolder "$STAGE" -fs HFS+ -format UDZO -ov "$DMG"
if [ "$IS_DEVELOPER_ID" = "1" ]; then
	if [ -n "$KEYCHAIN" ]; then
		codesign --force --timestamp --keychain "$KEYCHAIN" --sign "$IDENTITY" "$DMG"
	else
		codesign --force --timestamp --sign "$IDENTITY" "$DMG"
	fi
fi

# ---- Notarise ------------------------------------------------------------------------------
if [ "$IS_DEVELOPER_ID" = "1" ] && [ -n "${TEAS_NOTARY_APPLE_ID:-}" ] &&
	[ -n "${TEAS_NOTARY_TEAM_ID:-}" ] && [ -n "${TEAS_NOTARY_PASSWORD:-}" ]; then
	xcrun notarytool submit "$DMG" --wait \
		--apple-id "$TEAS_NOTARY_APPLE_ID" --team-id "$TEAS_NOTARY_TEAM_ID" \
		--password "$TEAS_NOTARY_PASSWORD"
	xcrun stapler staple "$DMG"
	echo "Notarised"
elif [ "$IDENTITY" = "-" ]; then
	echo "Signed ad hoc (set TEAS_SIGN_IDENTITY for a persistent certificate)"
elif [ "$IS_DEVELOPER_ID" != "1" ]; then
	echo "Signed with non-Developer-ID certificate (permissions persist across updates; not notarised)"
fi

echo "Built $DMG"
