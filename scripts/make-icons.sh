#!/bin/sh
# Render packaging/icon.svg into the icon files the packages use, and commit the results:
#
#   packaging/icons/teas-<size>.png   16 … 1024 px (Linux, and the source for the others)
#   packaging/icons/teas-ios-1024.png iOS (scripts/ios-icon.sh compiles it into the app)
#   packaging/teas.icns               macOS
#   packaging/teas.ico                Windows (PNG-compressed entries, 16 … 256 px)
#
# Runs on macOS only (AppKit draws the SVG, iconutil writes the .icns); CI uses the
# committed files, so run this again after changing the SVG.
set -eu

ROOT=$(cd "$(dirname "$0")/.." && pwd)
SVG="$ROOT/packaging/icon.svg"
OUT="$ROOT/packaging/icons"
TMP=$(mktemp -d)
trap 'rm -rf "$TMP"' EXIT
mkdir -p "$OUT"

cat > "$TMP/render.swift" <<'SWIFT'
import AppKit
let args = CommandLine.arguments
guard let image = NSImage(contentsOf: URL(fileURLWithPath: args[1])) else {
	FileHandle.standardError.write("cannot read \(args[1])\n".data(using: .utf8)!)
	exit(1)
}
// "opaque" writes PNGs without an alpha channel, which iOS wants for its app icon.
let alpha = args[3] != "opaque"
for sizeText in args[4...] {
	let size = Int(sizeText)!
	let rep = NSBitmapImageRep(bitmapDataPlanes: nil, pixelsWide: size, pixelsHigh: size,
		bitsPerSample: 8, samplesPerPixel: alpha ? 4 : 3, hasAlpha: alpha, isPlanar: false,
		colorSpaceName: .deviceRGB, bytesPerRow: 0, bitsPerPixel: 32)!
	NSGraphicsContext.saveGraphicsState()
	NSGraphicsContext.current = NSGraphicsContext(bitmapImageRep: rep)
	NSGraphicsContext.current?.imageInterpolation = .high
	image.draw(in: NSRect(x: 0, y: 0, width: size, height: size))
	NSGraphicsContext.restoreGraphicsState()
	let png = rep.representation(using: .png, properties: [:])!
	try! png.write(to: URL(fileURLWithPath: "\(args[2])/teas-\(size).png"))
}
SWIFT

SIZES="16 24 32 48 64 128 256 512 1024"
# shellcheck disable=SC2086
swift "$TMP/render.swift" "$SVG" "$OUT" alpha $SIZES

# iOS: one opaque 1024 px square that fills the whole image (iOS rounds the corners
# itself), so the background loses its margin and its own rounding.
grep -q 'viewBox="0 0 1024 1024"' "$SVG" && grep -q 'height="824" rx="185"' "$SVG" ||
	{ echo "icon.svg changed; adjust the iOS crop in $0" >&2; exit 1; }
mkdir -p "$TMP/ios"
sed -e 's/viewBox="0 0 1024 1024"/viewBox="100 100 824 824"/' \
	-e 's/height="824" rx="185"/height="824"/' "$SVG" >"$TMP/ios/icon.svg"
swift "$TMP/render.swift" "$TMP/ios/icon.svg" "$TMP/ios" opaque 1024
cp "$TMP/ios/teas-1024.png" "$OUT/teas-ios-1024.png"

# iOS CallKit monochrome template icon (40x40 pt @3x = 120x120 px, white glyph on alpha).
sed -e 's/viewBox="0 0 1024 1024"/viewBox="192 176 640 640"/' \
	-e '/fill="url(#bg)"/d' "$SVG" >"$TMP/ios/callkit.svg"
swift "$TMP/render.swift" "$TMP/ios/callkit.svg" "$TMP/ios" alpha 120
cp "$TMP/ios/teas-120.png" "$ROOT/packaging/ios/callkit-icon.png"

# macOS: an iconset with the 1x and 2x names iconutil expects.
SET="$TMP/teas.iconset"
mkdir -p "$SET"
for s in 16 32 128 256 512; do
	cp "$OUT/teas-$s.png" "$SET/icon_${s}x${s}.png"
	cp "$OUT/teas-$((s * 2)).png" "$SET/icon_${s}x${s}@2x.png"
done
iconutil -c icns -o "$ROOT/packaging/teas.icns" "$SET"

# Windows: an .ico whose entries are the PNGs themselves (supported since Vista).
python3 -I - "$OUT" "$ROOT/packaging/teas.ico" <<'PY'
import struct, sys
src, dst = sys.argv[1], sys.argv[2]
sizes = [16, 24, 32, 48, 64, 128, 256]
data = [open(f"{src}/teas-{s}.png", "rb").read() for s in sizes]
offset = 6 + 16 * len(sizes)
out = struct.pack("<HHH", 0, 1, len(sizes))
for s, d in zip(sizes, data):
    out += struct.pack("<BBBBHHII", s % 256, s % 256, 0, 0, 1, 32, len(d), offset)
    offset += len(d)
open(dst, "wb").write(out + b"".join(data))
PY

echo "Wrote $OUT, packaging/teas.icns and packaging/teas.ico"
