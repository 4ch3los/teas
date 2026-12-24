# Shared by the package-*.sh scripts (sourced, not run). Sets:
#
#   VERSION  the workspace version from Cargo.toml, e.g. 0.1.0 or 0.0.1-SNAPSHOT
#   NUMERIC_VERSION  VERSION without its pre-release part, e.g. 0.0.1
#   BUILD    commit count, a number that only grows (CFBundleVersion, the MSI's 4th field)
#   LABEL    VERSION when HEAD carries the tag vVERSION (a release), otherwise a preview label
#            like 0.1.0-preview.412-1a2b3c4d; used in file names and `teas --version`
#   DIST     target/dist, where the packages go
#
# Needs ROOT set to the repository root. CI must check out the full history (fetch-depth: 0)
# for BUILD to be right.

VERSION=$(sed -n 's/^version = "\(.*\)"$/\1/p' "$ROOT/Cargo.toml" | head -n 1)
[ -n "$VERSION" ] || { echo "no version in Cargo.toml" >&2; exit 1; }
# Without a pre-release part (0.0.1-SNAPSHOT → 0.0.1): MSI and the macOS bundle versions
# must be numbers.
NUMERIC_VERSION=${VERSION%%-*}
BUILD=$(git -C "$ROOT" rev-list --count HEAD 2>/dev/null || echo 0)
FULL_SHA=$(git -C "$ROOT" rev-parse HEAD 2>/dev/null || echo "")
SHA=$(git -C "$ROOT" rev-parse --short=8 HEAD 2>/dev/null || echo unknown)
if git -C "$ROOT" describe --exact-match --tags --match "v$VERSION" HEAD >/dev/null 2>&1; then
	LABEL=$VERSION
else
	LABEL="$VERSION-preview.$BUILD-$SHA"
fi
DIST="$ROOT/target/dist"
mkdir -p "$DIST"
export TEAS_BUILD_LABEL="$LABEL"
export TEAS_BUILD_COMMIT="$FULL_SHA"
echo "Packaging Teas $LABEL"
