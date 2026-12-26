//! Positional file I/O helpers (no shared seek cursor, safe from many threads),
//! trying again where another program holds a file for a moment, asking a
//! drive whether it is a hard disk, and telling from its file whether a
//! program is running.

use std::fs::File;
use std::io;
use std::path::Path;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::Duration;

#[cfg(windows)]
pub fn write_all_at(f: &File, mut buf: &[u8], mut offset: u64) -> io::Result<()> {
    use std::os::windows::fs::FileExt;
    while !buf.is_empty() {
        let n = f.seek_write(buf, offset)?;
        if n == 0 {
            return Err(io::ErrorKind::WriteZero.into());
        }
        buf = &buf[n..];
        offset += n as u64;
    }
    Ok(())
}

#[cfg(windows)]
pub fn read_exact_at(f: &File, mut buf: &mut [u8], mut offset: u64) -> io::Result<()> {
    use std::os::windows::fs::FileExt;
    while !buf.is_empty() {
        let n = f.seek_read(buf, offset)?;
        if n == 0 {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        let tmp = buf;
        buf = &mut tmp[n..];
        offset += n as u64;
    }
    Ok(())
}

#[cfg(unix)]
pub fn write_all_at(f: &File, buf: &[u8], offset: u64) -> io::Result<()> {
    use std::os::unix::fs::FileExt;
    f.write_all_at(buf, offset)
}

#[cfg(unix)]
pub fn read_exact_at(f: &File, buf: &mut [u8], offset: u64) -> io::Result<()> {
    use std::os::unix::fs::FileExt;
    f.read_exact_at(buf, offset)
}

/// Whether the drive `path` is on has to move a head to get from one place
/// to another, as a hard disk has and a solid-state drive has not: what
/// the drive itself tells Windows. `None` where it does not say, or cannot
/// be asked: a network share, a folder not named by a drive letter, some
/// USB adapters. Asking needs no rights.
///
/// HOYOMI_DEBUG_SEEKS=1 (or 0) answers for every drive, for testing what
/// is done on a hard disk without having one.
#[cfg(windows)]
pub fn seeks(path: &Path) -> Option<bool> {
    use windows_sys::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::Storage::FileSystem::{CreateFileW, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING};
    use windows_sys::Win32::System::Ioctl::{
        PropertyStandardQuery, StorageDeviceSeekPenaltyProperty, DEVICE_SEEK_PENALTY_DESCRIPTOR, IOCTL_STORAGE_QUERY_PROPERTY, STORAGE_PROPERTY_QUERY,
    };
    use windows_sys::Win32::System::IO::DeviceIoControl;

    if let Ok(pretended) = std::env::var("HOYOMI_DEBUG_SEEKS") {
        return Some(pretended == "1");
    }
    let volume = crate::util::wide(format!("\\\\.\\{}:", drive_letter(path)?));
    let query = STORAGE_PROPERTY_QUERY {
        PropertyId: StorageDeviceSeekPenaltyProperty,
        QueryType: PropertyStandardQuery,
        AdditionalParameters: [0],
    };
    let mut answer = DEVICE_SEEK_PENALTY_DESCRIPTOR { Version: 0, Size: 0, IncursSeekPenalty: 0 };
    let mut got = 0u32;
    // Opened for nothing but to be asked: no right to read or write the
    // volume is wanted, which is why this needs no administrator.
    let answered = unsafe {
        let handle = CreateFileW(volume.as_ptr(), 0, FILE_SHARE_READ | FILE_SHARE_WRITE, std::ptr::null(), OPEN_EXISTING, 0, std::ptr::null_mut());
        if handle == INVALID_HANDLE_VALUE {
            return None;
        }
        let ok = DeviceIoControl(
            handle,
            IOCTL_STORAGE_QUERY_PROPERTY,
            &query as *const STORAGE_PROPERTY_QUERY as *const _,
            std::mem::size_of::<STORAGE_PROPERTY_QUERY>() as u32,
            &mut answer as *mut DEVICE_SEEK_PENALTY_DESCRIPTOR as *mut _,
            std::mem::size_of::<DEVICE_SEEK_PENALTY_DESCRIPTOR>() as u32,
            &mut got,
            std::ptr::null_mut(),
        );
        CloseHandle(handle);
        ok != 0
    };
    (answered && got as usize >= std::mem::size_of::<DEVICE_SEEK_PENALTY_DESCRIPTOR>()).then_some(answer.IncursSeekPenalty != 0)
}

#[cfg(not(windows))]
pub fn seeks(_: &Path) -> Option<bool> {
    None
}

/// The letter of the drive `path` is on, where it is on one that has a
/// letter: not a network share named by its server.
#[cfg(windows)]
fn drive_letter(path: &Path) -> Option<char> {
    use std::path::{Component, Prefix};
    let whole = std::path::absolute(path).ok()?;
    match whole.components().next()? {
        Component::Prefix(prefix) => match prefix.kind() {
            Prefix::Disk(letter) | Prefix::VerbatimDisk(letter) => Some(letter.to_ascii_uppercase() as char),
            _ => None,
        },
        _ => None,
    }
}

/// How long is waited before each further try at something another program
/// was in the way of: five tries over not quite two seconds.
const WAITS: [Duration; 4] = [
    Duration::from_millis(100),
    Duration::from_millis(250),
    Duration::from_millis(500),
    Duration::from_millis(1000),
];
/// Tries again that are put in the log, per run of the launcher: a virus
/// scanner that gets in the way does so thousands of times in a download.
const MOST_NOTED: u32 = 30;

/// Whether an error is of the kind that is gone a moment later: another
/// program (a virus scanner, a backup, the search index) has the file open,
/// or part of it locked, for as long as it takes to look at it. A full disk
/// or a folder that is no longer there stay as they are, and are not waited for.
#[cfg(windows)]
fn passes(e: &io::Error) -> bool {
    // ERROR_ACCESS_DENIED, ERROR_SHARING_VIOLATION, ERROR_LOCK_VIOLATION.
    matches!(e.raw_os_error(), Some(5 | 32 | 33))
}

#[cfg(not(windows))]
fn passes(_: &io::Error) -> bool {
    false
}

/// `op`, and again after each of `WAITS` for as long as it fails with an
/// error that passes. Returns what the last try gave, how many tries there
/// were, and the error that made the second one necessary.
fn try_again<T>(mut op: impl FnMut() -> io::Result<T>, mut wait: impl FnMut(Duration)) -> (io::Result<T>, usize, Option<io::Error>) {
    let mut tries = 1;
    let mut first = None;
    loop {
        match op() {
            Err(e) if passes(&e) && tries <= WAITS.len() => {
                wait(WAITS[tries - 1]);
                tries += 1;
                first.get_or_insert(e);
            }
            res => return (res, tries, first),
        }
    }
}

/// Does `op` to the file at `path`, trying again a few times over a couple
/// of seconds where another program is in the way for a moment (see
/// `passes`): one such moment is not to end a download of hours. Any other
/// error, and one that has not passed by then, is returned as it is.
/// `doing` says what `op` does, for the log. `op` has to be something that
/// can be done twice: an open, a write to a given place, a rename.
pub fn patiently<T>(doing: &str, path: &Path, op: impl FnMut() -> io::Result<T>) -> io::Result<T> {
    static NOTED: AtomicU32 = AtomicU32::new(0);
    let (res, tries, first) = try_again(op, std::thread::sleep);
    if let Some(e) = first {
        let nth = NOTED.fetch_add(1, Ordering::Relaxed);
        if nth < MOST_NOTED {
            let end = if res.is_ok() { "it went through on try" } else { "given up after try" };
            crate::note!("{} {}: {}; {} {}", doing, path.display(), e, end, tries);
        } else if nth == MOST_NOTED {
            crate::note!("more files were held by another program for a moment; not noted from here on");
        }
    }
    res
}

/// Whether the program at `path` is running, as far as the file tells:
/// Windows will not have a program that runs opened for writing, whoever
/// asks and whatever they would share it with (error 32), and gives that
/// answer for a game started by anything at all, not only by this launcher.
/// The file is opened and closed again; nothing is written to it. In one
/// try, so a virus scanner looking at the file at this moment reads as the
/// program running: `stays_in_use` is for whoever acts on the answer.
/// `false` for everything else, which says nothing of the kind: no such
/// file, one that may not be written, a drive that has gone.
#[cfg(windows)]
pub fn in_use(path: &Path) -> bool {
    // ERROR_SHARING_VIOLATION.
    std::fs::OpenOptions::new().write(true).open(path).is_err_and(|e| e.raw_os_error() == Some(32))
}

#[cfg(not(windows))]
pub fn in_use(_path: &Path) -> bool {
    false
}

/// `in_use`, asked again over a couple of seconds for as long as the answer
/// is yes: whatever only looks at the file has let go of it by then, and a
/// program that runs has not. For threads that may wait.
pub fn stays_in_use(path: &Path) -> bool {
    WAITS.iter().all(|wait| {
        let held = in_use(path);
        if held {
            std::thread::sleep(*wait);
        }
        held
    }) && in_use(path)
}

/// `stays_in_use`, for a game that is about to be started: whoever else
/// has the file open, for however long, is no reason not to start it, as
/// Windows starts a program that a virus scanner or a backup is reading. So
/// a process of that name has to be there as well, which every game that
/// runs has; with none the answer is there at once.
pub fn is_running(exe: &Path) -> bool {
    in_use(exe) && exe.file_name().is_some_and(|name| process_named(&name.to_string_lossy())) && stays_in_use(exe)
}

/// Whether there is a process whose program has the file name `name`,
/// whoever started it and with whatever rights: a list of names needs none,
/// where asking a process itself could be refused. Yes where Windows gives
/// no list: then the file alone has to tell.
#[cfg(windows)]
fn process_named(name: &str) -> bool {
    use windows_sys::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::System::Diagnostics::ToolHelp::{CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W, TH32CS_SNAPPROCESS};
    let name = name.to_lowercase();
    unsafe {
        let list = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
        if list == INVALID_HANDLE_VALUE {
            return true;
        }
        let mut one: PROCESSENTRY32W = std::mem::zeroed();
        one.dwSize = std::mem::size_of::<PROCESSENTRY32W>() as u32;
        let mut more = Process32FirstW(list, &mut one);
        let mut found = more == 0;
        while more != 0 && !found {
            let len = one.szExeFile.iter().position(|c| *c == 0).unwrap_or(one.szExeFile.len());
            found = String::from_utf16_lossy(&one.szExeFile[..len]).to_lowercase() == name;
            more = Process32NextW(list, &mut one);
        }
        CloseHandle(list);
        found
    }
}

#[cfg(not(windows))]
fn process_named(_name: &str) -> bool {
    false
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;
    use std::cell::RefCell;

    const ACCESS_DENIED: i32 = 5;
    const SHARING_VIOLATION: i32 = 32;
    const LOCK_VIOLATION: i32 = 33;
    const PATH_NOT_FOUND: i32 = 3;
    const DISK_FULL: i32 = 112;

    /// Runs `try_again` on something that fails with `errors` in turn and
    /// then works. Returns the result, the tries made and the waits between them.
    fn run(errors: &[i32]) -> (io::Result<usize>, usize, Vec<Duration>) {
        let calls = RefCell::new(0);
        let waits = RefCell::new(Vec::new());
        let (res, tries, first) = try_again(
            || {
                let n = *calls.borrow();
                *calls.borrow_mut() = n + 1;
                match errors.get(n) {
                    Some(code) => Err(io::Error::from_raw_os_error(*code)),
                    None => Ok(n),
                }
            },
            |d| waits.borrow_mut().push(d),
        );
        assert_eq!(tries, *calls.borrow(), "as many tries as it says");
        assert_eq!(first.map(|e| e.raw_os_error()), (tries > 1).then(|| errors.first().copied()));
        (res, tries, waits.into_inner())
    }

    #[test]
    fn what_works_is_done_once_and_not_waited_for() {
        let (res, tries, waits) = run(&[]);
        assert_eq!((res.unwrap(), tries), (0, 1));
        assert!(waits.is_empty());
    }

    #[test]
    fn a_file_held_for_a_moment_is_tried_again() {
        for code in [ACCESS_DENIED, SHARING_VIOLATION, LOCK_VIOLATION] {
            let (res, tries, waits) = run(&[code]);
            assert_eq!((res.unwrap(), tries), (1, 2), "error {}", code);
            assert_eq!(waits, WAITS[..1]);
        }
        // Held through four tries, by one thing and another: the fifth works.
        let (res, tries, waits) = run(&[SHARING_VIOLATION, ACCESS_DENIED, LOCK_VIOLATION, SHARING_VIOLATION]);
        assert_eq!((res.unwrap(), tries), (4, 5));
        assert_eq!(waits, WAITS);
    }

    #[test]
    fn a_file_that_stays_held_is_given_up_after_a_couple_of_seconds() {
        let (res, tries, waits) = run(&[SHARING_VIOLATION; 50]);
        assert_eq!(res.unwrap_err().raw_os_error(), Some(SHARING_VIOLATION));
        assert_eq!(tries, 5);
        assert_eq!(waits, WAITS);
        let all: Duration = waits.iter().sum();
        assert!(all >= Duration::from_secs(1) && all <= Duration::from_secs(3), "{:?}", all);
    }

    #[test]
    fn what_will_not_go_away_fails_at_once() {
        for code in [DISK_FULL, PATH_NOT_FOUND] {
            let (res, tries, waits) = run(&[code; 50]);
            assert_eq!(res.unwrap_err().raw_os_error(), Some(code));
            assert_eq!(tries, 1, "error {}", code);
            assert!(waits.is_empty());
        }
        // Nor after a wait: the file was let go, and now the disk is full.
        let (res, tries, waits) = run(&[SHARING_VIOLATION, DISK_FULL, DISK_FULL]);
        assert_eq!(res.unwrap_err().raw_os_error(), Some(DISK_FULL));
        assert_eq!((tries, waits.len()), (2, 1));
        // An error that Windows did not give (a write that wrote nothing).
        let mut calls = 0;
        let (res, tries, _) = try_again(
            || -> io::Result<()> {
                calls += 1;
                Err(io::ErrorKind::WriteZero.into())
            },
            |_| panic!("not waited for"),
        );
        assert!(res.is_err());
        assert_eq!((tries, calls), (1, 1));
    }

    #[test]
    fn a_drive_is_asked_by_its_letter_whether_it_seeks() {
        assert_eq!(drive_letter(Path::new("D:\\Games\\Star Rail")), Some('D'));
        assert_eq!(drive_letter(Path::new("e:/games")), Some('E'));
        assert_eq!(drive_letter(Path::new("\\\\?\\F:\\Games")), Some('F'));
        // A share has no letter, and its disk is not this computer's to ask.
        assert_eq!(drive_letter(Path::new("\\\\server\\share\\Games")), None);
        assert_eq!(drive_letter(Path::new("\\\\?\\UNC\\server\\share\\Games")), None);
        // A folder named from where the launcher runs is on that drive.
        let here = std::env::current_dir().unwrap();
        assert_eq!(drive_letter(Path::new("games")), drive_letter(&here));
        if std::env::var_os("HOYOMI_DEBUG_SEEKS").is_none() {
            assert_eq!(seeks(Path::new("\\\\server\\share\\Games")), None);
            // What this computer's own drive says is its own business;
            // asked twice, it says the same.
            let temp = std::env::temp_dir();
            assert_eq!(seeks(&temp), seeks(&temp.join("not").join("there")));
        }
    }

    /// The real thing: a file another program has open, as a virus scanner
    /// has one it is looking at, and lets go of a moment later.
    #[test]
    fn a_write_waits_for_a_file_another_program_holds() {
        use std::os::windows::fs::OpenOptionsExt;
        let path = std::env::temp_dir().join(format!("hoyomi-fsx-test-{}", std::process::id()));
        let held = std::fs::OpenOptions::new().write(true).create(true).truncate(true).share_mode(0).open(&path).unwrap();
        let open = || std::fs::OpenOptions::new().write(true).open(&path);
        assert_eq!(open().unwrap_err().raw_os_error(), Some(SHARING_VIOLATION));
        let letting_go = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(200));
            drop(held);
        });
        let began = std::time::Instant::now();
        let file = patiently("opening", &path, open).expect("opened once it was let go");
        assert!(began.elapsed() >= Duration::from_millis(100), "it had to wait");
        write_all_at(&file, b"data", 0).unwrap();
        drop(file);
        letting_go.join().unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), b"data");
        let _ = std::fs::remove_file(&path);
    }

    /// The real thing: a program of this test's own, started from a copy of
    /// `cmd.exe` as a game is started from its exe.
    #[test]
    fn a_program_that_runs_is_in_use_and_one_that_does_not_is_not() {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        let dir = std::env::temp_dir().join(format!("hoyomi-fsx-test-running-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let exe = dir.join("Game.exe");
        let system = std::path::PathBuf::from(std::env::var_os("SystemRoot").unwrap()).join("System32").join("cmd.exe");
        std::fs::copy(system, &exe).unwrap();
        let stamp = std::fs::metadata(&exe).unwrap().modified().unwrap();
        assert!(!in_use(&exe) && !stays_in_use(&exe) && !is_running(&exe), "not started yet");
        // It stays until it is let go.
        let mut child = std::process::Command::new(&exe)
            .args(["/c", "pause"])
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::null())
            .creation_flags(CREATE_NO_WINDOW)
            .spawn()
            .unwrap();
        assert!(in_use(&exe));
        let began = std::time::Instant::now();
        assert!(stays_in_use(&exe));
        assert!(began.elapsed() >= WAITS.iter().sum::<Duration>(), "asked again for as long as `patiently` would");
        assert!(is_running(&exe));
        drop(child.stdin.take());
        child.wait().unwrap();
        assert!(!in_use(&exe) && !stays_in_use(&exe) && !is_running(&exe), "it has ended");
        // Asking wrote nothing.
        assert_eq!(std::fs::metadata(&exe).unwrap().modified().unwrap(), stamp);
        // What is not a program that runs: no file, a folder, a file held
        // by somebody who only reads it and lets others write.
        assert!(!in_use(&dir.join("None.exe")) && !stays_in_use(&dir.join("None.exe")));
        assert!(!in_use(&dir));
        let reading = std::fs::File::open(&exe).unwrap();
        assert!(!in_use(&exe));
        drop(reading);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A scanner that reads the game's program for longer than anybody waits:
    /// Windows would start it, and so does the launcher.
    #[test]
    fn a_program_that_is_only_read_does_not_run() {
        use std::os::windows::fs::OpenOptionsExt;
        const FILE_SHARE_READ: u32 = 1;
        let path = std::env::temp_dir().join(format!("hoyomi-fsx-test-scanned-{}.exe", std::process::id()));
        std::fs::write(&path, b"MZ").unwrap();
        let scanner = std::fs::OpenOptions::new().read(true).share_mode(FILE_SHARE_READ).open(&path).unwrap();
        let began = std::time::Instant::now();
        assert!(in_use(&path) && !is_running(&path));
        assert!(began.elapsed() < WAITS.iter().sum::<Duration>(), "nobody waits for it");
        drop(scanner);
        let _ = std::fs::remove_file(&path);
        // This test's own process is on the list, however its name is written.
        let own = std::env::current_exe().unwrap().file_name().unwrap().to_string_lossy().into_owned();
        assert!(process_named(&own) && process_named(&own.to_uppercase()) && !process_named("no such program.exe"));
    }

    /// Held for a moment by something that shares it with nobody, as a
    /// virus scanner holds a file it looks at: in use at a glance, and not
    /// for whoever waits to see.
    #[test]
    fn a_file_held_for_a_moment_does_not_stay_in_use() {
        use std::os::windows::fs::OpenOptionsExt;
        let path = std::env::temp_dir().join(format!("hoyomi-fsx-test-glance-{}", std::process::id()));
        let held = std::fs::OpenOptions::new().write(true).create(true).truncate(true).share_mode(0).open(&path).unwrap();
        assert!(in_use(&path));
        let letting_go = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(200));
            drop(held);
        });
        assert!(!stays_in_use(&path));
        letting_go.join().unwrap();
        let _ = std::fs::remove_file(&path);
    }
}
