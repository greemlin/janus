#!/usr/bin/env bash
# Linux x64: raw binary (used by the updater) and a tar.gz with an installer.
set -euo pipefail
cd "$(dirname "$0")/.."
OUT=target/release-assets; mkdir -p $OUT
cargo build --release --locked -p janus-gui
cp target/release/janus $OUT/janus-linux-x64
D=$(mktemp -d)/janus; mkdir -p "$D"
cp target/release/janus dist/icon.png LICENSE "$D/"
cat > "$D/install.sh" <<'S'
#!/bin/sh
# Installs Janus for the current user only; no root needed.
set -e
cd "$(dirname "$0")"
mkdir -p "$HOME/.local/bin" "$HOME/.local/share/applications" "$HOME/.local/share/icons"
install -m755 janus "$HOME/.local/bin/janus"
install -m644 icon.png "$HOME/.local/share/icons/janus.png"
cat > "$HOME/.local/share/applications/janus.desktop" <<D
[Desktop Entry]
Type=Application
Name=Janus
Comment=Fast folder sync
Exec="$HOME/.local/bin/janus"
Icon=$HOME/.local/share/icons/janus.png
Categories=Utility;FileTools;
D
echo "Janus is installed. Open it from your applications menu."
S
chmod +x "$D/install.sh"
tar -C "$(dirname "$D")" -czf $OUT/Janus-linux-x64.tar.gz janus
(cd $OUT && for f in janus-linux-x64 Janus-linux-x64.tar.gz; do sha256sum $f > $f.sha256; done)
