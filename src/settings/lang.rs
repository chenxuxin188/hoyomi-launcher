//! The languages of the interface, and which of them a new user's Windows
//! asks for.

use super::*;

/// The Windows language identifier of the language Windows is shown in to
/// this user (0x0409: English as in the United States).
pub(super) fn system_langid() -> u16 {
    // HOYOMI_DEBUG_LANGID=0x0804 stands in for a Windows in that language
    // (testing what a first start looks like there).
    if let Some(id) = std::env::var("HOYOMI_DEBUG_LANGID").ok().and_then(|v| u16::from_str_radix(v.trim_start_matches("0x"), 16).ok()) {
        return id;
    }
    #[cfg(windows)]
    {
        unsafe { windows_sys::Win32::Globalization::GetUserDefaultUILanguage() }
    }
    #[cfg(not(windows))]
    {
        0x0409
    }
}

/// The side games are shown on the first time the launcher starts, on a
/// Windows shown in the language `langid`: mainland China where that is
/// Simplified Chinese (zh-CN, and zh-SG, which is written the same way),
/// global everywhere else, Traditional Chinese included. Somebody whose
/// Windows is in Simplified Chinese would otherwise be offered the global
/// client of every game, tens of gigabytes that are no use with a mainland
/// account.
pub(super) fn first_region(langid: u16) -> Region {
    match langid {
        // zh-CN, zh-SG, and Simplified Chinese with no country named.
        0x0804 | 0x1004 | 0x0004 => Region::China,
        _ => Region::Global,
    }
}

/// The languages of the interface: every text language the games have.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize, Default)]
pub enum Lang {
    /// Simplified Chinese.
    Zh,
    /// Traditional Chinese.
    ZhTw,
    /// Also what the launcher starts in where Windows is in a language it does not have.
    #[default]
    En,
    Ja,
    Ko,
    Fr,
    De,
    Es,
    /// Portuguese as the games have it, which is that of Brazil.
    Pt,
    Ru,
    Th,
    Vi,
    Id,
    Tr,
    It,
}

impl Lang {
    /// In the order the games list their text languages in.
    pub const ALL: [Lang; 15] = [
        Lang::Zh,
        Lang::ZhTw,
        Lang::En,
        Lang::Ja,
        Lang::Ko,
        Lang::Fr,
        Lang::De,
        Lang::Es,
        Lang::Pt,
        Lang::Ru,
        Lang::Th,
        Lang::Vi,
        Lang::Id,
        Lang::Tr,
        Lang::It,
    ];

    /// The language Windows is shown in, where the launcher has it; English
    /// where it has not. This is what the launcher starts in the first time.
    pub fn system() -> Lang {
        Self::from_langid(system_langid())
    }

    /// `id` is a Windows language identifier: its low ten bits name the
    /// language, the rest the country or script. Of a language the launcher
    /// has one kind of, every kind is answered with that one (Portuguese of
    /// Portugal with that of Brazil, Spanish of Mexico with that of Spain).
    pub(super) fn from_langid(id: u16) -> Lang {
        match id & 0x3ff {
            // Chinese written in Traditional characters: zh-TW, zh-HK,
            // zh-MO, and Traditional with no country named.
            0x04 if matches!(id, 0x0404 | 0x0c04 | 0x1404 | 0x7c04) => Lang::ZhTw,
            0x04 => Lang::Zh,
            0x11 => Lang::Ja,
            0x12 => Lang::Ko,
            0x0c => Lang::Fr,
            0x07 => Lang::De,
            0x0a => Lang::Es,
            0x16 => Lang::Pt,
            0x19 => Lang::Ru,
            0x1e => Lang::Th,
            0x2a => Lang::Vi,
            0x21 => Lang::Id,
            0x1f => Lang::Tr,
            0x10 => Lang::It,
            _ => Lang::En,
        }
    }

    /// The code the games and their servers know this language by.
    pub fn code(self) -> &'static str {
        match self {
            Lang::Zh => "zh-cn",
            Lang::ZhTw => "zh-tw",
            Lang::En => "en-us",
            Lang::Ja => "ja-jp",
            Lang::Ko => "ko-kr",
            Lang::Fr => "fr-fr",
            Lang::De => "de-de",
            Lang::Es => "es-es",
            Lang::Pt => "pt-pt",
            Lang::Ru => "ru-ru",
            Lang::Th => "th-th",
            Lang::Vi => "vi-vn",
            Lang::Id => "id-id",
            Lang::Tr => "tr-tr",
            Lang::It => "it-it",
        }
    }

    /// Language code for the HoYoPlay content API: news, banners, links and
    /// logos come in this language. The mainland servers have Chinese only.
    pub fn api_code(self, region: Region) -> &'static str {
        match region {
            Region::China => "zh-cn",
            Region::Global => self.code(),
        }
    }

    /// The code of the voice-over that goes with this language: the games
    /// are spoken in four languages only. Chinese for both ways of writing
    /// it and on the mainland servers, English where the language has none.
    pub fn voice_code(self, region: Region) -> &'static str {
        match (region, self) {
            (Region::China, _) | (_, Lang::Zh | Lang::ZhTw) => "zh-cn",
            (_, Lang::Ja) => "ja-jp",
            (_, Lang::Ko) => "ko-kr",
            _ => "en-us",
        }
    }

    /// What the language calls itself, as the games' own language lists do.
    pub fn name(self) -> &'static str {
        match self {
            Lang::Zh => "简体中文",
            Lang::ZhTw => "繁體中文",
            Lang::En => "English",
            Lang::Ja => "日本語",
            Lang::Ko => "한국어",
            Lang::Fr => "Français",
            Lang::De => "Deutsch",
            Lang::Es => "Español",
            Lang::Pt => "Português",
            Lang::Ru => "Русский",
            Lang::Th => "ภาษาไทย",
            Lang::Vi => "Tiếng Việt",
            Lang::Id => "Bahasa Indonesia",
            Lang::Tr => "Türkçe",
            Lang::It => "Italiano",
        }
    }
}
