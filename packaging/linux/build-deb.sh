#!/usr/bin/env bash
set -euo pipefail

cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd
REPO_ROOT="$(pwd)"

SKIP_BUILD=false
CARGO_TARGET=""
DEB_ARCH=""

while [[ $# -gt 0 ]]; do
  case "$1" in
    --skip-build)
      SKIP_BUILD=true
      shift
      ;;
    --target)
      CARGO_TARGET="${2:?Missing argument for --target}"
      shift 2
      ;;
    --arch)
      DEB_ARCH="${2:?Missing argument for --arch}"
      shift 2
      ;;
    *)
      echo "Unknown option: $1" >&2
      echo "Usage: $0 [--skip-build] [--target <rust-triple>] [--arch <deb-arch>]" >&2
      exit 1
      ;;
  esac
done

VERSION="$(grep -m1 '^version = ' Cargo.toml | sed 's/^version = "\(.*\)"/\1/')"
if [[ -z "$VERSION" ]]; then
  echo "ERROR: Could not parse version from Cargo.toml" >&2
  exit 1
fi

if [[ -z "$DEB_ARCH" ]]; then
  if [[ -n "$CARGO_TARGET" ]]; then
    case "$CARGO_TARGET" in
      x86_64-*)  DEB_ARCH="amd64" ;;
      aarch64-*) DEB_ARCH="arm64" ;;
      *)         DEB_ARCH="$(dpkg --print-architecture)" ;;
    esac
  else
    case "$(uname -m)" in
      x86_64)  DEB_ARCH="amd64" ;;
      aarch64) DEB_ARCH="arm64" ;;
      *)       DEB_ARCH="$(dpkg --print-architecture)" ;;
    esac
  fi
fi

if [[ -n "$CARGO_TARGET" ]]; then
  BIN_DIR="$REPO_ROOT/target/$CARGO_TARGET/release"
else
  BIN_DIR="$REPO_ROOT/target/release"
fi

DIST_DIR="$REPO_ROOT/dist"
STAGING_DIR="$DIST_DIR/deb_staging_${DEB_ARCH}"
OUT_DEB="$DIST_DIR/serialbroker_${VERSION}_${DEB_ARCH}.deb"

if [[ "$SKIP_BUILD" == false ]]; then
  echo "==> Building release binaries (serialbroker, serialbroker-tui, serialbroker-gui)..."
  if [[ -n "$CARGO_TARGET" ]]; then
    cargo build --release --target "$CARGO_TARGET" -p broker-cli -p broker-tui -p broker-gui
  else
    cargo build --release -p broker-cli -p broker-tui -p broker-gui
  fi
fi

for bin in serialbroker serialbroker-tui serialbroker-gui; do
  if [[ ! -f "$BIN_DIR/$bin" ]]; then
    echo "ERROR: Missing compiled binary: $BIN_DIR/$bin" >&2
    exit 1
  fi
done

echo "==> Preparing Debian staging directory ($DEB_ARCH)..."
rm -rf "$STAGING_DIR"
mkdir -p \
  "$STAGING_DIR/DEBIAN" \
  "$STAGING_DIR/usr/bin" \
  "$STAGING_DIR/usr/share/applications" \
  "$STAGING_DIR/usr/share/icons/hicolor/scalable/apps" \
  "$STAGING_DIR/usr/lib/udev/rules.d" \
  "$STAGING_DIR/usr/share/man/man1" \
  "$STAGING_DIR/usr/share/doc/serialbroker"

install -m 0755 "$BIN_DIR/serialbroker"     "$STAGING_DIR/usr/bin/serialbroker"
install -m 0755 "$BIN_DIR/serialbroker-tui" "$STAGING_DIR/usr/bin/serialbroker-tui"
install -m 0755 "$BIN_DIR/serialbroker-gui" "$STAGING_DIR/usr/bin/serialbroker-gui"

install -m 0644 "$REPO_ROOT/packaging/linux/serialbroker.desktop" "$STAGING_DIR/usr/share/applications/serialbroker.desktop"
install -m 0644 "$REPO_ROOT/packaging/linux/serialbroker.svg"     "$STAGING_DIR/usr/share/icons/hicolor/scalable/apps/serialbroker.svg"
install -m 0644 "$REPO_ROOT/packaging/linux/70-serialbroker.rules" "$STAGING_DIR/usr/lib/udev/rules.d/70-serialbroker.rules"

for page in serialbroker.1 serialbroker-tui.1 serialbroker-gui.1; do
  gzip -9nc "$REPO_ROOT/packaging/linux/man/$page" > "$STAGING_DIR/usr/share/man/man1/${page}.gz"
  chmod 0644 "$STAGING_DIR/usr/share/man/man1/${page}.gz"
done

if [[ -f "$REPO_ROOT/debian/copyright" ]]; then
  install -m 0644 "$REPO_ROOT/debian/copyright" "$STAGING_DIR/usr/share/doc/serialbroker/copyright"
fi
if [[ -f "$REPO_ROOT/debian/changelog" ]]; then
  gzip -9nc "$REPO_ROOT/debian/changelog" > "$STAGING_DIR/usr/share/doc/serialbroker/changelog.Debian.gz"
  chmod 0644 "$STAGING_DIR/usr/share/doc/serialbroker/changelog.Debian.gz"
fi
if [[ -f "$REPO_ROOT/NOTICE" ]]; then
  install -m 0644 "$REPO_ROOT/NOTICE" "$STAGING_DIR/usr/share/doc/serialbroker/NOTICE"
fi

# Compute shared library dependencies automatically on native builds
HOST_ARCH="$(dpkg --print-architecture 2>/dev/null || echo "")"
DEPENDS_LINE="libc6, libudev1"
if [[ "$DEB_ARCH" == "$HOST_ARCH" ]] && command -v dpkg-shlibdeps >/dev/null 2>&1 && [[ -f "$REPO_ROOT/debian/control" ]]; then
  SHLIBS_OUT="$(dpkg-shlibdeps -O \
    "$STAGING_DIR/usr/bin/serialbroker" \
    "$STAGING_DIR/usr/bin/serialbroker-tui" \
    "$STAGING_DIR/usr/bin/serialbroker-gui" 2>/dev/null || true)"
  SHLIBS_VAL="$(echo "$SHLIBS_OUT" | sed -n 's/^shlibs:Depends=//p')"
  if [[ -n "$SHLIBS_VAL" ]]; then
    DEPENDS_LINE="$SHLIBS_VAL"
    if [[ "$DEPENDS_LINE" != *"libudev1"* ]]; then
      DEPENDS_LINE="${DEPENDS_LINE}, libudev1"
    fi
  fi
fi

INSTALLED_SIZE="$(du -sk --exclude="$STAGING_DIR/DEBIAN" "$STAGING_DIR" | cut -f1)"

cat > "$STAGING_DIR/DEBIAN/control" <<EOF
Package: serialbroker
Version: ${VERSION}-1
Architecture: ${DEB_ARCH}
Maintainer: MaoNB <nguyenbamao1999@gmail.com>
Homepage: https://github.com/maonb/SerialBroker
Section: utils
Priority: optional
Installed-Size: ${INSTALLED_SIZE}
Depends: ${DEPENDS_LINE}
Recommends: libgl1 | libegl1, libx11-6 | libwayland-client0, libxkbcommon0
Description: Cross-platform high-throughput UART/Serial port multiplexer
 SerialBroker lets multiple consumers (humans, scripts, and AI agents) read
 and write a single physical UART/Serial port simultaneously with RAII
 termios recovery and clean SIGKILL teardown.
 .
 Includes the CLI (serialbroker), TUI dashboard (serialbroker-tui), Desktop
 GUI application (serialbroker-gui), manpages, desktop menu entry, and udev
 rules for non-root USB-to-UART access.
EOF

cat > "$STAGING_DIR/DEBIAN/postinst" <<'EOF'
#!/bin/sh
set -e

case "$1" in
  configure)
    if command -v udevadm >/dev/null 2>&1; then
      udevadm control --reload-rules >/dev/null 2>&1 || true
      udevadm trigger --subsystem-match=tty >/dev/null 2>&1 || true
    fi
    if command -v update-desktop-database >/dev/null 2>&1; then
      update-desktop-database -q /usr/share/applications >/dev/null 2>&1 || true
    fi
    if command -v gtk-update-icon-cache >/dev/null 2>&1; then
      gtk-update-icon-cache -q -f -t /usr/share/icons/hicolor >/dev/null 2>&1 || true
    fi
    ;;
esac

exit 0
EOF
chmod 0755 "$STAGING_DIR/DEBIAN/postinst"

cat > "$STAGING_DIR/DEBIAN/postrm" <<'EOF'
#!/bin/sh
set -e

case "$1" in
  remove|purge)
    if command -v udevadm >/dev/null 2>&1; then
      udevadm control --reload-rules >/dev/null 2>&1 || true
    fi
    if command -v update-desktop-database >/dev/null 2>&1; then
      update-desktop-database -q /usr/share/applications >/dev/null 2>&1 || true
    fi
    if command -v gtk-update-icon-cache >/dev/null 2>&1; then
      gtk-update-icon-cache -q -f -t /usr/share/icons/hicolor >/dev/null 2>&1 || true
    fi
    ;;
esac

exit 0
EOF
chmod 0755 "$STAGING_DIR/DEBIAN/postrm"

# Normalize directory permissions per Debian Policy (immune to host umask)
find "$STAGING_DIR" -type d -exec chmod 0755 {} +
chmod 0644 "$STAGING_DIR/DEBIAN/control"

# Generate md5sums per Debian Policy
(cd "$STAGING_DIR" && find usr -type f -print0 | sort -z | xargs -0 md5sum) > "$STAGING_DIR/DEBIAN/md5sums"
chmod 0644 "$STAGING_DIR/DEBIAN/md5sums"

echo "==> Building .deb package..."
mkdir -p "$DIST_DIR"
dpkg-deb --build --root-owner-group "$STAGING_DIR" "$OUT_DEB"

echo "==> Generating SHA-256 checksum..."
DEB_BASENAME="$(basename "$OUT_DEB")"
(cd "$DIST_DIR" && sha256sum "$DEB_BASENAME" > "${DEB_BASENAME}.sha256")

rm -rf "$STAGING_DIR"

if command -v lintian >/dev/null 2>&1; then
  echo "==> Running lintian check..."
  lintian "$OUT_DEB" || true
fi

FILE_SIZE="$(du -h "$OUT_DEB" | cut -f1)"
echo ""
echo "==> Build complete!"
echo "    Package: $OUT_DEB"
echo "    Size:    $FILE_SIZE"
