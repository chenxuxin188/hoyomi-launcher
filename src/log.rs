//! A short record of what the launcher did, for finding out afterwards why
//! something went wrong: `%APPDATA%\hoyoMILauncher\logs\launcher.log`.
//!
//! Only the window keeps one; a command-line run prints what it does. The
//! record stays small: past a megabyte the file becomes `launcher.old.log`,
//! in place of the one before. It is not sent anywhere. The name of the
//! user's own folder is left out of it, since people post these files.

use parking_lot::Mutex;
use std::fs::File;
use std::io::Write;
use std::path::{Path, PathBuf};

const NAME: &str = "launcher.log";
const OLD: &str = "launcher.old.log";
/// The size past which a new file is begun.
const LIMIT: u64 = 1024 * 1024;
/// The most of one entry that is kept.
const LONGEST: usize = 2000;

static LOG: Mutex<Option<Log>> = Mutex::new(None);

struct Log {
    dir: PathBuf,
    file: File,
    size: u64,
    limit: u64,
    /// The user's own folder, which is not written out.
    home: Option<String>,
}

impl Log {
    /// The record in `dir`, to be added to; begun anew if it has grown past
    /// `limit`.
    fn open(dir: &Path, limit: u64) -> Option<Log> {
        std::fs::create_dir_all(dir).ok()?;
        let path = dir.join(NAME);
        if std::fs::metadata(&path).is_ok_and(|m| m.len() > limit) {
            // Replaces the one from before.
            let _ = std::fs::rename(&path, dir.join(OLD));
        }
        let file = std::fs::OpenOptions::new().create(true).append(true).open(&path).ok()?;
        let size = file.metadata().map(|m| m.len()).unwrap_or(0);
        let home = dirs::home_dir().map(|h| h.to_string_lossy().into_owned()).filter(|h| h.len() > 3);
        Some(Log { dir: dir.to_path_buf(), file, size, limit, home })
    }

    fn add(&mut self, when: &str, text: &str) {
        let line = format!("{} {}\r\n", when, entry(text, self.home.as_deref()));
        if self.file.write_all(line.as_bytes()).is_ok() {
            self.size += line.len() as u64;
        }
    }
}

/// `text` as one line of the record.
fn entry(text: &str, home: Option<&str>) -> String {
    let mut line: String = text.chars().map(|c| if c.is_control() { ' ' } else { c }).take(LONGEST).collect();
    if let Some(home) = home {
        line = line.replace(home, "%USERPROFILE%");
    }
    line
}

/// Where the record is kept.
pub fn dir() -> PathBuf {
    crate::util::data_dir().join("logs")
}

/// Begins keeping the record, and has a crash of the launcher written to it.
pub fn start() {
    let Some(log) = Log::open(&dir(), LIMIT) else { return };
    *LOG.lock() = Some(log);
    let before = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        write(&format!("the launcher failed: {}", info));
        before(info);
    }));
}

/// Adds an entry, if a record is being kept. Use `note!`.
pub fn write(text: &str) {
    // Not waited for: a failure while an entry is being written must still
    // be able to end the launcher.
    let Some(mut slot) = LOG.try_lock_for(std::time::Duration::from_millis(200)) else { return };
    if slot.as_ref().is_some_and(|log| log.size > log.limit) {
        // The file has to be closed before it can be renamed.
        if let Some(Log { dir, limit, .. }) = slot.take() {
            *slot = Log::open(&dir, limit);
        }
    }
    if let Some(log) = slot.as_mut() {
        log.add(&now(), text);
    }
}

/// The time on the user's clock.
#[cfg(windows)]
fn now() -> String {
    use windows_sys::Win32::System::SystemInformation::GetLocalTime;
    let mut t = unsafe { std::mem::zeroed() };
    unsafe { GetLocalTime(&mut t) };
    format!(
        "{:04}-{:02}-{:02} {:02}:{:02}:{:02}.{:03}",
        t.wYear, t.wMonth, t.wDay, t.wHour, t.wMinute, t.wSecond, t.wMilliseconds
    )
}

#[cfg(not(windows))]
fn now() -> String {
    crate::util::now_unix().to_string()
}

/// Adds an entry to the launcher's record: `note!("installed {}", name)`.
#[macro_export]
macro_rules! note {
    ($($arg:tt)*) => {
        $crate::log::write(&format!($($arg)*))
    };
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_entry_is_one_line_without_the_users_folder() {
        assert_eq!(entry("a\r\nb\tc", None), "a  b c");
        assert_eq!(entry(r"C:\Users\Someone\Games\x failed", Some(r"C:\Users\Someone")), r"%USERPROFILE%\Games\x failed");
        assert_eq!(entry(&"é".repeat(LONGEST + 50), None).chars().count(), LONGEST);
    }

    #[test]
    fn the_record_is_begun_anew_when_it_has_grown() {
        let dir = std::env::temp_dir().join(format!("hoyomi-log-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let size = |name: &str| std::fs::metadata(dir.join(name)).map(|m| m.len()).ok();

        let mut log = Log::open(&dir, 200).unwrap();
        for i in 0..10 {
            log.add("t", &format!("entry number {} of the first run", i));
        }
        let first = log.size;
        drop(log);
        assert!(first > 200 && size(NAME) == Some(first) && size(OLD).is_none());

        // Added to while it is small, begun anew once it is not.
        let mut log = Log::open(&dir, 10_000).unwrap();
        assert_eq!(log.size, first);
        log.add("t", "more");
        drop(log);
        let grown = size(NAME).unwrap();
        assert!(grown > first);

        let mut log = Log::open(&dir, 200).unwrap();
        assert_eq!(log.size, 0);
        log.add("t", "new");
        drop(log);
        assert_eq!(size(OLD), Some(grown));
        assert_eq!(std::fs::read_to_string(dir.join(NAME)).unwrap(), "t new\r\n");

        // And the old one is replaced, not kept beside a third.
        let mut log = Log::open(&dir, 2).unwrap();
        log.add("t", "third");
        drop(log);
        assert_eq!(size(OLD), Some("t new\r\n".len() as u64));
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 2);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
