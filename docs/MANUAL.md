# Janus developer manual

## 1. Overview
A Rust workspace with three crates. UI code never touches the disk or network
directly; it starts jobs and receives events.

| Crate | Responsibility |
|---|---|
| `janus-core` | scan, compare, plan, execute locally, two-way state |
| `janus-remote` | identity, pairing, permissions, protocol, QUIC, remote execution |
| `janus-gui` | egui app, background jobs, updater |

Flow: `scan` both sides → `TreeSnapshot` → `compare::plan` → `SyncPlan` → preview →
`execute` or `execute_remote` → `ExecReport` → rescan.

## 2. janus-core
- **model.rs**: `FileEntry`, `TreeSnapshot`, `Action`, `SyncPlan`. Paths are relative, use
  `/`, and are normalized to Unicode NFC so macOS and other systems agree.
- **scan.rs**: walks the tree without following links, then hashes in parallel when Exact is on.
  `complete` is false if *anything* could not be read. Janus' own temp files are ignored.
- **compare.rs**: `plan` is the only entry point the app uses. It refuses Mirror and Two-way on
  incomplete scans. `resolve_conflict` applies the user's choice. `synced_base` builds the
  two-way memory.
- **flush.rs**: gets files onto the disk before they replace old ones. On ext4, XFS, Btrfs and F2FS
  small files share one flush; other disks, larger files and Windows flush every file alone.
- **execute.rs**: folders, then files, then deletions. 8 workers for files under 64 MB, 2 above.
- **progress.rs**: atomic counters, smoothed speed, pause and cancel.
- **state.rs**: two-way memory, one JSON file per pair of folders.
- **pathsafe.rs**: the gatekeeper for turning relative paths into real ones.

### Safe write
Temp file in the destination folder → copy → check the source did not change → set modified
time → flush to disk → copy permissions → atomic rename. The old file is never removed first.

### Two-way rules
Let P be the remembered state, holding only entries that were identical on both sides after
the last two-way run.

| Left | Right | In P | Result |
|---|---|---|---|
| changed | unchanged | yes | copy left to right |
| changed | changed | any | conflict |
| exists | missing | no | copy (new file) |
| unchanged | missing | yes | delete left, to Trash |
| changed | missing | yes | conflict |

The mirrored cases are symmetric. Failed copies and conflicts never enter P, so they can
never be mistaken for deletions. A folder is deleted only if all its contents are too.

## 3. janus-remote
- **identity.rs**: Ed25519 key pair; the public key is the device id.
- **pairing.rs**: codes, expiry, lockout, `TrustStore`.
- **permissions.rs**: `Shares::resolve` checks access, path rules and link escapes.
- **protocol.rs**: length-prefixed bincode messages, 8 MB maximum, 256 KB file chunks.
- **transport.rs**: QUIC through `quinn`, with keep-alive every 5 s.
- **session.rs**: `serve_connection` (host) and `Client`.
- **sync.rs**: `RemoteSession` (reconnects) and `execute_remote` (up to 128 streams, 4 for files of 16 MB or more).
- **limit.rs**: `Bucket` spaces chunks to a rate; all streams share it. Each side also announces its
  download limit (`GetFile.limit`, `PutReady.limit`) so the sender slows down at the source.
- **discovery.rs**: mDNS announce and watch.

### Handshake, on every stream
```
client → ClientHello   version, id, name, nonce
host   → ServerHello   id, name, nonce, signature
client → ClientAuth    signature
host   → AuthResult    ok, trusted
```
Signatures cover role, nonce, both ids and a value exported from the TLS session. The TLS
certificate is self-signed, so this binding is what stops a machine in the middle.

### Pairing
`PairStart` / `PairReply` carry SPAKE2 messages, `PairConfirm` and `PairResult` carry keyed
BLAKE3 proofs. The client trusts the host only after checking the host's proof.

### Files
`GetFile(offset)` → `FileInfo`, `FileChunk`…, `FileEnd(hash)`.
`PutFile` → `PutReady(offset)`, `FileChunk`…, `FileEnd(hash)`, `PutResult`. A refused upload
gets `PutResult` before any data is sent. After a transfer error the client drops the
stream and opens another. Change `PROTOCOL_VERSION` whenever a message changes.

### Threat model
| Threat | Protection |
|---|---|
| Eavesdropping, tampering | TLS 1.3, BLAKE3 per file |
| Impersonation, relayed login | signatures bound to the TLS session |
| Guessing the code | SPAKE2, 5 attempts, 2 minutes, single use |
| Reading outside a share | `resolve` on every request |
| Lost device | revoke, checked per request |

Not covered: a paired device with write access can change or trash files in that share.
Resource exhaustion by unknown peers on an exposed port is only partly limited. There has
been no external security audit.

## 4. janus-gui
- **app.rs**: panels, preview, host window, status bar. Row lists are prepared once per scan
  or filter change and only visible rows are drawn.
- **worker.rs**: jobs on a Tokio runtime, reporting through `Event`. Compare always rescans.
- **update.rs**: check, download, verify, replace, restart. Also `janus --update`.
- **fonts.rs**: bundled fonts cover European languages, Arabic and Hebrew; other scripts load from
  the system when a name needs them. `display` joins Arabic and orders right-to-left text. Complex
  scripts such as Hindi are readable but not perfectly shaped.
- **net.rs**: local, VPN and public addresses (public from api.ipify.org), chat link.
- **theme.rs**: palette `#FE7743 #273F4F #447D9B #D7D7D7`.

Environment variables for testing: `JANUS_PUBLIC_IP`, `JANUS_CHAT_BOT`, `JANUS_LEFT`, `JANUS_RIGHT`, `JANUS_NAME`, `JANUS_WIN_SIZE`,
`JANUS_UI_SCALE`.

### Long runs
Update check every 6 hours, address check every 30 seconds, log capped at 500 lines, at most 64
incoming connections, login messages limited to 20 seconds.

## Chat relay (janus-bot)
A chat link is `https://t.me/<bot>?start=<128-bit random room>`. The first two people who press Start
are joined, and the bot copies messages between them. It stores room membership, not messages.
Run it on an always-on server with `TELEGRAM_BOT_TOKEN` and `JANUS_BOT_STATE` set. The app reads the
bot's name from `telegram-bot.txt` on the `main` branch; without that file Chat reports that the
service cannot be reached.

## Forking
Change the repository in `update.rs` (`API`, `DOWNLOAD`) and `net.rs` (`BOT_FILE`), the name and icons in
`assets/`, and the version in `Cargo.toml`. Publish releases with the asset names in [BUILD.md](BUILD.md).
MIT license, no warranty.

## 5. Tests
Core tests cover planning and safe copying. `janus-remote/tests/integration.rs` runs two real
instances over QUIC: all modes, both directions, permissions, path escapes, pairing, revoking,
and resuming in both directions.

## 6. Known limits
No NAT traversal or relay; the remote side is always the right panel; symbolic links are
skipped; case-only name clashes are not detected; no code signing; not run on a real Windows PC or Mac yet; tray icons are
prepared but the app has no tray icon yet.
