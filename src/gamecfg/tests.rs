use super::*;

#[test]
fn a_server_that_names_the_game_keeps_its_own_settings() {
    if std::env::var_os("HOYOMI_DEBUG_REG_ROOT").is_some() {
        return;
    }
    let roots = |region, product: &str| Kind::Honkai3.roots(region, product);
    // Left to itself, either of the names the game is known to go by.
    assert_eq!(roots(Region::Global, ""), [
        "Software\\miHoYo\\Honkai Impact 3rd",
        "Software\\miHoYo\\Honkai Impact 3",
        "Software\\Cognosphere\\Honkai Impact 3rd",
        "Software\\Cognosphere\\Honkai Impact 3",
    ]);
    // Told which, that one alone: the servers do not share settings.
    assert_eq!(roots(Region::Global, "Honkai Impact 3"), ["Software\\miHoYo\\Honkai Impact 3", "Software\\Cognosphere\\Honkai Impact 3"]);
    assert_eq!(roots(Region::Global, "name"), ["Software\\miHoYo\\name", "Software\\Cognosphere\\name"]);
    // A name is a name: nothing that leads elsewhere in the registry.
    for odd in ["..\\..\\Run", "a/b", "line\nbreak", &"x".repeat(65)] {
        assert_eq!(roots(Region::Global, odd), roots(Region::Global, ""), "{:?}", odd);
    }
    let star_rail = Target { biz: "hkrpg_cn".into(), region: Region::China, product: String::new(), server: String::new() };
    assert_eq!(Target::of("hkrpg_cn"), star_rail);
}

/// A key and a folder made for one test and gone after it: never a
/// game's own settings, nor the launcher's own data.
#[cfg(windows)]
struct Scratch {
    root: String,
    backups: PathBuf,
}

#[cfg(windows)]
impl Scratch {
    fn new(what: &str) -> (Scratch, Key) {
        let root = format!("Software\\hoyoMI-test-{}-{}", std::process::id(), what);
        let backups = std::env::temp_dir().join(format!("hoyomi-gamecfg-{}-{}", std::process::id(), what));
        let _ = crate::reg::delete(&root);
        let _ = std::fs::remove_dir_all(&backups);
        let key = Key::create(&root).unwrap();
        (Scratch { root, backups }, key)
    }

    fn load(&self, kind: Kind) -> GameConfig {
        load_at(kind, self.root.clone(), self.backups.clone()).expect("the key holds settings")
    }
}

#[cfg(windows)]
impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = crate::reg::delete(&self.root);
        let _ = std::fs::remove_dir_all(&self.backups);
    }
}

/// As the games store a document or a word: UTF-8 with a NUL after it.
#[cfg(windows)]
fn stored(text: &str) -> Vec<u8> {
    let mut bytes = text.as_bytes().to_vec();
    bytes.push(0);
    bytes
}

#[cfg(windows)]
fn set(cfg: &mut GameConfig, id: &str, value: Val) {
    cfg.fields.iter_mut().find(|f| f.id() == id).unwrap_or_else(|| panic!("no field {}", id)).value = value;
}

#[cfg(windows)]
#[test]
fn the_last_save_is_taken_back_and_what_the_game_wrote_since_is_kept() {
    let (scratch, key) = Scratch::new("undo");
    // Star Rail that has run, and never had its resolution changed in game.
    key.set_dword(SM_WIDTH, 1920).unwrap();
    key.set_dword(SM_HEIGHT, 1080).unwrap();
    key.set_dword(SM_FULLSCREEN_MODE, 1).unwrap();
    key.set_dword(SR_QUALITY, 3).unwrap();
    key.set(SR_MODEL, REG_BINARY, &stored(r#"{"FPS":60,"EnableVSync":true,"RenderScale":1.0,"Later":{"a":[1,2]}}"#)).unwrap();
    key.set(SR_TEXT_LANG, REG_BINARY, &stored("cn")).unwrap();
    let mut cfg = scratch.load(Kind::StarRail);
    assert!(!cfg.undoable, "nothing was saved yet");
    assert!(cfg.undo().is_err());

    set(&mut cfg, "FPS", Val::I(120));
    set(&mut cfg, "width", Val::I(2560));
    set(&mut cfg, "LanguageSettings_LocalTextLanguage", Val::S("en".into()));
    assert_eq!(cfg.save().unwrap(), 3);
    assert!(cfg.undoable && scratch.load(Kind::StarRail).undoable);
    let model = |key: &Key| String::from_utf8(key.get_binary(SR_MODEL).unwrap()).unwrap();
    assert_eq!(model(&key), "{\"FPS\":120,\"EnableVSync\":true,\"RenderScale\":1.0,\"Later\":{\"a\":[1,2]}}\0");
    // The game has put the rate back to 60 since, and it is unlocked
    // again before the next start: nothing else in the document is
    // touched, and the save on the page stays the one to take back.
    key.set(SR_MODEL, REG_BINARY, &stored(r#"{"FPS":60,"EnableVSync":true,"RenderScale":1.0,"Later":{"a":[1,2]}}"#)).unwrap();
    assert!(unlock_fps_in(&mut scratch.load(Kind::StarRail), 120).unwrap());
    assert_eq!(model(&key), "{\"FPS\":120,\"EnableVSync\":true,\"RenderScale\":1.0,\"Later\":{\"a\":[1,2]}}\0");
    assert!(scratch.load(Kind::StarRail).undoable);
    // Only Star Rail has a rate its own menu does not offer.
    assert_eq!(unlocked_fps("hkrpg_cn"), Some(120));
    assert_eq!(unlocked_fps("hkrpg_global"), Some(120));
    for biz in ["hk4e_cn", "hk4e_global", "nap_cn", "bh3_global", "hyg_cn", ""] {
        assert_eq!(unlocked_fps(biz), None, "{}", biz);
    }
    assert_eq!(key.get_dword(SR_QUALITY), Some(0));
    assert_eq!(key.get_dword(SM_WIDTH), Some(2560));
    assert_eq!(key.get_binary(SR_RESOLUTION).unwrap(), stored(r#"{"width":2560,"height":1080,"isFullScreen":true}"#));
    assert_eq!(key.get_binary(SR_TEXT_LANG).unwrap(), stored("en"));
    // The first copies, as before: of what there was, not of what was made.
    assert_eq!(std::fs::read(scratch.backups.join("GraphicsSettings_GraphicsQuality_h523255858.dword.bin")).unwrap(), 3u32.to_le_bytes());
    assert!(!scratch.backups.join("GraphicsSettings_PCResolution_h431323223.binary.bin").exists());

    // The game runs, and writes to the same document what is its own to write.
    key.set(SR_MODEL, REG_BINARY, &stored(r#"{"FPS":120,"EnableVSync":false,"RenderScale":1.4,"Later":{"a":[3]},"New":7}"#)).unwrap();
    let mut cfg = scratch.load(Kind::StarRail);
    assert_eq!(cfg.undo().unwrap(), 5, "the two documents, the preset, the width and the language");
    assert_eq!(model(&key), "{\"FPS\":60,\"EnableVSync\":false,\"RenderScale\":1.4,\"Later\":{\"a\":[3]},\"New\":7}\0");
    assert_eq!(key.get_dword(SR_QUALITY), Some(3));
    assert_eq!(key.get_dword(SM_WIDTH), Some(1920));
    assert_eq!(key.get(SR_RESOLUTION), None, "the document the save made is gone again");
    assert_eq!(key.get_binary(SR_TEXT_LANG).unwrap(), stored("cn"));
    // Taken back once: there is nothing on record after that.
    assert!(!cfg.undoable && !scratch.load(Kind::StarRail).undoable);
    assert!(cfg.undo().is_err());
}

#[cfg(windows)]
#[test]
fn only_a_save_made_as_one_is_on_record_and_only_the_last() {
    let (scratch, key) = Scratch::new("record");
    key.set_dword(SM_WIDTH, 1920).unwrap();
    key.set_dword(SM_HEIGHT, 1080).unwrap();
    key.set_dword(SM_FULLSCREEN_MODE, 3).unwrap();
    let mut cfg = scratch.load(Kind::Zenless);
    set(&mut cfg, "ScreenmanagerResolutionWidth", Val::I(1600));
    assert_eq!(cfg.save().unwrap(), 1);
    // A change that is not the user's save (the language, as the game is
    // started) leaves the record as it is.
    set(&mut cfg, "ScreenmanagerResolutionHeight", Val::I(900));
    assert_eq!(cfg.save_as(false).unwrap(), 1);
    assert_eq!((key.get_dword(SM_WIDTH), key.get_dword(SM_HEIGHT)), (Some(1600), Some(900)));
    assert_eq!(scratch.load(Kind::Zenless).undo().unwrap(), 1);
    assert_eq!((key.get_dword(SM_WIDTH), key.get_dword(SM_HEIGHT)), (Some(1920), Some(900)));

    // Of two saves the second is the one taken back; the first stays.
    let mut cfg = scratch.load(Kind::Zenless);
    set(&mut cfg, "ScreenmanagerResolutionWidth", Val::I(1280));
    cfg.save().unwrap();
    set(&mut cfg, "ScreenmanagerResolutionWidth", Val::I(1024));
    cfg.save().unwrap();
    assert_eq!(cfg.undo().unwrap(), 1);
    assert_eq!(key.get_dword(SM_WIDTH), Some(1280));
    // A save that changes nothing is none: nothing to take back after it.
    let mut cfg = scratch.load(Kind::Zenless);
    assert_eq!(cfg.save().unwrap(), 0);
    assert!(!cfg.undoable);

    // A record of another key than the settings are in is not followed.
    set(&mut cfg, "ScreenmanagerResolutionWidth", Val::I(800));
    cfg.save().unwrap();
    cfg.root.push_str("-elsewhere");
    assert!(cfg.undo().is_err());
    assert_eq!(key.get_dword(SM_WIDTH), Some(800));

    // A record of which a part cannot be read takes nothing back, not
    // the part before it.
    let good = Before::of(SM_WIDTH, Some(&(REG_DWORD, 640u32.to_le_bytes().to_vec())), &800u32.to_le_bytes());
    let bad = Before { name: SM_HEIGHT.into(), kind: Some(REG_DWORD), bytes: "zz".into(), props: None };
    assert!(restore(&key, &[good.clone(), bad]).is_err());
    assert_eq!(key.get_dword(SM_WIDTH), Some(800));
    assert_eq!(restore(&key, &[good]).unwrap(), 1);
    assert_eq!(key.get_dword(SM_WIDTH), Some(640));
}

#[test]
fn what_a_save_changed_is_kept_value_by_value_and_property_by_property() {
    let before = |bytes: &str| Before { name: "x".into(), kind: Some(REG_DWORD), bytes: bytes.into(), props: None };
    assert_eq!(before("0a00ff10").bytes(), Some(vec![10, 0, 255, 16]));
    assert_eq!(before("").bytes(), Some(Vec::new()));
    assert_eq!(before("0a0").bytes(), None);
    assert_eq!(before("zz").bytes(), None);
    // What a save changed in a document, property by property.
    let old = (REG_BINARY, br#"{"a":1,"b":"x","c":[1]}"#.to_vec());
    let props = Before::of("doc", Some(&old), br#"{"a":2,"b":"x","d":true}"#).props.unwrap();
    assert_eq!(serde_json::to_string(&props.changed).unwrap(), r#"{"a":1,"c":[1]}"#);
    assert_eq!(props.added, ["d"]);
    // A word, a number and a value that was not there go back whole.
    assert_eq!(Before::of("word", Some(&(REG_BINARY, b"cn\0".to_vec())), b"en\0").props, None);
    assert_eq!(Before::of("number", Some(&(REG_DWORD, vec![1, 0, 0, 0])), &[2, 0, 0, 0]).props, None);
    assert_eq!(Before::of("new", None, b"{}"), Before { name: "new".into(), kind: None, bytes: String::new(), props: None });
}
