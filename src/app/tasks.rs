//! The tasks on the games: starting, retrying and dismissing an install,
//! update, repair, conversion, move or uninstall, and what is said when one ends.

use super::*;

/// What becomes of a task when the interface looks at it: whether the user
/// is told now how it ended, and whether it is taken off show. `told`: the
/// user has been told before. `at_home`: the home page of its game is the
/// page on show. `closing`: the launcher has begun to shut down.
pub(super) fn acknowledge(phase: Phase, told: bool, at_home: bool, closing: bool) -> (bool, bool) {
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
pub(super) fn came_to_nothing(task: &GameTask) -> bool {
    task.kind == TaskKind::Install && matches!(task.phase(), Phase::Failed | Phase::Cancelled)
}

/// Whether a task is an install that was refused its folder because a move
/// is copying another game into it (see `Shared::leave_to_the_move`). Not
/// one that found another launcher at work in its folder, which is its own
/// for all that; nor an update or a repair that was in the way of a move,
/// whose game is on record as being there.
pub(super) fn lost_its_folder(task: &GameTask) -> bool {
    task.kind == TaskKind::Install && task.phase() == Phase::Failed && *task.cause.lock() == Some(crate::failure::Cause::Taken)
}

/// A task left by the launcher before this one that has not been started.
struct Waiting {
    task: Handed,
    /// Whether the log has it down as waiting for its game's launcher.
    said: bool,
}

/// The tasks on the games, of which each has one at a time.
#[derive(Default)]
pub struct Tasks {
    /// The task of each game that has one, by the id of the game: at work,
    /// or ended and not yet taken off show (see `acknowledge`).
    pub on_show: Mutex<HashMap<String, Arc<GameTask>>>,
    /// The tasks a launcher before this one left to be gone on with (see
    /// `handover`) that have not been started yet, and when they were read.
    handed: Mutex<Option<(Vec<Waiting>, Instant)>>,
}

impl Tasks {
    /// The task on show for the game `id`.
    pub(super) fn get(&self, id: &str) -> Option<Arc<GameTask>> {
        self.on_show.lock().get(id).cloned()
    }

    /// Those of all games, to be looked at with the lock let go of.
    pub fn all(&self) -> Vec<Arc<GameTask>> {
        self.on_show.lock().values().cloned().collect()
    }

    /// Whether the game `id` has a task that has not ended.
    pub(super) fn at_work(&self, id: &str) -> bool {
        self.on_show.lock().get(id).is_some_and(|t| !t.phase().is_final())
    }
}

impl Shared {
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
        let ended: Vec<Arc<GameTask>> = self.tasks.on_show.lock().values().filter(|t| t.phase().is_final()).cloned().collect();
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
    pub(super) fn ended_notice(&self, task: &GameTask) -> String {
        let lang = self.settings.lock().language;
        let title = self.catalogs.title_of(&task.game_id, lang);
        let name = title.unwrap_or_else(|| task.game_id.clone());
        // A move that went through, but for files of the original that
        // would not be deleted: said, with where they are.
        if let (Phase::Done, TaskKind::Move, Some(old)) = (task.phase(), task.kind, task.left_behind.lock().clone()) {
            return crate::i18n::tr2(
                lang,
                Text::MovedNewFolderSomeFiles,
                &name,
                &old.to_string_lossy(),
            );
        }
        let text = match (task.phase(), task.kind) {
            (Phase::Done, _) if task.converting.load(Ordering::Relaxed) => Text::ConvertedServerReadyPlay,
            (Phase::Done, TaskKind::Install) => Text::InstalledReadyPlay,
            (Phase::Done, TaskKind::Update) => Text::UpdatedReadyPlay,
            (Phase::Done, TaskKind::Repair) => Text::VerificationFinishedGameFilesWhole,
            (Phase::Done, TaskKind::Preload) => Text::PreDownloadFinished,
            (Phase::Done, TaskKind::Move) => Text::MovedNewFolder,
            (_, TaskKind::Install) => Text::InstallingFailedClickIconLeft,
            (_, TaskKind::Update) => Text::UpdatingFailedClickIconLeft,
            (_, TaskKind::Repair) => Text::RepairingFailedClickIconLeft,
            (_, TaskKind::Preload) => Text::PreDownloadFailedClickIcon,
            (_, TaskKind::Move) => Text::MovingFailedClickIconLeft,
        };
        crate::i18n::tr1(lang, text, &name)
    }

    /// `ended_notice` for the tray icon, which says it while nobody is at
    /// the window, with what a click on the notification opens: the game.
    /// A failure points to that click, as there is no icon on the left to
    /// point to.
    pub(crate) fn ended_notice_by_tray(&self, task: &GameTask) -> (String, Option<crate::tray::Open>) {
        let open = self.catalogs.entry_of(&task.game_id).map(|e| crate::tray::Open::Game { key: e.key().to_string(), id: e.game.id.clone() });
        if task.phase() != Phase::Failed {
            return (self.ended_notice(task), open);
        }
        let (lang, name) = self.told_name(&task.game_id);
        let text = match task.kind {
            TaskKind::Install => Text::InstallingFailedClickNotificationSee,
            TaskKind::Update => Text::UpdatingFailedClickNotificationSee,
            TaskKind::Repair => Text::RepairingFailedClickNotificationSee,
            TaskKind::Preload => Text::PreDownloadFailedClickNotification,
            TaskKind::Move => Text::MovingFailedClickNotificationSee,
        };
        (crate::i18n::tr1(lang, text, &name), open)
    }
}

impl Shared {
    /// Whether the game's files are being deleted right now.
    pub fn uninstalling(&self, game_id: &str) -> bool {
        self.installs.uninstalling.lock().contains(game_id)
    }

    /// Whether what is there of a game is what an uninstall that was not
    /// finished left: see `InstallInfo::removing`. Its `Standing` is that
    /// of an install that was begun, which it is not to be called.
    pub fn half_removed(&self, game_id: &str) -> bool {
        self.installs.get(game_id).is_some_and(|i| i.removing())
    }

    /// The game counts as being uninstalled from here on, with nothing
    /// deleted. For HOYOMI_DEBUG_ACTION=uninstalling, to look at what the
    /// interface shows meanwhile: a real uninstall of a made-up game is
    /// over before a picture of it can be taken.
    pub fn pretend_uninstalling(&self, game_id: &str) {
        self.installs.uninstalling.lock().insert(game_id.to_string());
        self.ctx.request_repaint();
    }

    /// Why `entry`'s game is not to be installed in, located in or moved
    /// to `dir`, if it is not: another game, or the same on another
    /// server, is on record in that folder, in one inside it or in one
    /// around it, or is being moved there by this launcher right now (see
    /// `Installs::moving_to`). Two that share a folder take each other's files for
    /// their own: a repair from one turns the folder into its edition, an
    /// uninstall from either deletes the game of both, and a move takes
    /// the other along. A sentence for the user, in their language.
    pub fn folder_refused(&self, entry: &GameEntry, dir: &Path) -> Option<String> {
        let (mut on_record, lang): (Vec<(String, PathBuf)>, Lang) = {
            let s = self.settings.lock();
            (s.games.iter().filter_map(|(id, g)| Some((id.clone(), g.install_path.clone()?))).collect(), s.language)
        };
        // A game on its way has two folders: the one it is in and the one
        // it is going to.
        on_record.extend(self.installs.moving_to.lock().iter().map(|(id, to)| (id.clone(), to.clone())));
        let there = |id: &str| self.installs.get(id).is_some_and(|i| i.reachable());
        let other = taken_by(&on_record, there, &entry.game.id, dir)?;
        let title = self.catalogs.title_of(&other, lang);
        let name = title.unwrap_or_else(|| crate::i18n::tr(lang, Text::AnotherGame).to_string());
        crate::note!("{} is not put in {}: {} is on record there", entry.game.id, dir.display(), other);
        Some(if self.catalogs.entry_of(&other).is_some_and(|o| o.key() == entry.key()) {
            // What sharing the folder was meant to save is saved anyway.
            crate::i18n::tr1(
                lang,
                Text::FolderBelongsInstallationEachServer,
                &name,
            )
        } else {
            crate::i18n::tr1(
                lang,
                Text::FolderBelongsInstallationEachGame,
                &name,
            )
        })
    }

    pub fn active_task(&self, game_id: &str) -> Option<Arc<GameTask>> {
        self.tasks.get(game_id)
    }

    /// The other servers of `entry`'s game on which it is installed in full
    /// and not being worked on, with the folders it is in.
    pub fn installed_elsewhere(&self, entry: &GameEntry) -> Vec<(Arc<GameEntry>, PathBuf)> {
        let Some(catalog) = self.catalogs.ready() else { return Vec::new() };
        let Some(game) = catalog.games.iter().find(|g| g.key == entry.key()) else {
            return Vec::new();
        };
        let mut found: Vec<(Arc<GameEntry>, PathBuf)> = {
            let installs = self.installs.found.lock();
            let there = |e: &&Arc<GameEntry>| e.game.id != entry.game.id;
            let whole = |e: &Arc<GameEntry>| installs.get(&e.game.id).filter(|i| i.settled_for(&e.game.id)).map(|i| (e.clone(), i.path.clone()));
            game.servers.iter().filter(there).filter_map(whole).collect()
        };
        let tasks = self.tasks.on_show.lock();
        found.retain(|(e, _)| tasks.get(&e.game.id).is_none_or(|t| t.phase().is_final()));
        found
    }

    pub fn start_task(self: &Arc<Self>, entry: &Arc<GameEntry>, kind: TaskKind) {
        self.start_task_with(entry, kind, None, false);
    }

    /// The other servers of `entry`'s game, with the version each is at.
    pub(super) fn other_servers(&self, entry: &GameEntry) -> Vec<task::OtherServer> {
        let Some(catalog) = self.catalogs.ready() else { return Vec::new() };
        let servers = catalog.games.iter().find(|g| g.key == entry.key()).map(|g| g.servers.as_slice()).unwrap_or_default();
        servers
            .iter()
            .filter(|e| e.game.id != entry.game.id)
            .filter_map(|e| {
                let branch = e.branch.as_ref()?.main.clone()?;
                Some(task::OtherServer { id: e.game.id.clone(), source: e.source, branch })
            })
            .collect()
    }

    /// Make the game of `entry`'s server out of the install of it on the
    /// server `from`, where that stands, instead of installing it a second
    /// time: see `convert`. The folder goes from the one server's record
    /// to the other's, and with it the voice packs that are there; then
    /// the download of what differs is begun, as an update is. The game is
    /// no longer installed on `from` afterwards, and can be converted back
    /// the same way.
    ///
    /// Before the folder changes hands it is made to say itself whose game
    /// it holds (`task::name_server`): from then on, whatever becomes of
    /// the download, it is a game to finish converting, never one to start
    /// under the wrong server's name. Nothing is changed if that cannot be
    /// written, if the game is running, or if either server is busy.
    pub fn convert_game(self: &Arc<Self>, entry: &Arc<GameEntry>, from: &Arc<GameEntry>) {
        let (id, other) = (entry.game.id.clone(), from.game.id.clone());
        let busy = |id: &str| self.tasks.at_work(id) || self.running.lock().contains_key(id) || self.uninstalling(id);
        let fit = crate::convert::offered(entry.key()) && entry.key() == from.key() && id != other && !busy(&id) && !busy(&other);
        // Nothing of this server's own is on record anywhere.
        let free = self.installs.get(&id).is_none_or(|i| i.holds_nothing());
        let info = self.installs.get(&other).filter(|i| fit && free && i.settled_for(&other));
        let Some(info) = info else {
            self.toast(self.tr(Text::GameRunningTaskProgressCannot));
            return;
        };
        let (me, entry, from) = (self.clone(), entry.clone(), from.clone());
        // The record in the folder is written, which may wait for the disk.
        self.rt.spawn_blocking(move || {
            let dir = info.path.clone();
            let exe = from.config.as_ref().map(|c| c.exe_file_name.clone()).unwrap_or_default();
            if let Err(e) = task::game_in_use(&dir, &exe).and_then(|_| task::name_server(&dir, &other)) {
                crate::note!("{} is not converted to {}: {:#}", other, id, e);
                me.toast(me.tr(Text::GameRunningTaskProgressCannot));
                return;
            }
            {
                let mut s = me.settings.lock();
                // As it was when the user asked: the folder is still the
                // one server's, and the other has none of its own.
                let still = s.games.get(&other).and_then(|g| g.install_path.as_deref()) == Some(dir.as_path());
                let taken = me.tasks.at_work(&id);
                if !still || taken {
                    return;
                }
                s.game(&other).install_path = None;
                let gs = s.game(&id);
                gs.install_path = Some(dir.clone());
                // The packs that are there are the ones it goes on with.
                gs.audio_langs = info.state.as_ref().map(|s| task::installed_langs(&s.fields)).unwrap_or_default();
                s.save();
            }
            crate::note!("{} ({}) in {} is handed to {} ({}) to be converted", from.game.biz, other, dir.display(), entry.game.biz, id);
            me.take_ended_task(&other);
            me.refresh_install(&other, from.config.as_ref());
            me.refresh_install(&id, entry.config.as_ref());
            me.start_task_with(&entry, TaskKind::Update, None, true);
            me.ctx.request_repaint();
        });
    }

    /// Begin the install of a game where the user has just said it is to
    /// go: `chosen` puts the folder, and what else was chosen with it, into
    /// the game's settings. Nothing is put there if the install is not
    /// begun after all.
    pub fn start_install(self: &Arc<Self>, entry: &Arc<GameEntry>, chosen: impl FnOnce(&mut GameSettings)) {
        self.start_task_with(entry, TaskKind::Install, Some(Box::new(chosen)), false);
    }

    /// Bring an installed game to the voice packs `wanted`: what Apply on
    /// the game's page does, and the one way a pack is added to or taken
    /// from a game that is installed. The selection goes into the settings
    /// as the task is begun, and not if it is not begun after all.
    pub fn start_voice_change(self: &Arc<Self>, entry: &Arc<GameEntry>, wanted: Vec<String>) {
        crate::note!("voice packs of {} ({}) are to be {:?}", entry.game.biz, entry.game.id, wanted);
        self.start_task_with(entry, TaskKind::Update, Some(Box::new(move |gs| gs.audio_langs = wanted)), false);
    }

    /// Begin the task of the game again that failed and is on show: what
    /// its Retry button does. It works towards the voice packs the one that
    /// failed worked towards: those the settings name, where they were
    /// chosen for it or put right by it as it began. One that failed before
    /// it had looked at the game's folder had not got that far, and what is
    /// begun in its place looks for itself (see `GameTask::langs_settled`).
    ///
    /// An install is not begun again in a folder that has become another
    /// game's since it failed: one that was moved there meanwhile, while
    /// the install had made nothing in the folder for the move to find. It
    /// would take that game's record for its own and write into its files.
    /// The failed one stays on show and the user is told why. Asked of an
    /// install only, which has nothing in its folder to lose: a game that
    /// is installed is updated and repaired where it is, whatever else is
    /// on record around it.
    pub fn retry_task(self: &Arc<Self>, entry: &Arc<GameEntry>) {
        let id = &entry.game.id;
        let install_ended = self.tasks.on_show.lock().get(id).is_some_and(|t| t.kind == TaskKind::Install && t.phase().is_final());
        if install_ended {
            // The settings are let go of before `folder_refused` takes them.
            let on_record = self.settings.lock().games.get(id).and_then(|g| g.install_path.clone());
            if let Some(why) = on_record.and_then(|dir| self.folder_refused(entry, &dir)) {
                self.toast(why);
                return;
            }
        }
        let Some(failed) = self.take_ended_task(id) else { return };
        self.start_task_with(entry, failed.kind, None, failed.langs_settled());
    }

    /// An install that ended because a move is copying another game into
    /// the folder chosen for it (`lost_its_folder`) leaves the folder to
    /// that game: it is taken off record for this one. Left on record, it
    /// would be the folder of both once the move has arrived: the one
    /// would show as installed with the other's files, and an uninstall of
    /// either would delete them. Nothing of this game is let go of with
    /// it: the move took the folder empty, and holds it since. Not if
    /// another folder is on record by now, or another task on show for the
    /// game, as with a folder that holds nothing (see `may_forget`).
    /// Writes the settings: for a thread that may wait.
    pub(super) fn leave_to_the_move(&self, task: &Arc<GameTask>, dir: &Path) {
        if !lost_its_folder(task) {
            return;
        }
        let id = &task.game_id;
        {
            let mut s = self.settings.lock();
            let on_record = s.games.get(id).and_then(|g| g.install_path.as_deref());
            let on_show = self.tasks.get(id);
            if !may_forget(on_record, dir, on_show.as_ref(), Some(task)) {
                return;
            }
            s.game(id).install_path = None;
            s.save();
        }
        crate::note!("{} is no longer on record in {}: the folder is that of the game being moved there", id, dir.display());
    }

    /// `as_stored`: the voice packs the settings name are what the task
    /// goes by, as they are with `chosen`; see `TaskParams::langs_chosen`.
    pub(super) fn start_task_with(self: &Arc<Self>, entry: &Arc<GameEntry>, kind: TaskKind, chosen: Option<Chosen<'_>>, as_stored: bool) {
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
            self.toast(self.tr(Text::GameNoDownloadableBuildRight));
            return;
        };
        let langs_chosen = as_stored || chosen.is_some();
        let started = {
            // The settings are held from here until the task is on show.
            // Whoever looks at the two under them (`forget_if_empty`, and
            // this, for one task at a time) never finds a folder on record
            // with its install not yet begun. Always the settings first
            // and `tasks` inside them, never the other way round.
            let mut s = self.settings.lock();
            if self.tasks.at_work(&id) {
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
            let dir = gs.install_path.clone();
            dir.map(|dir| {
                let task = GameTask::new(kind, id.clone(), branch.tag.clone());
                self.tasks.on_show.lock().insert(id.clone(), task.clone());
                let distrust = s.doubts(&id, &dir);
                (task, dir, langs, mem, root, distrust)
            })
        };
        let Some((task, dir, langs, mem, root, distrust)) = started else {
            self.toast(self.tr(Text::InstallFolderNotSet));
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
            distrust,
            doubt: {
                let (me, id, dir) = (self.clone(), id.clone(), dir.clone());
                Arc::new(move |raised| me.folder_in_doubt(&id, &dir, raised))
            },
            game_dir: dir,
            grant_dir: root,
            exe_name: entry
                .config
                .as_ref()
                .map(|c| c.exe_file_name.clone())
                .unwrap_or_default(),
            audio_langs: langs,
            langs_chosen,
            langs_settled: Some({
                let (me, id) = (self.clone(), id.clone());
                Box::new(move |langs: &[String]| {
                    let mut s = me.settings.lock();
                    s.game(&id).audio_langs = langs.to_vec();
                    s.save();
                })
            }),
            tuning: self.tuning.clone(),
            mem_budget: mem,
            donors: match kind {
                TaskKind::Install => self.installed_elsewhere(entry).into_iter().map(|(_, dir)| dir).collect(),
                _ => Vec::new(),
            },
            others: match kind {
                TaskKind::Preload | TaskKind::Move => Vec::new(),
                _ => self.other_servers(entry),
            },
            offered: entry.branch.as_ref().and_then(|gb| gb.pre_download.as_ref()).map(|b| b.tag.clone()),
        };
        let me = self.clone();
        let entry = entry.clone();
        let dir = params.game_dir.clone();
        self.rt.spawn(async move {
            task::run(task.clone(), params).await;
            // The folder is read on a thread of its own, like every time.
            let look = move || {
                me.leave_to_the_move(&task, &dir);
                me.refresh_install(&entry.game.id, entry.config.as_ref());
                me.ctx.request_repaint();
            };
            let _ = tokio::task::spawn_blocking(look).await;
        });
    }

    /// A task says that the records in the game folder `dir` are not to be
    /// gone by until its files have been read, and that the folder would
    /// not take a note of that (`raised`), or that this has been seen to
    /// (see `task::TaskParams::doubt`). Kept with the settings, which are
    /// not on the game's drive, and written at once: the launcher may be
    /// on its way out. Kept of the game `id` as well as of the folder: the
    /// drive may come back under another letter, and the game be located
    /// there again (see `Settings::doubts`).
    pub(super) fn folder_in_doubt(&self, id: &str, dir: &Path, raised: bool) {
        let mut s = self.settings.lock();
        if s.set_doubt_of(id, dir, raised) {
            s.save();
            let what = if raised { "kept with the settings: the files are to be read before the records are gone by" } else { "no longer kept with the settings" };
            crate::note!("{}: {}", dir.display(), what);
        }
    }

    /// Move an installed game to `to`. Progress shows as a task, like an install.
    pub fn move_game(self: &Arc<Self>, entry: &Arc<GameEntry>, to: PathBuf) {
        let id = entry.game.id.clone();
        if self.tasks.at_work(&id)
            || self.running.lock().contains_key(&id)
            || self.uninstalling(&id)
        {
            return;
        }
        let Some(info) = self.installs.get(&id) else {
            return;
        };
        // Not into another game's folder: least of all one that holds what
        // a move left unfinished, which this move would clear away first.
        if let Some(why) = self.folder_refused(entry, &to) {
            self.toast(why);
            return;
        }
        let root = self.settings.lock().install_root();
        // One prompt for the install root covers every game below it.
        let grant = if to.starts_with(&root) { root.clone() } else { to.clone() };
        let task = GameTask::new(TaskKind::Move, id.clone(), String::new());
        self.tasks.on_show.lock().insert(id.clone(), task.clone());
        // From here on the folder is refused to every other game, on this
        // thread, before the move has made anything in it.
        self.installs.moving_to.lock().insert(id.clone(), to.clone());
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
                // The records came along with the files, and say no more
                // of a drive that went from under a download than they did
                // where they were (see `folder_in_doubt`).
                if s.carry_doubt(&from, &to) {
                    crate::note!("{} was not to be gone by until its files are read, and neither is {} it was moved to", from.display(), to.display());
                }
                s.save();
            };
            // A look through what is kept there for other servers is no task
            // and may be under way: a folder with a file open in it would be
            // copied, not renamed.
            task::stop_tidying(&from);
            let exe = entry.config.as_ref().map(|c| c.exe_file_name.as_str());
            if task::run_move(&task, &from, &to, &grant, exe, &arrived) {
                // `<game>\<server>` layout: drop the game folder if this was
                // its last server (remove_dir only removes an empty folder).
                if let Some(parent) = from.parent() {
                    if parent != root && parent.starts_with(&root) {
                        let _ = std::fs::remove_dir(parent);
                    }
                }
            }
            // Arrived, it is on record there; not arrived, the folder is
            // free again, or holds what the move left and is marked so.
            me.installs.moving_to.lock().remove(&id);
            me.refresh_install(&id, entry.config.as_ref());
            me.ctx.request_repaint();
        });
    }

    pub fn uninstall(self: &Arc<Self>, entry: &Arc<GameEntry>) {
        crate::note!("uninstall of {} ({}) asked for", entry.game.biz, entry.game.id);
        let id = entry.game.id.clone();
        // Not under a running game or task: files in use cannot be deleted.
        if self.tasks.at_work(&id) || self.running.lock().contains_key(&id) {
            return;
        }
        let Some(info) = self.installs.get(&id) else {
            return;
        };
        // Deleting a large game takes a while: until it is done the game
        // is neither started, repaired, moved nor uninstalled a second time.
        if !self.installs.uninstalling.lock().insert(id.clone()) {
            return;
        }
        let me = self.clone();
        let entry = entry.clone();
        std::thread::spawn(move || {
            // Asked of the game's program itself, before anything is
            // deleted: a game this launcher did not start is not among
            // those it knows to be running, and what it has open would be
            // all that is left of it.
            let exe = entry.config.as_ref().map_or("", |c| c.exe_file_name.as_str());
            if let Err(e) = task::game_in_use(&info.path, exe) {
                crate::note!("uninstall of {} not begun: {:#}", id, e);
                me.installs.uninstalling.lock().remove(&id);
                // The page of the game says so from here on.
                me.refresh_install(&id, entry.config.as_ref());
                let lang = me.settings.lock().language;
                me.toast(crate::failure::Cause::InUse.advice(lang));
                return;
            }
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
                    // Nothing is left there whose records could be gone
                    // by: an install begun in that folder later is a first
                    // one, with nothing to read before it (see
                    // `folder_in_doubt`).
                    s.set_doubt_of(&id, &info.path, false);
                    s.save();
                }
                // What a task that failed says is of a game that is gone,
                // and so is the folder `forget_empty_install` would look at.
                me.take_ended_task(&id);
            }
            // After a failure the game stays listed, to be uninstalled again.
            // Its folder is read anew before the game stops counting as
            // being uninstalled: what is known of it until then is what
            // was read before, a game that is installed and can be started,
            // and the read can take a couple of seconds.
            me.refresh_install(&id, entry.config.as_ref());
            me.installs.uninstalling.lock().remove(&id);
            me.ctx.request_repaint();
            let lang = me.settings.lock().language;
            match res {
                // What stays in the folder is said: gigabytes of it, where
                // the game has fetched data for itself.
                Ok(left) if left.files > 0 => {
                    crate::note!("{} files ({} bytes) the launcher did not install stay in {}", left.files, left.bytes, info.path.display());
                    me.toast(crate::i18n::tr2(
                        lang,
                        Text::UninstalledFilesLauncherDidNot,
                        &util::fmt_bytes(left.bytes),
                        &info.path.to_string_lossy(),
                    ));
                }
                Ok(_) => me.toast(me.tr(Text::Uninstalled)),
                Err(e) => {
                    crate::note!("the uninstall of {} did not finish: {:#}", id, e);
                    // What to do about it, where the cause is a known one;
                    // the error as it reads is in the log.
                    let why = crate::failure::classify(&e).map_or_else(|| format!("{:#}", e), |cause| cause.advice(lang));
                    me.toast(format!("{} {}", me.tr(Text::CouldNotUninstallCompletely), why));
                }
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
        *self.tasks.handed.lock() = Some((waiting, Instant::now()));
    }

    /// Start the tasks a launcher before this one left, as far as their
    /// games are known by now: called each time the launchers' answers have
    /// been put together. A task is started if the launcher has its game
    /// at the version the task was working towards and the game still calls
    /// for it, and dropped if not (`handover::verdict`). One whose game no
    /// launcher has named, or whose version is not the one that was kept
    /// from the last run, waits for the launchers still to answer, a few
    /// minutes at most.
    pub(super) fn resume_handed(self: &Arc<Self>) {
        // Held throughout: the launchers answer one right after the other,
        // and a task that waits for the second is not to be missed by it.
        let mut handed = self.tasks.handed.lock();
        let Some((waiting, since)) = handed.take() else { return };
        let expired = since.elapsed() > Duration::from_secs(handover::FRESH_SECS as u64);
        let mut later = Vec::new();
        for Waiting { task, said } in waiting {
            let id = task.game_id.as_str();
            let why_not = match self.catalogs.entry_heard(id) {
                _ if expired => "it was left too long ago",
                None => {
                    later.push(Waiting { task, said });
                    continue;
                }
                Some((entry, fresh)) => {
                    let info = self.installs.get(id);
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
}
