# Janus Icon Bundle

Canonical icon package for Janus. Sources live in `svg/`; built raster assets
are produced into the repository `dist/` directory by `scripts/build-icons.sh`.

Preserve the exact hex palette and the dual-profile ("two faces") mark when
regenerating assets. The desktop build wires `dist/icon.ico` (Windows),
`dist/icon.icns` (macOS), `dist/png/janus-512.png` and `dist/tray/*` into the
packaging config.

## Color Tokens
- Deep Midnight (background): `#0B081A`
- Electric Coral: `#FF4B72`
- Solar Amber: `#FF9900`
- Cyber Violet: `#7B2CBF`
- Radiant Aqua: `#00F5D4`

## Regenerating assets
```bash
./scripts/build-icons.sh
```
Requires ImageMagick. The macOS `.icns` step additionally requires `iconutil`
(only available on macOS).
