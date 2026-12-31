//! FreshMove core engine library.
//!
//! Modules are organized to match docs/PLAN.md:
//! - `discovery`: UDP broadcast LAN discovery (Step 3; mDNS not yet)
//! - `netcheck`: Windows Private vs Public network profile check (Step 3)
//! - `pairing`: SPAKE2 6-digit pairing bound to TLS cert fingerprints (Step 3)
//! - `transport`: Transport trait + TCP/TLS 1.3 implementation (Step 3)
//! - `scanner`: Known Folders, OneDrive flags, winget & settings scan (Step 4)
//! - `transfer`: Safe local/network engine with BLAKE3 & batching (Step 2)
//! - `applier`: Safe placement, ACL lockdown & winget runner (Step 5)
//! - `ipc`: Typed Tauri commands & throttled events

pub mod applier;
pub mod discovery;
pub mod ipc;
pub mod netcheck;
pub mod pairing;
pub mod power;
pub mod scanner;
pub mod transfer;
pub mod transport;
pub mod winprefs;

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    tauri::Builder::default()
        .plugin(tauri_plugin_notification::init())
        .plugin(tauri_plugin_dialog::init())
        .manage(ipc::session::Session::default())
        .invoke_handler(tauri::generate_handler![
            ipc::get_system_info,
            ipc::scan_pc,
            ipc::session::network_category,
            ipc::session::start_receiving,
            ipc::session::respond_to_offer,
            ipc::session::stop_receiving,
            ipc::session::install_apps,
            ipc::session::find_peers,
            ipc::session::pair_with,
            ipc::session::pick_folder,
            ipc::session::start_sending,
            ipc::session::cancel_transfer,
        ])
        .run(tauri::generate_context!())
        .expect("error while running FreshMove");
}
