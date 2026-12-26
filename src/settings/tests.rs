use super::*;

const KEYS: [&str; 4] = ["hk4e", "hkrpg", "nap", "bh3"];
/// The servers of the games, as (id, key): two sides, a third server
/// for one game, and several on one side for another.
const IDS: [(&str, &str); 11] = [
    ("c1", "hk4e"), ("g1", "hk4e"), ("b1", "hk4e"),
    ("c2", "hkrpg"), ("g2", "hkrpg"),
    ("c3", "nap"), ("g3", "nap"),
    ("c4", "bh3"), ("g4", "bh3"), ("g5", "bh3"), ("g6", "bh3"),
];

fn hidden(s: &Settings) -> Vec<&str> {
    s.hidden_games.iter().map(String::as_str).collect()
}

/// The keys on the rail.
fn rail(s: &Settings) -> Vec<&'static str> {
    KEYS.into_iter().filter(|k| !s.is_hidden(k)).collect()
}

/// The key of the game shown.
fn shown(s: &Settings) -> Option<&'static str> {
    let on = rail(s);
    s.pick_game(on.iter().copied()).map(|i| on[i])
}

#[test]
fn games_on_the_rail() {
    let mut s = Settings::default();
    s.select_game("hkrpg");
    s.set_game_shown(KEYS.into_iter(), "hk4e", false);
    assert_eq!(hidden(&s), ["hk4e"]);
    assert_eq!(shown(&s), Some("hkrpg"));
    // Hiding the game being shown lets go of it.
    s.set_game_shown(KEYS.into_iter(), "hkrpg", false);
    assert_eq!(hidden(&s), ["hk4e", "hkrpg"]);
    assert_eq!(s.selected_game, None);
    assert_eq!(shown(&s), Some("nap"));
    // The last one stays.
    s.set_game_shown(KEYS.into_iter(), "nap", false);
    s.set_game_shown(KEYS.into_iter(), "bh3", false);
    assert_eq!(rail(&s), ["bh3"]);
    s.set_game_shown(KEYS.into_iter(), "hk4e", true);
    assert_eq!(rail(&s), ["hk4e", "bh3"]);
    // Nothing chosen: Genshin Impact where it is on the rail.
    assert_eq!(shown(&s), Some("hk4e"));
    assert_eq!(s.pick_game(std::iter::empty()), None);
}

#[test]
fn what_an_older_version_kept_by_id_is_kept_by_game() {
    // As 0.1.0-beta.6 and before wrote it: games hidden by the id they
    // have on the side it was done on, and a game shown on each side.
    let old = r#"{"region":"China","hidden_games":["c1","c3","g4"],"selected":{"cn":"c2","global":"g1"}}"#;
    let mut s: Settings = serde_json::from_str(old).unwrap();
    assert!(s.adopt_ids(IDS.into_iter()));
    assert_eq!(hidden(&s), ["bh3", "hk4e", "nap"], "hidden on either side is hidden");
    assert_eq!(s.selected_game.as_deref(), Some("hkrpg"), "the one shown on the side last used");
    assert_eq!(shown(&s), Some("hkrpg"));
    assert!(!s.adopt_ids(IDS.into_iter()), "once");
    // Nothing to do for settings that never had any of it.
    assert!(!Settings::default().adopt_ids(IDS.into_iter()));
    // A game whose servers are not all known yet is adopted when they are.
    let mut s: Settings = serde_json::from_str(old).unwrap();
    assert!(s.adopt_ids(IDS.into_iter().filter(|(id, _)| id.starts_with('g'))));
    assert_eq!((hidden(&s), s.selected_game.as_deref()), (vec!["bh3", "c1", "c3"], None));
    assert!(s.adopt_ids(IDS.into_iter()));
    assert_eq!((hidden(&s), s.selected_game.as_deref()), (vec!["bh3", "hk4e", "nap"], Some("hkrpg")));
}

#[test]
fn a_notification_opens_the_game_it_is_about_on_the_server_it_is_about() {
    let server = |id, region, installed| Server { id, region, official: true, installed, started: false, unreachable: false };
    let servers = [server("c2", Region::China, true), server("g2", Region::Global, true)];
    let mut s = Settings { region: Region::China, ..Settings::default() };
    s.select_game("hk4e");
    s.set_game_shown(KEYS.into_iter(), "hkrpg", false);
    assert_eq!(s.pick_server("hkrpg", &servers), Some(0), "the one on the side chosen last");
    // The notice was about the game on the other server, and the game is off the rail.
    s.show_server("hkrpg", "g2");
    assert_eq!(s.pick_game(KEYS.into_iter().filter(|k| !s.is_hidden(k))), Some(1), "the game is shown, and back on the rail");
    assert_eq!(s.pick_server("hkrpg", &servers), Some(1));
    // The other games stay on the side they were on.
    assert_eq!(s.region, Region::China);
    assert_eq!(s.pick_server("hk4e", &[server("g1", Region::Global, false), server("c1", Region::China, false)]), Some(1));
}

#[test]
fn a_list_hiding_every_game_hides_none() {
    // "x" is no game that is known and is left alone.
    let hidden_games = ["hk4e", "hkrpg", "nap", "bh3", "x"].into_iter().map(String::from).collect();
    let mut s = Settings { hidden_games, ..Settings::default() };
    s.set_game_shown(KEYS.into_iter(), "hkrpg", false);
    assert_eq!(hidden(&s), ["hkrpg", "x"]);
}

#[test]
fn a_game_taken_off_the_rail_stays_on_it_while_something_goes_on_with_it() {
    // (hidden, busy, every game hidden)
    assert!(on_rail(false, false, false));
    assert!(!on_rail(true, false, false), "off the rail, and nothing to look at");
    assert!(on_rail(true, true, false), "its task, or the game being played, keeps it within reach");
    assert!(on_rail(false, true, false));
    // A list hiding every game hides none, busy or not.
    assert!(on_rail(true, false, true) && on_rail(true, true, true));
}

#[test]
fn a_game_off_the_rail_that_is_looked_at_does_not_leave_it_when_its_task_ends() {
    // The rail, with something going on with the game `busy`.
    fn on(s: &Settings, busy: &str) -> Vec<&'static str> {
        KEYS.into_iter().filter(|k| on_rail(s.is_hidden(k), *k == busy, false)).collect()
    }
    // Star Rail was taken off the rail, and is on it for its install.
    let mut s = Settings::default();
    s.select_game("hk4e");
    s.set_game_shown(KEYS.into_iter(), "hkrpg", false);
    assert_eq!(on(&s, "hkrpg"), KEYS);
    // Another game is on show: nothing changes, and when the install
    // ends the game leaves the rail by itself.
    assert!(!s.keep_shown(KEYS.into_iter(), "hk4e"));
    assert_eq!(hidden(&s), ["hkrpg"]);
    assert_eq!(on(&s, ""), ["hk4e", "nap", "bh3"]);
    // Its tile is clicked and its page watched. The install ends: the
    // game is still on the rail, and still the one shown.
    s.select_game("hkrpg");
    assert!(s.keep_shown(KEYS.into_iter(), "hkrpg"));
    let rail = on(&s, "");
    assert_eq!(rail, KEYS);
    assert_eq!(s.pick_game(rail.iter().copied()).map(|i| rail[i]), Some("hkrpg"));
    assert!(!s.keep_shown(KEYS.into_iter(), "hkrpg"), "once");
    // Shown without a click, as the game nothing else was chosen over.
    let mut s = Settings::default();
    s.select_game("hk4e");
    s.set_game_shown(KEYS.into_iter(), "hk4e", false);
    let rail = on(&s, "hk4e");
    assert_eq!(s.pick_game(rail.iter().copied()).map(|i| rail[i]), Some("hk4e"));
    assert!(s.keep_shown(KEYS.into_iter(), "hk4e"));
    assert!(on(&s, "").contains(&"hk4e"));
    // A list hiding every game hides none: showing one of them must
    // not take the others off the rail.
    let hidden_games = KEYS.into_iter().map(String::from).collect();
    let mut s = Settings { hidden_games, ..Settings::default() };
    assert!(!s.keep_shown(KEYS.into_iter(), "hkrpg"));
    assert_eq!(hidden(&s).len(), KEYS.len());
}

#[test]
fn the_server_of_a_game() {
    let server = |id, region, official, installed| Server { id, region, official, installed, started: false, unreachable: false };
    let (cn, global) = (Region::China, Region::Global);
    let genshin = |installed: &[&str]| {
        [("c1", cn, true), ("b1", cn, false), ("g1", global, true)]
            .map(|(id, region, official)| server(id, region, official, installed.contains(&id)))
    };
    fn pick<'a>(s: &Settings, servers: &[Server<'a>]) -> Option<&'a str> {
        s.pick_server("hk4e", servers).map(|i| servers[i].id)
    }
    let mut s = Settings::default();
    // Nothing chosen, nothing installed: the side the settings start on.
    assert_eq!(pick(&s, &genshin(&[])), Some("g1"));
    s.region = cn;
    assert_eq!(pick(&s, &genshin(&[])), Some("c1"), "the official one, not Bilibili's");
    // One that is installed rather than one that is not.
    assert_eq!(pick(&s, &genshin(&["g1"])), Some("g1"));
    assert_eq!(pick(&s, &genshin(&["b1"])), Some("b1"));
    assert_eq!(pick(&s, &genshin(&["b1", "g1", "c1"])), Some("c1"));
    // The one chosen, whatever is installed; choosing sets the side
    // for games nothing was chosen for.
    s.select_server("hkrpg", "g2", global);
    assert_eq!(s.region, global);
    assert_eq!(pick(&s, &genshin(&[])), Some("g1"));
    s.select_server("hk4e", "b1", cn);
    assert_eq!(pick(&s, &genshin(&["g1"])), Some("b1"));
    assert_eq!(s.servers.get("hkrpg").map(String::as_str), Some("g2"), "each game its own");
    // Gone from the list (the service was not reached): another meanwhile.
    let left = genshin(&[]);
    assert_eq!(pick(&s, &left[2..]), Some("g1"));
    assert_eq!(s.pick_server("hk4e", &[]), None);
    // An install that was only begun does not stand in front of the
    // game that is there: not even on the side used last.
    let mut s = Settings::default();
    let mut rail = [server("c2", cn, true, true), server("g2", global, true, false)];
    rail[1].started = true;
    assert_eq!((s.region, s.pick_server("hkrpg", &rail)), (global, Some(0)));
    // It does where the game is nowhere else, on that side first.
    rail[0] = Server { installed: false, started: true, ..rail[0] };
    assert_eq!(s.pick_server("hkrpg", &rail), Some(1));
    rail[1].started = false;
    assert_eq!(s.pick_server("hkrpg", &rail), Some(0));
    // And where it was chosen.
    rail[0].installed = true;
    s.select_server("hkrpg", "g2", global);
    assert_eq!(s.pick_server("hkrpg", &rail), Some(1));
    // A folder that cannot be reached is neither: any server the game
    // is known to be on, in whole or in part, comes before it.
    let mut s = Settings::default();
    let mut rail = [server("c2", cn, true, false), server("g2", global, true, false)];
    rail[0].unreachable = true;
    assert_eq!((s.region, s.pick_server("hkrpg", &rail)), (global, Some(0)), "rather than where nothing is");
    rail[1].started = true;
    assert_eq!(s.pick_server("hkrpg", &rail), Some(1));
    rail[1] = Server { started: false, installed: true, ..rail[1] };
    assert_eq!(s.pick_server("hkrpg", &rail), Some(1));
    // Not even on the side used last.
    s.region = cn;
    assert_eq!(s.pick_server("hkrpg", &rail), Some(1));
    // Of two that cannot be reached, the one on that side.
    rail[1] = Server { installed: false, unreachable: true, ..rail[1] };
    assert_eq!(s.pick_server("hkrpg", &rail), Some(0));
    s.region = global;
    assert_eq!(s.pick_server("hkrpg", &rail), Some(1));
    // Several on one side: the first, until one is chosen.
    let honkai = [server("c4", cn, true, false), server("g4", global, true, false), server("g5", global, true, false)];
    s.region = global;
    assert_eq!(s.pick_server("bh3", &honkai), Some(1));
    s.select_server("bh3", "g5", global);
    assert_eq!(s.pick_server("bh3", &honkai), Some(2));
}

#[test]
fn language_of_the_system() {
    // zh-CN, zh-SG, and Simplified with no country named
    for id in [0x0804, 0x1004, 0x0004] {
        assert_eq!(Lang::from_langid(id), Lang::Zh);
    }
    // zh-TW, zh-HK, zh-MO, and Traditional with no country named
    for id in [0x0404, 0x0c04, 0x1404, 0x7c04] {
        assert_eq!(Lang::from_langid(id), Lang::ZhTw);
    }
    assert_eq!(Lang::from_langid(0x0411), Lang::Ja);
    assert_eq!(Lang::from_langid(0x0412), Lang::Ko);
    // Whichever country's: fr-FR and fr-CA, de-DE and de-AT, es-ES
    // (both sort orders) and es-MX, pt-BR and pt-PT, ...
    for (ids, lang) in [
        (&[0x040c, 0x0c0c][..], Lang::Fr),
        (&[0x0407, 0x0c07], Lang::De),
        (&[0x040a, 0x0c0a, 0x080a], Lang::Es),
        (&[0x0416, 0x0816], Lang::Pt),
        (&[0x0419], Lang::Ru),
        (&[0x041e], Lang::Th),
        (&[0x042a], Lang::Vi),
        (&[0x0421], Lang::Id),
        (&[0x041f], Lang::Tr),
        (&[0x0410, 0x0810], Lang::It),
    ] {
        for id in ids {
            assert_eq!(Lang::from_langid(*id), lang, "{:#06x}", id);
        }
    }
    // en-US, en-GB, en-AU, and languages the launcher does not have: pl-PL, nl-NL, ar-SA, uk-UA
    for id in [0x0409, 0x0809, 0x0c09, 0x0415, 0x0413, 0x0401, 0x0422] {
        assert_eq!(Lang::from_langid(id), Lang::En);
    }
    // Each language has a code and a name of its own, and its place
    // among the games' languages.
    for (i, lang) in Lang::ALL.into_iter().enumerate() {
        assert!(Lang::ALL[..i].iter().all(|l| l.code() != lang.code() && l.name() != lang.name()), "{:?}", lang);
        assert!(crate::gamecfg::language_name(lang.code(), Lang::En) != "?", "{:?}", lang);
        // What it is spoken in is one of the four voice-overs.
        assert!(["zh-cn", "en-us", "ja-jp", "ko-kr"].contains(&lang.voice_code(Region::Global)), "{:?}", lang);
        assert_eq!(lang.voice_code(Region::China), "zh-cn");
    }
    assert_eq!(Lang::ZhTw.voice_code(Region::Global), "zh-cn");
    assert_eq!(Lang::Ja.voice_code(Region::Global), "ja-jp");
    assert_eq!(Lang::Fr.voice_code(Region::Global), "en-us");
    // A new settings file starts in the system language.
    assert_eq!(Settings::default().language, Lang::system());
}

#[test]
fn the_side_games_are_first_shown_on() {
    // Windows in Simplified Chinese: zh-CN, zh-SG, zh-Hans.
    for id in [0x0804, 0x1004, 0x0004] {
        assert_eq!(first_region(id), Region::China, "{:#06x}", id);
    }
    // Traditional Chinese (zh-TW, zh-HK, zh-MO, zh-Hant), and every
    // other language: en-US, en-GB, ja-JP, ko-KR, de-DE, fr-FR, ru-RU,
    // vi-VN, and no language at all.
    for id in [0x0404, 0x0c04, 0x1404, 0x7c04, 0x0409, 0x0809, 0x0411, 0x0412, 0x0407, 0x040c, 0x0419, 0x042a, 0] {
        assert_eq!(first_region(id), Region::Global, "{:#06x}", id);
    }
    // The interface language is another matter: Traditional Chinese there.
    assert_eq!((Lang::from_langid(0x0404), first_region(0x0404)), (Lang::ZhTw, Region::Global));
    // Settings that exist keep the side they have, and one that names
    // none has the one it always had.
    let (s, whole) = Settings::parse(br#"{"language":"Zh"}"#);
    assert!(whole && s.region == Region::Global);
    let (s, _) = Settings::parse(br#"{"language":"En","region":"China"}"#);
    assert_eq!(s.region, Region::China);
    assert_eq!(Settings::default().region, Region::Global);
}

/// A folder for a settings file, gone again afterwards.
#[cfg(windows)]
struct Scratch(PathBuf);

#[cfg(windows)]
impl Scratch {
    fn new(name: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("hoyomi-test-settings-{}-{}", name, std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        Scratch(dir)
    }

    fn file(&self) -> PathBuf {
        self.0.join("settings.json")
    }

    /// Open the settings file as a program does that lets nobody else read it meanwhile.
    fn hold(&self) -> std::fs::File {
        use std::os::windows::fs::OpenOptionsExt;
        std::fs::OpenOptions::new().read(true).share_mode(0).open(self.file()).unwrap()
    }
}

#[cfg(windows)]
impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// As a user on the global side left them, on a Windows in Simplified Chinese.
#[cfg(windows)]
const CHOSEN: &str = r#"{"language":"Zh","region":"Global","max_conns":32,"games":{"g1":{"install_path":"D:\\Games\\Genshin Impact\\Global"}}}"#;
#[cfg(windows)]
const ZH_CN: u16 = 0x0804;

#[cfg(windows)]
#[test]
fn only_a_file_that_is_not_there_makes_a_first_start() {
    let scratch = Scratch::new("first");
    let nothing = || None;
    // No file, and none from the launcher's former name: the side follows the language of Windows.
    let (s, unread) = Settings::load_from(&scratch.file(), nothing, ZH_CN);
    assert_eq!((s.region, unread), (Region::China, false));
    let (s, _) = Settings::load_from(&scratch.file(), nothing, 0x0409);
    assert_eq!(s.region, Region::Global);
    // Nor a folder: a data folder that was never made.
    let (s, unread) = Settings::load_from(&scratch.0.join("no such folder").join("settings.json"), nothing, ZH_CN);
    assert_eq!((s.region, unread), (Region::China, false));
    // The former name's file is read where there is no other...
    let (s, unread) = Settings::load_from(&scratch.file(), || Some(CHOSEN.as_bytes().to_vec()), ZH_CN);
    assert_eq!((s.region, s.max_conns, unread), (Region::Global, 32, false));
    // ... and not where there is one.
    std::fs::write(scratch.file(), r#"{"region":"China","max_conns":8}"#).unwrap();
    let (s, unread) = Settings::load_from(&scratch.file(), || panic!("not asked for"), 0x0409);
    assert_eq!((s.region, s.max_conns, unread), (Region::China, 8, false));
}

#[cfg(windows)]
#[test]
fn settings_held_for_a_moment_as_the_launcher_starts_are_waited_for() {
    let scratch = Scratch::new("held");
    std::fs::write(scratch.file(), CHOSEN).unwrap();
    let held = scratch.hold();
    assert_eq!(std::fs::read(scratch.file()).unwrap_err().raw_os_error(), Some(32), "held as a scanner holds it");
    let letting_go = std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_millis(250));
        drop(held);
    });
    let (s, unread) = Settings::load_from(&scratch.file(), || panic!("not a first start"), ZH_CN);
    letting_go.join().unwrap();
    // Everything as it was chosen: not a first start on the mainland side.
    assert!(!unread);
    assert_eq!((s.region, s.language, s.max_conns), (Region::Global, Lang::Zh, 32));
    assert_eq!(s.games["g1"].install_path.as_deref(), Some(Path::new("D:\\Games\\Genshin Impact\\Global")));
}

#[cfg(windows)]
#[test]
fn settings_that_cannot_be_read_are_not_written_over() {
    let scratch = Scratch::new("unread");
    let kept = scratch.file().with_extension("json.unread");
    std::fs::write(scratch.file(), CHOSEN).unwrap();
    let held = scratch.hold();
    // Held for longer than is waited: the defaults, which are no first
    // start either (the side is not guessed from the language).
    let (mut s, unread) = Settings::load_from(&scratch.file(), || panic!("not a first start"), ZH_CN);
    assert!(unread);
    assert_eq!((s.region, s.max_conns), (Region::Global, Settings::default().max_conns));
    assert!(s.games.is_empty());
    // What is saved meanwhile does not land on the file, nor beside it.
    let (unread, unsaved) = (AtomicBool::new(unread), AtomicBool::new(false));
    s.max_conns = 16;
    s.save_to(&scratch.file(), &unread, &unsaved, false);
    assert!(unread.load(Ordering::Relaxed) && !kept.exists());
    assert!(unsaved.load(Ordering::Relaxed), "and it is known that it did not");
    // Let go of: the next save keeps the file first, then writes.
    drop(held);
    assert_eq!(std::fs::read_to_string(scratch.file()).unwrap(), CHOSEN);
    s.save_to(&scratch.file(), &unread, &unsaved, false);
    assert!(!unread.load(Ordering::Relaxed) && !unsaved.load(Ordering::Relaxed));
    assert_eq!(std::fs::read_to_string(&kept).unwrap(), CHOSEN);
    let (saved, whole) = Settings::parse(&std::fs::read(scratch.file()).unwrap());
    assert!(whole && saved.max_conns == 16);
    // Once: later saves leave the kept file alone.
    s.max_conns = 24;
    s.save_to(&scratch.file(), &unread, &unsaved, false);
    assert_eq!(std::fs::read_to_string(&kept).unwrap(), CHOSEN);
    let (saved, _) = Settings::parse(&std::fs::read(scratch.file()).unwrap());
    assert_eq!(saved.max_conns, 24);
    // A file whose holder lets it be renamed though not read is moved aside.
    let other = Scratch::new("moved");
    std::fs::write(other.file(), CHOSEN).unwrap();
    let held = {
        use std::os::windows::fs::OpenOptionsExt;
        const FILE_SHARE_DELETE: u32 = 4;
        std::fs::OpenOptions::new().read(true).share_mode(FILE_SHARE_DELETE).open(other.file()).unwrap()
    };
    assert!(std::fs::read(other.file()).is_err());
    assert!(Settings::set_aside(&other.file()));
    drop(held);
    assert!(!other.file().exists());
    assert_eq!(std::fs::read_to_string(other.file().with_extension("json.unread")).unwrap(), CHOSEN);
    // One that is gone by the time needs no keeping.
    assert!(Settings::set_aside(&other.file()));
}

#[cfg(windows)]
#[test]
fn a_save_that_did_not_get_to_the_file_is_known_not_to_have() {
    let scratch = Scratch::new("unsaved");
    std::fs::write(scratch.file(), CHOSEN).unwrap();
    let (mut s, _) = Settings::load_from(&scratch.file(), || panic!("not a first start"), ZH_CN);
    let (unread, unsaved) = (AtomicBool::new(false), AtomicBool::new(false));
    // A scanner has the file at the moment a new game folder is put on record.
    let held = scratch.hold();
    s.game("g2").install_path = Some(PathBuf::from("E:\\Games\\Honkai Star Rail\\Global"));
    s.save_to(&scratch.file(), &unread, &unsaved, false);
    assert!(unsaved.load(Ordering::Relaxed));
    drop(held);
    assert_eq!(std::fs::read_to_string(scratch.file()).unwrap(), CHOSEN, "the file is as it was");
    // Nothing changes any more, and the launcher is closed while the
    // file is held once again: the save made then waits for it to be
    // let go of, and writes it all.
    let held = scratch.hold();
    let letting_go = std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_millis(250));
        drop(held);
    });
    s.save_to(&scratch.file(), &unread, &unsaved, true);
    letting_go.join().unwrap();
    assert!(!unsaved.load(Ordering::Relaxed));
    let (saved, whole) = Settings::parse(&std::fs::read(scratch.file()).unwrap());
    assert!(whole);
    assert_eq!(saved.games["g2"].install_path.as_deref(), Some(Path::new("E:\\Games\\Honkai Star Rail\\Global")));
    assert_eq!(saved.games["g1"].install_path.as_deref(), Some(Path::new("D:\\Games\\Genshin Impact\\Global")));
    // And a save that goes through leaves nothing to be made up for.
    s.save_to(&scratch.file(), &unread, &unsaved, false);
    assert!(!unsaved.load(Ordering::Relaxed));
}

#[test]
fn a_folder_in_doubt_is_kept_until_it_has_been_seen_to() {
    let mut s = Settings::default();
    let dir = Path::new("E:\\Games\\Star Rail\\China");
    assert!(!s.in_doubt(dir));
    // Settings that have none say nothing of it: the file of everyone
    // who never had a drive go is as it was.
    assert!(!serde_json::to_string(&s).unwrap().contains("folders_in_doubt"));
    assert!(s.set_doubt(dir, true));
    assert!(!s.set_doubt(dir, true), "once is enough");
    assert_eq!(s.folders_in_doubt.len(), 1);
    // The same folder, however it is written.
    assert!(s.in_doubt(Path::new("e:/games/star rail/china/")));
    assert!(!s.in_doubt(Path::new("E:\\Games\\Star Rail")) && !s.in_doubt(Path::new("D:\\Games\\Star Rail\\China")));
    // It outlives the launcher.
    let (again, whole) = Settings::parse(&serde_json::to_vec(&s).unwrap());
    assert!(whole && again.in_doubt(dir));
    // Another folder's doubt is its own.
    let other = Path::new("F:\\Zenless");
    assert!(s.set_doubt(other, true) && s.set_doubt(Path::new("e:\\GAMES\\star rail\\china"), false));
    assert!(!s.in_doubt(dir) && s.in_doubt(other));
    assert!(!s.set_doubt(dir, false), "nothing to take out");
}

#[test]
fn a_doubt_goes_with_the_game_to_where_it_is_located_again_or_moved() {
    let (rail, zenless) = ("64kMb5iAWu", "x6znKlJ0xK");
    let (usb, back, internal) = (Path::new("E:\\Games\\Star Rail\\China"), Path::new("F:\\Games\\Star Rail\\China"), Path::new("C:\\Games\\Star Rail\\China"));
    let mut s = Settings::default();
    assert!(!s.doubts(rail, usb));
    // Nothing to take out makes no entry for a game there is none for.
    assert!(!s.set_doubt_of(rail, usb, false) && s.games.is_empty());
    // The drive went from under a download of the game.
    assert!(s.set_doubt_of(rail, usb, true));
    assert!(!s.set_doubt_of(rail, usb, true), "once is enough");
    assert!(s.doubts(rail, usb));
    // Back under another letter, and the game located there again, by
    // "Locate it again" or after "Forget the folder": the folder is
    // not known by that name, the game is.
    assert!(!s.in_doubt(back) && s.doubts(rail, back));
    // Another game is none the worse for it, except in that folder.
    assert!(!s.doubts(zenless, Path::new("F:\\Zenless")) && s.doubts(zenless, usb));
    // It outlives the launcher, and settings without it say nothing of it.
    let (again, whole) = Settings::parse(&serde_json::to_vec(&s).unwrap());
    assert!(whole && again.doubts(rail, back));
    assert!(!serde_json::to_string(&Settings::default().game(rail)).unwrap().contains("files_in_doubt"));
    // The task that reads the files there has seen to the game, and to
    // the folder it worked in. What is on record of the old name stays:
    // a folder may still be found under it.
    assert!(s.set_doubt_of(rail, back, false));
    assert!(!s.doubts(rail, back) && !s.doubts(rail, internal) && s.doubts(rail, usb));

    // Moved off the drive that went, records and all: the doubt is the
    // new folder's, and the old one, where nothing is left, is off the list.
    let mut s = Settings::default();
    assert!(!s.carry_doubt(usb, internal) && s.folders_in_doubt.is_empty(), "none to take along");
    s.set_doubt_of(rail, usb, true);
    assert!(s.carry_doubt(Path::new("e:/games/star rail/china/"), internal));
    assert!(s.in_doubt(internal) && !s.in_doubt(usb));
    assert_eq!(s.folders_in_doubt.len(), 1);
    // Whoever else has the game's folder on record meets the doubt there.
    assert!(s.doubts(zenless, internal) && !s.doubts(zenless, usb));
    // "Moved" to where it is: as it was.
    assert!(!s.carry_doubt(internal, Path::new("c:\\games\\star rail\\china\\")) && s.in_doubt(internal));
    // Uninstalled, or read by a task: nothing is left of it.
    assert!(s.set_doubt_of(rail, internal, false));
    assert!(s.folders_in_doubt.is_empty() && !s.doubts(rail, internal));
}

#[test]
fn the_settings_page_puts_back_only_what_it_edits() {
    let (rail, usb) = ("64kMb5iAWu", Path::new("E:\\Games\\Star Rail\\China"));
    let mut live = Settings { language: Lang::Zh, ..Default::default() };
    live.set_doubt_of(rail, usb, true);
    live.hidden_games.insert("nap".into());
    // The page lays out a copy, and a folder dialog is open for a while.
    let mut page = live.clone();
    // Meanwhile: the task that read the files clears the doubt and
    // another folder's drive goes, the tray icon opens a hidden game
    // on another server, a game exits and its play is counted, the
    // window is dragged to another size.
    live.set_doubt_of(rail, usb, false);
    live.set_doubt(Path::new("F:\\Zenless"), true);
    live.show_server("nap", "x6znKlJ0xK");
    live.region = Region::China;
    live.game(rail).playtime_secs = 90;
    live.window_free_size = Some([1500.0, 800.0]);
    live.download_details = true;
    // The user picks the folder, and has changed other settings before.
    page.install_root = Some(PathBuf::from("D:\\Games"));
    page.language = Lang::Ja;
    page.max_conns = 16;
    page.adaptive = false;
    page.speed_limit_mb = 2.5;
    page.while_playing = WhilePlaying::Limit;
    page.play_limit_mb = 1.0;
    page.mem_budget_mb = 128;
    page.lock_window_size = false;
    page.window_size = WindowSize::ALL[1];
    page.minimize_on_launch = false;
    page.video_background = false;
    page.close_to_tray = false;
    page.check_updates = false;
    page.notify_updates = false;
    let edited = page.clone();
    live.take_page(page);
    // All the page edits is taken...
    assert_eq!(live.install_root, edited.install_root);
    assert_eq!((live.language, live.max_conns, live.adaptive, live.speed_limit_mb), (Lang::Ja, 16, false, 2.5));
    assert_eq!((live.while_playing, live.play_limit_mb, live.mem_budget_mb), (WhilePlaying::Limit, 1.0, 128));
    assert_eq!((live.lock_window_size, live.window_size), (false, WindowSize::ALL[1]));
    assert!(!live.minimize_on_launch && !live.video_background && !live.close_to_tray && !live.check_updates && !live.notify_updates);
    // ...and nothing of what others wrote meanwhile is put back as it was.
    assert!(!live.in_doubt(usb) && !live.doubts(rail, usb), "a doubt that was seen to is not raised again");
    assert!(live.in_doubt(Path::new("F:\\Zenless")), "a doubt raised meanwhile is kept");
    assert!(!live.is_hidden("nap") && live.selected_game.as_deref() == Some("nap"));
    assert_eq!(live.servers.get("nap").map(String::as_str), Some("x6znKlJ0xK"));
    assert_eq!(live.region, Region::China);
    assert_eq!(live.game(rail).playtime_secs, 90);
    assert_eq!(live.window_free_size, Some([1500.0, 800.0]));
    assert!(live.download_details, "unfolded on the home page, not in the settings");
}

#[test]
fn the_game_page_puts_back_only_what_was_changed_on_it() {
    let mut live = GameSettings { install_path: Some(PathBuf::from("C:\\Games\\Star Rail")), audio_langs: vec!["zh-cn".into(), "ja-jp".into()], playtime_secs: 3600, ..Default::default() };
    let before = live.clone();
    let mut page = before.clone();
    // While the page is laid out: the game's move arrives, a task finds
    // the game to have fewer packs, its drive goes, the game exits.
    live.install_path = Some(PathBuf::from("D:\\Games\\Star Rail"));
    live.audio_langs = vec!["zh-cn".into()];
    live.files_in_doubt = true;
    live.playtime_secs = 3700;
    live.playing_secs = 300;
    live.last_played = Some(1_800_000_000);
    live.pending_text_lang = None;
    // The user typed a launch argument and set a resolution.
    page.launch_args = "-popupwindow".into();
    page.custom_resolution = true;
    page.width = 2560;
    page.height = 1440;
    page.display_mode = DisplayMode::Borderless;
    live.take_page(&before, page);
    assert_eq!((live.launch_args.as_str(), live.custom_resolution, live.width, live.height, live.display_mode), ("-popupwindow", true, 2560, 1440, DisplayMode::Borderless));
    assert_eq!(live.install_path, Some(PathBuf::from("D:\\Games\\Star Rail")));
    assert_eq!(live.audio_langs, ["zh-cn"]);
    assert!(live.files_in_doubt);
    assert_eq!((live.playtime_secs, live.playing_secs, live.last_played), (3700, 300, Some(1_800_000_000)));

    // What the page does change of those is taken: the packs ticked
    // for a game not installed, and the play time reset.
    let before = live.clone();
    let mut page = before.clone();
    page.audio_langs = vec!["zh-cn".into(), "en-us".into()];
    page.playtime_secs = 0;
    live.take_page(&before, page);
    assert_eq!(live.audio_langs, ["zh-cn", "en-us"]);
    assert_eq!(live.playtime_secs, 0);
    assert!(live.files_in_doubt && live.custom_resolution);
}

#[test]
fn one_bad_value_costs_one_setting() {
    let text = r#"{
        "language": "Klingon", "region": "China", "window_size": "2560x1440", "max_conns": 96,
        "hidden_games": ["a"], "speed_limit_mb": "fast",
        "games": {
            "good": {"playtime_secs": 3600, "launch_args": "-popupwindow"},
            "bad": {"playtime_secs": "long", "width": 2560}
        }
    }"#;
    let (s, whole) = Settings::parse(text.as_bytes());
    assert!(!whole);
    // What could not be read is as if it had never been set...
    assert_eq!(s.language, Lang::system());
    assert_eq!(s.window_size, WindowSize::W1280);
    assert_eq!(s.speed_limit_mb, 0.0);
    assert!(!s.games.contains_key("bad"));
    // ... and everything else is as it was written.
    assert_eq!(s.region, Region::China);
    assert_eq!(s.max_conns, 96);
    assert_eq!(hidden(&s), ["a"]);
    assert_eq!(s.games["good"].playtime_secs, 3600);
    assert_eq!(s.games["good"].launch_args, "-popupwindow");

    let (s, whole) = Settings::parse(br#"{"region":"China","max_conns":32}"#);
    assert!(whole && s.max_conns == 32);
    // Not settings at all.
    for junk in [&b"{\"region\":\"Chi"[..], b"", b"[1,2]", b"\0\0\0\0"] {
        let (s, whole) = Settings::parse(junk);
        assert!(!whole);
        assert_eq!(s.max_conns, Settings::default().max_conns);
    }
}

#[test]
fn downloads_follow_the_choice_made_for_while_a_game_is_played() {
    const MB: u64 = 1024 * 1024;
    let mut s = Settings::default();
    // Nobody chose: at full speed, a game or none.
    assert_eq!((s.downloads_while(false), s.downloads_while(true)), ((0, false), (0, false)));
    s.speed_limit_mb = 20.0;
    assert_eq!((s.downloads_while(false), s.downloads_while(true)), ((20 * MB, false), (20 * MB, false)));
    // A limit for while a game is played, and only for then.
    s.while_playing = WhilePlaying::Limit;
    s.play_limit_mb = 2.0;
    assert_eq!((s.downloads_while(false), s.downloads_while(true)), ((20 * MB, false), (2 * MB, false)));
    s.speed_limit_mb = 0.0;
    assert_eq!((s.downloads_while(false), s.downloads_while(true)), ((0, false), (2 * MB, false)));
    // The limit for all the time is not lifted by a game.
    s.speed_limit_mb = 1.0;
    assert_eq!(s.downloads_while(true), (MB, false));
    // A limit of nothing is not "no limit".
    s.speed_limit_mb = 0.0;
    for none in [0.0, -3.0, f32::NAN] {
        s.play_limit_mb = none;
        assert_eq!(s.downloads_while(true), (64 * 1024, false), "{}", none);
    }
    // Resting, with the limit for when they go on again as it was.
    s.while_playing = WhilePlaying::Pause;
    s.speed_limit_mb = 20.0;
    assert_eq!((s.downloads_while(false), s.downloads_while(true)), ((20 * MB, false), (20 * MB, true)));
    // Kept by name, and a name this version does not know costs that one setting.
    assert!(serde_json::to_string(&s).unwrap().contains(r#""while_playing":"pause""#));
    let (read, whole) = Settings::parse(br#"{"while_playing":"limit","play_limit_mb":3.5,"max_conns":32}"#);
    assert!(whole && read.while_playing == WhilePlaying::Limit && read.play_limit_mb == 3.5);
    let (read, whole) = Settings::parse(br#"{"while_playing":"hibernate","max_conns":32}"#);
    assert!(!whole && read.while_playing == WhilePlaying::Continue && read.max_conns == 32);
    // Settings from before there was the choice.
    let old: Settings = serde_json::from_str(r#"{"speed_limit_mb":8}"#).unwrap();
    assert_eq!((old.downloads_while(false), old.downloads_while(true)), ((8 * MB, false), (8 * MB, false)));
}

#[test]
fn a_locked_window_fits_the_screen() {
    use WindowSize::*;
    // A 2560x1440 monitor with a taskbar: every size has room.
    let big = Some([2560.0, 1392.0]);
    assert_eq!(W1920.within(big), [1920.0, 1080.0]);
    // 1920x1080 at 100%: the largest does not fit beside the taskbar.
    let full_hd = Some([1920.0, 1032.0]);
    assert!(!W1920.fits(full_hd) && W1600.fits(full_hd));
    assert_eq!(W1920.within(full_hd), [1600.0, 900.0]);
    assert_eq!(W1600.within(full_hd), [1600.0, 900.0]);
    // The same monitor at 150%: 1280x688 points, room for none of them.
    let laptop = Some([1280.0, 688.0]);
    assert!(!W1280.fits(laptop));
    assert_eq!(W1280.within(laptop), [1280.0, 688.0]);
    assert_eq!(W1920.within(laptop), [1280.0, 688.0]);
    // Room unknown: as chosen.
    assert_eq!(W1600.within(None), [1600.0, 900.0]);
}

#[test]
fn the_window_size_is_one_choice_kept_in_two_fields() {
    let mut s: Settings = serde_json::from_str(r#"{"lock_window_size":false,"window_size":"1600x900","window_free_size":[1500.0,800.0]}"#).unwrap();
    assert_eq!(s.window_lock(), None);
    s.set_window_lock(Some(WindowSize::W1920));
    assert_eq!((s.window_lock(), s.window_free_size), (Some(WindowSize::W1920), Some([1500.0, 800.0])));
    s.set_window_lock(None);
    assert_eq!((s.window_lock(), s.window_size, s.window_free_size), (None, WindowSize::W1920, Some([1500.0, 800.0])));
    // As the versions before read and wrote it.
    let file = serde_json::to_value(&s).unwrap();
    assert_eq!((&file["lock_window_size"], &file["window_size"]), (&serde_json::json!(false), &serde_json::json!("1920x1080")));
}

#[test]
fn settings_written_before_this_one_still_load() {
    let s: Settings = serde_json::from_str(r#"{"region":"China"}"#).unwrap();
    assert!(s.hidden_games.is_empty());
    assert!(s.lock_window_size);
    assert_eq!(s.window_size, WindowSize::W1280);
    let s: Settings = serde_json::from_str(r#"{"lock_window_size":false,"window_size":"1920x1080"}"#).unwrap();
    assert!(!s.lock_window_size);
    assert_eq!(s.window_size.points(), [1920.0, 1080.0]);
    let s: Settings = serde_json::from_str(r#"{"hidden_games":["b","a"]}"#).unwrap();
    assert_eq!(hidden(&s), ["a", "b"]);
}

/// What a launcher of up to 0.10.1-beta started a game with, for its three
/// choices.
fn args_of_old(custom_resolution: bool, fullscreen: bool, borderless: bool) -> String {
    let mut args = Vec::new();
    if custom_resolution {
        args.push(format!("-screen-width 1600 -screen-height 900 -screen-fullscreen {}", fullscreen as u8));
    }
    if borderless {
        args.push("-popupwindow".to_string());
    }
    args.join(" ")
}

#[test]
fn a_game_set_up_with_the_old_choices_goes_on_starting_as_it_did() {
    use DisplayMode::*;
    // Custom resolution, fullscreen, borderless, and what they come to.
    let all = [
        (false, false, false, Game),
        (false, true, false, Game),
        (true, true, false, Fullscreen),
        (true, false, false, Windowed),
        (true, false, true, Borderless),
        // Borderless by itself now says what it takes.
        (false, false, true, Borderless),
        (false, true, true, Borderless),
        // Fullscreen, and a window without a frame: a contradiction.
        (true, true, true, Fullscreen),
    ];
    for (custom_resolution, fullscreen, borderless, mode) in all {
        let old = serde_json::json!({"max_conns": 32, "games": {"g": {
            "install_path": "D:\\Games\\Star Rail", "width": 1600, "height": 900, "playtime_secs": 60,
            "custom_resolution": custom_resolution, "fullscreen": fullscreen, "borderless": borderless,
        }}});
        let (s, whole) = Settings::parse(&serde_json::to_vec(&old).unwrap());
        let g = &s.games["g"];
        let case = (custom_resolution, fullscreen, borderless);
        assert!(whole && s.max_conns == 32, "{:?}", case);
        assert_eq!((g.display_mode, g.custom_resolution, g.width, g.height, g.playtime_secs), (mode, custom_resolution, 1600, 900, 60), "{:?}", case);
        assert!(g.install_path.is_some());
        let (now, then) = (crate::launch::build_args(g), args_of_old(custom_resolution, fullscreen, borderless));
        match case {
            (false, _, true) => assert_eq!(now, "-screen-fullscreen 0 -popupwindow"),
            (true, true, true) => assert_eq!(now, "-screen-width 1600 -screen-height 900 -screen-fullscreen 1"),
            _ => assert_eq!(now, then, "{:?}", case),
        }

        // Once saved, the mode is what counts, whatever is set after.
        let mut s = s;
        s.game("g").custom_resolution = !custom_resolution;
        let (again, whole) = Settings::parse(&serde_json::to_vec(&s).unwrap());
        assert!(whole);
        assert_eq!(again.games["g"], s.games["g"], "{:?}", case);
    }
    // What was never touched was not written by the oldest of them.
    let (s, whole) = Settings::parse(br#"{"games": {"a": {}, "b": {"custom_resolution": true}, "c": {"borderless": true}}}"#);
    assert!(whole);
    assert_eq!(["a", "b", "c"].map(|id| s.games[id].display_mode), [Game, Fullscreen, Borderless]);
}

#[test]
fn an_older_launcher_finds_the_choices_it_knows() {
    use DisplayMode::*;
    for (mode, custom_resolution, fullscreen, borderless) in [
        (Game, false, true, false),
        (Fullscreen, true, true, false),
        (Windowed, true, false, false),
        (Borderless, false, false, true),
        (Borderless, true, false, true),
    ] {
        let mut s = Settings::default();
        *s.game("g") = GameSettings { display_mode: mode, custom_resolution, ..Default::default() };
        let mut file = serde_json::to_value(&s).unwrap();
        let game = file["games"]["g"].as_object_mut().unwrap();
        assert_eq!((&game["fullscreen"], &game["borderless"]), (&serde_json::json!(fullscreen), &serde_json::json!(borderless)), "{:?}", mode);
        // And back again: such a launcher drops the value it does not know.
        assert!(game.remove("display_mode").is_some());
        let (back, whole) = Settings::parse(&serde_json::to_vec(&file).unwrap());
        assert!(whole);
        assert_eq!(back.games["g"], s.games["g"], "{:?}", mode);
    }
}

#[test]
fn a_display_mode_of_a_later_version_costs_nothing_else_of_the_game() {
    let text = br#"{"games": {
        "later": {"install_path": "D:\\Games\\ZZZ", "display_mode": "hologram", "custom_resolution": true, "fullscreen": false},
        "known": {"display_mode": "windowed", "fullscreen": true, "borderless": true}
    }}"#;
    let (s, whole) = Settings::parse(text);
    assert!(!whole, "the file is kept as it was");
    assert_eq!(s.games["later"].install_path, Some(PathBuf::from("D:\\Games\\ZZZ")));
    assert_eq!(s.games["later"].display_mode, DisplayMode::Windowed);
    assert_eq!(s.games["known"].display_mode, DisplayMode::Windowed);
}
