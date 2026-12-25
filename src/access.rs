//! Write access to install folders, and the steps taken with administrator rights.
//!
//! Folders such as `C:\Program Files` are read-only for a normal user. Rather
//! than run the whole launcher as administrator, it runs itself once more
//! with administrator rights (a UAC prompt) for the one step that needs them.
//!
//! * The folder games go in is created and the current user given modify
//!   rights on it. Everything created below inherits those rights, so later
//!   installs, updates and repairs of games need no further prompt.
//! * The launcher's own folder is not opened up like that: what is in it is
//!   run with administrator rights at those prompts, so it must not be
//!   something any program of the user's can replace. Putting the launcher
//!   there, updating it and removing it are each such a step (see `setup`
//!   and `update`).
//!
//! A run with administrator rights takes nothing on trust from whoever
//! started it: not the environment (where Windows is, is asked of Windows),
//! and no more of its arguments than it can check.

use anyhow::{anyhow, bail, Context, Result};
use std::io;
use std::path::{Path, PathBuf};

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
    let own = crate::setup::own_dir();
    let grant = grant_for(dir, grant, &known_folder, own.as_deref()).ok_or_else(|| {
        anyhow!(
            "{} is a folder that Windows or other programs live in, and cannot be opened up for writing. \
             Choose a folder of its own, such as a subfolder of it",
            dir.display()
        )
    })?;
    elevate_grant(&grant)?;
    probe(dir).with_context(|| format!("still no write access to {}", dir.display()))
}

/// Where Windows has the folder that goes by `name` in the environment
/// (`ProgramFiles`, `SystemRoot`, ...), and `Users` for the folder all
/// profiles are in. Asked of Windows and not of the environment, which a
/// run with administrator rights may have from whoever started it.
#[cfg(windows)]
fn known_folder(name: &str) -> Option<String> {
    use windows_sys::Win32::UI::Shell::*;
    let mut buf = [0u16; 520];
    let found = if name == "Users" {
        let mut len = buf.len() as u32;
        unsafe { GetProfilesDirectoryW(buf.as_mut_ptr(), &mut len) != 0 }
    } else {
        let csidl = match name {
            "SystemRoot" => CSIDL_WINDOWS,
            "ProgramFiles" | "ProgramW6432" => CSIDL_PROGRAM_FILES,
            "ProgramFiles(x86)" => CSIDL_PROGRAM_FILESX86,
            "CommonProgramFiles" => CSIDL_PROGRAM_FILES_COMMON,
            "CommonProgramFiles(x86)" => CSIDL_PROGRAM_FILES_COMMONX86,
            "ProgramData" => CSIDL_COMMON_APPDATA,
            _ => return None,
        };
        unsafe { SHGetFolderPathW(std::ptr::null_mut(), csidl as i32, std::ptr::null_mut(), 0, buf.as_mut_ptr()) >= 0 }
    };
    let len = buf.iter().position(|c| *c == 0).unwrap_or(0);
    (found && len > 0).then(|| String::from_utf16_lossy(&buf[..len]))
}

#[cfg(not(windows))]
fn known_folder(_name: &str) -> Option<String> {
    None
}

/// `System32`, where the tools run by the steps below are.
#[cfg(windows)]
pub fn system_dir() -> PathBuf {
    use windows_sys::Win32::System::SystemInformation::GetSystemDirectoryW;
    let mut buf = [0u16; 520];
    let len = unsafe { GetSystemDirectoryW(buf.as_mut_ptr(), buf.len() as u32) } as usize;
    if len == 0 || len >= buf.len() {
        return PathBuf::from("C:\\Windows\\System32");
    }
    PathBuf::from(String::from_utf16_lossy(&buf[..len]))
}

/// Whether this run has administrator rights.
#[cfg(windows)]
pub fn elevated() -> bool {
    unsafe { windows_sys::Win32::UI::Shell::IsUserAnAdmin() != 0 }
}

#[cfg(not(windows))]
pub fn elevated() -> bool {
    false
}

/// The signed-in user, as rights are given to: `DOMAIN\name`.
pub fn user() -> Result<String> {
    let user = std::env::var("USERNAME").context("cannot tell which user is signed in")?;
    Ok(match std::env::var("USERDOMAIN") {
        Ok(domain) if !domain.is_empty() => format!("{}\\{}", domain, user),
        _ => user,
    })
}

/// Whether a file can be made in `dir` as things are (no prompt).
pub fn writable(dir: &Path) -> bool {
    let file = dir.join(format!(".hoyomi-write-test-{}", std::process::id()));
    let made = std::fs::File::create(&file).is_ok();
    let _ = std::fs::remove_file(&file);
    made
}

/// Whether `dir` can be written to although a folder could not even be made
/// next to it: a folder in a protected place that has been opened up for
/// the user. Earlier versions did that to the launcher's own folder.
pub fn opened_up(dir: &Path) -> bool {
    let Some(above) = dir.parent() else { return false };
    let beside = above.join(format!(".hoyomi-write-test-{}", std::process::id()));
    let could = std::fs::create_dir(&beside).is_ok();
    let _ = std::fs::remove_dir(&beside);
    !could && writable(dir)
}

/// Whether `dir` is a folder too much hangs on to put the launcher in or
/// give rights on (see `too_broad`), as this computer has them.
pub fn is_too_broad(dir: &Path) -> bool {
    too_broad(dir, &known_folder)
}

/// A path as Windows compares it, for telling two folders apart.
fn folded(path: &Path) -> String {
    path.to_string_lossy().replace('/', "\\").trim_end_matches('\\').to_lowercase()
}

/// Whether modify rights on `dir` would reach far beyond what the launcher
/// puts there: a whole drive, Windows, the folder all programs are
/// installed in, or all of somebody's files. Rights given on a folder pass
/// to everything in it, and with rights on `C:\Program Files` any program
/// running as the user could replace any other program on the computer.
/// `env` looks up an environment variable.
fn too_broad(dir: &Path, env: &dyn Fn(&str) -> Option<String>) -> bool {
    use std::path::Component;
    // Not a place that can be told for sure.
    if !dir.is_absolute() || dir.components().any(|c| matches!(c, Component::ParentDir)) {
        return true;
    }
    // A drive or a network share itself.
    if !dir.components().any(|c| matches!(c, Component::Normal(_))) {
        return true;
    }
    let dir = folded(dir);
    let named = |name: &str| env(name).map(|v| folded(Path::new(&v))).filter(|v| !v.is_empty());
    if named("SystemRoot").is_some_and(|windows| dir == windows || dir.starts_with(&format!("{}\\", windows))) {
        return true;
    }
    let whole = [
        "ProgramFiles",
        "ProgramFiles(x86)",
        "ProgramW6432",
        "CommonProgramFiles",
        "CommonProgramFiles(x86)",
        "ProgramData",
    ];
    if whole.iter().filter_map(|name| named(name)).any(|folder| folder == dir) {
        return true;
    }
    // `C:\Users`, where everybody's files are, and all of anybody's in it.
    let users = named("Users").or_else(|| env("USERPROFILE").and_then(|p| Path::new(&p).parent().map(folded)));
    users.is_some_and(|users| dir == users || dir.rsplit_once('\\').is_some_and(|(above, _)| above == users))
}

/// Whether `dir` is the folder `inner` or one it lies in.
fn holds(dir: &Path, inner: &Path) -> bool {
    let (dir, inner) = (folded(dir), folded(inner));
    inner == dir || inner.starts_with(&format!("{}\\", dir))
}

/// The folder to ask rights on so that `dir` can be written to: `grant`
/// if `dir` is in it (one prompt then covers everything that will be put
/// there), but never a folder that is `too_broad`: the nearest one below it
/// on the way to `dir` instead. Nor one that holds `own`, the launcher's
/// own folder, which stays closed. `None` if `dir` itself is such a folder.
fn grant_for(dir: &Path, grant: &Path, env: &dyn Fn(&str) -> Option<String>, own: Option<&Path>) -> Option<PathBuf> {
    let from = if dir.starts_with(grant) { grant } else { dir };
    let mut rest = dir.strip_prefix(from).ok()?.components();
    let mut at = from.to_path_buf();
    while too_broad(&at, env) || own.is_some_and(|own| holds(&at, own)) {
        at.push(rest.next()?);
    }
    Some(at)
}

/// Make `dir` if need be and see whether a file can be made in it.
pub fn probe(dir: &Path) -> io::Result<()> {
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

/// For testing the steps taken with administrator rights in folders that
/// need none: with `HOYOMI_DEBUG_NO_ELEVATION` set, every folder is treated
/// as one that needs them, and the steps are ordinary runs (no prompt),
/// which can do no more than the launcher can anyway. Set to `declined`,
/// no step is run at all: as when the prompt is answered with No.
pub fn rehearsal() -> bool {
    std::env::var_os("HOYOMI_DEBUG_NO_ELEVATION").is_some()
}

/// How a run with administrator rights ended.
pub enum Elevated {
    /// The prompt was answered with No.
    Declined,
    /// It ran, and ended with this exit code (0: done).
    Exit(u32),
}

/// Run the launcher once more with administrator rights, with `args`, and
/// wait for it to end. Windows asks first (a UAC prompt).
#[cfg(windows)]
pub fn run_elevated(args: &[String]) -> Result<Elevated> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Foundation::{CloseHandle, ERROR_CANCELLED};
    use windows_sys::Win32::System::Threading::{GetExitCodeProcess, WaitForSingleObject, INFINITE};
    use windows_sys::Win32::UI::Shell::{ShellExecuteExW, SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW};
    use windows_sys::Win32::UI::WindowsAndMessaging::SW_HIDE;

    let exe = std::env::current_exe().context("cannot locate the launcher executable")?;
    if rehearsal() {
        use std::os::windows::process::CommandExt;
        if std::env::var("HOYOMI_DEBUG_NO_ELEVATION").is_ok_and(|answer| answer == "declined") {
            return Ok(Elevated::Declined);
        }
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        let status = std::process::Command::new(&exe).args(args).creation_flags(CREATE_NO_WINDOW).status()?;
        return Ok(Elevated::Exit(status.code().unwrap_or(1) as u32));
    }
    let params = args.iter().map(|a| quote(a)).collect::<Vec<_>>().join(" ");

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
    info.nShow = SW_HIDE;

    if unsafe { ShellExecuteExW(&mut info) } == 0 {
        let err = io::Error::last_os_error();
        if err.raw_os_error() == Some(ERROR_CANCELLED as i32) {
            return Ok(Elevated::Declined);
        }
        bail!("could not ask for administrator permission: {}", err);
    }
    if info.hProcess.is_null() {
        bail!("could not start the step that needs administrator permission");
    }
    let mut code: u32 = 1;
    unsafe {
        WaitForSingleObject(info.hProcess, INFINITE);
        GetExitCodeProcess(info.hProcess, &mut code);
        CloseHandle(info.hProcess);
    }
    Ok(Elevated::Exit(code))
}

#[cfg(not(windows))]
pub fn run_elevated(_args: &[String]) -> Result<Elevated> {
    bail!("not supported on this platform")
}

fn elevate_grant(dir: &Path) -> Result<()> {
    let args = [GRANT_CMD.to_string(), dir.to_string_lossy().into_owned(), user()?];
    match run_elevated(&args)? {
        Elevated::Exit(0) => Ok(()),
        Elevated::Exit(code) => bail!("setting permissions on {} failed (exit code {})", dir.display(), code),
        Elevated::Declined => Err(declined(dir)),
    }
}

/// The error for a folder that could not be opened up because the prompt
/// for administrator rights was answered with No.
pub fn declined(dir: &Path) -> anyhow::Error {
    crate::failure::marked(
        crate::failure::Cause::Declined,
        format!(
            "{} needs administrator permission and the prompt was declined. \
             Approve it, or choose a folder outside Program Files",
            dir.display()
        ),
    )
}

/// Body of the elevated `grant-dir <dir> <user>` run: create the folder and
/// give `user` modify rights on it and everything below.
pub fn grant_dir_cli(args: &[String]) -> Result<()> {
    let (Some(dir), Some(user)) = (args.first(), args.get(1)) else {
        bail!("usage: {} <folder> <user>", GRANT_CMD);
    };
    let dir = Path::new(dir);
    // Checked here as well: this run has administrator rights, and whoever
    // started it need not have been the launcher.
    let own = crate::setup::own_dir();
    if too_broad(dir, &known_folder) || own.is_some_and(|own| holds(dir, &own)) {
        bail!("{} is not a folder to give rights on", dir.display());
    }
    std::fs::create_dir_all(dir).with_context(|| format!("cannot create {}", dir.display()))?;
    icacls(dir, &["/grant", &format!("{}:(OI)(CI)M", user)])
}

/// Take back the rights `user` was given on `dir`, the launcher's own
/// folder, by an earlier version: from then on it takes administrator
/// rights to change what is in it. The `Games` folder in it, where games go
/// unless another is chosen, stays the user's to write in. Run with
/// administrator rights.
pub fn protect(dir: &Path, user: &str) -> Result<()> {
    let games = dir.join("Games");
    if games.is_dir() {
        // First, and in its own right: what it has now it has from `dir`.
        icacls(&games, &["/grant", &format!("{}:(OI)(CI)M", user)])?;
    }
    icacls(dir, &["/remove:g", user])
}

/// Run `icacls <dir> <args>`, the Windows tool that changes rights on files.
#[cfg(windows)]
fn icacls(dir: &Path, args: &[&str]) -> Result<()> {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    // By its full path, and that from Windows: nothing is looked up on PATH.
    let status = std::process::Command::new(system_dir().join("icacls.exe"))
        .arg(dir)
        .args(args)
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
fn icacls(_dir: &Path, _args: &[&str]) -> Result<()> {
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn env(name: &str) -> Option<String> {
        let value = match name {
            "SystemRoot" => "C:\\WINDOWS",
            "ProgramFiles" | "ProgramW6432" => "C:\\Program Files",
            "ProgramFiles(x86)" => "C:\\Program Files (x86)",
            "ProgramData" => "C:\\ProgramData",
            "USERPROFILE" => "C:\\Users\\Mei",
            "PUBLIC" => "C:\\Users\\Public",
            _ => return None,
        };
        Some(value.to_string())
    }

    #[test]
    fn folders_too_much_hangs_on() {
        for broad in [
            "C:\\",
            "D:\\",
            "C:\\Windows",
            "c:\\windows\\System32",
            "C:\\Program Files",
            "C:\\program files\\",
            "C:\\Program Files (x86)",
            "C:\\ProgramData",
            "C:\\Users",
            "C:\\Users\\Mei",
            "C:\\Users\\Public",
            "C:\\Users\\Somebody Else",
            "C:\\Program Files\\hoyoMI Launcher\\..",
            "Games",
            "\\\\server\\share",
        ] {
            assert!(too_broad(Path::new(broad), &env), "{}", broad);
        }
        for fine in [
            "C:\\Program Files\\hoyoMI Launcher",
            "C:\\Program Files\\hoyoMI Launcher\\Games",
            "C:\\Games",
            "D:\\Games\\Genshin Impact",
            "C:\\Users\\Mei\\Games",
            "C:\\WindowsApps2",
            "\\\\server\\share\\Games",
        ] {
            assert!(!too_broad(Path::new(fine), &env), "{}", fine);
        }
    }

    #[test]
    fn this_computers_own_folders_are_known() {
        if !cfg!(windows) {
            return;
        }
        // As Windows has them, whatever the environment says.
        let at = |name: &str| PathBuf::from(std::env::var(name).unwrap());
        for broad in [at("ProgramFiles"), at("SystemRoot"), at("ProgramData"), at("USERPROFILE"), at("PUBLIC"), system_dir()] {
            assert!(is_too_broad(&broad), "{}", broad.display());
        }
        assert!(is_too_broad(at("USERPROFILE").parent().unwrap()));
        assert!(!is_too_broad(&at("ProgramFiles").join("hoyoMI Launcher")));
        assert!(!is_too_broad(&at("USERPROFILE").join("Games")));
        assert!(system_dir().join("icacls.exe").is_file() && system_dir().join("cmd.exe").is_file());
    }

    #[test]
    fn rights_are_asked_on_no_more_than_is_needed() {
        let own = Path::new("C:\\Program Files\\hoyoMI Launcher");
        let ask = |dir: &str, grant: &str| {
            grant_for(Path::new(dir), Path::new(grant), &env, Some(own)).map(|p| p.to_string_lossy().into_owned())
        };
        // The usual case: one prompt for the folder all games go in.
        let games = "C:\\Program Files\\hoyoMI Launcher\\Games";
        assert_eq!(ask(&format!("{}\\Genshin Impact\\Global", games), games).as_deref(), Some(games));
        // Never the launcher's own folder, in whatever spelling, nor one it is in.
        let own = "C:\\Program Files\\hoyoMI Launcher";
        assert_eq!(ask(own, own), None);
        assert_eq!(ask("c:\\program files\\HOYOMI LAUNCHER", "c:\\program files\\HOYOMI LAUNCHER"), None);
        assert_eq!(ask(&format!("{}\\Other Games\\X", own), own).as_deref(), Some("C:\\Program Files\\hoyoMI Launcher\\Other Games"));
        // Installed somewhere of the user's choosing, games next to it.
        let ask_d = |dir: &str, grant: &str| {
            grant_for(Path::new(dir), Path::new(grant), &env, Some(Path::new("D:\\Apps\\hoyoMI"))).map(|p| p.to_string_lossy().into_owned())
        };
        assert_eq!(ask_d("D:\\Apps\\Games\\X", "D:\\Apps").as_deref(), Some("D:\\Apps\\Games"));
        assert_eq!(ask_d("D:\\Apps\\hoyoMI\\Games\\X", "D:\\Apps").as_deref(), Some("D:\\Apps\\hoyoMI\\Games"));
        // Games set to go straight into Program Files: the game's own folder, not all of it.
        assert_eq!(
            ask("C:\\Program Files\\Genshin Impact\\Global", "C:\\Program Files").as_deref(),
            Some("C:\\Program Files\\Genshin Impact")
        );
        assert_eq!(ask("C:\\Games\\X", "C:\\").as_deref(), Some("C:\\Games"));
        // A game somewhere the folder for games is not.
        assert_eq!(ask("E:\\Elsewhere\\Game", games).as_deref(), Some("E:\\Elsewhere\\Game"));
        // Nothing narrower to be had.
        assert_eq!(ask("C:\\Program Files", "C:\\Program Files"), None);
        assert_eq!(ask("C:\\", "C:\\"), None);
        assert_eq!(ask("C:\\Windows\\Games", "C:\\Windows\\Games"), None);
    }
}
