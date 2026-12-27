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
    // Its preset is one not known here, which leaves the document as it is.
    key.set_dword(SM_WIDTH, 1920).unwrap();
    key.set_dword(SM_HEIGHT, 1080).unwrap();
    key.set_dword(SM_FULLSCREEN_MODE, 1).unwrap();
    key.set_dword(SR_QUALITY, 9).unwrap();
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
    assert!(scratch.load(Kind::StarRail).apply_kept(Some(120)).unwrap());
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
    assert_eq!(std::fs::read(scratch.backups.join("GraphicsSettings_GraphicsQuality_h523255858.dword.bin")).unwrap(), 9u32.to_le_bytes());
    assert!(!scratch.backups.join("GraphicsSettings_PCResolution_h431323223.binary.bin").exists());

    // The game runs, and writes to the same document what is its own to write.
    key.set(SR_MODEL, REG_BINARY, &stored(r#"{"FPS":120,"EnableVSync":false,"RenderScale":1.4,"Later":{"a":[3]},"New":7}"#)).unwrap();
    let mut cfg = scratch.load(Kind::StarRail);
    assert_eq!(cfg.undo().unwrap(), 5, "the two documents, the preset, the width and the language");
    assert_eq!(model(&key), "{\"FPS\":60,\"EnableVSync\":false,\"RenderScale\":1.4,\"Later\":{\"a\":[3]},\"New\":7}\0");
    assert_eq!(key.get_dword(SR_QUALITY), Some(9));
    assert_eq!(key.get_dword(SM_WIDTH), Some(1920));
    assert_eq!(key.get(SR_RESOLUTION), None, "the document the save made is gone again");
    assert_eq!(key.get_binary(SR_TEXT_LANG).unwrap(), stored("cn"));
    // Taken back once: there is nothing on record after that.
    assert!(!cfg.undoable && !scratch.load(Kind::StarRail).undoable);
    assert!(cfg.undo().is_err());
}

#[cfg(windows)]
#[test]
fn a_graphics_preset_takes_the_unlocked_rate_and_keeps_its_values() {
    let (scratch, key) = Scratch::new("preset");
    let model = |key: &Key| parse_doc(&key.get_binary(SR_MODEL).unwrap()).unwrap();
    // On a preset the game has no document to write the rate to.
    key.set_dword(SR_QUALITY, 5).unwrap();
    let mut cfg = scratch.load(Kind::StarRail);
    assert!(cfg.takes_unlocked_fps());
    assert_eq!(key.get(SR_MODEL), None, "looking at the settings writes nothing");
    assert!(cfg.apply_kept(Some(120)).unwrap());
    let (doc, nul) = model(&key);
    assert!(nul);
    for (prop, value) in sr_preset(5).unwrap() {
        assert_eq!(doc[prop], if prop == "FPS" { json!(120) } else { value }, "{}", prop);
    }
    assert_eq!(key.get_dword(SR_QUALITY), Some(0), "custom, or the game does not read the document");

    // Another preset was chosen in the game since, which left the document
    // with its 120: the rate is written again, with that preset's values.
    let mut old = doc;
    old.insert("Later".into(), json!(7));
    key.set(SR_MODEL, REG_BINARY, &stored(&serde_json::to_string(&old).unwrap())).unwrap();
    key.set_dword(SR_QUALITY, 2).unwrap();
    assert!(scratch.load(Kind::StarRail).apply_kept(Some(120)).unwrap());
    let (doc, _) = model(&key);
    assert_eq!((&doc["FPS"], &doc["RenderScale"], &doc["LightQuality"], &doc["Later"]), (&json!(120), &json!(1.0), &json!(2), &json!(7)));
    assert_eq!(key.get_dword(SR_QUALITY), Some(0));

    // A document that cannot be read is not replaced, and neither preset
    // nor document is nothing to go by.
    key.set_dword(SR_QUALITY, 5).unwrap();
    key.set(SR_MODEL, REG_BINARY, b"other").unwrap();
    key.set(SR_TEXT_LANG, REG_BINARY, &stored("cn")).unwrap();
    assert!(!scratch.load(Kind::StarRail).apply_kept(Some(120)).unwrap());
    assert_eq!(key.get_binary(SR_MODEL).unwrap(), b"other");
    key.delete_value(SR_MODEL).unwrap();
    key.delete_value(SR_QUALITY).unwrap();
    assert!(!scratch.load(Kind::StarRail).takes_unlocked_fps());
}

#[cfg(windows)]
#[test]
fn what_was_saved_here_is_written_again_before_each_start() {
    let (scratch, key) = Scratch::new("kept");
    let of = |id: &str| scratch.load(Kind::Honkai3).fields.into_iter().find(|f| f.id() == id).unwrap();
    let in_game = |prop: &str, name: &str| parse_doc(&key.get_binary(name).unwrap()).unwrap().0[prop].clone();
    let graphics = r#"{"ShadowLevel":"HIGH","TargetFrameRateForInLevel":60,"Later":1}"#;
    key.set(BH3_GRAPHICS, REG_BINARY, &stored(graphics)).unwrap();
    key.set(BH3_AUDIO, REG_BINARY, &stored(r#"{"MasterVolume":100,"BGMVolume":50}"#)).unwrap();
    key.set_dword(BH3_GRADE, 3).unwrap();
    // Nothing was saved here: a start changes nothing, preset or not.
    assert!(scratch.load(Kind::Honkai3).apply_kept(None).unwrap());
    assert_eq!((key.get_binary(BH3_GRAPHICS).unwrap(), key.get_dword(BH3_GRADE)), (stored(graphics), Some(3)));

    let mut cfg = scratch.load(Kind::Honkai3);
    set(&mut cfg, "ShadowLevel", Val::S("LOW".into()));
    set(&mut cfg, "MasterVolume", Val::I(30));
    assert_eq!(cfg.save().unwrap(), 2);
    assert!(of("ShadowLevel").kept && of("MasterVolume").kept && !of("BGMVolume").kept);

    // The game changes them, and one that was not saved here.
    key.set(BH3_GRAPHICS, REG_BINARY, &stored(graphics)).unwrap();
    key.set(BH3_AUDIO, REG_BINARY, &stored(r#"{"MasterVolume":80,"BGMVolume":10}"#)).unwrap();
    // The page shows what the next start will have, not as a change.
    assert!(of("ShadowLevel").value == Val::S("LOW".into()) && !of("ShadowLevel").changed());
    assert!(scratch.load(Kind::Honkai3).apply_kept(None).unwrap());
    assert_eq!((in_game("ShadowLevel", BH3_GRAPHICS), in_game("Later", BH3_GRAPHICS)), (json!("LOW"), json!(1)));
    assert_eq!((in_game("MasterVolume", BH3_AUDIO), in_game("BGMVolume", BH3_AUDIO)), (json!(30), json!(10)));
    // A preset chosen in the game goes before the settings, which are
    // what was saved here still: they are made to count again.
    key.set_dword(BH3_GRADE, 3).unwrap();
    assert!(scratch.load(Kind::Honkai3).apply_kept(None).unwrap());
    assert_eq!(key.get_dword(BH3_GRADE), Some(6));

    // Settings the game no longer has are said to be missing, not made.
    key.delete_value(BH3_AUDIO).unwrap();
    assert!(!scratch.load(Kind::Honkai3).apply_kept(None).unwrap());
    assert_eq!(key.get(BH3_AUDIO), None);
}

#[cfg(windows)]
#[test]
fn what_is_kept_goes_with_the_save_that_is_taken_back_and_can_be_let_go_of() {
    let (scratch, key) = Scratch::new("let-go");
    let shown = |id: &str| {
        let f = scratch.load(Kind::StarRail).fields.into_iter().find(|f| f.id() == id).unwrap();
        (f.value, f.kept)
    };
    let fps = |key: &Key| parse_doc(&key.get_binary(SR_MODEL).unwrap()).unwrap().0["FPS"].clone();
    key.set_dword(SR_QUALITY, 0).unwrap();
    key.set_dword(SM_WIDTH, 1920).unwrap();
    key.set_dword(SM_HEIGHT, 1080).unwrap();
    key.set(SR_MODEL, REG_BINARY, &stored(r#"{"FPS":60,"RenderScale":1.0}"#)).unwrap();
    key.set(SR_TEXT_LANG, REG_BINARY, &stored("cn")).unwrap();
    let save = |id: &str, value: Val| {
        let mut cfg = scratch.load(Kind::StarRail);
        set(&mut cfg, id, value);
        cfg.save().unwrap();
    };
    // The size it starts at is not kept: the launch options have that.
    save("width", Val::I(1280));
    assert!(read_kept(&scratch.backups).is_empty());

    save("FPS", Val::I(30));
    save("FPS", Val::I(60));
    assert_eq!(scratch.load(Kind::StarRail).undo().unwrap(), 1);
    assert_eq!((shown("FPS"), fps(&key)), ((Val::I(30), true), json!(30)));
    // The unlocked rate goes before the one saved here, which comes back
    // once it is no longer asked for.
    assert!(scratch.load(Kind::StarRail).apply_kept(Some(120)).unwrap());
    assert_eq!((shown("FPS"), fps(&key)), ((Val::I(30), true), json!(120)));
    assert!(scratch.load(Kind::StarRail).apply_kept(None).unwrap());
    assert_eq!(fps(&key), json!(30));

    // Back to what the game has by itself already: a save all the same,
    // to be taken back like any other.
    key.set(SR_MODEL, REG_BINARY, &stored(r#"{"FPS":60,"RenderScale":1.0}"#)).unwrap();
    save("FPS", Val::I(60));
    let mut cfg = scratch.load(Kind::StarRail);
    assert!(cfg.undoable);
    assert_eq!(cfg.undo().unwrap(), 0);
    assert_eq!(shown("FPS"), (Val::I(30), true));

    // A language that is kept gives way to one chosen in the install dialog.
    save("LanguageSettings_LocalTextLanguage", Val::S("en".into()));
    let mut cfg = scratch.load(Kind::StarRail);
    set(&mut cfg, "LanguageSettings_LocalTextLanguage", Val::S("jp".into()));
    cfg.save_as(false).unwrap();
    assert_eq!(shown("LanguageSettings_LocalTextLanguage"), (Val::S("jp".into()), true));

    // Let go of: the game's own values are shown, and stay.
    let mut cfg = scratch.load(Kind::StarRail);
    cfg.stop_keeping().unwrap();
    assert!(!cfg.changed() && cfg.fields.iter().all(|f| !f.kept));
    assert_eq!(shown("FPS"), (Val::I(60), false));
    assert!(scratch.load(Kind::StarRail).apply_kept(None).unwrap());
    assert_eq!(fps(&key), json!(60));
    // And a save taken back after that does not bring them back.
    cfg.undo().unwrap();
    assert!(read_kept(&scratch.backups).is_empty());
}

/// What is kept goes by these names.
#[test]
fn no_two_settings_of_a_game_have_one_name() {
    for kind in [Kind::Genshin, Kind::StarRail, Kind::Honkai3, Kind::Zenless] {
        let mut names = BTreeSet::new();
        for (group, label, widget, loc) in specs(kind) {
            let value = widget.template();
            let field = Field { group, label, widget, value: value.clone(), kept: false, original: value.clone(), stored: value, loc };
            assert!(names.insert(field.id()), "{:?}: {}", kind, field.id());
        }
    }
}

/// Every value a preset stands for is one the settings page can show.
#[test]
fn the_presets_have_values_the_page_offers() {
    for quality in 1..=5 {
        for (prop, value) in sr_preset(quality).unwrap() {
            let Some((.., widget, _)) = specs(Kind::StarRail).into_iter().find(|s| s.3 == Loc::Json(SR_MODEL, prop)) else {
                assert_eq!(prop, "ResolutionQuality", "the one the game no longer uses");
                continue;
            };
            let value = Val::from_json(&value, &widget.template()).unwrap();
            if let Widget::Choice(offered) = widget {
                assert!(offered.iter().any(|(v, _)| v.same(&value)), "{} at {}", prop, quality);
            }
        }
    }
    assert!(sr_preset(0).is_none() && sr_preset(6).is_none());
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
