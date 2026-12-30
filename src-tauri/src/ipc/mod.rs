pub mod session;

use serde::Serialize;

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SystemInfo {
    pub friendly_name: String,
    pub hostname: String,
    pub os_version: String,
    pub app_version: String,
}

#[tauri::command]
pub fn get_system_info() -> SystemInfo {
    let hostname = std::env::var("COMPUTERNAME")
        .or_else(|_| std::env::var("HOSTNAME"))
        .unwrap_or_else(|_| "Windows PC".to_string());

    let friendly_name = match std::env::var("USERNAME") {
        Ok(user) if !user.trim().is_empty() => format!("{}'s PC", user.trim()),
        _ => hostname.clone(),
    };

    let os_version = if cfg!(target_os = "windows") {
        "Windows".to_string()
    } else {
        std::env::consts::OS.to_string()
    };

    SystemInfo {
        friendly_name,
        hostname,
        os_version,
        app_version: env!("CARGO_PKG_VERSION").to_string(),
    }
}

/// Scan this PC for folders, settings and apps (read-only). Runs off the UI thread.
#[tauri::command]
pub async fn scan_pc(exclude_clutter: bool) -> Result<crate::scanner::ScanReport, String> {
    tauri::async_runtime::spawn_blocking(move || crate::scanner::scan_pc(exclude_clutter))
        .await
        .map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn returns_non_empty_system_info() {
        let info = get_system_info();
        assert!(!info.friendly_name.is_empty());
        assert!(!info.hostname.is_empty());
        assert_eq!(info.app_version, env!("CARGO_PKG_VERSION"));
    }
}
