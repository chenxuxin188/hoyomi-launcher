//! Installing the launcher itself.
//!
//! `hoyomi.exe` is its own installer. Started from anywhere other than its
//! install folder it either
//! * shows the install window (nothing installed yet),
//! * hands over to the installed copy (same or newer version installed), or
//! * replaces the installed copy with itself and then starts it (this one is newer).
//!
//! Where the launcher is installed is recorded in `<data dir>\install.json`;
//! the install folder also holds a marker file, so an installed copy
//! recognises itself even if that record is lost.
//!
//! In a folder the user cannot write to (`C:\Program Files`, the default)
//! the launcher is put, replaced and removed by a run of itself with
//! administrator rights, and the folder is left as closed as it was: see
//! `access`.

use crate::access::{self, Elevated};
use crate::{util, version};
use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};
use std::cmp::Ordering;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

pub const EXE_NAME: &str = "hoyomi.exe";
const MARKER: &str = "hoyomi.install";

/// Subcommands the launcher runs itself with, with administrator rights:
/// `install-self <folder> <user> [protect]`, `remove-self` and `protect-self <user>`.
pub const INSTALL_CMD: &str = "install-self";
pub const REMOVE_CMD: &str = "remove-self";
pub const PROTECT_CMD: &str = "protect-self";

#[derive(Serialize, Deserialize, Default)]
#[serde(default)]
struct Record {
    path: PathBuf,
    version: String,
    /// Shortcut files created at install time, removed again on uninstall.
    shortcuts: Vec<PathBuf>,
}

fn record_path() -> PathBuf {
    util::data_dir().join("install.json")
}

fn load_record() -> Option<Record> {
    let rec: Record = serde_json::from_slice(&std::fs::read(record_path()).ok()?).ok()?;
    rec.path.join(EXE_NAME).is_file().then_some(rec)
}

fn save_record(rec: &Record) -> Result<()> {
    let path = record_path();
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    std::fs::write(&path, serde_json::to_vec_pretty(rec)?).with_context(|| format!("cannot write {}", path.display()))
}

/// `C:\Program Files\hoyoMI Launcher`.
pub fn default_dir() -> PathBuf {
    std::env::var_os("ProgramFiles")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("C:\\Program Files"))
        .join("hoyoMI Launcher")
}

/// Where the launcher is installed, if it is. Read once per run.
pub fn installed_dir() -> Option<PathBuf> {
    static DIR: OnceLock<Option<PathBuf>> = OnceLock::new();
    DIR.get_or_init(|| load_record().map(|r| r.path)).clone()
}

/// The folder this process is installed in, if it is the installed copy
/// (as opposed to a portable run). Told by the marker next to the exe, not
/// by the record, which is the user's to write.
pub fn own_dir() -> Option<PathBuf> {
    let dir = std::env::current_exe().ok()?.parent()?.to_path_buf();
    dir.join(MARKER).is_file().then_some(dir)
}

/// Whether this process is the installed copy.
pub fn is_installed_copy() -> bool {
    own_dir().is_some()
}

/// Run where the exe is, without installing: debug builds, `--portable`, or
/// the `HOYOMI_PORTABLE` environment variable.
fn portable() -> bool {
    cfg!(debug_assertions)
        || std::env::var_os("HOYOMI_PORTABLE").is_some()
        || std::env::args().any(|a| a == "--portable")
}

fn same_file(a: &Path, b: &Path) -> bool {
    match (a.canonicalize(), b.canonicalize()) {
        (Ok(a), Ok(b)) => a.to_string_lossy().eq_ignore_ascii_case(&b.to_string_lossy()),
        _ => false,
    }
}

pub(crate) fn sibling(exe: &Path, suffix: &str) -> PathBuf {
    let mut name = exe.file_name().unwrap_or_default().to_os_string();
    name.push(suffix);
    exe.with_file_name(name)
}

/// Put `source` in place of `target`. A running exe cannot be overwritten on
/// Windows but it can be renamed, so the old file is moved aside first and
/// deleted on the next start.
pub fn replace_exe(target: &Path, source: &Path) -> Result<()> {
    let old = sibling(target, ".old");
    if target.exists() {
        let _ = std::fs::remove_file(&old);
        std::fs::rename(target, &old).with_context(|| format!("cannot replace {}", target.display()))?;
    }
    if let Err(e) = std::fs::copy(source, target) {
        let _ = std::fs::rename(&old, target);
        return Err(e).with_context(|| format!("cannot write {}", target.display()));
    }
    let _ = std::fs::remove_file(&old);
    Ok(())
}

/// Put `new`, a file in the same folder, in place of `target`. What was
/// there is moved aside (it may be running) and deleted when it can be.
pub fn swap_in(target: &Path, new: &Path) -> Result<()> {
    let old = sibling(target, ".old");
    let _ = std::fs::remove_file(&old);
    if target.exists() {
        std::fs::rename(target, &old).with_context(|| format!("cannot replace {}", target.display()))?;
    }
    if let Err(e) = std::fs::rename(new, target) {
        let _ = std::fs::rename(&old, target);
        return Err(e).with_context(|| format!("cannot write {}", target.display()));
    }
    if old.exists() && std::fs::remove_file(&old).is_err() {
        delete_at_restart(&old);
    }
    Ok(())
}

/// Have Windows delete `file` when it next starts: for an exe still running
/// in a folder that only a run with administrator rights, such as this one,
/// can delete in.
fn delete_at_restart(file: &Path) {
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStrExt;
        use windows_sys::Win32::Storage::FileSystem::{MoveFileExW, MOVEFILE_DELAY_UNTIL_REBOOT};
        let wide: Vec<u16> = file.as_os_str().encode_wide().chain(Some(0)).collect();
        unsafe { MoveFileExW(wide.as_ptr(), std::ptr::null(), MOVEFILE_DELAY_UNTIL_REBOOT) };
    }
    #[cfg(not(windows))]
    let _ = file;
}

/// Start another copy of the launcher and leave it running.
pub fn launch(exe: &Path, args: &[String]) -> Result<()> {
    let mut cmd = std::process::Command::new(exe);
    cmd.args(args);
    if let Some(dir) = exe.parent() {
        cmd.current_dir(dir);
    }
    cmd.spawn().with_context(|| format!("cannot start {}", exe.display()))?;
    Ok(())
}

/// Record that the installed copy is now at `version` (after a self-update).
pub fn note_version(version: &str) {
    if let Some(mut rec) = load_record() {
        if rec.version != version {
            rec.version = version.to_string();
            let _ = save_record(&rec);
        }
    }
}

#[derive(Clone, Copy)]
pub struct Shortcuts {
    pub desktop: bool,
    pub start_menu: bool,
}

/// Create a `.lnk` through the shell's own scripting object. The paths travel
/// as environment variables so nothing in them is parsed as script.
#[cfg(windows)]
fn create_shortcut(link: &Path, target: &Path) -> Result<()> {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    if let Some(dir) = link.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let powershell = Path::new(&std::env::var_os("SystemRoot").unwrap_or_else(|| "C:\\Windows".into()))
        .join("System32\\WindowsPowerShell\\v1.0\\powershell.exe");
    let status = std::process::Command::new(powershell)
        .args(["-NoProfile", "-NonInteractive", "-ExecutionPolicy", "Bypass", "-Command"])
        .arg(
            "$s = (New-Object -ComObject WScript.Shell).CreateShortcut($env:HOYOMI_LNK); \
             $s.TargetPath = $env:HOYOMI_TARGET; $s.WorkingDirectory = $env:HOYOMI_WORKDIR; $s.Save()",
        )
        .env("HOYOMI_LNK", link)
        .env("HOYOMI_TARGET", target)
        .env("HOYOMI_WORKDIR", target.parent().unwrap_or(Path::new(".")))
        .creation_flags(CREATE_NO_WINDOW)
        .status()
        .context("cannot run PowerShell")?;
    if !status.success() || !link.is_file() {
        bail!("could not create {}", link.display());
    }
    Ok(())
}

#[cfg(not(windows))]
fn create_shortcut(_link: &Path, _target: &Path) -> Result<()> {
    Ok(())
}

/// Put the exe `me` and the marker in `dir`, which can be written to.
fn place(dir: &Path, me: &Path) -> Result<()> {
    let target = dir.join(EXE_NAME);
    if !same_file(&target, me) {
        replace_exe(&target, me)?;
    }
    std::fs::write(dir.join(MARKER), version::CURRENT).with_context(|| format!("cannot write to {}", dir.display()))
}

/// Body of the `install-self <folder> <user> [protect]` run, which has
/// administrator rights: this exe puts itself in the folder. With
/// `protect`, rights an earlier version gave the user on the folder are
/// taken back.
pub fn install_elevated(args: &[String]) -> Result<()> {
    let (Some(dir), Some(user)) = (args.first(), args.get(1)) else {
        bail!("usage: {} <folder> <user> [protect]", INSTALL_CMD);
    };
    let dir = Path::new(dir);
    if access::is_too_broad(dir) {
        bail!("{} is not a folder to install the launcher in: choose one of its own", dir.display());
    }
    // Rights are changed only on what is the launcher's already.
    let ours = dir.join(MARKER).is_file();
    std::fs::create_dir_all(dir).with_context(|| format!("cannot create {}", dir.display()))?;
    place(dir, &std::env::current_exe()?)?;
    if ours && args.get(2).is_some_and(|a| a == "protect") {
        access::protect(dir, user)?;
    }
    Ok(())
}

/// Whether the launcher's own folder is one an earlier version opened up:
/// in a place that takes administrator rights, yet the user's to write in.
/// Looked at once per run, and again after `protect`.
pub fn unprotected() -> bool {
    match OPEN.load(std::sync::atomic::Ordering::Relaxed) {
        0 => {
            let open = own_dir().is_some_and(|dir| access::opened_up(&dir) || access::rehearsal());
            OPEN.store(if open { 2 } else { 1 }, std::sync::atomic::Ordering::Relaxed);
            open
        }
        state => state == 2,
    }
}

static OPEN: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(0);

/// Close the launcher's own folder again (see `unprotected`): one prompt.
pub fn protect() -> Result<()> {
    let outcome = access::run_elevated(&[PROTECT_CMD.to_string(), access::user()?]);
    OPEN.store(0, std::sync::atomic::Ordering::Relaxed);
    match outcome? {
        Elevated::Exit(0) => Ok(()),
        Elevated::Exit(code) => bail!("changing the rights on the launcher's folder failed (exit code {})", code),
        Elevated::Declined => bail!("this needs administrator permission and the prompt was declined"),
    }
}

/// Body of the `protect-self <user>` run, which has administrator rights.
pub fn protect_elevated(args: &[String]) -> Result<()> {
    let user = args.first().with_context(|| format!("usage: {} <user>", PROTECT_CMD))?;
    let dir = own_dir().context("this copy of the launcher is not installed")?;
    access::protect(&dir, user)
}

/// Install (or update) the launcher in `dir` from the running exe. `shortcuts`
/// is `None` when updating an existing install, whose shortcuts stay as they are.
pub fn install_to(dir: &Path, shortcuts: Option<Shortcuts>) -> Result<PathBuf> {
    if !dir.is_absolute() {
        bail!("{} is not an absolute path", dir.display());
    }
    let me = std::env::current_exe().context("cannot locate the launcher executable")?;
    let target = dir.join(EXE_NAME);
    match access::probe(dir) {
        // A folder of the user's own.
        Ok(()) if !access::opened_up(dir) && !access::rehearsal() => place(dir, &me)?,
        // One that takes administrator rights to write in, or that an earlier
        // version opened up for the user and that is now closed again: this
        // exe puts itself there in a run of its own with those rights.
        probed => {
            let opened = probed.is_ok();
            if let Err(e) = probed {
                if e.kind() != std::io::ErrorKind::PermissionDenied {
                    return Err(e).with_context(|| format!("cannot create {}", dir.display()));
                }
            }
            let mut args = vec![INSTALL_CMD.to_string(), dir.to_string_lossy().into_owned(), access::user()?];
            if opened {
                args.push("protect".into());
            }
            match access::run_elevated(&args)? {
                Elevated::Exit(0) if target.is_file() && dir.join(MARKER).is_file() => {}
                Elevated::Exit(code) => bail!("installing to {} failed (exit code {})", dir.display(), code),
                Elevated::Declined => bail!(
                    "{} needs administrator permission and the prompt was declined. \
                     Approve it, or choose a folder outside Program Files",
                    dir.display()
                ),
            }
        }
    }

    let mut rec = load_record().filter(|r| same_file(&r.path, dir)).unwrap_or_default();
    rec.path = dir.to_path_buf();
    rec.version = version::CURRENT.to_string();
    if let Some(s) = shortcuts {
        let mut links = Vec::new();
        if s.desktop {
            links.extend(dirs::desktop_dir().map(|d| d.join("hoyoMI Launcher.lnk")));
        }
        if s.start_menu {
            links.extend(
                dirs::data_dir().map(|d| d.join("Microsoft\\Windows\\Start Menu\\Programs\\hoyoMI Launcher.lnk")),
            );
        }
        for link in links {
            // A missing shortcut is not worth failing the install over.
            if create_shortcut(&link, &target).is_ok() && !rec.shortcuts.contains(&link) {
                rec.shortcuts.push(link);
            }
        }
    }
    save_record(&rec)?;
    Ok(target)
}

/// Remove the installed launcher: shortcuts, the install record and the exe.
/// Games, their folders and the launcher's settings are left alone.
#[cfg(windows)]
pub fn uninstall() -> Result<()> {
    let dir = own_dir().context("this copy of the launcher is not installed")?;
    if access::writable(&dir) && !access::rehearsal() {
        remove_here()?;
    } else {
        match access::run_elevated(&[REMOVE_CMD.to_string()])? {
            Elevated::Exit(0) => {}
            Elevated::Exit(code) => bail!("removing the launcher failed (exit code {})", code),
            Elevated::Declined => bail!("removing the launcher needs administrator permission and the prompt was declined"),
        }
    }
    // Only now that it is going: the rest is the user's own.
    if let Some(rec) = load_record() {
        for link in rec.shortcuts {
            let _ = std::fs::remove_file(link);
        }
    }
    let _ = std::fs::remove_file(record_path());
    Ok(())
}

/// Take the installed launcher this exe is out of its folder. Also the
/// body of the `remove-self` run, which has administrator rights.
#[cfg(windows)]
pub fn remove_here() -> Result<()> {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    let me = std::env::current_exe()?;
    let dir = own_dir().context("this copy of the launcher is not installed")?;
    std::fs::remove_file(dir.join(MARKER)).with_context(|| format!("cannot change {}", dir.display()))?;
    // A running exe cannot be deleted; a detached command does it a few
    // seconds after the launcher has exited. `rmdir` only removes the folder
    // if nothing else (such as a Games folder) is left in it. The paths
    // travel as environment variables so nothing in them is parsed as a
    // command, and the tools are named by where Windows has them.
    let system = access::system_dir();
    std::process::Command::new(system.join("cmd.exe"))
        .raw_arg(format!(
            "/d /c \"\"{}\" -n 6 127.0.0.1 >nul & del /f /q \"%HOYOMI_RM_EXE%\" & \
             del /f /q \"%HOYOMI_RM_EXE%.old\" 2>nul & rmdir \"%HOYOMI_RM_DIR%\" 2>nul\"",
            system.join("ping.exe").display()
        ))
        .env("HOYOMI_RM_EXE", &me)
        .env("HOYOMI_RM_DIR", &dir)
        .current_dir(&system)
        .creation_flags(CREATE_NO_WINDOW)
        .spawn()
        .context("cannot schedule removal of the launcher")?;
    Ok(())
}

#[cfg(not(windows))]
pub fn remove_here() -> Result<()> {
    bail!("not supported on this platform")
}

#[cfg(not(windows))]
pub fn uninstall() -> Result<()> {
    bail!("not supported on this platform")
}

pub fn message_box(text: &str) {
    #[cfg(windows)]
    unsafe {
        use windows_sys::Win32::UI::WindowsAndMessaging::{MessageBoxW, MB_ICONERROR, MB_OK};
        let wide = |s: &str| s.encode_utf16().chain(Some(0)).collect::<Vec<u16>>();
        MessageBoxW(
            std::ptr::null_mut(),
            wide(text).as_ptr(),
            wide("hoyoMI Launcher").as_ptr(),
            MB_OK | MB_ICONERROR,
        );
    }
    #[cfg(not(windows))]
    eprintln!("{}", text);
}

pub enum Startup {
    /// Carry on and show the launcher.
    Run,
    /// Nothing is installed yet: show the install window.
    Installer,
    /// The installed copy has been started; this process is done.
    Exit,
}

/// Decide what this process should be, before any window is created.
pub fn on_startup() -> Startup {
    let Ok(me) = std::env::current_exe() else { return Startup::Run };
    // Left behind by an update that replaced the exe while it was running.
    let _ = std::fs::remove_file(sibling(&me, ".old"));
    let _ = std::fs::remove_file(sibling(&me, ".new"));
    if portable() {
        return Startup::Run;
    }
    if is_installed_copy() {
        // Keep the record pointing here and at the right version.
        let dir = me.parent().unwrap_or(Path::new(".")).to_path_buf();
        let stale = load_record().map_or(true, |r| !same_file(&r.path, &dir) || r.version != version::CURRENT);
        if stale {
            let mut rec = load_record().filter(|r| same_file(&r.path, &dir)).unwrap_or_default();
            rec.path = dir;
            rec.version = version::CURRENT.to_string();
            let _ = save_record(&rec);
        }
        return Startup::Run;
    }
    let Some(rec) = load_record() else { return Startup::Installer };
    let target = rec.path.join(EXE_NAME);
    if version::compare(version::CURRENT, &rec.version) == Ordering::Greater {
        // The installed copy may be running: it stops its downloads and exits.
        crate::instance::quit_running(std::time::Duration::from_secs(10));
        if let Err(e) = install_to(&rec.path, None) {
            let text = crate::i18n::tr1(
                crate::settings::Settings::load().language,
                "无法更新已安装的启动器，将启动现有版本 {}。",
                "Could not update the installed launcher; starting version {} instead.",
                &rec.version,
            );
            message_box(&format!("{}\n\n{:#}", text, e));
        }
    }
    let args: Vec<String> = std::env::args().skip(1).collect();
    if let Err(e) = launch(&target, &args) {
        message_box(&format!("{:#}", e));
    }
    Startup::Exit
}

/// `hoyomi self-install <folder> [--no-shortcuts]`: install without the window.
pub fn cli(args: &[String]) -> Result<()> {
    let dir = args.first().context("usage: hoyomi self-install <folder> [--no-shortcuts]")?;
    let on = !args.iter().any(|a| a == "--no-shortcuts");
    let target = install_to(Path::new(dir), Some(Shortcuts { desktop: on, start_menu: on }))?;
    println!("installed {} to {}", version::CURRENT, target.display());
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_new_exe_takes_the_place_of_the_old() {
        let dir = std::env::temp_dir().join(format!("hoyomi-swap-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let (target, new) = (dir.join(EXE_NAME), dir.join("hoyomi.exe.new"));
        // Nothing there yet.
        std::fs::write(&new, b"one").unwrap();
        swap_in(&target, &new).unwrap();
        assert_eq!(std::fs::read(&target).unwrap(), b"one");
        // In place of what is there, with an old one left over from before.
        std::fs::write(sibling(&target, ".old"), b"zero").unwrap();
        std::fs::write(&new, b"two").unwrap();
        swap_in(&target, &new).unwrap();
        assert_eq!(std::fs::read(&target).unwrap(), b"two");
        assert!(!new.exists() && !sibling(&target, ".old").exists());
        // Nothing to put there: what is there stays.
        assert!(swap_in(&target, &new).is_err());
        assert_eq!(std::fs::read(&target).unwrap(), b"two");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
