//! Why a task failed, where that is one of the causes a user can do
//! something about: a full disk, a file another program holds, a folder
//! that may not be written to, the Windows prompt answered with No, no
//! connection. The error itself stays what it was, an English sentence for
//! the log and for the detail under the message; the cause is what the
//! interface picks its own sentence by, in the reader's language.
//!
//! A cause is told from the kind of the error wherever the error has one
//! (Windows' error number, the kind of a network failure), not from its
//! words. Where the launcher itself is what says no (not enough room for
//! what is about to be downloaded), the error is made with `marked` and
//! carries its cause.

use crate::i18n;
use crate::settings::Lang;
use crate::util::fmt_bytes;
use std::fmt;
use std::io;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Cause {
    /// The disk has no room. With how much was needed and how much was
    /// free, where that was worked out beforehand; without, where Windows
    /// refused a write for want of room.
    NoSpace(Option<(u64, u64)>),
    /// Another program has the file open, or part of it locked.
    InUse,
    /// Windows refused the write: a file that is read-only, a folder the
    /// user may not write in, a virus scanner that will not have it.
    Denied,
    /// Administrator rights were needed and the prompt was answered with No.
    Declined,
    /// The servers could not be reached.
    Offline,
    /// Another launcher process is at work in the same game folder, or a
    /// move is copying another game into it.
    Busy,
    /// A move is copying another game into the folder an install was to
    /// put its game in. The folder is that game's from here on, and is no
    /// longer on record for the one that was to be installed (see
    /// `Shared::leave_to_the_move`): to wait and retry, as for `Busy`,
    /// would install the one game into the other.
    Taken,
    /// A list of the game's files, which an uninstall deletes by, is gone or
    /// damaged.
    NoList,
}

/// An error that says what it has to say and knows its cause.
#[derive(Debug)]
struct Marked {
    cause: Cause,
    text: String,
}

impl fmt::Display for Marked {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.text)
    }
}

impl std::error::Error for Marked {}

/// An error that reads `text` and is known to be of `cause`.
pub fn marked(cause: Cause, text: impl Into<String>) -> anyhow::Error {
    anyhow::Error::new(Marked { cause, text: text.into() })
}

/// The room that is to be left on a disk beyond what is about to be put on
/// it: nothing is begun that would fill the disk to the last byte. The same
/// for every task that asks before it writes, and for the install dialog,
/// which says beforehand what such a task would find.
pub const SPARE_BYTES: u64 = 256 * 1024 * 1024;

/// The error for a disk that has `free` bytes where `need` are wanted.
pub fn no_space(need: u64, free: u64) -> anyhow::Error {
    marked(
        Cause::NoSpace(Some((need, free))),
        format!("not enough disk space: {} needed, {} free", fmt_bytes(need), fmt_bytes(free)),
    )
}

/// An error for a write the disk did not take, in a way that puts the disk
/// itself in doubt (see `disk_in_doubt`). It reads as it would without this.
#[derive(Debug)]
struct LostWrite(String);

impl fmt::Display for LostWrite {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for LostWrite {}

/// An error that reads `text`, for a task that ends over a write which
/// failed as `disk_in_doubt` has it: whoever goes on in that folder is to
/// read its files before taking anything on record for granted (see
/// `task::run`).
pub fn lost_write(text: impl Into<String>) -> anyhow::Error {
    anyhow::Error::new(LostWrite(text.into()))
}

/// Whether `error` is one made by `lost_write`, under whatever was said
/// about it since.
pub fn is_lost_write(error: &anyhow::Error) -> bool {
    error.chain().any(|e| e.is::<LostWrite>())
}

/// Whether a write to a file that failed with `e` leaves the disk under
/// it in doubt: a drive unplugged, a network share that dropped, a disk
/// that reports errors. Windows writes behind, and throws away what it
/// still held for a drive that goes: what was written in the seconds
/// before is then not sure to be on the disk, whatever the launcher has on
/// record about it. Not so where Windows names a reason that is none of
/// the disk's: no room, a file in use, no leave to write, a name it will
/// not have, a file larger than the disk's format can hold, a virus
/// scanner's verdict on the file, a file that was made ready on one drive
/// and belongs on another (its place is behind a link to that drive) and
/// cannot be put there by renaming it. Whatever else it says is taken for
/// the disk's doing: reading the files once too often costs minutes, and a
/// damaged file taken for whole costs a game that will not start.
pub fn disk_in_doubt(e: &io::Error) -> bool {
    // ERROR_INVALID_NAME, ERROR_FILENAME_EXCED_RANGE; ERROR_VIRUS_INFECTED,
    // ERROR_VIRUS_DELETED; ERROR_NOT_SAME_DEVICE.
    #[cfg(windows)]
    if matches!(e.raw_os_error(), Some(123 | 206 | 225 | 226 | 17)) {
        return false;
    }
    let its_own = matches!(of_io(e), Some(Cause::NoSpace(_) | Cause::InUse | Cause::Denied));
    let none_of_the_disk_s = matches!(
        e.kind(),
        io::ErrorKind::Interrupted | io::ErrorKind::InvalidFilename | io::ErrorKind::FileTooLarge | io::ErrorKind::CrossesDevices
    );
    !its_own && !none_of_the_disk_s
}

/// The cause of an error of the file system or the network, if it is one
/// of those there is a sentence for.
pub fn of_io(e: &io::Error) -> Option<Cause> {
    use io::ErrorKind::*;
    // Windows' own numbers first: they tell a file that is in use from one
    // that may not be written, which the kinds do not.
    #[cfg(windows)]
    match e.raw_os_error() {
        // ERROR_HANDLE_DISK_FULL, ERROR_DISK_FULL.
        Some(39 | 112) => return Some(Cause::NoSpace(None)),
        // ERROR_SHARING_VIOLATION, ERROR_LOCK_VIOLATION.
        Some(32 | 33) => return Some(Cause::InUse),
        // ERROR_ACCESS_DENIED.
        Some(5) => return Some(Cause::Denied),
        _ => {}
    }
    match e.kind() {
        StorageFull | QuotaExceeded => Some(Cause::NoSpace(None)),
        PermissionDenied => Some(Cause::Denied),
        ConnectionRefused | ConnectionReset | ConnectionAborted | NotConnected | TimedOut | HostUnreachable
        | NetworkUnreachable | NetworkDown => Some(Cause::Offline),
        _ => None,
    }
}

/// Whether a request failed on the way: no connection was made, none of it
/// was answered in time, or the answer broke off. An answer that says no
/// (a status of 403, of 500) is not of this kind: the server was reached.
fn on_the_way(e: &reqwest::Error) -> bool {
    !e.is_status() && (e.is_connect() || e.is_timeout() || e.is_request() || e.is_body())
}

/// The cause of `error`, if it is one of those there is a sentence for:
/// the first that anything in its chain names, the outermost first.
pub fn classify(error: &anyhow::Error) -> Option<Cause> {
    error.chain().find_map(|e| {
        if let Some(marked) = e.downcast_ref::<Marked>() {
            Some(marked.cause)
        } else if let Some(io) = e.downcast_ref::<io::Error>() {
            of_io(io)
        } else {
            e.downcast_ref::<reqwest::Error>().filter(|e| on_the_way(e)).map(|_| Cause::Offline)
        }
    })
}

impl Cause {
    /// What happened and what to do about it, for the reader of `lang`.
    pub fn advice(self, lang: Lang) -> String {
        let t = |zh: &'static str, en: &'static str| i18n::tr(lang, zh, en).to_string();
        match self {
            Cause::NoSpace(Some((need, free))) => i18n::tr2(
                lang,
                "磁盘空间不足：需要 {1}，目前可用 {2}。请清理这个磁盘，或换一个空间更大的磁盘，然后重试。",
                "Not enough disk space: {1} needed, {2} free. Free up space on this drive, or use a drive with more room, then retry.",
                &fmt_bytes(need),
                &fmt_bytes(free),
            ),
            Cause::NoSpace(None) => t(
                "磁盘已满，文件写不进去。请清理这个磁盘，然后重试；已下载的部分会保留。",
                "The disk is full, so a file could not be written. Free up space on this drive, then retry; what was downloaded is kept.",
            ),
            Cause::InUse => t(
                "有文件正被其他程序占用。请关闭游戏和可能打开了游戏文件夹的程序（杀毒软件扫描、备份、其他启动器），然后重试。",
                "A file is in use by another program. Close the game and anything that may have its folder open (a virus scan, a backup, another launcher), then retry.",
            ),
            Cause::Denied => t(
                "Windows 拒绝了对游戏文件夹的写入。请确认游戏没有在运行、文件不是只读，并且杀毒软件或“受控文件夹访问”没有拦截启动器，然后重试。",
                "Windows refused a write to the game folder. Check that the game is not running, that the files are not read-only and that no virus scanner or Controlled folder access is blocking the launcher, then retry.",
            ),
            Cause::Declined => t(
                "这个文件夹需要管理员权限才能写入，而 Windows 的权限提示被拒绝了。请重试并在提示中选择“是”，或者换一个不需要管理员权限的文件夹（例如 Program Files 之外的位置）。",
                "This folder takes administrator permission to write to, and the Windows prompt was declined. Retry and choose Yes at the prompt, or pick a folder that needs no such permission (one outside Program Files).",
            ),
            Cause::Offline => t(
                "连接不上下载服务器。请检查网络连接，以及代理、VPN 或防火墙的设置，然后重试。",
                "The download server could not be reached. Check the network connection, and any proxy, VPN or firewall, then retry.",
            ),
            Cause::Busy => t(
                "一个移动任务或另一个启动器进程正在处理这个游戏文件夹。请等它完成，或关闭那个启动器，然后重试。",
                "A move, or another launcher process, is at work in this game folder. Wait for it to finish, or close that launcher, then retry.",
            ),
            Cause::Taken => t(
                "另一个游戏正在被移动到这个文件夹，所以这里不能再安装别的游戏，这个文件夹也不再记为本游戏的安装位置。请关闭此提示，然后重新安装并另选一个文件夹。",
                "Another game is being moved into this folder, so nothing else can be installed there, and the folder is no longer set for this game. Dismiss this, then install again and choose another folder.",
            ),
            Cause::NoList => t(
                "游戏的文件清单读不出来，没有删除任何文件。请先在游戏设置里“校验并修复文件”，再卸载。",
                "The record of this game's files cannot be read, so nothing was deleted. Run Verify & repair from the game's settings, then uninstall again.",
            ),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use anyhow::Context;

    #[cfg(windows)]
    fn windows(code: i32) -> io::Error {
        io::Error::from_raw_os_error(code)
    }

    #[cfg(windows)]
    #[test]
    fn an_error_of_windows_is_told_by_its_number() {
        assert_eq!(of_io(&windows(112)), Some(Cause::NoSpace(None)));
        assert_eq!(of_io(&windows(39)), Some(Cause::NoSpace(None)));
        assert_eq!(of_io(&windows(32)), Some(Cause::InUse));
        assert_eq!(of_io(&windows(33)), Some(Cause::InUse));
        assert_eq!(of_io(&windows(5)), Some(Cause::Denied));
        // The network, as Windows numbers it: refused, reset, timed out.
        for code in [10061, 10054, 10060] {
            assert_eq!(of_io(&windows(code)), Some(Cause::Offline), "{}", code);
        }
        // A file that is not there, a name that is too long: no sentence for those.
        assert_eq!(of_io(&windows(2)), None);
        assert_eq!(of_io(&windows(206)), None);
    }

    #[cfg(windows)]
    #[test]
    fn a_write_that_failed_puts_the_disk_in_doubt_unless_windows_names_another_reason() {
        // A drive letter that is gone, a device not ready, a share that
        // dropped, a device that is no longer connected, an error of the
        // disk itself, a file whose volume was taken away under it.
        for code in [3, 21, 55, 64, 1167, 1117, 23, 1006, 433] {
            assert!(disk_in_doubt(&windows(code)), "{}", code);
        }
        // A write that took too long is the drive's doing too, though the
        // same number from a server says the network is down.
        assert!(disk_in_doubt(&windows(121)));
        assert!(disk_in_doubt(&io::Error::from(io::ErrorKind::WriteZero)));
        // No room, in use, locked, refused; a name Windows will not have;
        // a file too large for a FAT disk; one the virus scanner will not
        // have; one that cannot be renamed onto another drive, where a
        // folder of the game is a link to one.
        for code in [112, 39, 32, 33, 5, 123, 206, 223, 225, 226, 17] {
            assert!(!disk_in_doubt(&windows(code)), "{}", code);
        }
        assert!(!disk_in_doubt(&io::Error::from(io::ErrorKind::CrossesDevices)));
        // Stopped by the launcher itself.
        assert!(!disk_in_doubt(&io::Error::from(io::ErrorKind::Interrupted)));

        // The error says what it said, and is known again under what is
        // said about it; it names none of the causes there is advice for.
        let lost = lost_write("cannot write E:\\Games\\a.pck: The device is not ready. (os error 21)");
        assert_eq!(lost.to_string(), "cannot write E:\\Games\\a.pck: The device is not ready. (os error 21)");
        assert_eq!(classify(&lost), None);
        assert!(is_lost_write(&lost) && is_lost_write(&lost.context("the update could not be finished")));
        assert!(!is_lost_write(&no_space(2, 1)) && !is_lost_write(&anyhow::anyhow!("cannot write a.pck")));
    }

    #[test]
    fn an_error_without_a_number_is_told_by_its_kind() {
        let of = |kind| of_io(&io::Error::new(kind, "made up"));
        assert_eq!(of(io::ErrorKind::StorageFull), Some(Cause::NoSpace(None)));
        assert_eq!(of(io::ErrorKind::PermissionDenied), Some(Cause::Denied));
        assert_eq!(of(io::ErrorKind::ConnectionReset), Some(Cause::Offline));
        assert_eq!(of(io::ErrorKind::TimedOut), Some(Cause::Offline));
        assert_eq!(of(io::ErrorKind::NotFound), None);
        assert_eq!(of(io::ErrorKind::UnexpectedEof), None);
        assert_eq!(of(io::ErrorKind::Other), None);
    }

    #[test]
    fn the_cause_is_found_under_what_was_said_about_it() {
        // As the tasks wrap what the file system tells them.
        let wrapped = |e: io::Error| Err::<(), _>(e).context("cannot write D:\\Games\\a.pck").context("the update could not be finished").unwrap_err();
        assert_eq!(classify(&wrapped(io::Error::new(io::ErrorKind::StorageFull, "full"))), Some(Cause::NoSpace(None)));
        assert_eq!(classify(&wrapped(io::Error::new(io::ErrorKind::PermissionDenied, "no"))), Some(Cause::Denied));
        assert_eq!(classify(&wrapped(io::Error::new(io::ErrorKind::NotFound, "gone"))), None);
        // An error that carries its cause keeps it, and its words.
        let short = no_space(120 << 30, 3 << 30);
        assert_eq!(classify(&short), Some(Cause::NoSpace(Some((120 << 30, 3 << 30)))));
        assert_eq!(short.to_string(), "not enough disk space: 120.00 GB needed, 3.00 GB free");
        let declined = marked(Cause::Declined, "the prompt was declined").context("cannot install");
        assert_eq!(classify(&declined), Some(Cause::Declined));
        assert_eq!(format!("{:#}", declined), "cannot install: the prompt was declined");
        // Words alone name no cause, whatever they say.
        assert_eq!(classify(&anyhow::anyhow!("not enough disk space: access is denied, no connection")), None);
    }

    /// With a server on this PC that listens and never answers, and a port
    /// nothing listens on: no request leaves the PC.
    #[test]
    fn a_request_that_does_not_get_through_is_no_connection() {
        let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        let silent = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = silent.local_addr().unwrap().port();
        let http = reqwest::Client::builder().timeout(std::time::Duration::from_millis(300)).no_proxy().build().unwrap();
        let ask = || rt.block_on(async { http.get(format!("http://127.0.0.1:{}/", port)).send().await });
        let timed_out = ask().unwrap_err();
        assert!(timed_out.is_timeout(), "{:?}", timed_out);
        let wrapped = anyhow::Error::new(timed_out).context("failed to query the Sophon build");
        assert_eq!(classify(&wrapped), Some(Cause::Offline));
        // Nothing listens once the listener is gone.
        drop(silent);
        let refused = ask().unwrap_err();
        assert!(!refused.is_status(), "{:?}", refused);
        assert_eq!(classify(&anyhow::Error::new(refused)), Some(Cause::Offline));
    }

    /// A server that answers "no" was reached: that is not the network.
    #[test]
    fn an_answer_that_says_no_is_not_no_connection() {
        use std::io::{Read, Write};
        let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        let server = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = server.local_addr().unwrap().port();
        let answering = std::thread::spawn(move || {
            let (mut stream, _) = server.accept().unwrap();
            let _ = stream.read(&mut [0u8; 1024]);
            let _ = stream.write_all(b"HTTP/1.1 403 Forbidden\r\ncontent-length: 0\r\nconnection: close\r\n\r\n");
        });
        let http = reqwest::Client::builder().timeout(std::time::Duration::from_secs(5)).no_proxy().build().unwrap();
        let answer = rt.block_on(async { http.get(format!("http://127.0.0.1:{}/", port)).send().await }).unwrap();
        let refused = answer.error_for_status().unwrap_err();
        answering.join().unwrap();
        assert!(refused.is_status());
        assert_eq!(classify(&anyhow::Error::new(refused)), None);
    }

    #[test]
    fn every_cause_has_a_sentence_in_every_language_with_its_sizes_in_it() {
        let causes = [Cause::NoSpace(Some((5 << 30, 1 << 30))), Cause::NoSpace(None), Cause::InUse, Cause::Denied, Cause::Declined, Cause::Offline, Cause::Busy, Cause::Taken, Cause::NoList];
        for lang in Lang::ALL {
            let mut seen = std::collections::HashSet::new();
            for cause in causes {
                let text = cause.advice(lang);
                assert!(text.chars().count() > 20 && !text.contains('{'), "{:?} {:?}: {}", lang, cause, text);
                assert!(seen.insert(text), "{:?} {:?} reads like another", lang, cause);
            }
            let sized = Cause::NoSpace(Some((5 << 30, 1 << 30))).advice(lang);
            assert!(sized.contains("5.00 GB") && sized.contains("1.00 GB"), "{:?}: {}", lang, sized);
        }
        // Not left in English where the interface is not.
        assert_ne!(Cause::Offline.advice(Lang::Ja), Cause::Offline.advice(Lang::En));
        assert_ne!(Cause::Offline.advice(Lang::Ko), Cause::Offline.advice(Lang::En));
    }
}
