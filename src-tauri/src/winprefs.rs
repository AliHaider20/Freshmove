//! Small Windows preferences that make a new PC feel familiar: light/dark mode,
//! mouse pointer speed and the desktop wallpaper.
//!
//! Values cross the network inside the `Offer`, so `apply` re-validates them.

use serde::{Deserialize, Serialize};
use std::path::Path;

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WindowsPrefs {
    pub apps_light: Option<bool>,
    pub system_light: Option<bool>,
    /// Windows pointer speed, 1 (slow) to 20 (fast); 10 is the default.
    pub mouse_speed: Option<u32>,
}

impl WindowsPrefs {
    /// Drop anything out of range (a tampered or buggy old PC).
    pub fn validated(mut self) -> Self {
        self.mouse_speed = self.mouse_speed.filter(|s| (1..=20).contains(s));
        self
    }
}

#[cfg(target_os = "windows")]
mod sys {
    use std::ffi::c_void;

    pub const SPI_GETMOUSESPEED: u32 = 0x0070;
    pub const SPI_SETMOUSESPEED: u32 = 0x0071;
    pub const SPI_SETDESKWALLPAPER: u32 = 0x0014;
    pub const SPIF_UPDATE_AND_SEND: u32 = 0x01 | 0x02;
    pub const HWND_BROADCAST: isize = 0xffff;
    pub const WM_SETTINGCHANGE: u32 = 0x001A;
    pub const SMTO_ABORTIFHUNG: u32 = 0x0002;

    #[link(name = "user32")]
    extern "system" {
        pub fn SystemParametersInfoW(
            action: u32,
            uiparam: u32,
            pvparam: *mut c_void,
            winini: u32,
        ) -> i32;
        pub fn SendMessageTimeoutW(
            hwnd: isize,
            msg: u32,
            wparam: usize,
            lparam: isize,
            flags: u32,
            timeout: u32,
            result: *mut usize,
        ) -> isize;
    }

    pub fn wide(s: &std::ffi::OsStr) -> Vec<u16> {
        use std::os::windows::ffi::OsStrExt;
        s.encode_wide().chain([0]).collect()
    }
}

#[cfg(target_os = "windows")]
const PERSONALIZE: &str = r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize";

/// Old PC: read the current preferences. Missing values stay `None`.
#[cfg(target_os = "windows")]
pub fn read() -> WindowsPrefs {
    use winreg::{enums::HKEY_CURRENT_USER, RegKey};
    let key = RegKey::predef(HKEY_CURRENT_USER)
        .open_subkey(PERSONALIZE)
        .ok();
    let flag = |name: &str| key.as_ref()?.get_value::<u32, _>(name).ok().map(|v| v != 0);
    let mut speed: i32 = 0;
    // SAFETY: SPI_GETMOUSESPEED writes one int to the pointer we pass.
    let ok = unsafe {
        sys::SystemParametersInfoW(
            sys::SPI_GETMOUSESPEED,
            0,
            (&mut speed as *mut i32).cast(),
            0,
        )
    };
    WindowsPrefs {
        apps_light: flag("AppsUseLightTheme"),
        system_light: flag("SystemUsesLightTheme"),
        mouse_speed: (ok != 0).then_some(speed as u32),
    }
    .validated()
}

/// New PC: apply received preferences. Returns what couldn't be applied.
#[cfg(target_os = "windows")]
pub fn apply(prefs: &WindowsPrefs) -> Vec<String> {
    use winreg::{enums::HKEY_CURRENT_USER, RegKey};
    let prefs = prefs.clone().validated();
    let mut problems = Vec::new();
    let theme: Vec<(&str, bool)> = [
        ("AppsUseLightTheme", prefs.apps_light),
        ("SystemUsesLightTheme", prefs.system_light),
    ]
    .into_iter()
    .filter_map(|(n, v)| v.map(|v| (n, v)))
    .collect();
    if !theme.is_empty() {
        match RegKey::predef(HKEY_CURRENT_USER).create_subkey(PERSONALIZE) {
            Ok((key, _)) => {
                for (name, light) in theme {
                    if key.set_value(name, &u32::from(light)).is_err() {
                        problems.push("light/dark mode".to_string());
                    }
                }
                // Tell open windows (taskbar, Explorer, apps) to repaint in the new mode.
                let msg = sys::wide(std::ffi::OsStr::new("ImmersiveColorSet"));
                // SAFETY: NUL-terminated string that outlives the call; result pointer may be null.
                unsafe {
                    sys::SendMessageTimeoutW(
                        sys::HWND_BROADCAST,
                        sys::WM_SETTINGCHANGE,
                        0,
                        msg.as_ptr() as isize,
                        sys::SMTO_ABORTIFHUNG,
                        1000,
                        std::ptr::null_mut(),
                    );
                }
            }
            Err(_) => problems.push("light/dark mode".to_string()),
        }
    }
    if let Some(speed) = prefs.mouse_speed {
        // SAFETY: SPI_SETMOUSESPEED takes the speed itself in the pointer argument.
        let ok = unsafe {
            sys::SystemParametersInfoW(
                sys::SPI_SETMOUSESPEED,
                0,
                speed as usize as *mut _,
                sys::SPIF_UPDATE_AND_SEND,
            )
        };
        if ok == 0 {
            problems.push("mouse speed".to_string());
        }
    }
    problems
}

/// New PC: make `image` the desktop wallpaper.
#[cfg(target_os = "windows")]
pub fn set_wallpaper(image: &Path) -> bool {
    let mut path = sys::wide(image.as_os_str());
    // SAFETY: NUL-terminated path buffer that outlives the call.
    unsafe {
        sys::SystemParametersInfoW(
            sys::SPI_SETDESKWALLPAPER,
            0,
            path.as_mut_ptr().cast(),
            sys::SPIF_UPDATE_AND_SEND,
        ) != 0
    }
}

#[cfg(not(target_os = "windows"))]
pub fn read() -> WindowsPrefs {
    WindowsPrefs::default()
}

#[cfg(not(target_os = "windows"))]
pub fn apply(_prefs: &WindowsPrefs) -> Vec<String> {
    Vec::new()
}

#[cfg(not(target_os = "windows"))]
pub fn set_wallpaper(_image: &Path) -> bool {
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn out_of_range_mouse_speed_is_dropped() {
        let p = WindowsPrefs {
            mouse_speed: Some(99),
            apps_light: Some(false),
            system_light: None,
        };
        assert_eq!(p.validated().mouse_speed, None);
        let p = WindowsPrefs {
            mouse_speed: Some(10),
            ..Default::default()
        };
        assert_eq!(p.validated().mouse_speed, Some(10));
    }

    #[test]
    #[cfg(target_os = "windows")]
    fn reads_this_pcs_prefs() {
        // Every Windows PC has a pointer speed; theme values may be absent on fresh installs.
        assert!(read().mouse_speed.is_some());
    }
}
