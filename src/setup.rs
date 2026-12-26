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
//! The installed launcher is also on Windows' list of installed apps, whose
//! "Uninstall" runs `hoyomi self-uninstall --ask`.
//!
//! In a folder the user cannot write to (`C:\Program Files`, the default)
//! the launcher is put, replaced and removed by a run of itself with
//! administrator rights, and the folder is left as closed as it was: see
//! `access`.

use crate::i18n::Text;
use crate::access::{self, Elevated};
use crate::failure::{self, Cause};
use crate::settings::Lang;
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

fn read_record() -> Option<Record> {
    serde_json::from_slice(&std::fs::read(record_path()).ok()?).ok()
}

/// The record, if there is a launcher where it says.
fn load_record() -> Option<Record> {
    read_record().filter(|rec| rec.path.join(EXE_NAME).is_file())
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

/// Bring back the exe `target` where it has gone and the one before it is
/// still there under the name `.old`: a replacing in two steps (see
/// `swap_in`) that a power cut ended between them. There is an exe that
/// starts again, and the next update or install does the rest.
fn bring_back(target: &Path) {
    let old = sibling(target, ".old");
    if !target.exists() && old.is_file() {
        let _ = std::fs::rename(&old, target);
    }
}

/// Have all that was written to `file` on the disk itself when this returns.
/// An exe is given its name only after that: the name can be on the disk
/// before what is in the file is, and after a power cut it would be the name
/// of an exe that is half there.
pub(crate) fn on_the_disk(file: &Path) -> std::io::Result<()> {
    std::fs::OpenOptions::new().write(true).open(file)?.sync_all()
}

/// Copy the exe `source` to `to`, which is not in use yet, all the way to
/// the disk.
fn copy_exe(source: &Path, to: &Path) -> std::io::Result<()> {
    // Left by an install that was cut short.
    let _ = std::fs::remove_file(to);
    std::fs::copy(source, to)?;
    // The copy has the attributes of what it was made from, and one that
    // is read-only could neither be written out here nor updated later.
    let mut rights = std::fs::metadata(to)?.permissions();
    if rights.readonly() {
        #[allow(clippy::permissions_set_readonly_false)]
        rights.set_readonly(false);
        std::fs::set_permissions(to, rights)?;
    }
    on_the_disk(to)
}

/// Put a copy of `source`, which is somewhere else, in place of `target`.
/// It is copied to the side first, as `.put` in the same folder: until all
/// of it is there and on the disk, `target` is what it was.
fn replace_exe(target: &Path, source: &Path) -> Result<()> {
    let copy = sibling(target, ".put");
    let done = copy_exe(source, &copy)
        .with_context(|| format!("cannot write {}", copy.display()))
        .and_then(|()| swap_in(target, &copy));
    if done.is_err() {
        let _ = std::fs::remove_file(&copy);
    }
    done
}

/// Put `new`, a file in the same folder that is on the disk in full, in place
/// of `target`, which may be running: a running exe cannot be written over
/// or deleted, but it can have another name, and is deleted under that one
/// when it can be.
///
/// Whenever this is cut short (a power cut, the process ended), there is an
/// exe that starts:
/// * before the second name is given: `target` is the old exe.
/// * with `.old` as a second name of the old exe (a hard link): `target` is
///   the old exe still. Windows lets a running exe that has another name be
///   replaced under this one.
/// * from the rename on, which is one step for the file system: `target` is
///   the new exe, and `.old` the old one until it is deleted.
///
/// So there is no moment without a `target`, except where the drive has no
/// second names for a file (FAT, exFAT) or Windows does not take the one
/// step: see `swap_in_two_steps`.
pub fn swap_in(target: &Path, new: &Path) -> Result<()> {
    bring_back(target);
    let old = sibling(target, ".old");
    let _ = std::fs::remove_file(&old);
    if !target.exists() {
        return std::fs::rename(new, target).with_context(|| format!("cannot write {}", target.display()));
    }
    // Without the second name it is still one step for an exe that is not
    // running.
    let _ = std::fs::hard_link(target, &old);
    if std::fs::rename(new, target).is_err() {
        swap_in_two_steps(target, new, &old)?;
    }
    if old.exists() && std::fs::remove_file(&old).is_err() {
        delete_at_restart(&old);
    }
    Ok(())
}

/// `swap_in` where it cannot be done in one step: `target` is moved aside,
/// and `new` to its name. Cut short between the two, the old exe is there
/// as `old` only, and is brought back by the next that looks: an update or
/// install (`swap_in`), or a downloaded launcher that is started
/// (`on_startup`).
fn swap_in_two_steps(target: &Path, new: &Path, old: &Path) -> Result<()> {
    // Of one file's two names the one is not moved onto the other: Windows
    // says it was done and leaves both, and the running exe would still be
    // in the way under this one.
    let _ = std::fs::remove_file(old);
    std::fs::rename(target, old).with_context(|| format!("cannot replace {}", target.display()))?;
    if let Err(e) = std::fs::rename(new, target) {
        let _ = std::fs::rename(old, target);
        return Err(e).with_context(|| format!("cannot write {}", target.display()));
    }
    Ok(())
}

/// Delete what an update or an install left beside this exe: the exe from
/// before, which was still running when it was replaced, and what was on its
/// way when it was cut short. Only for the one launcher of the data folder,
/// once it is that (see `instance`): a second start deleted the download of
/// an update from under the launcher that was at it.
pub fn clean_up() {
    let Ok(me) = std::env::current_exe() else { return };
    clean_beside(&me);
    // After an update the launcher before this one has started it as the
    // last thing it did, and is only just ending: its exe cannot be deleted
    // yet, and used to lie there until the next start.
    if sibling(&me, ".old").exists() {
        let _ = std::thread::Builder::new().name("hoyomi-clean-up".into()).spawn(move || {
            for secs in [1, 2, 4] {
                std::thread::sleep(std::time::Duration::from_secs(secs));
                if me.is_file() && std::fs::remove_file(sibling(&me, ".old")).is_ok() {
                    return;
                }
            }
        });
    }
}

fn clean_beside(exe: &Path) {
    // Never the last exe there is.
    if exe.is_file() {
        for suffix in [".old", ".new", ".put"] {
            let _ = std::fs::remove_file(sibling(exe, suffix));
        }
    }
}

/// Have Windows delete `file` when it next starts: for an exe still running
/// in a folder that only a run with administrator rights, such as this one,
/// can delete in.
fn delete_at_restart(file: &Path) {
    #[cfg(windows)]
    {
        use windows_sys::Win32::Storage::FileSystem::{MoveFileExW, MOVEFILE_DELAY_UNTIL_REBOOT};
        unsafe { MoveFileExW(util::wide(file).as_ptr(), std::ptr::null(), MOVEFILE_DELAY_UNTIL_REBOOT) };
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

/// One of the two shortcuts an install can make.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Link {
    Desktop,
    StartMenu,
}

/// What an install has to show for itself.
pub struct Installed {
    /// The launcher as installed.
    pub exe: PathBuf,
    /// The shortcuts that were asked for and could not be made, each with
    /// the reason in Windows' words: the install stands without them, and
    /// whoever asked for it is told.
    pub missing: Vec<(Link, String)>,
}

/// Where the shortcuts `wanted` go: on the user's Desktop and in their
/// Start menu. Or, with `scratch`, into `Desktop` and `Start Menu` below
/// that folder (HOYOMI_DEBUG_SHORTCUT_DIR, testing: the user's own
/// shortcuts are not a test's to make, replace or remove).
fn shortcut_files(wanted: Shortcuts, scratch: Option<&Path>) -> Vec<(Link, PathBuf)> {
    const NAME: &str = "hoyoMI Launcher.lnk";
    let desktop = match &scratch {
        Some(dir) => Some(dir.join("Desktop")),
        None => dirs::desktop_dir(),
    };
    let start_menu = match &scratch {
        Some(dir) => Some(dir.join("Start Menu")),
        None => dirs::data_dir().map(|d| d.join("Microsoft\\Windows\\Start Menu\\Programs")),
    };
    let mut files = Vec::new();
    if wanted.desktop {
        files.extend(desktop.map(|dir| (Link::Desktop, dir.join(NAME))));
    }
    if wanted.start_menu {
        files.extend(start_menu.map(|dir| (Link::StartMenu, dir.join(NAME))));
    }
    files
}

/// Create a `.lnk` to `target` with the shell's own link object, in this
/// process: no other program is started for it, least of all a hidden
/// PowerShell, which is what a virus scanner looks out for in an installer.
#[cfg(windows)]
fn create_shortcut(link: &Path, target: &Path) -> Result<()> {
    use windows::core::{Interface, HSTRING};
    use windows::Win32::System::Com::{
        CoCreateInstance, CoInitializeEx, CoUninitialize, IPersistFile, CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED,
    };
    use windows::Win32::UI::Shell::{IShellLinkW, ShellLink};
    if let Some(dir) = link.parent() {
        std::fs::create_dir_all(dir).with_context(|| format!("cannot create {}", dir.display()))?;
    }
    let save = || -> windows::core::Result<()> {
        unsafe {
            let shell: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER)?;
            shell.SetPath(&HSTRING::from(target.as_os_str()))?;
            if let Some(dir) = target.parent() {
                shell.SetWorkingDirectory(&HSTRING::from(dir.as_os_str()))?;
            }
            shell.cast::<IPersistFile>()?.Save(&HSTRING::from(link.as_os_str()), true)
        }
    };
    // A thread that has COM going in a way of its own is refused here and
    // can make the link all the same; it is then left as it was.
    let begun = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) }.is_ok();
    let saved = save();
    if begun {
        unsafe { CoUninitialize() };
    }
    saved.with_context(|| format!("could not create {}", link.display()))?;
    if !link.is_file() {
        bail!("could not create {}", link.display());
    }
    Ok(())
}

#[cfg(not(windows))]
fn create_shortcut(_link: &Path, _target: &Path) -> Result<()> {
    Ok(())
}

/// Make the shortcuts `wanted` to `target`. Returns the files that are
/// there now, and what could not be made, with why. One that is missing is
/// not worth failing an install over, but it is worth saying.
fn make_shortcuts(wanted: &[(Link, PathBuf)], target: &Path) -> (Vec<PathBuf>, Vec<(Link, String)>) {
    let (mut made, mut missing) = (Vec::new(), Vec::new());
    for (link, file) in wanted {
        match create_shortcut(file, target) {
            Ok(()) => made.push(file.clone()),
            Err(e) => missing.push((*link, format!("{:#}", e))),
        }
    }
    (made, missing)
}

/// What to tell the user of an install that stands without the shortcuts
/// `missing`, which were asked for: where the launcher is, since nothing
/// leads to it now.
pub fn without_shortcuts(lang: Lang, dir: &Path, missing: &[Link]) -> String {
    let text = match (missing.contains(&Link::Desktop), missing.contains(&Link::StartMenu)) {
        (true, false) => Text::InstalledButDesktopShortcutCould,
        (false, true) => Text::InstalledButCouldNotAdded,
        _ => Text::InstalledButShortcutsCouldNot,
    };
    crate::i18n::tr1(lang, text, &dir.to_string_lossy())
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
        Elevated::Declined => Err(failure::marked(Cause::Declined, "this needs administrator permission and the prompt was declined")),
    }
}

/// What to tell the user of a folder that was not closed (see `protect`),
/// in their language.
pub fn why_not_protected(lang: Lang, e: &anyhow::Error) -> String {
    use crate::i18n::tr;
    match failure::classify(e) {
        Some(Cause::Declined) => tr(
            lang,
            Text::NeedsAdministratorPermissionPromptDeclined,
        )
        .to_string(),
        // Anything else in the words of the error, which are English.
        _ => format!("{} {:#}", tr(lang, Text::CouldNotChangeRightsLauncher), e),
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
pub fn install_to(dir: &Path, shortcuts: Option<Shortcuts>) -> Result<Installed> {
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
                // The error knows its cause: the window says it in the
                // language chosen there.
                Elevated::Declined => return Err(access::declined(dir)),
            }
        }
    }

    let mut rec = load_record().filter(|r| same_file(&r.path, dir)).unwrap_or_default();
    rec.path = dir.to_path_buf();
    rec.version = version::CURRENT.to_string();
    let mut missing = Vec::new();
    if let Some(s) = shortcuts {
        let scratch = std::env::var_os("HOYOMI_DEBUG_SHORTCUT_DIR").map(PathBuf::from);
        let (made, not_made) = make_shortcuts(&shortcut_files(s, scratch.as_deref()), &target);
        // On record for the uninstall to remove: only what is there.
        for link in made {
            if !rec.shortcuts.contains(&link) {
                rec.shortcuts.push(link);
            }
        }
        missing = not_made;
    }
    save_record(&rec)?;
    list_install(dir);
    Ok(Installed { exe: target, missing })
}

/// Where Windows keeps its list of installed apps (Settings > Apps, the
/// Control Panel), for what a user installed for themselves. The launcher
/// has an entry there, so that it can be found and uninstalled from the
/// place people look in. It is the user's own, as the install record is.
const APPS_KEY: &str = "Software\\Microsoft\\Windows\\CurrentVersion\\Uninstall";
const APP_NAME: &str = "hoyoMI Launcher";
/// What the entry's "Uninstall" runs: `hoyomi self-uninstall --ask`.
const ASK_FLAG: &str = "--ask";

/// The name of the launcher's entry in that list, or `None` to keep none.
fn entry_name() -> Option<String> {
    let own_data = std::env::var_os("HOYOMI_DATA_DIR").is_some();
    entry_name_for(own_data, std::env::var("HOYOMI_DEBUG_UNINSTALL_KEY").ok().as_deref())
}

/// A run on a data folder of its own (`HOYOMI_DATA_DIR`: testing) is not the
/// user's install and must not take over or remove the entry of the one
/// that is: it keeps none, unless `HOYOMI_DEBUG_UNINSTALL_KEY` names another
/// entry for it to use.
fn entry_name_for(own_data: bool, debug: Option<&str>) -> Option<String> {
    match debug.map(str::trim) {
        Some(name) => {
            let other = !name.is_empty() && !name.eq_ignore_ascii_case(APP_NAME) && !name.contains(['\\', '/']);
            other.then(|| name.to_string())
        }
        None => (!own_data).then(|| APP_NAME.to_string()),
    }
}

/// Why the entry could not be written in this run, until `entry_failure`
/// takes it: the entry is written before there is a log to say so in.
static ENTRY_FAILURE: parking_lot::Mutex<Option<String>> = parking_lot::Mutex::new(None);

/// Put the launcher installed in `dir` on Windows' list of installed apps,
/// or bring its entry up to date. The install does not depend on it.
fn list_install(dir: &Path) {
    let Some(name) = entry_name() else { return };
    if let Err(e) = write_entry(&name, dir) {
        let why = format!("could not write the entry in the list of installed apps (HKCU\\{}\\{}): {}", APPS_KEY, name, e);
        // For a run from the command line. The install window has neither
        // a console nor a log: the launcher it starts writes the entry
        // again when it comes up, and says so in its log if it cannot.
        eprintln!("warning: {}", why);
        *ENTRY_FAILURE.lock() = Some(why);
    }
}

/// What kept the entry in Windows' list of installed apps from being
/// written in this run, if anything did: for the log, once it is begun.
pub fn entry_failure() -> Option<String> {
    ENTRY_FAILURE.lock().take()
}

/// The entry `name` for the launcher in `dir`. One that is right already is
/// left alone: Windows shows when it was last written as the day the app
/// was installed.
fn write_entry(name: &str, dir: &Path) -> std::io::Result<()> {
    let key = format!("{}\\{}", APPS_KEY, name);
    let exe = dir.join(EXE_NAME);
    let uninstall = format!("\"{}\" self-uninstall {}", exe.display(), ASK_FLAG);
    let current = crate::reg::Key::open(&key, false).is_some_and(|k| {
        k.get_string("DisplayVersion").as_deref() == Some(version::CURRENT)
            && k.get_string("UninstallString").as_deref() == Some(&uninstall)
    });
    if current {
        return Ok(());
    }
    let k = crate::reg::Key::create(&key)?;
    k.set_string("DisplayName", name)?;
    k.set_string("DisplayVersion", version::CURRENT)?;
    k.set_string("Publisher", "hoyoMI Launcher project")?;
    k.set_string("URLInfoAbout", &format!("https://github.com/{}", crate::update::REPO))?;
    k.set_string("DisplayIcon", &exe.to_string_lossy())?;
    k.set_string("InstallLocation", &dir.to_string_lossy())?;
    k.set_string("UninstallString", &uninstall)?;
    // In kilobytes: the exe is all there is to the launcher itself.
    let size = std::fs::metadata(&exe).map(|m| m.len() / 1024).unwrap_or(0);
    k.set_dword("EstimatedSize", size as u32)?;
    // Nothing to change or repair: Windows then offers "Uninstall" only.
    k.set_dword("NoModify", 1)?;
    k.set_dword("NoRepair", 1)
}

/// Whether what an entry gives as its `InstallLocation` is the folder `dir`.
fn names_folder(location: &str, dir: &Path) -> bool {
    // As written too: a folder that is going cannot be asked which it is.
    let plain = |path: &str| path.replace('/', "\\").trim_end_matches('\\').to_lowercase();
    same_file(Path::new(location), dir) || plain(location) == plain(&dir.to_string_lossy())
}

/// The entries that go when the launcher installed in `dir` is uninstalled:
/// `kept`, the one this run keeps (see `entry_name`), and `own`, the entry
/// of the user's install, whenever it is this very folder that it names.
/// A run with `HOYOMI_DATA_DIR` set keeps no entry, yet the launcher it
/// removes may have been put on the list before the variable was set, and
/// would stay there pointing at an exe that is gone. A test install is
/// never what that entry names, so this takes nothing from the install
/// that is.
fn entries_of(dir: &Path, kept: Option<String>, own: &str) -> Vec<String> {
    let location = crate::reg::Key::open(&format!("{}\\{}", APPS_KEY, own), false).and_then(|k| k.get_string("InstallLocation"));
    let mut names: Vec<String> = kept.into_iter().collect();
    if location.is_some_and(|at| names_folder(&at, dir)) && !names.iter().any(|n| n.eq_ignore_ascii_case(own)) {
        names.push(own.to_string());
    }
    names
}

/// Why the launcher was not uninstalled, where it is for one of the
/// reasons there is a sentence for in every language (`why_not_removed`).
/// As an error it reads in English, for the console.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NotRemoved {
    /// This exe is not an installed launcher.
    NotInstalled,
    /// A launcher is running and did not go when asked to.
    StillRunning,
    /// Administrator rights were needed and the prompt was answered with No.
    Declined,
    /// The run with administrator rights ended with this exit code.
    Failed(u32),
}

impl std::fmt::Display for NotRemoved {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            NotRemoved::NotInstalled => f.write_str("this copy of the launcher is not installed"),
            NotRemoved::StillRunning => f.write_str("the launcher is still running: close it, then uninstall again"),
            NotRemoved::Declined => {
                f.write_str("removing the launcher needs administrator permission and the prompt was declined")
            }
            NotRemoved::Failed(code) => write!(f, "removing the launcher failed (exit code {})", code),
        }
    }
}

impl std::error::Error for NotRemoved {}

/// What to tell the user of an uninstall that did not happen, in their
/// language: the window `--ask` shows is all there is to read then.
pub fn why_not_removed(lang: Lang, e: &anyhow::Error) -> String {
    use crate::i18n::{tr, tr1};
    match e.downcast_ref::<NotRemoved>() {
        Some(NotRemoved::NotInstalled) => tr(
            lang,
            Text::HoyomiExeNotInstalledLauncher,
        )
        .to_string(),
        Some(NotRemoved::StillRunning) => tr(
            lang,
            Text::LauncherStillRunningCloseUninstall,
        )
        .to_string(),
        Some(NotRemoved::Declined) => tr(
            lang,
            Text::UninstallingLauncherNeedsAdministratorPermission,
        )
        .to_string(),
        Some(NotRemoved::Failed(code)) => tr1(
            lang,
            Text::UninstallingLauncherFailedExitCode,
            &code.to_string(),
        ),
        // Anything else in the words of the error, which are English.
        None => format!("{} {:#}", tr(lang, Text::CouldNotUninstallLauncher), e),
    }
}

/// Delete what the launcher fetched only to show it: the pictures, wallpaper
/// videos and lists in `cache` below the data folder `data`. Nothing but
/// that folder: the settings, the log and the backups beside it are the
/// user's to keep. A file that is still open (the video that was playing a
/// moment ago, which its decoder lets go of a little later) is waited for,
/// briefly; what cannot be deleted stays, and is no reason to fail.
fn remove_cache_in(data: &Path) {
    let cache = data.join("cache");
    for _ in 0..20 {
        match std::fs::remove_dir_all(&cache) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => std::thread::sleep(std::time::Duration::from_millis(50)),
            _ => return,
        }
    }
}

/// `remove_cache_in` for the launcher's own data folder, as part of its
/// uninstall: with the launcher gone, nothing would ever use the cache
/// again, or clear it out. Tens to hundreds of megabytes.
pub fn remove_cache() {
    remove_cache_in(&util::data_dir());
}

/// Remove the installed launcher: shortcuts, the install record, the exe and
/// the cache. Games, their folders and the launcher's settings are left alone.
#[cfg(windows)]
pub fn uninstall() -> Result<()> {
    let dir = own_dir().ok_or(NotRemoved::NotInstalled)?;
    // Looked up while the folder is there to be compared with.
    let entries = entries_of(&dir, entry_name(), APP_NAME);
    if access::writable(&dir) && !access::rehearsal() {
        remove_here()?;
    } else {
        match access::run_elevated(&[REMOVE_CMD.to_string()])? {
            Elevated::Exit(0) => {}
            Elevated::Exit(code) => return Err(NotRemoved::Failed(code).into()),
            Elevated::Declined => return Err(NotRemoved::Declined.into()),
        }
    }
    // Only now that it is going: the rest is the user's own.
    if let Some(rec) = load_record() {
        for link in rec.shortcuts {
            let _ = std::fs::remove_file(link);
        }
    }
    let _ = std::fs::remove_file(record_path());
    for name in entries {
        let _ = crate::reg::delete(&format!("{}\\{}", APPS_KEY, name));
    }
    // Here and not in `remove_here`: that may run as an administrator who
    // is another user, with another data folder.
    remove_cache();
    Ok(())
}

/// `hoyomi self-uninstall [--ask]`. With `--ask`, which is how Windows' list
/// of installed apps runs it, there is no console: it asks before it does
/// anything and says in a window what went wrong.
#[cfg(windows)]
pub fn uninstall_cli(args: &[String]) -> Result<()> {
    let ask = args.iter().any(|a| a == ASK_FLAG);
    let lang = crate::settings::Settings::load().language;
    let tr = |text: Text| crate::i18n::tr(lang, text);
    let run = || -> Result<()> {
        let dir = own_dir().ok_or(NotRemoved::NotInstalled)?;
        let question = format!(
            "{}\n\n{}",
            tr(Text::UninstallHoyomiLauncher),
            tr(Text::InstalledGamesLauncherSettingsKept),
        );
        if ask && !confirm_box(&question) {
            return Ok(());
        }
        // The launcher may be open, or behind its tray icon: its exe could
        // not be deleted then. It stops its downloads and exits. Whether
        // one is there is looked at first: once asked, it is gone.
        let was_running = crate::instance::is_running();
        if !crate::instance::quit_running(std::time::Duration::from_secs(10), false) {
            return Err(NotRemoved::StillRunning.into());
        }
        let done = uninstall();
        // Closed for an uninstall that then did not happen (the prompt was
        // answered with No, say): the launcher that was running is started
        // again. It comes up with its window, and its downloads stopped.
        // Only while it still is the installed launcher: one that has lost
        // its marker would not know itself.
        if done.is_err() && was_running && own_dir().is_some() {
            let _ = launch(&dir.join(EXE_NAME), &[]);
        }
        done
    };
    let done = run();
    if let (true, Err(e)) = (ask, &done) {
        message_box(&why_not_removed(lang, e));
    }
    done
}

#[cfg(not(windows))]
pub fn uninstall_cli(_args: &[String]) -> Result<()> {
    uninstall()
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
             del /f /q \"%HOYOMI_RM_EXE%.old\" \"%HOYOMI_RM_EXE%.new\" \"%HOYOMI_RM_EXE%.put\" 2>nul & rmdir \"%HOYOMI_RM_DIR%\" 2>nul\"",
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
        MessageBoxW(
            std::ptr::null_mut(),
            util::wide(text).as_ptr(),
            util::wide("hoyoMI Launcher").as_ptr(),
            MB_OK | MB_ICONERROR,
        );
    }
    #[cfg(not(windows))]
    eprintln!("{}", text);
}

/// A question in a window of Windows' own, answered with Yes or No.
#[cfg(windows)]
fn confirm_box(text: &str) -> bool {
    use windows_sys::Win32::UI::WindowsAndMessaging::{MessageBoxW, IDYES, MB_ICONQUESTION, MB_YESNO};
    let answer = unsafe {
        MessageBoxW(
            std::ptr::null_mut(),
            util::wide(text).as_ptr(),
            util::wide("hoyoMI Launcher").as_ptr(),
            MB_YESNO | MB_ICONQUESTION,
        )
    };
    answer == IDYES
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
    if portable() {
        return Startup::Run;
    }
    if is_installed_copy() {
        // Keep the record pointing here and at the right version.
        let dir = me.parent().unwrap_or(Path::new(".")).to_path_buf();
        let stale = load_record().is_none_or(|r| !same_file(&r.path, &dir) || r.version != version::CURRENT);
        if stale {
            let mut rec = load_record().filter(|r| same_file(&r.path, &dir)).unwrap_or_default();
            rec.path = dir.clone();
            rec.version = version::CURRENT.to_string();
            let _ = save_record(&rec);
        }
        // Also for a launcher installed before it kept an entry in Windows'
        // list of installed apps, and after it has updated itself.
        list_install(&dir);
        return Startup::Run;
    }
    // An installed launcher whose exe went missing half way through being
    // replaced: this start is the first that can see to it.
    if let Some(rec) = read_record() {
        bring_back(&rec.path.join(EXE_NAME));
    }
    let Some(rec) = load_record() else { return Startup::Installer };
    let target = rec.path.join(EXE_NAME);
    if version::compare(version::CURRENT, &rec.version) == Ordering::Greater {
        // The installed copy may be running: it stops its downloads and
        // exits, leaving them for the one started below to go on with.
        crate::instance::quit_running(std::time::Duration::from_secs(10), true);
        if let Err(e) = install_to(&rec.path, None) {
            let text = crate::i18n::tr1(
                crate::settings::Settings::load().language,
                Text::CouldNotUpdateInstalledLauncher,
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

/// Whether `hoyomi self-install` makes the shortcuts: `asked`, it was not
/// told otherwise (`--no-shortcuts`). Not in a run on a data folder of its
/// own (`own_data`: `HOYOMI_DATA_DIR`, as every run made for testing has
/// it), unless they go to a scratch folder (`scratch_links`:
/// `HOYOMI_DEBUG_SHORTCUT_DIR`). There is one Desktop and one Start menu,
/// whatever the data folder: the shortcuts would be written over those of
/// the launcher installed for everyday use, and the uninstall of this copy
/// would then remove them. The command is all it takes, and a test that
/// leaves the option out is not to cost the user their shortcuts. The
/// install window is no such case: its two boxes are ticked by a person.
fn cli_shortcuts(asked: bool, own_data: bool, scratch_links: bool) -> bool {
    asked && (!own_data || scratch_links)
}

/// `hoyomi self-install <folder> [--no-shortcuts]`: install without the window.
pub fn cli(args: &[String]) -> Result<()> {
    let dir = args.first().with_context(|| crate::cli::usage("self-install"))?;
    let asked = !args.iter().any(|a| a == "--no-shortcuts");
    let on = cli_shortcuts(asked, std::env::var_os("HOYOMI_DATA_DIR").is_some(), std::env::var_os("HOYOMI_DEBUG_SHORTCUT_DIR").is_some());
    let done = install_to(Path::new(dir), Some(Shortcuts { desktop: on, start_menu: on }))?;
    println!("installed {} to {}", version::CURRENT, done.exe.display());
    if asked && !on {
        println!("no shortcuts were made: HOYOMI_DATA_DIR is set, and on the Desktop and in the Start menu they would take the place of those of the launcher that is installed without it");
    }
    for (_, why) in &done.missing {
        eprintln!("warning: {}", why);
    }
    Ok(())
}

#[cfg(test)]
mod tests;
