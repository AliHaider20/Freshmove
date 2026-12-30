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
use crate::transfer::model::{TransferOptions, TransferProgress};
use crate::transfer::network::{self, Offer};
use crate::transport::{self, TlsClientStream};
use serde::Serialize;
use std::net::{IpAddr, Ipv4Addr, SocketAddr, TcpListener, UdpSocket};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};
use tauri::{AppHandle, Emitter, Manager, State};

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
}

impl From<&Offer> for OfferSummary {
    fn from(o: &Offer) -> Self {
        Self {
            roots: o.roots.iter().map(|r| r.id.clone()).collect(),
            file_count: o.files.len(),
            total_bytes: o.total_bytes,
            clutter_files_skipped: o.clutter_files_skipped,
            clutter_bytes_skipped: o.clutter_bytes_skipped,
            apps: o.apps.clone(),
        }
    }
}

#[derive(Serialize, Clone)]
#[serde(rename_all = "camelCase")]
pub struct AppInstallEvent {
    pub id: String,
    pub outcome: Option<InstallOutcome>,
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
                    inner.received_apps = offer.apps;
                }
                drop(inner);
                let _ = app.emit("transfer-finished", &summary);
            }
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
            Err(e) => {
                drop(inner);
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

/// Old PC: send the chosen folders/settings (scanner root ids) and app list.
#[tauri::command]
pub fn start_sending(
    app: AppHandle,
    session: State<'_, Session>,
    root_ids: Vec<String>,
    apps: Vec<WingetPackage>,
    exclude_clutter: bool,
) -> Result<(), String> {
    for p in &apps {
        winget::validate(p)?;
    }
    // Paths come from this PC's own scanner, never from the UI.
    let roots: Vec<_> = scanner::source_roots()
        .into_iter()
        .filter(|(id, _)| root_ids.contains(id))
        .collect();
    if roots.is_empty() && apps.is_empty() {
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
        let result = network::send_selection(&mut stream, &roots, &apps, &options, &cancel, |p| {
            if throttle.ready() {
                let _ = app.emit("transfer-progress", &p);
            }
        });
        app.state::<Session>().lock().busy = false;
        match result {
            Ok(summary) => {
                let _ = app.emit("transfer-finished", &summary);
            }
            Err(e) => {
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
    fn throttle_limits_rate() {
        let mut t = Throttle::default();
        assert!(t.ready());
        assert!(!t.ready());
    }
}
