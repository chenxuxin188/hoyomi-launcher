//! Launcher state shared between the UI thread and background work, and the
//! actions the UI can trigger.

use crate::api::{Api, Content, Game, GameBranch, LaunchConfig, Region};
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
use std::sync::atomic::Ordering;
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
    pub tuning: Arc<Tuning>,
    pub catalogs: Mutex<HashMap<Region, CatalogState>>,
    /// Per game id; `None` while loading.
    pub contents: Mutex<HashMap<String, Option<Arc<Content>>>>,
    pub installs: Mutex<HashMap<String, Arc<InstallInfo>>>,
    pub tasks: Mutex<HashMap<String, Arc<GameTask>>>,
    pub running: Mutex<HashMap<String, Instant>>,
    pub toast: Mutex<Option<(String, Instant)>>,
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
            tuning,
            catalogs: Mutex::new(HashMap::new()),
            contents: Mutex::new(HashMap::new()),
            installs: Mutex::new(HashMap::new()),
            tasks: Mutex::new(HashMap::new()),
            running: Mutex::new(HashMap::new()),
            toast: Mutex::new(None),
            update: Mutex::new(update::State::Idle),
        })
    }

    /// Stop every running task and wait (up to `timeout`) until they have
    /// wound down, so the resume journals are flushed before the process ends.
    pub fn shutdown(&self, timeout: Duration) {
        let tasks: Vec<Arc<GameTask>> = self.tasks.lock().values().cloned().collect();
        for t in &tasks {
            t.cancel();
        }
        let deadline = Instant::now() + timeout;
        while tasks.iter().any(|t| !t.phase().is_final()) && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    /// Exit and start the launcher again (after it has replaced its own exe).
    pub fn restart(&self) -> ! {
        crate::tray::remove();
        self.shutdown(Duration::from_secs(3));
        crate::instance::release();
        if let Ok(exe) = std::env::current_exe() {
            let args: Vec<String> = std::env::args().skip(1).collect();
            let _ = crate::setup::launch(&exe, &args);
        }
        std::process::exit(0)
    }

    pub fn check_update(self: &Arc<Self>) {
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
                Ok(()) => me.restart(),
                Err(e) => {
                    *me.update.lock() = update::State::Failed(format!("{:#}", e));
                    me.ctx.request_repaint();
                }
            }
        });
    }

    pub fn toast(&self, msg: impl Into<String>) {
        *self.toast.lock() = Some((msg.into(), Instant::now()));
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

    pub fn load_catalog(self: &Arc<Self>, region: Region, lang: Lang) {
        self.catalogs.lock().insert(region, CatalogState::Loading);
        let me = self.clone();
        self.rt.spawn(async move {
            let code = lang.api_code(region);
            let (games, basic, branches, configs) = tokio::join!(
                me.api.games(region, code),
                me.api.basic_info(region, code),
                me.api.branches(region),
                me.api.launch_configs(region),
            );
            let state = match games {
                Err(e) => CatalogState::Failed(format!("{:#}", e)),
                Ok(games) => {
                    let basic = basic.unwrap_or_default();
                    let branches = branches.unwrap_or_default();
                    let configs = configs.unwrap_or_default();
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
                        me.refresh_install(&e.game.id, e.config.as_ref());
                    }
                    CatalogState::Ready(Arc::new(Catalog { games: entries }))
                }
            };
            me.catalogs.lock().insert(region, state);
            me.ctx.request_repaint();
        });
    }

    pub fn load_content(self: &Arc<Self>, region: Region, game_id: &str, lang: Lang) {
        {
            let mut c = self.contents.lock();
            if c.contains_key(game_id) {
                return;
            }
            c.insert(game_id.to_string(), None);
        }
        let me = self.clone();
        let id = game_id.to_string();
        self.rt.spawn(async move {
            let content = me
                .api
                .content(region, &id, lang.api_code(region))
                .await
                .unwrap_or_default();
            me.contents.lock().insert(id, Some(Arc::new(content)));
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
                let has_exe = config
                    .map(|c| !c.exe_file_name.is_empty() && path.join(&c.exe_file_name).is_file())
                    .unwrap_or(false);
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
                // Unreachable or not a web address: the browser gets it as it is.
                _ => link,
            };
            crate::launch::open_path(&target);
        });
    }

    pub fn active_task(&self, game_id: &str) -> Option<Arc<GameTask>> {
        self.tasks.lock().get(game_id).cloned()
    }

    pub fn start_task(self: &Arc<Self>, entry: &Arc<GameEntry>, region: Region, kind: TaskKind) {
        let id = entry.game.id.clone();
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
        if self.tasks.lock().get(&id).is_some_and(|t| !t.phase().is_final()) || self.running.lock().contains_key(&id) {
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
        let me = self.clone();
        let entry = entry.clone();
        self.rt.spawn_blocking(move || {
            let from = info.path.clone();
            if task::run_move(&task, &from, &to, &grant) {
                {
                    let mut s = me.settings.lock();
                    s.game(&id).install_path = Some(to);
                    s.save();
                }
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
        let Some(info) = self.installs.lock().get(&id).cloned() else {
            return;
        };
        let Some(cfg) = entry.config.as_ref() else {
            return;
        };
        let exe = info.path.join(&cfg.exe_file_name);
        self.apply_pending_language(entry);
        let (args, minimize) = {
            let mut s = self.settings.lock();
            let minimize = s.minimize_on_launch;
            (launch::build_args(s.game(&id)), minimize)
        };
        self.running.lock().insert(id.clone(), Instant::now());
        if minimize {
            self.ctx
                .send_viewport_cmd(egui::ViewportCommand::Minimized(true));
        }
        let me = self.clone();
        let entry = entry.clone();
        std::thread::spawn(move || {
            let start = Instant::now();
            let res = launch::launch_and_wait(&exe, &args);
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
        let Some(info) = self.installs.lock().get(&id).cloned() else {
            return;
        };
        let me = self.clone();
        let entry = entry.clone();
        std::thread::spawn(move || {
            let res = task::uninstall(&info.path);
            // `<game>\<region>` layout: the game folder goes too once its last
            // region is gone (remove_dir only removes an empty folder).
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
            me.refresh_install(&id, entry.config.as_ref());
            match res {
                Ok(()) => me.toast(me.tr("已卸载", "Uninstalled")),
                Err(e) => me.toast(format!("{:#}", e)),
            }
        });
    }

    /// Ask the build API how large each category is (for the install dialog).
    pub fn fetch_sizes(
        self: &Arc<Self>,
        entry: &Arc<GameEntry>,
        region: Region,
        out: Arc<Mutex<Option<Vec<PackageSize>>>>,
    ) {
        let Some(branch) = entry.branch.as_ref().and_then(|b| b.main.clone()) else {
            return;
        };
        let me = self.clone();
        self.rt.spawn(async move {
            if let Ok(build) = me.api.sophon_build(region, &branch).await {
                let all_langs: Vec<String> = task::audio_languages(&branch);
                let picked = task::select_manifests(&build, &branch, &all_langs);
                let sizes = picked
                    .iter()
                    .map(|m| PackageSize {
                        field: m.matching_field.clone(),
                        download: m.compressed_size(),
                        installed: m.uncompressed_size(),
                    })
                    .collect();
                *out.lock() = Some(sizes);
                me.ctx.request_repaint();
            }
        });
    }
}
