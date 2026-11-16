#!/bin/sh
# Render packaging/icon.svg into the icon files the packages use, and commit the results:
#
#   packaging/icons/teas-<size>.png   16 … 1024 px (Linux, and the source for the others)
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
for sizeText in args[3...] {
	let size = Int(sizeText)!
	let rep = NSBitmapImageRep(bitmapDataPlanes: nil, pixelsWide: size, pixelsHigh: size,
		bitsPerSample: 8, samplesPerPixel: 4, hasAlpha: true, isPlanar: false,
		colorSpaceName: .deviceRGB, bytesPerRow: 0, bitsPerPixel: 0)!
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
swift "$TMP/render.swift" "$SVG" "$OUT" $SIZES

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
