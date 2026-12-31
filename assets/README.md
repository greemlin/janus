# Janus Icon Bundle

Canonical icon package for Janus. Sources live in `svg/`; built raster assets
are produced into the repository `dist/` directory by `scripts/build-icons.sh`.

Preserve the exact hex palette and the dual-profile ("two faces") mark when
regenerating assets. The desktop build wires `dist/icon.ico` (Windows),
`dist/icon.icns` (macOS), `dist/png/janus-512.png` and `dist/tray/*` into the
packaging config.

## Color Tokens
- Deep Stone (background, derived from #60594D): `#1F1C17`
- Sand: `#DCBF85`
- Lime: `#DDD78D`
- Clay: `#8B635C`
- Sage: `#93A29B`

## Regenerating assets
```bash
./scripts/build-icons.sh
```
Requires `rsvg-convert` (librsvg) and Python 3 with Pillow; works on any OS.
