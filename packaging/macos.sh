#!/usr/bin/env bash
# macOS Apple Silicon: Janus.app as .dmg (install) and .zip (updater). Run on a Mac.
set -euo pipefail
cd "$(dirname "$0")/.."
OUT=target/release-assets; mkdir -p $OUT
VERSION=$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -1)
export MACOSX_DEPLOYMENT_TARGET=11.0
cargo build --release --locked -p janus-gui --target aarch64-apple-darwin
S=target/dmg; rm -rf $S; A=$S/Janus.app/Contents; mkdir -p $A/MacOS $A/Resources
cp target/aarch64-apple-darwin/release/janus $A/MacOS/janus
cp dist/icon.icns $A/Resources/icon.icns
cat > $A/Info.plist <<P
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict>
<key>CFBundleName</key><string>Janus</string>
<key>CFBundleIdentifier</key><string>com.greemlin.janus</string>
<key>CFBundleExecutable</key><string>janus</string>
<key>CFBundleIconFile</key><string>icon</string>
<key>CFBundlePackageType</key><string>APPL</string>
<key>CFBundleShortVersionString</key><string>$VERSION</string>
<key>CFBundleVersion</key><string>$VERSION</string>
<key>LSMinimumSystemVersion</key><string>11.0</string>
<key>NSHighResolutionCapable</key><true/>
<key>NSLocalNetworkUsageDescription</key><string>Janus finds and connects to your other computers running Janus.</string>
<key>NSBonjourServices</key><array><string>_janus._udp</string></array>
</dict></plist>
P
codesign --force --deep --sign - $S/Janus.app
codesign --verify --deep --strict $S/Janus.app
$A/MacOS/janus --version
ditto -c -k --keepParent $S/Janus.app $OUT/Janus-macos-arm64.zip
ln -s /Applications $S/Applications
hdiutil create -volname Janus -srcfolder $S -ov -format UDZO $OUT/Janus-macos-arm64.dmg
(cd $OUT && for f in Janus-macos-arm64.zip Janus-macos-arm64.dmg; do shasum -a 256 $f > $f.sha256; done)
