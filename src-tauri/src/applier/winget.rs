//! Reinstall apps on the new PC with winget, one at a time.
//!
//! Package ids arrive from the other PC, so they are validated before use and passed
//! as separate arguments (never through a shell). Only the official `winget` and
//! `msstore` sources are allowed.

use crate::scanner::apps::WingetPackage;
use serde::Serialize;
use std::time::{Duration, Instant};

/// Per-app limit; big installers (Office, Visual Studio) can take a while.
const INSTALL_TIMEOUT: Duration = Duration::from_secs(20 * 60);

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase", tag = "status", content = "detail")]
pub enum InstallOutcome {
    Installed,
    AlreadyInstalled,
    Failed(String),
    Rejected(String),
}

/// winget ids look like `Publisher.Name[.More]`, msstore ids like `XP8CBJ40XLBWKX`.
pub fn validate(pkg: &WingetPackage) -> Result<(), String> {
    if pkg.source != "winget" && pkg.source != "msstore" {
        return Err(format!("unsupported source {:?}", pkg.source));
    }
    let id = pkg.id.as_str();
    let ok_chars = id
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_' | '+'));
    let starts_ok = id.chars().next().is_some_and(|c| c.is_ascii_alphanumeric());
    if id.is_empty() || id.len() > 128 || !ok_chars || !starts_ok {
        return Err(format!("not a valid package id: {id:?}"));
    }
    Ok(())
}

/// winget exit codes (HRESULTs) that mean "nothing to do, it's already there".
fn is_already_installed(code: i32) -> bool {
    const PACKAGE_ALREADY_INSTALLED: u32 = 0x8A15_0061;
    const UPDATE_NOT_APPLICABLE: u32 = 0x8A15_002B;
    matches!(
        code as u32,
        PACKAGE_ALREADY_INSTALLED | UPDATE_NOT_APPLICABLE
    )
}

pub fn install(pkg: &WingetPackage) -> InstallOutcome {
    if let Err(e) = validate(pkg) {
        return InstallOutcome::Rejected(e);
    }
    #[cfg(target_os = "windows")]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        let child = std::process::Command::new("winget")
            .args([
                "install",
                "--exact",
                "--id",
                &pkg.id,
                "--source",
                &pkg.source,
            ])
            .args([
                "--silent",
                "--accept-package-agreements",
                "--accept-source-agreements",
                "--disable-interactivity",
            ])
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .creation_flags(CREATE_NO_WINDOW)
            .spawn();
        let mut child = match child {
            Ok(c) => c,
            Err(e) => return InstallOutcome::Failed(format!("could not start winget: {e}")),
        };
        // Bounded wait for a child process; std has no wait-with-timeout.
        let deadline = Instant::now() + INSTALL_TIMEOUT;
        loop {
            match child.try_wait() {
                Ok(Some(status)) => {
                    return match status.code() {
                        Some(0) => InstallOutcome::Installed,
                        Some(c) if is_already_installed(c) => InstallOutcome::AlreadyInstalled,
                        Some(c) => {
                            InstallOutcome::Failed(format!("winget error 0x{:08X}", c as u32))
                        }
                        None => InstallOutcome::Failed("winget was stopped".into()),
                    };
                }
                Ok(None) if Instant::now() < deadline => {
                    std::thread::sleep(Duration::from_millis(500))
                }
                Ok(None) => {
                    let _ = child.kill();
                    return InstallOutcome::Failed("timed out".into());
                }
                Err(e) => return InstallOutcome::Failed(e.to_string()),
            }
        }
    }
    #[cfg(not(target_os = "windows"))]
    {
        let _ = (INSTALL_TIMEOUT, Instant::now());
        InstallOutcome::Failed("winget is only available on Windows".into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pkg(id: &str, source: &str) -> WingetPackage {
        WingetPackage {
            id: id.into(),
            version: None,
            source: source.into(),
        }
    }

    #[test]
    fn accepts_real_ids() {
        for (id, src) in [
            ("Git.Git", "winget"),
            ("Microsoft.VCRedist.2015+.x64", "winget"),
            ("Zoom.Zoom.EXE", "winget"),
            ("XP8CBJ40XLBWKX", "msstore"),
        ] {
            assert!(validate(&pkg(id, src)).is_ok(), "{id}");
        }
    }

    #[test]
    fn rejects_options_shell_tricks_and_unknown_sources() {
        for id in [
            "",
            "--force",
            "-h",
            "Git.Git & calc",
            "a b",
            "Git.Git;rm",
            "../x",
            "Git\"x",
        ] {
            assert!(validate(&pkg(id, "winget")).is_err(), "{id:?}");
        }
        assert!(validate(&pkg("Git.Git", "https://evil.example/source")).is_err());
        assert!(matches!(
            install(&pkg("--force", "winget")),
            InstallOutcome::Rejected(_)
        ));
    }

    #[test]
    fn knows_already_installed_codes() {
        assert!(is_already_installed(0x8A15_0061_u32 as i32));
        assert!(!is_already_installed(1));
    }
}
