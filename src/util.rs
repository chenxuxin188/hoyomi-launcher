use std::path::{Path, PathBuf};

/// Parse a 32-char hex string into a 16-byte MD5 digest.
pub fn hex_to_md5(s: &str) -> Option<[u8; 16]> {
    let b = s.as_bytes();
    if b.len() != 32 {
        return None;
    }
    let mut out = [0u8; 16];
    for i in 0..16 {
        let hi = (b[i * 2] as char).to_digit(16)?;
        let lo = (b[i * 2 + 1] as char).to_digit(16)?;
        out[i] = ((hi << 4) | lo) as u8;
    }
    Some(out)
}

/// `bytes` in hexadecimal, two lower-case digits each.
pub fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{:02x}", b)).collect()
}

/// `text` (or a path) as Windows takes its strings: UTF-16 with a zero at the
/// end. A pointer to it is good only while it is there: until the call it was
/// made in the arguments of has returned, or as long as it has a name.
#[cfg(windows)]
pub fn wide(text: impl AsRef<std::ffi::OsStr>) -> Vec<u16> {
    use std::os::windows::ffi::OsStrExt;
    text.as_ref().encode_wide().chain(Some(0)).collect()
}

pub fn fmt_bytes(n: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KB", "MB", "GB", "TB"];
    let mut v = n as f64;
    let mut u = 0;
    while v >= 1024.0 && u < UNITS.len() - 1 {
        v /= 1024.0;
        u += 1;
    }
    if u == 0 {
        format!("{} B", n)
    } else {
        format!("{:.2} {}", v, UNITS[u])
    }
}

pub fn fmt_speed(bps: u64) -> String {
    format!("{}/s", fmt_bytes(bps))
}

pub fn fmt_duration(secs: u64) -> String {
    let h = secs / 3600;
    let m = (secs % 3600) / 60;
    let s = secs % 60;
    if h > 0 {
        format!("{}:{:02}:{:02}", h, m, s)
    } else {
        format!("{:02}:{:02}", m, s)
    }
}

/// Root folder for launcher data. Can be overridden with `HOYOMI_DATA_DIR`.
pub fn data_dir() -> PathBuf {
    if let Some(p) = std::env::var_os("HOYOMI_DATA_DIR") {
        return PathBuf::from(p);
    }
    dirs::config_dir()
        .unwrap_or_else(|| PathBuf::from("."))
        .join("hoyoMILauncher")
}

pub fn cache_dir() -> PathBuf {
    data_dir().join("cache")
}

/// Free bytes available on the volume that holds `path`.
#[cfg(windows)]
pub fn disk_free(path: &Path) -> Option<u64> {
    use windows_sys::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;
    // Walk up to the nearest existing ancestor; the API needs a real directory.
    let mut p = path.to_path_buf();
    while !p.exists() {
        if !p.pop() {
            return None;
        }
    }
    let mut free: u64 = 0;
    let ok = unsafe {
        GetDiskFreeSpaceExW(
            wide(&p).as_ptr(),
            &mut free,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
        )
    };
    if ok != 0 {
        Some(free)
    } else {
        None
    }
}

#[cfg(not(windows))]
pub fn disk_free(_path: &Path) -> Option<u64> {
    None
}

/// Whether `name` is fit to be one part of a path or of a web address as
/// it stands: letters, digits, `_`, `-` and `.` only, not beginning with a
/// dot, and at most `longest` of them. What the servers give as a version,
/// a game's id or a chunk's name is all of this kind, and a name that is
/// not could point anywhere.
pub fn plain_name(name: &str, longest: usize) -> bool {
    !name.is_empty()
        && name.len() <= longest
        && !name.starts_with('.')
        && name.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.'))
}

/// Join a manifest-relative path (always `/` separated) onto a root, refusing
/// anything that could escape the root.
pub fn safe_join(root: &Path, rel: &str) -> Option<PathBuf> {
    let mut out = root.to_path_buf();
    let mut any = false;
    for part in rel.split(['/', '\\']) {
        if part.is_empty() || part == "." {
            continue;
        }
        if part == ".." || part.contains(':') {
            return None;
        }
        out.push(part);
        any = true;
    }
    if any {
        Some(out)
    } else {
        None
    }
}

pub fn now_unix() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

/// How far the clock on the wall is ahead of UTC, in seconds, given one
/// moment as both show it (year, month, day, hour, minute, second).
fn offset_of(local: [i64; 6], utc: [i64; 6]) -> i64 {
    let day = match local[..3].cmp(&utc[..3]) {
        std::cmp::Ordering::Less => -86_400,
        std::cmp::Ordering::Equal => 0,
        std::cmp::Ordering::Greater => 86_400,
    };
    let of_day = |t: &[i64; 6]| t[3] * 3600 + t[4] * 60 + t[5];
    // The two clocks are read one after the other, and a second may pass
    // in between: no two zones are less than a quarter of an hour apart.
    let apart = day + of_day(&local) - of_day(&utc);
    (apart + 450).div_euclid(900) * 900
}

/// How far the clock on the wall is ahead of UTC right now, in seconds.
#[cfg(windows)]
fn local_offset() -> i64 {
    use windows_sys::Win32::Foundation::SYSTEMTIME;
    use windows_sys::Win32::System::SystemInformation::{GetLocalTime, GetSystemTime};
    let read = |clock: unsafe extern "system" fn(*mut SYSTEMTIME)| {
        let mut t: SYSTEMTIME = unsafe { std::mem::zeroed() };
        unsafe { clock(&mut t) };
        [t.wYear, t.wMonth, t.wDay, t.wHour, t.wMinute, t.wSecond].map(i64::from)
    };
    offset_of(read(GetLocalTime), read(GetSystemTime))
}

#[cfg(not(windows))]
fn local_offset() -> i64 {
    0
}

/// The moment `at` (seconds since 1970) for someone who reads it at `now`
/// off a clock `offset` seconds ahead of UTC: the time of day if it is less
/// than a day ago (`14:05`), the date otherwise (`2026-12-24`). No words in
/// it, so it reads the same in every language.
fn stamp_at(at: i64, now: i64, offset: i64) -> String {
    let written = iso_utc(at + offset);
    match (0..86_400).contains(&(now - at)) {
        true => written[11..16].to_string(),
        false => written[..10].to_string(),
    }
}

/// `stamp_at` by this PC's clock, as of now.
pub fn stamp(at: i64) -> String {
    stamp_at(at, now_unix(), local_offset())
}

/// When Windows started, and when it was last shut down in an orderly way,
/// both as Unix time. The second is `None` when it cannot be read.
#[cfg(windows)]
fn boot_and_shutdown() -> (i64, Option<i64>) {
    use windows_sys::Win32::System::SystemInformation::GetTickCount64;
    // Counts on through sleep and hibernation (and so through a "fast
    // startup", which is a hibernation), and starts anew at a real boot.
    let up = unsafe { GetTickCount64() } / 1000;
    let boot = now_unix() - up as i64;
    // 100 ns steps since 1601, as Windows writes the time on its way down.
    let shutdown = crate::reg::Key::open_machine("SYSTEM\\CurrentControlSet\\Control\\Windows")
        .and_then(|k| k.get_binary("ShutdownTime"))
        .filter(|b| b.len() == 8)
        .map(|b| u64::from_le_bytes(b[..8].try_into().unwrap()))
        .map(|t| (t / 10_000_000) as i64 - 11_644_473_600);
    (boot, shutdown)
}

#[cfg(not(windows))]
fn boot_and_shutdown() -> (i64, Option<i64>) {
    (0, None)
}

/// Whether the computer has gone down without warning (power cut, crash,
/// reset button) since `since`. What programs had written shortly before
/// may then never have reached the disk, although they were told it had.
pub fn crashed_since(since: i64) -> bool {
    let (boot, shutdown) = boot_and_shutdown();
    // Asked of the log only when Windows has been restarted at all.
    let logged = || logged_crash_since(since);
    went_down(since, boot, shutdown, &logged)
}

/// `logged`: whether Windows has put on record that it went down without
/// warning since then (`None`: the record cannot be read).
fn went_down(since: i64, boot: i64, shutdown: Option<i64>, logged: &dyn Fn() -> Option<bool>) -> bool {
    const SLACK: i64 = 5;
    if since <= 0 || boot <= since + SLACK {
        return false;
    }
    // The time of the last orderly shutdown says nothing about the ones
    // before it: down by a power cut, up again, shut down properly, and it
    // looks as if nothing had happened. The record does not forget.
    logged() == Some(true) || unclean_restart(since, boot, shutdown)
}

/// `secs` of Unix time as the event log writes times: `2026-12-24T09:45:20.000Z`.
fn iso_utc(secs: i64) -> String {
    let (days, rest) = (secs.div_euclid(86_400), secs.rem_euclid(86_400));
    // Days since 1970 to a date (Howard Hinnant's `civil_from_days`).
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let (day, month) = (doy - (153 * mp + 2) / 5 + 1, if mp < 10 { mp + 3 } else { mp - 9 });
    let year = yoe + era * 400 + i64::from(month <= 2);
    format!("{:04}-{:02}-{:02}T{:02}:{:02}:{:02}.000Z", year, month, day, rest / 3600, rest % 3600 / 60, rest % 60)
}

/// Whether the System event log holds, from `since` on, what Windows
/// writes when it finds at start that it was not shut down: "the previous
/// system shutdown was unexpected" (6008), or "the system has rebooted
/// without cleanly shutting down first" (Kernel-Power 41).
#[cfg(windows)]
fn logged_crash_since(since: i64) -> Option<bool> {
    use windows_sys::Win32::Foundation::{GetLastError, ERROR_NO_MORE_ITEMS};
    use windows_sys::Win32::System::EventLog::{EvtClose, EvtNext, EvtQuery, EvtQueryChannelPath};
    let query = format!(
        "*[System[((Provider[@Name='Microsoft-Windows-Kernel-Power'] and EventID=41) or \
         (Provider[@Name='EventLog'] and EventID=6008)) and TimeCreated[@SystemTime>='{}']]]",
        iso_utc(since)
    );
    let (channel, query) = (wide("System"), wide(&query));
    unsafe {
        let found = EvtQuery(0, channel.as_ptr(), query.as_ptr(), EvtQueryChannelPath);
        if found == 0 {
            return None;
        }
        let (mut event, mut count) = (0isize, 0u32);
        let any = EvtNext(found, 1, &mut event, 3000, 0, &mut count) != 0 && count > 0;
        let none = !any && GetLastError() == ERROR_NO_MORE_ITEMS;
        if any {
            EvtClose(event);
        }
        EvtClose(found);
        (any || none).then_some(any)
    }
}

#[cfg(not(windows))]
fn logged_crash_since(_since: i64) -> Option<bool> {
    None
}

fn unclean_restart(since: i64, boot: i64, shutdown: Option<i64>) -> bool {
    // Times are whole seconds, and the boot time is worked out, not read.
    const SLACK: i64 = 5;
    if since <= 0 || boot <= since + SLACK {
        // Unknown, or still the same run of Windows: all it was given, it has.
        return false;
    }
    // Restarted since. An orderly shutdown in between wrote everything out first.
    !shutdown.is_some_and(|s| s + SLACK >= since && s <= boot + SLACK)
}

/// Write `data` to `path` so that the file is either the old one or the new
/// one whatever happens meanwhile, and is on the disk when this returns.
pub fn write_atomic(path: &Path, data: &[u8]) -> std::io::Result<()> {
    write_atomic_as(path, data, false)
}

/// `write_atomic` for what a task of hours keeps on record about itself in
/// the game's folder: where another program (a virus scanner, a backup) has
/// the file or the one it replaces open for a moment, that moment is waited
/// out (see `fsx::patiently`) rather than ending the task. It can so take
/// some seconds, and is for threads that may wait: never the interface's,
/// nor one of the async workers.
pub fn write_atomic_patiently(path: &Path, data: &[u8]) -> std::io::Result<()> {
    write_atomic_as(path, data, true)
}

fn write_atomic_as(path: &Path, data: &[u8], patient: bool) -> std::io::Result<()> {
    use crate::fsx::patiently;
    use std::io::Write;
    let mut tmp = path.as_os_str().to_owned();
    tmp.push(".tmp");
    let tmp = PathBuf::from(tmp);
    // The two steps another program can be in the way of, and that can be
    // done again: making the file (one left from before is still looked
    // at), and putting it in the place of the old one (which is being read).
    let create = || std::fs::File::create(&tmp);
    let mut file = if patient { patiently("creating", &tmp, create)? } else { create()? };
    file.write_all(data)?;
    file.sync_all()?;
    drop(file);
    let rename = || std::fs::rename(&tmp, path);
    if patient {
        patiently("replacing", path, rename)
    } else {
        rename()
    }
}

/// Write `data` to `path` so that nobody reading `path` meanwhile finds
/// half of it. For what can be had again (the caches): not waited for to
/// be on the disk, and safe to do from several places at once.
pub fn write_temp_then_rename(path: &Path, data: &[u8]) -> std::io::Result<()> {
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let n = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let mut tmp = path.as_os_str().to_owned();
    tmp.push(format!(".{}-{}.tmp", std::process::id(), n));
    let tmp = PathBuf::from(tmp);
    std::fs::write(&tmp, data)?;
    std::fs::rename(&tmp, path).inspect_err(|_| drop(std::fs::remove_file(&tmp)))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The settings, the records of what is installed and the cache are found
    /// through the `dirs` crate. Were a new version of it to answer with
    /// another folder, the launcher would start as if for the first time.
    #[test]
    fn the_folders_windows_names_are_where_they_have_always_been() {
        let named = |variable: &str| PathBuf::from(std::env::var_os(variable).unwrap());
        assert_eq!(dirs::config_dir().unwrap(), named("APPDATA"));
        assert_eq!(dirs::data_dir().unwrap(), named("APPDATA"));
        assert_eq!(dirs::home_dir().unwrap(), named("USERPROFILE"));
        if std::env::var_os("HOYOMI_DATA_DIR").is_none() {
            assert_eq!(data_dir(), named("APPDATA").join("hoyoMILauncher"));
        }
    }

    #[cfg(windows)]
    #[test]
    fn a_text_for_windows_ends_in_a_zero() {
        assert_eq!(wide("aé"), [0x61, 0xe9, 0]);
        assert_eq!(wide(""), [0]);
        assert_eq!(wide(Path::new("C:\\名")), [0x43, 0x3a, 0x5c, 0x540d, 0]);
        assert_eq!(hex(&[0, 0xff, 0x1a]), "00ff1a");
    }

    #[test]
    fn names_that_are_only_names() {
        for good in ["5.8.0", "1Z8W5NHUQb", "hk4e_global", "0a1b2c3d4e5f6789_1048576", "zh-cn"] {
            assert!(plain_name(good, 64), "{}", good);
        }
        for bad in ["", ".", "..", ".hidden", "a/b", "a\\b", "C:x", "a b", "x\r\ny", "..\\..\\x", "%TEMP%", "名字"] {
            assert!(!plain_name(bad, 64), "{:?}", bad);
        }
        assert!(plain_name("abcd", 4) && !plain_name("abcde", 4));
    }

    #[test]
    fn paths_from_a_manifest_stay_inside() {
        let root = Path::new("C:\\Games\\X");
        assert_eq!(safe_join(root, "a/b.pck"), Some(root.join("a").join("b.pck")));
        assert_eq!(safe_join(root, "/a\\b"), Some(root.join("a").join("b")));
        for bad in ["..", "a/../../b", "C:\\Windows\\x.exe", "\\\\host\\share\\x", "a:b", ""] {
            assert!(safe_join(root, bad).is_none_or(|p| p.starts_with(root) && p != root), "{:?}", bad);
        }
        assert_eq!(safe_join(root, "C:\\Windows\\x.exe"), None);
        assert_eq!(safe_join(root, "a/../../b"), None);
    }

    #[test]
    fn a_crash_is_not_forgotten_for_a_shutdown_after_it() {
        // Downloading from 100, power cut at 150, up at 160, shut down
        // properly at 500, up at 600 and resumed.
        assert!(!unclean_restart(100, 600, Some(500)), "by the last shutdown alone it looks fine");
        assert!(went_down(100, 600, Some(500), &|| Some(true)));
        // Nothing on record, and an orderly shutdown in between: fine.
        assert!(!went_down(100, 600, Some(500), &|| Some(false)));
        assert!(!went_down(100, 600, Some(500), &|| None));
        // Nothing on record but no orderly shutdown either: not trusted.
        assert!(went_down(100, 600, Some(50), &|| Some(false)));
        // Still the same run of Windows: the record is not even asked.
        assert!(!went_down(100, 90, Some(50), &|| panic!("not asked")));
        assert!(!went_down(0, 600, None, &|| panic!("not asked")));
    }

    #[test]
    fn times_as_the_event_log_writes_them() {
        assert_eq!(iso_utc(0), "1970-01-01T00:00:00.000Z");
        assert_eq!(iso_utc(951_782_400), "2000-02-29T00:00:00.000Z");
        assert_eq!(iso_utc(1_798_105_520), "2026-12-24T09:45:20.000Z");
        assert_eq!(iso_utc(4_102_444_799), "2099-12-31T23:59:59.000Z");
    }

    #[test]
    fn a_moment_is_written_as_a_time_today_and_as_a_date_before() {
        // 2026-12-24 09:45:20 UTC, read in Shanghai (eight hours ahead).
        let (at, east) = (1_798_105_520, 8 * 3600);
        assert_eq!(stamp_at(at, at + 600, east), "17:45");
        assert_eq!(stamp_at(at, at + 86_399, east), "17:45");
        // A day old or more: which day it was.
        assert_eq!(stamp_at(at, at + 86_400, east), "2026-12-24");
        // Late in the evening there it is the next day already; west of
        // Greenwich still the day before in the small hours.
        assert_eq!(stamp_at(at + 7 * 3600, at + 30 * 86_400, east), "2026-12-25");
        assert_eq!(stamp_at(at - 9 * 3600, at + 30 * 86_400, -5 * 3600), "2026-12-23");
        assert_eq!(stamp_at(at, at + 60, -(3 * 3600 + 1800)), "06:15");
        // A clock that was set back since: not "a time today".
        assert_eq!(stamp_at(at, at - 5, 0), "2026-12-24");
    }

    #[test]
    fn the_clock_on_the_wall_is_told_from_utc() {
        let utc = [2026, 12, 24, 22, 30, 10];
        assert_eq!(offset_of([2026, 12, 25, 6, 30, 10], utc), 8 * 3600);
        assert_eq!(offset_of([2026, 12, 24, 17, 30, 10], utc), -5 * 3600);
        assert_eq!(offset_of(utc, utc), 0);
        // Across the end of a month and of a year, both ways.
        assert_eq!(offset_of([2027, 1, 1, 4, 15, 0], [2026, 12, 31, 22, 30, 0]), 5 * 3600 + 2700);
        assert_eq!(offset_of([2026, 2, 28, 16, 0, 0], [2026, 3, 1, 0, 0, 0]), -8 * 3600);
        // Read a second apart, on either side of the minute.
        assert_eq!(offset_of([2026, 12, 25, 6, 31, 0], [2026, 12, 24, 22, 30, 59]), 8 * 3600);
        assert_eq!(offset_of([2026, 12, 24, 17, 29, 59], [2026, 12, 24, 22, 30, 0]), -5 * 3600);
        // This PC's own is a whole number of quarters of an hour, and no
        // further from UTC than any place on Earth is.
        let here = local_offset();
        assert!(here % 900 == 0 && here.abs() <= 14 * 3600, "{}", here);
    }

    #[test]
    fn the_event_log_can_be_asked() {
        // Whatever it says, it has to say something: a query Windows does
        // not understand comes back as `None`, and would never be noticed.
        let ever = logged_crash_since(1);
        let ahead = logged_crash_since(now_unix() + 86_400);
        println!("unexpected shutdowns on record: ever {:?}, from tomorrow on {:?}", ever, ahead);
        if cfg!(windows) {
            assert!(ever.is_some());
            assert_eq!(ahead, Some(false));
        }
    }

    #[test]
    fn restart_without_warning() {
        let day = 86_400;
        let since = 10 * day;
        // Still running since before the download.
        assert!(!unclean_restart(since, since - 3600, Some(since - 2 * 3600)));
        // Shut down properly afterwards, then started again.
        assert!(!unclean_restart(since, since + 7200, Some(since + 3600)));
        // Started again with no shutdown since the download: power cut, crash.
        assert!(unclean_restart(since, since + 600, Some(since - day)));
        // The same when Windows has no shutdown time at all.
        assert!(unclean_restart(since, since + 600, None));
        // No record of when the download ran.
        assert!(!unclean_restart(0, since, None));
        // The computer this runs on has a boot time, and it lies in the past.
        let (boot, _) = boot_and_shutdown();
        assert!(boot > 0 && boot <= now_unix());
    }

    #[test]
    fn atomic_write_replaces() {
        let dir = std::env::temp_dir().join(format!("hoyomi-test-atomic-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("state.json");
        write_atomic(&path, b"one").unwrap();
        write_atomic(&path, b"two").unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), b"two");
        assert!(!dir.join("state.json.tmp").exists());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// What a virus scanner or a backup does for a moment: has the record
    /// open so that it cannot be replaced, or the file it is first written
    /// to so that it cannot be made anew.
    #[cfg(windows)]
    #[test]
    fn a_patient_write_waits_for_a_record_another_program_holds() {
        use std::os::windows::fs::OpenOptionsExt;
        use std::time::{Duration, Instant};
        let dir = std::env::temp_dir().join(format!("hoyomi-test-patient-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("state.json");
        std::fs::write(&path, b"old").unwrap();
        // `share`: 3 lets others read and write but not replace it, as a
        // reader has a file; 0 lets nobody else open it at all.
        let hold = |file: &Path, share: u32| std::fs::OpenOptions::new().read(true).share_mode(share).open(file).unwrap();
        let let_go_soon = |held: std::fs::File| {
            std::thread::spawn(move || {
                std::thread::sleep(Duration::from_millis(250));
                drop(held);
            })
        };

        // The ordinary write does not wait, and leaves the old record.
        let held = hold(&path, 3);
        let began = Instant::now();
        assert!(write_atomic(&path, b"new").is_err());
        assert!(began.elapsed() < Duration::from_secs(1), "{:?}", began.elapsed());
        assert_eq!(std::fs::read(&path).unwrap(), b"old");
        // The patient one gets there once the record is let go.
        let (letting_go, began) = (let_go_soon(held), Instant::now());
        write_atomic_patiently(&path, b"new").expect("replaced once it was let go");
        assert!(began.elapsed() >= Duration::from_millis(100), "it had to wait");
        letting_go.join().unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), b"new");

        // The same for the file it is first written to.
        let tmp = dir.join("state.json.tmp");
        std::fs::write(&tmp, b"left over").unwrap();
        let held = hold(&tmp, 0);
        assert!(write_atomic(&path, b"newer").is_err());
        let (letting_go, began) = (let_go_soon(held), Instant::now());
        write_atomic_patiently(&path, b"newer").expect("written once it was let go");
        assert!(began.elapsed() >= Duration::from_millis(100), "it had to wait");
        letting_go.join().unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), b"newer");
        assert!(!tmp.exists());
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
