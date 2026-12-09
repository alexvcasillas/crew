#!/usr/bin/env bash
# Compile Crew's app icon, Formation: three shapes moving together, a blue
# lead and two green followers, traced from the chosen concept. The source
# is an Icon Composer icon,
# crates/crew-app/assets/AppIcon.icon: one layer (Assets/formation.svg)
# on a near-black fill. macOS draws the rounded tile and its lighting, so
# the icon sits in the Dock like Apple's own instead of in a grey frame.
# Writes crates/crew-app/assets/Assets.car (macOS 26 and later) and
# AppIcon.icns (older macOS). Needs Xcode 26 or later for actool.
# Usage: icon.sh [repo-root]
set -euo pipefail

ROOT="${1:-$(cd "$(dirname "$0")/.." && pwd)}"
OUT="$ROOT/crates/crew-app/assets"

xcrun --find actool >/dev/null 2>&1 || {
  echo "error: actool not found (install Xcode 26 or later)" >&2
  exit 1
}

WORK="$(mktemp -d)"
trap 'rm -rf "$WORK"' EXIT

xcrun actool "$OUT/AppIcon.icon" --compile "$WORK" --platform macosx \
  --minimum-deployment-target 13.0 --app-icon AppIcon \
  --output-partial-info-plist "$WORK/partial.plist" >/dev/null
cp "$WORK/Assets.car" "$WORK/AppIcon.icns" "$OUT/"
rm -f "$OUT/AppIcon-1024.png"
echo "Wrote $OUT/Assets.car and AppIcon.icns"
