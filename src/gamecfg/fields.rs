//! The settings each game has: what they are called, what they can be set to
//! and where the game keeps them.

use super::*;

pub(super) type Spec = (Group, Label, Widget, Loc);

/// Languages, by the codes the launcher also uses for voice packs, with their
/// names, as texts of the interface.
pub(super) const LANGS: [(&str, Label); 15] = [
    ("zh-cn", Said(Text::ChineseSimplified)),
    ("zh-tw", Said(Text::ChineseTraditional)),
    ("en-us", Said(Text::English)),
    ("ja-jp", Said(Text::Japanese)),
    ("ko-kr", Said(Text::Korean)),
    ("fr-fr", Said(Text::French)),
    ("de-de", Said(Text::German)),
    ("es-es", Said(Text::Spanish)),
    ("pt-pt", Said(Text::Portuguese)),
    ("ru-ru", Said(Text::Russian)),
    ("th-th", Said(Text::Thai)),
    ("vi-vn", Said(Text::Vietnamese)),
    ("id-id", Said(Text::Indonesian)),
    ("tr-tr", Said(Text::Turkish)),
    ("it-it", Said(Text::Italian)),
];

pub(super) fn numbers(list: &[(&'static str, i64)]) -> Vec<(&'static str, Val)> {
    list.iter().map(|(code, v)| (*code, Val::I(*v))).collect()
}

pub(super) fn words(list: &[(&'static str, &str)]) -> Vec<(&'static str, Val)> {
    list.iter().map(|(code, v)| (*code, Val::S(v.to_string()))).collect()
}

/// What each game stores for a text language.
pub(super) fn text_values(kind: Kind) -> Vec<(&'static str, Val)> {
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
pub(super) fn voice_values(kind: Kind) -> Vec<(&'static str, Val)> {
    match kind {
        Kind::Genshin => numbers(&[("zh-cn", 0), ("en-us", 1), ("ja-jp", 2), ("ko-kr", 3)]),
        Kind::StarRail => words(&[("zh-cn", "cn"), ("en-us", "en"), ("ja-jp", "jp"), ("ko-kr", "kr")]),
        Kind::Honkai3 => words(&[("zh-cn", "Chinese(PRC)"), ("ja-jp", "Japanese")]),
        Kind::Zenless => Vec::new(),
    }
}

/// Where each game keeps its text and voice-over language.
pub(super) fn lang_locs(kind: Kind) -> (Option<Loc>, Option<Loc>) {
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
pub(super) fn lang_codes(values: &[(&'static str, Val)]) -> Vec<&'static str> {
    LANGS.iter().map(|l| l.0).filter(|code| values.iter().any(|v| v.0 == *code)).collect()
}

pub(super) fn lang_choice(values: &[(&'static str, Val)]) -> Widget {
    Widget::Choice(
        LANGS
            .iter()
            .filter_map(|(code, text)| {
                let value = values.iter().find(|v| v.0 == *code)?;
                Some((value.1.clone(), *text))
            })
            .collect(),
    )
}

pub(super) fn ints(list: &[(i64, Label)]) -> Widget {
    Widget::Choice(list.iter().map(|(v, text)| (Val::I(*v), *text)).collect())
}

pub(super) fn names(list: &[(&'static str, Label)]) -> Widget {
    Widget::Choice(list.iter().map(|(v, text)| (Val::S(v.to_string()), *text)).collect())
}

pub(super) fn switch(on: i64, off: i64) -> Widget {
    Widget::Toggle { on: Val::I(on), off: Val::I(off) }
}

pub(super) fn flag() -> Widget {
    Widget::Toggle { on: Val::B(true), off: Val::B(false) }
}

pub(super) fn resolution(width: Loc, height: Loc) -> Vec<Spec> {
    vec![
        (Group::Display, Said(Text::Width), Widget::Int { min: 640, max: 16384 }, width),
        (Group::Display, Said(Text::Height), Widget::Int { min: 360, max: 16384 }, height),
    ]
}

pub(super) fn specs(kind: Kind) -> Vec<Spec> {
    use Group::*;
    const LEVELS4: [(i64, Label); 4] =
        [(0, Said(Text::Lowest)), (1, Said(Text::Low)), (2, Said(Text::Medium)), (3, Said(Text::High))];
    let mut specs = match kind {
        Kind::Genshin => {
            let mut v = resolution(Loc::Dword(SM_WIDTH), Loc::Dword(SM_HEIGHT));
            v.push((Display, Said(Text::Fullscreen), switch(1, 0), Loc::Dword(SM_IS_FULLSCREEN)));
            let perf: Vec<(i64, Label, Widget)> = vec![
                (1, Said(Text::Fps), ints(&[(0, Same("30")), (2, Same("45")), (1, Same("60"))])),
                (
                    2,
                    Said(Text::RenderResolution),
                    ints(&[
                        (0, Same("0.6")),
                        (1, Same("0.8")),
                        (8, Same("0.9")),
                        (2, Same("1.0")),
                        (3, Same("1.1")),
                        (4, Same("1.2")),
                        (5, Same("1.3")),
                        (6, Same("1.4")),
                        (7, Same("1.5")),
                    ]),
                ),
                (3, Said(Text::ShadowQuality), ints(&LEVELS4)),
                (4, Said(Text::VisualEffects), ints(&LEVELS4)),
                (5, Said(Text::SfxQuality), ints(&LEVELS4)),
                (
                    6,
                    Said(Text::EnvironmentDetail),
                    ints(&[
                        (0, Said(Text::Lowest)),
                        (1, Said(Text::Low)),
                        (2, Said(Text::Medium)),
                        (3, Said(Text::High)),
                        (4, Said(Text::Highest)),
                    ]),
                ),
                (7, Said(Text::Vsync), switch(1, 0)),
                (8, Said(Text::AntiAliasing), ints(&[(0, Said(Text::Off)), (1, Same("FSR 2")), (2, Same("SMAA"))])),
                (9, Said(Text::VolumetricFog), switch(1, 0)),
                (10, Said(Text::Reflections), switch(1, 0)),
                (
                    11,
                    Said(Text::MotionBlur),
                    ints(&[(0, Said(Text::Off)), (1, Said(Text::Low)), (2, Said(Text::High)), (3, Said(Text::Extreme))]),
                ),
                (12, Same("Bloom"), switch(1, 0)),
                (13, Said(Text::CrowdDensity), ints(&[(0, Said(Text::Low)), (1, Said(Text::High))])),
                (
                    15,
                    Said(Text::SubsurfaceScattering),
                    ints(&[(0, Said(Text::Off)), (1, Said(Text::Medium)), (2, Said(Text::High))]),
                ),
                (
                    16,
                    Said(Text::CoOpTeammateEffects),
                    ints(&[(0, Said(Text::Off)), (1, Said(Text::PartiallyOff)), (2, Said(Text::On))]),
                ),
                (
                    17,
                    Said(Text::AnisotropicFiltering),
                    ints(&[(0, Same("1x")), (1, Same("2x")), (2, Same("4x")), (3, Same("8x")), (4, Same("16x"))]),
                ),
                (
                    19,
                    Said(Text::GlobalIllumination),
                    ints(&[(0, Said(Text::Off)), (1, Said(Text::Medium)), (2, Said(Text::High)), (3, Said(Text::Extreme))]),
                ),
                (21, Said(Text::DynamicCharacterResolution), switch(1, 0)),
            ];
            v.extend(perf.into_iter().map(|(n, text, w)| (Graphics, text, w, Loc::Perf(n))));
            for (prop, text) in [
                ("volumeGlobal", Said(Text::MainVolume)),
                ("volumeMusic", Said(Text::MusicVolume)),
                ("volumeSFX", Said(Text::SfxVolume)),
                ("volumeVoice", Said(Text::VoiceVolume)),
            ] {
                v.push((Audio, text, Widget::Int { min: 0, max: 10 }, Loc::Json(GI_GENERAL, prop)));
            }
            v
        }
        Kind::StarRail => {
            const Q15: [(i64, Label); 5] = [
                (1, Said(Text::VeryLow)),
                (2, Said(Text::Low)),
                (3, Said(Text::Medium)),
                (4, Said(Text::High)),
                (5, Said(Text::VeryHigh)),
            ];
            let mut v = resolution(Loc::Json(SR_RESOLUTION, "width"), Loc::Json(SR_RESOLUTION, "height"));
            v.push((Display, Said(Text::Fullscreen), flag(), Loc::Json(SR_RESOLUTION, "isFullScreen")));
            let model: Vec<(&str, Label, Widget)> = vec![
                ("FPS", Said(Text::Fps), ints(&[(30, Same("30")), (60, Same("60")), (120, Same("120"))])),
                ("EnableVSync", Said(Text::Vsync), flag()),
                (
                    "RenderScale",
                    Said(Text::RenderScale),
                    Widget::Choice(
                        [0.6, 0.8, 1.0, 1.2, 1.4, 1.6, 1.8, 2.0]
                            .into_iter()
                            .zip(["0.6", "0.8", "1.0", "1.2", "1.4", "1.6", "1.8", "2.0"])
                            .map(|(v, s)| (Val::F(v), Same(s)))
                            .collect(),
                    ),
                ),
                (
                    "ShadowQuality",
                    Said(Text::ShadowQuality),
                    ints(&[(0, Said(Text::Off)), (2, Said(Text::Low)), (3, Said(Text::Medium)), (4, Said(Text::High))]),
                ),
                ("LightQuality", Said(Text::LightQuality), ints(&Q15)),
                (
                    "CharacterQuality",
                    Said(Text::CharacterQuality),
                    ints(&[(2, Said(Text::Low)), (3, Said(Text::Medium)), (4, Said(Text::High))]),
                ),
                ("EnvDetailQuality", Said(Text::EnvironmentDetail), ints(&Q15)),
                ("ReflectionQuality", Said(Text::ReflectionQuality), ints(&Q15)),
                ("SFXQuality", Said(Text::SfxQuality), ints(&Q15[..4])),
                (
                    "BloomQuality",
                    Said(Text::Bloom),
                    ints(&[
                        (0, Said(Text::Off)),
                        (1, Said(Text::VeryLow)),
                        (2, Said(Text::Low)),
                        (3, Said(Text::Medium)),
                        (4, Said(Text::High)),
                        (5, Said(Text::VeryHigh)),
                    ]),
                ),
                ("AAMode", Said(Text::AntiAliasing), ints(&[(0, Said(Text::Off)), (1, Same("TAA")), (2, Same("FXAA"))])),
                // Stored as 1 = on, 2 = off.
                ("EnableSelfShadow", Said(Text::CharacterSelfShadow), switch(1, 2)),
            ];
            v.extend(model.into_iter().map(|(p, text, w)| (Graphics, text, w, Loc::Json(SR_MODEL, p))));
            for (name, text) in [
                ("AudioSettings_MasterVolume_h1622207037", Said(Text::MainVolume)),
                ("AudioSettings_BGMVolume_h240914409", Said(Text::MusicVolume)),
                ("AudioSettings_SFXVolume_h2753520268", Said(Text::SfxVolume)),
                ("AudioSettings_VOVolume_h805685304", Said(Text::VoiceVolume)),
            ] {
                v.push((Audio, text, Widget::Int { min: 0, max: 10 }, Loc::Dword(name)));
            }
            v
        }
        Kind::Honkai3 => {
            const LMH: [(&str, Label); 3] = [("Low", Said(Text::Low)), ("Middle", Said(Text::Medium)), ("High", Said(Text::High))];
            let mut v = resolution(Loc::Json(BH3_SCREEN, "width"), Loc::Json(BH3_SCREEN, "height"));
            v.push((Display, Said(Text::Fullscreen), flag(), Loc::Json(BH3_SCREEN, "isfullScreen")));
            let gfx: Vec<(&str, Label, Widget)> = vec![
                (
                    "ResolutionQuality",
                    Said(Text::RenderResolution),
                    names(&[
                        ("Quality06", Same("0.6")),
                        ("Quality08", Same("0.8")),
                        ("Quality09", Same("0.9")),
                        ("Low", Said(Text::Low)),
                        ("Quality11", Same("1.1")),
                        ("Middle", Said(Text::Medium)),
                        ("Quality13", Same("1.3")),
                        ("Quality14", Same("1.4")),
                        ("High", Said(Text::High)),
                        ("VHigh", Said(Text::ExtremelyHigh)),
                    ]),
                ),
                ("TargetFrameRateForInLevel", Said(Text::FpsCombat), Widget::Int { min: 30, max: 360 }),
                ("TargetFrameRateForOthers", Said(Text::FpsMenus), Widget::Int { min: 30, max: 360 }),
                (
                    "ShadowLevel",
                    Said(Text::ShadowQuality),
                    names(&[
                        ("DISABLED", Said(Text::Off)),
                        ("LOW", Said(Text::Low)),
                        ("MIDDLE", Said(Text::Medium)),
                        ("HIGH", Said(Text::High)),
                        ("ULTRA", Said(Text::Ultra)),
                    ]),
                ),
                (
                    "ReflectionQuality",
                    Said(Text::ReflectionQuality),
                    names(&[("DISABLED", Said(Text::Off)), ("LOW", Said(Text::Low)), ("MIDDLE", Said(Text::Medium)), ("HIGH", Said(Text::High))]),
                ),
                (
                    "LightingQuality",
                    Said(Text::LightingQuality),
                    names(&[
                        ("Off", Said(Text::Off)),
                        ("Low", Said(Text::Low)),
                        ("Middle", Said(Text::Medium)),
                        ("High", Said(Text::High)),
                        ("Ultra", Said(Text::Ultra)),
                    ]),
                ),
                (
                    "PostFXQuality",
                    Said(Text::PostFxQuality),
                    names(&[("Off", Said(Text::Off)), ("Low", Said(Text::Low)), ("Middle", Said(Text::Medium)), ("High", Said(Text::High))]),
                ),
                ("AAType", Said(Text::AntiAliasing), names(&[("Off", Said(Text::Off)), ("FXAA", Same("FXAA")), ("TAA", Same("TAA"))])),
                ("CharacterQuality", Said(Text::CharacterQuality), names(&LMH)),
                ("WeatherQuality", Said(Text::WeatherQuality), names(&LMH)),
                // The one enum the game stores as a number, and in reverse order.
                ("LodGrade", Said(Text::LevelDetail), ints(&[(2, Said(Text::Low)), (1, Said(Text::Medium)), (0, Said(Text::High))])),
                ("ParticleEmitLevel", Said(Text::ParticleQuality), names(&LMH)),
            ];
            v.extend(gfx.into_iter().map(|(p, text, w)| (Graphics, text, w, Loc::Json(BH3_GRAPHICS, p))));
            for (prop, text) in [
                ("MasterVolume", Said(Text::MainVolume)),
                ("BGMVolume", Said(Text::MusicVolume)),
                ("SoundEffectVolume", Said(Text::SfxVolume)),
                ("VoiceVolume", Said(Text::VoiceVolume)),
            ] {
                v.push((Audio, text, Widget::Int { min: 0, max: 100 }, Loc::Json(BH3_AUDIO, prop)));
            }
            v
        }
        Kind::Zenless => {
            let mut v = resolution(Loc::Dword(SM_WIDTH), Loc::Dword(SM_HEIGHT));
            v.push((Display, Said(Text::Fullscreen), switch(1, 3), Loc::Dword(SM_FULLSCREEN_MODE)));
            v
        }
    };
    let (text, voice) = lang_locs(kind);
    if let Some(loc) = text {
        specs.push((Language, Said(Text::InGameTextLanguage), lang_choice(&text_values(kind)), loc));
    }
    if let Some(loc) = voice {
        specs.push((Language, Said(Text::InGameVoiceLanguage), lang_choice(&voice_values(kind)), loc));
    }
    specs
}
