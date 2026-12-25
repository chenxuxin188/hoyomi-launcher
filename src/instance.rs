//! One running launcher per data folder. Starting it a second time brings the
//! first one's window back instead of opening another.
//!
//! The running launcher is reached through its tray window (see `tray`),
//! which exists whether or not the main window is visible.

use std::time::Duration;

/// Posted to the tray window: show the main window.
pub const MSG_SHOW: u32 = 0x8000 + 2;
/// Posted to the tray window: stop downloads cleanly and exit.
pub const MSG_QUIT: u32 = 0x8000 + 3;
/// With `MSG_QUIT`, as its first parameter: the launcher is asked to go by
/// one that starts in its place in a moment (it has a newer exe to put
/// there first), and leaves its downloads for that one to go on with. See
/// `handover`. A launcher from before this was known quits all the same.
pub const HANDING_OVER: usize = 1;
pub const TRAY_CLASS: &str = "hoyoMI.Tray";

/// Tells apart launchers that use different data folders (FNV-1a of the path).
fn tag() -> String {
    let path = crate::util::data_dir().to_string_lossy().to_lowercase();
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in path.bytes() {
        h = (h ^ b as u64).wrapping_mul(0x0000_0100_0000_01b3);
    }
    format!("{:016x}", h)
}

/// Title of this instance's tray window, which is how other processes find it.
pub fn tray_title() -> String {
    format!("{}.{}", TRAY_CLASS, tag())
}

#[cfg(windows)]
mod imp {
    use super::*;
    use std::sync::atomic::{AtomicIsize, Ordering};
    use windows_sys::Win32::Foundation::{CloseHandle, GetLastError, ERROR_ALREADY_EXISTS, HANDLE};
    use windows_sys::Win32::System::Threading::CreateMutexW;
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        AllowSetForegroundWindow, FindWindowW, GetWindowThreadProcessId, PostMessageW,
    };

    static MUTEX: AtomicIsize = AtomicIsize::new(0);

    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(Some(0)).collect()
    }

    /// The mutex if nobody else holds it.
    fn try_mutex() -> Option<HANDLE> {
        let name = wide(&format!("Local\\hoyoMILauncher.{}", tag()));
        unsafe {
            let h = CreateMutexW(std::ptr::null(), 0, name.as_ptr());
            if h.is_null() {
                // Cannot tell; do not block the launcher over it.
                return Some(h);
            }
            if GetLastError() == ERROR_ALREADY_EXISTS {
                CloseHandle(h);
                return None;
            }
            Some(h)
        }
    }

    /// Become the running launcher. False if another one already is.
    pub fn acquire() -> bool {
        match try_mutex() {
            Some(h) => {
                MUTEX.store(h as isize, Ordering::Relaxed);
                true
            }
            None => false,
        }
    }

    /// Stop being the running launcher, so that the copy this process is about
    /// to start can take over before this process has exited.
    pub fn release() {
        let h = MUTEX.swap(0, Ordering::Relaxed);
        if h != 0 {
            unsafe { CloseHandle(h as HANDLE) };
        }
    }

    fn post(msg: u32, wparam: usize) -> bool {
        unsafe {
            let hwnd = FindWindowW(wide(TRAY_CLASS).as_ptr(), wide(&tray_title()).as_ptr());
            if hwnd.is_null() {
                return false;
            }
            // Let the running launcher bring its window to the front.
            let mut pid = 0u32;
            GetWindowThreadProcessId(hwnd, &mut pid);
            AllowSetForegroundWindow(pid);
            PostMessageW(hwnd, msg, wparam, 0) != 0
        }
    }

    pub fn show_running() -> bool {
        post(MSG_SHOW, 0)
    }

    /// Whether a launcher is running on this data folder. Asked by a
    /// process that is not one itself (a command-line run).
    pub fn is_running() -> bool {
        match try_mutex() {
            Some(h) => {
                if !h.is_null() {
                    unsafe { CloseHandle(h) };
                }
                false
            }
            None => true,
        }
    }

    /// Ask a running launcher to exit and wait until it has. True if none is
    /// running afterwards. `successor`: a launcher is started in its place
    /// right after, which is to go on with its downloads.
    pub fn quit_running(timeout: Duration, successor: bool) -> bool {
        let deadline = std::time::Instant::now() + timeout;
        let mut asked = false;
        loop {
            if !is_running() {
                return true;
            }
            if !asked {
                asked = post(MSG_QUIT, if successor { HANDING_OVER } else { 0 });
            }
            if std::time::Instant::now() >= deadline {
                return false;
            }
            std::thread::sleep(Duration::from_millis(150));
        }
    }
}

#[cfg(not(windows))]
mod imp {
    use super::*;

    pub fn acquire() -> bool {
        true
    }
    pub fn release() {}
    pub fn show_running() -> bool {
        false
    }
    pub fn is_running() -> bool {
        false
    }
    pub fn quit_running(_timeout: Duration, _successor: bool) -> bool {
        true
    }
}

pub use imp::{acquire, is_running, quit_running, release, show_running};
