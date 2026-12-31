#!/usr/bin/env bash
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
OUT_DIR="$ROOT_DIR/dist"
ICONSET_DIR="$OUT_DIR/icon.iconset"

mkdir -p "$OUT_DIR/png" "$OUT_DIR/tray" "$ICONSET_DIR"

# Requires ImageMagick (`magick`) or Inkscape + png2icns / iconutil (macOS)
for size in 16 32 48 64 128 256 512 1024; do
  magick -background none -density 384 "$ROOT_DIR/svg/janus-icon.svg" -resize "${size}x${size}" "$OUT_DIR/png/janus-${size}.png"
done

# Windows .ico
magick "$OUT_DIR/png/janus-16.png" "$OUT_DIR/png/janus-32.png" "$OUT_DIR/png/janus-48.png" "$OUT_DIR/png/janus-64.png" "$OUT_DIR/png/janus-128.png" "$OUT_DIR/png/janus-256.png" "$OUT_DIR/icon.ico"

# macOS .icns (run on macOS with iconutil)
if command -v iconutil >/dev/null 2>&1; then
  cp "$OUT_DIR/png/janus-16.png"   "$ICONSET_DIR/icon_16x16.png"
  cp "$OUT_DIR/png/janus-32.png"   "$ICONSET_DIR/icon_16x16@2x.png"
  cp "$OUT_DIR/png/janus-32.png"   "$ICONSET_DIR/icon_32x32.png"
  cp "$OUT_DIR/png/janus-64.png"   "$ICONSET_DIR/icon_32x32@2x.png"
  cp "$OUT_DIR/png/janus-128.png"  "$ICONSET_DIR/icon_128x128.png"
  cp "$OUT_DIR/png/janus-256.png"  "$ICONSET_DIR/icon_128x128@2x.png"
  cp "$OUT_DIR/png/janus-256.png"  "$ICONSET_DIR/icon_256x256.png"
  cp "$OUT_DIR/png/janus-512.png"  "$ICONSET_DIR/icon_256x256@2x.png"
  cp "$OUT_DIR/png/janus-512.png"  "$ICONSET_DIR/icon_512x512.png"
  cp "$OUT_DIR/png/janus-1024.png" "$ICONSET_DIR/icon_512x512@2x.png"
  iconutil -c icns "$ICONSET_DIR" -o "$OUT_DIR/icon.icns"
fi

# Tray PNGs (16x16, 24x24, 48x48)
for state in tray-idle tray-syncing tray-synced tray-warning; do
  magick -background none "$ROOT_DIR/svg/tray/${state}.svg" -resize 16x16 "$OUT_DIR/tray/${state}-16.png"
  magick -background none "$ROOT_DIR/svg/tray/${state}.svg" -resize 24x24 "$OUT_DIR/tray/${state}-24.png"
  magick -background none "$ROOT_DIR/svg/tray/${state}.svg" -resize 48x48 "$OUT_DIR/tray/${state}-48.png"
done

echo "Built Janus icons in $OUT_DIR"
