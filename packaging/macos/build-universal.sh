#!/usr/bin/env bash
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/../.." && pwd)"

# ── Parse VERSION from workspace Cargo.toml ──────────────────────────────────
VERSION="$(grep -m1 '^version = ' "$REPO_ROOT/Cargo.toml" | sed 's/^version = "\(.*\)"/\1/')"
if [[ -z "$VERSION" ]]; then
  echo "ERROR: Could not parse version from $REPO_ROOT/Cargo.toml" >&2
  exit 1
fi

echo "==> Building SerialBroker v${VERSION} for macOS (universal)"

# ── Target triples ───────────────────────────────────────────────────────────
TARGETS=("aarch64-apple-darwin" "x86_64-apple-darwin")
BINARIES=("serialbroker" "serialbroker-tui" "serialbroker-gui")

DIST_DIR="$REPO_ROOT/dist"
UNIVERSAL_DIR="$DIST_DIR/macos_universal"
mkdir -p "$UNIVERSAL_DIR"

# ── Build for each target ────────────────────────────────────────────────────
for target in "${TARGETS[@]}"; do
  echo "==> cargo build --release --target $target"
  cargo build --release --target "$target" --manifest-path "$REPO_ROOT/Cargo.toml"
done

# ── Combine binaries with lipo ───────────────────────────────────────────────
for bin in "${BINARIES[@]}"; do
  arm_bin="$REPO_ROOT/target/aarch64-apple-darwin/release/$bin"
  x86_bin="$REPO_ROOT/target/x86_64-apple-darwin/release/$bin"
  out_bin="$UNIVERSAL_DIR/$bin"

  if [[ ! -f "$arm_bin" ]]; then
    echo "ERROR: Missing binary $arm_bin" >&2
    exit 1
  fi
  if [[ ! -f "$x86_bin" ]]; then
    echo "ERROR: Missing binary $x86_bin" >&2
    exit 1
  fi

  echo "==> lipo -create $bin (universal)"
  lipo -create -output "$out_bin" "$arm_bin" "$x86_bin"
done

# ── Optional Apple Developer ID signing & notarization ───────────────────────
if [[ -n "${APPLE_SIGNING_IDENTITY:-}" ]]; then
  echo "==> Signing binaries with identity: $APPLE_SIGNING_IDENTITY"
  for bin in "${BINARIES[@]}"; do
    out_bin="$UNIVERSAL_DIR/$bin"
    codesign --force --options runtime --timestamp --sign "$APPLE_SIGNING_IDENTITY" "$out_bin"
    echo "    Signed: $bin"
  done

  # Package tar.gz for notarization
  SIGN_TARBALL="$DIST_DIR/serialbroker-${VERSION}-macos-universal-signed.tar.gz"
  echo "==> Creating signed tarball for notarization"
  tar -czf "$SIGN_TARBALL" -C "$UNIVERSAL_DIR" "${BINARIES[@]}"

  # Determine notarization method
  if [[ -n "${APPLE_NOTARY_PROFILE:-}" ]]; then
    echo "==> Submitting for notarization (keychain profile: $APPLE_NOTARY_PROFILE)"
    xcrun notarytool submit "$SIGN_TARBALL" --keychain-profile "$APPLE_NOTARY_PROFILE" --wait
  elif [[ -n "${APPLE_APPLE_ID:-}" && -n "${APPLE_TEAM_ID:-}" && -n "${APPLE_APP_PASSWORD:-}" ]]; then
    echo "==> Submitting for notarization (Apple ID: $APPLE_APPLE_ID)"
    xcrun notarytool submit "$SIGN_TARBALL" \
      --apple-id "$APPLE_APPLE_ID" \
      --team-id "$APPLE_TEAM_ID" \
      --password "$APPLE_APP_PASSWORD" \
      --wait
  else
    echo "WARNING: APPLE_SIGNING_IDENTITY is set but no notarization credentials found."
    echo "         Skipping notarization. Set APPLE_NOTARY_PROFILE or APPLE_APPLE_ID/APPLE_TEAM_ID/APPLE_APP_PASSWORD."
  fi
else
  echo "OSS unsigned build: skipping codesign/notarization (no APPLE_SIGNING_IDENTITY set)"
fi

# ── Create final distribution tarball ────────────────────────────────────────
TARBALL_NAME="serialbroker-${VERSION}-macos-universal.tar.gz"
TARBALL_PATH="$DIST_DIR/$TARBALL_NAME"

echo "==> Creating distribution tarball: $TARBALL_NAME"

# Stage files for tarball
STAGE_DIR="$(mktemp -d)"
trap 'rm -rf "$STAGE_DIR"' EXIT

for bin in "${BINARIES[@]}"; do
  cp "$UNIVERSAL_DIR/$bin" "$STAGE_DIR/"
done

# Copy license and notice files (search in repo root or common locations)
for doc in LICENSE-MIT LICENSE-APACHE NOTICE; do
  if [[ -f "$REPO_ROOT/$doc" ]]; then
    cp "$REPO_ROOT/$doc" "$STAGE_DIR/"
  elif [[ -f "$REPO_ROOT/licenses/$doc" ]]; then
    cp "$REPO_ROOT/licenses/$doc" "$STAGE_DIR/"
  else
    echo "WARNING: $doc not found, skipping" >&2
  fi
done

tar -czf "$TARBALL_PATH" -C "$STAGE_DIR" .

# ── Generate SHA-256 checksum ────────────────────────────────────────────────
echo "==> Generating SHA-256 checksum"
if command -v shasum &>/dev/null; then
  shasum -a 256 "$TARBALL_PATH" | awk '{print $1}' > "$DIST_DIR/${TARBALL_NAME}.sha256"
elif command -v sha256sum &>/dev/null; then
  sha256sum "$TARBALL_PATH" | awk '{print $1}' > "$DIST_DIR/${TARBALL_NAME}.sha256"
else
  echo "ERROR: Neither shasum nor sha256sum found" >&2
  exit 1
fi

echo ""
echo "==> Done!"
echo "    Tarball:  $TARBALL_PATH"
echo "    Checksum: $DIST_DIR/${TARBALL_NAME}.sha256"
echo "    Contents: $(tar -tzf "$TARBALL_PATH" | tr '\n' ' ')"
