#!/bin/sh
# Build Teas for Windows (x64) as an .msi installer and a portable .zip. Run it in Git Bash.
#
#   scripts/package-windows.sh   → target/dist/Teas-<label>-windows-x64.msi and .zip
#
# Needs Rust with MSVC, CMake (Opus is built from source) and WiX 5:
#   dotnet tool install --global wix --version 5.0.2
#
# Not code-signed yet, so SmartScreen warns on first start ("More info" → "Run anyway").
set -eu

ROOT=$(cd "$(dirname "$0")/.." && pwd)
. "$ROOT/scripts/package-common.sh"

# wix and 7-Zip are Windows programs: give them Windows paths.
winpath() { if command -v cygpath >/dev/null 2>&1; then cygpath -w "$1"; else echo "$1"; fi; }

cargo build --manifest-path "$ROOT/Cargo.toml" --release --locked -p teas-ui --bin teas
EXE="$ROOT/target/release/teas.exe"

command -v wix >/dev/null 2>&1 || {
	echo "WiX is missing: dotnet tool install --global wix --version 5.0.2" >&2
	exit 1
}
MSI="$DIST/Teas-$LABEL-windows-x64.msi"
wix build -arch x64 \
	-d "Version=$NUMERIC_VERSION.$BUILD" \
	-d "ExePath=$(winpath "$EXE")" \
	-d "IconPath=$(winpath "$ROOT/packaging/teas.ico")" \
	-d "LicensePath=$(winpath "$ROOT/LICENSE")" \
	-o "$(winpath "$MSI")" \
	"$(winpath "$ROOT/packaging/windows/teas.wxs")"
rm -f "$DIST/"*.wixpdb
echo "Built $MSI"

# Portable: the program and the licence files, nothing installed.
STAGE="$ROOT/target/package-windows/Teas"
rm -rf "$STAGE"
mkdir -p "$STAGE"
cp "$EXE" "$STAGE/teas.exe"
cp "$ROOT/LICENSE" "$STAGE/LICENSE.txt"
cp "$ROOT/NOTICE" "$STAGE/NOTICE.txt"
ZIP="$DIST/Teas-$LABEL-windows-x64.zip"
rm -f "$ZIP"
(cd "$STAGE/.." && 7z a -tzip -bso0 "$(winpath "$ZIP")" Teas)
echo "Built $ZIP"
