//! Smart Scanner (Step 4): what can move off this PC. Read-only, never changes anything.
//!
//! - Standard folders via the official Windows Known Folder API (`dirs` calls
//!   SHGetKnownFolderPath), so a OneDrive-redirected Desktop/Documents is found.
//! - OneDrive online-only files and clutter (`node_modules`, caches) are counted, not moved.
//! - Safe settings: browser bookmarks, VS Code settings, Git config, SSH keys (opt-in), game saves.
//! - Installed apps, split into "reinstall automatically" (winget) and "manual" (see `apps`).

pub mod apps;

use crate::transfer::engine::scan_local_root;
use serde::Serialize;
use std::path::{Path, PathBuf};

/// Sizes for one folder or settings item. File lists stay in Rust; the UI only needs totals.
#[derive(Debug, Clone, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SizeSummary {
    pub file_count: u64,
    pub total_bytes: u64,
    pub clutter_files_skipped: u64,
    pub clutter_bytes_skipped: u64,
    pub cloud_only_files_skipped: u64,
    pub cloud_only_bytes_skipped: u64,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FolderScan {
    /// Stable id the old PC sends and the new PC maps to its own folder.
    pub root_id: String,
    pub id: &'static str,
    pub label: &'static str,
    pub path: PathBuf,
    /// The folder lives inside OneDrive (its online-only files can't move).
    pub in_onedrive: bool,
    pub size: SizeSummary,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SettingsItem {
    pub id: &'static str,
    pub label: &'static str,
    pub category: &'static str,
    /// Only paths that exist on this PC.
    pub paths: Vec<PathBuf>,
    /// One stable id per entry in `paths` (same order).
    pub root_ids: Vec<String>,
    pub default_selected: bool,
    /// Secrets (e.g. SSH private keys): never pre-selected.
    pub sensitive: bool,
    pub note: Option<&'static str>,
    pub size: SizeSummary,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ScanReport {
    pub folders: Vec<FolderScan>,
    pub settings: Vec<SettingsItem>,
    pub apps: apps::AppScan,
    /// Plain-language notes the Choose screen should always show.
    pub notes: Vec<&'static str>,
}

/// Scan this PC. Takes a few seconds to a minute (folder sizes + winget).
pub fn scan_pc(exclude_clutter: bool) -> ScanReport {
    let (folders, settings, apps) = std::thread::scope(|s| {
        let apps = s.spawn(apps::scan_apps);
        let settings = s.spawn(|| scan_settings(exclude_clutter));
        let folders = known_folders()
            .into_iter()
            .map(|(id, label, path)| {
                s.spawn(move || FolderScan {
                    root_id: format!("folder:{id}"),
                    id,
                    label,
                    in_onedrive: is_in_onedrive(&path),
                    size: summarize(std::slice::from_ref(&path), exclude_clutter),
                    path,
                })
            })
            .collect::<Vec<_>>()
            .into_iter()
            .map(|h| h.join().expect("folder scan panicked"))
            .collect();
        (
            folders,
            settings.join().expect("settings scan panicked"),
            apps.join().expect("app scan panicked"),
        )
    });
    ScanReport {
        folders,
        settings,
        apps,
        notes: vec![
            "Nothing on this PC is changed or deleted.",
            "Saved browser passwords can't be moved: Windows locks them to this PC. Sign in to your browser's sync, or export them from the browser.",
            "Files that are only in OneDrive online will appear on the new PC when you sign in to OneDrive there.",
        ],
    }
}

fn folder_candidates() -> [(&'static str, &'static str, Option<PathBuf>); 6] {
    [
        ("desktop", "Desktop", dirs::desktop_dir()),
        ("documents", "Documents", dirs::document_dir()),
        ("downloads", "Downloads", dirs::download_dir()),
        ("pictures", "Pictures", dirs::picture_dir()),
        ("videos", "Videos", dirs::video_dir()),
        ("music", "Music", dirs::audio_dir()),
    ]
}

fn known_folders() -> Vec<(&'static str, &'static str, PathBuf)> {
    let mut out: Vec<(&str, &str, PathBuf)> = Vec::new();
    for (id, label, path) in folder_candidates() {
        let Some(path) = path.filter(|p| p.is_dir()) else {
            continue;
        };
        // Skip a folder nested in one we already have (e.g. Pictures inside Documents),
        // so nothing is counted or moved twice.
        if out
            .iter()
            .any(|(_, _, p)| path.starts_with(p) || p.starts_with(&path))
        {
            continue;
        }
        out.push((id, label, path));
    }
    out
}

pub fn is_in_onedrive(path: &Path) -> bool {
    let lower = path.to_string_lossy().to_lowercase();
    ["OneDrive", "OneDriveConsumer", "OneDriveCommercial"]
        .iter()
        .filter_map(|v| std::env::var(v).ok())
        .filter(|root| !root.is_empty())
        .any(|root| Path::new(&lower).starts_with(root.to_lowercase()))
}

pub fn summarize(paths: &[PathBuf], exclude_clutter: bool) -> SizeSummary {
    let mut s = SizeSummary::default();
    for p in paths {
        if let Ok(scan) = scan_local_root("scan", p, exclude_clutter) {
            s.file_count += scan.files.len() as u64;
            s.total_bytes += scan.total_bytes;
            s.clutter_files_skipped += scan.clutter_files_skipped;
            s.clutter_bytes_skipped += scan.clutter_bytes_skipped;
            s.cloud_only_files_skipped += scan.cloud_only_files_skipped;
            s.cloud_only_bytes_skipped += scan.cloud_only_bytes_skipped;
        }
    }
    s
}

struct SettingsSpec {
    id: &'static str,
    label: &'static str,
    category: &'static str,
    paths: Vec<PathBuf>,
    default_selected: bool,
    sensitive: bool,
    note: Option<&'static str>,
}

fn settings_specs() -> Vec<SettingsSpec> {
    let home = dirs::home_dir().unwrap_or_default();
    let roaming = dirs::data_dir().unwrap_or_default(); // %APPDATA%
    let local = dirs::data_local_dir().unwrap_or_default(); // %LOCALAPPDATA%
    let firefox_backups: Vec<PathBuf> =
        std::fs::read_dir(roaming.join(r"Mozilla\Firefox\Profiles"))
            .into_iter()
            .flatten()
            .flatten()
            .map(|e| e.path().join("bookmarkbackups"))
            .collect();
    let code_user = roaming.join(r"Code\User");
    // Fixed list, so index n names the same profile on both PCs.
    let profiles = |user_data: &str| -> Vec<PathBuf> {
        std::iter::once("Default".to_string())
            .chain((1..=9).map(|n| format!("Profile {n}")))
            .map(|p| local.join(user_data).join(p).join("Bookmarks"))
            .collect()
    };

    vec![
        SettingsSpec {
            id: "chrome-bookmarks",
            label: "Google Chrome bookmarks",
            category: "browser",
            paths: profiles(r"Google\Chrome\User Data"),
            default_selected: true,
            sensitive: false,
            note: None,
        },
        SettingsSpec {
            id: "edge-bookmarks",
            label: "Microsoft Edge favorites",
            category: "browser",
            paths: profiles(r"Microsoft\Edge\User Data"),
            default_selected: true,
            sensitive: false,
            note: None,
        },
        SettingsSpec {
            id: "brave-bookmarks",
            label: "Brave bookmarks",
            category: "browser",
            paths: profiles(r"BraveSoftware\Brave-Browser\User Data"),
            default_selected: true,
            sensitive: false,
            note: None,
        },
        SettingsSpec {
            id: "firefox-bookmarks",
            label: "Firefox bookmark backups",
            category: "browser",
            paths: firefox_backups,
            default_selected: true,
            sensitive: false,
            note: Some("Restore them in Firefox: Bookmarks > Manage bookmarks > Import and Backup > Restore."),
        },
        SettingsSpec {
            id: "vscode-settings",
            label: "VS Code settings, shortcuts & snippets",
            category: "developer",
            paths: vec![
                code_user.join("settings.json"),
                code_user.join("keybindings.json"),
                code_user.join("snippets"),
            ],
            default_selected: true,
            sensitive: false,
            note: Some("Extensions are not copied; turn on Settings Sync in VS Code to bring them back."),
        },
        SettingsSpec {
            id: "git-config",
            label: "Git configuration",
            category: "developer",
            paths: vec![home.join(".gitconfig")],
            default_selected: true,
            sensitive: false,
            note: None,
        },
        SettingsSpec {
            id: "ssh-keys",
            label: "SSH keys",
            category: "developer",
            paths: vec![home.join(".ssh")],
            default_selected: false,
            sensitive: true,
            note: Some("Contains private keys. Only move them if you trust the new PC."),
        },
        SettingsSpec {
            id: "wallpaper",
            label: "Desktop wallpaper",
            category: "windows",
            paths: vec![roaming.join(r"Microsoft\Windows\Themes\TranscodedWallpaper")],
            default_selected: true,
            sensitive: false,
            note: None,
        },
        SettingsSpec {
            id: "saved-games",
            label: "Game saves (Saved Games folder)",
            category: "games",
            paths: vec![home.join("Saved Games")],
            default_selected: true,
            sensitive: false,
            note: Some("Saves in Documents\\My Games move with Documents. Steam/Epic cloud saves come back when you sign in."),
        },
    ]
}

/// `settings:<spec>:<n>`, where n indexes the spec's full path list (not just the ones
/// that exist), so the same id means the same kind of file on both PCs.
fn existing_settings_roots(spec: &SettingsSpec) -> impl Iterator<Item = (String, PathBuf)> + '_ {
    spec.paths
        .iter()
        .enumerate()
        .filter(|(_, p)| p.exists())
        .map(|(n, p)| (format!("settings:{}:{n}", spec.id), p.clone()))
}

/// Old PC: every root id it can send, with its local path.
pub fn source_roots() -> Vec<(String, PathBuf)> {
    let folders = known_folders()
        .into_iter()
        .map(|(id, _, path)| (format!("folder:{id}"), path));
    let settings: Vec<_> = settings_specs()
        .iter()
        .flat_map(|s| existing_settings_roots(s).collect::<Vec<_>>())
        .collect();
    folders.chain(settings).collect()
}

/// New PC: the folder a received root's files go into, or `None` for an unknown id.
/// `is_file` roots (e.g. a `Bookmarks` file) go into the parent of their usual path.
/// Never derived from the other PC's paths: only from this PC's own known locations.
pub fn destination_for(root_id: &str, is_file: bool) -> Option<PathBuf> {
    let fallback = |name: &str| {
        dirs::document_dir()
            .or_else(dirs::home_dir)
            .map(|d| d.join("FreshMove settings").join(name))
    };
    let mut parts = root_id.split(':');
    match (parts.next(), parts.next(), parts.next(), parts.next()) {
        (Some("folder"), Some(id), None, None) => {
            let (_, label, path) = folder_candidates()
                .into_iter()
                .find(|(fid, _, _)| *fid == id)?;
            path.or_else(|| dirs::home_dir().map(|h| h.join(label)))
        }
        (Some("settings"), Some(spec_id), Some(n), None) => {
            let specs = settings_specs();
            let spec = specs.iter().find(|s| s.id == spec_id)?;
            let n: usize = n.parse().ok()?;
            let target = spec.paths.get(n).filter(|p| match spec.id {
                // Firefox profiles have random names: give the user the files instead.
                // The wallpaper is set from a copy, never written over Windows' own file.
                "firefox-bookmarks" | "wallpaper" => false,
                // Extra browser profiles only if the new PC has that profile too.
                _ if spec.category == "browser" && n > 0 => p.parent().is_some_and(Path::exists),
                _ => true,
            });
            match target {
                Some(p) if is_file => p.parent().map(Path::to_path_buf),
                Some(p) => Some(p.clone()),
                None => fallback(&format!("{spec_id}-{n}")),
            }
        }
        // A folder the old PC's user picked by hand: lands in Documents\FreshMove\<name>.
        (Some("custom"), Some(name), None, None) if !is_file => {
            is_plain_folder_name(name).then(|| {
                dirs::document_dir()
                    .or_else(dirs::home_dir)
                    .map(|d| d.join("FreshMove").join(name))
            })?
        }
        _ => None,
    }
}

/// One safe path segment: no separators, `..`, reserved names or odd characters.
pub fn is_plain_folder_name(name: &str) -> bool {
    crate::applier::path_guard::validate_relative_path(name).is_ok_and(|s| s.len() == 1)
}

fn scan_settings(exclude_clutter: bool) -> Vec<SettingsItem> {
    settings_specs()
        .into_iter()
        .filter_map(|spec| {
            let (root_ids, paths): (Vec<String>, Vec<PathBuf>) =
                existing_settings_roots(&spec).unzip();
            if paths.is_empty() {
                return None;
            }
            Some(SettingsItem {
                id: spec.id,
                label: spec.label,
                category: spec.category,
                size: summarize(&paths, exclude_clutter),
                paths,
                root_ids,
                default_selected: spec.default_selected,
                sensitive: spec.sensitive,
                note: spec.note,
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn known_folders_are_unique_and_not_nested() {
        let folders = known_folders();
        for (i, (_, _, a)) in folders.iter().enumerate() {
            for (_, _, b) in &folders[i + 1..] {
                assert!(!a.starts_with(b) && !b.starts_with(a), "{a:?} vs {b:?}");
            }
        }
    }

    #[test]
    fn maps_root_ids_to_this_pcs_own_locations() {
        assert_eq!(
            destination_for("folder:desktop", false),
            dirs::desktop_dir()
        );
        let local = dirs::data_local_dir().unwrap();
        assert_eq!(
            destination_for("settings:chrome-bookmarks:0", true).unwrap(),
            local.join(r"Google\Chrome\User Data\Default")
        );
        assert!(destination_for("settings:firefox-bookmarks:0", false)
            .unwrap()
            .ends_with(r"FreshMove settings\firefox-bookmarks-0"));
        for bad in [
            "",
            "folder:..",
            r"folder:C:\Windows",
            "folder:desktop:extra",
            "settings:no-such:0",
            "settings:git-config:x",
            "../../Windows",
        ] {
            assert_eq!(destination_for(bad, false), None, "{bad}");
        }
        // Every id this PC could send, it could also receive.
        for (id, path) in source_roots() {
            assert!(destination_for(&id, path.is_file()).is_some(), "{id}");
        }
    }

    #[test]
    fn sensitive_settings_are_never_preselected() {
        for s in settings_specs() {
            assert!(!(s.sensitive && s.default_selected), "{}", s.id);
        }
    }

    /// Run with `cargo test real_scan -- --ignored --nocapture` to see this PC's report.
    #[test]
    #[ignore]
    fn real_scan() {
        let report = scan_pc(true);
        println!("{}", serde_json::to_string_pretty(&report).unwrap());
    }
}
