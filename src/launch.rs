//! Starting the game process and waiting for it to exit, and finding a game
//! again that a launcher before this one started.

use crate::settings::GameSettings;
use anyhow::{bail, Result};
use serde::{Deserialize, Serialize};
use std::path::Path;

/// A process as Windows tells it from every other: by its id, and by when
/// it was created, since an id is given out again once its process is gone.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProcessRef {
    pub pid: u32,
    /// In Windows' own count: units of 100 ns since 1601.
    pub created: u64,
}

/// Whether the process found under an id is the one `wanted`, and still
/// there to be waited for. `created`: when the one found was created;
/// `ended`: it has exited (Windows keeps a process that has, for as long as
/// anybody holds it open).
fn is_the_same(wanted: ProcessRef, created: u64, ended: bool) -> bool {
    !ended && wanted.pid != 0 && created == wanted.created
}

/// Build the command line from the per-game launch settings.
pub fn build_args(gs: &GameSettings) -> String {
    let mut args: Vec<String> = Vec::new();
    if gs.custom_resolution {
        args.push(format!("-screen-width {}", gs.width));
        args.push(format!("-screen-height {}", gs.height));
        args.push(format!(
            "-screen-fullscreen {}",
            if gs.fullscreen { 1 } else { 0 }
        ));
    }
    if gs.borderless {
        args.push("-popupwindow".into());
    }
    let extra = gs.launch_args.trim();
    if !extra.is_empty() {
        args.push(extra.to_string());
    }
    args.join(" ")
}

/// Launch `exe` and block until it exits. Uses the shell so that games that
/// require elevation show the normal UAC prompt. `started` is called once
/// the game is running, with its process where Windows says which it is.
#[cfg(windows)]
pub fn launch_and_wait(exe: &Path, args: &str, started: impl FnOnce(Option<ProcessRef>)) -> Result<()> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Foundation::CloseHandle;
    use windows_sys::Win32::System::Threading::{WaitForSingleObject, INFINITE};
    use windows_sys::Win32::UI::Shell::{
        ShellExecuteExW, SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW,
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;

    fn wide(s: &std::ffi::OsStr) -> Vec<u16> {
        s.encode_wide().chain(Some(0)).collect()
    }
    let file = wide(exe.as_os_str());
    let dir = wide(exe.parent().map(|p| p.as_os_str()).unwrap_or_default());
    let params = wide(std::ffi::OsStr::new(args));
    let verb = wide(std::ffi::OsStr::new("open"));

    let mut info: SHELLEXECUTEINFOW = unsafe { std::mem::zeroed() };
    info.cbSize = std::mem::size_of::<SHELLEXECUTEINFOW>() as u32;
    info.fMask = SEE_MASK_NOCLOSEPROCESS;
    info.lpVerb = verb.as_ptr();
    info.lpFile = file.as_ptr();
    info.lpParameters = params.as_ptr();
    info.lpDirectory = dir.as_ptr();
    info.nShow = SW_SHOWNORMAL;

    let ok = unsafe { ShellExecuteExW(&mut info) };
    if ok == 0 {
        bail!(
            "failed to start {}: {}",
            exe.display(),
            std::io::Error::last_os_error()
        );
    }
    if info.hProcess.is_null() {
        started(None);
        return Ok(());
    }
    started(imp::identity(info.hProcess));
    unsafe {
        WaitForSingleObject(info.hProcess, INFINITE);
        CloseHandle(info.hProcess);
    }
    Ok(())
}

/// A game found running again: see `rejoin`.
#[cfg(windows)]
pub struct Rejoined(windows_sys::Win32::Foundation::HANDLE);

// A handle to a process may be waited on from any thread.
#[cfg(windows)]
unsafe impl Send for Rejoined {}

#[cfg(windows)]
impl Rejoined {
    /// Block until the game exits.
    pub fn wait(self) {
        use windows_sys::Win32::System::Threading::{WaitForSingleObject, INFINITE};
        unsafe { WaitForSingleObject(self.0, INFINITE) };
    }
}

#[cfg(windows)]
impl Drop for Rejoined {
    fn drop(&mut self) {
        unsafe { windows_sys::Win32::Foundation::CloseHandle(self.0) };
    }
}

/// Find the process `wanted` again, to wait for it as the launcher that
/// started it did. `None` if it is gone, if what has its id by now is
/// another process, or if Windows will not let it be looked at. It is opened
/// with leave to wait for it and to ask when it was created, and no more:
/// that much Windows gives for a game that runs with administrator rights
/// as well.
#[cfg(windows)]
pub fn rejoin(wanted: ProcessRef) -> Option<Rejoined> {
    use windows_sys::Win32::Foundation::WAIT_TIMEOUT;
    use windows_sys::Win32::System::Threading::{OpenProcess, WaitForSingleObject, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SYNCHRONIZE};
    if wanted.pid == 0 {
        return None;
    }
    let handle = unsafe { OpenProcess(PROCESS_SYNCHRONIZE | PROCESS_QUERY_LIMITED_INFORMATION, 0, wanted.pid) };
    if handle.is_null() {
        return None;
    }
    // Closed again with this, if the process is not the one.
    let found = Rejoined(handle);
    let created = imp::identity(handle)?.created;
    let ended = unsafe { WaitForSingleObject(handle, 0) } != WAIT_TIMEOUT;
    is_the_same(wanted, created, ended).then_some(found)
}

#[cfg(windows)]
mod imp {
    use super::ProcessRef;
    use windows_sys::Win32::Foundation::{FILETIME, HANDLE};
    use windows_sys::Win32::System::Threading::{GetProcessId, GetProcessTimes};

    /// Which process `handle` is of.
    pub fn identity(handle: HANDLE) -> Option<ProcessRef> {
        let zero = FILETIME { dwLowDateTime: 0, dwHighDateTime: 0 };
        let (mut created, mut exited, mut kernel, mut user) = (zero, zero, zero, zero);
        let pid = unsafe { GetProcessId(handle) };
        if pid == 0 || unsafe { GetProcessTimes(handle, &mut created, &mut exited, &mut kernel, &mut user) } == 0 {
            return None;
        }
        Some(ProcessRef { pid, created: (created.dwHighDateTime as u64) << 32 | created.dwLowDateTime as u64 })
    }
}

#[cfg(not(windows))]
pub fn launch_and_wait(exe: &Path, args: &str, started: impl FnOnce(Option<ProcessRef>)) -> Result<()> {
    let mut cmd = std::process::Command::new(exe);
    if let Some(dir) = exe.parent() {
        cmd.current_dir(dir);
    }
    cmd.args(args.split_whitespace());
    let mut child = cmd.spawn()?;
    started(None);
    let status = child.wait()?;
    if !status.success() {
        bail!("game exited with {}", status);
    }
    Ok(())
}

/// A game found running again: nowhere but on Windows.
#[cfg(not(windows))]
pub struct Rejoined;

#[cfg(not(windows))]
impl Rejoined {
    pub fn wait(self) {}
}

#[cfg(not(windows))]
pub fn rejoin(_wanted: ProcessRef) -> Option<Rejoined> {
    None
}

/// Open a folder or URL with the system default handler.
pub fn open_path(target: &str) {
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStrExt;
        use windows_sys::Win32::UI::Shell::ShellExecuteW;
        use windows_sys::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
        let w: Vec<u16> = std::ffi::OsStr::new(target)
            .encode_wide()
            .chain(Some(0))
            .collect();
        let verb: Vec<u16> = "open\0".encode_utf16().collect();
        unsafe {
            ShellExecuteW(
                std::ptr::null_mut(),
                verb.as_ptr(),
                w.as_ptr(),
                std::ptr::null(),
                std::ptr::null(),
                SW_SHOWNORMAL,
            );
        }
    }
    #[cfg(not(windows))]
    {
        let _ = std::process::Command::new("xdg-open").arg(target).spawn();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_process_is_the_same_only_with_its_id_and_its_time_of_creation() {
        let noted = ProcessRef { pid: 4321, created: 134_000_000_000_000_000 };
        assert!(is_the_same(noted, noted.created, false));
        // The id has been given to a process created since.
        assert!(!is_the_same(noted, noted.created + 1, false));
        assert!(!is_the_same(noted, noted.created + 9_000_000_000, false));
        assert!(!is_the_same(noted, 0, false));
        // The game has exited, and somebody still holds it open.
        assert!(!is_the_same(noted, noted.created, true));
        // No process has the id 0.
        assert!(!is_the_same(ProcessRef { pid: 0, created: 0 }, 0, false));
    }

    #[cfg(windows)]
    #[test]
    fn a_running_process_is_found_again_and_no_other_in_its_place() {
        use std::os::windows::io::AsRawHandle;
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        // A process of this test's own, which stays until it is let go.
        let mut child = std::process::Command::new("cmd.exe")
            .args(["/c", "pause"])
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::null())
            .creation_flags(CREATE_NO_WINDOW)
            .spawn()
            .unwrap();
        let noted = imp::identity(child.as_raw_handle() as _).unwrap();
        assert_eq!(noted.pid, child.id());
        assert!(noted.created > 0);
        let found = rejoin(noted).expect("it is running");
        // Not under another time of creation: that would be a later process with its id.
        assert!(rejoin(ProcessRef { created: noted.created - 1, ..noted }).is_none());
        assert!(rejoin(ProcessRef { pid: 0, ..noted }).is_none());
        // It ends, and the wait for it with it.
        drop(child.stdin.take());
        let waited = std::thread::spawn(move || found.wait());
        child.wait().unwrap();
        waited.join().unwrap();
        // Held open by `child`, so still to be found under its id: but not running.
        assert!(rejoin(noted).is_none());
    }
}
