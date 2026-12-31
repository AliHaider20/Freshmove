# FreshMove

**Free, open-source Windows 10/11 PC-to-PC migration.** Move your files, settings and app list
straight from your old PC to your new one over your home Wi-Fi or a network cable. No cloud,
no account, no size limits, encrypted end to end.

## How it works

1. On the **new PC**, open FreshMove and click **This is my new PC**. It shows a 6-digit code.
2. On the **old PC**, click **This is my old PC**, pick the new PC from the list and type the code.
3. Check both screens show the same badge (e.g. **Blue Fox**), choose what to move, and start.
4. The new PC approves the move. When it's done, reinstall your apps with one click.

Nothing on the old PC is ever changed or deleted. Nothing on the new PC is ever overwritten:
if a different file with the same name exists, both are kept.

## What moves

| | |
|---|---|
| **Folders** | Desktop, Documents, Downloads, Pictures, Videos, Music (OneDrive-redirected folders too), plus any folder you add by hand (it lands in `Documents\FreshMove\<name>` on the new PC) |
| **Settings** | Chrome / Edge / Brave bookmarks (every profile), Firefox bookmark backups, VS Code settings, Git config, game saves, SSH keys (opt-in) |
| **Windows look** | Desktop wallpaper, light/dark mode, mouse pointer speed |
| **Apps** | Everything Windows Package Manager (winget) knows is reinstalled on the new PC; the rest becomes a copyable checklist |
| **Skipped on purpose** | Rebuildable clutter (`node_modules`, build output marked with `CACHEDIR.TAG`, Python virtualenvs, caches), OneDrive online-only files, saved browser passwords (Windows locks them to the old PC) |

## Security

- **Encrypted:** TLS 1.3 only (`rustls` + `aws-lc-rs`) with a fresh certificate per session.
- **Paired, not trusted:** the 6-digit code runs through SPAKE2, so it never crosses the network and
  can't be guessed offline. Pairing is bound to the exact TLS session (RFC 5705 exporter), which
  defeats a man-in-the-middle. 5 wrong codes → a new code.
- **Approve first:** the new PC sees what's coming and must accept before any file arrives.
- **Safe placement:** the old PC sends only labels like `folder:desktop`; the new PC decides where they
  go. Every path is checked (no `..`, drive letters, `CON`/`NUL`, alternate data streams, symlinks or junctions).
- **Verified:** every file is checked with BLAKE3; damaged files are thrown away, never kept.
- **Safe app installs:** package ids are validated and passed straight to `winget` (no shell); only apps
  in the accepted move can be installed.
- **Private networks:** FreshMove warns on Windows "Public" networks. No telemetry, no cloud.

See [docs/SECURITY.md](docs/SECURITY.md) for the threat model and how to report a vulnerability.

## Speed

Large files stream at line rate in 1 MiB chunks; small files are read in parallel and sent
back-to-back without waiting for each one. Rough times for 100 GB: ~15 min on 1 Gbps Ethernet,
~25–50 min on good Wi-Fi 5/6. Interrupted moves resume where they stopped.

## Download

Get the installer (`.exe`), the `.msi`, or the portable `.exe` from the
[Releases](../../releases) page and check it against `SHA256SUMS.txt`:

```powershell
Get-FileHash .\FreshMove_0.1.0_x64-setup.exe -Algorithm SHA256
```

Builds aren't code-signed yet, so Windows SmartScreen may say "Windows protected your PC":
click **More info → Run anyway**. On first use, allow FreshMove through Windows Firewall on
**private** networks.

## Build from source

Needs Windows 10/11, [Rust](https://rustup.rs) 1.97+, Node.js 20+, Visual Studio C++ Build Tools and CMake.

```powershell
npm ci
npm run tauri dev      # run
npm run tauri build    # installers in src-tauri\target\release\bundle
cd src-tauri; cargo test
```

## Project layout

A standard [Tauri](https://tauri.app) app: two programs bundled into one `.exe`.

```
src/                 What you see: the screens (TypeScript + React)
  screens/           Old PC and New PC flows
  components/        Shared UI: buttons, progress bar, summary
  lib/ipc.ts         Typed bridge to the Rust side
src-tauri/           The engine (Rust): everything touching files or the network
  src/pairing/       6-digit code + SPAKE2, bound to the TLS session
  src/transport/     TLS 1.3 connection and message framing
  src/discovery/     Finding the other PC on the network
  src/scanner/       What's on this PC: folders, settings, apps
  src/transfer/      Sending, verifying and resuming files
  src/applier/       Safe file placement and winget installs
  src/ipc/           The commands the UI may call (its only way in)
docs/                Plan, security threat model, two-PC test checklist
```

The UI can't touch files or the network itself; it can only call the commands in `src-tauri/src/ipc`.

## Known limits (v0.1)

- Discovery uses UDP broadcast on the main network adapter; with VPN/Hyper-V adapters you may need to
  type the new PC's IP address (shown on its screen). Wi-Fi with "AP isolation" blocks all PC-to-PC
  traffic: use a cable or phone hotspot.
- Bookmarks from extra browser profiles land in the same profile on the new PC only if it already exists there (create the profile first); otherwise in `Documents\FreshMove settings`. Browser extensions aren't copied.
- Only the old PC can stop a move once it has started.

Architecture and roadmap: [docs/PLAN.md](docs/PLAN.md). Two-PC test checklist: [docs/TESTING.md](docs/TESTING.md). Releasing, winget and code signing: [docs/RELEASING.md](docs/RELEASING.md).

## License

[Apache License 2.0](LICENSE)
