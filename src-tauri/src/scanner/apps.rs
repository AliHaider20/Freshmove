//! Installed apps: which can be reinstalled automatically on the new PC (winget) and
//! which the user must download themselves.
//!
//! - "Automatic" = `winget export`, the official list of installed apps winget knows.
//! - "All installed" = the Windows Uninstall registry keys (what Settings > Apps shows).
//! - "Manual" = installed apps that don't match any winget package.

use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::time::{Duration, Instant};

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct WingetPackage {
    pub id: String,
    pub version: Option<String>,
    /// "winget" or "msstore".
    pub source: String,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct InstalledApp {
    pub name: String,
    pub version: Option<String>,
    pub publisher: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AppScan {
    pub winget_available: bool,
    pub automatic: Vec<WingetPackage>,
    pub manual: Vec<InstalledApp>,
}

pub fn scan_apps() -> AppScan {
    let installed = installed_apps();
    let (winget_available, packages) = match winget_export() {
        Some(pkgs) => (true, pkgs),
        None => (false, Vec::new()),
    };
    let mut seen = HashSet::new();
    let manual = installed
        .into_iter()
        .filter(|app| !is_runtime_noise(&app.name) && !matches_any_package(app, &packages))
        .map(|mut app| {
            app.name = strip_locale(&app.name).to_string();
            app
        })
        .filter(|app| seen.insert(alnum_lower(&app.name)))
        .collect();
    // Runtimes still count for matching above, but the user doesn't need to see them:
    // apps that need them install them on the new PC.
    let automatic = packages
        .into_iter()
        .filter(|p| !is_runtime_package(&p.id))
        .collect();
    AppScan {
        winget_available,
        automatic,
        manual,
    }
}

fn alnum_lower(s: &str) -> String {
    s.chars()
        .filter(|c| c.is_alphanumeric())
        .flat_map(char::to_lowercase)
        .collect()
}

/// "Microsoft 365 - fr-fr" -> "Microsoft 365" (one entry per language pack otherwise).
fn strip_locale(name: &str) -> &str {
    let b = name.as_bytes();
    let n = b.len();
    let is_locale = n > 8
        && &b[n - 8..n - 5] == b" - "
        && b[n - 3] == b'-'
        && [n - 5, n - 4, n - 2, n - 1]
            .iter()
            .all(|&i| b[i].is_ascii_alphabetic());
    if is_locale {
        &name[..n - 8]
    } else {
        name
    }
}

/// Is a registry app one of the winget packages?
/// shortcut: name/ID/version heuristic (winget export has no display names); a wrong
/// match only hides an app from the manual checklist. Switch to winget's COM API if that bites.
fn matches_any_package(app: &InstalledApp, pkgs: &[WingetPackage]) -> bool {
    let name = alnum_lower(&app.name);
    pkgs.iter().any(|p| {
        if name.contains(&alnum_lower(&p.id)) {
            return true;
        }
        // "Google.Chrome" -> "chrome", "Python.Python.3.12" -> "python", "Git.Git" == "Git".
        let by_segment = p.id.split('.').skip(1).any(|seg| {
            let seg = alnum_lower(seg);
            seg == name
                || (seg.len() >= 4 && seg.chars().any(|c| c.is_alphabetic()) && name.contains(&seg))
        });
        // Same specific version, e.g. "VLC media player" 3.0.24 == VideoLAN.VLC 3.0.24.
        let by_version = match (&app.version, &p.version) {
            (Some(a), Some(b)) => a == b && a.len() >= 6 && a.matches('.').count() >= 2,
            _ => false,
        };
        by_segment || by_version
    })
}

/// Runtimes and drivers belong to the new PC's hardware/apps, not to a manual checklist.
fn is_runtime_noise(name: &str) -> bool {
    let n = name.to_lowercase();
    [
        "redistributable",
        "runtime",
        "driver",
        "sdk",
        "development kit",
        "update for",
        "hotfix",
    ]
    .iter()
    .any(|w| n.contains(w))
}

fn is_runtime_package(id: &str) -> bool {
    let id = id.to_lowercase();
    [
        "vcredist",
        "vclibs",
        "dotnet",
        "windowsappruntime",
        "ui.xaml",
        "appinstaller",
    ]
    .iter()
    .any(|w| id.contains(w))
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct ExportFile {
    sources: Vec<ExportSource>,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct ExportSource {
    packages: Vec<ExportPackage>,
    source_details: ExportSourceDetails,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct ExportPackage {
    package_identifier: String,
    version: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct ExportSourceDetails {
    name: String,
}

fn parse_export(json: &str) -> Option<Vec<WingetPackage>> {
    // winget writes a UTF-8 BOM.
    let file: ExportFile = serde_json::from_str(json.trim_start_matches('\u{feff}')).ok()?;
    let mut seen = HashSet::new();
    Some(
        file.sources
            .into_iter()
            .flat_map(|s| {
                let source = s.source_details.name;
                s.packages.into_iter().map(move |p| WingetPackage {
                    id: p.package_identifier,
                    version: p.version,
                    source: source.clone(),
                })
            })
            .filter(|p| seen.insert(p.id.to_lowercase()))
            .collect(),
    )
}

/// `None` when winget is missing, fails, or takes longer than two minutes.
fn winget_export() -> Option<Vec<WingetPackage>> {
    #[cfg(target_os = "windows")]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        let out =
            std::env::temp_dir().join(format!("freshmove-winget-{}.json", std::process::id()));
        let mut child = std::process::Command::new("winget")
            .args([
                "export",
                "--include-versions",
                "--accept-source-agreements",
                "--disable-interactivity",
                "-o",
            ])
            .arg(&out)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .creation_flags(CREATE_NO_WINDOW)
            .spawn()
            .ok()?;
        // Bounded wait for a child process; std has no wait-with-timeout.
        let deadline = Instant::now() + Duration::from_secs(120);
        loop {
            match child.try_wait() {
                Ok(Some(_)) => break,
                Ok(None) if Instant::now() < deadline => {
                    std::thread::sleep(Duration::from_millis(200))
                }
                _ => {
                    let _ = child.kill();
                    let _ = std::fs::remove_file(&out);
                    return None;
                }
            }
        }
        // winget exits non-zero when some apps aren't in any source, but still writes the file.
        let json = std::fs::read_to_string(&out).ok();
        let _ = std::fs::remove_file(&out);
        parse_export(&json?)
    }
    #[cfg(not(target_os = "windows"))]
    {
        let _ = (Duration::ZERO, Instant::now());
        None
    }
}

/// What Settings > Apps lists: machine-wide (64- and 32-bit) and per-user uninstall entries.
fn installed_apps() -> Vec<InstalledApp> {
    #[cfg(target_os = "windows")]
    {
        use winreg::enums::{
            HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, KEY_READ, KEY_WOW64_32KEY, KEY_WOW64_64KEY,
        };
        use winreg::RegKey;
        const UNINSTALL: &str = r"Software\Microsoft\Windows\CurrentVersion\Uninstall";
        let roots = [
            (HKEY_LOCAL_MACHINE, KEY_WOW64_64KEY),
            (HKEY_LOCAL_MACHINE, KEY_WOW64_32KEY),
            (HKEY_CURRENT_USER, 0),
        ];
        let mut seen = HashSet::new();
        let mut apps = Vec::new();
        for (hive, view) in roots {
            let Ok(key) = RegKey::predef(hive).open_subkey_with_flags(UNINSTALL, KEY_READ | view)
            else {
                continue;
            };
            for sub in key.enum_keys().flatten() {
                let Ok(app) = key.open_subkey_with_flags(&sub, KEY_READ | view) else {
                    continue;
                };
                let get = |n: &str| {
                    app.get_value::<String, _>(n)
                        .ok()
                        .filter(|v| !v.trim().is_empty())
                };
                let Some(name) = get("DisplayName") else {
                    continue;
                };
                let system = app.get_value::<u32, _>("SystemComponent").unwrap_or(0) == 1;
                if system || get("ParentKeyName").is_some() || get("ReleaseType").is_some() {
                    continue; // hidden components and updates, not real apps
                }
                if seen.insert(name.to_lowercase()) {
                    apps.push(InstalledApp {
                        name: name.trim().to_string(),
                        version: get("DisplayVersion"),
                        publisher: get("Publisher"),
                    });
                }
            }
        }
        apps.sort_by_key(|a| a.name.to_lowercase());
        apps
    }
    #[cfg(not(target_os = "windows"))]
    {
        Vec::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pkg(id: &str) -> WingetPackage {
        WingetPackage {
            id: id.into(),
            version: None,
            source: "winget".into(),
        }
    }

    #[test]
    fn parses_winget_export_with_bom() {
        let json = "\u{feff}{\"Sources\":[{\"Packages\":[{\"PackageIdentifier\":\"Git.Git\",\"Version\":\"2.47.0\"},{\"PackageIdentifier\":\"git.git\"}],\"SourceDetails\":{\"Name\":\"winget\",\"Argument\":\"x\",\"Identifier\":\"y\",\"Type\":\"z\"}}],\"WinGetVersion\":\"1.9\"}";
        assert_eq!(
            parse_export(json).unwrap(),
            vec![WingetPackage {
                id: "Git.Git".into(),
                version: Some("2.47.0".into()),
                source: "winget".into()
            }]
        );
        assert!(parse_export("not json").is_none());
    }

    fn app(name: &str, version: Option<&str>) -> InstalledApp {
        InstalledApp {
            name: name.into(),
            version: version.map(Into::into),
            publisher: None,
        }
    }

    #[test]
    fn matches_common_apps_to_winget_ids() {
        let mut vlc = pkg("VideoLAN.VLC");
        vlc.version = Some("3.0.24".into());
        let mut short = pkg("Some.Tool");
        short.version = Some("1.0.0".into());
        let pkgs = [
            pkg("Google.Chrome"),
            pkg("Microsoft.VisualStudioCode"),
            pkg("7zip.7zip"),
            pkg("Python.Python.3.12"),
            pkg("Git.Git"),
            vlc,
            short,
        ];
        for (name, version) in [
            ("Google Chrome", None),
            ("Microsoft Visual Studio Code (User)", None),
            ("7-Zip 23.01 (x64)", None),
            ("Python 3.12.4 (64-bit)", None),
            ("Git", None),
            ("VLC media player", Some("3.0.24")),
        ] {
            assert!(matches_any_package(&app(name, version), &pkgs), "{name}");
        }
        for (name, version) in [
            ("Adobe Photoshop 2025", None),
            ("Zoom Workplace", None),
            ("Digital", None), // "git" alone must not match inside other words
            ("Other App", Some("1.0.0")), // too generic a version to trust
        ] {
            assert!(!matches_any_package(&app(name, version), &pkgs), "{name}");
        }
    }

    #[test]
    fn strips_language_pack_suffix() {
        assert_eq!(strip_locale("Microsoft 365 - fr-fr"), "Microsoft 365");
        assert_eq!(
            strip_locale("Microsoft OneNote - en-us"),
            "Microsoft OneNote"
        );
        assert_eq!(strip_locale("Tool - v1-2"), "Tool - v1-2");
        assert_eq!(strip_locale("Brave"), "Brave");
    }

    #[test]
    fn hides_runtimes_and_drivers() {
        assert!(is_runtime_noise(
            "Microsoft Visual C++ 2015-2022 Redistributable (x64)"
        ));
        assert!(is_runtime_noise("NVIDIA Graphics Driver 560.94"));
        assert!(!is_runtime_noise("Spotify"));
    }
}
