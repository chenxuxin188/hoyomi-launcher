//! Persistent launcher settings (`settings.json` in the data folder).

use crate::api::Region;
use crate::util::data_dir;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

mod lang;
pub use lang::*;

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

/// How a game takes the screen when the launcher starts it.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum DisplayMode {
    /// As it is set in the game: nothing is said of it at the start.
    #[default]
    Game,
    Fullscreen,
    Windowed,
    /// A window without a frame.
    Borderless,
}

impl DisplayMode {
    pub const ALL: [DisplayMode; 4] = [DisplayMode::Game, DisplayMode::Fullscreen, DisplayMode::Windowed, DisplayMode::Borderless];

    /// The mode that the three choices of the launchers up to 0.10.1-beta
    /// come to, so that a game goes on starting as it did. `fullscreen`
    /// counted only with a custom resolution, and `borderless` could be
    /// chosen on top of it, which is a contradiction: fullscreen has it.
    fn of_old(custom_resolution: bool, fullscreen: bool, borderless: bool) -> Self {
        match (custom_resolution, fullscreen, borderless) {
            (true, true, _) => DisplayMode::Fullscreen,
            (_, _, true) => DisplayMode::Borderless,
            (true, false, false) => DisplayMode::Windowed,
            (false, _, false) => DisplayMode::Game,
        }
    }

    /// Give the settings of a game, as they are in the file, a display mode
    /// where they have none this version can use: none at all in a file
    /// that a launcher of up to 0.10.1-beta wrote, or one that only a later
    /// version knows, which is not to cost all that is kept of the game,
    /// its folder included. Once saved the mode is there, and what stands
    /// beside it for older launchers is not looked at again. Returns
    /// whether all that was there could be used.
    fn carry_over(game: &mut serde_json::Map<String, serde_json::Value>) -> bool {
        let stored = game.get("display_mode");
        if stored.is_some_and(|mode| DisplayMode::deserialize(mode).is_ok()) {
            return true;
        }
        let whole = stored.is_none();
        let was = |name: &str, default: bool| game.get(name).and_then(|on| on.as_bool()).unwrap_or(default);
        let mode = Self::of_old(was("custom_resolution", false), was("fullscreen", true), was("borderless", false));
        game.insert("display_mode".into(), serde_json::json!(mode));
        whole
    }
}

/// The display mode as it is written to the settings file: beside it the two
/// choices that launchers up to 0.10.1-beta know in its place, so that who
/// goes back to one of those finds a game starting as it does here, as far
/// as those can say it. Only the mode itself is read (see
/// `DisplayMode::carry_over` for a file that has none).
mod stored_mode {
    use super::DisplayMode;
    use serde::{Deserialize, Deserializer, Serialize, Serializer};

    #[derive(Serialize)]
    struct Written {
        display_mode: DisplayMode,
        fullscreen: bool,
        borderless: bool,
    }

    #[derive(Deserialize, Default)]
    #[serde(default)]
    struct Read {
        display_mode: DisplayMode,
    }

    pub fn serialize<S: Serializer>(mode: &DisplayMode, to: S) -> Result<S::Ok, S::Error> {
        // Those had fullscreen ticked from the start, for the day a
        // custom resolution is.
        let fullscreen = matches!(mode, DisplayMode::Game | DisplayMode::Fullscreen);
        Written { display_mode: *mode, fullscreen, borderless: *mode == DisplayMode::Borderless }.serialize(to)
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(from: D) -> Result<DisplayMode, D::Error> {
        Read::deserialize(from).map(|read| read.display_mode)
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
    /// How the game takes the screen when the launcher starts it. In the
    /// file beside it: what a launcher of up to 0.10.1-beta goes by, see
    /// `stored_mode`.
    #[serde(flatten, with = "stored_mode")]
    pub display_mode: DisplayMode,
    pub playtime_secs: u64,
    /// How much of the session under way was last noted, in seconds: not in
    /// `playtime_secs` until the session is over, or found cut short by the
    /// next launcher (see `app::play::note_play`).
    pub playing_secs: u64,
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
    /// settings menu does not offer (see `gamecfg::before_start`).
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
            display_mode: DisplayMode::Game,
            playtime_secs: 0,
            playing_secs: 0,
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
            display_mode,
            playtime_secs,
            unlock_fps,
            install_path: _,
            playing_secs: _,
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
        take(&mut self.display_mode, &before.display_mode, display_mode);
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
    /// Whether the card of a download shows its connections, nodes, disk
    /// speed and retries: unfolded on the card itself, and kept so.
    pub download_details: bool,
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
            download_details: false,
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

    /// The size the window is kept at, or `None` where it is free. The page
    /// offers it as one choice; the file has it in two fields, as it always
    /// had.
    pub fn window_lock(&self) -> Option<WindowSize> {
        self.lock_window_size.then_some(self.window_size)
    }

    /// Set `window_lock`. Set free, the size it was kept at stays on record,
    /// and the size it was last dragged to is not touched here either way.
    pub fn set_window_lock(&mut self, lock: Option<WindowSize>) {
        self.lock_window_size = lock.is_some();
        if let Some(size) = lock {
            self.window_size = size;
        }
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
            download_details: _,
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
        let mut whole = true;
        if let Some(Value::Object(games)) = all.get_mut("games") {
            for game in games.values_mut().filter_map(Value::as_object_mut) {
                whole &= DisplayMode::carry_over(game);
            }
        }
        if let Ok(settings) = serde_json::from_value(Value::Object(all.clone())) {
            return (settings, whole);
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
mod tests;
