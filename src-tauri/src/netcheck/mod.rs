//! Windows network profile check: warn when any connected network is "Public".
//!
//! FreshMove only opens its firewall rules on Private networks; on a Public profile
//! (cafe/hotel Wi-Fi) the UI tells the user to switch to a trusted network or cable.

use serde::Serialize;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum NetworkCategory {
    /// Home/work network the user trusts (also covers domain-joined networks).
    Private,
    /// At least one connected network is Public: show the warning.
    Public,
    /// Not connected, not Windows, or the check failed.
    Unknown,
}

/// Ask Windows for the category of every connected network.
pub fn network_category() -> NetworkCategory {
    #[cfg(target_os = "windows")]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        let out = std::process::Command::new("powershell.exe")
            .args([
                "-NoProfile",
                "-NonInteractive",
                "-Command",
                "Get-NetConnectionProfile | ForEach-Object { $_.NetworkCategory.ToString() }",
            ])
            .creation_flags(CREATE_NO_WINDOW)
            .output();
        match out {
            Ok(o) if o.status.success() => parse_categories(&String::from_utf8_lossy(&o.stdout)),
            _ => NetworkCategory::Unknown,
        }
    }
    #[cfg(not(target_os = "windows"))]
    {
        NetworkCategory::Unknown
    }
}

fn parse_categories(output: &str) -> NetworkCategory {
    let mut result = NetworkCategory::Unknown;
    for line in output.lines().map(str::trim) {
        match line {
            "Public" => return NetworkCategory::Public,
            "Private" | "DomainAuthenticated" => result = NetworkCategory::Private,
            _ => {}
        }
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn any_public_network_wins() {
        assert_eq!(
            parse_categories("Private\r\nPublic\r\n"),
            NetworkCategory::Public
        );
        assert_eq!(
            parse_categories("DomainAuthenticated\r\n"),
            NetworkCategory::Private
        );
        assert_eq!(parse_categories("Private\r\n"), NetworkCategory::Private);
        assert_eq!(parse_categories(""), NetworkCategory::Unknown);
    }
}
