#!/usr/bin/env bash
# Windows x64, built on Linux with mingw-w64 and NSIS.
set -euo pipefail
cd "$(dirname "$0")/.."
OUT=target/release-assets; mkdir -p $OUT
VERSION=$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -1)
export CARGO_TARGET_X86_64_PC_WINDOWS_GNU_LINKER=x86_64-w64-mingw32-gcc CC_x86_64_pc_windows_gnu=x86_64-w64-mingw32-gcc
export RUSTFLAGS="-C target-feature=+crt-static"
cargo build --release --locked -p janus-gui --target x86_64-pc-windows-gnu
cp target/x86_64-pc-windows-gnu/release/janus.exe $OUT/janus-windows-x64.exe
makensis -V2 -DVERSION="$VERSION" packaging/windows.nsi
(cd $OUT && for f in janus-windows-x64.exe Janus-Setup-windows-x64.exe; do sha256sum $f > $f.sha256; done)
