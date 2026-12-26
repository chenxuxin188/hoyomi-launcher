//! Playing: starting a game, the session that is counted while it runs,
//! and what is done when it ends.

use super::*;
use std::sync::mpsc::{Receiver, RecvTimeoutError};

/// A game being played.
#[derive(Clone, Copy, Debug)]
pub struct Session {
    /// From when its play is counted, by whoever takes the game out of
    /// `Play::running` (see `end_session`).
    pub since: Instant,
    /// The game's process, once it has started and where Windows says
    /// which it is: what a launcher started in this one's place finds the
    /// game by (see `handover`).
    pub process: Option<ProcessRef>,
}

/// The games being played, and what the downloads do meanwhile.
pub struct Play {
    /// The games being played, by id: see `Session`.
    running: Mutex<HashMap<String, Session>>,
    /// What the downloads were last told on account of the games being
    /// played, as (speed limit, held back). `Shared::apply_tuning` holds
    /// this for as long as it takes: of two of them, the one that looked
    /// later is then the one that tells last.
    told_downloads: Mutex<(u64, bool)>,
}

impl Play {
    /// No game is being played yet, and the downloads have been told
    /// `downloads`.
    pub(super) fn new(downloads: (u64, bool)) -> Self {
        Self { running: Mutex::new(HashMap::new()), told_downloads: Mutex::new(downloads) }
    }

    /// Whether the game `id` was started here and has not exited.
    pub fn is_running(&self, id: &str) -> bool {
        self.running.lock().contains_key(id)
    }

    /// Whether any game is being played.
    pub fn any(&self) -> bool {
        !self.running.lock().is_empty()
    }

    /// The game `id` as it is being played, if it is.
    pub fn session(&self, id: &str) -> Option<Session> {
        self.running.lock().get(id).copied()
    }

    /// The ids of the games being played.
    pub fn ids(&self) -> Vec<String> {
        self.running.lock().keys().cloned().collect()
    }
}

/// Take the place of the game `id` among those being played, from `now`,
/// unless it has one: whether it was free. One step, so that of two starts
/// asked for at the same moment (the tray icon's menu and the window each
/// have a thread of their own) one goes on. A game started twice would have
/// one session for two processes, and be over when the first of them exits.
pub(super) fn begin_session(running: &mut HashMap<String, Session>, id: &str, now: Instant) -> bool {
    match running.entry(id.to_string()) {
        std::collections::hash_map::Entry::Occupied(_) => false,
        std::collections::hash_map::Entry::Vacant(free) => {
            free.insert(Session { since: now, process: None });
            true
        }
    }
}

/// Take the play session of the game `id` out of those under way, if it is
/// still among them, and say how many seconds it had lasted at `now`.
/// Whoever takes a session counts it, and it can be taken once: the thread
/// that waits for the game when the game exits, or the launcher when it
/// shuts down before that, never both.
pub(super) fn end_session(running: &mut HashMap<String, Session>, id: &str, now: Instant) -> Option<u64> {
    running.remove(id).map(|session| now.saturating_duration_since(session.since).as_secs())
}

/// Where the clock stands of a game that the launcher before this one left
/// running. `since`: from when its play is still to be counted, in seconds
/// since 1970 (what came before, that launcher counted as it went); `now`:
/// the same clock at the moment `at`. The seconds between the two launchers
/// are played like the rest, and counted. Never from before `since`, and
/// with a clock that has been set back since, from `at`.
pub(super) fn resumed_clock(since: i64, now: i64, at: Instant) -> Instant {
    let ago = now.saturating_sub(since).clamp(0, handover::FRESH_SECS) as u64;
    at.checked_sub(Duration::from_secs(ago)).unwrap_or(at)
}

/// How often it is noted in the settings how long a game has been played so
/// far (see `note_play`): what a power cut costs at most. Rarely enough
/// that neither the disk nor the game notices.
const NOTE_EVERY: Duration = Duration::from_secs(5 * 60);

/// Note in the settings how long the game `id` has been played so far in
/// the session under way, for the case that nobody gets to count it: the PC
/// or the launcher crashes. Returns whether there is anything to save.
///
/// The whole of the session each time, in the place of what was noted
/// before, and beside the play time, not in it: a session is counted by
/// whoever ends it, in full and once, and until then the pages add what has
/// passed of it to the play time, as if nothing had been noted.
///
/// Nothing for a session that somebody has ended: it is counted, or about to
/// be, and a note made after that would count it again. `settings` is held by
/// whoever calls this, and `count_play` needs it as well: a session still
/// found here is counted after the note is made, which is then taken back.
pub(super) fn note_play(settings: &mut Settings, running: &HashMap<String, Session>, id: &str, now: Instant) -> bool {
    let Some(session) = running.get(id) else { return false };
    let secs = now.saturating_duration_since(session.since).as_secs();
    std::mem::replace(&mut settings.game(id).playing_secs, secs) != secs
}

/// Count the sessions that a launcher noted and never came to count: for
/// the start, before any game is being played. The settings are not saved
/// for it: until they are, the note stands in the file as it did.
pub(super) fn count_cut_short(settings: &mut Settings) {
    for (id, game) in &mut settings.games {
        let secs = std::mem::take(&mut game.playing_secs);
        if secs > 0 {
            crate::note!("a session of {} was cut short: the {} s noted of it are counted", id, secs);
            game.playtime_secs = game.playtime_secs.saturating_add(secs);
        }
    }
}

/// Count `secs` of play towards the game `id`, last played at `when`.
pub(super) fn count_play(settings: &mut Settings, id: &str, secs: u64, when: i64) {
    let game = settings.game(id);
    game.playtime_secs = game.playtime_secs.saturating_add(secs);
    game.last_played = Some(when);
    // What was noted of the session is part of `secs`.
    game.playing_secs = 0;
}

/// What the user is told of a game that did not start, if anything.
/// Nothing where it was the user who said no, at Windows' prompt for
/// administrator rights. A program that is not there (deleted, or put away
/// by a virus scanner) has a way out, and that is what is said. Anything
/// else in Windows' own words, which are in the language Windows is in;
/// the whole of the error, with the path, is in the log.
pub(super) fn not_started_notice(lang: Lang, error: &anyhow::Error) -> Option<String> {
    if crate::failure::classify(error) == Some(crate::failure::Cause::Declined) {
        return None;
    }
    let windows = error.chain().find_map(|e| e.downcast_ref::<std::io::Error>());
    if windows.is_some_and(|e| e.kind() == std::io::ErrorKind::NotFound) {
        let missing = i18n::tr(lang, Text::GameProgramMissingRunVerify);
        return Some(missing.to_string());
    }
    let why = windows.map_or_else(|| error.root_cause().to_string(), |e| e.to_string());
    Some(i18n::tr1(lang, Text::GameCouldNotStarted, &why))
}

impl Shared {
    /// Where the user has asked for it, set the game's frame rate to the
    /// one its own menu does not offer (see `gamecfg::unlock_fps`): before
    /// each start, as the game puts it back whenever its graphics settings
    /// are changed. A game that has never run has no settings to write it
    /// to, and gets it from its second start on. Nothing stops the game
    /// from starting if it cannot be written.
    pub(super) fn apply_fps_unlock(&self, entry: &GameEntry) {
        let wanted = self.settings.lock().games.get(&entry.game.id).is_some_and(|g| g.unlock_fps);
        if !wanted || gamecfg::unlocked_fps(&entry.game.biz).is_none() {
            return;
        }
        match gamecfg::unlock_fps(&entry.settings()) {
            Ok(true) => {}
            Ok(false) => crate::note!("the frame rate of {} is not unlocked: the game has not saved its settings yet", entry.game.biz),
            Err(e) => crate::note!("the frame rate of {} could not be unlocked: {:#}", entry.game.biz, e),
        }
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
        if self.uninstalling(&id) || self.tasks.on_show.lock().get(&id).is_some_and(|t| t.in_the_way_of_play()) {
            return;
        }
        // Counted as running before its folder is looked into, which takes
        // as long as the drive does to wake up: until then the tray icon's
        // menu would offer the game again, and start it a second time.
        if !begin_session(&mut self.play.running.lock(), &id, Instant::now()) {
            crate::note!("{} is not started: it is running, or being started", id);
            return;
        }
        // From the click, not from when the game is up: it is while it
        // loads that a download at full speed is most in its way.
        self.apply_tuning();
        // A window that is open shows the game as running from here on:
        // the start may have come from the tray icon's menu, and nothing
        // lays an idle window out by itself.
        self.ctx.request_repaint();
        let me = self.clone();
        let entry = entry.clone();
        // The folder is looked into on this thread as well, not on the
        // interface's, which a drive that has gone to sleep would hold up.
        std::thread::spawn(move || {
            // The page may not know yet that the game runs already, from its
            // own shortcut or another launcher: what it goes by is as old
            // as the last look at the folder. Asked before anything of the
            // game's settings is written, which the copy that runs would
            // write over when it exits.
            let runs = me.runs_already(&entry);
            let Some((exe, args, minimize)) = (!runs).then(|| me.ready_to_launch(&entry)).flatten() else {
                // Not started after all: there was no play, and nothing to count.
                me.play.running.lock().remove(&id);
                if runs {
                    crate::note!("{} is not started: it is running already, and not started from here", id);
                    // Looked at again, now that nothing here is starting it:
                    // the pages show it as running by what this finds.
                    me.refresh_install(&id, entry.config.as_ref());
                }
                // Whoever told the downloads how to go meanwhile (the
                // click, a task begun, a setting changed) took this game for
                // one being played: they are told again, or they would stay
                // held back with no game running.
                me.apply_tuning();
                me.ctx.request_repaint();
                return;
            };
            crate::note!("starting {} ({})", exe.display(), id);
            // Dropped when this thread ends, and the notes end with it.
            let (_ended, over) = std::sync::mpsc::channel();
            let res = launch::launch_and_wait(&exe, &args, |process| {
                // Play is counted from here, not from the click: Windows
                // may have asked first whether the game is to be started.
                if let Some(session) = me.play.running.lock().get_mut(&id) {
                    *session = Session { since: Instant::now(), process };
                }
                me.note_play_until(&id, over);
                // Out of the way only once the game has started: a launcher that
                // had minimized itself would be telling nobody why it did not.
                if minimize {
                    me.ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(true));
                }
            });
            me.session_over(&id, Some(entry), res);
        });
    }

    /// Whether the game `entry` runs without this launcher having started
    /// it, asked of its program itself (see `fsx::in_use`): one open of a
    /// file for a game that does not. Of one that seems to it is asked for a
    /// couple of seconds, so that a virus scanner looking at the file does
    /// not keep the game from starting.
    fn runs_already(&self, entry: &GameEntry) -> bool {
        let info = self.installs.get(&entry.game.id);
        let exe = info.zip(entry.config.as_ref()).and_then(|(info, config)| util::safe_join(&info.path, &config.exe_file_name));
        exe.is_some_and(|exe| crate::fsx::stays_in_use(&exe))
    }

    /// Go on noting how long the game `id` has been played (see
    /// `note_play`) until the other end of `over` is dropped, as it is when
    /// the thread that waits for the game is done. A thread that sleeps in
    /// between, there only while a game runs; nothing is laid out for it,
    /// since a note changes nothing the pages show.
    pub(super) fn note_play_until(self: &Arc<Self>, id: &str, over: Receiver<()>) {
        let (me, id) = (self.clone(), id.to_string());
        std::thread::spawn(move || {
            while over.recv_timeout(NOTE_EVERY) == Err(RecvTimeoutError::Timeout) {
                // The settings first, then the games being played: see
                // `note_play`. Nobody asks for the settings while holding those.
                let mut s = me.settings.lock();
                if note_play(&mut s, &me.play.running.lock(), &id, Instant::now()) {
                    s.save();
                }
            }
        });
    }

    /// As if the game `id` had been started by the launcher and were
    /// running (`on`), or had exited again: for testing what the pages and
    /// the downloads do meanwhile (HOYOMI_DEBUG_ACTION=playing|played).
    pub fn pretend_session(&self, id: &str, on: bool) {
        if on {
            self.play.running.lock().insert(id.to_string(), Session { since: Instant::now(), process: None });
            self.apply_tuning();
            self.ctx.request_repaint();
        } else {
            self.session_over(id, None, Ok(()));
        }
    }

    /// What `launch` starts the game `entry` with: its exe, the arguments,
    /// and whether the launcher minimizes itself. `None` where there is
    /// nothing to start, which is said here where the user can do
    /// something about it. Reads the game's folder and the registry.
    pub(super) fn ready_to_launch(&self, entry: &Arc<GameEntry>) -> Option<(PathBuf, String, bool)> {
        let id = &entry.game.id;
        let info = self.installs.get(id)?;
        let exe = util::safe_join(&info.path, &entry.config.as_ref()?.exe_file_name)?;
        if entry.source.bilibili() && !crate::channel::present(&info.path) {
            self.toast_of(entry, self.tr(
                Text::BilibiliSignComponentMissingRepair,
            ));
            return None;
        }
        self.apply_pending_language(entry);
        self.apply_fps_unlock(entry);
        let mut s = self.settings.lock();
        let minimize = s.minimize_on_launch;
        Some((exe, launch::build_args(s.game(id)), minimize))
    }

    /// The game `id` has exited, or did not start (`res`): it is no longer
    /// running, and what was played is counted. `entry`: the game, where
    /// whoever waited for it knows it; one that was left running by the
    /// launcher before this one is looked up.
    pub(super) fn session_over(&self, id: &str, entry: Option<Arc<GameEntry>>, res: anyhow::Result<()>) {
        // `None`: the launcher has begun to shut down meanwhile and has
        // counted the session itself.
        let played = end_session(&mut self.play.running.lock(), id, Instant::now());
        // The downloads go as they did before it, unless another game is
        // still being played.
        self.apply_tuning();
        match (&res, played) {
            (Err(e), _) => crate::note!("{} did not start: {:#}", id, e),
            (Ok(()), Some(secs)) => crate::note!("{} ended after {} s", id, secs),
            (Ok(()), None) => crate::note!("{} ended; its play time was counted already", id),
        }
        // A first run has just created the game's settings.
        if let Some(entry) = entry.or_else(|| self.catalogs.entry_of(id)) {
            self.apply_pending_language(&entry);
        }
        {
            let mut s = self.settings.lock();
            if let (Ok(()), Some(secs)) = (&res, played) {
                count_play(&mut s, id, secs, util::now_unix());
            }
            s.save();
        }
        let lang = self.settings.lock().language;
        if let Some(notice) = res.err().and_then(|e| not_started_notice(lang, &e)) {
            // By the tray icon as well, where nobody is at the window:
            // the game may have been started from the icon's menu.
            match self.catalogs.entry_of(id) {
                Some(entry) => self.toast_of(&entry, notice),
                None => self.toast(notice),
            }
        }
        self.ctx.request_repaint();
    }

    /// Count the play time of the games still being played, as the
    /// launcher goes: the thread that waits for each to exit ends with the
    /// launcher, and the session would count for nothing. Returns them as
    /// they are left to a launcher started in this one's place: those whose
    /// process is known, each with its clock set going anew at this moment.
    pub(super) fn count_sessions(&self) -> Vec<Playing> {
        let (now, when) = (Instant::now(), util::now_unix());
        let playing: Vec<(String, Option<ProcessRef>)> = self.play.running.lock().iter().map(|(id, session)| (id.clone(), session.process)).collect();
        let mut left = Vec::new();
        for (id, process) in playing {
            let Some(secs) = end_session(&mut self.play.running.lock(), &id, now) else { continue };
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

    /// Wait for a game that the launcher before this one left running, as
    /// that one did: the game counts as running until its process is gone,
    /// and the play time from where that launcher stopped counting is
    /// counted then. A process that is gone, or is not the one that was
    /// noted, is no game running.
    pub(super) fn rejoin_game(self: &Arc<Self>, game: Playing) {
        let Playing { game_id: id, process, since } = game;
        let Some(found) = launch::rejoin(process) else {
            crate::note!("{} was left running by the launcher before this one and is not found any more (process {}): it counts as not running", id, process.pid);
            return;
        };
        let session = Session { since: resumed_clock(since, util::now_unix(), Instant::now()), process: Some(process) };
        crate::note!("{} is still running (process {}): waited for again, {} s after the launcher before this one stopped counting", id, process.pid, session.since.elapsed().as_secs());
        self.play.running.lock().insert(id.clone(), session);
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
        let mut told = self.play.told_downloads.lock();
        let playing = self.play.any();
        let now = {
            let s = self.settings.lock();
            self.tuning.max_conns.store(s.max_conns.max(1), Ordering::Relaxed);
            self.tuning.adaptive.store(s.adaptive, Ordering::Relaxed);
            s.downloads_while(playing)
        };
        let (limit, hold) = now;
        self.tuning.speed_limit.store(limit, Ordering::Relaxed);
        let tasks: Vec<Arc<GameTask>> = self.tasks.all();
        for task in &tasks {
            task.set_held(hold);
        }
        if std::mem::replace(&mut *told, now) != now {
            let speed = if limit == 0 { "at full speed".to_string() } else { format!("held to {}/s", util::fmt_bytes(limit)) };
            let game = if playing { "a game is being played" } else { "no game is being played" };
            crate::note!("downloads are {}{} from here on: {}", speed, if hold { " and rest" } else { "" }, game);
        }
    }
}
