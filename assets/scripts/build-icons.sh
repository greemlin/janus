#!/usr/bin/env bash
# Render every icon from the SVG sources. Needs rsvg-convert and Pillow.
set -euo pipefail
ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
SVG="$ROOT/assets/svg"; OUT="$ROOT/dist"
mkdir -p "$OUT/png" "$OUT/tray"
for s in 16 32 48 64 128 256 512 1024; do
  rsvg-convert -w $s -h $s "$SVG/janus-icon.svg" -o "$OUT/png/janus-$s.png"
done
cp "$OUT/png/janus-512.png" "$OUT/icon.png"
for t in idle syncing synced warning; do
  rsvg-convert -w 48 -h 48 "$SVG/tray/tray-$t.svg" -o "$OUT/tray/tray-$t.png"
done
python3 - "$OUT" <<'PY'
import sys
from PIL import Image
o = sys.argv[1]
im = Image.open(f"{o}/png/janus-1024.png").convert("RGBA")
im.save(f"{o}/icon.ico", sizes=[(s, s) for s in (16, 32, 48, 64, 128, 256)])
im.save(f"{o}/icon.icns")
PY
