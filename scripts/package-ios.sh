#!/bin/sh
# Build Teas for iOS (aarch64-apple-ios), sign it for App Store / TestFlight distribution
# and wrap it in an .ipa.
#
#   scripts/package-ios.sh     → target/dist/Teas-<label>-ios.ipa
#
# Required for an App Store / TestFlight .ipa:
#   TEAS_IOS_SIGN_IDENTITY         "Apple Distribution: ..." name or SHA-1 hash in the keychain
#   TEAS_IOS_PROVISIONING_PROFILE  path to an App Store Distribution .mobileprovision
#
# Optional:
#   TEAS_BUNDLE_ID                 default me.kaifink.teas
#   TEAS_IOS_BUILD_NUMBER          CFBundleVersion (default: commit count from package-common.sh)
#   TEAS_IOS_SIGN_KEYCHAIN         keychain path holding TEAS_IOS_SIGN_IDENTITY
#   TEAS_IOS_MIN_VERSION           MinimumOSVersion (default: 17.0)
#   TEAS_IOS_NON_EXEMPT_ENCRYPTION "true" or "false" for ITSAppUsesNonExemptEncryption (default: false)
set -eu

ROOT=$(cd "$(dirname "$0")/.." && pwd)
. "$ROOT/scripts/package-common.sh"

TARGET=aarch64-apple-ios
BUNDLE_ID=${TEAS_BUNDLE_ID:-me.kaifink.teas}
IOS_BUILD=${TEAS_IOS_BUILD_NUMBER:-$BUILD}
IDENTITY=${TEAS_IOS_SIGN_IDENTITY:-}
KEYCHAIN=${TEAS_IOS_SIGN_KEYCHAIN:-}
PROFILE=${TEAS_IOS_PROVISIONING_PROFILE:-}
MIN_IOS=${TEAS_IOS_MIN_VERSION:-17.0}
NON_EXEMPT=${TEAS_IOS_NON_EXEMPT_ENCRYPTION:-false}

[ -n "$IDENTITY" ] || { echo "TEAS_IOS_SIGN_IDENTITY is required (Apple Distribution identity)" >&2; exit 1; }
[ -n "$PROFILE" ] && [ -f "$PROFILE" ] || {
	echo "TEAS_IOS_PROVISIONING_PROFILE must point to a .mobileprovision file" >&2
	exit 1
}

case "$NON_EXEMPT" in
	true|false) ;;
	*) echo "TEAS_IOS_NON_EXEMPT_ENCRYPTION must be true or false (got $NON_EXEMPT)" >&2; exit 1 ;;
esac

WORK="$ROOT/target/package-ios"
PAYLOAD="$WORK/Payload"
APP="$PAYLOAD/Teas.app"
rm -rf "$WORK"
mkdir -p "$APP"

# ---- Build ---------------------------------------------------------------------------------
# Ensure the deployment target matches MinimumOSVersion for C/C++ deps (Opus, SQLite).
export IPHONEOS_DEPLOYMENT_TARGET="$MIN_IOS"
cargo build --manifest-path "$ROOT/Cargo.toml" --release --locked \
	--target "$TARGET" -p teas-ui --no-default-features

# ---- SDK & Xcode metadata ------------------------------------------------------------------
# App Store Connect validates these keys (normally injected by Xcode during archive).
DEV_DIR=$(xcode-select -p)
XCODE_CONTENTS=$(cd "$DEV_DIR/.." && pwd)
SDK_PATH=$(xcrun --sdk iphoneos --show-sdk-path)
SDK_VERSION=$(xcrun --sdk iphoneos --show-sdk-version)
SDK_BUILD=$(xcrun --sdk iphoneos --show-sdk-build-version)
PLATFORM_VERSION=$(xcrun --sdk iphoneos --show-sdk-platform-version)
SDK_NAME=$(/usr/libexec/PlistBuddy -c 'Print :CanonicalName' "$SDK_PATH/SDKSettings.plist" 2>/dev/null || echo "iphoneos$SDK_VERSION")
DT_XCODE=$(/usr/libexec/PlistBuddy -c 'Print :DTXcode' "$XCODE_CONTENTS/Info.plist")
DT_XCODE_BUILD=$(/usr/libexec/PlistBuddy -c 'Print :ProductBuildVersion' "$XCODE_CONTENTS/version.plist")
MACOS_BUILD=$(sw_vers -buildVersion)

# ---- Bundle --------------------------------------------------------------------------------
cp "$ROOT/target/$TARGET/release/teas" "$APP/teas"
chmod +x "$APP/teas"
cp "$PROFILE" "$APP/embedded.mobileprovision"
cp "$ROOT/packaging/ios/PrivacyInfo.xcprivacy" "$APP/PrivacyInfo.xcprivacy"
plutil -lint "$APP/PrivacyInfo.xcprivacy" >/dev/null

cat > "$APP/Info.plist" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
	<key>BuildMachineOSBuild</key><string>$MACOS_BUILD</string>
	<key>CFBundleDevelopmentRegion</key><string>en</string>
	<key>CFBundleDisplayName</key><string>Teas</string>
	<key>CFBundleExecutable</key><string>teas</string>
	<key>CFBundleIdentifier</key><string>$BUNDLE_ID</string>
	<key>CFBundleInfoDictionaryVersion</key><string>6.0</string>
	<key>CFBundleName</key><string>Teas</string>
	<key>CFBundlePackageType</key><string>APPL</string>
	<key>CFBundleShortVersionString</key><string>$NUMERIC_VERSION</string>
	<key>CFBundleSupportedPlatforms</key><array><string>iPhoneOS</string></array>
	<key>CFBundleVersion</key><string>$IOS_BUILD</string>
	<key>DTCompiler</key><string>com.apple.compilers.llvm.clang.1_0</string>
	<key>DTPlatformBuild</key><string>$SDK_BUILD</string>
	<key>DTPlatformName</key><string>iphoneos</string>
	<key>DTPlatformVersion</key><string>$PLATFORM_VERSION</string>
	<key>DTSDKBuild</key><string>$SDK_BUILD</string>
	<key>DTSDKName</key><string>$SDK_NAME</string>
	<key>DTXcode</key><string>$DT_XCODE</string>
	<key>DTXcodeBuild</key><string>$DT_XCODE_BUILD</string>
	<key>ITSAppUsesNonExemptEncryption</key><$NON_EXEMPT/>
	<key>LSRequiresIPhoneOS</key><true/>
	<key>MinimumOSVersion</key><string>$MIN_IOS</string>
	<key>UIDeviceFamily</key><array><integer>1</integer><integer>2</integer></array>
	<key>UIRequiredDeviceCapabilities</key><array><string>arm64</string></array>
	<key>UILaunchScreen</key><dict/>
	<key>UIRequiresFullScreen</key><false/>
	<key>UISupportedInterfaceOrientations</key>
	<array>
		<string>UIInterfaceOrientationPortrait</string>
		<string>UIInterfaceOrientationLandscapeLeft</string>
		<string>UIInterfaceOrientationLandscapeRight</string>
	</array>
	<key>UISupportedInterfaceOrientations~ipad</key>
	<array>
		<string>UIInterfaceOrientationPortrait</string>
		<string>UIInterfaceOrientationPortraitUpsideDown</string>
		<string>UIInterfaceOrientationLandscapeLeft</string>
		<string>UIInterfaceOrientationLandscapeRight</string>
	</array>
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
	<key>NSLocalNetworkUsageDescription</key><string>Teas connects to TeamSpeak servers on your network.</string>
</dict>
</plist>
PLIST
plutil -lint "$APP/Info.plist" >/dev/null

"$ROOT/scripts/ios-icon.sh" "$APP" iphoneos
plutil -convert binary1 "$APP/Info.plist"

# ---- Entitlements & Sign -------------------------------------------------------------------
security cms -D -i "$PROFILE" > "$WORK/profile.plist"
/usr/libexec/PlistBuddy -x -c 'Print :Entitlements' "$WORK/profile.plist" > "$WORK/entitlements.plist"
if [ "$(/usr/libexec/PlistBuddy -c 'Print :get-task-allow' "$WORK/entitlements.plist" 2>/dev/null || echo false)" = "true" ]; then
	echo "Provisioning profile has get-task-allow=true; expected an App Store Distribution profile." >&2
	exit 1
fi

if [ -n "$KEYCHAIN" ]; then
	codesign --force --timestamp --keychain "$KEYCHAIN" \
		--entitlements "$WORK/entitlements.plist" --sign "$IDENTITY" "$APP"
else
	codesign --force --timestamp \
		--entitlements "$WORK/entitlements.plist" --sign "$IDENTITY" "$APP"
fi
codesign --verify --strict --deep "$APP"

# ---- IPA -----------------------------------------------------------------------------------
IPA="$DIST/Teas-$LABEL-ios.ipa"
rm -f "$IPA"
(cd "$WORK" && ditto -c -k --sequesterRsrc --keepParent Payload "$IPA")
echo "Built $IPA (version $NUMERIC_VERSION, build $IOS_BUILD)"
