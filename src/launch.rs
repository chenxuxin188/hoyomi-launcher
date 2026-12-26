//! Starting the game process and waiting for it to exit, and finding a game
//! again that a launcher before this one started.

use crate::failure::{self, Cause};
use crate::settings::{DisplayMode, GameSettings};
use anyhow::Result;
use serde::{Deserialize, Serialize};
use std::path::Path;
use std::time::Duration;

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
    }
    match gs.display_mode {
        DisplayMode::Game => {}
        DisplayMode::Fullscreen => args.push("-screen-fullscreen 1".into()),
        DisplayMode::Windowed => args.push("-screen-fullscreen 0".into()),
        // A game that was left in fullscreen shows no window to take the
        // frame off, so that is said as well.
        DisplayMode::Borderless => args.push("-screen-fullscreen 0 -popupwindow".into()),
    }
    let extra = gs.launch_args.trim();
    if !extra.is_empty() {
        args.push(extra.to_string());
    }
    args.join(" ")
}

/// The error for a game that Windows did not start, and said why with
/// `error`. The prompt for administrator rights answered with No is no
/// failure of anything: it is marked as declined, for whoever reports the
/// rest to say nothing of it. Every other error stays in the chain as what
/// it is, so that a program that is not there can be told from one that
/// Windows will not run.
fn not_started(exe: &Path, error: std::io::Error) -> anyhow::Error {
    // ERROR_CANCELLED.
    if error.raw_os_error() == Some(1223) {
        return failure::marked(Cause::Declined, format!("{} was not started: the Windows prompt was answered with No", exe.display()));
    }
    anyhow::Error::new(error).context(format!("failed to start {}", exe.display()))
}

/// How long a start waits before its one further try, where the game's
/// program was held open by somebody else at the first.
const HELD_WAIT: Duration = Duration::from_millis(150);

/// Whether Windows would not start a program because somebody has its file
/// open for writing (ERROR_SHARING_VIOLATION). That is never the game
/// itself, since a program that runs can be started once more: it is
/// whoever looks at the file at this moment, and the launcher is one of
/// those, when it asks whether the game is running (`fsx::in_use`).
fn held_open(error: &std::io::Error) -> bool {
    error.raw_os_error() == Some(32)
}

/// `start`, and once more after `wait` where it found the program held
/// open: whoever only looks at the file has let go of it by then, and the
/// user is not told that a game which is fine could not be started. Once,
/// and for nothing else: a start may have put a prompt of Windows before
/// the user, who is not to be asked the same thing again and again.
fn start_past_a_look<T>(mut start: impl FnMut() -> std::io::Result<T>, wait: impl FnOnce()) -> std::io::Result<T> {
    match start() {
        Err(e) if held_open(&e) => {
            wait();
            start()
        }
        res => res,
    }
}

/// Launch `exe` and block until it exits. Uses the shell so that games that
/// require elevation show the normal UAC prompt. `started` is called once
/// the game is running, with its process where Windows says which it is.
#[cfg(windows)]
pub fn launch_and_wait(exe: &Path, args: &str, started: impl FnOnce(Option<ProcessRef>)) -> Result<()> {
    use crate::util::wide;
    use windows_sys::Win32::Foundation::CloseHandle;
    use windows_sys::Win32::System::Threading::{WaitForSingleObject, INFINITE};
    use windows_sys::Win32::UI::Shell::{
        ShellExecuteExW, SEE_MASK_FLAG_NO_UI, SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW,
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;

    let file = wide(exe);
    let dir = wide(exe.parent().map(|p| p.as_os_str()).unwrap_or_default());
    let params = wide(args);
    let verb = wide("open");

    let mut info: SHELLEXECUTEINFOW = unsafe { std::mem::zeroed() };
    info.cbSize = std::mem::size_of::<SHELLEXECUTEINFOW>() as u32;
    // No message box of Windows' own for a start that fails (a program
    // that is gone or blocked): it belongs to no window, can lie behind the
    // launcher, and holds this thread, and so the game as "running", until
    // somebody finds it. The launcher says what went wrong. The prompt for
    // administrator rights is no such box, and is shown as ever.
    info.fMask = SEE_MASK_NOCLOSEPROCESS | SEE_MASK_FLAG_NO_UI;
    info.lpVerb = verb.as_ptr();
    info.lpFile = file.as_ptr();
    info.lpParameters = params.as_ptr();
    info.lpDirectory = dir.as_ptr();
    info.nShow = SW_SHOWNORMAL;

    let shell = || match unsafe { ShellExecuteExW(&mut info) } {
        0 => Err(std::io::Error::last_os_error()),
        _ => Ok(()),
    };
    let begun = start_past_a_look(shell, || {
        crate::note!("{} is held open by another program at this moment: it is started once more", exe.display());
        std::thread::sleep(HELD_WAIT);
    });
    if let Err(error) = begun {
        return Err(not_started(exe, error));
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
        anyhow::bail!("game exited with {}", status);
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
        use crate::util::wide;
        use windows_sys::Win32::UI::Shell::ShellExecuteW;
        use windows_sys::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
        unsafe {
            ShellExecuteW(
                std::ptr::null_mut(),
                wide("open").as_ptr(),
                wide(target).as_ptr(),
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
    fn the_window_a_game_is_started_in() {
        use DisplayMode::*;
        for (mode, says) in [(Game, ""), (Fullscreen, "-screen-fullscreen 1"), (Windowed, "-screen-fullscreen 0"), (Borderless, "-screen-fullscreen 0 -popupwindow")] {
            let mut gs = GameSettings { display_mode: mode, width: 1600, height: 900, ..Default::default() };
            assert_eq!(build_args(&gs), says);
            gs.custom_resolution = true;
            assert_eq!(build_args(&gs), format!("-screen-width 1600 -screen-height 900 {}", says).trim_end());
            // What the user typed comes last, and so has the last word.
            gs.launch_args = " -dx12 ".into();
            assert!(build_args(&gs).ends_with(" -dx12"));
        }
    }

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

    #[test]
    fn a_declined_prompt_is_told_from_a_start_that_failed() {
        let exe = Path::new("D:\\Games\\Game.exe");
        // ERROR_CANCELLED: the user said No.
        let declined = not_started(exe, std::io::Error::from_raw_os_error(1223));
        assert_eq!(failure::classify(&declined), Some(Cause::Declined));
        assert!(declined.to_string().contains("Game.exe"), "{}", declined);
        // ERROR_FILE_NOT_FOUND: nothing was declined, and the error is still there to be asked.
        let missing = not_started(exe, std::io::Error::from_raw_os_error(2));
        assert_ne!(failure::classify(&missing), Some(Cause::Declined));
        let io = missing.chain().find_map(|e| e.downcast_ref::<std::io::Error>()).expect("the error of Windows is in the chain");
        assert_eq!(io.raw_os_error(), Some(2));
        assert!(format!("{:#}", missing).starts_with("failed to start D:\\Games\\Game.exe: "), "{:#}", missing);
        // ERROR_ACCESS_DENIED: a program Windows will not run is not a prompt declined either.
        assert_eq!(failure::classify(&not_started(exe, std::io::Error::from_raw_os_error(5))), Some(Cause::Denied));
    }

    /// The real thing. Without `SEE_MASK_FLAG_NO_UI` this would put a
    /// message box of Windows' on the screen and wait for it to be closed.
    #[cfg(windows)]
    #[test]
    fn a_game_whose_program_is_gone_fails_at_once_and_is_never_said_to_have_started() {
        let exe = std::env::temp_dir().join(format!("hoyomi-test-launch-{}", std::process::id())).with_extension("exe");
        let began = std::time::Instant::now();
        let error = launch_and_wait(&exe, "", |_| panic!("it did not start")).unwrap_err();
        assert!(began.elapsed() < std::time::Duration::from_secs(20), "it waited for something: {:?}", began.elapsed());
        let io = error.chain().find_map(|e| e.downcast_ref::<std::io::Error>()).expect("the error of Windows is in the chain");
        assert_eq!(io.kind(), std::io::ErrorKind::NotFound, "{:#}", error);
        assert_eq!(failure::classify(&error), None);
    }

    #[test]
    fn a_start_that_finds_the_program_held_open_is_tried_once_more() {
        // What `start` gives in turn; with the result, how often it was
        // called and how often it was waited for.
        let run = |errors: &[i32]| {
            let (mut calls, mut waits) = (0, 0);
            let res = start_past_a_look(
                || {
                    calls += 1;
                    match errors.get(calls - 1) {
                        Some(code) => Err(std::io::Error::from_raw_os_error(*code)),
                        None => Ok(()),
                    }
                },
                || waits += 1,
            );
            (res.map_err(|e| e.raw_os_error()), calls, waits)
        };
        // It starts: once, and nothing is waited for.
        assert_eq!(run(&[]), (Ok(()), 1, 0));
        // ERROR_SHARING_VIOLATION, and gone a moment later: the game starts.
        assert_eq!(run(&[32]), (Ok(()), 2, 1));
        // Still held: that is the answer, after the one further try.
        assert_eq!(run(&[32, 32, 32]), (Err(Some(32)), 2, 1));
        // Let go of, and then the prompt is answered with No.
        assert_eq!(run(&[32, 1223]), (Err(Some(1223)), 2, 1));
        // Nothing else is tried twice: a prompt declined (the user would
        // be asked again), a program that is gone, one Windows will not run.
        for code in [1223, 2, 5] {
            assert_eq!(run(&[code, 32]), (Err(Some(code)), 1, 0), "error {}", code);
        }
    }

    /// The real thing: the game's program held open for writing, as the
    /// launcher's own look at whether the game runs holds it for a moment.
    /// Windows starts no program from such a file, and says so with the
    /// error the second try is made for.
    #[cfg(windows)]
    #[test]
    fn a_program_held_open_for_writing_is_not_started_and_is_tried_twice() {
        let dir = std::env::temp_dir().join(format!("hoyomi-test-launch-held-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let exe = dir.join("Game.exe");
        let system = std::path::PathBuf::from(std::env::var_os("SystemRoot").unwrap()).join("System32").join("cmd.exe");
        std::fs::copy(system, &exe).unwrap();
        let held = std::fs::OpenOptions::new().write(true).open(&exe).unwrap();
        let began = std::time::Instant::now();
        // Were it started after all, it would exit at once.
        let error = launch_and_wait(&exe, "/c exit", |_| panic!("it did not start")).unwrap_err();
        assert!(began.elapsed() >= HELD_WAIT, "there was a second try: {:?}", began.elapsed());
        let io = error.chain().find_map(|e| e.downcast_ref::<std::io::Error>()).expect("the error of Windows is in the chain");
        assert!(held_open(io), "{:#}", error);
        assert_eq!(failure::classify(&error), Some(Cause::InUse));
        drop(held);
        let _ = std::fs::remove_dir_all(&dir);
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
