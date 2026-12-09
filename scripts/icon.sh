#!/usr/bin/env bash
# Render Crew's app icon, Formation: three shapes moving together, on a
# dark rounded tile on the macOS icon grid (1024 px canvas,
# 824 px tile, 100 px inset, 185 px radius).
# Writes crates/crew-app/assets/AppIcon-1024.png and AppIcon.icns.
# Needs rsvg-convert (brew install librsvg), sips and iconutil.
# Usage: icon.sh [repo-root]
set -euo pipefail

ROOT="${1:-$(cd "$(dirname "$0")/.." && pwd)}"
OUT="$ROOT/crates/crew-app/assets"

for tool in rsvg-convert sips iconutil; do
  command -v "$tool" >/dev/null || {
    echo "error: $tool not found (rsvg-convert: brew install librsvg)" >&2
    exit 1
  }
done

WORK="$(mktemp -d)"
trap 'rm -rf "$WORK"' EXIT

# Three rounded parallelograms moving together as a crew: a blue lead
# and two green followers.
cat > "$WORK/icon.svg" <<'SVG'
<svg xmlns="http://www.w3.org/2000/svg" width="1024" height="1024" viewBox="0 0 1024 1024">
  <rect x="103" y="103" width="818" height="818" rx="182" fill="#0a0a0a"/>
  <g stroke-width="28" stroke-linejoin="round">
    <path d="M327 461 L477 461 L406 587 L255 587 Z" fill="#62c073" stroke="#62c073"/>
    <path d="M590 347 L769 347 L709 486 L531 486 Z" fill="#52a8ff" stroke="#52a8ff"/>
    <path d="M523 544 L666 544 L587 677 L440 677 Z" fill="#62c073" stroke="#62c073"/>
  </g>
</svg>
SVG

mkdir -p "$OUT"
rsvg-convert -w 1024 -h 1024 "$WORK/icon.svg" -o "$OUT/AppIcon-1024.png"

SET="$WORK/AppIcon.iconset"
mkdir "$SET"
for size in 16 32 128 256 512; do
  sips -z "$size" "$size" "$OUT/AppIcon-1024.png" --out "$SET/icon_${size}x${size}.png" >/dev/null
  sips -z "$((size * 2))" "$((size * 2))" "$OUT/AppIcon-1024.png" --out "$SET/icon_${size}x${size}@2x.png" >/dev/null
done
iconutil -c icns "$SET" -o "$OUT/AppIcon.icns"
echo "Wrote $OUT/AppIcon-1024.png and AppIcon.icns"
