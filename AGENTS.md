# Janus: orientation for developers and coding tools

Folder sync in Rust with an egui interface. Read [docs/MANUAL.md](docs/MANUAL.md) before changing behaviour.

| Path | Purpose |
|---|---|
| `crates/janus-core` | scan, compare, plan, local copy, two-way state |
| `crates/janus-remote` | identity, pairing, shares, protocol, QUIC, limits, remote sync |
| `crates/janus-gui` | the app (`app.rs`), jobs (`worker.rs`), updater, fonts, addresses |
| `crates/janus-bot` | Telegram relay, a separate server program |
| `packaging`, `ci` | installers and the release workflow |

Check a change: `cargo test --workspace` and `cargo build --release -p janus-gui`.

## Rules that must hold
1. Never delete after an incomplete scan or a failed copy.
2. Write to a temporary file, verify, then rename. Never remove the old file first.
3. Every path from another computer goes through `Shares::resolve` or `safe_join`.
4. No request is served before login; only pairing is open to strangers.
5. Never block the UI thread: jobs go in `worker.rs` and report through `Event`.
6. Changing a message in `protocol.rs` requires raising `PROTOCOL_VERSION`.
7. Draw file names through `fonts::display`.
8. In the interface never say "left" or "right"; use `side_name`.
