//! Tauri commands that drive a move end to end (Step 5). Blocking work (pairing,
//! transfer, winget) runs on worker threads; the UI listens for these events:
//!
//! | event                | payload             | who      |
//! |----------------------|---------------------|----------|
//! | `pairing-code`       | new 6-digit code    | new PC   |
//! | `paired`             | `VisualMatch`       | new PC   |
//! | `offer`              | `OfferSummary`      | new PC   |
//! | `transfer-progress`  | `TransferProgress`  | both     |
//! | `transfer-finished`  | `TransferSummary`   | both     |
//! | `transfer-failed`    | message             | both     |
//! | `app-install`        | `AppInstallEvent`   | new PC   |
//! | `apps-finished`      | -                   | new PC   |

use crate::applier::winget::{self, InstallOutcome};
use crate::discovery::{self, Peer};
use crate::netcheck::{self, NetworkCategory};
use crate::pairing::{self, PairError, PairingCode, VisualMatch};
use crate::power::KeepAwake;
use crate::scanner::{self, apps::WingetPackage};
use crate::transfer::model::{SkipReason, TransferOptions, TransferProgress, TransferSummary};
use crate::transfer::network::{self, Offer};
use crate::transport::{self, TlsClientStream};
use crate::winprefs::{self, WindowsPrefs};
use serde::Serialize;
use std::collections::HashMap;
use std::net::{IpAddr, Ipv4Addr, SocketAddr, TcpListener, UdpSocket};
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};
use tauri::{AppHandle, Emitter, Manager, State};
use tauri_plugin_notification::NotificationExt;

/// Per-app state, injected by Tauri (`.manage(Session::default())`).
#[derive(Default)]
pub struct Session(Mutex<Inner>);

#[derive(Default)]
struct Inner {
    /// Old PC: paired connection waiting for `start_sending`.
    paired: Option<TlsClientStream>,
    cancel: Arc<AtomicBool>,
    /// A receive, send or install is running.
    busy: bool,
    /// New PC: where the user's accept/decline goes.
    offer_reply: Option<mpsc::Sender<bool>>,
    /// New PC: the TCP port and stop flag of the pairing listener.
    waiting: Option<(u16, Arc<AtomicBool>)>,
    /// New PC: apps the finished move offered; only these can be installed.
    received_apps: Vec<WingetPackage>,
    /// Old PC: folders the user picked by hand, as (`custom:<name>` root id, path).
    custom_roots: Vec<(String, PathBuf)>,
}

impl Session {
    fn lock(&self) -> MutexGuard<'_, Inner> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }
}

fn err(e: impl std::fmt::Display) -> String {
    e.to_string()
}

/// At most ~10 progress events a second, so the UI never floods.
#[derive(Default)]
struct Throttle(Option<Instant>);

impl Throttle {
    fn ready(&mut self) -> bool {
        let now = Instant::now();
        if self.0.is_some_and(|t| now - t < Duration::from_millis(100)) {
            return false;
        }
        self.0 = Some(now);
        true
    }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ReceiveInfo {
    pub code: String,
    pub port: u16,
    /// For the "type the IP address" fallback.
    pub ip: Option<IpAddr>,
}

/// What the new PC's user approves (the full file list stays in Rust).
#[derive(Serialize, Clone)]
#[serde(rename_all = "camelCase")]
pub struct OfferSummary {
    pub roots: Vec<String>,
    pub file_count: usize,
    pub total_bytes: u64,
    pub clutter_files_skipped: u64,
    pub clutter_bytes_skipped: u64,
    pub apps: Vec<WingetPackage>,
    pub windows: Option<WindowsPrefs>,
    /// Bytes missing on this PC's drives (0 = enough room). Files already here are
    /// skipped later, so this can overstate a resumed move: warn, don't block.
    pub space_short_by: u64,
}

impl From<&Offer> for OfferSummary {
    fn from(o: &Offer) -> Self {
        Self {
            space_short_by: space_short_by(o, free_bytes),
            roots: o.roots.iter().map(|r| r.id.clone()).collect(),
            file_count: o.files.len(),
            total_bytes: o.total_bytes,
            clutter_files_skipped: o.clutter_files_skipped,
            clutter_bytes_skipped: o.clutter_bytes_skipped,
            apps: o.apps.clone(),
            windows: o.windows.clone(),
        }
    }
}

/// A hand-picked folder, shaped like a scanner `FolderScan` for the UI.
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CustomFolder {
    pub root_id: String,
    pub label: String,
    pub path: PathBuf,
    pub in_onedrive: bool,
    pub size: scanner::SizeSummary,
}

/// `custom:<name>`, with " (2)", " (3)"… when another picked folder has the same name.
fn custom_root_id(name: &str, taken: &[(String, PathBuf)]) -> String {
    (1..)
        .map(|n| {
            if n == 1 {
                format!("custom:{name}")
            } else {
                format!("custom:{name} ({n})")
            }
        })
        .find(|id| taken.iter().all(|(t, _)| t != id))
        .expect("unbounded range")
}

#[derive(Serialize, Clone)]
#[serde(rename_all = "camelCase")]
pub struct AppInstallEvent {
    pub id: String,
    pub outcome: Option<InstallOutcome>,
}

/// Keep this much free after the move so Windows itself doesn't run dry.
const SPACE_BUFFER: u64 = 500 * 1024 * 1024;

/// Sum over destination drives of (bytes needed + buffer - free bytes), when positive.
fn space_short_by(o: &Offer, free: impl Fn(&Path) -> Option<u64>) -> u64 {
    let mut need: HashMap<PathBuf, u64> = HashMap::new();
    for f in &o.files {
        let Some(root) = o.roots.get(f.root) else {
            continue;
        };
        let Some(dest) = scanner::destination_for(&root.id, root.is_file) else {
            continue;
        };
        let drive: PathBuf = dest
            .components()
            .take_while(|c| matches!(c, Component::Prefix(_) | Component::RootDir))
            .collect();
        *need.entry(drive).or_default() += f.size;
    }
    need.iter()
        .map(|(drive, n)| free(drive).map_or(0, |f| (n + SPACE_BUFFER).saturating_sub(f)))
        .sum()
}

#[cfg(target_os = "windows")]
fn free_bytes(drive: &Path) -> Option<u64> {
    use std::os::windows::ffi::OsStrExt;
    #[link(name = "kernel32")]
    extern "system" {
        fn GetDiskFreeSpaceExW(
            dir: *const u16,
            avail: *mut u64,
            total: *mut u64,
            free: *mut u64,
        ) -> i32;
    }
    let wide: Vec<u16> = drive.as_os_str().encode_wide().chain([0]).collect();
    let mut avail = 0u64;
    // SAFETY: NUL-terminated path; out-pointers to locals; null for unused outputs.
    let ok = unsafe {
        GetDiskFreeSpaceExW(
            wide.as_ptr(),
            &mut avail,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
        )
    };
    (ok != 0).then_some(avail)
}

#[cfg(not(target_os = "windows"))]
fn free_bytes(_drive: &Path) -> Option<u64> {
    None
}

/// Windows toast, only when FreshMove isn't the window the user is looking at.
fn notify(app: &AppHandle, title: &str, body: &str) {
    let focused = app
        .get_webview_window("main")
        .and_then(|w| w.is_focused().ok())
        .unwrap_or(false);
    if !focused {
        let _ = app.notification().builder().title(title).body(body).show();
    }
}

fn finished_text(s: &TransferSummary) -> &'static str {
    if s.cancelled {
        "The move was cancelled. Start it again to continue."
    } else {
        "Your files have moved. Open FreshMove to see the summary."
    }
}

/// New PC, after a finished move: apply Windows settings and the wallpaper, then
/// write a plain-text report. Best effort: problems go into the report.
fn finish_on_new_pc(offer: &Offer, summary: &TransferSummary) {
    let mut notes = Vec::new();
    if let Some(prefs) = &offer.windows {
        let problems = winprefs::apply(prefs);
        notes.push(if problems.is_empty() {
            "Windows settings (light/dark mode, mouse speed): applied".to_string()
        } else {
            format!("Windows settings: couldn't apply {}", problems.join(", "))
        });
    }
    let wallpaper_id = "settings:wallpaper:0";
    if offer.roots.iter().any(|r| r.id == wallpaper_id) {
        // shortcut: uses the first received copy; a second move with a different wallpaper keeps the old one.
        let set = scanner::destination_for(wallpaper_id, true).is_some_and(|dir| {
            let image = dir.join("wallpaper.jpg");
            std::fs::copy(dir.join("TranscodedWallpaper"), &image).is_ok()
                && winprefs::set_wallpaper(&image)
        });
        notes.push(format!(
            "Desktop wallpaper: {}",
            if set { "set" } else { "couldn't be set" }
        ));
    }
    let Some(dir) = dirs::document_dir().map(|d| d.join("FreshMove")) else {
        return;
    };
    let _ = std::fs::create_dir_all(&dir)
        .and_then(|_| std::fs::write(dir.join(REPORT_NAME), report_text(summary, &notes)));
}

const REPORT_NAME: &str = "FreshMove report.txt";

fn report_text(s: &TransferSummary, notes: &[String]) -> String {
    let mb = |b: u64| format!("{:.1} MB", b as f64 / 1e6);
    let mut out = format!(
        "FreshMove report (latest move)\r\n\r\n\
         Moved: {} files, {}{}\r\n\
         Already here (skipped): {} files\r\n\
         Skipped for other reasons: {} files\r\n\
         Failed: {} files\r\n\
         Took: {} seconds{}\r\n",
        s.files_moved,
        mb(s.bytes_moved),
        if s.bytes_resumed > 0 {
            format!(" ({} resumed)", mb(s.bytes_resumed))
        } else {
            String::new()
        },
        s.files_skipped_identical,
        s.files_skipped_other,
        s.files_failed,
        s.elapsed_ms / 1000,
        if s.cancelled {
            "\r\nThe move was cancelled before the end."
        } else {
            ""
        },
    );
    for n in notes {
        out += &format!("{n}\r\n");
    }
    let problems: Vec<_> = s
        .skipped
        .iter()
        .filter(|i| !matches!(i.reason, SkipReason::IdenticalAlreadyPresent))
        .collect();
    if !problems.is_empty() {
        out += "\r\nFiles that didn't move:\r\n";
        for i in problems {
            let why = match &i.reason {
                SkipReason::IdenticalAlreadyPresent => "already here",
                SkipReason::AlreadyExists => "a different file with this name exists",
                SkipReason::Locked => "in use on the old PC",
                SkipReason::SymlinkOrJunction => "a shortcut-like link (not copied)",
                SkipReason::UnsafePath(_) => "unsafe file name",
                SkipReason::IoError(e) => e.as_str(),
                SkipReason::IntegrityMismatch => "arrived damaged; run the move again",
            };
            out += &format!("  {}  ({why})\r\n", i.rel_path);
        }
    }
    out
}

/// This PC's LAN address: the source address of the default route. Sends nothing.
fn local_ip() -> Option<IpAddr> {
    let s = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0)).ok()?;
    s.connect(("192.0.2.1", 9)).ok()?; // TEST-NET address, never contacted
    s.local_addr().ok().map(|a| a.ip())
}

/// "192.168.1.20" or "192.168.1.20:47820".
fn parse_address(input: &str) -> Result<SocketAddr, String> {
    let input = input.trim();
    input
        .parse::<SocketAddr>()
        .or_else(|_| {
            input
                .parse::<IpAddr>()
                .map(|ip| SocketAddr::new(ip, transport::DEFAULT_TCP_PORT))
        })
        .map_err(|_| format!("\"{input}\" is not an IP address like 192.168.1.20"))
}

#[tauri::command]
pub async fn network_category() -> Result<NetworkCategory, String> {
    tauri::async_runtime::spawn_blocking(netcheck::network_category)
        .await
        .map_err(err)
}

// ---------------------------------------------------------------- new PC

/// New PC: show a code, answer discovery and wait for the old PC.
#[tauri::command]
pub fn start_receiving(app: AppHandle, session: State<'_, Session>) -> Result<ReceiveInfo, String> {
    let mut inner = session.lock();
    if inner.busy {
        return Err("FreshMove is already busy on this PC.".into());
    }
    let listener = TcpListener::bind((Ipv4Addr::UNSPECIFIED, transport::DEFAULT_TCP_PORT))
        .or_else(|_| TcpListener::bind((Ipv4Addr::UNSPECIFIED, 0)))
        .map_err(err)?;
    let port = listener.local_addr().map_err(err)?.port();
    let mut code = PairingCode::new().map_err(err)?;
    let info = ReceiveInfo {
        code: code.code().to_string(),
        port,
        ip: local_ip(),
    };
    let cfg = transport::server_config().map_err(err)?;
    let journal_dir = app.path().app_data_dir().map_err(err)?.join("journals");
    let stop = Arc::new(AtomicBool::new(false));
    let (reply_tx, reply_rx) = mpsc::channel();
    inner.busy = true;
    inner.offer_reply = Some(reply_tx);
    inner.waiting = Some((port, stop.clone()));
    inner.received_apps.clear();
    drop(inner);

    // Discovery is best effort: if its port is taken, typing the IP still works.
    if let Ok(sock) = discovery::bind_responder() {
        let (stop, name) = (stop.clone(), super::get_system_info().friendly_name);
        std::thread::spawn(move || {
            let _ = discovery::respond(&sock, &name, port, &stop);
        });
    }

    std::thread::spawn(move || {
        let result = (|| {
            let (mut stream, visual) =
                pairing::accept_paired(&listener, cfg, &mut code, &stop, |c| {
                    let _ = app.emit("pairing-code", c);
                })?;
            stop.store(true, Ordering::Relaxed); // paired: stop answering discovery
            let _ = app.emit("paired", &visual);
            let _awake = KeepAwake::new();
            let mut throttle = Throttle::default();
            network::receive_selection(
                &mut stream,
                |r| scanner::destination_for(&r.id, r.is_file),
                &journal_dir,
                &TransferOptions::default(),
                |offer| {
                    let _ = app.emit("offer", OfferSummary::from(offer));
                    reply_rx.recv().unwrap_or(false)
                },
                |p: TransferProgress| {
                    if throttle.ready() {
                        let _ = app.emit("transfer-progress", &p);
                    }
                },
            )
        })();
        stop.store(true, Ordering::Relaxed);
        let session = app.state::<Session>();
        let mut inner = session.lock();
        inner.busy = false;
        inner.offer_reply = None;
        inner.waiting = None;
        match result {
            Ok((offer, summary)) => {
                if !summary.cancelled {
                    inner.received_apps = offer.apps.clone();
                }
                drop(inner);
                if !summary.cancelled {
                    finish_on_new_pc(&offer, &summary);
                }
                notify(&app, "FreshMove", finished_text(&summary));
                let _ = app.emit("transfer-finished", &summary);
            }
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
            Err(e) => {
                drop(inner);
                notify(
                    &app,
                    "FreshMove: move stopped",
                    "Open FreshMove to continue where it left off.",
                );
                let _ = app.emit(
                    "transfer-failed",
                    format!("The move stopped: {e}. Start it again to continue where it left off."),
                );
            }
        }
    });
    Ok(info)
}

/// New PC: the user's answer to the `offer` event.
#[tauri::command]
pub fn respond_to_offer(session: State<'_, Session>, accept: bool) -> Result<(), String> {
    let tx = session
        .lock()
        .offer_reply
        .clone()
        .ok_or("No move is waiting for an answer.")?;
    tx.send(accept).map_err(err)
}

/// New PC: stop waiting for the old PC (before pairing).
#[tauri::command]
pub fn stop_receiving(session: State<'_, Session>) {
    if let Some((port, stop)) = session.lock().waiting.clone() {
        pairing::stop_waiting(&stop, port);
    }
}

/// New PC: reinstall the chosen apps from the finished move, one by one.
#[tauri::command]
pub fn install_apps(
    app: AppHandle,
    session: State<'_, Session>,
    ids: Vec<String>,
) -> Result<(), String> {
    let mut inner = session.lock();
    if inner.busy {
        return Err("FreshMove is already busy on this PC.".into());
    }
    // Only apps the old PC offered in this move: the UI can't install arbitrary ids.
    let pkgs: Vec<WingetPackage> = inner
        .received_apps
        .iter()
        .filter(|p| ids.contains(&p.id))
        .cloned()
        .collect();
    inner.busy = true;
    drop(inner);
    std::thread::spawn(move || {
        let _awake = KeepAwake::new();
        for p in pkgs {
            let _ = app.emit(
                "app-install",
                AppInstallEvent {
                    id: p.id.clone(),
                    outcome: None,
                },
            );
            let outcome = winget::install(&p);
            let _ = app.emit(
                "app-install",
                AppInstallEvent {
                    id: p.id,
                    outcome: Some(outcome),
                },
            );
        }
        app.state::<Session>().lock().busy = false;
        notify(&app, "FreshMove", "App installs are done.");
        let _ = app.emit("apps-finished", ());
    });
    Ok(())
}

// ---------------------------------------------------------------- old PC

/// Old PC: look for new PCs waiting on this network (~1.5 s).
#[tauri::command]
pub async fn find_peers() -> Result<Vec<Peer>, String> {
    tauri::async_runtime::spawn_blocking(|| {
        discovery::discover(
            &[discovery::broadcast_target()],
            Duration::from_millis(1500),
        )
    })
    .await
    .map_err(err)?
    .map_err(err)
}

/// Old PC: connect and pair with the code shown on the new PC.
#[tauri::command]
pub async fn pair_with(
    session: State<'_, Session>,
    address: String,
    code: String,
) -> Result<VisualMatch, String> {
    let addr = parse_address(&address)?;
    let (stream, visual) =
        tauri::async_runtime::spawn_blocking(move || pairing::connect_paired(addr, &code))
            .await
            .map_err(err)?
            .map_err(|e| match e {
                PairError::WrongCode => {
                    "That code didn't match. Check the code on the new PC and try again."
                        .to_string()
                }
                PairError::Io(e) => {
                    format!("Couldn't reach the new PC ({e}). Are both PCs on the same Wi-Fi?")
                }
            })?;
    session.lock().paired = Some(stream);
    Ok(visual)
}

/// Old PC: let the user pick any folder with the Windows folder dialog. `None` = cancelled.
/// The path stays in Rust; the UI only gets an id to tick, like scanned folders.
#[tauri::command]
pub async fn pick_folder(app: AppHandle) -> Result<Option<CustomFolder>, String> {
    use tauri_plugin_dialog::DialogExt;
    let picked = tauri::async_runtime::spawn_blocking({
        let app = app.clone();
        move || {
            app.dialog()
                .file()
                .set_title("Choose a folder to move")
                .blocking_pick_folder()
        }
    })
    .await
    .map_err(err)?;
    let Some(path) = picked else { return Ok(None) };
    let path = path.into_path().map_err(err)?;
    let name = path
        .file_name()
        .and_then(|n| n.to_str())
        .filter(|n| scanner::is_plain_folder_name(n))
        .ok_or(
            "Pick a folder, not a whole drive (or rename the folder to plain letters and numbers).",
        )?
        .to_string();
    let session = app.state::<Session>();
    let root_id = {
        let mut inner = session.lock();
        match inner.custom_roots.iter().find(|(_, p)| *p == path) {
            Some((id, _)) => id.clone(),
            None => {
                let id = custom_root_id(&name, &inner.custom_roots);
                inner.custom_roots.push((id.clone(), path.clone()));
                id
            }
        }
    };
    let scan_path = path.clone();
    let size = tauri::async_runtime::spawn_blocking(move || {
        scanner::summarize(std::slice::from_ref(&scan_path), true)
    })
    .await
    .map_err(err)?;
    Ok(Some(CustomFolder {
        label: root_id.trim_start_matches("custom:").to_string(),
        root_id,
        in_onedrive: scanner::is_in_onedrive(&path),
        path,
        size,
    }))
}

/// Old PC: send the chosen folders/settings (scanner root ids) and app list.
#[tauri::command]
pub fn start_sending(
    app: AppHandle,
    session: State<'_, Session>,
    root_ids: Vec<String>,
    apps: Vec<WingetPackage>,
    windows_prefs: bool,
    exclude_clutter: bool,
) -> Result<(), String> {
    for p in &apps {
        winget::validate(p)?;
    }
    // Paths come from this PC's own scanner or folder dialog, never from the UI.
    let custom = session.lock().custom_roots.clone();
    let roots: Vec<_> = scanner::source_roots()
        .into_iter()
        .chain(custom)
        .filter(|(id, _)| root_ids.contains(id))
        .collect();
    let windows = windows_prefs.then(winprefs::read);
    if roots.is_empty() && apps.is_empty() && windows.is_none() {
        return Err("Choose at least one thing to move.".into());
    }
    let mut inner = session.lock();
    if inner.busy {
        return Err("FreshMove is already busy on this PC.".into());
    }
    let mut stream = inner.paired.take().ok_or("Pair with the new PC first.")?;
    let cancel = Arc::new(AtomicBool::new(false));
    inner.cancel = cancel.clone();
    inner.busy = true;
    drop(inner);

    std::thread::spawn(move || {
        let _awake = KeepAwake::new();
        let mut throttle = Throttle::default();
        let options = TransferOptions {
            exclude_clutter,
            ..Default::default()
        };
        let result = network::send_selection(
            &mut stream,
            &roots,
            &apps,
            windows.as_ref(),
            &options,
            &cancel,
            |p| {
                if throttle.ready() {
                    let _ = app.emit("transfer-progress", &p);
                }
            },
        );
        app.state::<Session>().lock().busy = false;
        match result {
            Ok(summary) => {
                notify(&app, "FreshMove", finished_text(&summary));
                let _ = app.emit("transfer-finished", &summary);
            }
            Err(e) => {
                notify(
                    &app,
                    "FreshMove: move stopped",
                    "Pair again to continue where it left off.",
                );
                let _ = app.emit(
                    "transfer-failed",
                    format!("The move stopped: {e}. Pair again to continue where it left off."),
                );
            }
        }
    });
    Ok(())
}

/// Old PC: stop the running move (it can be resumed later).
#[tauri::command]
pub fn cancel_transfer(session: State<'_, Session>) {
    session.lock().cancel.store(true, Ordering::Relaxed);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_manual_addresses() {
        assert_eq!(
            parse_address(" 192.168.1.20 ").unwrap(),
            "192.168.1.20:47820".parse().unwrap()
        );
        assert_eq!(
            parse_address("10.0.0.5:5000").unwrap(),
            "10.0.0.5:5000".parse().unwrap()
        );
        assert!(parse_address("my-pc").is_err());
    }

    #[test]
    fn space_shortfall_sums_per_drive() {
        use crate::transfer::network::{OfferedFile, OfferedRoot};
        let file = |root, size| OfferedFile {
            root,
            rel_path: "a.txt".into(),
            size,
        };
        let offer = Offer {
            roots: vec![
                OfferedRoot {
                    id: "folder:desktop".into(),
                    is_file: false,
                },
                OfferedRoot {
                    id: "folder:documents".into(),
                    is_file: false,
                },
                OfferedRoot {
                    id: "bogus".into(),
                    is_file: false,
                },
            ],
            files: vec![file(0, 600), file(1, 600), file(2, 10_000), file(9, 10_000)],
            total_bytes: 21_200,
            clutter_files_skipped: 0,
            clutter_bytes_skipped: 0,
            apps: vec![],
            windows: None,
        };
        // Both folders sit on the same drive here: 1200 needed, unknown roots ignored.
        assert_eq!(space_short_by(&offer, |_| Some(SPACE_BUFFER + 1000)), 200);
        assert_eq!(space_short_by(&offer, |_| Some(SPACE_BUFFER + 5000)), 0);
        assert_eq!(space_short_by(&offer, |_| None), 0);
        assert!(free_bytes(Path::new(r"C:\")).is_some_and(|b| b > 0) || !cfg!(windows));
    }

    #[test]
    fn custom_folders_get_unique_safe_ids() {
        let mut taken = vec![];
        for p in [r"D:\Projects", r"E:\Projects", r"F:\Projects"] {
            let id = custom_root_id("Projects", &taken);
            taken.push((id, PathBuf::from(p)));
        }
        let ids: Vec<_> = taken.iter().map(|(id, _)| id.as_str()).collect();
        assert_eq!(
            ids,
            [
                "custom:Projects",
                "custom:Projects (2)",
                "custom:Projects (3)"
            ]
        );
        // The new PC only accepts one plain folder name, under Documents\FreshMove.
        let dest = scanner::destination_for("custom:Projects (2)", false).unwrap();
        assert!(dest.ends_with(r"FreshMove\Projects (2)"));
        for bad in [
            "custom:..",
            r"custom:a\b",
            "custom:CON",
            "custom:",
            "custom:a:b",
        ] {
            assert_eq!(scanner::destination_for(bad, false), None, "{bad}");
        }
        assert_eq!(scanner::destination_for("custom:Projects", true), None);
    }

    #[test]
    fn report_lists_problems_but_not_identical_skips() {
        use crate::transfer::model::SkippedItem;
        let s = TransferSummary {
            files_moved: 3,
            bytes_moved: 2_500_000,
            skipped: vec![
                SkippedItem {
                    rel_path: "folder:desktop/same.txt".into(),
                    reason: SkipReason::IdenticalAlreadyPresent,
                },
                SkippedItem {
                    rel_path: "folder:desktop/busy.pst".into(),
                    reason: SkipReason::Locked,
                },
            ],
            ..Default::default()
        };
        let text = report_text(&s, &["Desktop wallpaper: set".into()]);
        assert!(text.contains("Moved: 3 files, 2.5 MB"));
        assert!(text.contains("Desktop wallpaper: set"));
        assert!(text.contains("busy.pst  (in use on the old PC)"));
        assert!(!text.contains("same.txt"));
    }

    #[test]
    fn throttle_limits_rate() {
        let mut t = Throttle::default();
        assert!(t.ready());
        assert!(!t.ready());
    }
}
