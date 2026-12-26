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
mod play;
mod tasks;
pub use catalog::*;
pub use installs::*;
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
    /// What the downloads were last told on account of the games being
    /// played, as (speed limit, held back). `apply_tuning` holds this for
    /// as long as it takes: of two of them, the one that looked later is
    /// then the one that tells last.
    told_downloads: Mutex<(u64, bool)>,
    /// The games, each with its servers: what `sources` say, put together.
    /// `None` until they have been asked.
    pub catalog: Mutex<Option<CatalogState>>,
    sources: Mutex<HashMap<Source, SourceState>>,
    /// Per game id; `None` while loading.
    pub contents: Mutex<HashMap<String, Option<Arc<Content>>>>,
    catalogs_asked: Mutex<HashMap<Source, Asked>>,
    /// When the launchers were first asked, or asked again after none of
    /// them could be reached: see `PATIENCE`.
    catalogs_since: Mutex<Option<Instant>>,
    /// The launchers that did not answer the last time they were asked, or
    /// answered in part, each with what went wrong: what is on show of
    /// their games is older than it looks (see `behind`). Put down when an
    /// ask has ended, never when one begins, and said in the log when it
    /// changes: not once a minute through a day without a network.
    unheard: Mutex<HashMap<Source, String>>,
    /// When each launcher said what is on show of its games, in seconds
    /// since 1970.
    as_of: Mutex<HashMap<Source, i64>>,
    /// The games whose news could not be had the last time they were asked
    /// for, by the id they are asked for by: for the log, as `unheard`.
    unheard_news: Mutex<HashSet<String>>,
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
    /// Where the games being moved are going, from the moment the move is
    /// asked for until it has ended. The folder is the game's only once it
    /// has arrived, and marked as a move's only once the move has listed
    /// what it is to copy: an install begun in it meanwhile would find
    /// neither (see `folder_refused`).
    moving_to: Mutex<HashMap<String, PathBuf>>,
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
            told_downloads: Mutex::new(downloads),
            catalog: Mutex::new(None),
            sources: Mutex::new(HashMap::new()),
            contents: Mutex::new(HashMap::new()),
            catalogs_asked: Mutex::new(HashMap::new()),
            catalogs_since: Mutex::new(None),
            unheard: Mutex::new(HashMap::new()),
            as_of: Mutex::new(HashMap::new()),
            unheard_news: Mutex::new(HashSet::new()),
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
            moving_to: Mutex::new(HashMap::new()),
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
        // A save that did not get to the file (another program held it at
        // that moment) is made again now, changed since or not: no later
        // one will put it right.
        self.settings.lock().save_what_was_not();
        // Before the tasks are stopped: none of them is to keep Windows
        // awake from here on, however long it takes to wind down.
        crate::awake::end();
        let tasks: Vec<Arc<GameTask>> = self.tasks.lock().values().cloned().collect();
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
        let deleting = || !self.uninstalling.lock().is_empty();
        while (tasks.iter().any(|t| !t.phase().is_final()) || deleting()) && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(50));
        }
        for id in self.uninstalling.lock().iter() {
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
        // A game is being played, as far as the downloads go.
        self.apply_tuning();
        let me = self.clone();
        std::thread::spawn(move || {
            // Dropped when this thread ends, and the notes end with it.
            let (_ended, over) = std::sync::mpsc::channel();
            me.note_play_until(&id, over);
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
                            // Towards the voice packs the game has, where it is
                            // installed in full: whether the task that was left had
                            // been given others is not in the note, and a change of
                            // packs nobody may have asked for is not what is gone on
                            // with unasked. One that had begun to fetch is on record
                            // in the folder, and is gone on with as it was.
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
        // Not in place of an update that could not be put in place: what is
        // said of it is read when the user comes back to the window, which
        // may be hours after the last look.
        let idle = self.update.lock().gives_way_to_a_check();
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
                update::State::Failed(update::Failure { kind: update::trouble_of(&e), detail: format!("{:#}", e), retry: None })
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

    /// Whether nobody can be looking at the window: see `set_away`.
    pub fn is_away(&self) -> bool {
        self.away.load(Ordering::Relaxed)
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
        self.settings.lock().show_server(key, id);
        // Saved by the window this opens, or as the launcher goes.
        self.settings_changed();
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
        let handed = handover::to_hand_over(tasks.values().map(|t| (t.game_id.as_str(), t.kind, t.version.as_str(), t.phase(), t.paused_by_user())));
        (moving, !handed.is_empty())
    }

    /// Download the available update, replace the exe and restart. Also
    /// the one that could not be put in place a moment ago: again, without
    /// looking for it anew.
    pub fn install_update(self: &Arc<Self>) {
        // Not under a move: see `across_restart`. The button says so.
        if self.across_restart().0 {
            return;
        }
        let release = {
            let mut state = self.update.lock();
            let (update::State::Available(release) | update::State::Failed(update::Failure { retry: Some(release), .. })) = &*state else { return };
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
                    let next = update::not_installed(release.clone(), &e);
                    // The prompt answered with No: the update is on offer
                    // as before, and why nothing happened is said once.
                    let declined = matches!(next, update::State::Available(_));
                    *me.update.lock() = next;
                    if declined {
                        let lang = me.settings.lock().language;
                        me.toast(update::Trouble::Declined.advice(lang));
                    }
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

    pub fn toast(&self, msg: impl Into<String>) {
        let msg = msg.into();
        crate::note!("told the user: {}", msg);
        *self.toast.lock() = Some((msg, None));
        self.ctx.request_repaint();
    }

    /// `toast` for what is said of the game `entry` and may come up with
    /// nobody at the window: a game started from the tray icon's menu that
    /// did not start. The tray icon says it as well then, and a click on
    /// that opens the game.
    fn toast_of(&self, entry: &GameEntry, msg: impl Into<String>) {
        let msg = msg.into();
        if self.is_away() {
            let open = crate::tray::Open::Game { key: entry.key().to_string(), id: entry.game.id.clone() };
            let text = format!("{}\n{}", self.told_name(&entry.game.id).1, msg);
            crate::note!("told by the tray icon: {}", text.replace('\n', " | "));
            crate::tray::announce(&text, Some(open));
        }
        self.toast(msg);
    }

    /// The interface language, and what the game `id` is called in it where
    /// the tray icon tells of it: with its server, if the game has several.
    fn told_name(&self, id: &str) -> (Lang, String) {
        let lang = self.settings.lock().language;
        let title = match &*self.catalog.lock() {
            Some(CatalogState::Ready(catalog)) => catalog.title_of(id, lang),
            _ => None,
        };
        (lang, title.unwrap_or_else(|| id.to_string()))
    }

    /// Push download settings to running downloads, and with them what
    /// the settings say of downloads while a game is played: held to a
    /// speed, or held back altogether, for as long as one is (see
    /// `Settings::downloads_while`). Called whenever the settings change,
    /// a task is begun, and a game starts or ends. Nothing is remembered
    /// of what was done the time before: every download is told how things
    /// stand now, so there is nothing to undo when the last game exits, and
    /// a pause of the user's own is never touched (`Control::set_held`).
    /// Only games this launcher started, or found again after its own
    /// update, count as played.
    pub fn apply_tuning(&self) {
        // Held throughout; none of the locks below is held while the next
        // is taken.
        let mut told = self.told_downloads.lock();
        let playing = !self.running.lock().is_empty();
        let now = {
            let s = self.settings.lock();
            self.tuning.max_conns.store(s.max_conns.max(1), Ordering::Relaxed);
            self.tuning.adaptive.store(s.adaptive, Ordering::Relaxed);
            s.downloads_while(playing)
        };
        let (limit, hold) = now;
        self.tuning.speed_limit.store(limit, Ordering::Relaxed);
        let tasks: Vec<Arc<GameTask>> = self.tasks.lock().values().cloned().collect();
        for task in &tasks {
            task.set_held(hold);
        }
        if std::mem::replace(&mut *told, now) != now {
            let speed = if limit == 0 { "at full speed".to_string() } else { format!("held to {}/s", util::fmt_bytes(limit)) };
            let game = if playing { "a game is being played" } else { "no game is being played" };
            crate::note!("downloads are {}{} from here on: {}", speed, if hold { " and rest" } else { "" }, game);
        }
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
