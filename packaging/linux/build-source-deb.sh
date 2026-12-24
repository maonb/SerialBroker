#!/usr/bin/env bash
# Build a Launchpad-PPA-ready Debian source package with vendored Rust crates.
# Requires: cargo, dpkg-dev, debhelper, devscripts (debuild), tar, xz-utils.
#
# Usage:
#   ./packaging/linux/build-source-deb.sh [--series noble] [--unsigned]
set -euo pipefail

cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd
REPO_ROOT="$(pwd)"

SERIES="noble"
UNSIGNED=false

while [[ $# -gt 0 ]]; do
  case "$1" in
    --series)
      SERIES="${2:?Missing argument for --series}"
      shift 2
      ;;
    --unsigned)
      UNSIGNED=true
      shift
      ;;
    *)
      echo "Unknown option: $1" >&2
      echo "Usage: $0 [--series noble|jammy|plucky] [--unsigned]" >&2
      exit 1
      ;;
  esac
done

VERSION="$(grep -m1 '^version = ' Cargo.toml | sed 's/^version = "\(.*\)"/\1/')"
OUT_DIR="$REPO_ROOT/dist/ppa"
STAGE_SRC="$OUT_DIR/serialbroker-${VERSION}"
ORIG_TAR="$OUT_DIR/serialbroker_${VERSION}.orig.tar.xz"

echo "==> Preparing vendored source tree for serialbroker ${VERSION} (${SERIES})..."
rm -rf "$OUT_DIR"
mkdir -p "$STAGE_SRC"

# Export tracked repository files (excluding debian/ for the .orig tarball)
git archive HEAD | tar -x -C "$STAGE_SRC"
rm -rf "$STAGE_SRC/debian"

echo "==> Running cargo vendor inside staging tree..."
(cd "$STAGE_SRC" && cargo vendor --locked vendor >/dev/null)

echo "==> Creating upstream orig tarball: $ORIG_TAR"
tar -C "$OUT_DIR" -cJf "$ORIG_TAR" "serialbroker-${VERSION}"

echo "==> Copying debian/ packaging directory..."
cp -a "$REPO_ROOT/debian" "$STAGE_SRC/debian"

# Adjust target Ubuntu series in changelog if needed
sed -i "1s/) unstable;/) ${SERIES};/" "$STAGE_SRC/debian/changelog"

echo "==> Building Debian source package (.dsc, .debian.tar.xz, _source.changes)..."
if [[ "$UNSIGNED" == true ]]; then
  (cd "$STAGE_SRC" && dpkg-buildpackage -S -sa -us -uc)
else
  (cd "$STAGE_SRC" && dpkg-buildpackage -S -sa)
fi

echo ""
echo "==> Source package ready in: $OUT_DIR"
ls -lh "$OUT_DIR"/serialbroker_*
echo ""
echo "To upload to a Launchpad PPA:"
echo "  dput ppa:<your-launchpad-id>/serialbroker $OUT_DIR/serialbroker_${VERSION}-1_source.changes"
