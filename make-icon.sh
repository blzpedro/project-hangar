#!/bin/bash
# Rebuilds assets/AppIcon.icns from assets/AppIcon.png (1024×1024, transparent
# outside the rounded square; the artwork it came from is AppIcon-source.webp).
set -euo pipefail
cd "$(dirname "$0")/assets"
tmp="$(mktemp -d)"
set_dir="$tmp/AppIcon.iconset"
mkdir -p "$set_dir"
for s in 16 32 128 256 512; do
  sips -z $s $s AppIcon.png --out "$set_dir/icon_${s}x${s}.png" >/dev/null
  sips -z $((s * 2)) $((s * 2)) AppIcon.png --out "$set_dir/icon_${s}x${s}@2x.png" >/dev/null
done
iconutil -c icns "$set_dir" -o AppIcon.icns
rm -rf "$tmp"
echo "✓ assets/AppIcon.icns"
