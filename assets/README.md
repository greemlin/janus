# Janus Icon Bundle

Canonical icon package for Janus. Sources live in `svg/`; built raster assets
are produced into the repository `dist/` directory by `scripts/build-icons.sh`.

Preserve the exact hex palette and the dual-profile ("two faces") mark when
regenerating assets. The desktop build wires `dist/icon.ico` (Windows),
`dist/icon.icns` (macOS), `dist/png/janus-512.png` and `dist/tray/*` into the
packaging config.

## Color Tokens
- Navy (background): `#273F4F`
- Blue: `#447D9B`
- Orange: `#FE7743`
- Light grey: `#D7D7D7`

## Regenerating assets
```bash
./scripts/build-icons.sh
```
Requires `rsvg-convert` (librsvg) and Python 3 with Pillow; works on any OS.
