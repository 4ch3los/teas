#!/bin/sh
# Build Teas for Linux (x86_64) as an AppImage and a .tar.gz.
#
#   scripts/package-linux.sh   → target/dist/Teas-<label>-linux-x86_64.AppImage and .tar.gz
#
# Needs the system libraries from CI (ci.yml, job linux) and CMake. The packages do not
# bundle those libraries: the machine running Teas needs ALSA, fontconfig, xkbcommon, GTK 3,
# libxdo and libayatana-appindicator3 (installed on most desktops). Built without screen
# capture (teas-screen's `capture-linux`, which needs a newer PipeWire than 22.04 has):
# Linux packages can watch shared screens, not share. Build on an old
# distribution (CI uses Ubuntu 22.04) so the binary runs on newer ones too.
#
# appimagetool is downloaded once into target/tools (checked against its SHA-256) unless
# APPIMAGETOOL points to one.
set -eu

ROOT=$(cd "$(dirname "$0")/.." && pwd)
. "$ROOT/scripts/package-common.sh"

APP_ID=me.kaifink.teas
ARCH=x86_64
TOOL_URL=https://github.com/AppImage/appimagetool/releases/download/1.9.1/appimagetool-x86_64.AppImage
TOOL_SHA256=ed4ce84f0d9caff66f50bcca6ff6f35aae54ce8135408b3fa33abfc3cb384eb0

# Link Opus statically (it is built from source when pkg-config finds no libopus).
LIBOPUS_STATIC=1 cargo build --manifest-path "$ROOT/Cargo.toml" --release --locked \
	-p teas-ui --bin teas
BIN="$ROOT/target/release/teas"

# ---- AppDir --------------------------------------------------------------------------------
WORK="$ROOT/target/package-linux"
APPDIR="$WORK/Teas.AppDir"
rm -rf "$WORK"
mkdir -p "$APPDIR/usr/bin" "$APPDIR/usr/share/applications"
install -m 755 "$BIN" "$APPDIR/usr/bin/teas"
install -m 644 "$ROOT/packaging/linux/$APP_ID.desktop" "$APPDIR/usr/share/applications/"
for size in 16 24 32 48 64 128 256 512; do
	dir="$APPDIR/usr/share/icons/hicolor/${size}x$size/apps"
	mkdir -p "$dir"
	install -m 644 "$ROOT/packaging/icons/teas-$size.png" "$dir/$APP_ID.png"
done
cp "$ROOT/packaging/linux/$APP_ID.desktop" "$APPDIR/"
cp "$ROOT/packaging/icons/teas-256.png" "$APPDIR/$APP_ID.png"
ln -s "$APP_ID.png" "$APPDIR/.DirIcon"
cat > "$APPDIR/AppRun" <<'SH'
#!/bin/sh
HERE=$(dirname "$(readlink -f "$0")")
exec "$HERE/usr/bin/teas" "$@"
SH
chmod 755 "$APPDIR/AppRun"

# ---- AppImage ------------------------------------------------------------------------------
TOOL=${APPIMAGETOOL:-}
if [ -z "$TOOL" ]; then
	TOOL="$ROOT/target/tools/appimagetool-1.9.1-x86_64.AppImage"
	if [ ! -x "$TOOL" ]; then
		mkdir -p "$(dirname "$TOOL")"
		curl -fsSL -o "$TOOL.part" "$TOOL_URL"
		echo "$TOOL_SHA256  $TOOL.part" | sha256sum -c - >/dev/null
		chmod 755 "$TOOL.part"
		mv "$TOOL.part" "$TOOL"
	fi
fi
APPIMAGE="$DIST/Teas-$LABEL-linux-$ARCH.AppImage"
rm -f "$APPIMAGE"
# Extract-and-run: CI runners have no FUSE.
APPIMAGE_EXTRACT_AND_RUN=1 ARCH=$ARCH VERSION=$LABEL "$TOOL" --no-appstream "$APPDIR" "$APPIMAGE"
echo "Built $APPIMAGE"

# ---- Tarball -------------------------------------------------------------------------------
STAGE="$WORK/Teas-$LABEL"
mkdir -p "$STAGE"
install -m 755 "$BIN" "$STAGE/teas"
cp "$ROOT/packaging/linux/$APP_ID.desktop" "$ROOT/packaging/icons/teas-256.png" \
	"$ROOT/LICENSE" "$ROOT/NOTICE" "$STAGE/"
mv "$STAGE/teas-256.png" "$STAGE/$APP_ID.png"
TARBALL="$DIST/Teas-$LABEL-linux-$ARCH.tar.gz"
tar -C "$WORK" -czf "$TARBALL" "Teas-$LABEL"
echo "Built $TARBALL"
