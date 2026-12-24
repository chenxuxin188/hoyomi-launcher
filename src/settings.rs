//! Persistent launcher settings (`settings.json` in the data folder).

use crate::api::Region;
use crate::util::data_dir;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet, HashMap};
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

/// A server of a game, as `Settings::pick_server` sees it.
#[derive(Clone, Copy, Debug)]
pub struct Server<'a> {
    /// The id the game has there.
    pub id: &'a str,
    pub region: Region,
    /// miHoYo's own, and not one run by somebody else (Bilibili).
    pub official: bool,
    /// The game is there to be played.
    pub installed: bool,
    /// An install of it was begun and has not finished.
    pub started: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub language: Lang,
    /// Which side of a game to show while no server of it has been chosen:
    /// the side of the server chosen last, of any game. See `pick_server`.
    pub region: Region,
    /// The game being shown, by what it is called on all its servers alike
    /// (`hkrpg`, see `api::Game::key`).
    pub selected_game: Option<String>,
    /// The server chosen for each game: the game's key, and the id the game
    /// has on that server.
    pub servers: BTreeMap<String, String>,
    /// As versions up to 0.1.0-beta.6 kept the game being shown: for each
    /// of the two sides they knew, the id of the game there. Read once, see
    /// `adopt_ids`.
    pub selected: HashMap<String, String>,
    /// Games taken off the rail on the left, by key. Hidden rather than
    /// shown ones are kept, so a game that is new to the catalog appears by
    /// itself. Versions up to 0.1.0-beta.6 kept the id a game has on one
    /// server here; see `adopt_ids`.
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
            selected_game: None,
            servers: BTreeMap::new(),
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

    /// Whether the game with this key is off the rail.
    pub fn is_hidden(&self, key: &str) -> bool {
        self.hidden_games.contains(key)
    }

    /// Versions up to 0.1.0-beta.6 knew a game by the id it has on one
    /// server, of which there were two sides to switch between: a game
    /// hidden on one was back on the other, and each side had its own game
    /// being shown. `games` are the (id, key) of the servers of the games
    /// known by now: what was kept by id is kept by key from here on.
    /// Returns whether that changed anything.
    pub fn adopt_ids<'a>(&mut self, games: impl Iterator<Item = (&'a str, &'a str)>) -> bool {
        if self.hidden_games.is_empty() && self.selected.is_empty() {
            return false;
        }
        let mut changed = false;
        let shown = self.selected.get(self.region.key()).cloned();
        for (id, key) in games {
            if id != key && self.hidden_games.remove(id) {
                self.hidden_games.insert(key.to_string());
                changed = true;
            }
            if shown.as_deref() == Some(id) {
                if self.selected_game.is_none() {
                    self.selected_game = Some(key.to_string());
                }
                self.selected.clear();
                changed = true;
            }
        }
        changed
    }

    /// Puts the game `key` on the rail or takes it off. `all` are the keys
    /// of all the games.
    pub fn set_game_shown<'a>(&mut self, all: impl Iterator<Item = &'a str>, key: &str, show: bool) {
        let all: Vec<&str> = all.collect();
        // A list hiding every game is not followed (they are all shown), so
        // the change starts from none of them hidden.
        if all.iter().all(|k| self.hidden_games.contains(*k)) {
            for k in &all {
                self.hidden_games.remove(*k);
            }
        }
        if show {
            self.hidden_games.remove(key);
            return;
        }
        // The last game on the rail stays there.
        if all.iter().filter(|k| !self.hidden_games.contains(**k)).all(|k| *k == key) {
            return;
        }
        self.hidden_games.insert(key.to_string());
        // Hiding the game being shown moves on to one that is left.
        if self.selected_game.as_deref() == Some(key) {
            self.selected_game = None;
        }
    }

    /// Which of the games on the rail, given by key, to show: the one
    /// chosen, else Genshin Impact, else the first.
    pub fn pick_game<'a>(&self, keys: impl Iterator<Item = &'a str>) -> Option<usize> {
        let keys: Vec<&str> = keys.collect();
        let at = |key: &str| keys.iter().position(|k| *k == key);
        self.selected_game.as_deref().and_then(at).or_else(|| at("hk4e")).or(if keys.is_empty() { None } else { Some(0) })
    }

    pub fn select_game(&mut self, key: &str) {
        self.selected_game = Some(key.to_string());
    }

    /// Which of a game's servers to show: the one chosen for it. For a game
    /// none was chosen for (or whose is gone), one the game is installed
    /// on, else one an install was begun on, else the official one on the
    /// side chosen last for any game. Of several that qualify alike, the
    /// one on that side, then the first.
    ///
    /// A game that is there to be played always comes before one whose
    /// install was only begun: shown in its place, the latter offers to go
    /// on downloading, which reads as the launcher having lost the game.
    pub fn pick_server(&self, key: &str, servers: &[Server<'_>]) -> Option<usize> {
        let chosen = self.servers.get(key);
        let at = |want: &dyn Fn(&Server<'_>) -> bool| servers.iter().position(want);
        let here = |s: &Server<'_>| s.region == self.region && s.official;
        at(&|s| Some(s.id) == chosen.map(String::as_str))
            .or_else(|| at(&|s| s.installed && here(s)))
            .or_else(|| at(&|s| s.installed))
            .or_else(|| at(&|s| s.started && here(s)))
            .or_else(|| at(&|s| s.started))
            .or_else(|| at(&here))
            .or(if servers.is_empty() { None } else { Some(0) })
    }

    /// The user chose the server where the game `key` has the id `id`,
    /// which is on the side `region`.
    pub fn select_server(&mut self, key: &str, id: &str, region: Region) {
        self.servers.insert(key.to_string(), id.to_string());
        self.region = region;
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
    fn a_list_hiding_every_game_hides_none() {
        let mut s = Settings::default();
        // "x" is no game that is known and is left alone.
        s.hidden_games = ["hk4e", "hkrpg", "nap", "bh3", "x"].into_iter().map(String::from).collect();
        s.set_game_shown(KEYS.into_iter(), "hkrpg", false);
        assert_eq!(hidden(&s), ["hkrpg", "x"]);
    }

    #[test]
    fn the_server_of_a_game() {
        let server = |id, region, official, installed| Server { id, region, official, installed, started: false };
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
        // Several on one side: the first, until one is chosen.
        let honkai = [server("c4", cn, true, false), server("g4", global, true, false), server("g5", global, true, false)];
        s.region = global;
        assert_eq!(s.pick_server("bh3", &honkai), Some(1));
        s.select_server("bh3", "g5", global);
        assert_eq!(s.pick_server("bh3", &honkai), Some(2));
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
