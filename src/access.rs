//! Write access to install folders.
//!
//! Folders such as `C:\Program Files` are read-only for a normal user. Rather
//! than run the whole launcher as administrator, it asks for administrator
//! rights once (a UAC prompt) to create the folder and give the current user
//! modify rights on it. Everything created below inherits those rights, so
//! later installs, updates and repairs need no further prompt.

use anyhow::{bail, Context, Result};
use std::io;
use std::path::Path;

/// Subcommand the launcher runs itself with, elevated: `grant-dir <dir> <user>`.
pub const GRANT_CMD: &str = "grant-dir";

/// Make sure `dir` exists and can be written to. If it cannot, ask for
/// administrator rights to open up `grant` (`dir` itself or a folder above it).
pub fn ensure_writable(dir: &Path, grant: &Path) -> Result<()> {
    match probe(dir) {
        Ok(()) => return Ok(()),
        Err(e) if e.kind() == io::ErrorKind::PermissionDenied => {}
        Err(e) => return Err(e).with_context(|| format!("cannot create {}", dir.display())),
    }
    let grant = if dir.starts_with(grant) { grant } else { dir };
    elevate_grant(grant)?;
    probe(dir).with_context(|| format!("still no write access to {}", dir.display()))
}

fn probe(dir: &Path) -> io::Result<()> {
    std::fs::create_dir_all(dir)?;
    let file = dir.join(format!(".hoyomi-write-test-{}", std::process::id()));
    std::fs::File::create(&file)?;
    let _ = std::fs::remove_file(&file);
    Ok(())
}

/// Quote one command-line argument the way the Windows argument parser expects.
#[cfg(windows)]
fn quote(arg: &str) -> String {
    let trailing = arg.len() - arg.trim_end_matches('\\').len();
    format!("\"{}{}\"", arg, "\\".repeat(trailing))
}

#[cfg(windows)]
fn elevate_grant(dir: &Path) -> Result<()> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Foundation::{CloseHandle, ERROR_CANCELLED};
    use windows_sys::Win32::System::Threading::{GetExitCodeProcess, WaitForSingleObject, INFINITE};
    use windows_sys::Win32::UI::Shell::{ShellExecuteExW, SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW};
    use windows_sys::Win32::UI::WindowsAndMessaging::SW_HIDE;

    let user = std::env::var("USERNAME").context("cannot tell which user is signed in")?;
    let user = match std::env::var("USERDOMAIN") {
        Ok(domain) if !domain.is_empty() => format!("{}\\{}", domain, user),
        _ => user,
    };
    let exe = std::env::current_exe().context("cannot locate the launcher executable")?;
    let params = format!("{} {} {}", GRANT_CMD, quote(&dir.to_string_lossy()), quote(&user));

    fn wide(s: &std::ffi::OsStr) -> Vec<u16> {
        s.encode_wide().chain(Some(0)).collect()
    }
    let file = wide(exe.as_os_str());
    let params = wide(std::ffi::OsStr::new(&params));
    let verb = wide(std::ffi::OsStr::new("runas"));

    let mut info: SHELLEXECUTEINFOW = unsafe { std::mem::zeroed() };
    info.cbSize = std::mem::size_of::<SHELLEXECUTEINFOW>() as u32;
    info.fMask = SEE_MASK_NOCLOSEPROCESS;
    info.lpVerb = verb.as_ptr();
    info.lpFile = file.as_ptr();
    info.lpParameters = params.as_ptr();
    info.nShow = SW_HIDE as i32;

    if unsafe { ShellExecuteExW(&mut info) } == 0 {
        let err = io::Error::last_os_error();
        if err.raw_os_error() == Some(ERROR_CANCELLED as i32) {
            bail!(
                "{} needs administrator permission and the prompt was declined. \
                 Approve it, or choose a folder outside Program Files",
                dir.display()
            );
        }
        bail!("could not ask for administrator permission: {}", err);
    }
    if info.hProcess.is_null() {
        bail!("could not start the administrator step for {}", dir.display());
    }
    let mut code: u32 = 1;
    unsafe {
        WaitForSingleObject(info.hProcess, INFINITE);
        GetExitCodeProcess(info.hProcess, &mut code);
        CloseHandle(info.hProcess);
    }
    if code != 0 {
        bail!("setting permissions on {} failed (exit code {})", dir.display(), code);
    }
    Ok(())
}

#[cfg(not(windows))]
fn elevate_grant(dir: &Path) -> Result<()> {
    bail!("no write access to {}", dir.display())
}

/// Body of the elevated `grant-dir <dir> <user>` run: create the folder and
/// give `user` modify rights on it and everything below.
pub fn grant_dir_cli(args: &[String]) -> Result<()> {
    let (Some(dir), Some(user)) = (args.first(), args.get(1)) else {
        bail!("usage: {} <folder> <user>", GRANT_CMD);
    };
    let dir = Path::new(dir);
    if !dir.is_absolute() {
        bail!("{} is not an absolute path", dir.display());
    }
    std::fs::create_dir_all(dir).with_context(|| format!("cannot create {}", dir.display()))?;
    grant(dir, user)
}

#[cfg(windows)]
fn grant(dir: &Path, user: &str) -> Result<()> {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    // Full path: this runs elevated, so nothing is looked up on PATH.
    let icacls = Path::new(&std::env::var_os("SystemRoot").unwrap_or_else(|| "C:\\Windows".into()))
        .join("System32")
        .join("icacls.exe");
    let status = std::process::Command::new(icacls)
        .arg(dir)
        .arg("/grant")
        .arg(format!("{}:(OI)(CI)M", user))
        .creation_flags(CREATE_NO_WINDOW)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .context("cannot run icacls")?;
    if !status.success() {
        bail!("icacls failed with {}", status);
    }
    Ok(())
}

#[cfg(not(windows))]
fn grant(_dir: &Path, _user: &str) -> Result<()> {
    Ok(())
}
