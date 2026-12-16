#!/usr/bin/env bash
# Build Crew.app for local use: {target}/bundle/Crew.app, where {target} is
# $CARGO_TARGET_DIR when set, else target/ in the repo.
#
# Contents/MacOS holds the app (crew-app) and the binaries it runs: crewd,
# crew-mcp and crew. The bundle is ad-hoc signed; it isn't notarised. The
# icon comes from crates/crew-app/assets/AppIcon.icon, compiled by
# scripts/icon.sh into Assets.car and AppIcon.icns.
# Usage: bundle.sh [--release] [repo-root], in any order
set -euo pipefail

PROFILE=debug
ROOT=
for arg in "$@"; do
  case "$arg" in
    --release) PROFILE=release ;;
    --*)
      echo "error: unknown option $arg" >&2
      exit 1
      ;;
    *) ROOT="$arg" ;;
  esac
done
ROOT="${ROOT:-$(cd "$(dirname "$0")/.." && pwd)}"

[[ "$(uname -s)" == Darwin ]] || {
  echo "error: Crew.app is macOS only" >&2
  exit 1
}

VERSION="$(sed -n 's/^version = "\(.*\)"/\1/p' "$ROOT/Cargo.toml" | head -n 1)"
[[ -n "$VERSION" ]] || {
  echo "error: workspace version not found in Cargo.toml" >&2
  exit 1
}

TARGET="${CARGO_TARGET_DIR:-$ROOT/target}"
# Cargo reads a relative CARGO_TARGET_DIR from where it runs: here.
[[ "$TARGET" == /* ]] || TARGET="$PWD/$TARGET"
# With CARGO_BUILD_TARGET set, cargo puts binaries under that triple.
OUT="$TARGET/${CARGO_BUILD_TARGET:+$CARGO_BUILD_TARGET/}$PROFILE"

ICON="$ROOT/crates/crew-app/assets/AppIcon.icns"
# The icon macOS 26 and later draw, compiled from AppIcon.icon. Older
# macOS uses AppIcon.icns.
ASSETS="$ROOT/crates/crew-app/assets/Assets.car"
for f in "$ICON" "$ASSETS"; do
  [[ -f "$f" ]] || {
    echo "error: $f not found (run scripts/icon.sh)" >&2
    exit 1
  }
done
ENTITLEMENTS="$ROOT/crates/crew-app/entitlements.plist"

BINS=(crew-app crewd crew-mcp crew)
cargo_flags=(--manifest-path "$ROOT/Cargo.toml")
for bin in "${BINS[@]}"; do
  cargo_flags+=(--bin "$bin")
done
# Debug builds have ui-control (a default feature): the window can be seen
# and driven through Crew's MCP server once "AI control" is on in Settings.
# Release builds leave it out.
[[ "$PROFILE" == release ]] && cargo_flags+=(--release --no-default-features)
cargo build --locked "${cargo_flags[@]}"

# Strings only the control code has; a release app must have none of them.
if [[ "$PROFILE" == release ]] && grep -aqE 'app-ui\.sock|CREW_UI_SOCK' "$OUT/crew-app"; then
  echo "error: the release crew-app has window-control code in it" >&2
  exit 1
fi

APP="$TARGET/bundle/Crew.app"
rm -rf "$APP"
mkdir -p "$APP/Contents/MacOS" "$APP/Contents/Resources"
for bin in "${BINS[@]}"; do
  cp "$OUT/$bin" "$APP/Contents/MacOS/$bin"
done
cp "$ICON" "$APP/Contents/Resources/AppIcon.icns"
cp "$ASSETS" "$APP/Contents/Resources/Assets.car"

cat > "$APP/Contents/Info.plist" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>CFBundleIdentifier</key>
  <string>dev.crew.app</string>
  <key>CFBundleName</key>
  <string>Crew</string>
  <key>CFBundleDisplayName</key>
  <string>Crew</string>
  <key>CFBundleExecutable</key>
  <string>crew-app</string>
  <key>CFBundleIconFile</key>
  <string>AppIcon</string>
  <key>CFBundleIconName</key>
  <string>AppIcon</string>
  <key>CFBundlePackageType</key>
  <string>APPL</string>
  <key>CFBundleShortVersionString</key>
  <string>$VERSION</string>
  <key>CFBundleVersion</key>
  <string>$VERSION</string>
  <key>CFBundleInfoDictionaryVersion</key>
  <string>6.0</string>
  <key>LSMinimumSystemVersion</key>
  <string>13.0</string>
  <key>NSHighResolutionCapable</key>
  <true/>
</dict>
</plist>
PLIST

plutil -lint "$APP/Contents/Info.plist" >/dev/null
# A Unix-socket client outside the App Sandbox needs no entitlements; the
# file is empty and kept for when signing gets stricter.
codesign --force --deep --entitlements "$ENTITLEMENTS" -s - "$APP"
echo "Built $APP ($PROFILE, $VERSION)"
