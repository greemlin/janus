# Building and releasing

```bash
cargo test -p janus-core -p janus-remote
cargo build --release -p janus-gui      # target/release/janus
cargo run --release -p janus-remote --example bench -- /empty/dir
cargo run --release -p janus-remote --example soak -- /empty/dir 1200   # memory over time
```
Rust 1.82 or newer. On Linux the app needs the usual X11 or Wayland and OpenGL libraries.

| Script | Run on | Result |
|---|---|---|
| `packaging/linux.sh` | Linux | binary, tar.gz with installer |
| `packaging/windows.sh` | Linux with `mingw-w64` and `nsis` | portable .exe, installer |
| `packaging/macos.sh` | Apple Silicon Mac | .dmg, .zip |

Files land in `target/release-assets/`, each with a `.sha256`.
`assets/scripts/build-icons.sh` regenerates the icons.

## Automatic releases
Save `ci/release.yml` as `.github/workflows/release.yml` to turn it on. On every push to
`main` it tests on Windows, macOS and Linux, then builds whatever the release for the
version in `Cargo.toml` still lacks. **To ship an update:** raise `version`, run
`cargo check`, commit both files and push. Published files are never replaced.

## Updater contract
`update.rs` reads GitHub's latest release and needs these names plus `.sha256`:
`janus-windows-x64.exe`, `janus-linux-x64`, `Janus-macos-arm64.zip`. The checksum guards
against damaged downloads. It is not a signature: anyone able to publish releases in
the repository can ship an update.
