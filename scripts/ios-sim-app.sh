#!/bin/sh
# Build Teas for the iOS simulator, wrap it in an .app bundle and (optionally) run it.
#
#   scripts/ios-sim-app.sh            build target/ios-sim/Teas.app
#   scripts/ios-sim-app.sh --run      also install and launch on the booted simulator
#
# Phase 0 smoke test only. The real iOS project (signing, entitlements, CallKit) comes in
# phase 7. The bundle id is a placeholder until the project owns a domain (plan, 12.1).
set -eu

ROOT=$(cd "$(dirname "$0")/.." && pwd)
TARGET=aarch64-apple-ios-sim
BUNDLE_ID=${TEAS_BUNDLE_ID:-org.example.teas}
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
	<!-- iOS 27 stops apps without the scene lifecycle; Slint brings the scene delegate. -->
	<key>UIApplicationSceneManifest</key><dict>
		<key>UIApplicationSupportsMultipleScenes</key><false/>
		<key>UISceneConfigurations</key><dict>
			<key>UIWindowSceneSessionRoleApplication</key><array>
				<dict>
					<key>UISceneConfigurationName</key><string>Default</string>
					<key>UISceneDelegateClassName</key><string>SlintWindowSceneDelegate</string>
				</dict>
			</array>
		</dict>
	</dict>
	<key>NSMicrophoneUsageDescription</key><string>Teas uses the microphone for voice chat.</string>
</dict>
</plist>
PLIST
plutil -lint "$APP/Info.plist" >/dev/null
codesign --force --sign - "$APP" 2>/dev/null || true
echo "Built $APP"

if [ "${1:-}" = "--run" ]; then
	xcrun simctl install booted "$APP"
	xcrun simctl launch --console-pty booted "$BUNDLE_ID"
fi
