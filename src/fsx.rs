//! Positional file I/O helpers (no shared seek cursor, safe from many threads),
//! and trying again where another program holds a file for a moment.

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
}
