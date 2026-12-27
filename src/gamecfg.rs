//! Editing each game's own settings (display, graphics, volume) from the launcher.
//!
//! The games are Unity titles that keep their settings as PlayerPrefs under
//! `HKCU\Software\<vendor>\<game>`: plain DWORD values, and JSON documents
//! stored as REG_BINARY. Everything here follows three rules so that a mistake
//! cannot cost the player their settings:
//!
//! * nothing is created from scratch: a value is only edited if the game has
//!   already written it, so the game must have been run once. The one
//!   exception is the resolution document of Star Rail and Honkai Impact 3rd
//!   (see `Docs::draft_screen`);
//! * JSON is edited in place, property by property; whatever this module does
//!   not know about is written back untouched;
//! * the first time a value is changed, its original bytes are copied to
//!   `<data dir>\backups\<game>\`;
//! * what a save changed is kept on record beside those copies until the next
//!   save, so that the last one can be taken back (see `GameConfig::undo`).
//!
//! The games change these settings themselves, by their own menus, presets
//! and updates. What was saved here is therefore kept on record too, for each
//! server of a game, and written again before each start (see `before_start`).
//!
//! Zenless Zone Zero keeps its graphics settings in an obfuscated file rather
//! than the registry, so only its resolution and fullscreen flag are editable.

use crate::i18n::Text;
use crate::api::Region;
use crate::reg::{Key, REG_BINARY, REG_DWORD};
use anyhow::{anyhow, bail, Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

mod fields;
use fields::*;
use Label::{Said, Same};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Kind {
    Genshin,
    StarRail,
    Honkai3,
    Zenless,
}

impl Kind {
    pub fn of(biz: &str) -> Option<Kind> {
        match biz.split('_').next()? {
            "hk4e" => Some(Kind::Genshin),
            "hkrpg" => Some(Kind::StarRail),
            "bh3" => Some(Kind::Honkai3),
            "nap" => Some(Kind::Zenless),
            _ => None,
        }
    }

    /// Registry keys to look in, below `HKCU\Software`. The vendor part differs
    /// between regions and releases, so both known vendors are tried.
    /// `product` is the name the game goes by on its server, where the
    /// launcher service has said so; empty otherwise.
    fn roots(self, region: Region, product: &str) -> Vec<String> {
        // For testing against a copy of the settings instead of the real ones.
        if let Ok(root) = std::env::var("HOYOMI_DEBUG_REG_ROOT") {
            return vec![root];
        }
        // A name, not a way to somewhere else in the registry.
        let named = !product.is_empty()
            && product.chars().count() <= 64
            && !product.chars().any(|c| c == '\\' || c == '/' || c.is_control());
        let given = [product];
        let names: &[&str] = match (self, region) {
            _ if named => &given,
            (Kind::Genshin, Region::Global) => &["Genshin Impact"],
            (Kind::Genshin, Region::China) => &["原神"],
            (Kind::StarRail, Region::Global) => &["Star Rail"],
            (Kind::StarRail, Region::China) => &["崩坏：星穹铁道"],
            // The game is named differently on its Global and SEA servers.
            (Kind::Honkai3, Region::Global) => &["Honkai Impact 3rd", "Honkai Impact 3"],
            (Kind::Honkai3, Region::China) => &["崩坏3"],
            (Kind::Zenless, Region::Global) => &["ZenlessZoneZero"],
            (Kind::Zenless, Region::China) => &["绝区零"],
        };
        let vendors: [&str; 2] = match (self, region) {
            (Kind::StarRail, Region::Global) => ["Cognosphere", "miHoYo"],
            _ => ["miHoYo", "Cognosphere"],
        };
        vendors
            .iter()
            .flat_map(|v| names.iter().map(move |n| format!("Software\\{}\\{}", v, n)))
            .collect()
    }
}

#[derive(Clone, PartialEq, Debug)]
pub enum Val {
    I(i64),
    F(f64),
    B(bool),
    S(String),
}

impl Val {
    pub fn same(&self, other: &Val) -> bool {
        match (self, other) {
            (Val::F(a), Val::F(b)) => (a - b).abs() < 1e-6,
            (a, b) => a == b,
        }
    }

    fn to_json(&self) -> Value {
        match self {
            Val::I(v) => json!(v),
            Val::F(v) => json!(v),
            Val::B(v) => json!(v),
            Val::S(v) => json!(v),
        }
    }

    /// Read a JSON value as the same kind of value as `like`.
    fn from_json(v: &Value, like: &Val) -> Option<Val> {
        match like {
            Val::I(_) => v.as_i64().or_else(|| v.as_f64().map(|f| f as i64)).map(Val::I),
            Val::F(_) => v.as_f64().map(Val::F),
            Val::B(_) => v.as_bool().map(Val::B),
            Val::S(_) => v.as_str().map(|s| Val::S(s.to_string())),
        }
    }

    /// Parse user text (the `gamecfg --set` command) as the same kind as `like`.
    fn parse(text: &str, like: &Val) -> Option<Val> {
        match like {
            Val::I(_) => text.parse().ok().map(Val::I),
            Val::F(_) => text.parse().ok().map(Val::F),
            Val::B(_) => text.parse().ok().map(Val::B),
            Val::S(_) => Some(Val::S(text.to_string())),
        }
    }
}

impl std::fmt::Display for Val {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Val::I(v) => write!(f, "{}", v),
            Val::F(v) => write!(f, "{}", v),
            Val::B(v) => write!(f, "{}", v),
            Val::S(v) => write!(f, "{}", v),
        }
    }
}

/// What a setting, or a value it can have, is called: a text of the
/// interface, or a name that is the same in every language ("FSR 2", "60").
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Label {
    Said(Text),
    Same(&'static str),
}

impl Label {
    pub fn said(self, lang: crate::settings::Lang) -> &'static str {
        match self {
            Label::Said(text) => crate::i18n::tr(lang, text),
            Label::Same(name) => name,
        }
    }
}

pub enum Widget {
    /// A fixed list of (stored value, Chinese label, English label).
    Choice(Vec<(Val, Label)>),
    Toggle { on: Val, off: Val },
    Int { min: i64, max: i64 },
}

impl Widget {
    fn template(&self) -> Val {
        match self {
            Widget::Choice(o) => o.first().map(|o| o.0.clone()).unwrap_or(Val::I(0)),
            Widget::Toggle { on, .. } => on.clone(),
            Widget::Int { .. } => Val::I(0),
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Group {
    Language,
    Display,
    Graphics,
    Audio,
}

/// Where a setting lives.
#[derive(Clone, Copy, PartialEq)]
enum Loc {
    /// A DWORD value.
    Dword(&'static str),
    /// A string kept as NUL-terminated UTF-8 in a binary value.
    Text(&'static str),
    /// A property of a JSON document stored in a binary value.
    Json(&'static str, &'static str),
    /// Genshin Impact: an entry of `globalPerfData.saveItems` inside GENERAL_DATA.
    Perf(i64),
}

pub struct Field {
    pub group: Group,
    pub label: Label,
    pub widget: Widget,
    pub value: Val,
    /// Saved here before, and so written again before each start: `value`
    /// is then what was saved, whatever the game has made of it since.
    pub kept: bool,
    /// `value` as it was when the settings were read.
    original: Val,
    /// What the game has.
    stored: Val,
    loc: Loc,
}

impl Field {
    /// Name used by the `gamecfg` command.
    pub fn id(&self) -> String {
        match self.loc {
            Loc::Dword(name) | Loc::Text(name) => name.split("_h").next().unwrap_or(name).replace(' ', ""),
            Loc::Json(_, prop) => prop.to_string(),
            Loc::Perf(n) => format!("perf{}", n),
        }
    }

    pub fn changed(&self) -> bool {
        !self.value.same(&self.original)
    }

    /// Whether this is the setting that `unlocked_fps` is written to.
    pub fn is_unlocked_fps(&self) -> bool {
        self.loc == Loc::Json(SR_MODEL, "FPS")
    }
}

/// Whose settings: a game on one of its servers.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Target {
    /// `hkrpg_cn` and the like.
    pub biz: String,
    pub region: Region,
    /// The name the game goes by on this server, where the launcher service
    /// names one (the servers of Honkai Impact 3rd outside China, each of
    /// which keeps its own settings). Empty otherwise.
    pub product: String,
    /// What tells this server from the game's others in a folder name
    /// (`jp_official`); empty for a game with one.
    pub server: String,
}

impl Target {
    /// The game called `biz`, on the server that name stands for.
    pub fn of(biz: &str) -> Target {
        Target { biz: biz.to_string(), region: region_of(biz), ..Default::default() }
    }
}

pub struct GameConfig {
    pub kind: Kind,
    root: String,
    pub fields: Vec<Field>,
    /// Where the copies of this game's values are kept: see `backups_dir`.
    backups: PathBuf,
    /// Whether there is a save on record that `undo` can take back.
    pub undoable: bool,
}

pub enum Unavailable {
    /// This launcher has no editor for the game.
    Unsupported,
    /// The game has not written any settings yet.
    NotRunYet,
}

// ------------------------------------------------------------ value names

const SM_WIDTH: &str = "Screenmanager Resolution Width_h182942802";
const SM_HEIGHT: &str = "Screenmanager Resolution Height_h2627697771";
const SM_WIDTH_DEFAULT: &str = "Screenmanager Resolution Width Default_h680557497";
const SM_HEIGHT_DEFAULT: &str = "Screenmanager Resolution Height Default_h1380706816";
/// 1 = fullscreen, 3 = windowed (Star Rail, Zenless Zone Zero).
const SM_FULLSCREEN_MODE: &str = "Screenmanager Fullscreen mode_h3630240806";
/// 1 = fullscreen, 0 = windowed (Genshin Impact, Honkai Impact 3rd).
const SM_IS_FULLSCREEN: &str = "Screenmanager Is Fullscreen mode_h3981298716";

const GI_GENERAL: &str = "GENERAL_DATA_h2389025596";

const SR_TEXT_LANG: &str = "LanguageSettings_LocalTextLanguage_h2764291023";
const SR_VOICE_LANG: &str = "LanguageSettings_LocalAudioLanguage_h882585060";

const SR_MODEL: &str = "GraphicsSettings_Model_h2986158309";
/// Preset selector; 0 = custom, which is what makes the game read `SR_MODEL`.
const SR_QUALITY: &str = "GraphicsSettings_GraphicsQuality_h523255858";
const SR_RESOLUTION: &str = "GraphicsSettings_PCResolution_h431323223";

const BH3_GRAPHICS: &str = "GENERAL_DATA_V2_PersonalGraphicsSettingV2_h3480068519";
/// Preset selector; 6 = custom.
const BH3_GRADE: &str = "GENERAL_DATA_V2_GraphicsGrade_h1073342808";
const BH3_SCREEN: &str = "GENERAL_DATA_V2_ScreenSettingData_h1916288658";
const BH3_AUDIO: &str = "GENERAL_DATA_V2_PersonalAudioSetting_h3869048096";
const BH3_VOLUME: &str = "GENERAL_DATA_V2_PersonalAudioSettingVolume_h600615720";

// ------------------------------------------------------------ documents

/// The JSON documents of one registry key, parsed on demand.
struct Docs<'a> {
    key: &'a Key,
    /// Parsed document and whether the stored bytes ended in a NUL.
    json: BTreeMap<&'static str, Option<(Value, bool)>>,
    changed: BTreeSet<&'static str>,
}

impl<'a> Docs<'a> {
    fn new(key: &'a Key) -> Self {
        Docs { key, json: BTreeMap::new(), changed: BTreeSet::new() }
    }

    /// Star Rail and Honkai Impact 3rd take the resolution from a document of
    /// their own. Until the player has changed the resolution in game that
    /// document does not exist, and the game then picks a resolution itself
    /// rather than use Unity's values: on a real Star Rail install, 1920x1080
    /// written to Unity's values alone came up as 3840x1080. So when the
    /// document is missing, one is drafted from Unity's values, in the layout
    /// the game writes itself. It reaches the registry only if the user
    /// changes a setting in it.
    fn draft_screen(&mut self, kind: Kind) {
        let (name, flag, mode, fullscreen) = match kind {
            Kind::StarRail => (SR_RESOLUTION, "isFullScreen", SM_FULLSCREEN_MODE, 1),
            Kind::Honkai3 => (BH3_SCREEN, "isfullScreen", SM_IS_FULLSCREEN, 1),
            Kind::Genshin | Kind::Zenless => return,
        };
        if self.key.get(name).is_some() {
            return;
        }
        let (Some(width), Some(height)) = (self.key.get_dword(SM_WIDTH), self.key.get_dword(SM_HEIGHT)) else {
            return;
        };
        let mut doc = serde_json::Map::new();
        doc.insert("width".into(), json!(width));
        doc.insert("height".into(), json!(height));
        doc.insert(flag.into(), json!(self.key.get_dword(mode) == Some(fullscreen)));
        self.json.insert(name, Some((Value::Object(doc), true)));
    }

    /// Star Rail reads its graphics from a document only while they are set
    /// to custom. With one of its presets chosen it has no such document, or
    /// one left from before that it does not look at, so the settings in
    /// effect are the preset's: they are drafted here, over what an older
    /// document has. Like `draft_screen`, this reaches the registry only if
    /// one of them is changed, which also makes them custom.
    fn draft_model(&mut self, kind: Kind) {
        if kind != Kind::StarRail {
            return;
        }
        let Some(preset) = self.key.get_dword(SR_QUALITY).and_then(sr_preset) else { return };
        let (mut doc, nul) = match self.key.get(SR_MODEL) {
            None => (serde_json::Map::new(), true),
            Some((_, bytes)) => match parse_doc(&bytes) {
                Some(stored) => stored,
                // Not in the format known here: not this module's to replace.
                None => return,
            },
        };
        for (prop, value) in preset {
            doc.insert(prop.into(), value);
        }
        self.json.insert(SR_MODEL, Some((Value::Object(doc), nul)));
    }

    fn load(&mut self, name: &'static str) -> Option<&mut (Value, bool)> {
        let key = self.key;
        self.json
            .entry(name)
            .or_insert_with(|| {
                let (doc, nul) = parse_doc(&key.get_binary(name)?)?;
                Some((Value::Object(doc), nul))
            })
            .as_mut()
    }

    fn get(&mut self, name: &'static str) -> Option<&Value> {
        self.load(name).map(|d| &d.0)
    }

    fn edit(&mut self, name: &'static str) -> Result<&mut Value> {
        if self.load(name).is_none() {
            bail!("{} is missing or not in the expected format", name);
        }
        self.changed.insert(name);
        Ok(&mut self.load(name).unwrap().0)
    }
}

/// What Star Rail's graphics presets stand for, from very low (1) to very
/// high (5), as the properties of `SR_MODEL`. The values are those Collapse
/// Launcher has for them. `None` for custom (0) and for a preset not known.
fn sr_preset(quality: u32) -> Option<Vec<(&'static str, Value)>> {
    let q = quality;
    let (vsync, scale) = match q {
        1 => (false, 0.8),
        2 | 3 => (true, 1.0),
        4 => (true, 1.2),
        5 => (true, 1.4),
        _ => return None,
    };
    Some(vec![
        ("FPS", json!(60)),
        ("EnableVSync", json!(vsync)),
        ("RenderScale", json!(scale)),
        ("ResolutionQuality", json!(q)),
        ("ShadowQuality", json!(q.clamp(2, 4))),
        ("LightQuality", json!(q)),
        ("CharacterQuality", json!(q.clamp(2, 4))),
        ("EnvDetailQuality", json!(q)),
        ("ReflectionQuality", json!(q)),
        ("SFXQuality", json!(q.min(4))),
        ("BloomQuality", json!(q)),
        ("AAMode", json!(1)),
        // 1 = on, 2 = off.
        ("EnableSelfShadow", json!(if q >= 4 { 1 } else { 2 })),
    ])
}

/// A JSON document as the games store one: its properties, and whether the
/// bytes ended in a NUL (Unity terminates PlayerPrefs strings with one).
fn parse_doc(bytes: &[u8]) -> Option<(serde_json::Map<String, Value>, bool)> {
    let end = bytes.iter().rposition(|b| *b != 0).map_or(0, |i| i + 1);
    match serde_json::from_slice(&bytes[..end]).ok()? {
        Value::Object(doc) => Some((doc, end < bytes.len())),
        _ => None,
    }
}

/// A JSON document that is itself stored as a string property of another.
fn nested(doc: &Value, prop: &str) -> Option<Value> {
    serde_json::from_str::<Value>(doc.get(prop)?.as_str()?).ok().filter(|v| v.is_object())
}

fn perf_index(general: &Value, entry: i64) -> Option<i64> {
    nested(general, "globalPerfData")?
        .get("saveItems")?
        .as_array()?
        .iter()
        .find(|it| it.get("entryType").and_then(Value::as_i64) == Some(entry))?
        .get("index")?
        .as_i64()
}

/// Genshin Impact: set one graphics entry. The game keeps the same choice in
/// two places and applies it only when both agree: `globalPerfData` (zero-based
/// index) and the older `graphicsData` (index + 1).
fn set_perf(general: &mut Value, entry: i64, index: i64) -> Result<()> {
    let mut perf = nested(general, "globalPerfData").ok_or_else(|| anyhow!("globalPerfData is missing"))?;
    let version = perf.get("portedVersion").cloned().unwrap_or_else(|| json!(""));
    let items = perf
        .get_mut("saveItems")
        .and_then(Value::as_array_mut)
        .ok_or_else(|| anyhow!("globalPerfData has no saveItems"))?;
    match items.iter_mut().find(|it| it.get("entryType").and_then(Value::as_i64) == Some(entry)) {
        Some(item) => item["index"] = json!(index),
        None => items.push(json!({ "entryType": entry, "index": index, "itemVersion": version })),
    }
    general["globalPerfData"] = json!(serde_json::to_string(&perf)?);

    if let Some(mut graphics) = nested(general, "graphicsData") {
        if let Some(grades) = graphics.get_mut("customVolatileGrades").and_then(Value::as_array_mut) {
            match grades.iter_mut().find(|g| g.get("key").and_then(Value::as_i64) == Some(entry)) {
                Some(g) => g["value"] = json!(index + 1),
                None => grades.push(json!({ "key": entry, "value": index + 1 })),
            }
            general["graphicsData"] = json!(serde_json::to_string(&graphics)?);
        }
    }
    Ok(())
}

fn read(key: &Key, docs: &mut Docs, loc: Loc, like: &Val) -> Option<Val> {
    match loc {
        Loc::Dword(name) => key.get_dword(name).map(|v| Val::I(v as i64)),
        Loc::Text(name) => {
            let bytes = key.get_binary(name)?;
            let end = bytes.iter().rposition(|b| *b != 0).map_or(0, |i| i + 1);
            String::from_utf8(bytes[..end].to_vec()).ok().map(Val::S)
        }
        Loc::Json(name, prop) => Val::from_json(docs.get(name)?.get(prop)?, like),
        Loc::Perf(entry) => perf_index(docs.get(GI_GENERAL)?, entry).map(Val::I),
    }
}

// ------------------------------------------------------------ load / save

pub fn load(of: &Target) -> Result<GameConfig, Unavailable> {
    let (kind, region) = (Kind::of(&of.biz).ok_or(Unavailable::Unsupported)?, of.region);
    // The first candidate key that holds settings; others may exist but be
    // empty, or hold only what another launcher keeps there.
    let backups = backups_dir(kind, region, &of.server);
    kind.roots(region, &of.product)
        .into_iter()
        .find_map(|root| load_at(kind, root, backups.clone()))
        .ok_or(Unavailable::NotRunYet)
}

/// The settings of a game of `kind` that the key `root` below HKCU holds,
/// if it holds any. `backups`: where the copies of its values are kept.
fn load_at(kind: Kind, root: String, backups: PathBuf) -> Option<GameConfig> {
    let key = Key::open(&root, false)?;
    let mut docs = Docs::new(&key);
    docs.draft_screen(kind);
    docs.draft_model(kind);
    let kept = read_kept(&backups);
    let fields: Vec<Field> = specs(kind)
        .into_iter()
        .filter_map(|(group, label, widget, loc)| {
            let stored = read(&key, &mut docs, loc, &widget.template())?;
            let mut field = Field { group, label, widget, value: stored.clone(), kept: false, original: stored.clone(), stored, loc };
            if let Some(value) = kept.get(&field.id()).and_then(|v| Val::from_json(v, &field.stored)) {
                field.original = value.clone();
                field.value = value;
                field.kept = true;
            }
            Some(field)
        })
        .collect();
    let undoable = backups.join(PREVIOUS).is_file();
    (!fields.is_empty()).then_some(GameConfig { kind, root, fields, backups, undoable })
}

/// Where the copies of a game's values are kept: each server of a game
/// keeps its own settings, and its own copies.
fn backups_dir(kind: Kind, region: Region, server: &str) -> PathBuf {
    crate::util::data_dir().join("backups").join(match crate::util::plain_name(server, 64) {
        true => format!("{:?}-{}-{}", kind, region.key(), server),
        false => format!("{:?}-{}", kind, region.key()),
    })
}

/// The region a game id such as `hkrpg_cn` belongs to.
pub fn region_of(biz: &str) -> Region {
    if biz.ends_with("_cn") {
        Region::China
    } else {
        Region::Global
    }
}

/// The languages a game can be switched to from the launcher, as (text,
/// voice-over) lists of language codes such as `zh-cn`. A list is empty where
/// the game does not keep that setting within reach.
pub fn languages(biz: &str) -> (Vec<&'static str>, Vec<&'static str>) {
    match Kind::of(biz) {
        Some(kind) => (lang_codes(&text_values(kind)), lang_codes(&voice_values(kind))),
        None => (Vec::new(), Vec::new()),
    }
}

pub fn language_name(code: &str, lang: crate::settings::Lang) -> &'static str {
    LANGS.iter().find(|l| l.0 == code).map_or("?", |l| l.1.said(lang))
}

/// The (text, voice-over) language the game is set to, where it has saved one.
pub fn current_language(of: &Target) -> (Option<&'static str>, Option<&'static str>) {
    let Ok(cfg) = load(of) else { return (None, None) };
    let (text, voice) = lang_locs(cfg.kind);
    let code = |loc: Option<Loc>, values: Vec<(&'static str, Val)>| {
        let field = cfg.fields.iter().find(|f| Some(f.loc) == loc)?;
        values.into_iter().find(|v| v.1.same(&field.value)).map(|v| v.0)
    };
    (code(text, text_values(cfg.kind)), code(voice, voice_values(cfg.kind)))
}

/// Set the game's text and voice-over language. `Ok(false)` means the game
/// has not saved those settings yet (it has to run once first), so nothing
/// was changed and it is worth trying again later.
pub fn apply_language(of: &Target, text: Option<&str>, voice: Option<&str>) -> Result<bool> {
    let Some(kind) = Kind::of(&of.biz) else { return Ok(true) };
    let Ok(mut cfg) = load(of) else { return Ok(false) };
    let (text_loc, voice_loc) = lang_locs(kind);
    for (want, loc, values) in [(text, text_loc, text_values(kind)), (voice, voice_loc, voice_values(kind))] {
        let (Some(want), Some(loc)) = (want, loc) else { continue };
        // A language this game does not have is left as it is.
        let Some((_, value)) = values.into_iter().find(|v| v.0 == want) else { continue };
        let Some(field) = cfg.fields.iter_mut().find(|f| f.loc == loc) else { return Ok(false) };
        field.value = value;
    }
    // Not a save made on the game's page: the one on record there stays
    // the one that can be taken back.
    cfg.save_as(false)?;
    Ok(true)
}

/// The frame rate a game can be set to from outside that its own settings
/// menu does not offer, for the game called `biz`: Honkai: Star Rail takes
/// 120 from its settings, and its menu on Windows stops at 60. `None` for a
/// game that has no such rate: Honkai Impact 3rd and Zenless Zone Zero
/// offer more than 60 themselves, and Genshin Impact keeps to 60 whatever
/// its settings say (only a change to the running game lifts that, which
/// is not this launcher's to make).
pub fn unlocked_fps(biz: &str) -> Option<i64> {
    (Kind::of(biz) == Some(Kind::StarRail)).then_some(120)
}

/// Write what was saved here to the game again, where the game has it
/// otherwise by now, and with `unlock` the frame rate `unlocked_fps` names,
/// which goes before one that was saved. The game changes these settings
/// whenever its own menu or a preset does, so this is done before each start.
/// A graphics preset becomes custom settings with the preset's values (see
/// `Docs::draft_model`). `Ok(false)`: a part could not be written, as the
/// game has not saved those settings yet (it has to run once first).
pub fn before_start(of: &Target, unlock: bool) -> Result<bool> {
    let Some(kind) = Kind::of(&of.biz) else { return Ok(true) };
    let fps = unlocked_fps(&of.biz).filter(|_| unlock);
    match load(of) {
        Ok(mut cfg) => cfg.apply_kept(fps),
        Err(_) => Ok(fps.is_none() && read_kept(&backups_dir(kind, of.region, &of.server)).is_empty()),
    }
}

/// The file, among a game's copies, with the settings saved here: the name
/// each has for the `gamecfg` command, and its value.
const KEPT: &str = "kept.json";

fn read_kept(dir: &Path) -> BTreeMap<String, Value> {
    let Ok(file) = std::fs::read(dir.join(KEPT)) else { return BTreeMap::new() };
    serde_json::from_slice(&file).unwrap_or_else(|e| {
        crate::note!("the settings kept in {} cannot be read: {}", dir.join(KEPT).display(), e);
        BTreeMap::new()
    })
}

fn write_kept(dir: &Path, kept: &BTreeMap<String, Value>) -> Result<()> {
    let file = dir.join(KEPT);
    let done = if kept.is_empty() {
        match std::fs::remove_file(&file) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e),
            _ => Ok(()),
        }
    } else {
        std::fs::create_dir_all(dir).and_then(|()| crate::util::write_atomic(&file, &serde_json::to_vec(kept)?))
    };
    done.with_context(|| format!("cannot write {}", file.display()))
}

/// Keep the original bytes of a value the first time it is about to change.
fn keep_first(dir: &Path, name: &str, kind: u32, bytes: &[u8]) {
    let safe: String = name
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() || c == '_' || c == '-' { c } else { '_' })
        .collect();
    let file = dir.join(format!("{}.{}.bin", safe, if kind == REG_DWORD { "dword" } else { "binary" }));
    if !file.exists() && std::fs::create_dir_all(dir).is_ok() {
        let _ = std::fs::write(file, bytes);
    }
}

// ------------------------------------------------------------ the last save

/// The file, among a game's copies, that says what the last save changed.
const PREVIOUS: &str = "previous.json";

/// A value as the registry has it: its type and its bytes.
type Stored = (u32, Vec<u8>);

/// What a value was before a save wrote it.
#[derive(Serialize, Deserialize, Clone, PartialEq, Debug)]
struct Before {
    /// The value's own name: the names of the first copies are made fit
    /// for a file and do not lead back to it.
    name: String,
    /// Its registry type. `None`: there was no such value, the save made it.
    kind: Option<u32>,
    /// Its bytes, in hex.
    bytes: String,
    /// Where it is a JSON document: which of its properties the save changed.
    props: Option<Props>,
}

/// What a save changed in a JSON document.
#[derive(Serialize, Deserialize, Clone, PartialEq, Debug)]
struct Props {
    /// The properties it gave another value or took away, as they were.
    changed: serde_json::Map<String, Value>,
    /// Those it added.
    added: Vec<String>,
}

/// What `previous.json` holds.
#[derive(Serialize, Deserialize)]
struct Record {
    /// The key below HKCU the values are in.
    root: String,
    /// When the save was made, in seconds since 1970.
    written: i64,
    values: Vec<Before>,
    /// The settings it put among those kept, and what each was kept as
    /// before, if it was.
    #[serde(default)]
    kept: BTreeMap<String, Option<Value>>,
}

impl Before {
    /// `name` as it is (`was`) at the moment it is given the bytes `now`.
    fn of(name: &str, was: Option<&Stored>, now: &[u8]) -> Before {
        let props = was.filter(|(kind, _)| *kind == REG_BINARY).and_then(|(_, old)| {
            let ((old, _), (new, _)) = (parse_doc(old)?, parse_doc(now)?);
            Some(Props {
                changed: old.iter().filter(|(k, v)| new.get(*k) != Some(*v)).map(|(k, v)| (k.clone(), v.clone())).collect(),
                added: new.keys().filter(|k| !old.contains_key(*k)).cloned().collect(),
            })
        });
        let bytes = was.map(|(_, old)| old.iter().map(|b| format!("{:02x}", b)).collect()).unwrap_or_default();
        Before { name: name.to_string(), kind: was.map(|w| w.0), bytes, props }
    }

    /// The bytes it had, out of their hex.
    fn bytes(&self) -> Option<Vec<u8>> {
        let hex = self.bytes.as_bytes();
        if !hex.len().is_multiple_of(2) {
            return None;
        }
        let digit = |c: u8| (c as char).to_digit(16).map(|d| d as u8);
        hex.chunks(2).map(|pair| Some(digit(pair[0])? << 4 | digit(pair[1])?)).collect()
    }
}

/// Writes the values of one save, and keeps what each was before it.
struct Writer<'a> {
    key: &'a Key,
    /// Where the first copies go.
    backups: &'a Path,
    before: Vec<Before>,
}

impl Writer<'_> {
    fn put(&mut self, name: &str, kind: u32, bytes: &[u8]) -> Result<()> {
        let was = self.key.get(name);
        if was.as_ref().is_some_and(|(k, b)| *k == kind && b == bytes) {
            return Ok(());
        }
        if let Some((kind, bytes)) = &was {
            keep_first(self.backups, name, *kind, bytes);
        }
        // Of a value written twice in one save, what it was before the first.
        if !self.before.iter().any(|b| b.name == name) {
            self.before.push(Before::of(name, was.as_ref(), bytes));
        }
        self.key.set(name, kind, bytes).with_context(|| format!("cannot write {}", name))
    }

    fn put_dword(&mut self, name: &str, value: u32) -> Result<()> {
        self.put(name, REG_DWORD, &value.to_le_bytes())
    }
}

/// Put `values` back as they were before the save that changed them, and
/// return how many there were. A value the save made is removed. A JSON
/// document gets back the properties the save changed and keeps the rest
/// as it is now: the game has gone on writing to it since, and none of
/// that is this module's to undo. Everything else gets its old bytes.
fn restore(key: &Key, values: &[Before]) -> Result<usize> {
    // Read through before anything is written: a record that cannot be
    // read takes back nothing rather than a part.
    let mut steps: Vec<(&str, Option<Stored>)> = Vec::new();
    for value in values {
        let Some(kind) = value.kind else {
            steps.push((&value.name, None));
            continue;
        };
        let was = value.bytes().ok_or_else(|| anyhow!("the record of {} cannot be read", value.name))?;
        let merged = value.props.as_ref().and_then(|props| {
            let (mut doc, nul) = parse_doc(&key.get_binary(&value.name)?)?;
            for (prop, old) in &props.changed {
                doc.insert(prop.clone(), old.clone());
            }
            for prop in &props.added {
                doc.shift_remove(prop);
            }
            let mut bytes = serde_json::to_vec(&doc).ok()?;
            if nul {
                bytes.push(0);
            }
            Some(bytes)
        });
        steps.push((&value.name, Some((kind, merged.unwrap_or(was)))));
    }
    for (name, was) in &steps {
        match was {
            Some((kind, bytes)) => key.set(name, *kind, bytes).with_context(|| format!("cannot write {}", name))?,
            None => key.delete_value(name).with_context(|| format!("cannot remove {}", name))?,
        }
    }
    Ok(steps.len())
}

impl GameConfig {
    /// Whether `before_start` can write the unlocked frame rate: the game has saved its
    /// graphics settings, or which of its presets they are.
    pub fn takes_unlocked_fps(&self) -> bool {
        self.fields.iter().any(Field::is_unlocked_fps)
    }

    /// Whether the game goes by its own graphics settings, and not by a
    /// preset instead of them. Star Rail's presets are among its settings
    /// here already, those that are known (see `Docs::draft_model`).
    fn graphics_count(&self) -> bool {
        let chosen = |name| Key::open(&self.root, false).and_then(|key| key.get_dword(name));
        match self.kind {
            Kind::StarRail => chosen(SR_QUALITY).is_none_or(|q| q == 0 || sr_preset(q).is_some()),
            Kind::Honkai3 => chosen(BH3_GRADE).is_none_or(|grade| grade == 6),
            Kind::Genshin | Kind::Zenless => true,
        }
    }

    /// `before_start` for settings that have been read, with the frame rate
    /// `fps` where that is to be unlocked.
    fn apply_kept(&mut self, fps: Option<i64>) -> Result<bool> {
        let mut all = read_kept(&self.backups).keys().all(|id| self.fields.iter().any(|f| f.kept && f.id() == *id));
        if let Some(fps) = fps {
            match self.fields.iter_mut().find(|f| f.is_unlocked_fps()) {
                Some(field) => field.value = Val::I(fps),
                None => all = false,
            }
        }
        let count = self.graphics_count();
        let dirty: Vec<usize> = (0..self.fields.len())
            .filter(|i| {
                let f = &self.fields[*i];
                let wanted = f.kept || (fps.is_some() && f.is_unlocked_fps());
                wanted && (!f.value.same(&f.stored) || (f.group == Group::Graphics && !count))
            })
            .collect();
        if !dirty.is_empty() {
            // Not a save made on the game's page: the one on record there
            // stays the one that can be taken back.
            let key = self.open_to_write()?;
            self.write_fields(&key, &dirty).0?;
        }
        Ok(all)
    }

    /// Write none of the settings again before a start from now on. What
    /// the game has stays as it is, and is what is shown.
    pub fn stop_keeping(&mut self) -> Result<()> {
        write_kept(&self.backups, &BTreeMap::new())?;
        for f in &mut self.fields {
            if !f.changed() {
                f.value = f.stored.clone();
            }
            f.original = f.stored.clone();
            f.kept = false;
        }
        Ok(())
    }

    fn open_to_write(&self) -> Result<Key> {
        Key::open(&self.root, true).ok_or_else(|| anyhow!("cannot open HKCU\\{} for writing", self.root))
    }

    pub fn changed(&self) -> bool {
        self.fields.iter().any(Field::changed)
    }

    /// Whether the game has saved any setting of this group yet.
    pub fn has(&self, group: Group) -> bool {
        self.fields.iter().any(|f| f.group == group)
    }

    /// Give the setting the `gamecfg` command knows as `name` the value
    /// written as `text`: an edit, like one made on the game's page, that
    /// `save` then writes.
    pub fn set(&mut self, name: &str, text: &str) -> Result<()> {
        let field = self
            .fields
            .iter_mut()
            .find(|f| f.id().eq_ignore_ascii_case(name))
            .ok_or_else(|| anyhow!("no setting named {}", name))?;
        field.value = Val::parse(text, &field.widget.template())
            .ok_or_else(|| anyhow!("{} is not a valid value for {}", text, name))?;
        Ok(())
    }

    /// Write the changed settings; returns how many were changed. The values
    /// are read again first, so only what the user touched is overwritten.
    /// What was changed can be taken back with `undo` until the next save,
    /// and is written again before each start (see `before_start`), except
    /// for the size the game starts at, which the launch options decide.
    pub fn save(&mut self) -> Result<usize> {
        self.save_as(true)
    }

    /// `save`, which is put on record as the last one where `record` says so.
    fn save_as(&mut self, record: bool) -> Result<usize> {
        let dirty: Vec<usize> = (0..self.fields.len()).filter(|i| self.fields[*i].changed()).collect();
        if dirty.is_empty() {
            return Ok(0);
        }
        let key = self.open_to_write()?;
        let previous = self.backups.join(PREVIOUS);
        if record {
            // The save before this one can no longer be taken back, whatever
            // becomes of this one.
            let _ = std::fs::remove_file(&previous);
            self.undoable = false;
        }
        let (written, before) = self.write_fields(&key, &dirty);
        let mut kept = read_kept(&self.backups);
        let mut kept_before = BTreeMap::new();
        if written.is_ok() {
            for i in &dirty {
                let f = &mut self.fields[*i];
                // A language chosen elsewhere takes the place of one that
                // is kept, and is not kept otherwise.
                if f.group != Group::Display && (record || f.kept) {
                    kept_before.insert(f.id(), kept.insert(f.id(), f.value.to_json()));
                    f.kept = true;
                }
            }
        }
        let keeps = !kept_before.is_empty();
        // Also of a save that broke off: what it did write can be taken back.
        if record && !(before.is_empty() && kept_before.is_empty()) {
            let values = Record { root: self.root.clone(), written: crate::util::now_unix(), values: before, kept: kept_before };
            let kept = std::fs::create_dir_all(&self.backups)
                .and_then(|()| crate::util::write_atomic(&previous, &serde_json::to_vec(&values)?));
            match kept {
                Ok(()) => self.undoable = true,
                Err(e) => crate::note!("the settings saved to HKCU\\{} cannot be taken back: {} was not written: {}", self.root, previous.display(), e),
            }
        }
        written?;
        if keeps {
            write_kept(&self.backups, &kept)?;
        }
        Ok(dirty.len())
    }

    /// Write the fields `dirty` to `key`. What the values were before is
    /// returned also where that broke off.
    fn write_fields(&mut self, key: &Key, dirty: &[usize]) -> (Result<()>, Vec<Before>) {
        let mut out = Writer { key, backups: &self.backups, before: Vec::new() };
        let written = self.write(&mut out, dirty);
        let before = out.before;
        if written.is_ok() {
            for i in dirty {
                let f = &mut self.fields[*i];
                f.original = f.value.clone();
                f.stored = f.value.clone();
            }
        }
        (written, before)
    }

    /// Take back the last save made here (see `restore`), and return how
    /// many values of the registry that came to. What is in `fields` is
    /// from before: read the settings afresh after this.
    pub fn undo(&mut self) -> Result<usize> {
        let previous = self.backups.join(PREVIOUS);
        let file = std::fs::read(&previous).context("there is no save on record to take back")?;
        let record: Record = serde_json::from_slice(&file).context("the record of the last save cannot be read")?;
        // The game's settings have moved since (another vendor's key).
        if record.root != self.root {
            bail!("the save on record was made to HKCU\\{}, and the settings are in HKCU\\{} now", record.root, self.root);
        }
        let key = self.open_to_write()?;
        let restored = restore(&key, &record.values)?;
        let mut kept = read_kept(&self.backups);
        for (id, was) in record.kept {
            // What is no longer kept since is not kept again by this.
            if kept.remove(&id).is_some() {
                if let Some(was) = was {
                    kept.insert(id, was);
                }
            }
        }
        write_kept(&self.backups, &kept)?;
        let _ = std::fs::remove_file(&previous);
        self.undoable = false;
        Ok(restored)
    }

    /// Write the fields `dirty`, and what goes with them, through `out`.
    fn write(&self, out: &mut Writer, dirty: &[usize]) -> Result<()> {
        let key = out.key;
        let mut docs = Docs::new(key);
        docs.draft_screen(self.kind);
        docs.draft_model(self.kind);
        for i in dirty {
            let f = &self.fields[*i];
            match (f.loc, &f.value) {
                (Loc::Dword(name), Val::I(v)) => out.put_dword(name, *v as u32)?,
                (Loc::Dword(name), _) => bail!("{} takes a number", name),
                (Loc::Text(name), Val::S(v)) => {
                    let mut bytes = v.clone().into_bytes();
                    // Terminated the way the game left it (it writes a NUL).
                    if key.get_binary(name).is_none_or(|old| old.last() == Some(&0)) {
                        bytes.push(0);
                    }
                    out.put(name, REG_BINARY, &bytes)?;
                }
                (Loc::Text(name), _) => bail!("{} takes text", name),
                (Loc::Json(name, prop), v) => docs.edit(name)?[prop] = v.to_json(),
                (Loc::Perf(entry), Val::I(v)) => set_perf(docs.edit(GI_GENERAL)?, entry, *v)?,
                (Loc::Perf(_), _) => bail!("graphics entries take a number"),
            }
        }

        // What the game expects to change together with the edits above.
        match self.kind {
            Kind::StarRail => {
                if docs.changed.contains(SR_MODEL) {
                    out.put_dword(SR_QUALITY, 0)?;
                }
                if docs.changed.contains(SR_RESOLUTION) {
                    mirror_screen(out, &mut docs, SR_RESOLUTION, "isFullScreen", SM_FULLSCREEN_MODE, 1, 3)?;
                }
            }
            Kind::Honkai3 => {
                if docs.changed.contains(BH3_GRAPHICS) {
                    out.put_dword(BH3_GRADE, 6)?;
                }
                if docs.changed.contains(BH3_SCREEN) {
                    mirror_screen(out, &mut docs, BH3_SCREEN, "isfullScreen", SM_IS_FULLSCREEN, 1, 0)?;
                }
                if docs.changed.contains(BH3_AUDIO) && docs.load(BH3_VOLUME).is_some() {
                    // The same volumes again as floats: master 0-100, the rest 0-3.
                    let audio = docs.get(BH3_AUDIO).cloned().unwrap_or_default();
                    let level = |prop: &str| audio.get(prop).and_then(Value::as_f64);
                    let volume = docs.edit(BH3_VOLUME)?;
                    if let Some(v) = level("MasterVolume") {
                        volume["MasterVolumeValue"] = json!(v);
                    }
                    for (from, to) in [
                        ("BGMVolume", "BGMVolumeValue"),
                        ("SoundEffectVolume", "SoundEffectVolumeValue"),
                        ("VoiceVolume", "VoiceVolumeValue"),
                    ] {
                        if let Some(v) = level(from) {
                            volume[to] = json!(v * 3.0 / 100.0);
                        }
                    }
                }
            }
            Kind::Zenless => {
                // The "default" pair follows the resolution when the game has written it.
                for (from, to) in [(SM_WIDTH, SM_WIDTH_DEFAULT), (SM_HEIGHT, SM_HEIGHT_DEFAULT)] {
                    if let (Some(v), Some(_)) = (key.get_dword(from), key.get_dword(to)) {
                        out.put_dword(to, v)?;
                    }
                }
            }
            Kind::Genshin => {}
        }

        let changed: Vec<&'static str> = docs.changed.iter().copied().collect();
        for name in changed {
            let Some((doc, nul)) = docs.json.get(name).and_then(|d| d.as_ref()) else { continue };
            let mut bytes = serde_json::to_vec(doc)?;
            if *nul {
                bytes.push(0);
            }
            out.put(name, REG_BINARY, &bytes)?;
        }
        Ok(())
    }
}

/// Star Rail and Honkai Impact 3rd keep the resolution in a JSON document
/// and again in Unity's own values; the game reads both.
fn mirror_screen(
    out: &mut Writer,
    docs: &mut Docs,
    doc: &'static str,
    fullscreen_prop: &str,
    fullscreen_value: &str,
    on: u32,
    off: u32,
) -> Result<()> {
    let Some(screen) = docs.get(doc).cloned() else { return Ok(()) };
    if let Some(full) = screen.get(fullscreen_prop).and_then(Value::as_bool) {
        out.put_dword(fullscreen_value, if full { on } else { off })?;
    }
    for (prop, name) in [("width", SM_WIDTH), ("height", SM_HEIGHT)] {
        if let Some(v) = screen.get(prop).and_then(Value::as_u64) {
            out.put_dword(name, v as u32)?;
        }
    }
    Ok(())
}

/// `hoyomi gamecfg <biz> [--region global|cn] [--undo] [--set name=value ...]
/// [--text-lang code] [--voice-lang code]`: list or change a game's settings
/// without the window. Language codes are the launcher's, such as `ja-jp`.
/// `--undo` takes back the last save (one made with `--set`, or on the
/// game's page), before anything else is done.
pub fn cli(args: &[String]) -> Result<()> {
    let biz = args.first().ok_or_else(|| anyhow!("{}", crate::cli::usage("gamecfg")))?;
    let mut of = Target::of(biz);
    let mut sets: Vec<(String, String)> = Vec::new();
    let (mut text_lang, mut voice_lang) = (None, None);
    let mut undo = false;
    let mut it = args[1..].iter();
    while let Some(a) = it.next() {
        match a.as_str() {
            "--region" => {
                of.region = match it.next().map(|s| s.as_str()) {
                    Some("cn") => Region::China,
                    Some("global") => Region::Global,
                    _ => bail!("--region takes global or cn"),
                }
            }
            "--set" => {
                let pair = it.next().ok_or_else(|| anyhow!("--set takes name=value"))?;
                let (name, value) = pair.split_once('=').ok_or_else(|| anyhow!("--set takes name=value"))?;
                sets.push((name.to_string(), value.to_string()));
            }
            "--text-lang" => text_lang = Some(it.next().ok_or_else(|| anyhow!("--text-lang takes a code"))?),
            "--voice-lang" => voice_lang = Some(it.next().ok_or_else(|| anyhow!("--voice-lang takes a code"))?),
            "--undo" => undo = true,
            other => bail!("unknown option {}", other),
        }
    }
    let open = || match load(&of) {
        Ok(cfg) => Ok(cfg),
        Err(Unavailable::Unsupported) => bail!("no settings editor for {}", biz),
        Err(Unavailable::NotRunYet) => bail!("{} has not saved any settings yet: run the game once first", biz),
    };
    if undo {
        println!("{} value(s) put back as before the last save", open()?.undo()?);
    }
    if text_lang.is_some() || voice_lang.is_some() {
        let text = text_lang.map(String::as_str);
        let voice = voice_lang.map(String::as_str);
        if !apply_language(&of, text, voice)? {
            bail!("{} has not saved its language settings yet: run the game once first", biz);
        }
    }
    let mut cfg = open()?;
    for (name, text) in &sets {
        cfg.set(name, text)?;
    }
    if !sets.is_empty() {
        println!("{} setting(s) written", cfg.save()?);
    }
    println!("HKCU\\{}", cfg.root);
    for f in &cfg.fields {
        let label = match &f.widget {
            Widget::Choice(opts) => opts.iter().find(|o| o.0.same(&f.value)).map(|o| o.1.said(crate::settings::Lang::En)).unwrap_or("?"),
            Widget::Toggle { on, .. } => {
                if f.value.same(on) {
                    "on"
                } else {
                    "off"
                }
            }
            Widget::Int { .. } => "",
        };
        println!("{:<28} {:<10} {:<8} {}", f.id(), f.value.to_string(), label, f.label.said(crate::settings::Lang::En));
    }
    Ok(())
}

#[cfg(test)]
mod tests;
