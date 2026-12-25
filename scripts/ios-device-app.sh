#!/bin/sh
# Build Teas for an iPhone, sign it with your development certificate and install it.
#
#   scripts/ios-device-app.sh          build, sign and install target/ios-device/Teas.app
#   scripts/ios-device-app.sh --run    also launch it on the iPhone
#
# Needs once: an Apple Development certificate (Xcode → Settings → Accounts → your Apple ID →
# Manage Certificates… → + → Apple Development; a free Personal Team works) and the iPhone
# connected, unlocked and in developer mode. The team id is read from the certificate.
#
# Teas has no Xcode project (phase 7 brings the real one). To get a provisioning profile
# for the bundle id, this builds a placeholder app with automatic signing once; Xcode
# registers the bundle id and the iPhone and downloads the profile, which the Rust binary
# is then signed with. With a Personal Team the install lasts 7 days.
#
# Settings: TEAS_BUNDLE_ID (default me.kaifink.teas), TEAS_TEAM_ID (default: from the
# certificate), TEAS_DEVICE (device identifier from `xcrun devicectl list devices`;
# default: the first available iPhone).
#
# The iPhone's console is out of reach, so to read the log, launch with a log file and copy it:
#   xcrun devicectl device process launch --device DEVICE --terminate-existing \
#     --environment-variables '{"TEAS_LOG_FILE":"tmp/teas.log","RUST_LOG":"warn,teas_audio=debug"}' me.kaifink.teas
#   xcrun devicectl device copy from --device DEVICE --domain-type appDataContainer \
#     --domain-identifier me.kaifink.teas --source tmp/teas.log --destination teas.log
# (Quit the app first; the copy fails while the file is open.)
set -eu

ROOT=$(cd "$(dirname "$0")/.." && pwd)
TARGET=aarch64-apple-ios
BUNDLE_ID=${TEAS_BUNDLE_ID:-me.kaifink.teas}
OUT="$ROOT/target/ios-device"
APP="$OUT/Teas.app"
mkdir -p "$OUT"

# ---- Signing identity and team -----------------------------------------------------------
IDENTITY=$(security find-identity -v -p codesigning |
	sed -n 's/.*\([0-9A-F]\{40\}\) "Apple Development.*/\1/p' | head -n 1)
if [ -z "$IDENTITY" ]; then
	echo "No Apple Development certificate. In Xcode: Settings → Accounts → your Apple ID →" >&2
	echo "Manage Certificates… → + → Apple Development. Then run this again." >&2
	exit 1
fi
TEAM=${TEAS_TEAM_ID:-$(security find-certificate -a -Z -c "Apple Development" -p |
	awk -v id="$IDENTITY" '/^SHA-1 hash:/ { keep = ($3 == id) } keep' |
	openssl x509 -noout -subject -nameopt multiline |
	sed -n 's/^ *organizationalUnitName *= *//p' | head -n 1)}
[ -n "$TEAM" ] || { echo "Cannot read the team id from the certificate; set TEAS_TEAM_ID." >&2; exit 1; }
echo "Team $TEAM, bundle id $BUNDLE_ID"

# ---- Device -------------------------------------------------------------------------------
xcrun devicectl list devices --json-output "$OUT/devices.json" >/dev/null
DEVICE_INFO=$(python3 -I - "$OUT/devices.json" "${TEAS_DEVICE:-}" <<'PY'
import json, sys
devices = json.load(open(sys.argv[1]))["result"]["devices"]
wanted = sys.argv[2]
for d in devices:
    hw = d.get("hardwareProperties", {})
    ok = d.get("connectionProperties", {}).get("tunnelState") != "unavailable"
    if hw.get("platform") == "iOS" and (d["identifier"] == wanted or (not wanted and ok)):
        print(d["identifier"], hw.get("udid", ""))
        break
PY
)
DEVICE=${DEVICE_INFO% *}
UDID=${DEVICE_INFO#* }
if [ -z "$DEVICE_INFO" ] || [ -z "$UDID" ]; then
	echo "No available iPhone. Connect and unlock it (and enable developer mode)." >&2
	exit 1
fi
echo "Device $DEVICE"

# ---- Provisioning profile through a placeholder app --------------------------------------
PLACEHOLDER="$OUT/Placeholder"
mkdir -p "$PLACEHOLDER/Placeholder.xcodeproj/xcshareddata/xcschemes"
printf 'import SwiftUI\n@main struct Placeholder: App { var body: some Scene { WindowGroup { Text("Teas") } } }\n' \
	>"$PLACEHOLDER/Placeholder.swift"
sed -e "s/@BUNDLE_ID@/$BUNDLE_ID/" -e "s/@TEAM@/$TEAM/" >"$PLACEHOLDER/Placeholder.xcodeproj/project.pbxproj" <<'PBX'
// !$*UTF8*$!
{
	archiveVersion = 1;
	classes = {
	};
	objectVersion = 56;
	objects = {
		AA0000000000000000000001 = {isa = PBXBuildFile; fileRef = AA0000000000000000000002; };
		AA0000000000000000000002 = {isa = PBXFileReference; lastKnownFileType = sourcecode.swift; path = Placeholder.swift; sourceTree = "<group>"; };
		AA0000000000000000000003 = {isa = PBXFileReference; explicitFileType = wrapper.application; includeInIndex = 0; path = Placeholder.app; sourceTree = BUILT_PRODUCTS_DIR; };
		AA0000000000000000000004 = {isa = PBXGroup; children = (AA0000000000000000000002, AA0000000000000000000005, ); sourceTree = "<group>"; };
		AA0000000000000000000005 = {isa = PBXGroup; children = (AA0000000000000000000003, ); name = Products; sourceTree = "<group>"; };
		AA0000000000000000000006 = {isa = PBXSourcesBuildPhase; buildActionMask = 2147483647; files = (AA0000000000000000000001, ); runOnlyForDeploymentPostprocessing = 0; };
		AA0000000000000000000007 = {isa = PBXNativeTarget; buildConfigurationList = AA0000000000000000000009; buildPhases = (AA0000000000000000000006, ); buildRules = ( ); dependencies = ( ); name = Placeholder; productName = Placeholder; productReference = AA0000000000000000000003; productType = "com.apple.product-type.application"; };
		AA0000000000000000000008 = {isa = PBXProject; attributes = {TargetAttributes = {AA0000000000000000000007 = {ProvisioningStyle = Automatic; }; }; }; buildConfigurationList = AA000000000000000000000A; compatibilityVersion = "Xcode 14.0"; developmentRegion = en; hasScannedForEncodings = 0; knownRegions = (en, ); mainGroup = AA0000000000000000000004; productRefGroup = AA0000000000000000000005; projectDirPath = ""; projectRoot = ""; targets = (AA0000000000000000000007, ); };
		AA0000000000000000000009 = {isa = XCConfigurationList; buildConfigurations = (AA000000000000000000000B, ); defaultConfigurationIsVisible = 0; defaultConfigurationName = Debug; };
		AA000000000000000000000A = {isa = XCConfigurationList; buildConfigurations = (AA000000000000000000000C, ); defaultConfigurationIsVisible = 0; defaultConfigurationName = Debug; };
		AA000000000000000000000B = {isa = XCBuildConfiguration; buildSettings = {CODE_SIGN_STYLE = Automatic; DEVELOPMENT_TEAM = @TEAM@; GENERATE_INFOPLIST_FILE = YES; INFOPLIST_KEY_UILaunchScreen_Generation = YES; IPHONEOS_DEPLOYMENT_TARGET = 17.0; PRODUCT_BUNDLE_IDENTIFIER = @BUNDLE_ID@; PRODUCT_NAME = Placeholder; SDKROOT = iphoneos; SWIFT_VERSION = 5.0; TARGETED_DEVICE_FAMILY = "1,2"; }; name = Debug; };
		AA000000000000000000000C = {isa = XCBuildConfiguration; buildSettings = {IPHONEOS_DEPLOYMENT_TARGET = 17.0; SDKROOT = iphoneos; }; name = Debug; };
	};
	rootObject = AA0000000000000000000008;
}
PBX
cat >"$PLACEHOLDER/Placeholder.xcodeproj/xcshareddata/xcschemes/Placeholder.xcscheme" <<'SCHEME'
<?xml version="1.0" encoding="UTF-8"?>
<Scheme LastUpgradeVersion = "1500" version = "1.7">
   <BuildAction parallelizeBuildables = "YES" buildImplicitDependencies = "YES">
      <BuildActionEntries>
         <BuildActionEntry buildForRunning = "YES">
            <BuildableReference BuildableIdentifier = "primary" BlueprintIdentifier = "AA0000000000000000000007" BuildableName = "Placeholder.app" BlueprintName = "Placeholder" ReferencedContainer = "container:Placeholder.xcodeproj"/>
         </BuildActionEntry>
      </BuildActionEntries>
   </BuildAction>
</Scheme>
SCHEME
xcodebuild -quiet -project "$PLACEHOLDER/Placeholder.xcodeproj" -scheme Placeholder \
	-configuration Debug -destination "id=$UDID" -derivedDataPath "$OUT/derived" \
	-allowProvisioningUpdates -allowProvisioningDeviceRegistration build
PROFILE="$OUT/derived/Build/Products/Debug-iphoneos/Placeholder.app/embedded.mobileprovision"
[ -f "$PROFILE" ] || { echo "Xcode made no provisioning profile ($PROFILE)." >&2; exit 1; }

# ---- Teas.app ------------------------------------------------------------------------------
cargo build --manifest-path "$ROOT/Cargo.toml" --target "$TARGET" -p teas-ui --no-default-features
rm -rf "$APP"
mkdir -p "$APP"
cp "$ROOT/target/$TARGET/debug/teas" "$APP/teas"
cp "$PROFILE" "$APP/embedded.mobileprovision"
cat >"$APP/Info.plist" <<PLIST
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
	<key>CFBundleSupportedPlatforms</key><array><string>iPhoneOS</string></array>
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
	<key>NSLocalNetworkUsageDescription</key><string>Teas connects to TeamSpeak servers on your network.</string>
</dict>
</plist>
PLIST
plutil -lint "$APP/Info.plist" >/dev/null
"$ROOT/scripts/ios-icon.sh" "$APP" iphoneos
security cms -D -i "$PROFILE" >"$OUT/profile.plist"
/usr/libexec/PlistBuddy -x -c 'Print :Entitlements' "$OUT/profile.plist" >"$OUT/entitlements.plist"
codesign --force --sign "$IDENTITY" --entitlements "$OUT/entitlements.plist" "$APP"
codesign --verify --strict "$APP"
echo "Built and signed $APP"

xcrun devicectl device install app --device "$DEVICE" "$APP"
if [ "${1:-}" = "--run" ]; then
	xcrun devicectl device process launch --device "$DEVICE" "$BUNDLE_ID"
fi
