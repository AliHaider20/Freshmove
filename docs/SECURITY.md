# Security Policy

Security is FreshMove's first priority.

## Reporting a vulnerability

Please **don't open a public issue** for security problems (for example a pairing bypass, an
encryption flaw, path traversal, a symlink escape, or command injection during app restore).

Report it privately through GitHub **Security → Report a vulnerability**, with steps to reproduce
and your Windows version. FreshMove is pre-1.0; fixes land on `main` and in the next release.

## Threat model

FreshMove assumes the local network is **hostile**: other devices can see, block, change or inject
traffic, and can pretend to be a FreshMove PC. It assumes both PCs themselves are trustworthy to
their owner.

| Threat | Defence | Where |
|---|---|---|
| Eavesdropping on files | TLS 1.3 only, AES-GCM / ChaCha20 via `aws-lc-rs`, fresh cert per session | `transport` |
| Fake receiver / man-in-the-middle | SPAKE2 on the 6-digit code; both sides prove the key **and** the TLS exporter value (RFC 5705), so a relayed session fails | `pairing` |
| Guessing the code | Code never sent; SPAKE2 prevents offline guessing; one attempt at a time; new code after 5 failures | `pairing` |
| Unwanted files pushed to the new PC | Receiver must approve the offer first; nothing is written before | `transfer::network` |
| Writing outside allowed folders | Sender sends root ids, receiver maps them to its own known folders; every path validated (no `..`, prefixes, ADS, reserved names, trailing dots); never follows symlinks or junctions | `scanner::destination_for`, `applier::path_guard` |
| Planting files in app profiles | A single-file root (e.g. `Bookmarks`) may contain exactly that one plain file | `transfer::network` |
| Overwriting data | Never overwrites: identical files are skipped, different ones are kept side by side | `transfer::engine` |
| Corrupted or tampered data | BLAKE3 per file; large files land in `.freshmove.part` and are renamed only after verifying | `transfer` |
| Command injection via app ids | Ids validated (`[A-Za-z0-9][A-Za-z0-9._+-]*`, ≤128), source must be `winget`/`msstore`, argv only (no shell); only apps from the accepted move | `applier::winget`, `ipc::session` |
| Oversized messages / memory exhaustion | Control frames capped at 64 MiB; small-file buffers capped at 256 KiB | `transport`, `transfer::network` |
| Public Wi-Fi | Warning on Windows "Public" network profile | `netcheck` |

## Not defended (by design or not yet)

- Discovery replies are unauthenticated. They only say where to connect; pairing proves identity.
- Malware already running on either PC.
- Someone who can see the code on the new PC's screen and race you to type it.
- Release builds aren't code-signed yet; verify downloads with `SHA256SUMS.txt`.

## No telemetry

FreshMove never uploads files, file names or analytics. The only internet access is `winget`
downloading the apps you chose to reinstall.
