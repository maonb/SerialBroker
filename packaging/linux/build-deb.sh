#!/usr/bin/env bash
set -euo pipefail

cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd
REPO_ROOT="$(pwd)"

SKIP_BUILD=false
for arg in "$@"; do
  case "$arg" in
    --skip-build) SKIP_BUILD=true ;;
    *) echo "Unknown option: $arg" >&2; exit 1 ;;
  esac
done

VERSION="$(grep -m1 '^version = ' Cargo.toml | sed 's/^version = "\(.*\)"/\1/')"
if [[ -z "$VERSION" ]]; then
  echo "ERROR: Could not parse version from Cargo.toml" >&2
  exit 1
fi

case "$(uname -m)" in
  x86_64)  DEB_ARCH="amd64" ;;
  aarch64) DEB_ARCH="arm64" ;;
  *)       DEB_ARCH="$(dpkg --print-architecture)" ;;
esac

DIST_DIR="$REPO_ROOT/dist"
STAGING_DIR="$DIST_DIR/deb_staging"
OUT_DEB="$DIST_DIR/serialbroker_${VERSION}_${DEB_ARCH}.deb"

if [[ "$SKIP_BUILD" == false ]]; then
  echo "==> Building release binaries (broker-cli, broker-tui, broker-gui)..."
  cargo build --release -p broker-cli -p broker-tui -p broker-gui
fi

echo "==> Preparing staging directory..."
rm -rf "$STAGING_DIR"
mkdir -p "$STAGING_DIR/DEBIAN"
mkdir -p "$STAGING_DIR/usr/bin"
mkdir -p "$STAGING_DIR/usr/share/applications"
mkdir -p "$STAGING_DIR/usr/share/icons/hicolor/scalable/apps"
mkdir -p "$STAGING_DIR/lib/udev/rules.d"
mkdir -p "$STAGING_DIR/usr/share/doc/serialbroker"

install -m 0755 "$REPO_ROOT/target/release/broker-cli" "$STAGING_DIR/usr/bin/broker-cli"
install -m 0755 "$REPO_ROOT/target/release/broker-tui" "$STAGING_DIR/usr/bin/broker-tui"
install -m 0755 "$REPO_ROOT/target/release/broker-gui" "$STAGING_DIR/usr/bin/broker-gui"

install -m 0644 "$REPO_ROOT/packaging/linux/serialbroker.desktop" "$STAGING_DIR/usr/share/applications/serialbroker.desktop"
install -m 0644 "$REPO_ROOT/packaging/linux/serialbroker.svg" "$STAGING_DIR/usr/share/icons/hicolor/scalable/apps/serialbroker.svg"
install -m 0644 "$REPO_ROOT/packaging/linux/99-serialbroker.rules" "$STAGING_DIR/lib/udev/rules.d/99-serialbroker.rules"

for doc in LICENSE-MIT LICENSE-APACHE NOTICE; do
  if [[ -f "$REPO_ROOT/$doc" ]]; then
    install -m 0644 "$REPO_ROOT/$doc" "$STAGING_DIR/usr/share/doc/serialbroker/$doc"
  fi
done

INSTALLED_SIZE="$(du -sk --exclude="$STAGING_DIR/DEBIAN" "$STAGING_DIR" | cut -f1)"

cat > "$STAGING_DIR/DEBIAN/control" <<EOF
Package: serialbroker
Version: $VERSION
Architecture: $DEB_ARCH
Maintainer: SerialBroker Contributors <https://github.com/maonb0/SerialBroker>
Section: utils
Priority: optional
Installed-Size: $INSTALLED_SIZE
Depends: libc6, libudev1
Recommends: libgl1 | libegl1, libx11-6 | libwayland-client0, libxkbcommon0
Description: Cross-platform high-throughput serial port multiplexer
 SerialBroker lets multiple consumers read and write a single physical UART
 port simultaneously with clean session teardown.
 .
 Includes the CLI (broker-cli), TUI dashboard (broker-tui), Desktop GUI
 application (broker-gui), desktop menu entry, and udev rules.
EOF

cat > "$STAGING_DIR/DEBIAN/postinst" <<'EOF'
#!/bin/sh
set -e
udevadm control --reload-rules >/dev/null 2>&1 || true
update-desktop-database /usr/share/applications >/dev/null 2>&1 || true
gtk-update-icon-cache -f -t /usr/share/icons/hicolor >/dev/null 2>&1 || true
EOF
chmod 0755 "$STAGING_DIR/DEBIAN/postinst"

cat > "$STAGING_DIR/DEBIAN/postrm" <<'EOF'
#!/bin/sh
set -e
udevadm control --reload-rules >/dev/null 2>&1 || true
update-desktop-database /usr/share/applications >/dev/null 2>&1 || true
gtk-update-icon-cache -f -t /usr/share/icons/hicolor >/dev/null 2>&1 || true
EOF
chmod 0755 "$STAGING_DIR/DEBIAN/postrm"

echo "==> Building .deb package..."
dpkg-deb --build --root-owner-group "$STAGING_DIR" "$OUT_DEB"

echo "==> Generating SHA-256 checksum..."
DEB_BASENAME="$(basename "$OUT_DEB")"
(cd "$DIST_DIR" && sha256sum "$DEB_BASENAME" > "${DEB_BASENAME}.sha256")

rm -rf "$STAGING_DIR"

FILE_SIZE="$(du -h "$OUT_DEB" | cut -f1)"
echo ""
echo "==> Build complete!"
echo "    Package: $OUT_DEB"
echo "    Size:    $FILE_SIZE"
