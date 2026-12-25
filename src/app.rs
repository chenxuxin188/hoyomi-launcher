//! Launcher state shared between the UI thread and background work, and the
//! actions the UI can trigger.

use crate::api::{self, Api, Content, Game, GameBranch, LaunchConfig, RawCatalog, Region, Source};
use crate::gamecfg;
use crate::handover::{self, Handed, Playing};
use crate::i18n;
use crate::launch::{self, ProcessRef};
use crate::news::{self, News};
use crate::settings::{GameSettings, Lang, Settings};
use crate::sophon::engine::Tuning;
use crate::task::{self, GameTask, InstallState, Phase, TaskKind, TaskParams};
use crate::update;
use crate::util;
use parking_lot::Mutex;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

/// A game on one of its servers: something to install and play. The same
/// game on another server is another one of these, with another id.
#[derive(Clone)]
pub struct GameEntry {
    pub game: Game,
    pub branch: Option<GameBranch>,
    pub config: Option<LaunchConfig>,
    pub background: String,
    /// Looping video for the wallpaper; empty when the game has none.
    pub video: String,
    /// Logo and slogan drawn over the wallpaper; may be empty.
    pub theme: String,
    /// The launcher of miHoYo's that has it.
    pub source: Source,
    /// What tells it from the game's other servers under that launcher
    /// (`jp_official`); empty where the launcher has one.
    pub package: String,
    /// What that launcher calls the server ("JP Server"), likewise.
    pub server: String,
    /// The name the game goes by on this server, likewise.
    pub product: String,
    /// Whose news to show, as launcher and game id: its own, except for
    /// Bilibili's editions, whose launchers have none.
    pub news: (Source, String),
}

impl GameEntry {
    /// What the game is called on all its servers alike (`hkrpg`).
    pub fn key(&self) -> &str {
        self.game.key()
    }

    pub fn region(&self) -> Region {
        self.source.region()
    }

    /// Where it goes below the install root.
    pub fn folder(&self) -> PathBuf {
        install_subdir(&self.game.biz, self.source, &self.package)
    }

    /// What this server is called among the servers of its game.
    pub fn server_name(&self, lang: Lang) -> String {
        let t = |zh: &'static str, en: &'static str| i18n::tr(lang, zh, en);
        if self.source.bilibili() {
            t("B 服", "Bilibili").to_string()
        } else if self.region() == Region::China {
            t("国服", "Mainland China").to_string()
        } else if !self.server.is_empty() {
            // One of several a launcher has: as the launcher calls it.
            self.server.clone()
        } else {
            t("国际服", "Global").to_string()
        }
    }

    /// Where the game keeps its own settings.
    pub fn settings(&self) -> gamecfg::Target {
        gamecfg::Target {
            biz: self.game.biz.clone(),
            region: self.region(),
            product: self.product.clone(),
            server: self.package.clone(),
        }
    }
}

/// A game, and the servers it can be played on. Never without one.
pub struct GameGroup {
    pub key: String,
    pub servers: Vec<Arc<GameEntry>>,
}

pub struct Catalog {
    pub games: Vec<GameGroup>,
    /// The launchers that had answered in whole, afresh, when these games
    /// were put together: the versions of their games are today's. Kept
    /// with the games so that the two are never read from different moments.
    pub answered: HashSet<Source>,
}

impl Catalog {
    /// What the game with the id `id` is called where it has to be told
    /// from the same game on another server: by its name, and by the
    /// server's as well if the game has more than one.
    pub fn title_of(&self, id: &str, lang: Lang) -> Option<String> {
        let game = self.games.iter().find(|g| g.servers.iter().any(|e| e.game.id == id))?;
        let entry = game.servers.iter().find(|e| e.game.id == id)?;
        Some(match game.servers.len() {
            1 => entry.game.display.name.clone(),
            _ => format!("{} · {}", entry.game.display.name, entry.server_name(lang)),
        })
    }
}

/// What one of miHoYo's launchers said its games are, if it has.
enum SourceState {
    Loading,
    Ready(Vec<GameEntry>),
    Failed(String),
}

/// How long what the server said is taken to hold. Asked again after that,
/// the next time the window is looked at.
const FRESH: Duration = Duration::from_secs(30 * 60);
/// How soon to ask again after the server could not be reached.
const RETRY: Duration = Duration::from_secs(60);
/// How long the games are held back for a launcher that has not answered
/// yet, when nothing is known from last time: a game is not to be shown on
/// one server first and on the one chosen for it a moment later. A
/// launcher that takes longer (one that cannot be reached takes half a
/// minute to give up) is done without until it answers.
const PATIENCE: Duration = Duration::from_millis(2500);
/// How often to look for a new version of the launcher itself.
const UPDATE_EVERY: Duration = Duration::from_secs(6 * 3600);
/// How often the launcher looks around by itself, laid out or not: see
/// `Shared::watch`. As often as what the servers said is taken to hold.
const WATCH_EVERY: Duration = FRESH;

/// HOYOMI_DEBUG_WATCH=<seconds>: the launcher looks around that often
/// instead of every half hour, and for a newer launcher that often instead
/// of every six hours (testing what it does while its window is away).
fn debug_watch() -> Option<Duration> {
    let secs: f32 = std::env::var("HOYOMI_DEBUG_WATCH").ok()?.parse().ok()?;
    Some(Duration::from_secs_f32(secs.max(1.0)))
}

/// When something was last asked for, and whether it was had.
#[derive(Clone, Copy)]
struct Asked {
    at: Instant,
    ok: bool,
}

impl Asked {
    fn now(ok: bool) -> Self {
        Self { at: Instant::now(), ok }
    }

    fn due(asked: Option<&Asked>) -> bool {
        asked.is_none_or(|a| a.at.elapsed() >= if a.ok { FRESH } else { RETRY })
    }
}

/// Where answers of the launcher API are kept between runs.
fn kept(name: &str) -> PathBuf {
    // Part of the name is what a server called a game: nothing in it may
    // lead out of the folder, whatever it is.
    let name: String = name.chars().map(|c| if c.is_ascii_alphanumeric() || c == '-' || c == '_' { c } else { '_' }).collect();
    util::cache_dir().join("api").join(format!("{}.json", name))
}

fn read_kept<T: serde::de::DeserializeOwned>(name: &str) -> Option<T> {
    serde_json::from_slice(&std::fs::read(kept(name)).ok()?).ok()
}

fn keep<T: serde::Serialize>(name: &str, value: &T) {
    let path = kept(name);
    if let (Some(dir), Ok(data)) = (path.parent(), serde_json::to_vec(value)) {
        let _ = std::fs::create_dir_all(dir);
        let _ = util::write_atomic(&path, &data);
    }
}

#[derive(Clone)]
pub enum CatalogState {
    Loading,
    Ready(Arc<Catalog>),
    Failed(String),
}

/// Whether the folder a game is on record as being in was found.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Reach {
    /// It is there, whatever it holds.
    There,
    /// The drive it is on is there and the folder is not: deleted, renamed
    /// or moved away.
    Gone,
    /// The drive or share it is on is not there, or would not be read: an
    /// external or network drive that is not connected, a locked volume.
    Offline,
}

impl Reach {
    fn of(path: &Path) -> Reach {
        match std::fs::metadata(path) {
            Ok(found) if found.is_dir() => Reach::There,
            // A file by the folder's name is no folder.
            Ok(_) => Reach::Gone,
            // Windows says "not found" of a folder on a drive that is not
            // there as well: the drive is asked after by itself.
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => match path.ancestors().last() {
                Some(drive) if drive.has_root() && std::fs::metadata(drive).is_err() => Reach::Offline,
                _ => Reach::Gone,
            },
            Err(_) => Reach::Offline,
        }
    }
}

/// Whether the task on show for a game, given by kind and phase, accounts
/// for the game's folder not having been found (`reach`). One that is at
/// work may have yet to make the folder. So has an install that ended
/// before it made one (no leave to write there, stopped at once): that
/// folder never was, and is no folder gone missing. Any other task that has
/// ended leaves a folder that is not found as what it is: a drive that
/// dropped under an update is why the update failed, and the game's page
/// has to say so and offer nothing that would work on the folder.
pub fn accounts_for(task: Option<(TaskKind, Phase)>, reach: Reach) -> bool {
    task.is_some_and(|(kind, phase)| !phase.is_final() || (kind == TaskKind::Install && reach == Reach::Gone))
}

/// What the log is to say of a look at a game's folder.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum FolderNote {
    /// The folder on record was not found.
    Missing,
    /// It is there again, after a look that did not find it.
    Back,
}

/// What to note of a look at the folder of the game `id`: how it was found
/// the time before (`was`) and now (`is`), `None` for no folder on record.
/// `installing`: an install of the game is at work, which may have yet to
/// make its folder; a folder chosen a moment ago is not one that has gone
/// missing, and whoever reads the log for a folder that has is not to be
/// pointed at it. `noted` are the games whose folder was noted as missing
/// and has not been found since: only those are noted as back.
fn folder_note(noted: &mut HashSet<String>, id: &str, was: Option<Reach>, is: Option<Reach>, installing: bool) -> Option<FolderNote> {
    match is {
        // Forgotten: nothing is left to come back.
        None => {
            noted.remove(id);
            None
        }
        Some(Reach::There) => noted.remove(id).then_some(FolderNote::Back),
        // Only a folder that may be yet to be made is excused: a drive that
        // drops under an install is as much gone missing as any other.
        Some(Reach::Gone) if installing => None,
        Some(_) if was == is => None,
        Some(_) => {
            noted.insert(id.to_string());
            Some(FolderNote::Missing)
        }
    }
}

/// Whether the folder that was read at `read` for a game and found to hold
/// nothing may be forgotten now, on behalf of the install `ended` (`None`:
/// one that was never started here). The reading can have taken long, on a
/// share that has dropped, and the user has not waited: not if another
/// folder is on record by now (`on_record`), and not if another task is on
/// show for the game (`on_show`), which is at work in the folder or will
/// see to it when it is dismissed in turn.
fn may_forget(on_record: Option<&Path>, read: &Path, on_show: Option<&Arc<GameTask>>, ended: Option<&Arc<GameTask>>) -> bool {
    let same_task = match (on_show, ended) {
        (None, _) => true,
        (Some(shown), Some(ended)) => Arc::ptr_eq(shown, ended),
        (Some(_), None) => false,
    };
    on_record == Some(read) && same_task
}

/// How a game stands on one of its servers, as far as choosing among them
/// and naming them goes.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Standing {
    /// Nothing of it is on record.
    Absent,
    /// It is there to be played.
    Installed,
    /// An install of it was begun, or files of it were located.
    Begun,
    /// It is on record in a folder that cannot be reached: what is in it,
    /// if anything, is not known.
    Unreachable,
}

/// What is known of the folder a game is on record as being in.
pub struct InstallInfo {
    pub path: PathBuf,
    pub reach: Reach,
    /// The launcher's own record in the folder. `None` in a folder that
    /// could not be reached, as in one that has no record.
    pub state: Option<InstallState>,
    pub has_exe: bool,
}

/// What puts the user's choices for an install into the game's settings:
/// see `Shared::start_install`.
type Chosen<'a> = Box<dyn FnOnce(&mut GameSettings) + 'a>;

/// Where the sizes of a game's packages are put once they are known: the
/// install dialog waits on it.
pub type SizesSlot = Arc<Mutex<Option<Result<Vec<PackageSize>, String>>>>;

impl InstallInfo {
    /// Look at the folder `path`. `exe` is the game's program by the name
    /// the server gives it: it is looked for inside the folder only. A
    /// record another program holds for a moment is waited for, so this is
    /// for threads behind the interface.
    pub fn read(path: PathBuf, exe: Option<&str>) -> Self {
        Self::look(path, exe, true)
    }

    /// `read` for the thread the interface is drawn on, which must not
    /// wait: a record that is not read at the first try makes the folder
    /// one that could not be reached (`Reach::Offline`), which loses
    /// nothing, and the next look behind the interface puts it right.
    pub fn read_at_once(path: PathBuf, exe: Option<&str>) -> Self {
        Self::look(path, exe, false)
    }

    fn look(path: PathBuf, exe: Option<&str>, patient: bool) -> Self {
        let unreachable = |path, reach| Self { path, reach, state: None, has_exe: false };
        let reach = Reach::of(&path);
        if reach != Reach::There {
            return unreachable(path, reach);
        }
        let record = if patient { InstallState::read(&path) } else { InstallState::read_once(&path) };
        match record {
            Ok(state) => {
                let has_exe = exe.and_then(|exe| util::safe_join(&path, exe)).is_some_and(|exe| exe.is_file());
                Self { path, reach, state, has_exe }
            }
            // The folder is there and will not say what is in it.
            Err(_) => unreachable(path, Reach::Offline),
        }
    }

    /// Whether the folder was found and read. Of one that was not, nothing
    /// is known: it may hold the whole game.
    pub fn reachable(&self) -> bool {
        self.reach == Reach::There
    }

    /// Whether it is known that no game is there: the folder is gone from
    /// a drive that is there, or holds neither a record of the launcher's
    /// nor the game's program. Nothing is lost by forgetting such a folder.
    pub fn holds_nothing(&self) -> bool {
        match self.reach {
            Reach::There => self.state.is_none() && !self.has_exe,
            Reach::Gone => true,
            Reach::Offline => false,
        }
    }

    /// How the game stands here. `excused`: the task on show for the game
    /// accounts for the folder not having been found (see `accounts_for`).
    pub fn standing(&self, excused: bool) -> Standing {
        if self.complete() {
            Standing::Installed
        } else if self.reachable() || excused {
            Standing::Begun
        } else {
            Standing::Unreachable
        }
    }

    /// Whether a version of the game is there in full, rather than an
    /// install of it having only been begun.
    pub fn complete(&self) -> bool {
        self.state.as_ref().is_some_and(|s| !s.tag.is_empty())
    }

    /// Whether this is a first install that never finished: nothing of the
    /// game was ever whole here. (An update that was cut short is not one:
    /// to give that up would be to uninstall the game.)
    pub fn never_finished(&self) -> bool {
        self.state.as_ref().is_some_and(|s| s.tag.is_empty())
    }
}

/// Size of one downloadable category, for the install dialog.
#[derive(Clone)]
pub struct PackageSize {
    pub field: String,
    pub download: u64,
    pub installed: u64,
}

/// The interface, as background work sees it: something to ask for a
/// repaint. There is none while the window is away behind the tray icon,
/// and the asking then does nothing.
#[derive(Clone, Default)]
pub struct UiHandle(Arc<Mutex<Option<egui::Context>>>);

impl UiHandle {
    pub fn set(&self, ctx: Option<egui::Context>) {
        *self.0.lock() = ctx;
    }

    pub fn request_repaint(&self) {
        if let Some(ctx) = self.0.lock().as_ref() {
            ctx.request_repaint();
        }
    }

    pub fn send_viewport_cmd(&self, command: egui::ViewportCommand) {
        if let Some(ctx) = self.0.lock().as_ref() {
            ctx.send_viewport_cmd(command);
        }
    }
}

pub struct Shared {
    pub api: Api,
    pub rt: tokio::runtime::Handle,
    pub ctx: UiHandle,
    pub settings: Mutex<Settings>,
    /// When the settings were last changed without being saved: see
    /// `settings_changed`.
    settings_dirty: Mutex<Option<Instant>>,
    pub tuning: Arc<Tuning>,
    /// The games, each with its servers: what `sources` say, put together.
    /// `None` until they have been asked.
    pub catalog: Mutex<Option<CatalogState>>,
    sources: Mutex<HashMap<Source, SourceState>>,
    /// Per game id; `None` while loading.
    pub contents: Mutex<HashMap<String, Option<Arc<Content>>>>,
    catalogs_asked: Mutex<HashMap<Source, Asked>>,
    /// When the launchers were first asked: see `PATIENCE`.
    catalogs_since: Mutex<Option<Instant>>,
    contents_asked: Mutex<HashMap<String, Asked>>,
    update_asked: Mutex<Option<Instant>>,
    /// Counts the times everything loaded was dropped (the language
    /// changed): an answer to a question from before is not put on show.
    generation: AtomicU64,
    pub installs: Mutex<HashMap<String, Arc<InstallInfo>>>,
    /// Numbers the looks taken at game folders, and for each game the
    /// number of the one `installs` has it from: see `refresh_install`.
    install_looks: AtomicU64,
    installs_from: Mutex<HashMap<String, u64>>,
    /// Whether a look the interface asked for by itself is under way:
    /// see `recheck_install`.
    rechecking: AtomicBool,
    /// The games whose folder the log has down as not found, and not as
    /// found again since: see `folder_note`.
    missing_noted: Mutex<HashSet<String>>,
    pub tasks: Mutex<HashMap<String, Arc<GameTask>>>,
    /// The games being played: see `Session`.
    pub running: Mutex<HashMap<String, Session>>,
    /// Games being uninstalled: nothing else is started on them meanwhile.
    uninstalling: Mutex<HashSet<String>>,
    /// A passing notice, and when it was first on show: its time runs from
    /// then, so one raised while the window was away is not missed.
    pub toast: Mutex<Option<(String, Option<Instant>)>>,
    /// Launcher self-update.
    pub update: Mutex<update::State>,
    /// The tasks a launcher before this one left to be gone on with (see
    /// `handover`) that have not been started yet, and when they were read.
    handed: Mutex<Option<(Vec<Waiting>, Instant)>>,
    /// The launchers that have said in full what they have since they were
    /// first asked in this run: until then the games are as they were kept
    /// from the last run, and their versions may be older than what the
    /// launcher before this one knew (see `handover::verdict`).
    answered: Mutex<HashSet<Source>>,
    /// Whether nobody can be looking at the launcher: its window is away
    /// behind the tray icon, or minimized. What comes up meanwhile is told
    /// by the tray icon: see `tell_news`.
    away: AtomicBool,
    /// What the user has been told of already (see `news`); read from the
    /// data folder the first time there is something to tell.
    told: Mutex<Option<news::Told>>,
    /// Where the window is to open when it next lays itself out: what a
    /// click on a notification asks for.
    pub wanted: Mutex<Option<Wanted>>,
    /// Whether the launchers did not answer the last time they were asked
    /// with the window away: see `ask_versions`.
    deaf: AtomicBool,
    /// Whether the launcher has begun to shut down. Tasks that stop from
    /// then on were stopped by that, and what becomes of them is not the
    /// interface's to decide any more: see `acknowledge_tasks`.
    closing: AtomicBool,
}

/// A place in the interface to go to.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Wanted {
    /// The home page of the game being shown.
    Home,
    /// The launcher's own update, in its settings.
    Update,
}

/// A game being played.
#[derive(Clone, Copy, Debug)]
pub struct Session {
    /// From when its play is counted, by whoever takes the game out of
    /// `Shared::running` (see `end_session`).
    pub since: Instant,
    /// The game's process, once it has started and where Windows says
    /// which it is: what a launcher started in this one's place finds the
    /// game by (see `handover`).
    pub process: Option<ProcessRef>,
}

/// A task left by the launcher before this one that has not been started.
struct Waiting {
    task: Handed,
    /// Whether the log has it down as waiting for its game's launcher.
    said: bool,
}

/// Take the play session of the game `id` out of those under way, if it is
/// still among them, and say how many seconds it had lasted at `now`.
/// Whoever takes a session counts it, and it can be taken once: the thread
/// that waits for the game when the game exits, or the launcher when it
/// shuts down before that, never both.
fn end_session(running: &mut HashMap<String, Session>, id: &str, now: Instant) -> Option<u64> {
    running.remove(id).map(|session| now.saturating_duration_since(session.since).as_secs())
}

/// Where the clock stands of a game that the launcher before this one left
/// running. `since`: from when its play is still to be counted, in seconds
/// since 1970 (what came before, that launcher counted as it went); `now`:
/// the same clock at the moment `at`. The seconds between the two launchers
/// are played like the rest, and counted. Never from before `since`, and
/// with a clock that has been set back since, from `at`.
fn resumed_clock(since: i64, now: i64, at: Instant) -> Instant {
    let ago = now.saturating_sub(since).clamp(0, handover::FRESH_SECS) as u64;
    at.checked_sub(Duration::from_secs(ago)).unwrap_or(at)
}

/// Count `secs` of play towards the game `id`, last played at `when`.
fn count_play(settings: &mut Settings, id: &str, secs: u64, when: i64) {
    let game = settings.game(id);
    game.playtime_secs = game.playtime_secs.saturating_add(secs);
    game.last_played = Some(when);
}

/// What becomes of a task when the interface looks at it: whether the user
/// is told now how it ended, and whether it is taken off show. `told`: the
/// user has been told before. `at_home`: the home page of its game is the
/// page on show. `closing`: the launcher has begun to shut down.
fn acknowledge(phase: Phase, told: bool, at_home: bool, closing: bool) -> (bool, bool) {
    match phase {
        // Stopped by the shutdown, or soon to be gone with the launcher
        // either way. It stays as it is: to dismiss an install that was
        // stopped is to forget its folder, and one that is handed on to the
        // launcher started next goes on in that folder (`wind_down` sees
        // to the others).
        _ if closing => (false, false),
        // Told on whatever page is open. It stays as a mark on its game
        // on the rail until that game's page has been looked at.
        Phase::Done => (!told, at_home),
        // The home page of its game says why, in full, and keeps saying
        // it until the user dismisses it: elsewhere a notice points there.
        Phase::Failed => (!told && !at_home, false),
        // Stopped by the user, who knows.
        Phase::Cancelled => (false, true),
        _ => (false, false),
    }
}

/// Whether a task is an install that ended without having finished: one
/// that may have put nothing in the folder chosen for it (see
/// `Shared::forget_empty_install`).
fn came_to_nothing(task: &GameTask) -> bool {
    task.kind == TaskKind::Install && matches!(task.phase(), Phase::Failed | Phase::Cancelled)
}

/// The launchers in the order their servers are offered in: the nearest
/// to the reader of the interface's language first.
fn sources_in_order(lang: Lang) -> [Source; 5] {
    use Source::*;
    match lang {
        Lang::Zh => [China, BiliGenshin, BiliStarRail, BiliZenless, Global],
        _ => [Global, China, BiliGenshin, BiliStarRail, BiliZenless],
    }
}

/// Official Simplified Chinese game names. The Global launcher API answers
/// "Genshin Impact" and "Honkai Impact 3rd" whatever language is requested, so
/// names it leaves in English are filled in from here.
fn zh_name(biz: &str) -> Option<&'static str> {
    match biz.split('_').next()? {
        "hk4e" => Some("原神"),
        "bh3" => Some("崩坏3"),
        "hkrpg" => Some("崩坏：星穹铁道"),
        "nap" => Some("绝区零"),
        _ => None,
    }
}

/// Where a game goes below the install root: `<game>\<server>`, for example
/// `Genshin Impact\Global`. The names do not follow the UI language, so the
/// folder stays the same whichever language the launcher is in. `package`
/// tells the servers one launcher has of a game apart; empty for one.
pub fn install_subdir(biz: &str, source: Source, package: &str) -> PathBuf {
    let key = biz.split('_').next().unwrap_or(biz);
    let game = match key {
        "hk4e" => "Genshin Impact",
        "hkrpg" => "Honkai Star Rail",
        "nap" => "Zenless Zone Zero",
        "bh3" => "Honkai Impact 3rd",
        "hyg" => "Petit Planet",
        "abc" => "Honkai Nexus Anima",
        other => other,
    };
    let server = match (source, package) {
        (s, _) if s.bilibili() => "Bilibili",
        (Source::China, _) => "China",
        // Where the first of them was put before the others were offered.
        (_, "" | "glb_official") => "Global",
        (_, "jp_official") => "Japan",
        (_, "kr_official") => "Korea",
        (_, "overseas_official") => "Southeast Asia",
        (_, "asia_official") => "Traditional Chinese",
        (_, other) if util::plain_name(other, 64) => other,
        _ => "Global",
    };
    PathBuf::from(game).join(server)
}

impl Shared {
    pub fn new(api: Api, rt: tokio::runtime::Handle) -> Arc<Self> {
        let settings = Settings::load();
        let tuning = Arc::new(Tuning::new(
            settings.max_conns,
            settings.adaptive,
            settings.speed_limit_bytes(),
        ));
        Arc::new(Self {
            api,
            rt,
            ctx: UiHandle::default(),
            settings: Mutex::new(settings),
            settings_dirty: Mutex::new(None),
            tuning,
            catalog: Mutex::new(None),
            sources: Mutex::new(HashMap::new()),
            contents: Mutex::new(HashMap::new()),
            catalogs_asked: Mutex::new(HashMap::new()),
            catalogs_since: Mutex::new(None),
            contents_asked: Mutex::new(HashMap::new()),
            update_asked: Mutex::new(None),
            generation: AtomicU64::new(0),
            installs: Mutex::new(HashMap::new()),
            install_looks: AtomicU64::new(0),
            installs_from: Mutex::new(HashMap::new()),
            rechecking: AtomicBool::new(false),
            missing_noted: Mutex::new(HashSet::new()),
            tasks: Mutex::new(HashMap::new()),
            running: Mutex::new(HashMap::new()),
            uninstalling: Mutex::new(Default::default()),
            toast: Mutex::new(None),
            update: Mutex::new(update::State::Idle),
            handed: Mutex::new(None),
            answered: Mutex::new(HashSet::new()),
            away: AtomicBool::new(false),
            told: Mutex::new(None),
            wanted: Mutex::new(None),
            deaf: AtomicBool::new(false),
            closing: AtomicBool::new(false),
        })
    }

    /// Stop every running task and wait (up to `timeout`) until they have
    /// wound down, so the resume journals are flushed before the process ends.
    pub fn shutdown(&self, timeout: Duration) {
        self.closing.store(true, Ordering::SeqCst);
        self.count_sessions();
        self.wind_down(timeout, &[]);
    }

    /// `shutdown` for a launcher that ends to make way for a newer one,
    /// which is about to start: the tasks at work are left for that one to
    /// go on with, and the games being played for it to wait for (see
    /// `handover`).
    pub fn shutdown_handing_over(&self, timeout: Duration) {
        // Said before the tasks are looked at, and so before any of them
        // is stopped: see `acknowledge_tasks`. A task that is handed on was
        // at work when this was said, and whatever the interface finds
        // ended from here on is not its to dismiss.
        self.closing.store(true, Ordering::SeqCst);
        let tasks = {
            let tasks = self.tasks.lock();
            handover::to_hand_over(tasks.values().map(|t| (t.game_id.as_str(), t.kind, t.version.as_str(), t.phase(), t.is_paused())))
        };
        for task in &tasks {
            crate::note!("{:?} of {} towards {} is left for the next launcher to go on with", task.kind, task.game_id, task.version);
        }
        let playing = self.count_sessions();
        for game in &playing {
            crate::note!("{} goes on running (process {}): left for the next launcher to wait for", game.game_id, game.process.pid);
        }
        let left = handover::Left { tasks, playing };
        handover::leave(&left);
        self.wind_down(timeout, &left.tasks);
    }

    /// Count the play time of the games still being played, as the
    /// launcher goes: the thread that waits for each to exit ends with the
    /// launcher, and the session would count for nothing. Returns them as
    /// they are left to a launcher started in this one's place: those whose
    /// process is known, each with its clock set going anew at this moment.
    fn count_sessions(&self) -> Vec<Playing> {
        let (now, when) = (Instant::now(), util::now_unix());
        let playing: Vec<(String, Option<ProcessRef>)> = self.running.lock().iter().map(|(id, session)| (id.clone(), session.process)).collect();
        let mut left = Vec::new();
        for (id, process) in playing {
            let Some(secs) = end_session(&mut self.running.lock(), &id, now) else { continue };
            crate::note!("{} is still running: {} s of play counted as the launcher goes", id, secs);
            let mut s = self.settings.lock();
            count_play(&mut s, &id, secs, when);
            s.save();
            if let Some(process) = process {
                left.push(Playing { game_id: id, process, since: when });
            }
        }
        left
    }

    /// What every shutdown ends with: the tasks are stopped and waited
    /// for. Whoever calls this has said that the launcher is closing.
    /// `handed`: the tasks that the launcher started next will go on with.
    fn wind_down(&self, timeout: Duration, handed: &[Handed]) {
        self.flush_settings(true);
        // Before the tasks are stopped: none of them is to keep Windows
        // awake from here on, however long it takes to wind down.
        crate::awake::end();
        let tasks: Vec<Arc<GameTask>> = self.tasks.lock().values().cloned().collect();
        for t in &tasks {
            t.cancel();
        }
        let deadline = Instant::now() + timeout;
        while tasks.iter().any(|t| !t.phase().is_final()) && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(50));
        }
        // Nobody is left to dismiss the ones that came to nothing. Not
        // one that is handed on: its folder is where it will go on, and
        // is forgotten by whoever finds that it does not (`resume_handed`).
        for t in tasks.iter().filter(|t| !handed.iter().any(|h| h.game_id == t.game_id)) {
            self.forget_empty_install(t);
        }
    }

    /// The settings have changed and want saving, shortly: a slider being
    /// dragged or a field being typed in changes them many times a second,
    /// and one write when that has stopped is enough.
    pub fn settings_changed(&self) {
        *self.settings_dirty.lock() = Some(Instant::now());
        self.ctx.request_repaint();
    }

    /// Save settings that are waiting to be: those left alone for a moment,
    /// or with `now` any. Returns whether some are still waiting.
    pub fn flush_settings(&self, now: bool) -> bool {
        let mut dirty = self.settings_dirty.lock();
        match *dirty {
            Some(since) if now || since.elapsed() >= Duration::from_millis(500) => {
                *dirty = None;
                drop(dirty);
                self.settings.lock().save();
                false
            }
            Some(_) => true,
            None => false,
        }
    }

    /// Exit and start the launcher again (after it has replaced its own
    /// exe). The downloads under way go on in the one started.
    pub fn restart(&self) -> ! {
        self.flush_settings(true);
        crate::tray::remove();
        self.shutdown_handing_over(Duration::from_secs(3));
        crate::instance::release();
        if let Ok(exe) = std::env::current_exe() {
            let args: Vec<String> = std::env::args().skip(1).collect();
            // What a test asked of this run is not asked of the next again.
            std::env::remove_var("HOYOMI_DEBUG_ACTION");
            let _ = crate::setup::launch(&exe, &args);
        }
        std::process::exit(0)
    }

    /// Read what a launcher that ended to make way for this one left to
    /// be gone on with. Once, at the start. The games that were being
    /// played count as running from here on, as far as they still are; the
    /// tasks are started when the games are known (`resume_handed`).
    pub fn take_over(self: &Arc<Self>) {
        let left = handover::take();
        for game in left.playing {
            self.rejoin_game(game);
        }
        if left.tasks.is_empty() {
            return;
        }
        for task in &left.tasks {
            crate::note!("to go on with, from the launcher before this one: {:?} of {} towards {}", task.kind, task.game_id, task.version);
        }
        let waiting = left.tasks.into_iter().map(|task| Waiting { task, said: false }).collect();
        *self.handed.lock() = Some((waiting, Instant::now()));
    }

    /// Wait for a game that the launcher before this one left running, as
    /// that one did: the game counts as running until its process is gone,
    /// and the play time from where that launcher stopped counting is
    /// counted then. A process that is gone, or is not the one that was
    /// noted, is no game running.
    fn rejoin_game(self: &Arc<Self>, game: Playing) {
        let Playing { game_id: id, process, since } = game;
        let Some(found) = launch::rejoin(process) else {
            crate::note!("{} was left running by the launcher before this one and is not found any more (process {}): it counts as not running", id, process.pid);
            return;
        };
        let session = Session { since: resumed_clock(since, util::now_unix(), Instant::now()), process: Some(process) };
        crate::note!("{} is still running (process {}): waited for again, {} s after the launcher before this one stopped counting", id, process.pid, session.since.elapsed().as_secs());
        self.running.lock().insert(id.clone(), session);
        let me = self.clone();
        std::thread::spawn(move || {
            found.wait();
            me.session_over(&id, None, Ok(()));
        });
    }

    /// Start the tasks a launcher before this one left, as far as their
    /// games are known by now: called each time the launchers' answers have
    /// been put together. A task is started if the launcher has its game
    /// at the version the task was working towards and the game still calls
    /// for it, and dropped if not (`handover::verdict`). One whose game no
    /// launcher has named, or whose version is not the one that was kept
    /// from the last run, waits for the launchers still to answer, a few
    /// minutes at most.
    fn resume_handed(self: &Arc<Self>) {
        // Held throughout: the launchers answer one right after the other,
        // and a task that waits for the second is not to be missed by it.
        let mut handed = self.handed.lock();
        let Some((waiting, since)) = handed.take() else { return };
        let expired = since.elapsed() > Duration::from_secs(handover::FRESH_SECS as u64);
        let mut later = Vec::new();
        for Waiting { task, said } in waiting {
            let id = task.game_id.as_str();
            let why_not = match self.entry_heard(id) {
                _ if expired => "it was left too long ago",
                None => {
                    later.push(Waiting { task, said });
                    continue;
                }
                Some((entry, fresh)) => {
                    let info = self.installs.lock().get(id).cloned();
                    let branch = entry.branch.as_ref();
                    let main = branch.and_then(|b| b.main.as_ref()).map(|b| b.tag.as_str());
                    let pre = branch.and_then(|b| b.pre_download.as_ref()).map(|b| b.tag.as_str());
                    let named = if task.kind == TaskKind::Preload { pre } else { main };
                    match handover::verdict(&task.version, named, fresh, || handover::still_wanted(task.kind, info.as_deref(), main, pre)) {
                        handover::Verdict::Start => {
                            crate::note!("going on with {:?} of {} ({}) towards {}, begun before the launcher was updated", task.kind, entry.game.biz, id, task.version);
                            self.start_task(&entry, task.kind);
                            continue;
                        }
                        handover::Verdict::Wait => {
                            if !said {
                                let kept = named.unwrap_or("none");
                                crate::note!("{:?} of {} was working towards {} and what was kept of its server names {}: it waits for the server to say", task.kind, id, task.version, kept);
                            }
                            later.push(Waiting { task, said: true });
                            continue;
                        }
                        handover::Verdict::Drop(why) => why,
                    }
                }
            };
            crate::note!("{:?} of {} towards {} is not gone on with: {}", task.kind, id, task.version, why_not);
            // An install that had put nothing in its folder when it was
            // stopped was not forgotten then, so as to go on there.
            if task.kind == TaskKind::Install {
                self.forget_if_empty(id, None);
            }
        }
        if !later.is_empty() {
            *handed = Some((later, since));
        }
    }

    /// Whether it is time to look for a new version of the launcher: that
    /// was last done long enough ago, and nothing is being done about one.
    fn update_check_due(&self) -> bool {
        let every = debug_watch().unwrap_or(UPDATE_EVERY);
        let due = self.update_asked.lock().is_none_or(|at| at.elapsed() >= every);
        let idle = matches!(*self.update.lock(), update::State::Idle | update::State::UpToDate | update::State::Failed(_));
        due && idle && self.settings.lock().check_updates
    }

    /// Look for a new version of the launcher if that was last done long
    /// enough ago: one that stays open for days still hears of updates.
    pub fn check_update_if_due(self: &Arc<Self>) {
        if self.update_check_due() {
            self.check_update();
        }
    }

    pub fn check_update(self: &Arc<Self>) {
        if !self.begin_update_check() {
            return;
        }
        let me = self.clone();
        self.rt.spawn(async move {
            me.finish_update_check().await;
            // Found while the window is away: told by the tray icon.
            if me.away.load(Ordering::Relaxed) {
                me.tell_news();
                crate::shell::trim_memory();
            }
        });
    }

    /// Put on show that a new version of the launcher is being looked for.
    /// Returns whether it is to be: not while it is being looked for
    /// already, or downloaded. Whoever is told yes goes on with
    /// `finish_update_check`.
    fn begin_update_check(&self) -> bool {
        *self.update_asked.lock() = Some(Instant::now());
        let mut state = self.update.lock();
        if matches!(*state, update::State::Checking | update::State::Downloading(..)) {
            return false;
        }
        *state = update::State::Checking;
        true
    }

    /// Look for a new version of the launcher and put on show what was
    /// found. Telling of it while the window is away is left to the caller.
    async fn finish_update_check(&self) {
        let next = match update::check().await {
            Ok(Some(release)) => {
                crate::note!("launcher {} is available", release.version);
                update::State::Available(release)
            }
            Ok(None) => update::State::UpToDate,
            Err(e) => {
                crate::note!("could not look for a newer launcher: {:#}", e);
                update::State::Failed(format!("{:#}", e))
            }
        };
        *self.update.lock() = next;
        self.ctx.request_repaint();
    }

    /// The window has gone behind the tray icon or has been minimized
    /// (`true`), or is there to be looked at again.
    pub fn set_away(&self, away: bool) {
        self.away.store(away, Ordering::Relaxed);
    }

    /// Look around every half hour for as long as the launcher runs,
    /// whether or not it has a window: see `look_around`. One timer that
    /// sleeps in between; nothing is drawn or loaded for it.
    pub fn watch(self: &Arc<Self>) {
        let every = debug_watch().unwrap_or(WATCH_EVERY);
        let me = self.clone();
        self.rt.spawn(async move {
            loop {
                tokio::time::sleep(every).await;
                me.look_around().await;
            }
        });
    }

    /// See what is new. A window that is there does that itself whenever
    /// it is laid out, which one that nobody touches is not: it is asked to
    /// lay itself out. With the window away, the launchers that have a game
    /// installed are asked for the versions they have now, and for a newer
    /// launcher when that is due, and what has come up is told by the tray
    /// icon (see `news`): once both have answered, so that one look makes
    /// one notification and not two, of which the second would take the
    /// place of the first.
    async fn look_around(self: &Arc<Self>) {
        if !self.away.load(Ordering::Relaxed) {
            self.ctx.request_repaint();
            return;
        }
        let launcher = async {
            if self.update_check_due() && self.begin_update_check() {
                self.finish_update_check().await;
            }
        };
        let games = async {
            if self.settings.lock().notify_updates {
                self.ask_versions().await;
            }
        };
        tokio::join!(launcher, games);
        self.tell_news();
        // Behind the tray icon the launcher is to weigh next to nothing:
        // what the asking took is given back.
        crate::shell::trim_memory();
    }

    /// Ask each launcher that has a game installed which versions it has
    /// now: one small request each, where asking for everything about its
    /// games takes four. The game folders are not read again for it: a disk
    /// that has gone to sleep is left asleep.
    async fn ask_versions(self: &Arc<Self>) {
        let catalog = match &*self.catalog.lock() {
            Some(CatalogState::Ready(catalog)) => catalog.clone(),
            _ => return,
        };
        let installed: Vec<String> = self.installs.lock().iter().filter(|(_, i)| i.complete()).map(|(id, _)| id.clone()).collect();
        let generation = self.generation.load(Ordering::Relaxed);
        let mut heard = false;
        let mut failed = None;
        for source in Source::ALL {
            let has = |e: &Arc<GameEntry>| e.source == source && installed.contains(&e.game.id);
            if !catalog.games.iter().flat_map(|g| g.servers.iter()).any(has) {
                continue;
            }
            match self.api.branches(source).await {
                Ok(branches) => heard |= self.heard_versions(generation, |e| branches.iter().find(|b| b.game.id == e.game.id).cloned()),
                Err(e) => failed = Some(e),
            }
        }
        // In the log when it changes, not every half hour of a day offline.
        if self.deaf.swap(failed.is_some(), Ordering::Relaxed) != failed.is_some() {
            match &failed {
                None => crate::note!("the versions of the games can be asked for again"),
                Some(e) => crate::note!("the versions of the games could not be asked for while the window is away: {:#}", e),
            }
        }
        // HOYOMI_DEBUG_VERSIONS=<game id>=<version>[+<pre-download>],...:
        // as if the server had said so of these games (testing what is
        // announced, whatever the servers have at the moment).
        if let Ok(pretended) = std::env::var("HOYOMI_DEBUG_VERSIONS") {
            let said: Vec<(&str, &str, Option<&str>)> = pretended
                .split(',')
                .filter_map(|one| one.split_once('='))
                .map(|(id, versions)| match versions.split_once('+') {
                    Some((main, pre)) => (id, main, Some(pre)),
                    None => (id, versions, None),
                })
                .collect();
            heard |= self.heard_versions(generation, |e| {
                let (_, main, pre) = said.iter().find(|(id, ..)| *id == e.game.id)?;
                let mut branch = e.branch.clone().unwrap_or_default();
                let named = |tag: &str| api::Branch { tag: tag.to_string(), ..branch.main.clone().unwrap_or_default() };
                branch.pre_download = pre.map(named);
                branch.main = Some(named(main));
                Some(branch)
            });
        }
        if heard {
            // The window finds the games as they are now when it comes back.
            let lang = self.settings.lock().language;
            self.merge(lang);
        }
    }

    /// Put the versions `said` has for the games where the games are kept.
    /// Returns whether that was done: not if everything loaded was dropped
    /// since the question was asked (`generation`).
    fn heard_versions(&self, generation: u64, said: impl Fn(&GameEntry) -> Option<GameBranch>) -> bool {
        let mut sources = self.sources.lock();
        if self.generation.load(Ordering::Relaxed) != generation {
            return false;
        }
        for state in sources.values_mut() {
            let SourceState::Ready(entries) = state else { continue };
            for e in entries.iter_mut() {
                if let Some(branch) = said(e) {
                    e.branch = Some(branch);
                }
            }
        }
        true
    }

    /// What there is to tell of at the moment (see `news::outstanding`):
    /// of the installed games, in the order the games are shown in, and of
    /// the launcher. `only`: of the game with this id alone, and the launcher.
    fn news_now(&self, only: Option<&str>) -> Vec<News> {
        let entries: Vec<(Arc<GameEntry>, Arc<InstallInfo>)> = {
            let catalog = match &*self.catalog.lock() {
                Some(CatalogState::Ready(catalog)) => Some(catalog.clone()),
                _ => None,
            };
            let installs = self.installs.lock();
            let servers = catalog.iter().flat_map(|c| c.games.iter()).flat_map(|g| g.servers.iter());
            servers
                .filter(|e| only.is_none_or(|id| id == e.game.id))
                .filter_map(|e| Some((e.clone(), installs.get(&e.game.id).filter(|i| i.complete())?.clone())))
                .collect()
        };
        let mut games: Vec<news::Installed<'_>> = Vec::new();
        {
            let tasks = self.tasks.lock();
            for (entry, info) in &entries {
                let Some(state) = info.state.as_ref() else { continue };
                let branch = entry.branch.as_ref();
                games.push(news::Installed {
                    id: &entry.game.id,
                    version: &state.tag,
                    busy: state.in_progress.is_some() || tasks.get(&entry.game.id).is_some_and(|t| !t.phase().is_final()),
                    preloaded: state.preload_tag.as_deref(),
                    main: branch.and_then(|b| b.main.as_ref()).map(|b| b.tag.as_str()),
                    pre: branch.and_then(|b| b.pre_download.as_ref()).map(|b| b.tag.as_str()),
                });
            }
        }
        let launcher = match &*self.update.lock() {
            update::State::Available(release) => Some(release.version.clone()),
            _ => None,
        };
        news::outstanding(&games, launcher.as_deref())
    }

    /// Of `news`, what the user has not been told of. It counts as told
    /// from here on, in the runs after this one as well.
    fn untold(&self, news: Vec<News>) -> Vec<News> {
        if news.is_empty() {
            return news;
        }
        let mut told = self.told.lock();
        let told = told.get_or_insert_with(news::Told::load);
        let fresh = told.take_new(news);
        if !fresh.is_empty() {
            told.save();
        }
        fresh
    }

    /// Say by the tray icon what has come up and has not been told of yet,
    /// in one notification. Only while the window is away: one that is
    /// there shows it. What does not fit into the notification is not told
    /// and does not count as told: it is told at the next look.
    fn tell_news(&self) {
        if !self.away.load(Ordering::Relaxed) || !self.settings.lock().notify_updates {
            return;
        }
        let lang = self.settings.lock().language;
        // Each with its game, where it is of one: named in the sentence,
        // and what a click opens.
        let news: Vec<(News, Option<Arc<GameEntry>>)> = self
            .news_now(None)
            .into_iter()
            .map(|n| {
                let entry = n.game().and_then(|id| self.entry_of(id));
                (n, entry)
            })
            .collect();
        let (text, first) = {
            let mut told = self.told.lock();
            let told = told.get_or_insert_with(news::Told::load);
            let fresh: Vec<&(News, Option<Arc<GameEntry>>)> = news.iter().filter(|(n, _)| told.is_new(n)).collect();
            let Some(first) = fresh.first() else { return };
            let items: Vec<news::Item<'_>> = fresh
                .iter()
                .map(|(n, entry)| news::Item {
                    news: n,
                    name: entry.as_ref().map_or_else(|| n.game().unwrap_or_default().to_string(), |e| e.game.display.name.clone()),
                    server: entry.as_ref().map(|e| e.server_name(lang)).unwrap_or_default(),
                })
                .collect();
            // Told as far as it fits, and marked as told that far.
            let (text, said) = news::notification(lang, &items);
            for (n, _) in &fresh[..said] {
                told.mark(n);
            }
            told.save();
            if said < fresh.len() {
                crate::note!("{} more to tell of did not fit into the notification: told at the next look", fresh.len() - said);
            }
            (text, *first)
        };
        // A click on it opens the launcher where the first of them is.
        let open = match first {
            (News::Launcher { .. }, _) => Some(crate::tray::Open::Update),
            (_, Some(e)) => Some(crate::tray::Open::Game { key: e.key().to_string(), id: e.game.id.clone() }),
            (_, None) => None,
        };
        crate::note!("told by the tray icon: {}", text.replace('\n', " | "));
        crate::tray::announce(&text, open);
    }

    /// The window is on show, with the home page of the game `home` if
    /// with any: what there is to tell of that game and of the launcher
    /// is there to be read, and is not told of again when the window is away.
    pub fn seen(&self, home: Option<&str>) {
        self.untold(self.news_now(Some(home.unwrap_or_default())));
    }

    /// Have the window open on the game `key`, on the server where it has
    /// the id `id`, the next time it lays itself out.
    pub fn show_game(&self, key: &str, id: &str) {
        {
            let mut s = self.settings.lock();
            s.show_server(key, id);
            s.save();
        }
        *self.wanted.lock() = Some(Wanted::Home);
        self.ctx.request_repaint();
    }

    /// Have the window open on the launcher's own update likewise.
    pub fn show_update(&self) {
        *self.wanted.lock() = Some(Wanted::Update);
        self.ctx.request_repaint();
    }

    /// What a restart of the launcher would do to the tasks there are:
    /// whether a game is being moved, which the restart would undo, and
    /// whether tasks are at work that the launcher started after it goes
    /// on with (see `handover`).
    pub fn across_restart(&self) -> (bool, bool) {
        let tasks = self.tasks.lock();
        let moving = tasks.values().any(|t| t.kind == TaskKind::Move && !t.phase().is_final());
        let handed = handover::to_hand_over(tasks.values().map(|t| (t.game_id.as_str(), t.kind, t.version.as_str(), t.phase(), t.is_paused())));
        (moving, !handed.is_empty())
    }

    /// Download the available update, replace the exe and restart.
    pub fn install_update(self: &Arc<Self>) {
        // Not under a move: see `across_restart`. The button says so.
        if self.across_restart().0 {
            return;
        }
        let release = {
            let mut state = self.update.lock();
            let update::State::Available(release) = &*state else { return };
            let release = release.clone();
            *state = update::State::Downloading(release.clone(), 0.0);
            release
        };
        let me = self.clone();
        self.rt.spawn(async move {
            let shown = std::sync::atomic::AtomicU32::new(0);
            let progress = |fraction: f32| {
                // One UI update per percent is plenty.
                let percent = (fraction * 100.0) as u32;
                if shown.swap(percent, Ordering::Relaxed) != percent {
                    *me.update.lock() = update::State::Downloading(release.clone(), fraction);
                    me.ctx.request_repaint();
                }
            };
            crate::note!("updating the launcher to {}", release.version);
            match update::install(&release, progress).await {
                Ok(_) => {
                    crate::note!("updated, starting anew");
                    me.restart()
                }
                Err(e) => {
                    crate::note!("the launcher was not updated: {:#}", e);
                    *me.update.lock() = update::State::Failed(format!("{:#}", e));
                    me.ctx.request_repaint();
                }
            }
        });
    }

    /// Close the launcher's own folder to everything without administrator
    /// rights again (see `setup::unprotected`). Windows asks first.
    pub fn protect_launcher(self: &Arc<Self>) {
        let me = self.clone();
        self.rt.spawn_blocking(move || {
            match crate::setup::protect() {
                Ok(()) => me.toast(me.tr("启动器文件夹已设为仅管理员可修改。", "The launcher's folder now takes administrator rights to change.")),
                Err(e) => me.toast(format!("{:#}", e)),
            }
            me.ctx.request_repaint();
        });
    }

    pub fn toast(&self, msg: impl Into<String>) {
        let msg = msg.into();
        crate::note!("told the user: {}", msg);
        *self.toast.lock() = Some((msg, None));
        self.ctx.request_repaint();
    }

    /// Push download settings to running downloads.
    pub fn apply_tuning(&self) {
        let s = self.settings.lock();
        self.tuning.max_conns.store(s.max_conns.max(1), Ordering::Relaxed);
        self.tuning.adaptive.store(s.adaptive, Ordering::Relaxed);
        self.tuning
            .speed_limit
            .store(s.speed_limit_bytes(), Ordering::Relaxed);
    }

    /// Drop everything loaded from the server (the language has changed).
    pub fn forget_catalogs(&self) {
        self.generation.fetch_add(1, Ordering::Relaxed);
        self.sources.lock().clear();
        self.answered.lock().clear();
        *self.catalog.lock() = None;
        self.contents.lock().clear();
        self.catalogs_asked.lock().clear();
        self.contents_asked.lock().clear();
    }

    /// The games of one launcher, each on each server it has there.
    fn games_from(&self, source: Source, raw: &RawCatalog, lang: Lang) -> anyhow::Result<Vec<GameEntry>> {
        let entries = entries_of(source, raw, lang)?;
        for e in &entries {
            self.refresh_install(&e.game.id, e.config.as_ref());
        }
        Ok(entries)
    }

    /// Put what the launchers have said together.
    fn merge(&self, lang: Lang) {
        let state = {
            let sources = self.sources.lock();
            if sources.is_empty() {
                return;
            }
            let patient = self.catalogs_since.lock().is_some_and(|since| since.elapsed() < PATIENCE);
            let mut state = put_together(&sources, lang, patient);
            // Under the same hold as the games were read: see `Catalog`.
            if let CatalogState::Ready(catalog) = &mut state {
                if let Some(catalog) = Arc::get_mut(catalog) {
                    catalog.answered = self.answered.lock().clone();
                }
            }
            state
        };
        *self.catalog.lock() = Some(state);
    }

    /// `merge`, and what follows from the games being known anew: the
    /// interface shows them, and tasks that waited for them are started.
    fn merged(self: &Arc<Self>, lang: Lang) {
        self.merge(lang);
        self.resume_handed();
        self.ctx.request_repaint();
    }
}

/// The games of one launcher, each on each server it has there.
fn entries_of(source: Source, raw: &RawCatalog, lang: Lang) -> anyhow::Result<Vec<GameEntry>> {
    let api::CatalogParts { games, basic, branches, configs } = raw.parse()?;
    let mut entries = Vec::new();
    for mut g in games {
        if lang == Lang::Zh && g.display.name.is_ascii() {
            if let Some(name) = zh_name(&g.biz) {
                g.display.name = name.to_string();
            }
        }
        // A game the launcher has several servers of is listed once,
        // with the servers beside it: each of those has an id of its
        // own, under which its version and its pictures are found.
        let mut servers = std::mem::take(&mut g.game_server_configs);
        if servers.is_empty() {
            servers.push(api::GameServer { game_id: g.id.clone(), ..Default::default() });
        }
        for s in servers {
            let mut game = g.clone();
            game.id = s.game_id;
            let wallpaper = basic
                .iter()
                .find(|b| b.game.id == game.id)
                .and_then(|b| b.backgrounds.first())
                .filter(|b| !b.background.url.is_empty());
            let background = wallpaper
                .map(|b| b.background.url.clone())
                .unwrap_or_else(|| game.display.background.url.clone());
            entries.push(GameEntry {
                branch: branches.iter().find(|b| b.game.id == game.id).cloned(),
                config: configs.iter().find(|c| c.game.id == game.id).cloned(),
                background,
                video: wallpaper.map(|b| b.video.url.clone()).unwrap_or_default(),
                theme: wallpaper.map(|b| b.theme.url.clone()).unwrap_or_default(),
                source,
                package: s.package_name,
                server: s.i18n_description.trim().to_string(),
                product: s.auto_scan_registry_key,
                news: (source, game.id.clone()),
                game,
            });
        }
    }
    Ok(entries)
}

/// Every game with its servers, asked for now and waited for: for the
/// command line. A launcher that cannot be reached is left out.
pub async fn catalog_now(api: &Api, lang: Lang) -> Catalog {
    let mut sources = HashMap::new();
    for source in Source::ALL {
        let state = match api.catalog(source, lang.api_code(source.region()), None).await {
            Ok((raw, _)) => entries_of(source, &raw, lang).map_or_else(|e| SourceState::Failed(format!("{:#}", e)), SourceState::Ready),
            Err(e) => SourceState::Failed(format!("{:#}", e)),
        };
        if let SourceState::Failed(why) = &state {
            eprintln!("{}: {}", source.key(), why);
            crate::note!("the games of {} could not be read: {}", source.key(), why);
        }
        sources.insert(source, state);
    }
    match put_together(&sources, lang, false) {
        CatalogState::Ready(catalog) => Arc::try_unwrap(catalog).unwrap_or_else(|_| Catalog { games: Vec::new(), answered: HashSet::new() }),
        _ => Catalog { games: Vec::new(), answered: HashSet::new() },
    }
}

/// What the launchers have said, put together: the games, each with its
/// servers, in the order the launchers list them.
fn put_together(sources: &HashMap<Source, SourceState>, lang: Lang, patient: bool) -> CatalogState {
    // Worth a moment's wait for them all: see `PATIENCE`.
    if patient && Source::ALL.iter().any(|s| matches!(sources.get(s), None | Some(SourceState::Loading))) {
        return CatalogState::Loading;
    }
    let (mut loading, mut failed) = (false, None);
    let mut games: Vec<GameGroup> = Vec::new();
    for source in sources_in_order(lang) {
        let entries = match sources.get(&source) {
            Some(SourceState::Ready(entries)) => entries,
            Some(SourceState::Failed(why)) => {
                failed.get_or_insert_with(|| why.clone());
                continue;
            }
            // Of the two HoYoPlay ones, one is enough to begin with;
            // the others only add servers to games.
            _ => {
                loading |= !source.bilibili();
                continue;
            }
        };
        for e in entries {
            let mut e = e.clone();
            let at = match games.iter().position(|g| g.key == e.key()) {
                Some(at) => at,
                None => {
                    games.push(GameGroup { key: e.key().to_string(), servers: Vec::new() });
                    games.len() - 1
                }
            };
            if source.bilibili() {
                // Bilibili's launchers have the game and little else:
                // news and pictures are those of the game in China.
                if let Some(own) = games[at].servers.iter().find(|s| s.source == Source::China) {
                    e.news = own.news.clone();
                    if e.background.is_empty() {
                        (e.background, e.video, e.theme) = (own.background.clone(), own.video.clone(), own.theme.clone());
                    }
                }
            }
            games[at].servers.push(Arc::new(e));
        }
    }
    let official = |g: &GameGroup| g.servers.iter().any(|s| !s.source.bilibili());
    if games.iter().any(official) || (!games.is_empty() && !loading) {
        CatalogState::Ready(Arc::new(Catalog { games, answered: HashSet::new() }))
    } else if loading {
        CatalogState::Loading
    } else {
        CatalogState::Failed(failed.unwrap_or_default())
    }
}

impl Shared {
    fn kept_catalog(source: Source, lang: Lang) -> String {
        format!("catalog-{}-{}", source.key(), lang.api_code(source.region()))
    }

    /// The games: at once those the launchers named the last time they were
    /// asked, as far as that is known, and then those they name now.
    ///
    /// Nothing is read here: what was kept is on the disk, and so is each
    /// game's folder, which may be on a drive that takes seconds to wake.
    /// The interface calls this in its first frame, before which there is
    /// no window, so the reading is done behind it and the games stay
    /// "loading" until it is: which server of a game is shown depends on
    /// where it is installed, and none is shown before that is known.
    pub fn load_catalogs(self: &Arc<Self>, lang: Lang) {
        // So that nobody begins this a second time meanwhile.
        *self.catalog.lock() = Some(CatalogState::Loading);
        let (me, generation) = (self.clone(), self.generation.load(Ordering::Relaxed));
        self.rt.spawn_blocking(move || {
            let mut asked = Vec::new();
            let mut states = Vec::new();
            for source in Source::ALL {
                let name = Self::kept_catalog(source, lang);
                let last: Option<RawCatalog> = read_kept(&name);
                let state = match last.as_ref().and_then(|raw| me.games_from(source, raw, lang).ok()) {
                    Some(games) => SourceState::Ready(games),
                    None => SourceState::Loading,
                };
                states.push((source, state));
                asked.push((source, name, last));
            }
            {
                // Looked at under the lock `forget_catalogs` empties this
                // with: what it has dropped meanwhile is not put back.
                let mut sources = me.sources.lock();
                if me.generation.load(Ordering::Relaxed) != generation {
                    return;
                }
                sources.extend(states);
            }
            *me.catalogs_since.lock() = Some(Instant::now());
            // Asked before the games are put on show: the interface asks
            // again itself for whatever is on show and has not been.
            for (source, name, last) in asked {
                me.fetch_catalog(source, lang, name, last);
            }
            me.merged(lang);
            // And without the ones still missing once the wait is over.
            let rt = me.rt.clone();
            rt.spawn(async move {
                tokio::time::sleep(PATIENCE + Duration::from_millis(50)).await;
                if me.generation.load(Ordering::Relaxed) == generation {
                    me.merged(lang);
                }
            });
        });
    }

    /// Ask the launchers again whose answer has aged. Costs nothing
    /// otherwise; the interface calls it whenever it lays itself out, which
    /// it does not do while nobody looks.
    pub fn refresh_catalogs(self: &Arc<Self>, lang: Lang) {
        for source in Source::ALL {
            if !Asked::due(self.catalogs_asked.lock().get(&source)) {
                continue;
            }
            let name = Self::kept_catalog(source, lang);
            let last = read_kept(&name);
            self.fetch_catalog(source, lang, name, last);
        }
    }

    /// Begin again after no launcher could be reached.
    pub fn retry_catalogs(&self) {
        self.sources.lock().clear();
        self.answered.lock().clear();
        self.catalogs_asked.lock().clear();
        *self.catalogs_since.lock() = None;
        *self.catalog.lock() = None;
    }

    fn fetch_catalog(self: &Arc<Self>, source: Source, lang: Lang, name: String, last: Option<RawCatalog>) {
        // Marked as had until it is known not to be: nobody asks twice.
        self.catalogs_asked.lock().insert(source, Asked::now(true));
        let generation = self.generation.load(Ordering::Relaxed);
        let me = self.clone();
        self.rt.spawn(async move {
            let answer = me.api.catalog(source, lang.api_code(source.region()), last.as_ref()).await;
            let answer = match answer {
                // The folders of the games are looked at again: not on a
                // thread the downloads and the other answers share.
                Ok((raw, whole)) => {
                    let me = me.clone();
                    let read = move || Ok((me.games_from(source, &raw, lang)?, raw, whole));
                    tokio::task::spawn_blocking(read).await.unwrap_or_else(|e| Err(anyhow::anyhow!(e)))
                }
                Err(e) => Err(e),
            };
            if me.generation.load(Ordering::Relaxed) != generation {
                return;
            }
            match answer {
                Ok((games, raw, whole)) => {
                    keep(&name, &raw);
                    me.catalogs_asked.lock().insert(source, Asked::now(whole));
                    let mut sources = me.sources.lock();
                    sources.insert(source, SourceState::Ready(games));
                    // In part from what was kept, its versions may be the
                    // old ones still: that is no answer to wait for. With
                    // the games in one hold, so that nobody puts together
                    // the old games and reads them as answered afresh.
                    if whole {
                        me.answered.lock().insert(source);
                    }
                    drop(sources);
                }
                Err(e) => {
                    me.catalogs_asked.lock().insert(source, Asked::now(false));
                    // What is on show stays: older, but there.
                    let mut sources = me.sources.lock();
                    if !matches!(sources.get(&source), Some(SourceState::Ready(_))) {
                        sources.insert(source, SourceState::Failed(format!("{:#}", e)));
                    }
                }
            }
            me.merged(lang);
        });
    }

    /// News, banners and links of a game: those of last time at once, then
    /// those of now; asked for again when they have aged, and sooner when
    /// the server could not be reached.
    pub fn load_content(self: &Arc<Self>, entry: &GameEntry, lang: Lang) {
        let (source, game_id) = (entry.news.0, entry.news.1.as_str());
        let code = lang.api_code(source.region());
        {
            let mut asked = self.contents_asked.lock();
            if !Asked::due(asked.get(game_id)) {
                return;
            }
            asked.insert(game_id.to_string(), Asked::now(true));
        }
        let name = format!("content-{}-{}-{}", source.key(), code, game_id);
        {
            let mut contents = self.contents.lock();
            if !contents.contains_key(game_id) {
                let last = read_kept::<serde_json::Value>(&name).and_then(|raw| api::parse_content(&raw).ok());
                contents.insert(game_id.to_string(), last.map(Arc::new));
            }
        }
        let generation = self.generation.load(Ordering::Relaxed);
        let me = self.clone();
        let id = game_id.to_string();
        self.rt.spawn(async move {
            let answer = me.api.content_raw(source, &id, code).await;
            let answer = answer.and_then(|raw| Ok((api::parse_content(&raw)?, raw)));
            if me.generation.load(Ordering::Relaxed) != generation {
                return;
            }
            me.contents_asked.lock().insert(id.clone(), Asked::now(answer.is_ok()));
            match answer {
                Ok((content, raw)) => {
                    keep(&name, &raw);
                    me.contents.lock().insert(id, Some(Arc::new(content)));
                }
                Err(_) => {
                    // Nothing to show rather than a spinner that never ends;
                    // what was shown before stays.
                    me.contents.lock().entry(id).or_insert(None).get_or_insert_with(Default::default);
                }
            }
            me.ctx.request_repaint();
        });
    }

    /// Re-read the on-disk state of a game's installation.
    ///
    /// The disk is read before `installs` is taken, never under it: the
    /// interface takes that lock in every frame, and a drive that has gone
    /// to sleep takes seconds to answer. Two looks at the same game can so
    /// finish in either order; the one begun later is the one kept.
    ///
    /// For threads behind the interface: a record in the folder that
    /// another program holds for a moment is waited for.
    pub fn refresh_install(&self, game_id: &str, config: Option<&LaunchConfig>) {
        self.refresh_install_as(game_id, config, true);
    }

    /// `refresh_install` for the thread the interface is drawn on, where
    /// the answer is needed in the same click: see `InstallInfo::read_at_once`.
    pub fn refresh_install_at_once(&self, game_id: &str, config: Option<&LaunchConfig>) {
        self.refresh_install_as(game_id, config, false);
    }

    fn refresh_install_as(&self, game_id: &str, config: Option<&LaunchConfig>, patient: bool) {
        let look = self.install_looks.fetch_add(1, Ordering::Relaxed) + 1;
        let path = self
            .settings
            .lock()
            .games
            .get(game_id)
            .and_then(|g| g.install_path.clone());
        let exe = config.map(|c| c.exe_file_name.as_str());
        let info = path.map(|path| Arc::new(if patient { InstallInfo::read(path, exe) } else { InstallInfo::read_at_once(path, exe) }));
        let before = {
            let mut installs = self.installs.lock();
            let mut from = self.installs_from.lock();
            if from.get(game_id).is_some_and(|kept| *kept > look) {
                return;
            }
            from.insert(game_id.to_string(), look);
            match &info {
                None => installs.remove(game_id),
                Some(info) => installs.insert(game_id.to_string(), info.clone()),
            }
        };
        // For whoever reads the log of a game that "was not installed".
        let (was, is) = (before.map(|i| i.reach), info.as_ref().map(|i| i.reach));
        let installing = self.tasks.lock().get(game_id).is_some_and(|t| t.kind == TaskKind::Install && !t.phase().is_final());
        let note = folder_note(&mut self.missing_noted.lock(), game_id, was, is, installing);
        match (note, &info) {
            (Some(FolderNote::Missing), Some(info)) => {
                crate::note!("the folder on record for {} was not found ({:?}): {}", game_id, info.reach, info.path.display());
            }
            (Some(FolderNote::Back), _) => crate::note!("the folder on record for {} is there again", game_id),
            _ => {}
        }
    }

    /// Look at a game's folder again, behind the interface: when the window
    /// comes back to the front and when the game comes on show (a drive may
    /// have been plugged in or taken away since), and `by_hand` when the
    /// user asks for it of a folder that could not be reached, who is then
    /// told if it still cannot. Returns whether that is seen to: not when
    /// a look nobody asked for is under way and this would be another.
    pub fn recheck_install(self: &Arc<Self>, entry: &Arc<GameEntry>, by_hand: bool) -> bool {
        if !self.installs.lock().contains_key(&entry.game.id) {
            return true;
        }
        // One at a time of those nobody asked for: a place on the network
        // that does not answer keeps each waiting for half a minute, and
        // the window may come to the front many times meanwhile.
        if !by_hand && self.rechecking.swap(true, Ordering::Relaxed) {
            return false;
        }
        let (me, entry) = (self.clone(), entry.clone());
        self.rt.spawn_blocking(move || {
            me.refresh_install(&entry.game.id, entry.config.as_ref());
            if !by_hand {
                me.rechecking.store(false, Ordering::Relaxed);
            }
            let reached = me.installs.lock().get(&entry.game.id).is_none_or(|i| i.reachable());
            if by_hand && !reached {
                me.toast(me.tr("游戏文件夹仍然无法访问。", "The game folder still cannot be reached."));
            }
            me.ctx.request_repaint();
        });
        true
    }

    /// Forget where a game is on record as being, touching nothing there:
    /// for a folder that cannot be reached any more, and for one that was
    /// located and never taken over.
    pub fn forget_folder(&self, entry: &GameEntry) {
        let id = &entry.game.id;
        if self.tasks.lock().get(id).is_some_and(|t| !t.phase().is_final()) || self.running.lock().contains_key(id) || self.uninstalling(id) {
            return;
        }
        {
            let mut s = self.settings.lock();
            let Some(path) = s.game(id).install_path.take() else { return };
            s.save();
            crate::note!("{} ({}) is no longer on record in {}, at the user's wish", entry.game.biz, id, path.display());
        }
        // What a task that failed there says is of a folder that is no
        // longer the game's, and its Retry would find none to work in.
        // Nothing is left for `forget_empty_install` to do either.
        self.take_ended_task(id);
        self.refresh_install(id, entry.config.as_ref());
        self.toast(self.tr("已移除记录，文件夹里的文件没有改动。", "The folder is forgotten. Nothing in it was touched."));
    }

    /// How a game stands on each of the servers where it has these ids.
    pub fn standings<'a>(&self, ids: impl Iterator<Item = &'a str>) -> Vec<Standing> {
        let found: Vec<(&str, Option<Arc<InstallInfo>>)> = {
            let installs = self.installs.lock();
            ids.map(|id| (id, installs.get(id).cloned())).collect()
        };
        // A folder that was not found is no folder gone missing while the
        // task on show for the game accounts for it.
        let tasks = self.tasks.lock();
        let excused = |id: &str, i: &InstallInfo| accounts_for(tasks.get(id).map(|t| (t.kind, t.phase())), i.reach);
        found
            .into_iter()
            .map(|(id, info)| info.map_or(Standing::Absent, |i| i.standing(excused(id, &i))))
            .collect()
    }

    /// Take the task of the game `id` off show if it has ended, and return
    /// it. Never one that is at work: off show, it would go on unseen.
    fn take_ended_task(&self, id: &str) -> Option<Arc<GameTask>> {
        let mut tasks = self.tasks.lock();
        match tasks.get(id) {
            Some(task) if task.phase().is_final() => tasks.remove(id),
            _ => None,
        }
    }

    /// The game that has the id `id`, on the server where it has it.
    /// The game with the id `id`, and whether its launcher had answered
    /// afresh when the games it is among were put together.
    fn entry_heard(&self, id: &str) -> Option<(Arc<GameEntry>, bool)> {
        match &*self.catalog.lock() {
            Some(CatalogState::Ready(catalog)) => {
                let entry = catalog.games.iter().flat_map(|g| g.servers.iter()).find(|e| e.game.id == id)?;
                Some((entry.clone(), catalog.answered.contains(&entry.source)))
            }
            _ => None,
        }
    }

    fn entry_of(&self, id: &str) -> Option<Arc<GameEntry>> {
        match &*self.catalog.lock() {
            Some(CatalogState::Ready(catalog)) => catalog.games.iter().flat_map(|g| g.servers.iter()).find(|e| e.game.id == id).cloned(),
            _ => None,
        }
    }

    /// An install that ended before it had put anything into its folder
    /// (no room on the disk, no leave to write there, stopped at once)
    /// leaves nothing to go on with: the folder chosen for it is forgotten,
    /// or the game would stay on record in a place where it is not. Done
    /// when the task is dismissed rather than when it ends, so that it can
    /// be tried again where it was.
    ///
    /// The folder is read for it, which takes as long as the disk takes to
    /// answer: half a minute for a share that has dropped. Not for the
    /// thread the interface is drawn on, then, except as the launcher goes.
    fn forget_empty_install(&self, task: &Arc<GameTask>) {
        if came_to_nothing(task) {
            self.forget_if_empty(&task.game_id, Some(task));
        }
    }

    /// Forget the folder on record for the game `id` if it is known to
    /// hold nothing of the game: see `forget_empty_install`. `ended`: the
    /// install this is done for, where it was started by this launcher.
    fn forget_if_empty(&self, id: &str, ended: Option<&Arc<GameTask>>) {
        // Not without knowing the game's program by name: a folder that
        // has it was located by the user, and stays.
        let Some(entry) = self.entry_of(id) else { return };
        let Some(exe) = entry.config.as_ref().map(|c| c.exe_file_name.as_str()) else { return };
        let Some(path) = self.settings.lock().games.get(id).and_then(|g| g.install_path.clone()) else { return };
        // Looked at now: what `installs` has may be from before the task.
        // In one try: a folder that will not say what is in it is not one
        // to forget, and the launcher may be on its way out.
        if !InstallInfo::read_at_once(path.clone(), Some(exe)).holds_nothing() {
            return;
        }
        {
            // The user has not waited for the look. The settings are held
            // while the tasks are looked at, as `start_task_with` holds
            // them from putting a folder on record to putting its task on
            // show: no install can have begun in the folder unseen.
            let mut s = self.settings.lock();
            let on_record = s.games.get(id).and_then(|g| g.install_path.as_deref());
            let on_show = self.tasks.lock().get(id).cloned();
            if !may_forget(on_record, &path, on_show.as_ref(), ended) {
                return;
            }
            s.game(id).install_path = None;
            s.save();
        }
        crate::note!("the install of {} put nothing in {}: the folder is forgotten", id, path.display());
        self.refresh_install(id, entry.config.as_ref());
    }

    /// Take a task that has ended off show. What follows from an install
    /// that came to nothing is seen to behind the interface: see
    /// `forget_empty_install`.
    pub fn dismiss_task(self: &Arc<Self>, game_id: &str) {
        // `tasks` is let go of before anything else is done: the tray
        // icon's thread takes it as well, and so does whatever starts a task.
        let Some(task) = self.take_ended_task(game_id).filter(|t| came_to_nothing(t)) else { return };
        let (me, done) = (self.clone(), std::sync::mpsc::channel());
        self.rt.spawn_blocking(move || {
            me.forget_empty_install(&task);
            let _ = done.0.send(());
            me.ctx.request_repaint();
        });
        // A disk that is there answers at once, and the game is then drawn
        // as it stands now rather than, for one frame, as on record in a
        // folder that is missing. No longer than the blink of an eye: what
        // a slow one says is drawn when it has said it.
        let _ = done.1.recv_timeout(Duration::from_millis(30));
    }

    /// See to the tasks that have ended: the user is told once of each, on
    /// whatever page is open and with the game's name, and those that need
    /// no further look are taken off show (see `acknowledge`). The
    /// interface calls this each time it lays itself out; `home` is the id
    /// of the game whose home page is on show, if one is. A task that ended
    /// while the window was away is told of when the window is back.
    pub fn acknowledge_tasks(self: &Arc<Self>, home: Option<&str>) {
        let ended: Vec<Arc<GameTask>> = self.tasks.lock().values().filter(|t| t.phase().is_final()).cloned().collect();
        // Asked after the tasks were looked at, never before: a shutdown
        // says that it has begun before it stops any task, so one found
        // ended while it had not said so ended by itself or at the user's
        // wish.
        let closing = self.closing.load(Ordering::SeqCst);
        let mut said = Vec::new();
        for task in ended {
            let told = task.told.swap(true, Ordering::Relaxed);
            let (tell, remove) = acknowledge(task.phase(), told, home == Some(task.game_id.as_str()), closing);
            if tell {
                said.push(self.ended_notice(&task));
            }
            if remove {
                self.dismiss_task(&task.game_id);
            }
        }
        if !said.is_empty() {
            self.toast(said.join("\n"));
        }
    }

    /// How a task ended, in a sentence that names its game, and the server
    /// too where the game has several: the task may be on another than the
    /// one the game is shown on.
    fn ended_notice(&self, task: &GameTask) -> String {
        let lang = self.settings.lock().language;
        let title = match &*self.catalog.lock() {
            Some(CatalogState::Ready(catalog)) => catalog.title_of(&task.game_id, lang),
            _ => None,
        };
        let name = title.unwrap_or_else(|| task.game_id.clone());
        let (zh, en) = match (task.phase(), task.kind) {
            (Phase::Done, TaskKind::Install) => ("{} 安装完成，可以开始游戏了", "{} is installed and ready to play"),
            (Phase::Done, TaskKind::Update) => ("{} 更新完成，可以开始游戏了", "{} is updated and ready to play"),
            (Phase::Done, TaskKind::Repair) => ("{} 校验完成，游戏文件完整", "{}: verification finished, the game files are whole"),
            (Phase::Done, TaskKind::Preload) => ("{} 预下载完成", "{}: pre-download finished"),
            (Phase::Done, TaskKind::Move) => ("{} 已移动到新位置", "{} was moved to its new folder"),
            (_, TaskKind::Install) => ("{} 安装失败。点左侧它的图标查看原因。", "Installing {} failed. Click its icon on the left to see why."),
            (_, TaskKind::Update) => ("{} 更新失败。点左侧它的图标查看原因。", "Updating {} failed. Click its icon on the left to see why."),
            (_, TaskKind::Repair) => ("{} 校验修复失败。点左侧它的图标查看原因。", "Repairing {} failed. Click its icon on the left to see why."),
            (_, TaskKind::Preload) => ("{} 预下载失败。点左侧它的图标查看原因。", "The pre-download of {} failed. Click its icon on the left to see why."),
            (_, TaskKind::Move) => ("{} 移动失败。点左侧它的图标查看原因。", "Moving {} failed. Click its icon on the left to see why."),
        };
        crate::i18n::tr1(lang, zh, en, &name)
    }

    /// `zh` / `en`, or their counterpart in the interface language.
    fn tr(&self, zh: &'static str, en: &'static str) -> &'static str {
        let lang = self.settings.lock().language;
        crate::i18n::tr(lang, zh, en)
    }

    /// Open a news or banner link in the browser, in `lang` where the site
    /// takes a language. A short link is followed first to see where it leads.
    pub fn open_link(self: &Arc<Self>, link: &str, lang: &'static str) {
        let (me, link) = (self.clone(), link.to_string());
        self.rt.spawn(async move {
            let lookup = crate::titles::destination(me.api.http(), &link, lang);
            let target = match tokio::time::timeout(Duration::from_secs(6), lookup).await {
                Ok(Some(url)) => url.to_string(),
                // Could not be looked up: the browser gets it as it is.
                _ => link,
            };
            // Only ever a web address: anything else the shell would open
            // or run as whatever it happens to be.
            if target.starts_with("https://") || target.starts_with("http://") {
                crate::launch::open_path(&target);
            }
        });
    }

    /// Whether the game's files are being deleted right now.
    pub fn uninstalling(&self, game_id: &str) -> bool {
        self.uninstalling.lock().contains(game_id)
    }

    pub fn active_task(&self, game_id: &str) -> Option<Arc<GameTask>> {
        self.tasks.lock().get(game_id).cloned()
    }

    /// The other servers of `entry`'s game on which it is installed in full
    /// and not being worked on, with the folders it is in.
    pub fn installed_elsewhere(&self, entry: &GameEntry) -> Vec<(Arc<GameEntry>, PathBuf)> {
        let catalog = match &*self.catalog.lock() {
            Some(CatalogState::Ready(catalog)) => catalog.clone(),
            _ => return Vec::new(),
        };
        let Some(game) = catalog.games.iter().find(|g| g.key == entry.key()) else {
            return Vec::new();
        };
        let mut found: Vec<(Arc<GameEntry>, PathBuf)> = {
            let installs = self.installs.lock();
            let there = |e: &&Arc<GameEntry>| e.game.id != entry.game.id;
            let whole = |e: &Arc<GameEntry>| installs.get(&e.game.id).filter(|i| i.complete()).map(|i| (e.clone(), i.path.clone()));
            game.servers.iter().filter(there).filter_map(whole).collect()
        };
        let tasks = self.tasks.lock();
        found.retain(|(e, _)| tasks.get(&e.game.id).is_none_or(|t| t.phase().is_final()));
        found
    }

    pub fn start_task(self: &Arc<Self>, entry: &Arc<GameEntry>, kind: TaskKind) {
        self.start_task_with(entry, kind, None);
    }

    /// Begin the install of a game where the user has just said it is to
    /// go: `chosen` puts the folder, and what else was chosen with it, into
    /// the game's settings. Nothing is put there if the install is not
    /// begun after all.
    pub fn start_install(self: &Arc<Self>, entry: &Arc<GameEntry>, chosen: impl FnOnce(&mut GameSettings)) {
        self.start_task_with(entry, TaskKind::Install, Some(Box::new(chosen)));
    }

    fn start_task_with(self: &Arc<Self>, entry: &Arc<GameEntry>, kind: TaskKind, chosen: Option<Chosen<'_>>) {
        let id = entry.game.id.clone();
        if self.uninstalling(&id) {
            return;
        }
        if kind == TaskKind::Move {
            // Needs a target folder: see `move_game`.
            return;
        }
        // The game has its files open. What is fetched beside them for the
        // next version touches none of them.
        if kind != TaskKind::Preload && self.running.lock().contains_key(&id) {
            crate::note!("{:?} of {} is not begun: the game is running", kind, id);
            return;
        }
        let branch = entry.branch.as_ref().and_then(|gb| match kind {
            TaskKind::Preload => gb.pre_download.clone(),
            _ => gb.main.clone(),
        });
        let Some(branch) = branch else {
            self.toast(self.tr("该游戏暂无可下载版本", "This game has no downloadable build right now"));
            return;
        };
        let started = {
            // The settings are held from here until the task is on show.
            // Whoever looks at the two under them (`forget_if_empty`, and
            // this, for one task at a time) never finds a folder on record
            // with its install not yet begun. Always the settings first
            // and `tasks` inside them, never the other way round.
            let mut s = self.settings.lock();
            if self.tasks.lock().get(&id).is_some_and(|t| !t.phase().is_final()) {
                return;
            }
            if let Some(chosen) = chosen {
                chosen(s.game(&id));
                s.save();
            }
            let mem = s.mem_budget_mb.clamp(64, 4096) * 1024 * 1024;
            let root = s.install_root();
            let gs = s.game(&id);
            let langs = gs.audio_langs.clone();
            gs.install_path.clone().map(|dir| {
                let task = GameTask::new(kind, id.clone(), branch.tag.clone());
                self.tasks.lock().insert(id.clone(), task.clone());
                (task, dir, langs, mem, root)
            })
        };
        let Some((task, dir, langs, mem, root)) = started else {
            self.toast(self.tr("尚未设置安装目录", "Install folder is not set"));
            return;
        };
        self.apply_tuning();
        crate::tray::task_started();
        let params = TaskParams {
            api: self.api.clone(),
            source: entry.source,
            game_id: id.clone(),
            biz: entry.game.biz.clone(),
            branch,
            game_dir: dir,
            grant_dir: root,
            exe_name: entry
                .config
                .as_ref()
                .map(|c| c.exe_file_name.clone())
                .unwrap_or_default(),
            audio_langs: langs,
            tuning: self.tuning.clone(),
            mem_budget: mem,
            donors: match kind {
                TaskKind::Install => self.installed_elsewhere(entry).into_iter().map(|(_, dir)| dir).collect(),
                _ => Vec::new(),
            },
        };
        let me = self.clone();
        let entry = entry.clone();
        self.rt.spawn(async move {
            task::run(task, params).await;
            // The folder is read on a thread of its own, like every time.
            let look = move || {
                me.refresh_install(&entry.game.id, entry.config.as_ref());
                me.ctx.request_repaint();
            };
            let _ = tokio::task::spawn_blocking(look).await;
        });
    }

    /// Move an installed game to `to`. Progress shows as a task, like an install.
    pub fn move_game(self: &Arc<Self>, entry: &Arc<GameEntry>, to: PathBuf) {
        let id = entry.game.id.clone();
        if self.tasks.lock().get(&id).is_some_and(|t| !t.phase().is_final())
            || self.running.lock().contains_key(&id)
            || self.uninstalling(&id)
        {
            return;
        }
        let Some(info) = self.installs.lock().get(&id).cloned() else {
            return;
        };
        let root = self.settings.lock().install_root();
        // One prompt for the install root covers every game below it.
        let grant = if to.starts_with(&root) { root.clone() } else { to.clone() };
        let task = GameTask::new(TaskKind::Move, id.clone(), String::new());
        self.tasks.lock().insert(id.clone(), task.clone());
        crate::tray::task_started();
        let me = self.clone();
        let entry = entry.clone();
        self.rt.spawn_blocking(move || {
            let from = info.path.clone();
            // Where the game is, is put on record the moment it is there:
            // deleting the old folder afterwards can take long, and the
            // launcher may be closed while it does.
            let arrived = || {
                let mut s = me.settings.lock();
                s.game(&id).install_path = Some(to.clone());
                s.save();
            };
            if task::run_move(&task, &from, &to, &grant, &arrived) {
                // `<game>\<server>` layout: drop the game folder if this was
                // its last server (remove_dir only removes an empty folder).
                if let Some(parent) = from.parent() {
                    if parent != root && parent.starts_with(&root) {
                        let _ = std::fs::remove_dir(parent);
                    }
                }
            }
            me.refresh_install(&id, entry.config.as_ref());
            me.ctx.request_repaint();
        });
    }

    /// Write the game language chosen at install time into the game's own
    /// settings. Those exist only once the game has run, so this is tried when
    /// the choice is made, before each start and after the game exits, until
    /// it goes through.
    pub fn apply_pending_language(&self, entry: &GameEntry) {
        let id = &entry.game.id;
        let (text, voice) = {
            let mut s = self.settings.lock();
            let gs = s.game(id);
            (gs.pending_text_lang.clone(), gs.pending_voice_lang.clone())
        };
        if text.is_none() && voice.is_none() {
            return;
        }
        match gamecfg::apply_language(&entry.settings(), text.as_deref(), voice.as_deref()) {
            Ok(true) => {
                let mut s = self.settings.lock();
                let gs = s.game(id);
                gs.pending_text_lang = None;
                gs.pending_voice_lang = None;
                s.save();
            }
            Ok(false) => {}
            Err(e) => self.toast(format!("{:#}", e)),
        }
    }

    pub fn launch(self: &Arc<Self>, entry: &Arc<GameEntry>) {
        let id = entry.game.id.clone();
        // Not while its files are being written, checked or moved. A
        // pre-download is no such thing: see `task::in_the_way_of_play`.
        if self.uninstalling(&id) || self.tasks.lock().get(&id).is_some_and(|t| t.in_the_way_of_play()) {
            return;
        }
        let Some(info) = self.installs.lock().get(&id).cloned() else {
            return;
        };
        let Some(cfg) = entry.config.as_ref() else {
            return;
        };
        let Some(exe) = util::safe_join(&info.path, &cfg.exe_file_name) else {
            return;
        };
        if entry.source.bilibili() && !crate::channel::present(&info.path) {
            self.toast(self.tr(
                "缺少 bilibili 登录组件，请先修复游戏。",
                "The Bilibili sign-in component is missing: repair the game first.",
            ));
            return;
        }
        self.apply_pending_language(entry);
        let (args, minimize) = {
            let mut s = self.settings.lock();
            let minimize = s.minimize_on_launch;
            (launch::build_args(s.game(&id)), minimize)
        };
        self.running.lock().insert(id.clone(), Session { since: Instant::now(), process: None });
        let me = self.clone();
        let entry = entry.clone();
        std::thread::spawn(move || {
            crate::note!("starting {} ({})", exe.display(), id);
            let res = launch::launch_and_wait(&exe, &args, |process| {
                // Play is counted from here, not from the click: Windows
                // may have asked first whether the game is to be started.
                if let Some(session) = me.running.lock().get_mut(&id) {
                    *session = Session { since: Instant::now(), process };
                }
                // Out of the way only once the game has started: a launcher that
                // had minimized itself would be telling nobody why it did not.
                if minimize {
                    me.ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(true));
                }
            });
            me.session_over(&id, Some(entry), res);
        });
    }

    /// The game `id` has exited, or did not start (`res`): it is no longer
    /// running, and what was played is counted. `entry`: the game, where
    /// whoever waited for it knows it; one that was left running by the
    /// launcher before this one is looked up.
    fn session_over(&self, id: &str, entry: Option<Arc<GameEntry>>, res: anyhow::Result<()>) {
        // `None`: the launcher has begun to shut down meanwhile and has
        // counted the session itself.
        let played = end_session(&mut self.running.lock(), id, Instant::now());
        match (&res, played) {
            (Err(_), _) => crate::note!("{} did not start", id),
            (Ok(()), Some(secs)) => crate::note!("{} ended after {} s", id, secs),
            (Ok(()), None) => crate::note!("{} ended; its play time was counted already", id),
        }
        // A first run has just created the game's settings.
        if let Some(entry) = entry.or_else(|| self.entry_of(id)) {
            self.apply_pending_language(&entry);
        }
        {
            let mut s = self.settings.lock();
            if let (Ok(()), Some(secs)) = (&res, played) {
                count_play(&mut s, id, secs, util::now_unix());
            }
            s.save();
        }
        if let Err(e) = res {
            self.toast(format!("{:#}", e));
        }
        self.ctx.request_repaint();
    }

    pub fn uninstall(self: &Arc<Self>, entry: &Arc<GameEntry>) {
        crate::note!("uninstall of {} ({}) asked for", entry.game.biz, entry.game.id);
        let id = entry.game.id.clone();
        // Not under a running game or task: files in use cannot be deleted.
        if self.tasks.lock().get(&id).is_some_and(|t| !t.phase().is_final()) || self.running.lock().contains_key(&id) {
            return;
        }
        let Some(info) = self.installs.lock().get(&id).cloned() else {
            return;
        };
        // Deleting a large game takes a while: until it is done the game
        // is neither started, repaired, moved nor uninstalled a second time.
        if !self.uninstalling.lock().insert(id.clone()) {
            return;
        }
        let me = self.clone();
        let entry = entry.clone();
        std::thread::spawn(move || {
            let res = task::uninstall(&info.path);
            if res.is_ok() {
                // `<game>\<server>` layout: the game folder goes too once its last
                // server is gone (remove_dir only removes an empty folder).
                if let Some(parent) = info.path.parent() {
                    let root = me.settings.lock().install_root();
                    if parent != root && parent.starts_with(&root) {
                        let _ = std::fs::remove_dir(parent);
                    }
                }
                {
                    let mut s = me.settings.lock();
                    s.game(&id).install_path = None;
                    s.save();
                }
                // What a task that failed says is of a game that is gone,
                // and so is the folder `forget_empty_install` would look at.
                me.take_ended_task(&id);
            }
            // After a failure the game stays listed, to be uninstalled again.
            me.uninstalling.lock().remove(&id);
            me.refresh_install(&id, entry.config.as_ref());
            match res {
                Ok(()) => me.toast(me.tr("已卸载", "Uninstalled")),
                Err(e) => me.toast(format!("{} {:#}", me.tr("卸载未完成：", "Could not uninstall completely:"), e)),
            }
        });
    }

    /// Ask the build API how large each category is (for the install dialog).
    pub fn fetch_sizes(
        self: &Arc<Self>,
        entry: &Arc<GameEntry>,
        out: SizesSlot,
    ) {
        let region = entry.region();
        *out.lock() = None;
        let Some(branch) = entry.branch.as_ref().and_then(|b| b.main.clone()) else {
            *out.lock() = Some(Err("the server lists no version of this game".into()));
            return;
        };
        let me = self.clone();
        self.rt.spawn(async move {
            let sizes = me.api.sophon_build(region, &branch).await.map(|build| {
                let all_langs: Vec<String> = task::audio_languages(&branch);
                task::select_manifests(&build, &branch, &all_langs)
                    .iter()
                    .map(|m| PackageSize {
                        field: m.matching_field.clone(),
                        download: m.compressed_size(),
                        installed: m.uncompressed_size(),
                    })
                    .collect()
            });
            // An answer either way: the dialog must not wait for ever.
            *out.lock() = Some(sizes.map_err(|e| format!("{:#}", e)));
            me.ctx.request_repaint();
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// A game as a launcher lists it: (id, biz, servers as (id, package, name)).
    type Listed<'a> = (&'a str, &'a str, &'a [(&'a str, &'a str, &'a str)]);

    /// What a launcher says of its games.
    fn raw(games: &[Listed<'_>]) -> RawCatalog {
        let mut ids: Vec<&str> = Vec::new();
        let listed: Vec<_> = games
            .iter()
            .map(|(id, biz, servers)| {
                ids.extend(if servers.is_empty() { vec![*id] } else { servers.iter().map(|s| s.0).collect() });
                let servers: Vec<_> = servers
                    .iter()
                    .map(|(id, package, name)| json!({"game_id": id, "package_name": package, "i18n_description": name, "auto_scan_registry_key": format!("reg {}", id)}))
                    .collect();
                json!({"id": id, "biz": biz, "display": {"name": format!("name of {}", id)}, "game_server_configs": servers})
            })
            .collect();
        let of = |what: &dyn Fn(&str) -> serde_json::Value| ids.iter().map(|id| what(id)).collect::<Vec<_>>();
        RawCatalog {
            games: json!({ "games": listed }),
            basic: json!({ "game_info_list": of(&|id| json!({"game": {"id": id}, "backgrounds": [{"background": {"url": format!("https://x/{}.webp", id)}}]})) }),
            branches: json!({ "game_branches": of(&|id| json!({"game": {"id": id}, "main": {"tag": format!("1.0-{}", id)}})) }),
            configs: json!({ "launch_configs": of(&|id| json!({"game": {"id": id}, "exe_file_name": format!("{}.exe", id)})) }),
            fetched: 0,
        }
    }

    fn ready(source: Source, raw: &RawCatalog) -> SourceState {
        SourceState::Ready(entries_of(source, raw, Lang::En).unwrap())
    }

    const HONKAI: &[(&str, &str, &str)] = &[("g4", "glb_official", "Europe & Americas"), ("g5", "jp_official", "JP Server "), ("g6", "new_official", "New")];

    fn sources() -> HashMap<Source, SourceState> {
        let global = raw(&[("g2", "hkrpg_global", &[]), ("g1", "hk4e_global", &[]), ("g4", "bh3_global", HONKAI)]);
        let china = raw(&[("c2", "hkrpg_cn", &[]), ("c1", "hk4e_cn", &[]), ("c4", "bh3_cn", &[]), ("c9", "new_cn", &[])]);
        let mut bili = raw(&[("b1", "hk4e_cn", &[])]);
        bili.basic = serde_json::Value::Null;
        HashMap::from([
            (Source::Global, ready(Source::Global, &global)),
            (Source::China, ready(Source::China, &china)),
            (Source::BiliGenshin, ready(Source::BiliGenshin, &bili)),
        ])
    }

    /// The games and their servers, as `key: id id id`.
    fn listed(state: &CatalogState) -> Vec<String> {
        let CatalogState::Ready(catalog) = state else { return vec!["not ready".into()] };
        let ids = |g: &GameGroup| g.servers.iter().map(|s| s.game.id.as_str()).collect::<Vec<_>>().join(" ");
        catalog.games.iter().map(|g| format!("{}: {}", g.key, ids(g))).collect()
    }

    /// A folder to put a pretended game in, gone again afterwards.
    struct Scratch(PathBuf);

    impl Scratch {
        fn new(name: &str) -> Self {
            let dir = std::env::temp_dir().join(format!("hoyomi-test-app-{}-{}", name, std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            Scratch(dir)
        }

        /// A game folder below it, with these files in it.
        fn game(&self, name: &str, files: &[(&str, &str)]) -> PathBuf {
            let dir = self.0.join(name);
            std::fs::create_dir_all(&dir).unwrap();
            for (rel, text) in files {
                let path = dir.join(rel);
                std::fs::create_dir_all(path.parent().unwrap()).unwrap();
                std::fs::write(path, text).unwrap();
            }
            dir
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    const RECORD: &str = ".hoyomi/state.json";
    const WHOLE: &str = r#"{"tag":"4.8.0","fields":["game"],"in_progress":null}"#;
    const BEGUN: &str = r#"{"tag":"","in_progress":"4.8.0","total_bytes":100,"done_bytes":40}"#;

    #[test]
    fn a_game_folder_is_read_for_what_it_holds() {
        let scratch = Scratch::new("holds");
        let look = |dir: PathBuf| InstallInfo::read(dir, Some("Game.exe"));
        // Installed by the launcher.
        let whole = look(scratch.game("whole", &[(RECORD, WHOLE), ("Game.exe", "x")]));
        assert_eq!((whole.reach, whole.complete(), whole.has_exe), (Reach::There, true, true));
        assert_eq!((whole.standing(false), whole.holds_nothing()), (Standing::Installed, false));
        // An install that was begun.
        let begun = look(scratch.game("begun", &[(RECORD, BEGUN)]));
        assert!(begun.reachable() && begun.never_finished() && !begun.has_exe);
        assert_eq!((begun.standing(false), begun.holds_nothing()), (Standing::Begun, false));
        // Located by the user: the game's files and no record.
        let located = look(scratch.game("located", &[("Game.exe", "x")]));
        assert!(located.reachable() && located.state.is_none() && located.has_exe);
        assert_eq!((located.standing(false), located.holds_nothing()), (Standing::Begun, false));
        // A record that does not read as one is no record: the files are still there to be taken over.
        let spoilt = look(scratch.game("spoilt", &[(RECORD, "{\"tag\":"), ("Game.exe", "x")]));
        assert!(spoilt.reachable() && spoilt.state.is_none() && spoilt.has_exe);
        // The program is looked for by the server's name inside the folder only.
        let outside = InstallInfo::read(scratch.game("outside", &[]), Some("..\\whole\\Game.exe"));
        assert!(!outside.has_exe);
        // A folder in which nothing has been put.
        let bare = look(scratch.game("bare", &[]));
        assert_eq!((bare.reach, bare.standing(false), bare.holds_nothing()), (Reach::There, Standing::Begun, true));
    }

    #[test]
    fn a_folder_that_is_not_there_is_not_a_game_that_is_not_installed() {
        let scratch = Scratch::new("gone");
        // Deleted, on a drive that is there.
        let dir = scratch.game("deleted", &[(RECORD, WHOLE), ("Game.exe", "x")]);
        std::fs::remove_dir_all(&dir).unwrap();
        let gone = InstallInfo::read(dir, Some("Game.exe"));
        assert_eq!((gone.reach, gone.reachable(), gone.complete(), gone.never_finished()), (Reach::Gone, false, false, false));
        assert_eq!(gone.standing(false), Standing::Unreachable, "neither installed nor begun");
        assert!(gone.holds_nothing(), "known to hold nothing");
        // Unless a task is at work that has yet to make the folder.
        assert_eq!(gone.standing(true), Standing::Begun);
        // A file by the folder's name.
        let file = scratch.game("x", &[("file", "x")]).join("file");
        assert_eq!(Reach::of(&file), Reach::Gone);
        // A path that begins nowhere is on no drive that could be missing.
        assert_eq!(Reach::of(Path::new("no such folder here\\game")), Reach::Gone);
    }

    #[cfg(windows)]
    #[test]
    fn a_folder_on_a_drive_that_is_not_there_is_out_of_reach() {
        // A drive letter this PC has nothing on; one that has them all in
        // use cannot run this.
        let Some(letter) = ('D'..='Z').rev().find(|l| std::fs::metadata(format!("{}:\\", l)).is_err()) else { return };
        let away = InstallInfo::read(PathBuf::from(format!("{}:\\Games\\Honkai Star Rail\\China", letter)), Some("StarRail.exe"));
        assert_eq!((away.reach, away.reachable(), away.complete()), (Reach::Offline, false, false));
        assert_eq!(away.standing(false), Standing::Unreachable);
        // The whole game may be there: nothing is to be done as if it were not.
        assert!(!away.holds_nothing());
    }

    #[cfg(windows)]
    #[test]
    fn a_record_that_will_not_be_read_is_not_waited_for_where_the_interface_is_drawn() {
        use std::os::windows::fs::OpenOptionsExt;
        let scratch = Scratch::new("held");
        let dir = scratch.game("held", &[(RECORD, WHOLE), ("Game.exe", "x")]);
        // Held by another program, for longer than a click may take.
        let held = std::fs::OpenOptions::new().read(true).share_mode(0).open(dir.join(RECORD)).unwrap();
        let began = Instant::now();
        let info = InstallInfo::read_at_once(dir.clone(), Some("Game.exe"));
        assert!(began.elapsed() < Duration::from_secs(1), "{:?}", began.elapsed());
        // Out of reach for now: not a folder with no game in it, to be forgotten.
        assert_eq!((info.reach, info.complete()), (Reach::Offline, false));
        assert!(!info.holds_nothing());
        // Let go, it reads as what it is.
        drop(held);
        let info = InstallInfo::read_at_once(dir, Some("Game.exe"));
        assert_eq!((info.reach, info.complete(), info.has_exe), (Reach::There, true, true));
    }

    #[test]
    fn a_task_that_has_ended_is_told_of_once_and_kept_until_seen() {
        // (told now, taken off show), for (phase, told before, its home page on show).
        let acknowledge = |phase, told, at_home| acknowledge(phase, told, at_home, false);
        // Finished while another page was open: said there, and kept as a mark.
        assert_eq!(acknowledge(Phase::Done, false, false), (true, false));
        assert_eq!(acknowledge(Phase::Done, true, false), (false, false), "not said twice");
        // Its game's home page is looked at: the mark goes.
        assert_eq!(acknowledge(Phase::Done, true, true), (false, true));
        // Finished with its own page on show: said and gone at once.
        assert_eq!(acknowledge(Phase::Done, false, true), (true, true));
        // A failure stays until it is dismissed; its own page says it in full.
        assert_eq!(acknowledge(Phase::Failed, false, false), (true, false));
        assert_eq!(acknowledge(Phase::Failed, true, false), (false, false));
        assert_eq!(acknowledge(Phase::Failed, false, true), (false, false));
        // Cancelled: nothing to say, nothing to keep, wherever the user is.
        assert_eq!(acknowledge(Phase::Cancelled, false, false), (false, true));
        assert_eq!(acknowledge(Phase::Cancelled, false, true), (false, true));
        // Still at work.
        for phase in [Phase::Preparing, Phase::Scanning, Phase::Reusing, Phase::Downloading, Phase::Finalizing] {
            assert_eq!(acknowledge(phase, false, true), (false, false), "{:?}", phase);
        }
    }

    #[test]
    fn a_task_the_shutdown_stopped_is_left_as_it_is() {
        // The launcher goes to make way for a newer one, which goes on with
        // the install: stopped for that, it is not dismissed like one the
        // user stopped, or the folder chosen for it would be forgotten.
        for at_home in [false, true] {
            assert_eq!(acknowledge(Phase::Cancelled, false, at_home, true), (false, false));
            // Nor is anything else said or taken off show by a launcher on its way out.
            for phase in [Phase::Done, Phase::Failed, Phase::Downloading] {
                assert_eq!(acknowledge(phase, false, at_home, true), (false, false), "{:?}", phase);
            }
        }
    }

    #[test]
    fn only_a_task_that_explains_it_excuses_a_folder_that_was_not_found() {
        use TaskKind::*;
        let all = [Install, Update, Repair, Preload, Move];
        // At work: the folder may be yet to be made, or the task about to fail over it.
        for kind in all {
            for phase in [Phase::Preparing, Phase::Scanning, Phase::Reusing, Phase::Downloading, Phase::Finalizing] {
                for reach in [Reach::Gone, Reach::Offline] {
                    assert!(accounts_for(Some((kind, phase)), reach), "{:?} {:?} {:?}", kind, phase, reach);
                }
            }
        }
        for phase in [Phase::Failed, Phase::Cancelled, Phase::Done] {
            // An install that ended before it made its folder (leave to
            // write there was declined): that is no folder gone missing.
            assert!(accounts_for(Some((Install, phase)), Reach::Gone), "{:?}", phase);
            // The drive dropped under it: out of reach, whatever failed.
            for kind in all {
                assert!(!accounts_for(Some((kind, phase)), Reach::Offline), "{:?} {:?}", kind, phase);
            }
            // A game that was there, and whose folder is gone after an update or a repair failed.
            for kind in [Update, Repair, Preload, Move] {
                assert!(!accounts_for(Some((kind, phase)), Reach::Gone), "{:?} {:?}", kind, phase);
            }
        }
        assert!(!accounts_for(None, Reach::Gone) && !accounts_for(None, Reach::Offline));
        // So a drive that dropped under an update shows as what it is, in
        // the list of servers too, while the failure is still on show.
        let scratch = Scratch::new("excuse");
        let dir = scratch.game("was here", &[]);
        std::fs::remove_dir_all(&dir).unwrap();
        let gone = InstallInfo::read(dir, Some("Game.exe"));
        let standing = |task| gone.standing(accounts_for(task, gone.reach));
        assert_eq!(standing(Some((Update, Phase::Failed))), Standing::Unreachable);
        assert_eq!(standing(Some((Install, Phase::Failed))), Standing::Begun);
        assert_eq!(standing(Some((Install, Phase::Preparing))), Standing::Begun);
        assert_eq!(standing(None), Standing::Unreachable);
    }

    #[test]
    fn the_log_says_a_folder_is_missing_when_one_is() {
        use FolderNote::*;
        let (gone, off, there) = (Some(Reach::Gone), Some(Reach::Offline), Some(Reach::There));
        let mut noted = HashSet::new();
        // The first look at start-up: a folder on record that is not found is what the line is for.
        assert_eq!(folder_note(&mut noted, "a", None, gone, false), Some(Missing));
        // Once, not with every look that finds the same.
        assert_eq!(folder_note(&mut noted, "a", gone, gone, false), None);
        // Another way of not being there is said again.
        assert_eq!(folder_note(&mut noted, "a", gone, off, false), Some(Missing));
        // Back, once.
        assert_eq!(folder_note(&mut noted, "a", off, there, false), Some(Back));
        assert_eq!(folder_note(&mut noted, "a", there, there, false), None);
        assert!(noted.is_empty());

        // A new install: the folder chosen for it is yet to be made, and is not missing.
        assert_eq!(folder_note(&mut noted, "b", None, gone, true), None);
        // Nor is it "there again" when the install has made it.
        assert_eq!(folder_note(&mut noted, "b", gone, there, false), None);
        // The same over a folder that was on record before and held nothing.
        assert_eq!(folder_note(&mut noted, "b", there, gone, true), None);
        assert_eq!(folder_note(&mut noted, "b", gone, there, true), None);
        // An install that ended without making its folder leaves nothing to note either.
        assert_eq!(folder_note(&mut noted, "c", None, gone, true), None);
        assert_eq!(folder_note(&mut noted, "c", gone, gone, false), None);
        assert!(noted.is_empty());

        // Each game for itself; one that is forgotten while missing is not "back" in its next folder.
        assert_eq!(folder_note(&mut noted, "a", there, off, false), Some(Missing));
        assert_eq!(folder_note(&mut noted, "d", there, gone, false), Some(Missing));
        assert_eq!(folder_note(&mut noted, "d", gone, None, false), None);
        assert_eq!(folder_note(&mut noted, "d", None, gone, true), None);
        assert_eq!(folder_note(&mut noted, "d", gone, there, false), None);
        assert_eq!(folder_note(&mut noted, "a", off, there, true), Some(Back));
        // A drive that drops under an install is noted, and noted as back.
        assert_eq!(folder_note(&mut noted, "e", there, off, true), Some(Missing));
        assert_eq!(folder_note(&mut noted, "e", off, off, false), None);
        assert_eq!(folder_note(&mut noted, "e", off, there, false), Some(Back));
    }

    #[test]
    fn an_empty_folder_is_not_forgotten_from_under_what_came_after() {
        let read = Path::new("D:\\Games\\Honkai Star Rail\\China");
        let ended = GameTask::new(TaskKind::Install, "a".into(), "4.8.0".into());
        // Dismissed, and nothing has happened since: forgotten.
        assert!(may_forget(Some(read), read, None, Some(&ended)));
        // As the launcher goes, the task is still on show: itself, no other.
        assert!(may_forget(Some(read), read, Some(&ended), Some(&ended)));
        // While the disk was read, the user began the install again in the same folder.
        let again = GameTask::new(TaskKind::Install, "a".into(), "4.8.0".into());
        assert!(!may_forget(Some(read), read, Some(&again), Some(&ended)));
        // ... or chose another folder, or located the game somewhere.
        assert!(!may_forget(Some(Path::new("E:\\Games\\China")), read, None, Some(&ended)));
        // ... or had the folder forgotten already.
        assert!(!may_forget(None, read, None, Some(&ended)));
        // An install left by the launcher before this one that is not gone
        // on with: forgotten, unless a task is on show for the game by now.
        assert!(may_forget(Some(read), read, None, None));
        assert!(!may_forget(Some(read), read, Some(&again), None));
    }

    #[test]
    fn a_game_is_named_with_its_server_where_it_has_several() {
        let CatalogState::Ready(catalog) = put_together(&sources(), Lang::En, false) else { panic!() };
        // One server: the name says it all.
        assert_eq!(catalog.title_of("c9", Lang::En).as_deref(), Some("name of c9"));
        // Several: which of them, as the list of servers names it.
        assert_eq!(catalog.title_of("g2", Lang::En).as_deref(), Some("name of g2 · Global"));
        assert_eq!(catalog.title_of("c2", Lang::En).as_deref(), Some("name of c2 · Mainland China"));
        assert_eq!(catalog.title_of("b1", Lang::En).as_deref(), Some("name of b1 · Bilibili"));
        assert_eq!(catalog.title_of("g5", Lang::En).as_deref(), Some("name of g4 · JP Server"));
        assert_eq!(catalog.title_of("c2", Lang::Zh).as_deref(), Some("name of c2 · 国服"));
        assert_eq!(catalog.title_of("no such id", Lang::En), None);
    }

    #[test]
    fn a_play_session_is_counted_once_by_whoever_ends_it() {
        let began = Instant::now();
        let from = |since: Instant| Session { since, process: None };
        let mut running = HashMap::from([("a".to_string(), from(began)), ("b".to_string(), from(began + Duration::from_secs(600)))]);
        let mut s = Settings::default();
        s.game("a").playtime_secs = 3600;
        // The launcher shuts down three hours and seven seconds in: both count up to then.
        let quit = began + Duration::from_secs(3 * 3600 + 7);
        for id in ["a", "b"] {
            let secs = end_session(&mut running, id, quit).unwrap();
            count_play(&mut s, id, secs, 1_800_000_000);
        }
        assert_eq!((s.games["a"].playtime_secs, s.games["b"].playtime_secs), (3600 + 3 * 3600 + 7, 3 * 3600 + 7 - 600));
        assert_eq!(s.games["a"].last_played, Some(1_800_000_000));
        assert!(running.is_empty());
        // The game exits a moment later, in the same process: nothing is left for its thread to count.
        assert_eq!(end_session(&mut running, "a", quit + Duration::from_secs(2)), None);
        assert_eq!(s.games["a"].playtime_secs, 4 * 3600 + 7);
        // The usual way round: the game exits, and a shutdown after it finds no session.
        running.insert("a".to_string(), from(began));
        assert_eq!(end_session(&mut running, "a", began + Duration::from_secs(59)), Some(59));
        assert_eq!(end_session(&mut running, "a", began + Duration::from_secs(90)), None);
        // A game that was never started has none, and a clock that reads earlier than the start counts nothing.
        assert_eq!(end_session(&mut running, "c", quit), None);
        running.insert("c".to_string(), from(quit));
        assert_eq!(end_session(&mut running, "c", began), Some(0));
        // A total that is already as large as it can be stays there.
        s.game("b").playtime_secs = u64::MAX - 1;
        count_play(&mut s, "b", 10, 5);
        assert_eq!((s.games["b"].playtime_secs, s.games["b"].last_played), (u64::MAX, Some(5)));
    }

    #[test]
    fn a_game_left_running_across_a_restart_is_counted_once_and_in_full() {
        // A session of 2 h 30 min in all. An hour in, the launcher is updated: it counts
        // the hour as it goes and leaves the game with its clock set going anew then.
        let began = Instant::now() + Duration::from_secs(10_000);
        let handed_at = 1_800_000_000;
        let mut first = HashMap::from([("a".to_string(), Session { since: began, process: None })]);
        let mut s = Settings::default();
        let quit = began + Duration::from_secs(3600);
        count_play(&mut s, "a", end_session(&mut first, "a", quit).unwrap(), handed_at);
        // The launcher started in its place is there four seconds later and takes the
        // game up from where the first stopped counting, not from its own start.
        let started = quit + Duration::from_secs(4);
        let since = resumed_clock(handed_at, handed_at + 4, started);
        assert_eq!(since, quit);
        let mut second = HashMap::from([("a".to_string(), Session { since, process: None })]);
        // The game exits an hour and a half after the update.
        let exited = quit + Duration::from_secs(5400);
        count_play(&mut s, "a", end_session(&mut second, "a", exited).unwrap(), handed_at + 5400);
        assert_eq!(s.games["a"].playtime_secs, 9000);
        // Updated again while the game still runs: the second launcher counts its part
        // likewise, and nothing is left for the thread that waits in it.
        assert_eq!(end_session(&mut second, "a", exited + Duration::from_secs(1)), None);
        // A clock that was set back between the two launchers: counted from the start of
        // the second, never from a time yet to come.
        assert_eq!(resumed_clock(handed_at, handed_at - 500, started), started);
        // And never from further back than a note is followed at all.
        let longest = Duration::from_secs(handover::FRESH_SECS as u64);
        assert_eq!(resumed_clock(handed_at, handed_at + 86_400, started), started - longest);
        assert_eq!(resumed_clock(i64::MIN, i64::MAX, started), started - longest);
    }

    #[test]
    fn a_game_with_several_servers_is_one_game_on_each() {
        let global = raw(&[("g1", "hk4e_global", &[]), ("g4", "bh3_global", HONKAI)]);
        let entries = entries_of(Source::Global, &global, Lang::En).unwrap();
        let seen: Vec<_> = entries.iter().map(|e| (e.game.id.as_str(), e.package.as_str(), e.server.as_str())).collect();
        assert_eq!(seen, [("g1", "", ""), ("g4", "glb_official", "Europe & Americas"), ("g5", "jp_official", "JP Server"), ("g6", "new_official", "New")]);
        // Each with its own version, executable, picture and settings.
        let jp = &entries[2];
        assert_eq!(jp.branch.as_ref().unwrap().main.as_ref().unwrap().tag, "1.0-g5");
        assert_eq!(jp.config.as_ref().unwrap().exe_file_name, "g5.exe");
        assert_eq!((jp.background.as_str(), jp.product.as_str()), ("https://x/g5.webp", "reg g5"));
        assert_eq!((jp.game.biz.as_str(), jp.key(), jp.game.display.name.as_str()), ("bh3_global", "bh3", "name of g4"));
        assert_eq!(jp.news, (Source::Global, "g5".to_string()));
        // And a folder of its own; the first where it always was.
        let folders: Vec<_> = entries.iter().map(|e| e.folder().to_string_lossy().replace('\\', "/")).collect();
        assert_eq!(folders, ["Genshin Impact/Global", "Honkai Impact 3rd/Global", "Honkai Impact 3rd/Japan", "Honkai Impact 3rd/new_official"]);
        assert_eq!(install_subdir("hk4e_cn", Source::BiliGenshin, ""), PathBuf::from("Genshin Impact").join("Bilibili"));
        assert_eq!(install_subdir("hk4e_cn", Source::China, ""), PathBuf::from("Genshin Impact").join("China"));
        assert_eq!(install_subdir("bh3_global", Source::Global, "..\\up"), PathBuf::from("Honkai Impact 3rd").join("Global"));
    }

    #[test]
    fn the_servers_of_a_game_come_from_every_launcher() {
        let sources = sources();
        assert_eq!(
            listed(&put_together(&sources, Lang::En, false)),
            ["hkrpg: g2 c2", "hk4e: g1 c1 b1", "bh3: g4 g5 g6 c4", "new: c9"],
            "as the launchers list them, the reader's side first"
        );
        assert_eq!(listed(&put_together(&sources, Lang::Zh, false)), ["hkrpg: c2 g2", "hk4e: c1 b1 g1", "bh3: c4 g4 g5 g6", "new: c9"]);
        // Bilibili's edition shows the news and pictures of the game in China.
        let CatalogState::Ready(catalog) = put_together(&sources, Lang::En, false) else { panic!() };
        let bili = &catalog.games[1].servers[2];
        assert_eq!(bili.news, (Source::China, "c1".to_string()));
        assert_eq!((bili.background.as_str(), bili.region()), ("https://x/c1.webp", Region::China));
        assert_eq!(bili.folder(), PathBuf::from("Genshin Impact").join("Bilibili"));
    }

    #[test]
    fn one_launcher_that_answers_is_enough() {
        let mut sources = sources();
        // The side that cannot be reached is missing, the rest is there.
        sources.insert(Source::Global, SourceState::Failed("no route".into()));
        assert_eq!(listed(&put_together(&sources, Lang::En, false)), ["hkrpg: c2", "hk4e: c1 b1", "bh3: c4", "new: c9"]);
        // Bilibili's alone are waited with while the others may still answer.
        sources.insert(Source::China, SourceState::Loading);
        assert!(matches!(put_together(&sources, Lang::En, false), CatalogState::Loading));
        sources.insert(Source::China, SourceState::Failed("no route either".into()));
        assert_eq!(listed(&put_together(&sources, Lang::En, false)), ["hk4e: b1"]);
        // At the start they are all waited for a moment, so that a game does
        // not show on one server and then jump to the one chosen for it.
        assert!(matches!(put_together(&sources, Lang::En, true), CatalogState::Loading));
        sources.insert(Source::BiliStarRail, SourceState::Failed("gone".into()));
        sources.insert(Source::BiliZenless, SourceState::Failed("gone".into()));
        assert_eq!(listed(&put_together(&sources, Lang::En, true)), ["hk4e: b1"], "all have answered");
        // None at all: what went wrong.
        sources.insert(Source::BiliGenshin, SourceState::Failed("nor this".into()));
        assert!(matches!(put_together(&sources, Lang::En, false), CatalogState::Failed(why) if why == "no route"));
        sources.insert(Source::Global, SourceState::Loading);
        assert!(matches!(put_together(&sources, Lang::En, false), CatalogState::Loading));
    }
}
