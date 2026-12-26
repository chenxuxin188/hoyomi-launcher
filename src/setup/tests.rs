use super::*;

#[test]
fn an_install_from_the_command_line_on_a_data_folder_of_its_own_leaves_the_users_shortcuts_alone() {
    // (asked for, a data folder of its own, a scratch folder for the shortcuts)
    // The user's own install, from the command line: as asked.
    assert!(cli_shortcuts(true, false, false));
    assert!(!cli_shortcuts(false, false, false));
    // A test run that left `--no-shortcuts` out: none, where they would
    // be written over the user's own.
    assert!(!cli_shortcuts(true, true, false));
    // With a folder of their own to go to, as asked.
    assert!(cli_shortcuts(true, true, true));
    assert!(!cli_shortcuts(false, true, true));
    // That folder alone changes nothing about what was asked.
    assert!(cli_shortcuts(true, false, true) && !cli_shortcuts(false, false, true));
}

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

/// A folder of the test `name` with an exe that runs in it (Windows' own
/// `ping`, copied there), ended and removed however the test ends.
#[cfg(windows)]
struct Running(PathBuf, std::process::Child);

#[cfg(windows)]
impl Running {
    fn start(name: &str) -> Running {
        let dir = std::env::temp_dir().join(format!("hoyomi-{}-{}", name, std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let exe = dir.join(EXE_NAME);
        std::fs::copy(access::system_dir().join("ping.exe"), &exe).unwrap();
        let child = std::process::Command::new(&exe).args(["-n", "120", "127.0.0.1"]).stdout(std::process::Stdio::null()).spawn().unwrap();
        assert!(std::fs::remove_file(&exe).is_err(), "it is not running");
        Running(dir, child)
    }
}

#[cfg(windows)]
impl Drop for Running {
    fn drop(&mut self) {
        let _ = self.1.kill();
        let _ = self.1.wait();
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Somebody who looks all the time finds an exe at every moment, and so
/// does whoever starts the PC again after a power cut at that moment.
#[cfg(windows)]
#[test]
fn there_is_an_exe_at_every_moment_of_a_running_one_being_replaced() {
    use std::sync::atomic::{AtomicBool, Ordering};
    let mut running = Running::start("moment");
    let (target, source) = (running.0.join(EXE_NAME), running.0.join("downloaded.exe"));
    let size = |file: &Path| std::fs::metadata(file).map(|m| m.len()).ok();
    let (first, whole) = (size(&target).unwrap(), 3_000_000u64);
    std::fs::write(&source, vec![7u8; whole as usize]).unwrap();
    let done = AtomicBool::new(false);
    let (looks, wrong) = std::thread::scope(|s| {
        let looking = s.spawn(|| {
            let (mut looks, mut wrong) = (0u32, Vec::new());
            while !done.load(Ordering::Relaxed) {
                // The old one or the new one, and all of it.
                match size(&target) {
                    Some(n) if n == first || n == whole => {}
                    other => wrong.push(other),
                }
                looks += 1;
            }
            (looks, wrong)
        });
        // The first time it is the running one, which stays as `.old`.
        replace_exe(&target, &source).unwrap();
        assert!(running.1.try_wait().unwrap().is_none(), "it went on running");
        assert_eq!(size(&sibling(&target, ".old")), Some(first));
        std::thread::sleep(std::time::Duration::from_millis(50));
        done.store(true, Ordering::Relaxed);
        looking.join().unwrap()
    });
    assert!(looks > 100 && wrong.is_empty(), "{} looks, found {:?}", looks, wrong);
    assert_eq!(size(&target), Some(whole));
    assert!(source.is_file() && !sibling(&target, ".put").exists());
    // What still runs cannot be deleted; once it has ended it is.
    clean_beside(&target);
    assert!(sibling(&target, ".old").exists());
    running.1.kill().unwrap();
    running.1.wait().unwrap();
    clean_beside(&target);
    assert!(target.is_file() && !sibling(&target, ".old").exists());
}

/// Each state a replacing can be cut short in, and what comes after it.
#[test]
fn a_replacing_that_was_cut_short_leaves_an_exe_and_is_made_up_for() {
    let dir = std::env::temp_dir().join(format!("hoyomi-cut-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let target = dir.join(EXE_NAME);
    let [old, new, put] = [".old", ".new", ".put"].map(|suffix| sibling(&target, suffix));
    let read = |file: &Path| std::fs::read(file).ok();
    let left = || std::fs::read_dir(&dir).unwrap().count();

    // While the new one was being written: the old one is where it was, and
    // the start after that takes the rest away.
    std::fs::write(&target, b"one").unwrap();
    std::fs::write(&new, b"tw").unwrap();
    std::fs::write(&put, b"tw").unwrap();
    clean_beside(&target);
    assert!(read(&target).as_deref() == Some(b"one") && left() == 1);

    // The old one had been given its second name.
    std::fs::hard_link(&target, &old).unwrap();
    clean_beside(&target);
    assert!(read(&target).as_deref() == Some(b"one") && left() == 1);
    std::fs::hard_link(&target, &old).unwrap();
    std::fs::write(&new, b"two").unwrap();
    swap_in(&target, &new).unwrap();
    assert!(read(&target).as_deref() == Some(b"two") && left() == 1);

    // On a drive without second names, between the two steps: only the old
    // one is left, and it is not cleaned away but brought back.
    std::fs::rename(&target, &old).unwrap();
    clean_beside(&target);
    assert_eq!(read(&old).as_deref(), Some(&b"two"[..]));
    bring_back(&target);
    assert!(read(&target).as_deref() == Some(b"two") && left() == 1);
    // Brought back also by an update that then has nothing to put there.
    std::fs::rename(&target, &old).unwrap();
    assert!(swap_in(&target, &new).is_err());
    assert_eq!(read(&target).as_deref(), Some(&b"two"[..]));
    // An exe that is there is not replaced by the one before it.
    std::fs::write(&old, b"one").unwrap();
    bring_back(&target);
    assert_eq!(read(&target).as_deref(), Some(&b"two"[..]));

    // The two steps themselves, and with nothing to put there.
    std::fs::write(&new, b"three").unwrap();
    swap_in_two_steps(&target, &new, &old).unwrap();
    assert!(read(&target).as_deref() == Some(b"three") && read(&old).as_deref() == Some(b"two"));
    assert!(swap_in_two_steps(&target, &new, &old).is_err());
    assert_eq!(read(&target).as_deref(), Some(&b"three"[..]));
    std::fs::remove_dir_all(&dir).unwrap();
}

/// Where the one step is not to be had though the old exe has been given its
/// second name: Windows does not put a file in the place of a read-only one,
/// as an earlier version could install it. It is done in two steps then,
/// whether that exe is running or not.
#[cfg(windows)]
#[test]
fn an_exe_that_cannot_be_replaced_in_one_step_is_in_two() {
    let mut running = Running::start("two-steps");
    let (target, new) = (running.0.join(EXE_NAME), running.0.join("hoyomi.exe.new"));
    let read_only = || {
        let mut rights = std::fs::metadata(&target).unwrap().permissions();
        rights.set_readonly(true);
        std::fs::set_permissions(&target, rights).unwrap();
    };
    read_only();
    std::fs::write(&new, b"two").unwrap();
    swap_in(&target, &new).unwrap();
    assert_eq!(std::fs::read(&target).unwrap(), b"two");
    assert!(running.1.try_wait().unwrap().is_none(), "it went on running");
    running.1.kill().unwrap();
    running.1.wait().unwrap();
    read_only();
    std::fs::write(&new, b"three").unwrap();
    swap_in(&target, &new).unwrap();
    assert_eq!(std::fs::read(&target).unwrap(), b"three");
    assert_eq!(std::fs::read_dir(&running.0).unwrap().count(), 1);
}

#[test]
fn an_exe_that_is_read_only_is_installed_as_one_that_can_be_updated() {
    let dir = std::env::temp_dir().join(format!("hoyomi-read-only-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let (target, source) = (dir.join(EXE_NAME), dir.join("downloaded.exe"));
    std::fs::write(&source, b"one").unwrap();
    let set = |on: bool| {
        let mut rights = std::fs::metadata(&source).unwrap().permissions();
        rights.set_readonly(on);
        std::fs::set_permissions(&source, rights).unwrap();
    };
    set(true);
    for _ in 0..2 {
        replace_exe(&target, &source).unwrap();
        assert_eq!(std::fs::read(&target).unwrap(), b"one");
        assert!(!std::fs::metadata(&target).unwrap().permissions().readonly());
    }
    assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 2);
    set(false);
    std::fs::remove_dir_all(&dir).unwrap();
}

#[cfg(windows)]
#[test]
fn a_shortcut_is_made_without_another_program_and_one_that_cannot_be_is_told_of() {
    let dir = std::env::temp_dir().join(format!("hoyomi-links-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    // Stands for the launcher: any file that is there.
    let target = std::env::current_exe().unwrap();
    // The folder is made with the link, as the Start menu's may have to be.
    let made = dir.join("Desktop").join("hoyoMI Launcher.lnk");
    // Where the link would go there is something that cannot be written over.
    let blocked = dir.join("Start Menu").join("hoyoMI Launcher.lnk");
    std::fs::create_dir_all(&blocked).unwrap();

    let (links, missing) = make_shortcuts(&[(Link::Desktop, made.clone()), (Link::StartMenu, blocked)], &target);
    assert_eq!(links, std::slice::from_ref(&made));
    assert_eq!(missing.len(), 1);
    assert_eq!(missing[0].0, Link::StartMenu);
    assert!(missing[0].1.contains("could not create") && missing[0].1.contains("hoyoMI Launcher.lnk"), "{}", missing[0].1);
    // A link file of Windows' own kind, and it leads to the launcher.
    let bytes = std::fs::read(&made).unwrap();
    assert_eq!(bytes[..4], [0x4c, 0, 0, 0], "a .lnk begins with the size of its header");
    let name = target.file_name().unwrap().to_string_lossy().into_owned();
    let wide: Vec<u8> = name.encode_utf16().flat_map(u16::to_le_bytes).collect();
    let holds = |what: &[u8]| bytes.windows(what.len()).any(|w| w.eq_ignore_ascii_case(what));
    assert!(holds(name.as_bytes()) || holds(&wide), "the link does not name {}", name);
    // Made again over the one that is there: an install over an install.
    let (links, missing) = make_shortcuts(&[(Link::Desktop, made.clone())], &target);
    assert!(links == [made] && missing.is_empty());
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn an_install_without_its_shortcuts_says_which_and_where_the_launcher_is() {
    let dir = Path::new("D:\\Apps\\hoyoMI Launcher");
    let said = |lang, missing: &[Link]| without_shortcuts(lang, dir, missing);
    assert_eq!(said(Lang::En, &[Link::Desktop]), "Installed in D:\\Apps\\hoyoMI Launcher, but the desktop shortcut could not be created.");
    assert_eq!(said(Lang::En, &[Link::StartMenu]), "Installed in D:\\Apps\\hoyoMI Launcher, but it could not be added to the Start menu.");
    assert_eq!(said(Lang::En, &[Link::Desktop, Link::StartMenu]), "Installed in D:\\Apps\\hoyoMI Launcher, but its shortcuts could not be created.");
    assert!(said(Lang::Zh, &[Link::Desktop]).contains("桌面快捷方式") && said(Lang::Ja, &[Link::StartMenu]).contains("スタートメニュー") && said(Lang::Ko, &[Link::Desktop]).contains("바탕 화면"));
    // Each case has its own sentence, in each language, with the folder in it.
    for lang in Lang::ALL {
        let all = [said(lang, &[Link::Desktop]), said(lang, &[Link::StartMenu]), said(lang, &[Link::Desktop, Link::StartMenu])];
        assert!(all.iter().enumerate().all(|(i, text)| text.contains("D:\\Apps\\hoyoMI Launcher") && !all[..i].contains(text)), "{:?}", all);
    }
}

#[test]
fn shortcuts_go_where_a_test_says_and_only_those_asked_for() {
    let files = |desktop, start_menu| shortcut_files(Shortcuts { desktop, start_menu }, Some(Path::new("X:\\scratch")));
    assert_eq!(files(true, true), [(Link::Desktop, PathBuf::from("X:\\scratch\\Desktop\\hoyoMI Launcher.lnk")), (Link::StartMenu, PathBuf::from("X:\\scratch\\Start Menu\\hoyoMI Launcher.lnk"))]);
    assert_eq!(files(false, true), [(Link::StartMenu, PathBuf::from("X:\\scratch\\Start Menu\\hoyoMI Launcher.lnk"))]);
    assert_eq!(files(true, false).len(), 1);
    assert!(files(false, false).is_empty());
    // The user's own otherwise: both are in their profile.
    let own = shortcut_files(Shortcuts { desktop: true, start_menu: true }, None);
    assert!(own.iter().all(|(_, file)| file.is_absolute() && file.ends_with("hoyoMI Launcher.lnk")), "{:?}", own);
    assert!(own.iter().any(|(link, file)| *link == Link::StartMenu && file.ends_with("Start Menu\\Programs\\hoyoMI Launcher.lnk")), "{:?}", own);
}

#[test]
fn an_uninstall_takes_the_cache_and_nothing_else_of_the_data_folder() {
    let data = std::env::temp_dir().join(format!("hoyomi-cache-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&data);
    for file in ["cache\\img\\0a1b", "cache\\video\\wallpaper.webm", "cache\\api\\games.json", "cache\\titles.json", "settings.json", "logs\\launcher.log", "backups\\settings-1.json", "install.json"] {
        let file = data.join(file);
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(file, b"x").unwrap();
    }
    remove_cache_in(&data);
    assert!(!data.join("cache").exists());
    let mut left: Vec<String> = std::fs::read_dir(&data).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).collect();
    left.sort();
    assert_eq!(left, ["backups", "install.json", "logs", "settings.json"]);
    assert!(data.join("logs\\launcher.log").is_file() && data.join("backups\\settings-1.json").is_file());
    // Nothing there: nothing to do, and no waiting for it.
    let begun = std::time::Instant::now();
    remove_cache_in(&data);
    remove_cache_in(&data.join("no such folder"));
    assert!(begun.elapsed() < std::time::Duration::from_millis(500));
    let _ = std::fs::remove_dir_all(&data);
}

#[test]
fn a_run_on_its_own_data_folder_keeps_no_entry_unless_given_a_name_for_one() {
    // The user's install.
    assert_eq!(entry_name_for(false, None).as_deref(), Some(APP_NAME));
    // A test run.
    assert_eq!(entry_name_for(true, None), None);
    assert_eq!(entry_name_for(true, Some(" hoyoMI Launcher test ")).as_deref(), Some("hoyoMI Launcher test"));
    assert_eq!(entry_name_for(false, Some("x")).as_deref(), Some("x"));
    // Never the real entry by that way, nor a key somewhere else.
    assert_eq!(entry_name_for(true, Some("HOYOMI launcher")), None);
    assert_eq!(entry_name_for(false, Some("")), None);
    assert_eq!(entry_name_for(true, Some("..\\Run")), None);
    assert_eq!(entry_name_for(true, Some("a/b")), None);
}

#[cfg(windows)]
#[test]
fn the_entry_in_the_list_of_installed_apps_is_written_kept_and_removed() {
    use crate::reg;
    let name = format!("hoyoMI Launcher test-{}", std::process::id());
    let key = format!("{}\\{}", APPS_KEY, name);
    // Not left behind by a test that fails half way either.
    struct Remove(String);
    impl Drop for Remove {
        fn drop(&mut self) {
            let _ = reg::delete(&self.0);
        }
    }
    let _remove = Remove(key.clone());
    let dir = std::env::temp_dir().join(format!("hoyomi-entry-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join(EXE_NAME), vec![0u8; 5000]).unwrap();

    write_entry(&name, &dir).unwrap();
    let exe = dir.join(EXE_NAME).to_string_lossy().into_owned();
    let read = |value: &str| reg::Key::open(&key, false).and_then(|k| k.get_string(value));
    assert_eq!(read("DisplayName").as_deref(), Some(name.as_str()));
    assert_eq!(read("DisplayVersion").as_deref(), Some(version::CURRENT));
    assert_eq!(read("DisplayIcon"), Some(exe.clone()));
    assert_eq!(read("InstallLocation"), Some(dir.to_string_lossy().into_owned()));
    assert_eq!(read("UninstallString"), Some(format!("\"{}\" self-uninstall --ask", exe)));
    let number = |value: &str| reg::Key::open(&key, false).and_then(|k| k.get_dword(value));
    assert_eq!((number("EstimatedSize"), number("NoModify"), number("NoRepair")), (Some(4), Some(1), Some(1)));

    // Right as it is: not written again.
    let k = reg::Key::open(&key, true).unwrap();
    k.set_string("DisplayIcon", "kept").unwrap();
    write_entry(&name, &dir).unwrap();
    assert_eq!(read("DisplayIcon").as_deref(), Some("kept"));
    // Of another version: brought up to date.
    k.set_string("DisplayVersion", "0.0.1").unwrap();
    drop(k);
    write_entry(&name, &dir).unwrap();
    assert_eq!(read("DisplayVersion").as_deref(), Some(version::CURRENT));
    assert_eq!(read("DisplayIcon"), Some(exe));

    reg::delete(&key).unwrap();
    assert!(reg::Key::open(&key, false).is_none());
    // Gone already: nothing to do.
    reg::delete(&key).unwrap();
    let _ = std::fs::remove_dir_all(&dir);
}

#[cfg(windows)]
#[test]
fn an_entry_is_of_a_folder_by_its_install_location() {
    let dir = std::env::temp_dir().join(format!("hoyomi-names-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let written = dir.to_string_lossy().into_owned();
    assert!(names_folder(&written, &dir));
    // However it is spelt.
    assert!(names_folder(&format!("{}\\", written.to_uppercase()), &dir));
    assert!(names_folder(&written.replace('\\', "/"), &dir));
    assert!(!names_folder(&format!("{} 2", written), &dir));
    assert!(!names_folder("", &dir));
    // And when the folder is gone already.
    std::fs::remove_dir_all(&dir).unwrap();
    assert!(names_folder(&written.to_uppercase(), &dir));
    assert!(!names_folder(&written, dir.parent().unwrap()));
}

#[cfg(windows)]
#[test]
fn an_uninstall_takes_the_entry_that_names_its_folder_and_no_other() {
    use crate::reg;
    // Stands for the entry of the user's install: never that one itself.
    let own = format!("hoyoMI Launcher test-own-{}", std::process::id());
    let key = format!("{}\\{}", APPS_KEY, own);
    struct Remove(String);
    impl Drop for Remove {
        fn drop(&mut self) {
            let _ = reg::delete(&self.0);
        }
    }
    let _remove = Remove(key.clone());
    let dir = std::env::temp_dir().join(format!("hoyomi-owner-{}", std::process::id()));
    let elsewhere = dir.join("another install");
    std::fs::create_dir_all(&elsewhere).unwrap();
    let names = |dir: &Path, kept: Option<&str>| entries_of(dir, kept.map(String::from), &own);

    // No such entry: only what the run keeps, if it keeps one.
    assert_eq!(names(&dir, None), Vec::<String>::new());
    assert_eq!(names(&dir, Some("a test entry")), ["a test entry"]);

    // The entry is of this folder: it goes too, though the run keeps
    // none (`HOYOMI_DATA_DIR` was set after the launcher was installed).
    write_entry(&own, &dir).unwrap();
    assert_eq!(names(&dir, None), [own.as_str()]);
    assert_eq!(names(&dir, Some("a test entry")), ["a test entry", own.as_str()]);
    // Once, where it is the one the run keeps anyway.
    assert_eq!(names(&dir, Some(&own)), [own.as_str()]);

    // The entry is of a launcher installed elsewhere: a test install
    // that is removed leaves it alone.
    assert_eq!(names(&elsewhere, None), Vec::<String>::new());
    assert_eq!(names(&elsewhere, Some("a test entry")), ["a test entry"]);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn an_uninstall_that_did_not_happen_is_explained_in_the_users_language() {
    let said = |lang, why: NotRemoved| why_not_removed(lang, &anyhow::Error::new(why));
    // The error itself reads in English, for the console.
    assert_eq!(NotRemoved::Declined.to_string(), "removing the launcher needs administrator permission and the prompt was declined");
    assert_eq!(NotRemoved::Failed(3).to_string(), "removing the launcher failed (exit code 3)");
    // The window does not.
    assert!(said(Lang::Zh, NotRemoved::Declined).contains("权限请求被拒绝"));
    assert!(said(Lang::En, NotRemoved::Declined).ends_with("Nothing was removed."));
    assert!(said(Lang::Ja, NotRemoved::Declined).contains("管理者権限"));
    assert!(said(Lang::Ko, NotRemoved::Declined).contains("관리자 권한"));
    assert_eq!(said(Lang::En, NotRemoved::Failed(3)), "Uninstalling the launcher failed (exit code 3).");
    assert!(said(Lang::Ja, NotRemoved::Failed(3)).contains("終了コード 3"));
    assert!(said(Lang::Ko, NotRemoved::StillRunning).contains("실행 중"));
    assert!(said(Lang::Zh, NotRemoved::NotInstalled).contains("不是已安装的启动器"));
    // Each reason has its own sentence, in each language.
    for lang in Lang::ALL {
        let all = [NotRemoved::NotInstalled, NotRemoved::StillRunning, NotRemoved::Declined, NotRemoved::Failed(1)].map(|why| said(lang, why));
        assert!(all.iter().enumerate().all(|(i, text)| !text.is_empty() && !all[..i].contains(text)), "{:?}", all);
    }
    // Any other failure keeps its own words after a few of the user's.
    let other = why_not_removed(Lang::Ja, &anyhow::anyhow!("cannot schedule removal of the launcher"));
    assert!(other.starts_with("ランチャーをアンインストールできませんでした：") && other.ends_with("cannot schedule removal of the launcher"), "{}", other);
}

#[test]
fn a_folder_that_was_not_closed_is_explained_in_the_users_language() {
    // As `protect` and `install_to` make the error for a prompt answered with No.
    let declined = failure::marked(Cause::Declined, "this needs administrator permission and the prompt was declined");
    assert_eq!(declined.to_string(), "this needs administrator permission and the prompt was declined");
    assert!(why_not_protected(Lang::En, &declined).ends_with("Nothing was changed."));
    assert!(why_not_protected(Lang::Ja, &declined).contains("管理者権限"));
    assert!(why_not_protected(Lang::Ko, &declined).contains("관리자 권한"));
    assert!(!why_not_protected(Lang::Ja, &declined).contains("declined"));
    assert_eq!(failure::classify(&access::declined(Path::new("C:\\Program Files\\x"))), Some(Cause::Declined));
    // Any other failure keeps its own words after a few of the user's.
    let other = why_not_protected(Lang::Ko, &anyhow::anyhow!("changing the rights on the launcher's folder failed (exit code 5)"));
    assert!(other.starts_with("런처 폴더의 권한을 변경하지 못했습니다:") && other.ends_with("(exit code 5)"), "{}", other);
}
