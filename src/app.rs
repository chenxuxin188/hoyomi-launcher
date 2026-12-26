//! Launcher state shared between the UI thread and background work, and the
//! actions the UI can trigger.

use crate::i18n::Text;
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
use std::collections::{BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

mod catalog;
mod installs;
mod notices;
mod own_update;
mod play;
mod tasks;
pub use catalog::*;
pub use installs::*;
pub use notices::*;
use own_update::*;
pub use play::*;
use tasks::*;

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
    /// The games the launchers offer, and what has been asked of them.
    pub catalogs: Catalogs,
    /// The folders the games are in, and what was found there.
    pub installs: Installs,
    /// What is being done to the games.
    pub tasks: Tasks,
    /// The games being played.
    pub play: Play,
    /// The launcher's own update.
    pub update: OwnUpdate,
    /// What the user is told in passing, in the window or by the tray icon.
    pub notices: Notices,
    /// Whether the launcher has begun to shut down. Tasks that stop from
    /// then on were stopped by that, and what becomes of them is not the
    /// interface's to decide any more: see `acknowledge_tasks`.
    closing: AtomicBool,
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

/// Official Simplified Chinese game names. Asked in Chinese, the Global
/// launcher API still answers "Genshin Impact" and "Honkai Impact 3rd" (in
/// Japanese and Korean it has the games' names in those languages), so the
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
        let mut settings = Settings::load();
        count_cut_short(&mut settings);
        // No game is being played yet.
        let downloads = settings.downloads_while(false);
        let tuning = Arc::new(Tuning::new(
            settings.max_conns,
            settings.adaptive,
            downloads.0,
        ));
        Arc::new(Self {
            api,
            rt,
            ctx: UiHandle::default(),
            settings: Mutex::new(settings),
            settings_dirty: Mutex::new(None),
            tuning,
            catalogs: Catalogs::default(),
            installs: Installs::default(),
            tasks: Tasks::default(),
            play: Play::new(downloads),
            update: OwnUpdate::default(),
            notices: Notices::default(),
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
            let tasks = self.tasks.on_show.lock();
            handover::to_hand_over(tasks.values().map(|t| (t.game_id.as_str(), t.kind, t.version.as_str(), t.phase(), t.paused_by_user())))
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

    /// What every shutdown ends with: the tasks are stopped and waited
    /// for. Whoever calls this has said that the launcher is closing.
    /// `handed`: the tasks that the launcher started next will go on with.
    fn wind_down(&self, timeout: Duration, handed: &[Handed]) {
        self.flush_settings(true);
        // A save that did not get to the file (another program held it at
        // that moment) is made again now, changed since or not: no later
        // one will put it right.
        self.settings.lock().save_what_was_not();
        // Before the tasks are stopped: none of them is to keep Windows
        // awake from here on, however long it takes to wind down.
        crate::awake::end();
        let tasks: Vec<Arc<GameTask>> = self.tasks.all();
        for t in &tasks {
            t.cancel();
        }
        // HOYOMI_DEBUG_SLOW_EXIT=<seconds>: as if the tasks took that long
        // to stop (testing a launcher started while this one winds down).
        if let Some(secs) = std::env::var("HOYOMI_DEBUG_SLOW_EXIT").ok().and_then(|s| s.parse().ok()) {
            std::thread::sleep(Duration::from_secs_f32(secs));
        }
        let deadline = Instant::now() + timeout;
        // An uninstall is waited for as long: most are over in that time.
        // One that is not is on record as begun, to be finished later.
        let deleting = || !self.installs.uninstalling.lock().is_empty();
        while (tasks.iter().any(|t| !t.phase().is_final()) || deleting()) && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(50));
        }
        for id in self.installs.uninstalling.lock().iter() {
            crate::note!("the uninstall of {} is cut short as the launcher goes: to be finished from the game's card", id);
        }
        // Nobody is left to dismiss the ones that came to nothing. Not
        // one that is handed on: its folder is where it will go on, and
        // is forgotten by whoever finds that it does not (`resume_handed`).
        for t in tasks.iter().filter(|t| !handed.iter().any(|h| h.game_id == t.game_id)) {
            self.forget_empty_install(t);
        }
        // What the tasks saved as they were stopped (a folder whose drive
        // went, where a moved game has arrived, a folder forgotten just
        // now) had one try each: one that did not get to the file is made
        // again, as above, for nothing comes after this. The one above is
        // for the tasks that are not done when the wait runs out.
        // The window is there for as long as the tasks take, where the tray
        // icon was told to quit: what was chosen in it a moment ago has not
        // been saved yet.
        self.flush_settings(true);
        self.settings.lock().save_what_was_not();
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

    /// What a restart of the launcher would do to the tasks there are:
    /// whether a game is being moved, which the restart would undo, and
    /// whether tasks are at work that the launcher started after it goes
    /// on with (see `handover`).
    pub fn across_restart(&self) -> (bool, bool) {
        let tasks = self.tasks.on_show.lock();
        let moving = tasks.values().any(|t| t.kind == TaskKind::Move && !t.phase().is_final());
        let handed = handover::to_hand_over(tasks.values().map(|t| (t.game_id.as_str(), t.kind, t.version.as_str(), t.phase(), t.paused_by_user())));
        (moving, !handed.is_empty())
    }

    /// Close the launcher's own folder to everything without administrator
    /// rights again (see `setup::unprotected`). Windows asks first.
    pub fn protect_launcher(self: &Arc<Self>) {
        let me = self.clone();
        self.rt.spawn_blocking(move || {
            match crate::setup::protect() {
                Ok(()) => me.toast(me.tr(Text::LauncherFolderNowTakesAdministrator)),
                Err(e) => {
                    crate::note!("the launcher's folder was not closed: {:#}", e);
                    let lang = me.settings.lock().language;
                    me.toast(crate::setup::why_not_protected(lang, &e));
                }
            }
            me.ctx.request_repaint();
        });
    }

    /// `zh` / `en`, or their counterpart in the interface language.
    fn tr(&self, text: Text) -> &'static str {
        let lang = self.settings.lock().language;
        crate::i18n::tr(lang, text)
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
}

#[cfg(test)]
mod tests;
