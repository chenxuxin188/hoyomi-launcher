//! The installed games: what is found in the folder each is on record as
//! being in, and what that says of the game.

use super::*;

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
    pub(super) fn of(path: &Path) -> Reach {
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
pub(super) enum FolderNote {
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
pub(super) fn folder_note(noted: &mut HashSet<String>, id: &str, was: Option<Reach>, is: Option<Reach>, installing: bool) -> Option<FolderNote> {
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

/// The game other than `id` that is on record (`on_record`: ids with their
/// folders) in `dir`, in a folder inside it or in one around it. Going by
/// the paths as they are written first, which asks nothing of the disk;
/// then, for the folders that were found when last looked at (`there`),
/// by what the disk says they are, which also finds one that is reached by
/// another name. A folder on a drive that is not connected is compared as
/// written only: nothing waits for it, and nothing is refused on its
/// account that cannot be told to be in its way.
pub(super) fn taken_by(on_record: &[(String, PathBuf)], there: impl Fn(&str) -> bool, id: &str, dir: &Path) -> Option<String> {
    let others = || on_record.iter().filter(|(other, _)| other != id);
    others()
        .find(|(_, path)| task::overlap_as_written(dir, path))
        .or_else(|| others().find(|(other, path)| there(other) && task::overlap(dir, path) == Some(true)))
        .map(|(other, _)| other.clone())
}

/// Whether the folder that was read at `read` for a game and found to hold
/// nothing may be forgotten now, on behalf of the install `ended` (`None`:
/// one that was never started here). The reading can have taken long, on a
/// share that has dropped, and the user has not waited: not if another
/// folder is on record by now (`on_record`), and not if another task is on
/// show for the game (`on_show`), which is at work in the folder or will
/// see to it when it is dismissed in turn.
pub(super) fn may_forget(on_record: Option<&Path>, read: &Path, on_show: Option<&Arc<GameTask>>, ended: Option<&Arc<GameTask>>) -> bool {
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
    /// Whether the game's program was in use when the folder was looked
    /// at: the game is running, whoever started it (see `fsx::in_use`).
    /// What the game's page goes by for a game this launcher did not start;
    /// a task asks again for itself before it touches anything. Not asked,
    /// and `false`, of a game this launcher has started itself.
    pub in_use: bool,
}

/// What puts the user's choices for an install into the game's settings:
/// see `Shared::start_install`.
pub(super) type Chosen<'a> = Box<dyn FnOnce(&mut GameSettings) + 'a>;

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

    /// What was read, and with it whether the game's program `exe` is in
    /// use at this moment: neither `read` asks. Asking opens the program
    /// for writing for a moment, and Windows starts no program from a file
    /// that somebody has open so: it is not to be asked of a game the
    /// launcher itself is starting (see `Shared::refresh_install_as`). In
    /// one try, like a look at once: see `fsx::in_use`.
    pub(super) fn asked_if_in_use(mut self, exe: Option<&str>) -> Self {
        let exe = exe.filter(|_| self.has_exe).and_then(|exe| util::safe_join(&self.path, exe));
        self.in_use = exe.is_some_and(|exe| crate::fsx::in_use(&exe));
        self
    }

    pub(super) fn look(path: PathBuf, exe: Option<&str>, patient: bool) -> Self {
        let unreachable = |path, reach| Self { path, reach, state: None, has_exe: false, in_use: false };
        let reach = Reach::of(&path);
        if reach != Reach::There {
            return unreachable(path, reach);
        }
        let record = if patient { InstallState::read(&path) } else { InstallState::read_once(&path) };
        match record {
            Ok(state) => {
                let exe = exe.and_then(|exe| util::safe_join(&path, exe)).filter(|exe| exe.is_file());
                Self { path, reach, state, has_exe: exe.is_some(), in_use: false }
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

    /// Whether the game of the server that has the id `id` is here in
    /// full and at rest: no download under way, and not another server's
    /// game that is yet to be converted (see `convert`). What a game is
    /// copied or converted from.
    pub fn settled_for(&self, id: &str) -> bool {
        self.state.as_ref().is_some_and(|s| !s.tag.is_empty() && s.in_progress.is_none() && !s.removing && !s.of_another_server(id))
    }

    /// Whether this is a first install that never finished: nothing of the
    /// game was ever whole here. (An update that was cut short is not one:
    /// to give that up would be to uninstall the game.)
    pub fn never_finished(&self) -> bool {
        self.state.as_ref().is_some_and(|s| s.tag.is_empty() && !s.removing)
    }

    /// Whether an uninstall was begun here and not finished: part of the
    /// game's files are gone, and the rest is to follow.
    pub fn removing(&self) -> bool {
        self.state.as_ref().is_some_and(|s| s.removing)
    }
}

/// Size of one downloadable category, for the install dialog.
#[derive(Clone)]
pub struct PackageSize {
    pub field: String,
    pub download: u64,
    pub installed: u64,
}

/// What is known of the folders the games are in, and what is being done
/// to those as a whole.
#[derive(Default)]
pub struct Installs {
    /// What the last look at each game's folder found, by the id of the
    /// game; nothing of a game that is on record nowhere.
    pub(super) found: Mutex<HashMap<String, Arc<InstallInfo>>>,
    /// Numbers the looks taken at game folders, and for each game the
    /// number of the one `found` has it from: see `Shared::refresh_install`.
    looks: AtomicU64,
    from: Mutex<HashMap<String, u64>>,
    /// Whether a look the interface asked for by itself is under way:
    /// see `Shared::recheck_install`.
    rechecking: AtomicBool,
    /// The games whose folder the log has down as not found, and not as
    /// found again since: see `folder_note`.
    missing_noted: Mutex<HashSet<String>>,
    /// Games being uninstalled: nothing else is started on them meanwhile.
    pub(super) uninstalling: Mutex<HashSet<String>>,
    /// Where the games being moved are going, from the moment the move is
    /// asked for until it has ended. The folder is the game's only once it
    /// has arrived, and marked as a move's only once the move has listed
    /// what it is to copy: an install begun in it meanwhile would find
    /// neither (see `Shared::folder_refused`).
    pub(super) moving_to: Mutex<HashMap<String, PathBuf>>,
}

impl Installs {
    /// What is known of the folder of the game `id`; `None` if none is on record.
    pub fn get(&self, id: &str) -> Option<Arc<InstallInfo>> {
        self.found.lock().get(id).cloned()
    }
}

impl Shared {
    /// Re-read the on-disk state of a game's installation.
    ///
    /// The disk is read before `Installs::found` is taken, never under it: the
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

    pub(super) fn refresh_install_as(&self, game_id: &str, config: Option<&LaunchConfig>, patient: bool) {
        let look = self.installs.looks.fetch_add(1, Ordering::Relaxed) + 1;
        let path = self
            .settings
            .lock()
            .games
            .get(game_id)
            .and_then(|g| g.install_path.clone());
        let exe = config.map(|c| c.exe_file_name.as_str());
        let info = path.map(|path| {
            let info = if patient { InstallInfo::read(path, exe) } else { InstallInfo::read_at_once(path, exe) };
            // A game this launcher is starting, or has started, is known
            // to run without its program being asked, and asking could be
            // what keeps it from starting: Windows may be creating its
            // process at this very moment, after the prompt for
            // administrator rights that brought the window back to the
            // front, which is what set this look going. `launch` puts the
            // game among those running before it starts it; looked at
            // here, after the folder was read, which can take a while.
            let launched = self.running.lock().contains_key(game_id);
            Arc::new(if launched { info } else { info.asked_if_in_use(exe) })
        });
        let before = {
            let mut installs = self.installs.found.lock();
            let mut from = self.installs.from.lock();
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
        let note = folder_note(&mut self.installs.missing_noted.lock(), game_id, was, is, installing);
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
        if !self.installs.found.lock().contains_key(&entry.game.id) {
            return true;
        }
        // One at a time of those nobody asked for: a place on the network
        // that does not answer keeps each waiting for half a minute, and
        // the window may come to the front many times meanwhile.
        if !by_hand && self.installs.rechecking.swap(true, Ordering::Relaxed) {
            return false;
        }
        let (me, entry) = (self.clone(), entry.clone());
        self.rt.spawn_blocking(move || {
            me.refresh_install(&entry.game.id, entry.config.as_ref());
            if !by_hand {
                me.installs.rechecking.store(false, Ordering::Relaxed);
            }
            let reached = me.installs.get(&entry.game.id).is_none_or(|i| i.reachable());
            if by_hand && !reached {
                me.toast(me.tr(Text::GameFolderStillCannotReached));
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
            self.settings_changed();
            crate::note!("{} ({}) is no longer on record in {}, at the user's wish", entry.game.biz, id, path.display());
        }
        // What a task that failed there says is of a folder that is no
        // longer the game's, and its Retry would find none to work in.
        // Nothing is left for `forget_empty_install` to do either.
        self.take_ended_task(id);
        self.refresh_install(id, entry.config.as_ref());
        self.toast(self.tr(Text::FolderForgottenNothingTouched));
    }

    /// How a game stands on each of the servers where it has these ids.
    pub fn standings<'a>(&self, ids: impl Iterator<Item = &'a str>) -> Vec<Standing> {
        let found: Vec<(&str, Option<Arc<InstallInfo>>)> = {
            let installs = self.installs.found.lock();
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
    pub(super) fn take_ended_task(&self, id: &str) -> Option<Arc<GameTask>> {
        let mut tasks = self.tasks.lock();
        match tasks.get(id) {
            Some(task) if task.phase().is_final() => tasks.remove(id),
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
    pub(super) fn forget_empty_install(&self, task: &Arc<GameTask>) {
        if came_to_nothing(task) {
            self.forget_if_empty(&task.game_id, Some(task));
        }
    }

    /// Forget the folder on record for the game `id` if it is known to
    /// hold nothing of the game: see `forget_empty_install`. `ended`: the
    /// install this is done for, where it was started by this launcher.
    pub(super) fn forget_if_empty(&self, id: &str, ended: Option<&Arc<GameTask>>) {
        // Not without knowing the game's program by name: a folder that
        // has it was located by the user, and stays.
        let Some(entry) = self.catalogs.entry_of(id) else { return };
        let Some(exe) = entry.config.as_ref().map(|c| c.exe_file_name.as_str()) else { return };
        let Some(path) = self.settings.lock().games.get(id).and_then(|g| g.install_path.clone()) else { return };
        // Looked at now: what `Installs` has may be from before the task.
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
}
