<div align="center">

<img src="dist/png/janus-128.png?v=021" width="96" alt="Janus"/>

# Janus

**An ultra-fast, rock-solid desktop file synchronizer.**

Two panels, like Midnight Commander. Sync them 1:1 or one-way, locally or to
another computer running Janus — with a live preview before anything is written
and safe, atomic copies.

![Janus main window](docs/screenshots/01-main.png?v=021)

</div>

<div align="center">

<img src="docs/screenshots/02-preview.png?v=021" width="48%" alt="Preview of changes before anything is written"/>
<img src="docs/screenshots/03-host.png?v=021" width="48%" alt="Host this device: pairing code and shared folders"/>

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

**Guides:** [Quick start with screenshots](docs/QUICKSTART.md) · [Developer manual](docs/MANUAL.md) · [Code orientation](AGENTS.md)

## Download

| System | Install | Other |
|---|---|---|
| Windows 10/11 (x64) | [**Janus-Setup-windows-x64.exe**](https://github.com/greemlin/janus/releases/latest/download/Janus-Setup-windows-x64.exe) | [portable .exe](https://github.com/greemlin/janus/releases/latest/download/janus-windows-x64.exe) |
| macOS 11+ (Apple Silicon) | not published yet: [build it on a Mac](docs/BUILD.md) | — |
| Linux (x64) | [**Janus-linux-x64.tar.gz**](https://github.com/greemlin/janus/releases/latest/download/Janus-linux-x64.tar.gz) | [single binary](https://github.com/greemlin/janus/releases/latest/download/janus-linux-x64) |

These links always point to the newest version. All versions, with SHA-256
checksums, are on the [releases page](https://github.com/greemlin/janus/releases).

**Updates:** Janus checks for a new version at start and every 6 hours, and shows an *Update*
button. One click downloads it, checks it and installs it.

**First launch.** Builds are not code-signed, so the system warns once:

- **Windows:** SmartScreen may say *unknown publisher*, because Janus has no paid
  signing certificate; *More info → Run anyway* continues. If your antivirus names a
  **virus** or deletes the file, do not override it: compare the file with its `.sha256`
  on the releases page and [open an issue](https://github.com/greemlin/janus/issues) with the
  name it reports.
- **Linux:** unpack, then run `./install.sh` (current user only, no root).

## Remote sync (computer ↔ computer)

1. On computer A: **Host → Start hosting**, add folders (read-only or writable),
   then **Generate pairing code**.
2. On computer B: **Remote**, type the code, and click **Connect** next to
   computer A. After the first time no code is needed.
3. Pick a shared folder. It opens in the right panel and works like a local one:
   Update, Mirror and Two-way, in both directions.

**How they find each other.** On the same network, automatically (mDNS). Over
the internet, connect by address: use a VPN such as Tailscale or WireGuard, or
forward UDP port 9777 on the host's router. Janus has no relay server and does not
get through routers by itself. Details: [docs/REMOTE.md](docs/REMOTE.md).

**Security.** All traffic is encrypted (QUIC, TLS 1.3). Both computers prove their
identity, pairing codes are single use and never sent over the network, nothing
is shared by default, and the host checks every request.

## Also included

- **Your IP address and port** in the Host window, with Copy buttons.
- **Speed limits** for upload and download ([screenshot](docs/screenshots/05-limits.png?v=021)).
- **Telegram chat** by private link (needs the relay bot running; see the manual).
- **File names in every common language** ([screenshot](docs/screenshots/07-languages.png?v=021)).

## Good to know

- Symbolic links are skipped.
- Names Windows does not allow (such as `CON` or `a:b.txt`) are reported and
  skipped on every system.
- Two names that differ only in upper/lower case are not detected as a clash.
- Keep a backup of anything important before using any sync tool.

---

## Building

Janus is a standard Cargo workspace. With a recent stable Rust toolchain:

```bash
cargo build --release -p janus-gui    # produces target/release/janus
cargo test  --workspace               # run the full test suite
```

Packaging and releases: [docs/BUILD.md](docs/BUILD.md).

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
├─ dist/             # generated icons
├─ packaging/        # installers for Windows, macOS and Linux
├─ docs/             # manual, guides, screenshots
└─ ci/release.yml    # build workflow (see docs/BUILD.md)
```

---

## License

Janus is released under the **MIT License** — free to use, modify and
distribute. It is provided **"as is", without warranty of any kind**, and the
authors accept **no liability** for any damage or data loss arising from its use.
Always keep backups of important data before running any file-sync tool. See
[LICENSE](LICENSE) for the full text.
