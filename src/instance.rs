//! One running launcher per data folder. Starting it a second time brings the
//! first one's window back instead of opening another.
//!
//! The running launcher is reached through its tray window (see `tray`),
//! which exists whether or not the main window is visible. One that is on
//! its way out (quit a moment ago, its downloads still being stopped) has
//! no window to bring back: a launcher started meanwhile waits for it to be
//! gone and takes its place, where the start used to come to nothing.
//!
//! The first may have been started as administrator and the second not.
//! Windows then keeps the second from the mutex they tell each other by,
//! which says as much as having it would: it is there. A mutex with rights
//! for everybody would do too, but not beside a launcher from before it.
//! And Windows lets no message through to the first, except those that the
//! first says it takes: see `let_through`.

use std::time::Duration;

/// Sent to the tray window: show the main window. A launcher that is
/// doing so answers `SHOWN`.
pub const MSG_SHOW: u32 = 0x8000 + 2;
pub const SHOWN: isize = 1;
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

/// What the running launcher made of being asked for its window.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Asked {
    /// It is showing it.
    Shown,
    /// It is there and did not say so. It is on its way out; or it is a
    /// launcher from before there was an answer, which has shown its
    /// window all the same.
    Silent,
    /// It has no tray window to ask: not yet, as it starts, or no more,
    /// as it ends.
    Absent,
}

/// How often a start that waits for the launcher before it looks again.
const LOOK_EVERY: Duration = Duration::from_millis(150);

/// What a start does that found a launcher on its data folder already.
/// `ask` asks that one for its window, `acquire` tries to become the
/// running launcher, `wait` lets a moment pass, at most `looks` times.
/// Returns whether this start has become the running launcher: only ever by
/// `acquire`, so there are never two.
fn follow(mut ask: impl FnMut() -> Asked, mut acquire: impl FnMut() -> bool, mut wait: impl FnMut(), looks: u32) -> bool {
    let mut asked = ask();
    for _ in 0..looks {
        if asked == Asked::Shown {
            return false;
        }
        wait();
        if acquire() {
            return true;
        }
        // One that had no tray window may have one by now: it was starting.
        // One that had is not asked again: a launcher from before there was
        // an answer would be pulled to the front with every asking.
        if asked == Asked::Absent {
            asked = ask();
        }
    }
    false
}

#[cfg(windows)]
mod imp {
    use super::*;
    use crate::util::wide;
    use std::sync::atomic::{AtomicIsize, AtomicU32, Ordering};
    use windows_sys::Win32::Foundation::{CloseHandle, GetLastError, ERROR_ACCESS_DENIED, ERROR_ALREADY_EXISTS, HANDLE, HWND};
    use windows_sys::Win32::System::Threading::CreateMutexW;
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        AllowSetForegroundWindow, ChangeWindowMessageFilterEx, FindWindowW, GetWindowThreadProcessId, PostMessageW, SendMessageTimeoutW,
        MSGFLT_ALLOW, SMTO_ABORTIFHUNG,
    };

    static MUTEX: AtomicIsize = AtomicIsize::new(0);
    /// Windows' code for why the mutex could be neither made nor found,
    /// until `trouble` takes it.
    static TROUBLE: AtomicU32 = AtomicU32::new(0);

    /// What asking for the mutex `name` came to.
    pub(super) enum Mutex {
        Ours(HANDLE),
        /// Another process has it.
        Taken,
        /// Neither can be told. Windows' code for why.
        Unclear(u32),
    }

    pub(super) fn mutex(name: &str) -> Mutex {
        unsafe {
            let h = CreateMutexW(std::ptr::null(), 0, wide(name).as_ptr());
            let code = GetLastError();
            if h.is_null() {
                // Not ours to have, and so there: a launcher that runs as
                // administrator made it, and this process does not. Taken
                // for "nobody has it", this was how two came to run on one
                // data folder.
                return if code == ERROR_ACCESS_DENIED { Mutex::Taken } else { Mutex::Unclear(code) };
            }
            if code == ERROR_ALREADY_EXISTS {
                CloseHandle(h);
                return Mutex::Taken;
            }
            Mutex::Ours(h)
        }
    }

    /// The mutex if nobody else holds it.
    fn try_mutex() -> Option<HANDLE> {
        match mutex(&format!("Local\\hoyoMILauncher.{}", tag())) {
            Mutex::Ours(h) => Some(h),
            Mutex::Taken => None,
            // Cannot tell; do not block the launcher over it.
            Mutex::Unclear(code) => {
                TROUBLE.store(code, Ordering::Relaxed);
                Some(std::ptr::null_mut())
            }
        }
    }

    /// What kept this process from finding out whether another launcher is
    /// running, if anything did: for the log, once it is begun.
    pub fn trouble() -> Option<String> {
        let code = TROUBLE.swap(0, Ordering::Relaxed);
        (code != 0).then(|| {
            let why = std::io::Error::from_raw_os_error(code as i32);
            format!("cannot tell whether another launcher is running on this data folder, and going on as if none were: {}", why)
        })
    }

    /// Have the tray window `hwnd` of a launcher that runs as administrator
    /// take what the rest of the user's programs, which do not, may send
    /// it: `taskbar_created`, by which Windows' taskbar says that it has
    /// started anew and the icon has to be added again, and the two
    /// messages of this module. Everything else stays shut out.
    ///
    /// `MSG_SHOW` does what a click on the icon does. `MSG_QUIT` ends a
    /// launcher with more rights than the sender has, and is let through
    /// because both that send it need it: the uninstall in Windows' list of
    /// installed apps and a newer exe that puts itself in place run with
    /// the user's own rights, whatever the launcher runs with, and could do
    /// no more than leave the old one running. What a program of ill will
    /// gets out of it is the downloads stopped, as "Quit" stops them, to go
    /// on from where they were; nothing is run for it, and nothing of its
    /// making is read. It can do worse to the user's files without asking.
    ///
    /// Only for such a launcher: to one with the user's own rights these
    /// programs can talk anyway, and it need not listen to those with fewer
    /// still (what runs in a browser's sandbox).
    pub fn let_through(hwnd: HWND, taskbar_created: u32) {
        if !crate::access::elevated() && !crate::access::rehearsal() {
            return;
        }
        for msg in [MSG_SHOW, MSG_QUIT, taskbar_created] {
            if msg != 0 && unsafe { ChangeWindowMessageFilterEx(hwnd, msg, MSGFLT_ALLOW, std::ptr::null_mut()) } == 0 {
                crate::note!("message {} of programs without administrator rights does not get through: {}", msg, std::io::Error::last_os_error());
            }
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

    /// The running launcher's tray window, if it has one, having let that
    /// launcher bring its window to the front.
    fn tray_window() -> Option<HWND> {
        unsafe {
            let hwnd = FindWindowW(wide(TRAY_CLASS).as_ptr(), wide(&tray_title()).as_ptr());
            if hwnd.is_null() {
                return None;
            }
            let mut pid = 0u32;
            GetWindowThreadProcessId(hwnd, &mut pid);
            AllowSetForegroundWindow(pid);
            Some(hwnd)
        }
    }

    /// Post `msg` to the running launcher: whether it is on its way.
    /// `None`: Windows does not let it through, now or later. That launcher
    /// runs as administrator and is from before `let_through`.
    fn post(msg: u32, wparam: usize) -> Option<bool> {
        let Some(hwnd) = tray_window() else { return Some(false) };
        unsafe {
            let posted = PostMessageW(hwnd, msg, wparam, 0) != 0;
            (posted || GetLastError() != ERROR_ACCESS_DENIED).then_some(posted)
        }
    }

    /// Ask the running launcher for its window. Sent rather than posted,
    /// for the answer, and not waited on for long: all the launcher does
    /// before it answers is pass the wish on to its window's thread.
    fn show_running() -> Asked {
        let Some(hwnd) = tray_window() else { return Asked::Absent };
        let mut answer = 0usize;
        let sent = unsafe { SendMessageTimeoutW(hwnd, MSG_SHOW, 0, 0, SMTO_ABORTIFHUNG, 1000, &mut answer) };
        if sent != 0 && answer as isize == SHOWN {
            Asked::Shown
        } else {
            Asked::Silent
        }
    }

    /// For a start that found a launcher running on its data folder: have
    /// that one show its window, or, where it is on its way out, wait up
    /// to `timeout` for it to be gone and take its place. True if this
    /// process has become the running launcher; false if it has nothing
    /// left to do.
    pub fn show_or_take_over(timeout: Duration) -> bool {
        let looks = (timeout.as_millis() / LOOK_EVERY.as_millis()) as u32;
        follow(show_running, acquire, || std::thread::sleep(LOOK_EVERY), looks)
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
                match post(MSG_QUIT, if successor { HANDING_OVER } else { 0 }) {
                    Some(posted) => asked = posted,
                    // It will not go, however long it is waited for.
                    None => return false,
                }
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
    pub fn show_or_take_over(_timeout: Duration) -> bool {
        follow(|| Asked::Absent, acquire, || {}, 1)
    }
    pub fn is_running() -> bool {
        false
    }
    pub fn trouble() -> Option<String> {
        None
    }
    pub fn quit_running(_timeout: Duration, _successor: bool) -> bool {
        true
    }
}

pub use imp::{acquire, is_running, quit_running, release, show_or_take_over, trouble};
#[cfg(windows)]
pub use imp::let_through;

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    /// A start beside a launcher that answers `answers`, one after the
    /// other (the last of them from then on), and is gone after `gone`
    /// looks, if ever. What became of the start, how often it asked, and
    /// how often it looked.
    fn start(answers: &[Asked], gone: Option<u32>) -> (bool, u32, u32) {
        let (asked, looked) = (Cell::new(0u32), Cell::new(0u32));
        let ask = || {
            asked.set(asked.get() + 1);
            answers[(asked.get() as usize - 1).min(answers.len() - 1)]
        };
        let took = follow(ask, || gone.is_some_and(|after| looked.get() >= after), || looked.set(looked.get() + 1), 50);
        (took, asked.get(), looked.get())
    }

    #[cfg(windows)]
    #[test]
    fn a_mutex_that_is_not_ours_to_have_is_taken() {
        use super::imp::{mutex, Mutex};
        use windows_sys::Win32::Foundation::CloseHandle;
        use windows_sys::Win32::Security::{InitializeAcl, InitializeSecurityDescriptor, SetSecurityDescriptorDacl, ACL, SECURITY_ATTRIBUTES, SECURITY_DESCRIPTOR};
        use windows_sys::Win32::System::Threading::CreateMutexW;
        let name = |what: &str| format!("Local\\hoyoMILauncher.test-{}-{}", what, std::process::id());

        // The usual case: had by the first, taken for the second, and to be
        // had again once the first has gone.
        let Mutex::Ours(first) = mutex(&name("plain")) else { panic!("not ours") };
        assert!(matches!(mutex(&name("plain")), Mutex::Taken));
        unsafe { CloseHandle(first) };
        let Mutex::Ours(again) = mutex(&name("plain")) else { panic!("not ours again") };
        unsafe { CloseHandle(again) };

        // One that lets nobody have it, as that of a launcher running as
        // administrator does not let one that is not.
        let held = unsafe {
            let mut nobody: ACL = std::mem::zeroed();
            assert!(InitializeAcl(&mut nobody, std::mem::size_of::<ACL>() as u32, 2) != 0);
            let mut rights: SECURITY_DESCRIPTOR = std::mem::zeroed();
            let rights = std::ptr::addr_of_mut!(rights).cast();
            assert!(InitializeSecurityDescriptor(rights, 1) != 0 && SetSecurityDescriptorDacl(rights, 1, &nobody, 0) != 0);
            let attributes = SECURITY_ATTRIBUTES { nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32, lpSecurityDescriptor: rights, bInheritHandle: 0 };
            CreateMutexW(&attributes, 0, crate::util::wide(name("closed")).as_ptr())
        };
        assert!(!held.is_null());
        assert!(matches!(mutex(&name("closed")), Mutex::Taken));
        unsafe { CloseHandle(held) };
        assert!(matches!(mutex(&name("closed")), Mutex::Ours(_)));

        // Anything else says nothing about another launcher: no such folder
        // of names.
        assert!(matches!(mutex("Local\\no such folder\\x"), Mutex::Unclear(code) if code != 0));
    }

    #[test]
    fn a_second_start_shows_the_running_launcher_and_is_done() {
        // At once: the healthy case waits for nothing.
        assert_eq!(start(&[Asked::Shown], None), (false, 1, 0));
    }

    #[test]
    fn a_start_beside_a_launcher_on_its_way_out_takes_its_place() {
        // Its tray thread is there and says no (the window was closed for
        // good), or does not answer: gone after a second or so.
        assert_eq!(start(&[Asked::Silent], Some(7)), (true, 1, 7));
        // It was quit from the tray icon, whose window went first.
        assert_eq!(start(&[Asked::Absent], Some(3)), (true, 3, 3));
    }

    #[test]
    fn a_launcher_that_was_only_starting_is_asked_once_it_can_be() {
        // Two double clicks in a row: the first has no tray window yet.
        assert_eq!(start(&[Asked::Absent, Asked::Absent, Asked::Shown], None), (false, 3, 2));
    }

    #[test]
    fn a_launcher_that_does_not_say_is_asked_once_and_never_made_two() {
        // One from before there was an answer has shown its window at the
        // first asking: not asked again, and no second launcher beside it.
        assert_eq!(start(&[Asked::Silent], None), (false, 1, 50));
        // Likewise one that came up while this start waited.
        assert_eq!(start(&[Asked::Absent, Asked::Silent], None), (false, 2, 50));
        // And one that never has a window to ask is waited for, not joined.
        assert_eq!(start(&[Asked::Absent], None), (false, 51, 50));
    }
}
