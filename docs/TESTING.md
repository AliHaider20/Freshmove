# Two-PC test checklist

Automated tests (`cd src-tauri; cargo test`) cover pairing, encryption, resume, corruption and
path safety on one machine. These checks need **two real Windows PCs**. Install the same build on
both (or use the portable `.exe`). Use a small test folder first, e.g. `Documents\FreshMove test`
with a few photos, a large video (>1 GB) and a folder of ~1,000 tiny text files.

Write down for each run: Windows versions, Wi-Fi or cable, size moved, time taken, result.

## 1. Connect

- [ ] New PC shows a code and an IP address; Windows Firewall asks once → **Allow** (private only).
- [ ] Old PC finds the new PC by name within a few seconds.
- [ ] Wrong code → clear "code didn't match" message. 5 wrong codes → the new PC shows a new code.
- [ ] Typing the new PC's IP address works when the list is empty.
- [ ] Both PCs show the **same** badge (color + animal).
- [ ] On a network Windows marks **Public**, both PCs show the public-network warning.

## 2. Choose and approve

- [ ] Scan finishes; sizes look right; clutter pill appears if you have `node_modules`/build folders.
- [ ] OneDrive: online-only files are counted as skipped, not downloaded.
- [ ] New PC shows the offer; **Decline** → old PC says the new PC declined; nothing was written.
- [ ] **Accept** → transfer starts.

## 3. Move

- [ ] Progress, speed and time left update smoothly; "Show details" shows the current file.
- [ ] Files open correctly on the new PC (photo, video, document).
- [ ] Same-named but different file already on the new PC → both kept (`name (2).ext`).
- [ ] Moving the same thing again → "Already there" for everything, nothing re-sent.
- [ ] A file open in another app (e.g. an Outlook `.pst`) → listed as "in use", rest of the move is fine.
- [ ] Settings: Chrome/Edge/Brave bookmarks appear after starting the browser on the new PC.

## 4. Interruptions (the important ones)

- [ ] **Stop** on the old PC mid-move → reconnect, move again → continues, large file shows resumed.
- [ ] Turn Wi-Fi off on one PC mid-large-file → error shown; reconnect → resumes, file is correct.
- [ ] Close the lid / leave both idle for 30+ min during a long move → neither PC sleeps.
- [ ] Close FreshMove on the new PC mid-move → reopen, pair again → resumes.

## 5. Apps

- [ ] New PC lists the offered apps; **Install** shows each as installing → installed / already installed.
- [ ] An app that fails shows a reason; the others still install.

## 5b. Extras

- [ ] **Add another folder…** on the old PC: the folder arrives in `Documents\FreshMove\<name>`.
- [ ] Old PC in dark mode with a custom wallpaper: the new PC switches to dark mode, takes the wallpaper and the mouse speed.
- [ ] `Documents\FreshMove\FreshMove report.txt` exists on the new PC and lists anything that didn't move.
- [ ] With FreshMove minimised, a Windows notification appears when the move finishes.
- [ ] Choosing more than the new PC's free space shows the yellow "Not enough free space" warning.

## 6. Speed (optional, for the README numbers)

| Link | Size | Files | Time | MB/s |
|---|---|---|---|---|
| Wi-Fi | | | | |
| 1 Gbps cable | | | | |
| 1,000 small files | | | | |

Report problems as GitHub issues with the Windows versions, network type and the "Not moved" list.
Security problems: see [SECURITY.md](SECURITY.md).
