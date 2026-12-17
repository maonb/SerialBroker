#!/usr/bin/env bash
set -euo pipefail

REPO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
cd "$REPO_ROOT"

VERSION="$(awk -F'"' '/^version = / { print $2; exit }' Cargo.toml)"
ARCH="$(uname -m)"
DIST_DIR="$REPO_ROOT/dist"
APPDIR="$DIST_DIR/SerialBroker.AppDir"

SKIP_BUILD=0
for arg in "$@"; do
  case "$arg" in
    --skip-build) SKIP_BUILD=1 ;;
    *)
      echo "Unknown option: $arg" >&2
      exit 2
      ;;
  esac
done

if [[ "$SKIP_BUILD" -eq 0 ]]; then
  cargo build --release -p broker-cli -p broker-tui -p broker-gui
fi

rm -rf "$APPDIR"
mkdir -p "$APPDIR/usr/bin" "$APPDIR/usr/share/applications" "$APPDIR/usr/share/icons/hicolor/scalable/apps" "$APPDIR/usr/share/doc/serialbroker"

install -m 0755 target/release/broker-cli "$APPDIR/usr/bin/broker-cli"
install -m 0755 target/release/broker-tui "$APPDIR/usr/bin/broker-tui"
install -m 0755 target/release/broker-gui "$APPDIR/usr/bin/broker-gui"
install -m 0644 LICENSE-MIT LICENSE-APACHE NOTICE "$APPDIR/usr/share/doc/serialbroker/"
install -m 0644 packaging/linux/99-serialbroker.rules "$APPDIR/usr/share/doc/serialbroker/"
install -m 0644 packaging/linux/serialbroker.svg "$APPDIR/serialbroker.svg"
install -m 0644 packaging/linux/serialbroker.svg "$APPDIR/usr/share/icons/hicolor/scalable/apps/serialbroker.svg"

cat > "$APPDIR/serialbroker.desktop" <<'EOF'
[Desktop Entry]
Type=Application
Name=SerialBroker
Comment=Cross-platform high-throughput serial port multiplexer
Exec=broker-gui
Icon=serialbroker
Terminal=false
Categories=Development;Utility;
StartupWMClass=serialbroker
EOF
cp "$APPDIR/serialbroker.desktop" "$APPDIR/usr/share/applications/serialbroker.desktop"

cat > "$APPDIR/AppRun" <<'EOF'
#!/usr/bin/env bash
HERE="$(dirname "$(readlink -f "$0")")"
exec "$HERE/usr/bin/broker-gui" "$@"
EOF
chmod 0755 "$APPDIR/AppRun"

if command -v appimagetool >/dev/null 2>&1; then
  OUT_APPIMAGE="$DIST_DIR/SerialBroker-${VERSION}-${ARCH}.AppImage"
  appimagetool "$APPDIR" "$OUT_APPIMAGE"
  sha256sum "$OUT_APPIMAGE" > "${OUT_APPIMAGE}.sha256"
  echo "Built AppImage: $OUT_APPIMAGE"
else
  OUT_TAR="$DIST_DIR/serialbroker-appdir-${VERSION}-${ARCH}.tar.gz"
  tar -C "$DIST_DIR" -czf "$OUT_TAR" "SerialBroker.AppDir"
  sha256sum "$OUT_TAR" > "${OUT_TAR}.sha256"
  echo "appimagetool not found; packaged AppDir tarball: $OUT_TAR"
fi
