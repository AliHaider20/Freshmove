# FreshMove — Final Architecture, Security & MVP Plan

> **Product:** **FreshMove** — Free, open-source Windows 10/11 PC-to-PC migration app.  
> **Core Priorities (in order):** **1. Secure** · **2. Reliable** · **3. Fast** · **4. Effortless for everyday users.**  
> **Stack:** Tauri v2 (`tauri v2.13.1`) + Rust + React/TypeScript/Tailwind CSS.  
> **Recommended License:** Apache-2.0 (same permissive, patent-friendly license as LocalSend).

---

## 1. What We Learned From Studying Existing Projects

Instead of reinventing file transfer from scratch, we compared the real architectures of the strongest open-source tools and combined the best design from each while fixing their weak spots:

| Project | Transport & Crypto | Integrity & Resume | What We **Keep** | What We **Fix / Upgrade** |
| --- | --- | --- | --- | --- |
| **[LocalSend](https://github.com/localsend/localsend)** (`localsend/protocol`) | UDP multicast (`224.0.0.167:53317`) + HTTPS REST, self-signed TLS cert fingerprint, optional PIN | Chunked HTTP streaming, cancel endpoint; no verified Merkle resume | Simple serverless LAN discovery, `prepare-upload` manifest approval before sending bytes | LocalSend relies on unencrypted discovery fingerprints + static optional PIN (TOFU race window). We upgrade to **SPAKE2 bound to both peers' TLS 1.3 cert fingerprints** + **5-attempt lockout**. |
| **[Iroh](https://github.com/n0-computer/iroh) / [sendme](https://github.com/n0-computer/sendme)** (`iroh-blobs`) | QUIC (`noq`) + TLS 1.3 keyed by node public key, mDNS LAN discovery + UDP hole-punching + encrypted relay fallback | **BLAKE3 Merkle-tree verified streaming (`bao-tree`)** + verifiable range-request resume + `HashSeq` collections | **BLAKE3 + `bao-tree` verified streaming** for instant mid-file corruption detection & verified resume; **Iroh** as our v2 internet transport | Userspace QUIC on Windows hits default UDP buffer limits and lacks Linux GSO/GRO offloads — for v1 **LAN-only**, kernel **TCP + TLS 1.3** delivers line-rate speed with lower CPU. |
| **[croc](https://github.com/schollz/croc)** | UDP broadcast LAN check + TCP relay fallback, PAKE (`curve25519`) + AES-GCM (encrypts metadata too) | Chunked multiplexing + resume + hashing | **Short-code PAKE** (no offline cracking of the pairing code, encrypts filenames/sizes too) | Replace custom AEAD framing with battle-tested **TLS 1.3 (`rustls`)** + **SPAKE2** channel binding; keep it strictly LAN in v1 with no external server. |
| **[Flying Carpet](https://github.com/spieglt/FlyingCarpet)** | Ad-hoc Wi-Fi / LAN TCP, Rust core + **Noise (`NNpsk0`)** + PBKDF2-HMAC-SHA256, prologue-bound manifest | TCP frame chunking | Binding transfer metadata/manifest into the authenticated handshake | Use **TLS 1.3 + SPAKE2** + **standard Private Wi-Fi/Ethernet** (no finicky ad-hoc hotspot drivers on Windows) + add **app/settings migration**. |
| **[quic-send](https://github.com/maxomatic458/quic-send) / [rust-quickshare](https://github.com/VP859/rust-quickshare)** | Rust `quinn` (QUIC) + `rustls` TLS 1.3 + UDP hole punching | BLAKE3 chunk hashes + resume bitmap | Pure-Rust, memory-safe pipeline + resumable chunk bitmap | Same Windows UDP caveat: reserve QUIC/`iroh` for v2 cross-network transfers where NAT traversal matters. |

### Why **TCP + TLS 1.3 (`rustls` + `aws-lc-rs`)** Wins for v1 Windows LAN (and **Iroh** for v2)

On a **Windows LAN** (1 Gbps / 2.5GbE / Wi-Fi 6):
- **Kernel TCP + `rustls` TLS 1.3 (`aws-lc-rs`)** naturally saturates line rate (**~930–940 Mbps on 1 Gbps**) with **lower CPU usage** thanks to Windows kernel networking and NIC hardware offloads (LSO, RSC, checksum offloading). `aws-lc-rs` leverages **AES-NI** hardware acceleration for AES-256-GCM and up-to-date AVX2/AVX-512 vectorization for ChaCha20-Poly1305 (outperforming older `ring` on Windows toolchains).
- **Userspace QUIC (`quinn`/`iroh`)** excels when crossing the **internet / NATs** (hole punching, relay fallback, connection migration), **but** on Windows it has higher userspace CPU overhead and requires tuning `SO_RCVBUF` / `SO_SNDBUF` to avoid dropping well below Gigabit speed.
- **Our architecture gets both:** Ship v1 with **TCP + `rustls` TLS 1.3** for effortless, max-speed, rock-solid LAN transfers, cleanly abstracted behind a Rust `Transport` trait so **`iroh` v1.7.0** drops in for v2 internet transfers with zero UI or scanner rewrite.

---

## 2. Final Verified Library Stack (`crates.io`)

| Purpose | Crate & Version | Why This Choice |
| --- | --- | --- |
| Desktop shell | `tauri` **`2.13.1`** | Tiny native binary, WebView2 on Windows, strict typed IPC & capability permissions |
| Async runtime | `tokio` **`1.53.3`** | Multi-threaded async I/O for decoupled disk reads, hashing, and network writes |
| Encrypted transport | `rustls` **`0.23.49`** | Memory-safe TLS 1.3 (recommended over OpenSSL) |
| Crypto provider | `aws-lc-rs` **`1.20.0`** | Actively maintained BoringSSL fork; fastest AES-256-GCM & ChaCha20-Poly1305 on Windows |
| Ephemeral certs | `rcgen` **`0.14.12`** | Generates fresh per-session self-signed X.509 cert (no CA, no leftover keys) |
| Code-based pairing | `spake2` **`0.4.0`** | Password-Authenticated Key Exchange using 6-digit code, bound to TLS cert fingerprints |
| Verified streaming | `blake3` **`1.8.9`** + `bao-tree` **`0.17.0`** | SIMD-fast Merkle-tree hashing; catches corruption within ~16 KiB & enables verified range resume |
| LAN discovery | `mdns-sd` **`0.22.1`** | Pure-Rust mDNS discovery (plus targeted UDP multicast/broadcast fallback) |
| Optional compression | `zstd` **`0.14.6`** *(or `lz4_flex` **`0.14.2`**)* | Adaptive level-1 compression **only** for compressible text/code/logs; skipped for media/archives |
| Windows APIs | `windows` | Known Folders (`SHGetKnownFolderPath`), OneDrive placeholder flags, `SetThreadExecutionState`, NTFS ACLs |
| Future v2 (WAN/NAT) | `iroh` **`1.7.0`** + `iroh-blobs` **`0.105.0`** | Drop-in QUIC + NAT hole-punching + encrypted relay fallback + mDNS local upgrade |

> **Build note for Windows:** `aws-lc-rs` builds via `aws-lc-sys` and requires **CMake** alongside **Rust (`rustup`)** and **Visual Studio C++ Build Tools** (Node `v26.13.0`, npm `11.20.0`, and Git `2.55.0` are already installed). `cargo audit` and `cargo deny` will run in CI on every commit.

---

## 3. Product Scope (v1 — Windows 10/11 Only)

### Moves Cleanly in v1
- **Personal folders & exact structure:** `Desktop`, `Documents`, `Downloads`, `Pictures`, `Videos`, `Music`, plus any custom folders.
- **Apps (clean reinstall, never broken cloning):** Scans installed apps, auto-installs supported apps cleanly via `winget`, and creates an exportable checklist + links for manual apps.
- **Safe settings & profiles:** Browser bookmarks/extensions, VS Code settings & extensions, Git/SSH/dotfiles (opt-in), and common game saves.

### Explicitly Out of Scope for v1
- Raw `Program Files` / Windows registry cloning (breaks DLLs & hardware-bound licenses).
- Permanent background daemons, cloud servers, user accounts, or telemetry.
- Internet/cross-network transfer (v2 via `iroh`).

---

## 4. Security Design (Priority #1)

### Network Trust Policy
- **Private networks only by default** (home/office Wi-Fi or Ethernet cable).
- **Public Wi-Fi is NOT recommended or targeted:** If Windows reports the active connection as a **Public** network profile, FreshMove displays a clear warning advising the user to switch to a trusted Private home Wi-Fi or direct Ethernet cable, and never opens Public-profile firewall rules automatically.
- **Why we still encrypt everything properly:** Even on a home Wi-Fi, another device (guest, roommate, compromised smart device) could share the LAN. Full TLS 1.3 + SPAKE2 guarantees safety regardless of who else is on the router.

### Threat Model & Defenses

| Threat | Defense |
| --- | --- |
| **Eavesdropping on LAN** | Mandatory **TLS 1.3** (`rustls` + `aws-lc-rs`) with fresh per-session ephemeral certs (`rcgen`). File names, sizes, manifests, and contents are all encrypted. |
| **Fake PC / active MITM** | **SPAKE2** (`spake2`) using the **6-digit one-time pairing code**, cryptographically bound to **both peers' TLS 1.3 cert SHA-256 fingerprints** (channel binding). Eliminates LocalSend's unauthenticated discovery TOFU window. |
| **Guessing the 6-digit code** | Max **5 failed attempts** per session, exponential backoff, and automatic **session termination + code rotation** (0.0005% online guess probability; offline cracking prevented by PAKE). |
| **Corrupted or tampered bytes** | **`blake3` + `bao-tree`** Merkle-tree verified streaming catches any modified byte within **~16 KiB** instead of waiting for a 50 GB file to finish. |
| **Path traversal / Zip-Slip** | Receiver ignores raw paths. Every entry uses a logical `root_id` (`desktop`, `documents`, `custom:0`, etc.) + validated relative path. Rejects `..`, drive letters, UNC paths, null bytes, NTFS Alternate Data Streams (`:`), reserved names (`CON`, `PRN`, `AUX`, `NUL`, `COM1–9`, `LPT1–9`), trailing dots/spaces, and verifies `canonical_dest.starts_with(allowed_root)`. |
| **Symlink / junction escape** | Reparse points, symlinks, and directory junctions are **never followed** during scan or write (logged and skipped safely). |
| **Command injection (`winget`)** | Never invokes `cmd.exe` or PowerShell strings. Spawns `winget.exe` directly via argv array after strict package-ID validation (`^[A-Za-z0-9._-]+$`). User explicitly checks/approves every app to install. |
| **Sensitive user files** | SSH keys & dotfiles are clearly badged and **opt-in**. Restored SSH private keys get locked down to the current Windows user's NTFS ACL only. Zero cloud uploads or telemetry. |
| **Open background ports** | Listener binds **only during an active session** and shuts down cleanly on finish, cancel, or app close. |
| **Supply-chain / binary trust** | `cargo audit` + `cargo deny` in CI, reproducible GitHub Actions builds, published SHA-256 checksums, and SignPath free OSS code signing planned for v1.0. |

### Pairing & Transfer Handshake

```mermaid
sequenceDiagram
    participant Old as Old PC (Sender)
    participant New as New PC (Receiver)
    New->>New: Check network profile (warn if Public)
    New->>New: Generate ephemeral TLS cert (rcgen) + 6-digit code
    New-->>Old: LAN discovery beacon (friendly name, port, ephemeral ID)
    Old->>New: Connect via kernel TCP + TLS 1.3 (rustls + aws-lc-rs)
    Old->>New: SPAKE2 exchange (6-digit code + both TLS cert fingerprints)
    New-->>Old: Mutual auth confirmed (max 5 tries, auto-rotate on fail)
    Old->>New: Encrypted manifest (root_ids, relative paths, sizes, BLAKE3 roots)
    New->>New: Validate paths + check free disk space (+500 MB buffer)
    New-->>Old: Accept + verified resume ranges map
    Old->>New: Stream chunks / batched small files + bao-tree proofs
    New->>New: Verify ~16 KiB groups inline -> write .freshmove.part -> atomic rename
    New-->>Old: Final ACK (moved / skipped / failed summary)
```

---

## 5. Reliability Design (Priority #2)

- **Instant corruption detection & atomic writes:** `bao-tree` verifies every ~16 KiB chunk group during transit; files write to `<name>.freshmove.part` and **atomically rename** only after full BLAKE3 root + byte-length verification.
- **Crash-proof pause & verified resume:** Local session journal (`%LOCALAPPDATA%\FreshMove\sessions\<id>.jsonl`) tracks verified chunk ranges and finished files. Dropped Wi-Fi, sleep, or closed app → reopen and click **Resume** with zero re-sent data.
- **Prevent PC sleep during transfer:** Calls Windows `SetThreadExecutionState` while actively moving data (released automatically on pause/cancel/finish).
- **Windows edge cases handled natively:**
  - Extended-length paths (`\\?\`) so paths > 260 chars never fail.
  - Known Folders (`SHGetKnownFolderPath`) so redirected folders resolve cleanly.
  - **OneDrive cloud-only detection** (`FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS` / `FILE_ATTRIBUTE_OFFLINE`) skips/flags placeholders without hanging on cloud downloads.
  - Free-space check (+500 MB safety buffer) before sending starts.
- **Fault isolation:** One locked file (e.g., open Outlook `.pst` or browser DB) retries briefly (3x over ~1.5s), records the skip with a plain-English reason, and continues transferring everything else. Offers **"Retry skipped files"** at the end.
- **Non-destructive defaults:** Old PC files are **never** modified or deleted. New PC defaults to **Skip if identical BLAKE3 hash, otherwise Keep both**.

---

## 6. Speed Design (Priority #3)

- **Kernel TCP + `aws-lc-rs` AES-256-GCM:** Saturates 1 Gbps (~930–940 Mbps) and scales smoothly to 2.5GbE with minimal CPU overhead and Windows NIC hardware offloads.
- **Small-file streaming / batching (`< 256 KB`):** Pipelines tiny files back-to-back in a single framed TLS 1.3 stream (`[file_id | size | data | blake3_hash]`) with zero per-file round-trip wait and **no temp `.zip` archive on disk**. Uses **4–8 parallel read-ahead workers** to hide Windows NTFS open latency, verifies BLAKE3 **in RAM before writing directly** (avoids `.part` + rename double-scans by Windows Defender), and flushes resume checkpoints in batches (e.g., every 100 files / 4 MB).
- **Large-file pipelined I/O (`≥ 256 KB`):** Async `tokio` streaming with `1–4 MB` chunks, `.freshmove.part` + `bao-tree` verified streaming + atomic rename, and decoupled disk-read / hash / socket-write buffers so SSD and network stay saturated concurrently.
- **Adaptive compression:** Skips already-compressed files (`.jpg`, `.png`, `.mp4`, `.mkv`, `.zip`, `.pdf`, etc.). Applies fast **`zstd` level 1** *(or `lz4_flex`)* only on compressible text/code/logs when link speed is slower than CPU compression rate.
- **Smart default exclusions:** Pre-excludes rebuildable junk (`node_modules`, temp/caches, Recycle Bin) with an easy opt-in toggle.
- **Benchmark-gated tuning:** Start with one well-pipelined TLS 1.3 connection; benchmark 1 Gbps / Wi-Fi 6 / mixed 10k-file folders and add 2–4 parallel connections only if measurements prove real gain.
- **Throttled UI events:** Progress emits at `~10 Hz` so the React UI stays responsive at peak throughput.

---

## 7. Everyday-User UX Design (Priority #4)

```mermaid
flowchart LR
    A["1. Welcome\n(Old PC / New PC)"] --> B["2. Connect\n(Pick PC + 6-digit code)"]
    B --> C["3. Choose\n(Folders, Apps, Settings)"]
    C --> D["4. Transfer\n(Speed, ETA, Pause/Resume)"]
    D --> E["5. Ready\n(Summary + Install Apps)"]
```

- **Zero jargon on main screens:** Never show *mDNS, TLS, SPAKE2, BLAKE3, bao-tree, DPAPI,* or *reparse point*. Technical details stay tucked behind an optional **"Details"** expander.
- **Honest expectations upfront:**
  - Live total size + realistic time estimate before starting (*"~42 GB · about 12–18 min on your Wi-Fi"*).
  - Plain note about **browser saved passwords** (locked to old PC by Windows security — sync or export separately).
  - Plain badge on **OneDrive cloud-only files** (sign in on new PC to access them).
- **Discovery & network troubleshooting (accurate guidance):**
  - Automatic discovery tries **mDNS (`mdns-sd`)** first, then **UDP broadcast** (helps when a router drops multicast traffic but still allows normal LAN broadcast).
  - **"Type IP address"** fallback handles cases where PCs *can* talk over TCP, just discovery packets aren't getting through (e.g., multicast filtering, separate VLANs, VPN split-tunnel).
  - **True router AP / Client Isolation** blocks *both* UDP and TCP between devices — when detected/unreachable, FreshMove gives plain-English help: *"Connect both PCs with an Ethernet cable, use a phone hotspot, or turn off AP/Client Isolation in your router."*
- **Windows Firewall guidance:** Explains the pop-up *before* it appears (*"Click Allow for Private networks"*).

---

## 8. Architecture & Repository Layout

```mermaid
flowchart TD
    UI["React + TypeScript + Tailwind\n(5-step Wizard UI)"] <-->|Typed Tauri IPC\n~10 Hz events| Core["Rust Core (src-tauri)"]
    Core --> Disc["discovery\n(mDNS + UDP broadcast + manual IP)"]
    Core --> NetCheck["netcheck\n(Private vs Public network warning)"]
    Core --> Auth["pairing\n(SPAKE2 + cert binding + 5-try lockout)"]
    Core --> Scan["scanner\n(Known Folders, OneDrive, winget, Settings)"]
    Core --> Xfer["transfer\n(Manifest, framing, bao-tree, resume journal, adaptive zstd)"]
    Core --> Apply["applier\n(Path validator, atomic writer, SSH ACLs, winget runner)"]
    Xfer --> Trait["Transport trait"]
    Trait --> Lan["v1: lan_tls (TCP + rustls + aws-lc-rs)"]
    Trait -.->|v2| Wan["v2: iroh (QUIC + NAT hole-punch + relay)"]
```

```text
File transfer/
├── src/                          # React + TypeScript + Tailwind frontend
│   ├── components/               # Accessible wizard primitives
│   ├── steps/                    # Welcome, Connect, Choose, Transfer, Ready
│   ├── lib/ipc.ts                # Strongly typed Tauri commands/events
│   └── App.tsx
├── src-tauri/
│   ├── Cargo.toml
│   ├── tauri.conf.json
│   └── src/
│       ├── main.rs
│       ├── discovery/            # mDNS + UDP broadcast fallback
│       ├── netcheck/             # Windows network profile check (Private vs Public)
│       ├── pairing/              # SPAKE2 + attempt limit + code rotation
│       ├── transport/            # Transport trait + lan_tls (v1) [iroh v2]
│       ├── scanner/              # Known Folders, OneDrive, winget, settings
│       ├── transfer/             # Manifest, framing, bao-tree, journal, zstd
│       ├── applier/              # Path validator, safe writer, ACLs, winget runner
│       └── ipc/                  # Tauri commands & throttled events
├── docs/
│   ├── PLAN.md                   # This final plan
│   ├── PROTOCOL.md               # Wire framing & state machine spec (Phase 1)
│   └── SECURITY.md               # Threat model & reporting policy (Phase 0)
├── .github/workflows/            # CI (test, clippy, cargo audit, cargo deny) + release
├── LICENSE                       # Apache-2.0
└── README.md
```

---

## 9. Phased Roadmap & Acceptance Criteria

| Phase | Scope | Done When (Acceptance Criteria) |
| --- | --- | --- |
| **Phase 0 — Setup & Skeleton** | Install Rust (`rustup`), VS C++ Build Tools, CMake; scaffold Tauri v2 + React/TS/Tailwind; add `LICENSE`, `SECURITY.md`, CI (`clippy`, `cargo audit`, `cargo deny`). | Empty FreshMove window builds, launches, and passes CI security/lint checks. |
| **Phase 1 — Discovery, Netcheck & Secure Pairing** | `netcheck` (warn on Public profile), `discovery` (`mdns-sd` + UDP broadcast + manual IP), `pairing` (`spake2` + cert-fingerprint binding + 5-try lockout), `transport::lan_tls` (`rustls` + `aws-lc-rs`), loopback dual-instance dev mode, Steps 1–2 UI. | Two instances (loopback & two LAN PCs) pair with 6-digit code; wrong code locks out after 5 tries & rotates; mismatched cert fingerprint fails hard; Public network triggers clear warning. |
| **Phase 2 — Smart Windows Scanner** | Known Folders (`\\?\` safe), custom folder picker, OneDrive placeholder detection, smart exclusions, `winget` app scan + manual checklist, safe settings detector, Step 3 UI. | Accurate counts/sizes on real Windows user profile; cloud-only files flagged without downloading; symlinks/junctions skipped cleanly. |
| **Phase 3 — Fast, Verified, Resumable Transfer Engine** | Manifest negotiation, free-space check, strict path/name validator, small-file batching, adaptive `zstd`, `blake3` + `bao-tree` verified streaming, `.freshmove.part` atomic rename, resume journal, `SetThreadExecutionState`, locked-file retry/skip, Step 4 UI. | Fault-injection suite passes: killed transfer resumes cleanly with zero re-sent bytes; single-byte tamper aborts within ~16 KiB; path traversal payloads (`..\`, `CON`, `:ADS`, symlink) rejected; locked file skips cleanly; 1 Gbps & 10k-small-file benchmarks recorded and tuned. |
| **Phase 4 — Restore & App Reinstall** | Non-destructive placement (`Skip identical / Keep both`), opt-in settings restore with SSH ACL lockdown, direct argv-only `winget.exe` runner with strict ID regex, final summary + exportable manual checklist, Step 5 UI. | Full end-to-end move succeeds across two real Windows PCs with verified hashes and cleanly reinstalled apps. |
| **Phase 5 — Public Open-Source Release** | Real-world QA checklist, firewall/SmartScreen UX polish, reproducible Windows installers (`.exe`/`.msi`), SHA-256 release checksums, README + screenshots, SignPath OSS code-signing application. | Clean fresh-PC install runs smoothly from GitHub Release with zero critical findings. |

---

## 10. Current Machine Prerequisites

| Tool | Status |
| --- | --- |
| Node.js | Installed (`v26.13.0`) |
| npm | Installed (`11.20.0`) |
| Git | Installed (`2.55.0`) |
| Rust (`rustup` / `cargo`) | **Not installed yet** — needed for Tauri v2 |
| Visual Studio C++ Build Tools | **Check / install** — needed to link Windows native binaries |
| CMake | **Check / install** — needed by `aws-lc-rs` (`aws-lc-sys`) |
| `winget` | Verify in normal desktop terminal when testing app restore |

---

## 11. Future Enhancements (Post-MVP Ideas)

Kept intentionally **out of v1** so the MVP ships fast, secure, and rock-solid — queued for v1.1 / v2+:

1. **Cross-network / internet transfers (v2)** — Plug in **`iroh` v1.7.0** (QUIC + NAT hole-punching + encrypted relay fallback + mDNS local upgrade) behind the existing `Transport` trait.
2. **"Essentials First" priority lane + parallel app install** — Transfer `Desktop`, `Documents`, bookmarks, VS Code config, and the `winget` app list in the first ~60 seconds so the new PC starts installing apps in the background while large `Photos` / `Videos` continue streaming over LAN.
3. **"Leave the Clutter Behind" smart cleanup** — Detect exact duplicate files (reusing BLAKE3 hashes), flag stale `.exe` / `.msi` installers sitting in `Downloads`, and show total savings before moving (*"Skip clutter and save 14.2 GB + 83,000 tiny files"*).
4. **"Is It Safe to Wipe My Old PC?" verification check** — Compare the old PC against everything transferred (matching hashes) and gently flag untouched folders (*"Heads up: 3.2 GB in `C:\TaxDocs` wasn't selected"*).
5. **"Feels Like Home" touches** — Optional tiny (< 5 MB) transfer of desktop wallpaper, installed fonts, and Windows light/dark theme.
6. **Visual Match Pairing** — Show a matching deterministic color + icon badge derived from the authenticated handshake alongside the 6-digit code (e.g., *Blue Fox · `482-915`*) for instant visual confirmation on both screens.
7. **Smart Speed Tip detector** — Detect large moves on slow Wi-Fi and display a plain-English estimate tip (*"Plugging an Ethernet cable into your router cuts ~38 min down to ~14 min"*).
8. **Portable single-file `.exe`** — No-install option for the old PC that the user is about to retire.
9. **"Move Receipt" (`FreshMove-Summary.html`)** — Offline, single-page summary saved to the new Desktop listing what moved, what was intentionally skipped, official download links for manual apps, and a quick reminder checklist (browser passwords, game logins, 2FA).
