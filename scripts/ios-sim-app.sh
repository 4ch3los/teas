#!/bin/sh
# Build Teas for the iOS simulator, wrap it in an .app bundle and (optionally) run it.
#
#   scripts/ios-sim-app.sh            build target/ios-sim/Teas.app
#   scripts/ios-sim-app.sh --run      also install and launch on the booted simulator
#
# Phase 0 smoke test only. The real iOS project (signing, entitlements, CallKit) comes in
# phase 7.
set -eu

ROOT=$(cd "$(dirname "$0")/.." && pwd)
TARGET=aarch64-apple-ios-sim
BUNDLE_ID=${TEAS_BUNDLE_ID:-me.kaifink.teas}
APP="$ROOT/target/ios-sim/Teas.app"

cargo build --manifest-path "$ROOT/Cargo.toml" --target "$TARGET" -p teas-ui --no-default-features

rm -rf "$APP"
mkdir -p "$APP"
cp "$ROOT/target/$TARGET/debug/teas" "$APP/teas"
cat > "$APP/Info.plist" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
	<key>CFBundleExecutable</key><string>teas</string>
	<key>CFBundleIdentifier</key><string>$BUNDLE_ID</string>
	<key>CFBundleName</key><string>Teas</string>
	<key>CFBundleDisplayName</key><string>Teas</string>
	<key>CFBundlePackageType</key><string>APPL</string>
	<key>CFBundleShortVersionString</key><string>0.1.0</string>
	<key>CFBundleVersion</key><string>1</string>
	<key>CFBundleSupportedPlatforms</key><array><string>iPhoneSimulator</string></array>
	<key>MinimumOSVersion</key><string>17.0</string>
	<key>UIDeviceFamily</key><array><integer>1</integer><integer>2</integer></array>
	<key>UILaunchScreen</key><dict/>
	<key>UIRequiresFullScreen</key><false/>
	<!-- Keeps the app, and with it the server connection, running in the background while the
	     voice-chat audio session is active, and lets CallKit register active calls. -->
	<key>UIBackgroundModes</key><array><string>audio</string><string>voip</string></array>
	<!-- iOS 27 stops apps without the scene lifecycle; TeasWindowSceneDelegate adopts it
	     and forwards CarPlay/Phone Recents INStartCallIntent launches to Teas. -->
	<key>UIApplicationSceneManifest</key><dict>
		<key>UIApplicationSupportsMultipleScenes</key><false/>
		<key>UISceneConfigurations</key><dict>
			<key>UIWindowSceneSessionRoleApplication</key><array>
				<dict>
					<key>UISceneConfigurationName</key><string>Default</string>
					<key>UISceneDelegateClassName</key><string>TeasWindowSceneDelegate</string>
				</dict>
			</array>
		</dict>
	</dict>
	<key>NSUserActivityTypes</key><array>
		<string>INStartCallIntent</string>
		<string>INStartAudioCallIntent</string>
	</array>
	<key>NSMicrophoneUsageDescription</key><string>Teas uses the microphone for voice chat.</string>
	<key>NSCameraUsageDescription</key><string>Teas uses the camera to take photos and videos to share in chat.</string>
</dict>
</plist>
PLIST
plutil -lint "$APP/Info.plist" >/dev/null
"$ROOT/scripts/ios-icon.sh" "$APP" iphonesimulator
codesign --force --sign - "$APP" 2>/dev/null || true
echo "Built $APP"

if [ "${1:-}" = "--run" ]; then
	xcrun simctl install booted "$APP"
	xcrun simctl launch --console-pty booted "$BUNDLE_ID"
fi
