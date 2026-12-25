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
//! Zenless Zone Zero keeps its graphics settings in an obfuscated file rather
//! than the registry, so only its resolution and fullscreen flag are editable.

use crate::api::Region;
use crate::reg::{Key, REG_BINARY, REG_DWORD};
use anyhow::{anyhow, bail, Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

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

pub enum Widget {
    /// A fixed list of (stored value, Chinese label, English label).
    Choice(Vec<(Val, &'static str, &'static str)>),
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
    pub zh: &'static str,
    pub en: &'static str,
    pub widget: Widget,
    pub value: Val,
    original: Val,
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

// ------------------------------------------------------------ field tables

type Spec = (Group, &'static str, &'static str, Widget, Loc);

/// Languages, by the codes the launcher also uses for voice packs, with their
/// names in Chinese and English, the pair the launcher's texts are written as.
const LANGS: [(&str, &str, &str); 15] = [
    ("zh-cn", "简体中文", "Chinese (Simplified)"),
    ("zh-tw", "繁体中文", "Chinese (Traditional)"),
    ("en-us", "英语", "English"),
    ("ja-jp", "日语", "Japanese"),
    ("ko-kr", "韩语", "Korean"),
    ("fr-fr", "法语", "French"),
    ("de-de", "德语", "German"),
    ("es-es", "西班牙语", "Spanish"),
    ("pt-pt", "葡萄牙语", "Portuguese"),
    ("ru-ru", "俄语", "Russian"),
    ("th-th", "泰语", "Thai"),
    ("vi-vn", "越南语", "Vietnamese"),
    ("id-id", "印尼语", "Indonesian"),
    ("tr-tr", "土耳其语", "Turkish"),
    ("it-it", "意大利语", "Italian"),
];

fn numbers(list: &[(&'static str, i64)]) -> Vec<(&'static str, Val)> {
    list.iter().map(|(code, v)| (*code, Val::I(*v))).collect()
}

fn words(list: &[(&'static str, &str)]) -> Vec<(&'static str, Val)> {
    list.iter().map(|(code, v)| (*code, Val::S(v.to_string()))).collect()
}

/// What each game stores for a text language.
fn text_values(kind: Kind) -> Vec<(&'static str, Val)> {
    match kind {
        Kind::Genshin => numbers(&[
            ("en-us", 1),
            ("zh-cn", 2),
            ("zh-tw", 3),
            ("fr-fr", 4),
            ("de-de", 5),
            ("es-es", 6),
            ("pt-pt", 7),
            ("ru-ru", 8),
            ("ja-jp", 9),
            ("ko-kr", 10),
            ("th-th", 11),
            ("vi-vn", 12),
            ("id-id", 13),
            ("tr-tr", 14),
            ("it-it", 15),
        ]),
        Kind::StarRail => words(&[
            ("zh-cn", "cn"),
            ("zh-tw", "cht"),
            ("en-us", "en"),
            ("ja-jp", "jp"),
            ("ko-kr", "kr"),
            ("es-es", "es"),
            ("ru-ru", "ru"),
            ("th-th", "th"),
            ("vi-vn", "vi"),
            ("id-id", "id"),
            ("fr-fr", "fr"),
            ("de-de", "de"),
            ("pt-pt", "pt"),
        ]),
        // Honkai Impact 3rd has no text language setting of this kind;
        // Zenless Zone Zero keeps it in its obfuscated settings file.
        Kind::Honkai3 | Kind::Zenless => Vec::new(),
    }
}

/// What each game stores for a voice-over language.
fn voice_values(kind: Kind) -> Vec<(&'static str, Val)> {
    match kind {
        Kind::Genshin => numbers(&[("zh-cn", 0), ("en-us", 1), ("ja-jp", 2), ("ko-kr", 3)]),
        Kind::StarRail => words(&[("zh-cn", "cn"), ("en-us", "en"), ("ja-jp", "jp"), ("ko-kr", "kr")]),
        Kind::Honkai3 => words(&[("zh-cn", "Chinese(PRC)"), ("ja-jp", "Japanese")]),
        Kind::Zenless => Vec::new(),
    }
}

/// Where each game keeps its text and voice-over language.
fn lang_locs(kind: Kind) -> (Option<Loc>, Option<Loc>) {
    match kind {
        Kind::Genshin => (
            Some(Loc::Json(GI_GENERAL, "deviceLanguageType")),
            Some(Loc::Json(GI_GENERAL, "deviceVoiceLanguageType")),
        ),
        Kind::StarRail => (Some(Loc::Text(SR_TEXT_LANG)), Some(Loc::Text(SR_VOICE_LANG))),
        Kind::Honkai3 => (None, Some(Loc::Json(BH3_AUDIO, "_userCVLanguage"))),
        Kind::Zenless => (None, None),
    }
}

/// The codes of `values` in the order of `LANGS`.
fn lang_codes(values: &[(&'static str, Val)]) -> Vec<&'static str> {
    LANGS.iter().map(|l| l.0).filter(|code| values.iter().any(|v| v.0 == *code)).collect()
}

fn lang_choice(values: &[(&'static str, Val)]) -> Widget {
    Widget::Choice(
        LANGS
            .iter()
            .filter_map(|(code, zh, en)| {
                let value = values.iter().find(|v| v.0 == *code)?;
                Some((value.1.clone(), *zh, *en))
            })
            .collect(),
    )
}

fn ints(list: &[(i64, &'static str, &'static str)]) -> Widget {
    Widget::Choice(list.iter().map(|(v, zh, en)| (Val::I(*v), *zh, *en)).collect())
}

fn names(list: &[(&'static str, &'static str, &'static str)]) -> Widget {
    Widget::Choice(list.iter().map(|(v, zh, en)| (Val::S(v.to_string()), *zh, *en)).collect())
}

fn switch(on: i64, off: i64) -> Widget {
    Widget::Toggle { on: Val::I(on), off: Val::I(off) }
}

fn flag() -> Widget {
    Widget::Toggle { on: Val::B(true), off: Val::B(false) }
}

fn resolution(width: Loc, height: Loc) -> Vec<Spec> {
    vec![
        (Group::Display, "宽度", "Width", Widget::Int { min: 640, max: 16384 }, width),
        (Group::Display, "高度", "Height", Widget::Int { min: 360, max: 16384 }, height),
    ]
}

fn specs(kind: Kind) -> Vec<Spec> {
    use Group::*;
    const LEVELS4: [(i64, &str, &str); 4] =
        [(0, "最低", "Lowest"), (1, "低", "Low"), (2, "中", "Medium"), (3, "高", "High")];
    let mut specs = match kind {
        Kind::Genshin => {
            let mut v = resolution(Loc::Dword(SM_WIDTH), Loc::Dword(SM_HEIGHT));
            v.push((Display, "全屏", "Fullscreen", switch(1, 0), Loc::Dword(SM_IS_FULLSCREEN)));
            let perf: Vec<(i64, &str, &str, Widget)> = vec![
                (1, "帧率", "FPS", ints(&[(0, "30", "30"), (2, "45", "45"), (1, "60", "60")])),
                (
                    2,
                    "渲染精度",
                    "Render resolution",
                    ints(&[
                        (0, "0.6", "0.6"),
                        (1, "0.8", "0.8"),
                        (8, "0.9", "0.9"),
                        (2, "1.0", "1.0"),
                        (3, "1.1", "1.1"),
                        (4, "1.2", "1.2"),
                        (5, "1.3", "1.3"),
                        (6, "1.4", "1.4"),
                        (7, "1.5", "1.5"),
                    ]),
                ),
                (3, "阴影质量", "Shadow quality", ints(&LEVELS4)),
                (4, "后期效果", "Visual effects", ints(&LEVELS4)),
                (5, "特效质量", "SFX quality", ints(&LEVELS4)),
                (
                    6,
                    "场景细节",
                    "Environment detail",
                    ints(&[
                        (0, "最低", "Lowest"),
                        (1, "低", "Low"),
                        (2, "中", "Medium"),
                        (3, "高", "High"),
                        (4, "最高", "Highest"),
                    ]),
                ),
                (7, "垂直同步", "VSync", switch(1, 0)),
                (8, "抗锯齿", "Anti-aliasing", ints(&[(0, "关闭", "Off"), (1, "FSR 2", "FSR 2"), (2, "SMAA", "SMAA")])),
                (9, "体积雾", "Volumetric fog", switch(1, 0)),
                (10, "反射", "Reflections", switch(1, 0)),
                (
                    11,
                    "动态模糊",
                    "Motion blur",
                    ints(&[(0, "关闭", "Off"), (1, "低", "Low"), (2, "高", "High"), (3, "非常高", "Extreme")]),
                ),
                (12, "Bloom", "Bloom", switch(1, 0)),
                (13, "人群密度", "Crowd density", ints(&[(0, "低", "Low"), (1, "高", "High")])),
                (
                    15,
                    "次表面散射",
                    "Subsurface scattering",
                    ints(&[(0, "关闭", "Off"), (1, "中", "Medium"), (2, "高", "High")]),
                ),
                (
                    16,
                    "多人游戏队友特效",
                    "Co-op teammate effects",
                    ints(&[(0, "关闭", "Off"), (1, "部分屏蔽", "Partially off"), (2, "开启", "On")]),
                ),
                (
                    17,
                    "各向异性采样",
                    "Anisotropic filtering",
                    ints(&[(0, "1x", "1x"), (1, "2x", "2x"), (2, "4x", "4x"), (3, "8x", "8x"), (4, "16x", "16x")]),
                ),
                (
                    19,
                    "全局光照",
                    "Global illumination",
                    ints(&[(0, "关闭", "Off"), (1, "中", "Medium"), (2, "高", "High"), (3, "非常高", "Extreme")]),
                ),
                (21, "角色动态高精度", "Dynamic character resolution", switch(1, 0)),
            ];
            v.extend(perf.into_iter().map(|(n, zh, en, w)| (Graphics, zh, en, w, Loc::Perf(n))));
            for (prop, zh, en) in [
                ("volumeGlobal", "主音量", "Main volume"),
                ("volumeMusic", "音乐音量", "Music volume"),
                ("volumeSFX", "音效音量", "SFX volume"),
                ("volumeVoice", "语音音量", "Voice volume"),
            ] {
                v.push((Audio, zh, en, Widget::Int { min: 0, max: 10 }, Loc::Json(GI_GENERAL, prop)));
            }
            v
        }
        Kind::StarRail => {
            const Q15: [(i64, &str, &str); 5] = [
                (1, "非常低", "Very low"),
                (2, "低", "Low"),
                (3, "中", "Medium"),
                (4, "高", "High"),
                (5, "非常高", "Very high"),
            ];
            let mut v = resolution(Loc::Json(SR_RESOLUTION, "width"), Loc::Json(SR_RESOLUTION, "height"));
            v.push((Display, "全屏", "Fullscreen", flag(), Loc::Json(SR_RESOLUTION, "isFullScreen")));
            let model: Vec<(&str, &str, &str, Widget)> = vec![
                ("FPS", "帧率", "FPS", ints(&[(30, "30", "30"), (60, "60", "60"), (120, "120", "120")])),
                ("EnableVSync", "垂直同步", "VSync", flag()),
                (
                    "RenderScale",
                    "渲染精度",
                    "Render scale",
                    Widget::Choice(
                        [0.6, 0.8, 1.0, 1.2, 1.4, 1.6, 1.8, 2.0]
                            .into_iter()
                            .zip(["0.6", "0.8", "1.0", "1.2", "1.4", "1.6", "1.8", "2.0"])
                            .map(|(v, s)| (Val::F(v), s, s))
                            .collect(),
                    ),
                ),
                (
                    "ShadowQuality",
                    "阴影质量",
                    "Shadow quality",
                    ints(&[(0, "关闭", "Off"), (2, "低", "Low"), (3, "中", "Medium"), (4, "高", "High")]),
                ),
                ("LightQuality", "光照质量", "Light quality", ints(&Q15)),
                (
                    "CharacterQuality",
                    "角色质量",
                    "Character quality",
                    ints(&[(2, "低", "Low"), (3, "中", "Medium"), (4, "高", "High")]),
                ),
                ("EnvDetailQuality", "场景细节", "Environment detail", ints(&Q15)),
                ("ReflectionQuality", "反射质量", "Reflection quality", ints(&Q15)),
                ("SFXQuality", "特效质量", "SFX quality", ints(&Q15[..4])),
                (
                    "BloomQuality",
                    "泛光效果",
                    "Bloom",
                    ints(&[
                        (0, "关闭", "Off"),
                        (1, "非常低", "Very low"),
                        (2, "低", "Low"),
                        (3, "中", "Medium"),
                        (4, "高", "High"),
                        (5, "非常高", "Very high"),
                    ]),
                ),
                ("AAMode", "抗锯齿", "Anti-aliasing", ints(&[(0, "关闭", "Off"), (1, "TAA", "TAA"), (2, "FXAA", "FXAA")])),
                // Stored as 1 = on, 2 = off.
                ("EnableSelfShadow", "角色自阴影", "Character self-shadow", switch(1, 2)),
            ];
            v.extend(model.into_iter().map(|(p, zh, en, w)| (Graphics, zh, en, w, Loc::Json(SR_MODEL, p))));
            for (name, zh, en) in [
                ("AudioSettings_MasterVolume_h1622207037", "主音量", "Main volume"),
                ("AudioSettings_BGMVolume_h240914409", "音乐音量", "Music volume"),
                ("AudioSettings_SFXVolume_h2753520268", "音效音量", "SFX volume"),
                ("AudioSettings_VOVolume_h805685304", "语音音量", "Voice volume"),
            ] {
                v.push((Audio, zh, en, Widget::Int { min: 0, max: 10 }, Loc::Dword(name)));
            }
            v
        }
        Kind::Honkai3 => {
            const LMH: [(&str, &str, &str); 3] = [("Low", "低", "Low"), ("Middle", "中", "Medium"), ("High", "高", "High")];
            let mut v = resolution(Loc::Json(BH3_SCREEN, "width"), Loc::Json(BH3_SCREEN, "height"));
            v.push((Display, "全屏", "Fullscreen", flag(), Loc::Json(BH3_SCREEN, "isfullScreen")));
            let gfx: Vec<(&str, &str, &str, Widget)> = vec![
                (
                    "ResolutionQuality",
                    "渲染精度",
                    "Render resolution",
                    names(&[
                        ("Quality06", "0.6", "0.6"),
                        ("Quality08", "0.8", "0.8"),
                        ("Quality09", "0.9", "0.9"),
                        ("Low", "低", "Low"),
                        ("Quality11", "1.1", "1.1"),
                        ("Middle", "中", "Medium"),
                        ("Quality13", "1.3", "1.3"),
                        ("Quality14", "1.4", "1.4"),
                        ("High", "高", "High"),
                        ("VHigh", "极高", "Very high"),
                    ]),
                ),
                ("TargetFrameRateForInLevel", "战斗帧率", "FPS in combat", Widget::Int { min: 30, max: 360 }),
                ("TargetFrameRateForOthers", "界面帧率", "FPS in menus", Widget::Int { min: 30, max: 360 }),
                (
                    "ShadowLevel",
                    "阴影质量",
                    "Shadow quality",
                    names(&[
                        ("DISABLED", "关闭", "Off"),
                        ("LOW", "低", "Low"),
                        ("MIDDLE", "中", "Medium"),
                        ("HIGH", "高", "High"),
                        ("ULTRA", "极高", "Ultra"),
                    ]),
                ),
                (
                    "ReflectionQuality",
                    "反射质量",
                    "Reflection quality",
                    names(&[("DISABLED", "关闭", "Off"), ("LOW", "低", "Low"), ("MIDDLE", "中", "Medium"), ("HIGH", "高", "High")]),
                ),
                (
                    "LightingQuality",
                    "光照质量",
                    "Lighting quality",
                    names(&[
                        ("Off", "关闭", "Off"),
                        ("Low", "低", "Low"),
                        ("Middle", "中", "Medium"),
                        ("High", "高", "High"),
                        ("Ultra", "极高", "Ultra"),
                    ]),
                ),
                (
                    "PostFXQuality",
                    "后期效果",
                    "Post FX quality",
                    names(&[("Off", "关闭", "Off"), ("Low", "低", "Low"), ("Middle", "中", "Medium"), ("High", "高", "High")]),
                ),
                ("AAType", "抗锯齿", "Anti-aliasing", names(&[("Off", "关闭", "Off"), ("FXAA", "FXAA", "FXAA"), ("TAA", "TAA", "TAA")])),
                ("CharacterQuality", "角色质量", "Character quality", names(&LMH)),
                ("WeatherQuality", "天气质量", "Weather quality", names(&LMH)),
                // The one enum the game stores as a number, and in reverse order.
                ("LodGrade", "细节层次", "Level of detail", ints(&[(2, "低", "Low"), (1, "中", "Medium"), (0, "高", "High")])),
                ("ParticleEmitLevel", "粒子质量", "Particle quality", names(&LMH)),
            ];
            v.extend(gfx.into_iter().map(|(p, zh, en, w)| (Graphics, zh, en, w, Loc::Json(BH3_GRAPHICS, p))));
            for (prop, zh, en) in [
                ("MasterVolume", "主音量", "Main volume"),
                ("BGMVolume", "音乐音量", "Music volume"),
                ("SoundEffectVolume", "音效音量", "SFX volume"),
                ("VoiceVolume", "语音音量", "Voice volume"),
            ] {
                v.push((Audio, zh, en, Widget::Int { min: 0, max: 100 }, Loc::Json(BH3_AUDIO, prop)));
            }
            v
        }
        Kind::Zenless => {
            let mut v = resolution(Loc::Dword(SM_WIDTH), Loc::Dword(SM_HEIGHT));
            v.push((Display, "全屏", "Fullscreen", switch(1, 3), Loc::Dword(SM_FULLSCREEN_MODE)));
            v
        }
    };
    let (text, voice) = lang_locs(kind);
    if let Some(loc) = text {
        specs.push((Language, "文本语言", "Text language", lang_choice(&text_values(kind)), loc));
    }
    if let Some(loc) = voice {
        specs.push((Language, "语音语言", "Voice language", lang_choice(&voice_values(kind)), loc));
    }
    specs
}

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
    let fields: Vec<Field> = specs(kind)
        .into_iter()
        .filter_map(|(group, zh, en, widget, loc)| {
            let value = read(&key, &mut docs, loc, &widget.template())?;
            Some(Field { group, zh, en, widget, original: value.clone(), value, loc })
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
    LANGS.iter().find(|l| l.0 == code).map_or("?", |l| crate::i18n::tr(lang, l.1, l.2))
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

/// Set the game's frame rate to the one `unlocked_fps` names. The game
/// puts it back to 60 whenever its own graphics settings are changed, so
/// this is done before each start. `Ok(false)`: the game has no such rate,
/// or has not saved its settings yet (it has to run once first). Nothing is
/// written where the rate is that already.
pub fn unlock_fps(of: &Target) -> Result<bool> {
    let Some(fps) = unlocked_fps(&of.biz) else { return Ok(false) };
    let Ok(mut cfg) = load(of) else { return Ok(false) };
    unlock_fps_in(&mut cfg, fps)
}

fn unlock_fps_in(cfg: &mut GameConfig, fps: i64) -> Result<bool> {
    let Some(field) = cfg.fields.iter_mut().find(|f| f.loc == Loc::Json(SR_MODEL, "FPS")) else { return Ok(false) };
    field.value = Val::I(fps);
    // Not a save made on the game's page: see `apply_language`.
    cfg.save_as(false)?;
    Ok(true)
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
    /// What was changed can be taken back with `undo` until the next save.
    pub fn save(&mut self) -> Result<usize> {
        self.save_as(true)
    }

    /// `save`, which is put on record as the last one where `record` says so.
    fn save_as(&mut self, record: bool) -> Result<usize> {
        let dirty: Vec<usize> = (0..self.fields.len()).filter(|i| self.fields[*i].changed()).collect();
        if dirty.is_empty() {
            return Ok(0);
        }
        let key = Key::open(&self.root, true).ok_or_else(|| anyhow!("cannot open HKCU\\{} for writing", self.root))?;
        let previous = self.backups.join(PREVIOUS);
        if record {
            // The save before this one can no longer be taken back, whatever
            // becomes of this one.
            let _ = std::fs::remove_file(&previous);
            self.undoable = false;
        }
        let mut out = Writer { key: &key, backups: &self.backups, before: Vec::new() };
        let written = self.write(&mut out, &dirty);
        let before = out.before;
        // Also of a save that broke off: what it did write can be taken back.
        if record && !before.is_empty() {
            let values = Record { root: self.root.clone(), written: crate::util::now_unix(), values: before };
            let kept = std::fs::create_dir_all(&self.backups)
                .and_then(|()| crate::util::write_atomic(&previous, &serde_json::to_vec(&values)?));
            match kept {
                Ok(()) => self.undoable = true,
                Err(e) => crate::note!("the settings saved to HKCU\\{} cannot be taken back: {} was not written: {}", self.root, previous.display(), e),
            }
        }
        written?;
        for f in &mut self.fields {
            f.original = f.value.clone();
        }
        Ok(dirty.len())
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
        let key = Key::open(&self.root, true).ok_or_else(|| anyhow!("cannot open HKCU\\{} for writing", self.root))?;
        let restored = restore(&key, &record.values)?;
        let _ = std::fs::remove_file(&previous);
        self.undoable = false;
        Ok(restored)
    }

    /// Write the fields `dirty`, and what goes with them, through `out`.
    fn write(&self, out: &mut Writer, dirty: &[usize]) -> Result<()> {
        let key = out.key;
        let mut docs = Docs::new(key);
        docs.draft_screen(self.kind);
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
            Widget::Choice(opts) => opts.iter().find(|o| o.0.same(&f.value)).map(|o| o.2).unwrap_or("?"),
            Widget::Toggle { on, .. } => {
                if f.value.same(on) {
                    "on"
                } else {
                    "off"
                }
            }
            Widget::Int { .. } => "",
        };
        println!("{:<28} {:<10} {:<8} {}", f.id(), f.value.to_string(), label, f.en);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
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
}
