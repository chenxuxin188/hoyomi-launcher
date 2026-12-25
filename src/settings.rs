//! Persistent launcher settings (`settings.json` in the data folder).

use crate::api::Region;
use crate::util::data_dir;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

/// Whether the settings file was there when the launcher started and could
/// not be read, and is still where it was: see `Settings::save_to`.
static UNREAD: AtomicBool = AtomicBool::new(false);

/// Whether the settings did not get to their file the last time they were
/// saved: see `Settings::save_to`.
static UNSAVED: AtomicBool = AtomicBool::new(false);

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

/// The Windows language identifier of the language Windows is shown in to
/// this user (0x0409: English as in the United States).
fn system_langid() -> u16 {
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
fn first_region(langid: u16) -> Region {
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
    fn from_langid(id: u16) -> Lang {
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

/// What becomes of the downloads while a game is being played.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum WhilePlaying {
    /// They go on as they are: nothing changes for who never chose.
    #[default]
    Continue,
    /// They are held to `Settings::play_limit_mb`.
    Limit,
    /// They rest until no game is played any more.
    Pause,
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
    /// The game's files are to be read before the records in its folder
    /// are gone by, wherever that folder is on record by now: what
    /// `Settings::folders_in_doubt` says of the folder a drive went from
    /// under, said of the game, which may since have been located again
    /// under another drive letter. See `Settings::doubts`.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub files_in_doubt: bool,
    /// Before each start, the game's frame rate is set to the one its own
    /// settings menu does not offer (see `gamecfg::unlock_fps`).
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub unlock_fps: bool,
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
            files_in_doubt: false,
            unlock_fps: false,
        }
    }
}

impl GameSettings {
    /// Take over what the game's page changed. `page` is the copy the page
    /// laid out and `before` what that copy began as: of what the page
    /// edits, whatever differs between the two is taken, and nothing else.
    /// The rest is not the page's to put back: tasks and the game's
    /// sessions write it from their own threads while the page is laid out
    /// (where a moved game has arrived, the packs a task found the game to
    /// have, the play that was counted, a doubt about the files).
    pub fn take_page(&mut self, before: &GameSettings, page: GameSettings) {
        // Every field is named, so that one added later is decided on here.
        let GameSettings {
            audio_langs,
            launch_args,
            custom_resolution,
            width,
            height,
            fullscreen,
            borderless,
            playtime_secs,
            unlock_fps,
            install_path: _,
            last_played: _,
            pending_text_lang: _,
            pending_voice_lang: _,
            files_in_doubt: _,
        } = page;
        fn take<T: PartialEq>(live: &mut T, before: &T, page: T) {
            if page != *before {
                *live = page;
            }
        }
        take(&mut self.audio_langs, &before.audio_langs, audio_langs);
        take(&mut self.launch_args, &before.launch_args, launch_args);
        take(&mut self.custom_resolution, &before.custom_resolution, custom_resolution);
        take(&mut self.width, &before.width, width);
        take(&mut self.height, &before.height, height);
        take(&mut self.fullscreen, &before.fullscreen, fullscreen);
        take(&mut self.borderless, &before.borderless, borderless);
        take(&mut self.playtime_secs, &before.playtime_secs, playtime_secs);
        take(&mut self.unlock_fps, &before.unlock_fps, unlock_fps);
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
    /// It is on record in a folder that cannot be reached just now (a
    /// drive that is not plugged in): what is there is not known.
    pub unreachable: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub language: Lang,
    /// Which side of a game to show while no server of it has been chosen:
    /// the side of the server chosen last, of any game; before any was,
    /// the one `first_region` gives for the language of Windows. See
    /// `pick_server`.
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
    /// What the downloads do while a game started from the launcher runs.
    pub while_playing: WhilePlaying,
    /// MB/s, for `WhilePlaying::Limit`.
    pub play_limit_mb: f32,
    /// Memory the download pipeline may hold, in MB.
    pub mem_budget_mb: usize,
    pub minimize_on_launch: bool,
    /// Play the game's looping video as the wallpaper where it has one.
    pub video_background: bool,
    /// Closing the window keeps the launcher running behind its tray icon.
    pub close_to_tray: bool,
    /// Look for a newer launcher version by itself: at startup, and every
    /// few hours while the launcher stays open.
    pub check_updates: bool,
    /// While the window is in the tray or minimized, go on asking for new
    /// versions of the installed games and say what comes up in a
    /// notification (see `news`).
    pub notify_updates: bool,
    /// Custom install root; `None` means [`default_install_root`].
    pub install_root: Option<PathBuf>,
    /// Game folders whose own records are not to be gone by until their
    /// files have been read: the drive went from under a download into
    /// them (unplugged, a share that dropped), so that this could not be
    /// written where it belongs, in the folder. Kept here until the next
    /// task there has seen to it (see `task::TaskParams::doubt`).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub folders_in_doubt: Vec<PathBuf>,
    /// Keyed by HoYoPlay game id.
    pub games: HashMap<String, GameSettings>,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            // Until one is chosen, and saved with the rest.
            language: Lang::system(),
            // What settings that name no side have always had. The first
            // start has its own: see `load`.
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
            while_playing: WhilePlaying::Continue,
            play_limit_mb: 5.0,
            mem_budget_mb: 256,
            minimize_on_launch: true,
            video_background: true,
            close_to_tray: true,
            check_updates: true,
            notify_updates: true,
            install_root: None,
            folders_in_doubt: Vec::new(),
            games: HashMap::new(),
        }
    }
}

/// Whether two paths name the same folder, as Windows compares names:
/// whatever the case of the letters, the kind of slash, and with or without
/// one at the end.
fn same_folder(a: &Path, b: &Path) -> bool {
    let folded = |p: &Path| p.to_string_lossy().replace('/', "\\").trim_end_matches('\\').to_lowercase();
    folded(a) == folded(b)
}

/// Where games are installed unless another folder is chosen in the settings:
/// `Games` inside the launcher's own install folder, which by default is
/// `C:\Program Files\hoyoMI Launcher\Games`.
pub fn default_install_root() -> PathBuf {
    crate::setup::installed_dir()
        .unwrap_or_else(crate::setup::default_dir)
        .join("Games")
}

/// Whether a game is on the rail. `hidden`: it was taken off; `busy`: it
/// has a task on show, at work or ended and not yet looked at, or is being
/// played; `all_hidden`: every game was taken off, which is not followed.
/// A game that is busy stays within reach whatever the list says: its
/// progress, its Pause and Cancel and the reason it failed are on its page,
/// and the way to that page is its tile.
pub fn on_rail(hidden: bool, busy: bool, all_hidden: bool) -> bool {
    all_hidden || !hidden || busy
}

impl Settings {
    /// The folder new installs go under (each game in `<game>\<region>` below it).
    pub fn install_root(&self) -> PathBuf {
        self.install_root.clone().unwrap_or_else(default_install_root)
    }

    /// Take over what the settings page changed: `page` is the copy it
    /// laid out, which may be as old as a folder dialog was open. Only
    /// what that page edits is taken. The rest is written by other threads
    /// meanwhile (the folders in doubt by the tasks, the games off the
    /// rail and the game on show by the tray icon, what is kept of each
    /// game) and is not the page's to put back as it was.
    pub fn take_page(&mut self, page: Settings) {
        // Every field is named, so that one added later is decided on here.
        let Settings {
            language,
            lock_window_size,
            window_size,
            max_conns,
            adaptive,
            speed_limit_mb,
            while_playing,
            play_limit_mb,
            mem_budget_mb,
            minimize_on_launch,
            video_background,
            close_to_tray,
            check_updates,
            notify_updates,
            install_root,
            region: _,
            selected_game: _,
            servers: _,
            selected: _,
            hidden_games: _,
            window_free_size: _,
            folders_in_doubt: _,
            games: _,
        } = page;
        self.language = language;
        self.lock_window_size = lock_window_size;
        self.window_size = window_size;
        self.max_conns = max_conns;
        self.adaptive = adaptive;
        self.speed_limit_mb = speed_limit_mb;
        self.while_playing = while_playing;
        self.play_limit_mb = play_limit_mb;
        self.mem_budget_mb = mem_budget_mb;
        self.minimize_on_launch = minimize_on_launch;
        self.video_background = video_background;
        self.close_to_tray = close_to_tray;
        self.check_updates = check_updates;
        self.notify_updates = notify_updates;
        self.install_root = install_root;
    }

    /// Whether `dir` is one of `folders_in_doubt`.
    pub fn in_doubt(&self, dir: &Path) -> bool {
        self.folders_in_doubt.iter().any(|doubted| same_folder(doubted, dir))
    }

    /// Put `dir` among `folders_in_doubt`, or take it out. Returns whether
    /// that changed anything.
    pub fn set_doubt(&mut self, dir: &Path, doubt: bool) -> bool {
        let was = self.in_doubt(dir);
        if doubt && !was {
            self.folders_in_doubt.push(dir.to_path_buf());
        } else if !doubt {
            self.folders_in_doubt.retain(|doubted| !same_folder(doubted, dir));
        }
        was != doubt
    }

    /// Whether a task of the game `id` in `dir` is to read the files
    /// before it goes by the records there: the folder is in doubt, or the
    /// game is, whose folder that was when the doubt arose. The records of
    /// a folder go where it goes, and say as little of a drive that went
    /// from under a download when the drive is back under another letter
    /// and the game located there again.
    pub fn doubts(&self, id: &str, dir: &Path) -> bool {
        self.in_doubt(dir) || self.games.get(id).is_some_and(|game| game.files_in_doubt)
    }

    /// Put the game `id` and its folder `dir` in doubt, or take both out:
    /// see `doubts`. Returns whether that changed anything.
    pub fn set_doubt_of(&mut self, id: &str, dir: &Path, doubt: bool) -> bool {
        let folder = self.set_doubt(dir, doubt);
        // Not made for a game there is nothing kept about.
        let game = match self.games.get_mut(id) {
            Some(game) => std::mem::replace(&mut game.files_in_doubt, doubt) != doubt,
            None if doubt => {
                self.game(id).files_in_doubt = true;
                true
            }
            None => false,
        };
        folder || game
    }

    /// The game folder `from` has been moved to `to`, records and all: a
    /// doubt about the one is a doubt about the other from here on, and
    /// nothing is left in `from` to doubt. Returns whether that changed
    /// anything.
    pub fn carry_doubt(&mut self, from: &Path, to: &Path) -> bool {
        if !self.in_doubt(from) || same_folder(from, to) {
            return false;
        }
        self.set_doubt(to, true);
        self.set_doubt(from, false);
        true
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
    /// on, else one an install was begun on, else one it is on record on
    /// in a folder that cannot be reached, else the official one on the
    /// side chosen last for any game. Of several that qualify alike, the
    /// one on that side, then the first.
    ///
    /// A game that is there to be played always comes before one whose
    /// install was only begun: shown in its place, the latter offers to go
    /// on downloading, which reads as the launcher having lost the game.
    ///
    /// A folder that cannot be reached counts as neither: it never stands
    /// in front of a game that is known to be there, in whole or in part.
    /// It does come before a server nothing is known of, where the game
    /// would show as not installed and the folder not at all.
    pub fn pick_server(&self, key: &str, servers: &[Server<'_>]) -> Option<usize> {
        let chosen = self.servers.get(key);
        let at = |want: &dyn Fn(&Server<'_>) -> bool| servers.iter().position(want);
        let here = |s: &Server<'_>| s.region == self.region && s.official;
        at(&|s| Some(s.id) == chosen.map(String::as_str))
            .or_else(|| at(&|s| s.installed && here(s)))
            .or_else(|| at(&|s| s.installed))
            .or_else(|| at(&|s| s.started && here(s)))
            .or_else(|| at(&|s| s.started))
            .or_else(|| at(&|s| s.unreachable && here(s)))
            .or_else(|| at(&|s| s.unreachable))
            .or_else(|| at(&here))
            .or(if servers.is_empty() { None } else { Some(0) })
    }

    /// The user chose the server where the game `key` has the id `id`,
    /// which is on the side `region`.
    pub fn select_server(&mut self, key: &str, id: &str, region: Region) {
        self.servers.insert(key.to_string(), id.to_string());
        self.region = region;
    }

    /// Show the game `key`, on the server where it has the id `id`: what a
    /// notification about the game on that server opens. Back on the rail
    /// if it was taken off. No choice of a side for the games no server
    /// was chosen for: `region` stays.
    pub fn show_server(&mut self, key: &str, id: &str) {
        self.selected_game = Some(key.to_string());
        self.servers.insert(key.to_string(), id.to_string());
        self.hidden_games.remove(key);
    }

    /// The game `key` is the one on show. One that was taken off the rail
    /// is on it only for what goes on with it (see `on_rail`), and would
    /// leave it the moment that ends, another game's page taking the place
    /// of its own: an install finishes under the eyes of who watches it,
    /// and the button that starts the game is nowhere. So a game that is
    /// looked at is back on the rail for good, as one that a notification
    /// opens is (see `show_server`); one that nobody looks at leaves the
    /// rail by itself, as before. `all` are the keys of all the games: a
    /// list that hides every one of them is not followed, and is left as
    /// it is. Returns whether that changed anything.
    pub fn keep_shown<'a>(&mut self, mut all: impl Iterator<Item = &'a str>, key: &str) -> bool {
        if !self.hidden_games.contains(key) || all.all(|k| self.hidden_games.contains(k)) {
            return false;
        }
        self.hidden_games.remove(key)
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
        let (settings, unread) = Self::load_from(&Self::path(), legacy, system_langid());
        if unread {
            UNREAD.store(true, Ordering::Relaxed);
        }
        settings
    }

    /// The settings in the file at `path`, and whether a file is there that
    /// could not be read. `legacy` reads the file of the launcher's former
    /// name; `langid` is the language of Windows.
    ///
    /// Only a file that is not there makes this a first start. One that
    /// another program holds as the launcher starts (a backup, a virus
    /// scanner) is waited for, a couple of seconds at most: it has
    /// everything the user chose in it, where each game is installed
    /// included.
    fn load_from(path: &Path, legacy: impl FnOnce() -> Option<Vec<u8>>, langid: u16) -> (Self, bool) {
        let data = match crate::fsx::patiently("reading", path, || std::fs::read(path)) {
            Ok(data) => Some(data),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => legacy(),
            Err(e) => {
                // Not a first start, and nothing is known of what was
                // chosen: as the settings are without a file, on neither
                // side in particular.
                crate::note!(
                    "the settings could not be read ({}): starting with the defaults, and nothing is saved in the file's place until it has been put aside",
                    e
                );
                return (Self::default(), true);
            }
        };
        let Some(data) = data else {
            // The first start. Settings that exist are taken as they are.
            return (Self { region: first_region(langid), ..Self::default() }, false);
        };
        let (settings, whole) = Self::parse(&data);
        if !whole {
            // Part of the file could not be used and the next save will
            // write it without that part: keep what it was.
            let _ = std::fs::write(path.with_extension("json.bad"), &data);
        }
        (settings, false)
    }

    /// Keep the settings file that could not be read, as
    /// `settings.json.unread` beside it: copied if it can be read by now,
    /// moved if it can only be renamed. Returns whether it is out of harm's
    /// way: kept, or no longer there.
    fn set_aside(path: &Path) -> bool {
        let kept = path.with_extension("json.unread");
        match std::fs::copy(path, &kept).map(drop).or_else(|_| std::fs::rename(path, &kept)) {
            Ok(()) => {
                crate::note!("the settings file that could not be read is kept as {}", kept.display());
                true
            }
            Err(e) => e.kind() == std::io::ErrorKind::NotFound,
        }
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
        self.save_to(&Self::path(), &UNREAD, &UNSAVED, false);
    }

    /// Save once more if the last save did not get to the file: for the
    /// end of the run. Every save writes all the settings, so the next one
    /// puts a failed one right, and only after the last none comes. This
    /// one waits out a program that holds the file for a moment (see
    /// `fsx::patiently`): a couple of seconds at most, while the launcher
    /// is closing anyway.
    pub fn save_what_was_not(&self) {
        if UNSAVED.load(Ordering::Relaxed) {
            self.save_to(&Self::path(), &UNREAD, &UNSAVED, true);
        }
    }

    /// Write the settings to the file at `path`. `unread`: a file is there
    /// that could not be read when the launcher started. It holds settings
    /// this run knows nothing of, and these, which began as the defaults,
    /// are not to take their place for good: it is put aside first (see
    /// `set_aside`), and while it cannot be, nothing is written. Whatever
    /// holds it would be in the way of the writing as well; this only
    /// keeps a save from landing in the moment it lets go.
    ///
    /// `unsaved` is set while the file is not what these settings are:
    /// another program had it open at the moment of the save (a scanner, a
    /// backup), or the disk would not take it. In the log when that begins
    /// and when it is over, not with every save in between. `patient`:
    /// such a program is waited for, which the interface's thread never
    /// does while the window is up.
    fn save_to(&self, path: &Path, unread: &AtomicBool, unsaved: &AtomicBool, patient: bool) {
        if let Some(dir) = path.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        match self.write_to(path, unread, patient) {
            Ok(()) => {
                if unsaved.swap(false, Ordering::Relaxed) {
                    crate::note!("the settings are saved again");
                }
            }
            Err(e) => {
                if !unsaved.swap(true, Ordering::Relaxed) {
                    crate::note!("the settings could not be saved ({}): the next save writes them all, and so does closing the launcher", e);
                }
            }
        }
    }

    fn write_to(&self, path: &Path, unread: &AtomicBool, patient: bool) -> std::io::Result<()> {
        if unread.load(Ordering::Relaxed) {
            if !Self::set_aside(path) {
                return Err(std::io::Error::other("the file that could not be read is still held, and cannot be put aside"));
            }
            unread.store(false, Ordering::Relaxed);
        }
        let data = serde_json::to_vec_pretty(self)?;
        match patient {
            true => crate::util::write_atomic_patiently(path, &data),
            false => crate::util::write_atomic(path, &data),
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

    /// What the downloads are held to, in bytes per second (0: not held to
    /// anything), and whether they rest, while a game is played
    /// (`playing`) or none is. With no game played, and for who has not
    /// chosen otherwise, that is the speed limit and nothing else. While
    /// one is played and a limit was chosen for that, the lower of the two
    /// limits counts: a limit set for all the time is not lifted by a game.
    pub fn downloads_while(&self, playing: bool) -> (u64, bool) {
        let always = self.speed_limit_bytes();
        match self.while_playing {
            _ if !playing => (always, false),
            WhilePlaying::Continue => (always, false),
            WhilePlaying::Pause => (always, true),
            WhilePlaying::Limit => {
                // Never none at all: a limit of nothing would be no limit.
                let playing = ((self.play_limit_mb.max(0.0) as f64 * 1024.0 * 1024.0) as u64).max(64 * 1024);
                (if always == 0 { playing } else { always.min(playing) }, false)
            }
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
        live.last_played = Some(1_800_000_000);
        live.pending_text_lang = None;
        // The user typed a launch argument and set a resolution.
        page.launch_args = "-popupwindow".into();
        page.custom_resolution = true;
        page.width = 2560;
        page.height = 1440;
        page.fullscreen = false;
        page.borderless = true;
        live.take_page(&before, page);
        assert_eq!((live.launch_args.as_str(), live.custom_resolution, live.width, live.height, live.fullscreen, live.borderless), ("-popupwindow", true, 2560, 1440, false, true));
        assert_eq!(live.install_path, Some(PathBuf::from("D:\\Games\\Star Rail")));
        assert_eq!(live.audio_langs, ["zh-cn"]);
        assert!(live.files_in_doubt);
        assert_eq!((live.playtime_secs, live.last_played), (3700, Some(1_800_000_000)));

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
