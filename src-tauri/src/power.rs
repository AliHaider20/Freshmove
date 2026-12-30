//! Keep the PC awake while a move or app install runs.
//!
//! Windows ties the request to the calling thread, so create the guard on the worker
//! thread doing the work. The screen may still turn off; only sleep is blocked.

pub struct KeepAwake(());

#[cfg(target_os = "windows")]
#[link(name = "kernel32")]
extern "system" {
    fn SetThreadExecutionState(flags: u32) -> u32;
}

#[cfg(target_os = "windows")]
const ES_CONTINUOUS: u32 = 0x8000_0000;
#[cfg(target_os = "windows")]
const ES_SYSTEM_REQUIRED: u32 = 0x0000_0001;

impl KeepAwake {
    pub fn new() -> Self {
        #[cfg(target_os = "windows")]
        // SAFETY: plain Win32 call with constant flags; no pointers involved.
        unsafe {
            SetThreadExecutionState(ES_CONTINUOUS | ES_SYSTEM_REQUIRED);
        }
        KeepAwake(())
    }
}

impl Default for KeepAwake {
    fn default() -> Self {
        Self::new()
    }
}

impl Drop for KeepAwake {
    fn drop(&mut self) {
        #[cfg(target_os = "windows")]
        // SAFETY: as above; restores normal sleep behaviour for this thread.
        unsafe {
            SetThreadExecutionState(ES_CONTINUOUS);
        }
    }
}
