//! Persistent launcher settings (`settings.json` in the data folder).

use crate::api::Region;
use crate::util::data_dir;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeSet, HashMap};
use std::path::PathBuf;

/// The sizes the window can be locked to, in points: pixels on a screen at
/// 100% scaling, and as many more as Windows scales by on others.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize, Default)]
pub enum WindowSize {
    #[default]
    #[serde(rename = "1280x720")]
    W1280,
    #[serde(rename = "1600x900")]
    W1600,
    #[serde(rename = "1920x1080")]
    W1920,
}

impl WindowSize {
    pub const ALL: [WindowSize; 3] = [WindowSize::W1280, WindowSize::W1600, WindowSize::W1920];

    pub fn points(self) -> [f32; 2] {
        match self {
            WindowSize::W1280 => [1280.0, 720.0],
            WindowSize::W1600 => [1600.0, 900.0],
            WindowSize::W1920 => [1920.0, 1080.0],
        }
    }

    /// Whether a window of this size has room in a work area of `work`
    /// points. Unknown room counts as enough.
    pub fn fits(self, work: Option<[f32; 2]>) -> bool {
        let [w, h] = self.points();
        work.is_none_or(|[room_w, room_h]| w <= room_w + 0.5 && h <= room_h + 0.5)
    }

    /// The size a window locked to this one gets where `work` is all the
    /// room there is: this size, else the largest that does fit, else all
    /// of the room (a small or heavily scaled screen).
    pub fn within(self, work: Option<[f32; 2]>) -> [f32; 2] {
        if self.fits(work) {
            return self.points();
        }
        match Self::ALL.into_iter().rev().find(|s| s.fits(work)) {
            Some(smaller) => smaller.points(),
            None => work.unwrap_or(self.points()),
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            WindowSize::W1280 => "1280 × 720",
            WindowSize::W1600 => "1600 × 900",
            WindowSize::W1920 => "1920 × 1080",
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize, Default)]
pub enum Lang {
    Zh,
    /// Also what the launcher starts in where Windows is in a language it does not have.
    #[default]
    En,
    Ja,
    Ko,
}

impl Lang {
    pub const ALL: [Lang; 4] = [Lang::Zh, Lang::En, Lang::Ja, Lang::Ko];

    /// The language Windows is shown in, where the launcher has it; English
    /// where it has not. This is what the launcher starts in the first time.
    pub fn system() -> Lang {
        #[cfg(windows)]
        {
            use windows_sys::Win32::Globalization::GetUserDefaultUILanguage;
            Self::from_langid(unsafe { GetUserDefaultUILanguage() })
        }
        #[cfg(not(windows))]
        {
            Lang::En
        }
    }

    /// `id` is a Windows language identifier: its low ten bits name the
    /// language, the rest the country or script. Every Chinese is answered
    /// with the one the launcher has, Simplified.
    fn from_langid(id: u16) -> Lang {
        match id & 0x3ff {
            0x04 => Lang::Zh,
            0x11 => Lang::Ja,
            0x12 => Lang::Ko,
            _ => Lang::En,
        }
    }

    /// The code the games and their servers know this language by.
    pub fn code(self) -> &'static str {
        match self {
            Lang::Zh => "zh-cn",
            Lang::En => "en-us",
            Lang::Ja => "ja-jp",
            Lang::Ko => "ko-kr",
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

    /// What the language calls itself.
    pub fn name(self) -> &'static str {
        match self {
            Lang::Zh => "简体中文",
            Lang::En => "English",
            Lang::Ja => "日本語",
            Lang::Ko => "한국어",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct GameSettings {
    pub install_path: Option<PathBuf>,
    pub audio_langs: Vec<String>,
    pub launch_args: String,
    pub custom_resolution: bool,
    pub width: u32,
    pub height: u32,
    pub fullscreen: bool,
    pub borderless: bool,
    pub playtime_secs: u64,
    pub last_played: Option<i64>,
    /// Game language chosen when installing, as a code such as `zh-cn`, until
    /// it has been written to the game's own settings. Those only exist once
    /// the game has run, so this may wait for the first start.
    pub pending_text_lang: Option<String>,
    pub pending_voice_lang: Option<String>,
}

impl Default for GameSettings {
    fn default() -> Self {
        Self {
            install_path: None,
            audio_langs: Vec::new(),
            launch_args: String::new(),
            custom_resolution: false,
            width: 1920,
            height: 1080,
            fullscreen: true,
            borderless: false,
            playtime_secs: 0,
            last_played: None,
            pending_text_lang: None,
            pending_voice_lang: None,
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub language: Lang,
    pub region: Region,
    /// Selected game per region (`biz`).
    pub selected: HashMap<String, String>,
    /// Games taken off the rail on the left, by HoYoPlay game id (each
    /// region has its own ids). Hidden rather than shown ones are kept, so a
    /// game that is new to the catalog appears by itself.
    pub hidden_games: BTreeSet<String>,
    /// Keep the window at `window_size`; otherwise its edges can be dragged.
    pub lock_window_size: bool,
    pub window_size: WindowSize,
    /// The size the window was last dragged to while not locked, in points.
    pub window_free_size: Option<[f32; 2]>,
    pub max_conns: usize,
    pub adaptive: bool,
    /// MB/s, 0 = unlimited.
    pub speed_limit_mb: f32,
    /// Memory the download pipeline may hold, in MB.
    pub mem_budget_mb: usize,
    pub minimize_on_launch: bool,
    /// Play the game's looping video as the wallpaper where it has one.
    pub video_background: bool,
    /// Closing the window keeps the launcher running behind its tray icon.
    pub close_to_tray: bool,
    /// Look for a newer launcher version at startup.
    pub check_updates: bool,
    /// Custom install root; `None` means [`default_install_root`].
    pub install_root: Option<PathBuf>,
    /// Keyed by HoYoPlay game id.
    pub games: HashMap<String, GameSettings>,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            // Until one is chosen, and saved with the rest.
            language: Lang::system(),
            region: Region::Global,
            selected: HashMap::new(),
            hidden_games: BTreeSet::new(),
            lock_window_size: true,
            window_size: WindowSize::W1280,
            window_free_size: None,
            max_conns: 64,
            adaptive: true,
            speed_limit_mb: 0.0,
            mem_budget_mb: 256,
            minimize_on_launch: true,
            video_background: true,
            close_to_tray: true,
            check_updates: true,
            install_root: None,
            games: HashMap::new(),
        }
    }
}

/// Where games are installed unless another folder is chosen in the settings:
/// `Games` inside the launcher's own install folder, which by default is
/// `C:\Program Files\hoyoMI Launcher\Games`.
pub fn default_install_root() -> PathBuf {
    crate::setup::installed_dir()
        .unwrap_or_else(crate::setup::default_dir)
        .join("Games")
}

impl Settings {
    /// The folder new installs go under (each game in `<game>\<region>` below it).
    pub fn install_root(&self) -> PathBuf {
        self.install_root.clone().unwrap_or_else(default_install_root)
    }

    /// Puts the game `id` on the rail or takes it off. `all` are the games of
    /// its region, whose key in [`Self::selected`] is `region`.
    pub fn set_game_shown<'a>(&mut self, region: &str, all: impl Iterator<Item = &'a str>, id: &str, show: bool) {
        // A list hiding every game of the region is not followed (they are
        // all shown), so the change starts from none of them hidden.
        let all: Vec<&str> = all.collect();
        if all.iter().all(|g| self.hidden_games.contains(*g)) {
            for g in &all {
                self.hidden_games.remove(*g);
            }
        }
        if show {
            self.hidden_games.remove(id);
            return;
        }
        // The last game on the rail stays there.
        if all.iter().filter(|g| !self.hidden_games.contains(**g)).all(|g| *g == id) {
            return;
        }
        self.hidden_games.insert(id.to_string());
        // Hiding the game being shown moves on to one that is left.
        if self.selected.get(region).is_some_and(|s| s == id) {
            self.selected.remove(region);
        }
    }

    fn path() -> PathBuf {
        data_dir().join("settings.json")
    }

    pub fn load() -> Self {
        // Settings saved under the launcher's former name are picked up on first run.
        let legacy = || {
            if std::env::var_os("HOYOMI_DATA_DIR").is_some() {
                return None;
            }
            std::fs::read(dirs::config_dir()?.join("CometLauncher").join("settings.json")).ok()
        };
        let path = Self::path();
        let Some(data) = std::fs::read(&path).ok().or_else(legacy) else {
            return Self::default();
        };
        let (settings, whole) = Self::parse(&data);
        if !whole {
            // Part of the file could not be used and the next save will
            // write it without that part: keep what it was.
            let _ = std::fs::write(path.with_extension("json.bad"), &data);
        }
        settings
    }

    /// Read settings, keeping everything that can be kept: a value this
    /// version does not know (a language or window size of a later one, a
    /// slip in editing by hand) costs that one setting, not all of them.
    /// Also says whether all of `data` was taken.
    fn parse(data: &[u8]) -> (Self, bool) {
        use serde_json::Value;
        let Ok(Value::Object(mut all)) = serde_json::from_slice::<Value>(data) else {
            return (Self::default(), false);
        };
        if let Ok(settings) = serde_json::from_value(Value::Object(all.clone())) {
            return (settings, true);
        }
        let alone = |key: &str, value: &Value| {
            let one: serde_json::Map<String, Value> = [(key.to_string(), value.clone())].into_iter().collect();
            serde_json::from_value::<Settings>(Value::Object(one)).is_ok()
        };
        // Of the games, only those whose own settings are at fault go.
        if let Some(Value::Object(games)) = all.get_mut("games") {
            games.retain(|id, game| {
                let one: serde_json::Map<String, Value> = [(id.clone(), game.clone())].into_iter().collect();
                alone("games", &Value::Object(one))
            });
        }
        all.retain(|key, value| alone(key, value));
        (serde_json::from_value(Value::Object(all)).unwrap_or_default(), false)
    }

    pub fn save(&self) {
        let path = Self::path();
        if let Some(dir) = path.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        if let Ok(data) = serde_json::to_vec_pretty(self) {
            let _ = crate::util::write_atomic(&path, &data);
        }
    }

    pub fn game(&mut self, id: &str) -> &mut GameSettings {
        self.games.entry(id.to_string()).or_default()
    }

    pub fn speed_limit_bytes(&self) -> u64 {
        if self.speed_limit_mb <= 0.0 {
            0
        } else {
            (self.speed_limit_mb as f64 * 1024.0 * 1024.0) as u64
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ALL: [&str; 3] = ["a", "b", "c"];

    fn hidden(s: &Settings) -> Vec<&str> {
        s.hidden_games.iter().map(String::as_str).collect()
    }

    #[test]
    fn games_on_the_rail() {
        let mut s = Settings::default();
        s.selected.insert("cn".into(), "b".into());
        s.set_game_shown("cn", ALL.into_iter(), "a", false);
        assert_eq!(hidden(&s), ["a"]);
        assert_eq!(s.selected.get("cn").map(String::as_str), Some("b"));
        // Hiding the game being shown lets go of it.
        s.set_game_shown("cn", ALL.into_iter(), "b", false);
        assert_eq!(hidden(&s), ["a", "b"]);
        assert_eq!(s.selected.get("cn"), None);
        // The last one stays.
        s.set_game_shown("cn", ALL.into_iter(), "c", false);
        assert_eq!(hidden(&s), ["a", "b"]);
        s.set_game_shown("cn", ALL.into_iter(), "a", true);
        assert_eq!(hidden(&s), ["b"]);
    }

    #[test]
    fn a_list_hiding_every_game_hides_none() {
        let mut s = Settings::default();
        // "x" belongs to the other region and is left alone.
        s.hidden_games = ["a", "b", "c", "x"].into_iter().map(String::from).collect();
        s.set_game_shown("cn", ALL.into_iter(), "b", false);
        assert_eq!(hidden(&s), ["b", "x"]);
    }

    #[test]
    fn language_of_the_system() {
        // zh-CN, zh-TW, zh-HK, zh-SG
        for id in [0x0804, 0x0404, 0x0c04, 0x1004] {
            assert_eq!(Lang::from_langid(id), Lang::Zh);
        }
        assert_eq!(Lang::from_langid(0x0411), Lang::Ja);
        assert_eq!(Lang::from_langid(0x0412), Lang::Ko);
        // en-US, en-GB, en-AU, and languages the launcher does not have: de-DE, fr-FR, ru-RU, es-ES, vi-VN
        for id in [0x0409, 0x0809, 0x0c09, 0x0407, 0x040c, 0x0419, 0x0c0a, 0x042a] {
            assert_eq!(Lang::from_langid(id), Lang::En);
        }
        // A new settings file starts in the system language.
        assert_eq!(Settings::default().language, Lang::system());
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
}
