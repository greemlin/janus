<div align="center">

<img src="dist/png/janus-128.png" width="96" alt="Janus"/>

# Janus

**An ultra-fast, rock-solid desktop file synchronizer.**

Two panels, like Midnight Commander. Sync them 1:1 or one-way, locally or to
another computer running Janus — with a live preview before anything is written
and safe, atomic copies.

![Janus main window](docs/screenshots/01-main.png)

</div>

<div align="center">

<img src="docs/screenshots/02-preview.png" width="48%" alt="Preview of changes before anything is written"/>
<img src="docs/screenshots/03-host.png" width="48%" alt="Host this device: pairing code and shared folders"/>

</div>

---

## What it does

Janus does exactly one thing and does it well: it compares two folders — a
**left** and a **right** panel — and makes them match, the way *you* choose.

- **Three sync modes**
  - **Update** — copy new and changed files one way. *Never deletes anything.*
  - **Mirror** — make the destination an exact copy of the source. Extras on the
    destination go to the **Recycle Bin / Trash**, never hard-deleted.
  - **Two-way** — merge both sides. Real conflicts (both sides changed) are
    **shown for you to resolve**, never silently overwritten. Deletions are only
    applied when Janus has a recorded previous state to compare against.
- **Direction is selectable** both ways (→ / ←) for one-way and mirror modes.
- **Preview everything first.** Every copy, overwrite and delete is listed before
  a single byte is written.
- **Local or remote.** The *right* panel can be a folder on this computer, a USB
  drive, a mounted network share, **or a shared folder on another computer**
  running Janus.
- **Live status.** Throughput, files/bytes done, ETA, current file and errors,
  with **pause / resume / cancel** at any time.
- **Safe by design.** Files are written to a temp file on the destination volume
  and then atomically renamed into place; modified-times are preserved. A locked
  or failed file is reported and the rest of the run continues. A scan error or a
  disconnected source is **never** interpreted as "delete everything".

## Remote sync (computer ↔ computer)

Run Janus on both computers. Each one can be a **host** (shares folders) and/or a
**client** (connects to another).

1. On the computer you want to share **from**, click **Host → Start hosting**,
   add one or more folders (each **read-only** or **writable**), and click
   **Generate pairing code**.
2. On the other computer, open the **right panel**, enter the host's
   `address:port` and the **pairing code**, and click **Connect**.
3. Pick a shared folder; its contents appear in the right panel. Compare and sync
   exactly like a local folder.

Security and efficiency are built in:

- **Mutual authentication** with a persistent per-device Ed25519 identity. The
  QUIC/TLS channel is encrypted; peer identity is pinned at the application layer
  (not via a public CA).
- **Pairing** uses single-use, time-limited codes with rate-limiting and lockout.
  Paired devices are remembered and can be **revoked** at any time.
- **Nothing is shared by default.** The host chooses each shared folder and its
  access level. Every request is permission-checked on the host, and **path
  traversal, absolute paths and symlink/junction escapes are blocked**.
- **Only differences cross the network.** Each side scans and hashes its own
  disk; interrupted transfers **resume** and are **integrity-verified** (BLAKE3).

> **How do two remote computers find each other?** Three ways, in order of
> convenience — see [docs/REMOTE.md](docs/REMOTE.md) for the full explanation:
> 1. **Same network:** automatic discovery (mDNS/Bonjour) lists nearby Janus
>    devices, so you don't type an address at all.
> 2. **Known address:** type the host's `IP:port` directly (e.g. a LAN IP, or a
>    public IP / port-forward / VPN address over the internet).
> 3. **Roadmap:** QUIC hole-punching with relay fallback (iroh-style) for
>    internet peers behind NAT without manual port-forwarding.

## Cross-platform correctness

Janus handles the messy parts of real filesystems: Windows reserved names and
illegal characters, long paths, case-insensitive collisions, and Unicode
normalization differences (e.g. macOS NFD vs. NFC).

---

## Downloads & first launch

Prebuilt, **unsigned** binaries are produced by CI for each platform
(see [Building](#building)). Because they are unsigned you'll see a one-time OS
warning:

### Windows (x64)
1. Unzip and run `janus.exe`.
2. SmartScreen may show *"Windows protected your PC."* Click **More info →
   Run anyway**. (This appears only for unsigned apps.)

### macOS (Apple Silicon)
1. Unzip and move `Janus.app` to **Applications**.
2. The first time, **right-click the app → Open → Open**, *or* run:
   ```bash
   xattr -dr com.apple.quarantine /Applications/Janus.app
   ```
   This clears Gatekeeper's quarantine flag for the unsigned app.

### Linux
Run the `janus` binary directly. Requires the usual desktop GL/X11 (or Wayland)
libraries; see [docs/BUILD.md](docs/BUILD.md) for the package list.

---

## Building

Janus is a standard Cargo workspace. With a recent stable Rust toolchain:

```bash
cargo build --release -p janus-gui    # produces target/release/janus
cargo test  --workspace               # run the full test suite
```

Full instructions, dependencies and CI details are in
[docs/BUILD.md](docs/BUILD.md). The GitHub Actions workflow in
[`.github/workflows/ci.yml`](.github/workflows/ci.yml) runs the tests and builds
Windows, macOS (Apple Silicon) and Linux artifacts on every push.

---

## Documentation

- **[docs/MANUAL.md](docs/MANUAL.md)** — complete developer manual: architecture,
  every crate and module, the wire protocol, the sync algorithms and the threat
  model.
- **[docs/REMOTE.md](docs/REMOTE.md)** — how remote discovery, pairing and
  transport work, end to end.
- **[docs/BUILD.md](docs/BUILD.md)** — building, testing, packaging and CI.
- **[docs/USER_GUIDE.md](docs/USER_GUIDE.md)** — using the app, screen by screen.

---

## Project layout

```
janus/
├─ crates/
│  ├─ janus-core     # scanning, comparison, sync planning & safe execution
│  ├─ janus-remote   # identity, pairing, permissions, protocol, transport
│  └─ janus-gui      # the egui/eframe desktop app (binary: `janus`)
├─ assets/           # icon sources (SVG) + build script
├─ dist/             # generated icons (and CI build artifacts)
├─ docs/             # manual, guides, screenshots
└─ .github/workflows # CI: test + build Windows/macOS/Linux
```

---

## License

Janus is released under the **MIT License** — free to use, modify and
distribute. It is provided **"as is", without warranty of any kind**, and the
authors accept **no liability** for any damage or data loss arising from its use.
Always keep backups of important data before running any file-sync tool. See
[LICENSE](LICENSE) for the full text.
