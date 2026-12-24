//! Launcher state shared between the UI thread and background work, and the
//! actions the UI can trigger.

use crate::api::{self, Api, Content, Game, GameBranch, LaunchConfig, RawCatalog, Region};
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

pub struct GameEntry {
    pub game: Game,
    pub branch: Option<GameBranch>,
    pub config: Option<LaunchConfig>,
    pub background: String,
    /// Looping video for the wallpaper; empty when the game has none.
    pub video: String,
    /// Logo and slogan drawn over the wallpaper; may be empty.
    pub theme: String,
}

pub struct Catalog {
    pub games: Vec<Arc<GameEntry>>,
}

/// How long what the server said is taken to hold. Asked again after that,
/// the next time the window is looked at.
const FRESH: Duration = Duration::from_secs(30 * 60);
/// How soon to ask again after the server could not be reached.
const RETRY: Duration = Duration::from_secs(60);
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
    pub catalogs: Mutex<HashMap<Region, CatalogState>>,
    /// Per game id; `None` while loading.
    pub contents: Mutex<HashMap<String, Option<Arc<Content>>>>,
    catalogs_asked: Mutex<HashMap<Region, Asked>>,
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

/// Where a game goes below the install root: `<game>\<region>`, for example
/// `Genshin Impact\Global`. The names do not follow the UI language, so the
/// folder stays the same whichever language the launcher is in.
pub fn install_subdir(biz: &str, region: Region) -> PathBuf {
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
    let region = match region {
        Region::Global => "Global",
        Region::China => "China",
    };
    PathBuf::from(game).join(region)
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
            catalogs: Mutex::new(HashMap::new()),
            contents: Mutex::new(HashMap::new()),
            catalogs_asked: Mutex::new(HashMap::new()),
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
        self.catalogs.lock().clear();
        self.contents.lock().clear();
        self.catalogs_asked.lock().clear();
        self.contents_asked.lock().clear();
    }

    fn catalog_from(&self, raw: &RawCatalog, lang: Lang) -> anyhow::Result<Catalog> {
        let api::CatalogParts { games, basic, branches, configs } = raw.parse()?;
        let entries: Vec<Arc<GameEntry>> = games
            .into_iter()
            .map(|mut g| {
                if lang == Lang::Zh && g.display.name.is_ascii() {
                    if let Some(name) = zh_name(&g.biz) {
                        g.display.name = name.to_string();
                    }
                }
                let wallpaper = basic
                    .iter()
                    .find(|b| b.game.id == g.id)
                    .and_then(|b| b.backgrounds.first())
                    .filter(|b| !b.background.url.is_empty());
                let background = wallpaper
                    .map(|b| b.background.url.clone())
                    .unwrap_or_else(|| g.display.background.url.clone());
                let video = wallpaper.map(|b| b.video.url.clone()).unwrap_or_default();
                let theme = wallpaper.map(|b| b.theme.url.clone()).unwrap_or_default();
                Arc::new(GameEntry {
                    branch: branches.iter().find(|b| b.game.id == g.id).cloned(),
                    config: configs.iter().find(|c| c.game.id == g.id).cloned(),
                    background,
                    video,
                    theme,
                    game: g,
                })
            })
            .collect();
        for e in &entries {
            self.refresh_install(&e.game.id, e.config.as_ref());
        }
        Ok(Catalog { games: entries })
    }

    /// The games of a region: at once those the server named the last time
    /// it was asked, if that is known, and then those it names now.
    pub fn load_catalog(self: &Arc<Self>, region: Region, lang: Lang) {
        let name = format!("catalog-{}-{}", region.key(), lang.api_code(region));
        let last: Option<RawCatalog> = read_kept(&name);
        let state = match last.as_ref().and_then(|raw| self.catalog_from(raw, lang).ok()) {
            Some(catalog) => CatalogState::Ready(Arc::new(catalog)),
            None => CatalogState::Loading,
        };
        self.catalogs.lock().insert(region, state);
        self.fetch_catalog(region, lang, name, last);
    }

    /// Ask the server again if what is on show has aged. Costs nothing
    /// otherwise; the interface calls it whenever it lays itself out, which
    /// it does not do while nobody looks.
    pub fn refresh_catalog(self: &Arc<Self>, region: Region, lang: Lang) {
        if !Asked::due(self.catalogs_asked.lock().get(&region)) {
            return;
        }
        let name = format!("catalog-{}-{}", region.key(), lang.api_code(region));
        let last = read_kept(&name);
        self.fetch_catalog(region, lang, name, last);
    }

    fn fetch_catalog(self: &Arc<Self>, region: Region, lang: Lang, name: String, last: Option<RawCatalog>) {
        // Marked as had until it is known not to be: nobody asks twice.
        self.catalogs_asked.lock().insert(region, Asked::now(true));
        let generation = self.generation.load(Ordering::Relaxed);
        let me = self.clone();
        self.rt.spawn(async move {
            let answer = me.api.catalog(region, lang.api_code(region), last.as_ref()).await;
            let answer = answer.and_then(|(raw, whole)| Ok((me.catalog_from(&raw, lang)?, raw, whole)));
            if me.generation.load(Ordering::Relaxed) != generation {
                return;
            }
            match answer {
                Ok((catalog, raw, whole)) => {
                    keep(&name, &raw);
                    me.catalogs_asked.lock().insert(region, Asked::now(whole));
                    me.catalogs.lock().insert(region, CatalogState::Ready(Arc::new(catalog)));
                }
                Err(e) => {
                    me.catalogs_asked.lock().insert(region, Asked::now(false));
                    // What is on show stays: older, but there.
                    let mut catalogs = me.catalogs.lock();
                    if !matches!(catalogs.get(&region), Some(CatalogState::Ready(_))) {
                        catalogs.insert(region, CatalogState::Failed(format!("{:#}", e)));
                    }
                }
            }
            me.ctx.request_repaint();
        });
    }

    /// News, banners and links of a game: those of last time at once, then
    /// those of now; asked for again when they have aged, and sooner when
    /// the server could not be reached.
    pub fn load_content(self: &Arc<Self>, region: Region, game_id: &str, lang: Lang) {
        {
            let mut asked = self.contents_asked.lock();
            if !Asked::due(asked.get(game_id)) {
                return;
            }
            asked.insert(game_id.to_string(), Asked::now(true));
        }
        let name = format!("content-{}-{}-{}", region.key(), lang.api_code(region), game_id);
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
            let answer = me.api.content_raw(region, &id, lang.api_code(region)).await;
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

    pub fn start_task(self: &Arc<Self>, entry: &Arc<GameEntry>, region: Region, kind: TaskKind) {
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
            region,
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
                // `<game>\<region>` layout: drop the game folder if this was
                // its last region (remove_dir only removes an empty folder).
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
        let biz = &entry.game.biz;
        match gamecfg::apply_language(biz, gamecfg::region_of(biz), text.as_deref(), voice.as_deref()) {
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
                // `<game>\<region>` layout: the game folder goes too once its last
                // region is gone (remove_dir only removes an empty folder).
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
        region: Region,
        out: Arc<Mutex<Option<Result<Vec<PackageSize>, String>>>>,
    ) {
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
