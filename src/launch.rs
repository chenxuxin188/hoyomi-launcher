//! Starting the game process and waiting for it to exit.

use crate::settings::GameSettings;
use anyhow::{bail, Result};
use std::path::Path;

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
/// require elevation show the normal UAC prompt.
#[cfg(windows)]
pub fn launch_and_wait(exe: &Path, args: &str, started: impl FnOnce()) -> Result<()> {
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
    info.nShow = SW_SHOWNORMAL as i32;

    let ok = unsafe { ShellExecuteExW(&mut info) };
    if ok == 0 {
        bail!(
            "failed to start {}: {}",
            exe.display(),
            std::io::Error::last_os_error()
        );
    }
    started();
    if !info.hProcess.is_null() {
        unsafe {
            WaitForSingleObject(info.hProcess, INFINITE);
            CloseHandle(info.hProcess);
        }
    }
    Ok(())
}

#[cfg(not(windows))]
pub fn launch_and_wait(exe: &Path, args: &str, started: impl FnOnce()) -> Result<()> {
    let mut cmd = std::process::Command::new(exe);
    if let Some(dir) = exe.parent() {
        cmd.current_dir(dir);
    }
    cmd.args(args.split_whitespace());
    let mut child = cmd.spawn()?;
    started();
    let status = child.wait()?;
    if !status.success() {
        bail!("game exited with {}", status);
    }
    Ok(())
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
                SW_SHOWNORMAL as i32,
            );
        }
    }
    #[cfg(not(windows))]
    {
        let _ = std::process::Command::new("xdg-open").arg(target).spawn();
    }
}
