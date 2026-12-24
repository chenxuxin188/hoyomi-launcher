//! Launcher state shared between the UI thread and background work, and the
//! actions the UI can trigger.

use crate::api::{self, Api, Content, Game, GameBranch, LaunchConfig, RawCatalog, Region, Source};
use crate::gamecfg;
use crate::launch;
use crate::settings::{Lang, Settings};
use crate::sophon::engine::Tuning;
use crate::task::{self, GameTask, InstallState, TaskKind, TaskParams};
use crate::update;
use crate::util;
use parking_lot::Mutex;
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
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

pub struct InstallInfo {
    pub path: PathBuf,
    pub state: Option<InstallState>,
    pub has_exe: bool,
}

impl InstallInfo {
    /// Whether a version of the game is there in full, rather than an
    /// install of it having only been begun.
    pub fn complete(&self) -> bool {
        self.state.as_ref().is_some_and(|s| !s.tag.is_empty())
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
    pub tasks: Mutex<HashMap<String, Arc<GameTask>>>,
    pub running: Mutex<HashMap<String, Instant>>,
    /// Games being uninstalled: nothing else is started on them meanwhile.
    uninstalling: Mutex<std::collections::HashSet<String>>,
    /// A passing notice, and when it was first on show: its time runs from
    /// then, so one raised while the window was away is not missed.
    pub toast: Mutex<Option<(String, Option<Instant>)>>,
    /// Launcher self-update.
    pub update: Mutex<update::State>,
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
            tasks: Mutex::new(HashMap::new()),
            running: Mutex::new(HashMap::new()),
            uninstalling: Mutex::new(Default::default()),
            toast: Mutex::new(None),
            update: Mutex::new(update::State::Idle),
        })
    }

    /// Stop every running task and wait (up to `timeout`) until they have
    /// wound down, so the resume journals are flushed before the process ends.
    pub fn shutdown(&self, timeout: Duration) {
        self.flush_settings(true);
        let tasks: Vec<Arc<GameTask>> = self.tasks.lock().values().cloned().collect();
        for t in &tasks {
            t.cancel();
        }
        let deadline = Instant::now() + timeout;
        while tasks.iter().any(|t| !t.phase().is_final()) && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(50));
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

    /// Exit and start the launcher again (after it has replaced its own exe).
    pub fn restart(&self) -> ! {
        self.flush_settings(true);
        crate::tray::remove();
        self.shutdown(Duration::from_secs(3));
        crate::instance::release();
        if let Ok(exe) = std::env::current_exe() {
            let args: Vec<String> = std::env::args().skip(1).collect();
            let _ = crate::setup::launch(&exe, &args);
        }
        std::process::exit(0)
    }

    /// Look for a new version of the launcher if that was last done long
    /// enough ago: one that stays open for days still hears of updates.
    pub fn check_update_if_due(self: &Arc<Self>) {
        let due = self.update_asked.lock().is_none_or(|at| at.elapsed() >= UPDATE_EVERY);
        let idle = matches!(*self.update.lock(), update::State::Idle | update::State::UpToDate | update::State::Failed(_));
        if due && idle && self.settings.lock().check_updates {
            self.check_update();
        }
    }

    pub fn check_update(self: &Arc<Self>) {
        *self.update_asked.lock() = Some(Instant::now());
        {
            let mut state = self.update.lock();
            if matches!(*state, update::State::Checking | update::State::Downloading(..)) {
                return;
            }
            *state = update::State::Checking;
        }
        let me = self.clone();
        self.rt.spawn(async move {
            let next = match update::check().await {
                Ok(Some(release)) => update::State::Available(release),
                Ok(None) => update::State::UpToDate,
                Err(e) => update::State::Failed(format!("{:#}", e)),
            };
            *me.update.lock() = next;
            me.ctx.request_repaint();
        });
    }

    /// Download the available update, replace the exe and restart.
    pub fn install_update(self: &Arc<Self>) {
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
            match update::install(&release, progress).await {
                Ok(_) => me.restart(),
                Err(e) => {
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
        *self.toast.lock() = Some((msg.into(), None));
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
            put_together(&sources, lang, patient)
        };
        *self.catalog.lock() = Some(state);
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
        }
        sources.insert(source, state);
    }
    match put_together(&sources, lang, false) {
        CatalogState::Ready(catalog) => Arc::try_unwrap(catalog).unwrap_or_else(|_| Catalog { games: Vec::new() }),
        _ => Catalog { games: Vec::new() },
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
        CatalogState::Ready(Arc::new(Catalog { games }))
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
    pub fn load_catalogs(self: &Arc<Self>, lang: Lang) {
        let mut asked = Vec::new();
        for source in Source::ALL {
            let name = Self::kept_catalog(source, lang);
            let last: Option<RawCatalog> = read_kept(&name);
            let state = match last.as_ref().and_then(|raw| self.games_from(source, raw, lang).ok()) {
                Some(games) => SourceState::Ready(games),
                None => SourceState::Loading,
            };
            self.sources.lock().insert(source, state);
            asked.push((source, name, last));
        }
        *self.catalogs_since.lock() = Some(Instant::now());
        self.merge(lang);
        for (source, name, last) in asked {
            self.fetch_catalog(source, lang, name, last);
        }
        // And without the ones still missing once the wait is over.
        let (me, generation) = (self.clone(), self.generation.load(Ordering::Relaxed));
        self.rt.spawn(async move {
            tokio::time::sleep(PATIENCE + Duration::from_millis(50)).await;
            if me.generation.load(Ordering::Relaxed) == generation {
                me.merge(lang);
                me.ctx.request_repaint();
            }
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
            let answer = answer.and_then(|(raw, whole)| Ok((me.games_from(source, &raw, lang)?, raw, whole)));
            if me.generation.load(Ordering::Relaxed) != generation {
                return;
            }
            match answer {
                Ok((games, raw, whole)) => {
                    keep(&name, &raw);
                    me.catalogs_asked.lock().insert(source, Asked::now(whole));
                    me.sources.lock().insert(source, SourceState::Ready(games));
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
            me.merge(lang);
            me.ctx.request_repaint();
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
    pub fn refresh_install(&self, game_id: &str, config: Option<&LaunchConfig>) {
        let path = self
            .settings
            .lock()
            .games
            .get(game_id)
            .and_then(|g| g.install_path.clone());
        let mut installs = self.installs.lock();
        match path {
            None => {
                installs.remove(game_id);
            }
            Some(path) => {
                // The name is the server's: it is looked for inside the folder only.
                let has_exe = config
                    .and_then(|c| util::safe_join(&path, &c.exe_file_name))
                    .is_some_and(|exe| exe.is_file());
                let state = InstallState::load(&path);
                installs.insert(
                    game_id.to_string(),
                    Arc::new(InstallInfo {
                        path,
                        state,
                        has_exe,
                    }),
                );
            }
        }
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

    pub fn start_task(self: &Arc<Self>, entry: &Arc<GameEntry>, kind: TaskKind) {
        let id = entry.game.id.clone();
        if self.uninstalling(&id) {
            return;
        }
        if let Some(t) = self.tasks.lock().get(&id) {
            if !t.phase().is_final() {
                return;
            }
        }
        if kind == TaskKind::Move {
            // Needs a target folder: see `move_game`.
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
        let (dir, langs, mem, root) = {
            let mut s = self.settings.lock();
            let mem = s.mem_budget_mb.clamp(64, 4096) * 1024 * 1024;
            let root = s.install_root();
            let gs = s.game(&id);
            (gs.install_path.clone(), gs.audio_langs.clone(), mem, root)
        };
        let Some(dir) = dir else {
            self.toast(self.tr("尚未设置安装目录", "Install folder is not set"));
            return;
        };
        self.apply_tuning();
        let task = GameTask::new(kind, id.clone());
        self.tasks.lock().insert(id.clone(), task.clone());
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
        };
        let me = self.clone();
        let entry = entry.clone();
        self.rt.spawn(async move {
            task::run(task, params).await;
            me.refresh_install(&entry.game.id, entry.config.as_ref());
            me.ctx.request_repaint();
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
        let task = GameTask::new(TaskKind::Move, id.clone());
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
        if self.uninstalling(&id) {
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
        self.running.lock().insert(id.clone(), Instant::now());
        let me = self.clone();
        let entry = entry.clone();
        std::thread::spawn(move || {
            let start = Instant::now();
            // Out of the way only once the game has started: a launcher that
            // had minimized itself would be telling nobody why it did not.
            let res = launch::launch_and_wait(&exe, &args, || {
                if minimize {
                    me.ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(true));
                }
            });
            let secs = start.elapsed().as_secs();
            me.running.lock().remove(&id);
            // A first run has just created the game's settings.
            me.apply_pending_language(&entry);
            {
                let mut s = me.settings.lock();
                let gs = s.game(&id);
                if res.is_ok() {
                    gs.playtime_secs += secs;
                    gs.last_played = Some(util::now_unix());
                }
                s.save();
            }
            if let Err(e) = res {
                me.toast(format!("{:#}", e));
            }
            me.ctx.request_repaint();
        });
    }

    pub fn uninstall(self: &Arc<Self>, entry: &Arc<GameEntry>) {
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
                let mut s = me.settings.lock();
                s.game(&id).install_path = None;
                s.save();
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
        out: Arc<Mutex<Option<Result<Vec<PackageSize>, String>>>>,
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

    /// What a launcher says of its games: (id, biz, servers as (id, package, name)).
    fn raw(games: &[(&str, &str, &[(&str, &str, &str)])]) -> RawCatalog {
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
