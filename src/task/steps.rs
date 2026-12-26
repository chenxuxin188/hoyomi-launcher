//! The steps of an install, an update, a repair and a pre-download, from
//! the look at the folder to the version that is installed in it. `task::run`
//! is what begins them and says how they ended.

use super::*;

/// A task from its beginning to its end.
pub(super) async fn run_inner(task: &Arc<GameTask>, p: TaskParams) -> Result<Outcome> {
    let langs = check(task, &p).await?;
    // A server that does not answer is asked again and again, for minutes
    // in all: Cancel is not to wait for that.
    let Some(manifests) = unless_stopped(&task.control.cancel, fetch_lists(&p.api, p.source, &p.branch, &langs)).await? else {
        return Ok(Outcome::Cancelled);
    };
    carry_out(task, p, langs, manifests).await
}

/// Make what is in the game's folder the version that `manifests` list,
/// step by step. A step that was stopped says so, and the task ends there.
pub(super) async fn carry_out(task: &Arc<GameTask>, p: TaskParams, langs: Vec<String>, manifests: Vec<LoadedManifest>) -> Result<Outcome> {
    let Opened { lock, recorded, mut state } = open(task, &p).await?;
    let was = state.tag.clone();

    // ---- Work out what is already on disk.
    let Found { trust, from } = judge(task, &p, recorded, &mut state).await?;
    let scan = Scan {
        task: task.clone(),
        game_dir: p.game_dir.clone(),
        game_id: p.game_id.clone(),
        tag: p.branch.tag.clone(),
        state: state.clone(),
        trust,
        from: from.clone(),
        donors: p.donors.clone(),
        manifests,
    };
    let Scanned { mut plan, manifests, begun } = tokio::task::spawn_blocking(move || scan.run()).await??;
    if let Some(begun) = begun {
        state = begun;
    }
    if task.control.cancel.is_cancelled() {
        return Ok(Outcome::Cancelled);
    }
    room_for(&p.game_dir, &plan)?;

    // The manifests end here. What the download goes by is in the plan, and
    // the end of the task needs their names and the copies written beside
    // the download below. Kept, they would be tens of megabytes for a game
    // of a hundred thousand chunks, held for as long as the download takes
    // or stays paused.
    let fields: Vec<String> = manifests.iter().map(|m| m.field.clone()).collect();
    if task.kind == TaskKind::Preload {
        drop(manifests);
    } else {
        put_on_record(&p, manifests, &mut plan, &mut state).await?;
    }

    // ---- Download.
    let obsolete = plan.obsolete.clone();
    if download(task, &p, plan, &mut state).await? == Outcome::Cancelled {
        return Ok(Outcome::Cancelled);
    }

    // ---- Finalize.
    task.set_phase(Phase::Finalizing);
    if task.kind == TaskKind::Preload {
        let game_dir = p.game_dir.clone();
        state.preload_tag = Some(p.branch.tag.clone());
        tokio::task::spawn_blocking(move || state.save(&game_dir)).await??;
        return Ok(Outcome::Completed);
    }
    if !component(task, &p).await? {
        return Ok(Outcome::Cancelled);
    }
    let finish = Finish {
        game_dir: p.game_dir.clone(),
        game_id: p.game_id.clone(),
        source: p.source,
        biz: p.biz.clone(),
        tag: p.branch.tag.clone(),
        offered: p.offered.clone(),
        from,
        fields,
        obsolete,
        state,
    };
    tokio::task::spawn_blocking(move || finish.run()).await??;
    if was != p.branch.tag {
        // Behind the task, which is done: it would be said to be finishing
        // for as long as another server takes to answer. The lock goes
        // first: that look takes it for itself, and lets go of it for
        // whatever begins in the folder.
        drop(lock);
        let others = p.others.into_iter().filter(|o| o.id != p.game_id).collect();
        look_through_kept(p.game_dir, p.api, others, langs, task.control.cancel.child_token());
    }
    Ok(Outcome::Completed)
}

/// Whether the task can be begun at all: its folder may be written to, no
/// move is copying into it, the game does not run, and the version is one
/// that can be. Nothing is changed. Returns the voice packs it goes by.
async fn check(task: &Arc<GameTask>, p: &TaskParams) -> Result<Vec<String>> {
    task.set_phase(Phase::Preparing);
    // From the start where they were chosen for it: it may fail before it
    // has looked at the folder, and is then tried again for the same packs.
    task.langs_settled.store(p.langs_chosen, Ordering::Relaxed);
    let on_record = {
        // May show a UAC prompt and wait for it, so keep it off the async workers.
        let (dir, grant) = (p.game_dir.clone(), p.grant_dir.clone());
        // What is fetched beside the game for its next version touches
        // none of its files, and goes on while the game is played.
        let exe = (task.kind != TaskKind::Preload).then(|| p.exe_name.clone());
        let kind = task.kind;
        tokio::task::spawn_blocking(move || -> Result<Option<InstallState>> {
            // Said before Windows is asked for rights to the folder and
            // the servers for the game; asked again where it counts.
            not_moved_into(&dir, kind)?;
            crate::access::ensure_writable(&dir, &grant)?;
            // Before anything is asked for or put on record: a game that
            // runs has its files open, whoever started it.
            if let Some(exe) = exe {
                game_in_use(&dir, &exe)?;
            }
            InstallState::for_task(&dir)
        })
        .await??
    };
    let langs = match p.langs_chosen {
        true => p.audio_langs.clone(),
        false => langs_in_force(&p.audio_langs, on_record.as_ref()),
    };
    if !same_langs(&langs, &p.audio_langs) {
        crate::note!("the settings name the voice packs {:?} and the game is installed with {:?}: it keeps those", p.audio_langs, langs);
        if let Some(settled) = &p.langs_settled {
            settled(&langs);
        }
    }
    task.langs_settled.store(true, Ordering::Relaxed);
    // Both become parts of file names and of what is written to config.ini.
    if !util::plain_name(&p.branch.tag, 64) || !util::plain_name(&p.biz, 64) {
        bail!("the server names a version that cannot be one: {:?} of {:?}", p.branch.tag, p.biz);
    }
    Ok(langs)
}

/// The game's folder, taken hold of.
struct Opened {
    /// One task per game folder at a time, across launcher instances.
    lock: std::fs::File,
    /// Whether there was a record there: `state` is a new one otherwise.
    recorded: bool,
    state: InstallState,
}

/// Take hold of the game's folder, made if it is not there.
async fn open(task: &GameTask, p: &TaskParams) -> Result<Opened> {
    let meta = GameFolder(&p.game_dir).meta();
    // Not into a folder a move is copying another game into: that move
    // holds no lock a task would meet below, and its mark could be taken
    // away from under it. Asked before anything is made in the folder; a
    // move that begins after this finds the folder no longer empty.
    not_moved_into(&p.game_dir, task.kind)?;
    std::fs::create_dir_all(&meta)
        .with_context(|| format!("cannot create {}", meta.display()))?;
    let lock = {
        let dir = p.game_dir.clone();
        tokio::task::spawn_blocking(move || claim(&dir)).await??
    };
    // The folder is the game's from here on, whatever a move that was cut
    // short left in it: see `left_by_a_move`. No move holds that mark now.
    let _ = std::fs::remove_file(p.game_dir.join(MOVING));
    // Read and written on threads that may wait: a record another program
    // holds for a moment is waited for (see `InstallState::read`). One
    // that is held for longer ends the task here, with nothing changed: it
    // was read a moment ago, and is not to count as none now.
    let on_record = {
        let dir = p.game_dir.clone();
        tokio::task::spawn_blocking(move || InstallState::for_task(&dir)).await??
    };
    Ok(Opened { lock, recorded: on_record.is_some(), state: on_record.unwrap_or_default() })
}

/// What is in the game's folder, as far as the records tell.
struct Found {
    trust: Trust,
    /// The game here is another server's, and the folder was handed to this
    /// one: its game is made of that one where it stands (see `convert`).
    from: Option<String>,
}

/// Decide by what is on record how far the files are to be read. Where they
/// are read in place of the records, or a drive was in doubt, the folder
/// says so before that is begun (see `TaskParams::distrust`).
async fn judge(task: &GameTask, p: &TaskParams, recorded: bool, state: &mut InstallState) -> Result<Found> {
    let (game_dir, tag, kind) = (&p.game_dir, &p.branch.tag, task.kind);
    let journal_path = GameFolder(game_dir).journal(tag);
    task.set_phase(Phase::Scanning);
    let from = state.server.clone().filter(|_| state.of_another_server(&p.game_id));
    if let Some(from) = &from {
        if kind == TaskKind::Preload {
            bail!("the game in {} is being converted to another server: nothing is pre-downloaded for it", game_dir.display());
        }
        // Both become names of folders.
        if !util::plain_name(from, 64) || !util::plain_name(&p.game_id, 64) {
            bail!("the game cannot be converted between {:?} and {:?}", from, p.game_id);
        }
        crate::note!("the game in {} is that of the server {}: it is converted to {}", game_dir.display(), from, p.game_id);
        task.converting.store(true, Ordering::Relaxed);
    }
    let has_exe = util::safe_join(game_dir, &p.exe_name).is_some_and(|exe| exe.is_file());
    let fresh_foreign =
        state.tag.is_empty() && state.in_progress.is_none() && !journal_path.exists() && has_exe;
    let crashed = util::crashed_since(state.session_started);
    // A pre-download writes into no file of the game, and sees to nothing.
    let doubted = p.distrust && kind != TaskKind::Preload;
    let distrust = doubted && !nothing_to_doubt(recorded, journal_path.exists(), has_exe);
    let trust = trust(kind, state, tag, fresh_foreign, journal_path.is_file(), crashed, distrust);
    if doubted {
        // What an earlier scan noted as whole may have been read out of
        // Windows' memory before it had reached the disk that then went.
        let dir = game_dir.clone();
        tokio::task::spawn_blocking(move || forget_notes(&dir)).await?.context("cannot remove the notes of an earlier scan")?;
    }
    if trust.mode == ScanMode::Verify && state.in_progress.is_some() && !state.needs_verify {
        // The records of the unfinished download are about to be replaced by
        // what reading the files finds. Should that be cut short, there is
        // nothing left to go by, and the next run has to read them again.
        state.needs_verify = true;
        state.journal_complete = false;
        state.save_behind(game_dir).await?;
    }
    if doubted {
        // The folder says so itself from here on, where it has anything
        // under way; where it has not, its record names nothing that this
        // launcher has not seen onto the disk.
        let what = if distrust { "its files are read before anything is taken for granted" } else { "nothing is on record in it by now, and nothing is taken for granted" };
        crate::note!("the drive of {} went from under a download: {}", game_dir.display(), what);
        tell_doubt(&p.doubt, false).await;
    }
    Ok(Found { trust, from })
}

/// The scan: what is in the game's folder, and what is to be done to make
/// it the version wanted. For a conversion and for an install next to
/// another server's, what can be had without a download is put in place
/// before that. Blocking, for as long as reading a hundred gigabytes takes.
struct Scan {
    task: Arc<GameTask>,
    game_dir: PathBuf,
    game_id: String,
    tag: String,
    /// What is on record in the folder.
    state: InstallState,
    trust: Trust,
    from: Option<String>,
    donors: Vec<PathBuf>,
    manifests: Vec<LoadedManifest>,
}

/// What a scan came to.
struct Scanned {
    plan: plan::Plan,
    manifests: Vec<LoadedManifest>,
    /// The record as the scan has left it, where it wrote one.
    begun: Option<InstallState>,
}

/// What the lists and the journal in the folder say of it.
struct Known {
    mode: ScanMode,
    done: HashSet<u64>,
    old_files: HashSet<String>,
    /// The lists of the server a game is converted from.
    had: Vec<crate::sophon::proto::SophonManifestProto>,
}

/// A hard disk is read a file or two at a time (see `fsx::seeks`).
fn on_hard_disk(dir: &Path) -> bool {
    crate::fsx::seeks(dir) == Some(true)
}

/// Whether files are to be copied one at a time from or to `dir`: it is on a
/// hard disk, or on a drive that does not say whether it is one, which is
/// written to as one that is (see `moving::hands`). Reading such a drive
/// several files at a time leaves nothing behind, and is not held back.
pub(super) fn copied_singly(dir: &Path) -> bool {
    crate::fsx::seeks(dir) != Some(false)
}

impl Scan {
    fn run(self) -> Result<Scanned> {
        let folder = GameFolder(&self.game_dir);
        let kind = self.task.kind;
        let Known { mode, mut done, old_files, had } = self.known();
        // A scan the user asked for goes by notes only while such a
        // scan began them, or went on with them, within the last hours.
        let notes_age = (kind == TaskKind::Repair).then_some(REPAIR_NOTES_SECS);
        // What another server of the game has installed here is copied
        // from there, and counts as in place like what the journal names.
        let mut begun = None;
        if let Some(from) = self.from.as_ref().filter(|_| mode != ScanMode::Stage) {
            begun = self.convert(from, had, mode, &mut done)?;
        }
        if kind == TaskKind::Install && mode != ScanMode::Stage && !self.donors.is_empty() {
            if let Some(first) = self.reuse(mode, notes_age, &mut done)? {
                begun = Some(first);
            }
        }
        let staged: HashSet<String> = if mode == ScanMode::Stage {
            std::fs::read_dir(folder.staging(&self.tag))
                .map(|rd| {
                    rd.flatten()
                        .filter_map(|e| e.file_name().into_string().ok())
                        .collect()
                })
                .unwrap_or_default()
        } else {
            HashSet::new()
        };
        // A scan picks up where one that was cut short left off.
        let verified = (mode == ScanMode::Verify).then(|| plan::Verified::open(&folder.verified(), notes_age));
        let seeks = mode == ScanMode::Verify && on_hard_disk(&self.game_dir);
        if seeks {
            crate::note!("reading two files at a time: {} is on a hard disk", self.game_dir.display());
        }
        let plan = plan::build_plan(PlanInput {
            root: &self.game_dir,
            manifests: &self.manifests,
            done: &done,
            old_files: &old_files,
            staged: &staged,
            mode,
            scan: &self.task.scan,
            cancel: &self.task.scan_cancel,
            verified: verified.as_ref(),
            seeks,
        })?;
        Ok(Scanned { plan, manifests: self.manifests, begun })
    }

    /// Read the lists of the installed version, those of a download under
    /// way and its journal, as far as each counts.
    fn known(&self) -> Known {
        let folder = GameFolder(&self.game_dir);
        let Trust { mut mode, journal_only } = self.trust;
        let mut done = HashSet::new();
        let mut old_files = HashSet::new();
        let mut had = Vec::new();
        let have_installed = !self.state.tag.is_empty();
        // The lists of a game whose uninstall was cut short still name what is
        // left of it: what the version being installed has no use for goes.
        if have_installed || self.state.removing {
            for field in &self.state.fields {
                let trusted = have_installed && (mode == ScanMode::Stage || (mode == ScanMode::Fast && !journal_only));
                let old = load_saved_manifest(&self.game_dir, field);
                match &old {
                    Some(old) if trusted => plan::collect_keys(old, &mut done, &mut old_files),
                    Some(old) => plan::collect_keys(old, &mut HashSet::new(), &mut old_files),
                    // A record of the installed version is gone, and with
                    // it the means to tell what has changed: read the files.
                    None if mode == ScanMode::Fast && !journal_only => mode = ScanMode::Verify,
                    None => {}
                }
                if self.from.is_some() {
                    had.extend(old);
                }
            }
        }
        if mode != ScanMode::Stage {
            // What an unfinished download has put there counts as there
            // before: files it made that this one does not want (a voice
            // pack since deselected, a version since replaced) go.
            for old in manifests_in(&folder.pending()) {
                plan::collect_keys(&old, &mut HashSet::new(), &mut old_files);
            }
        }
        if journal_only {
            done = engine::read_journal(&folder.journal(&self.tag));
        }
        Known { mode, done, old_files, had }
    }

    /// Make the most of the game of the server `from` that is here, whose
    /// lists are `had` (see `convert::bring_over`). What it puts in place
    /// is added to `done`. Returns the record, where it had to begin one.
    fn convert(&self, from: &str, had: Vec<crate::sophon::proto::SophonManifestProto>, mode: ScanMode, done: &mut HashSet<u64>) -> Result<Option<InstallState>> {
        let folder = GameFolder(&self.game_dir);
        let journal_path = folder.journal(&self.tag);
        let journal_only = self.trust.journal_only;
        self.task.set_phase(Phase::Reusing);
        // Before anything is renamed or taken away, the folder is
        // put on record as a download towards the other server's
        // version that only its journal speaks for: the installed
        // lists are those of the server left behind, and from the
        // first file that is renamed they no longer say what is
        // here. The journal begins with what they vouch for.
        // Stopped after this, it is a download to go on with.
        let first = mode == ScanMode::Fast && !journal_only && self.state.in_progress.is_none();
        let mut begun = None;
        if first {
            let vouched: Vec<u64> = done.iter().copied().collect();
            // What was fetched ahead for the next version was
            // fetched for the other server's files.
            begun = Some(self.begin(&vouched, InstallState { preload_tag: None, ..self.state.clone() })?);
            let _ = std::fs::remove_dir_all(folder.stagings());
        }
        let (scan, to) = (&self.task.scan, &self.game_id);
        let noted = (first || journal_only).then_some(journal_path.as_path());
        let brought = crate::convert::bring_over(&self.game_dir, &self.manifests, &had, from, to, done, mode == ScanMode::Fast, noted, scan, &self.task.scan_cancel)?;
        drop(had);
        crate::note!(
            "converting from the server {}: {} files ({}) of it kept, {} renamed, {} ({}) put back from what was kept of {}, {} of the game's own moved along",
            from,
            brought.kept,
            util::fmt_bytes(brought.kept_bytes),
            brought.renamed,
            brought.restored,
            util::fmt_bytes(brought.restored_bytes),
            to,
            brought.followed
        );
        self.back_to_scanning();
        Ok(begun)
    }

    /// Copy what the installs of other servers have in common with this one
    /// (see `reuse`). What arrives is added to `done`. Returns the record,
    /// where it had to begin one.
    fn reuse(&self, mode: ScanMode, notes_age: Option<i64>, done: &mut HashSet<u64>) -> Result<Option<InstallState>> {
        let folder = GameFolder(&self.game_dir);
        let journal_path = folder.journal(&self.tag);
        self.task.set_phase(Phase::Reusing);
        // A first install is put on record before anything is copied
        // into its folder, as it is before anything is downloaded:
        // stopped here, it is an unfinished install that can be
        // gone on with or discarded, not files nobody answers for.
        let first = mode == ScanMode::Fast && self.state.tag.is_empty() && self.state.in_progress.is_none() && !journal_path.exists();
        let mut begun = None;
        if first {
            // Room for all of it, not only for what is copied.
            if let Some(free) = util::disk_free(&self.game_dir) {
                let need = self.whole() + failure::SPARE_BYTES;
                if free < need {
                    return Err(failure::no_space(need, free));
                }
            }
            begun = Some(self.begin(&[], InstallState { removing: false, ..self.state.clone() })?);
        }
        // Where the journal is all that a resumed download goes by,
        // each file is noted in it as it arrives.
        let noted = (first || self.trust.journal_only).then_some(journal_path.as_path());
        // Where the files are about to be read, one that has just
        // been copied and found whole is put down as read.
        let notes = (mode == ScanMode::Verify).then(|| plan::Verified::open(&folder.verified(), notes_age));
        let slow = copied_singly(&self.game_dir) || self.donors.iter().any(|dir| copied_singly(dir));
        if slow {
            crate::note!("copying one file at a time: a hard disk is read from or written to, or a drive that does not say whether it is one");
        }
        let (scan, cancel) = (&self.task.scan, &self.task.scan_cancel);
        let reused = crate::reuse::copy_shared(&self.game_dir, &self.manifests, &self.donors, done, mode == ScanMode::Fast, noted, notes.as_ref(), slow, scan, cancel)?;
        // Let go before the scan opens them, to find what was added.
        drop(notes);
        crate::note!("{} files ({}) copied from another server of the game", reused.files, util::fmt_bytes(reused.bytes));
        self.back_to_scanning();
        Ok(begun)
    }

    /// The size of the version wanted, installed.
    fn whole(&self) -> u64 {
        self.manifests
            .iter()
            .flat_map(|m| m.proto.assets.iter())
            .filter(|a| !a.is_dir())
            .map(|a| a.asset_size.max(0) as u64)
            .sum()
    }

    /// Put `state` on record as that of a download towards the version
    /// wanted, of which the chunks `there` are in place. The record last,
    /// once what it speaks of is there.
    fn begin(&self, there: &[u64], mut state: InstallState) -> Result<InstallState> {
        write_pending(&self.game_dir, self.manifests.iter().map(|m| (m.field.as_str(), m.raw.as_slice())))?;
        write_journal(&GameFolder(&self.game_dir).journal(&self.tag), there)?;
        state.in_progress = Some(self.tag.clone());
        state.total_bytes = self.whole();
        state.done_bytes = 0;
        state.needs_verify = false;
        state.journal_complete = true;
        state.session_started = util::now_unix();
        state.save(&self.game_dir)?;
        Ok(state)
    }

    fn back_to_scanning(&self) {
        self.task.scan.total.store(0, Ordering::Relaxed);
        self.task.scan.done.store(0, Ordering::Relaxed);
        self.task.set_phase(Phase::Scanning);
    }
}

/// An error where the disk has no room for what `plan` adds to it.
fn room_for(game_dir: &Path, plan: &plan::Plan) -> Result<()> {
    if let Some(free) = util::disk_free(game_dir) {
        let need = plan.alloc_bytes + failure::SPARE_BYTES;
        if plan.alloc_bytes > 0 && free < need {
            return Err(failure::no_space(need, free));
        }
    }
    Ok(())
}

/// From here on the files change under the installed version's manifests, so
/// what is in place is put on record first: the manifests of the version
/// being installed (they name the files an uninstall has to remove), and a
/// journal of every chunk found good.
async fn put_on_record(p: &TaskParams, manifests: Vec<LoadedManifest>, plan: &mut plan::Plan, state: &mut InstallState) -> Result<()> {
    let (dir, journal) = (p.game_dir.clone(), GameFolder(&p.game_dir).journal(&p.branch.tag));
    // Only the journal is made from these; the download has no use for them.
    let known = std::mem::take(&mut plan.known);
    state.in_progress = Some(p.branch.tag.clone());
    state.total_bytes = plan.install_bytes;
    state.done_bytes = plan.install_bytes.saturating_sub(plan.total_bytes);
    state.needs_verify = false;
    state.journal_complete = true;
    state.session_started = util::now_unix();
    // An install over what an uninstall left behind is an install like
    // any other from here on: to be gone on with, or discarded.
    state.removing = false;
    // The record last, once what it speaks of is there.
    let record = state.clone();
    tokio::task::spawn_blocking(move || -> Result<()> {
        write_pending(&dir, manifests.iter().map(|m| (m.field.as_str(), m.raw.as_slice())))?;
        write_journal(&journal, &known)?;
        record.save(&dir)
    })
    .await?
}

/// Carry out `plan`. How far it got is put on record, however it ends.
async fn download(task: &GameTask, p: &TaskParams, plan: plan::Plan, state: &mut InstallState) -> Result<Outcome> {
    let (kind, folder) = (task.kind, GameFolder(&p.game_dir));
    let staging_dir = folder.staging(&p.branch.tag);
    if kind == TaskKind::Install {
        // An install shows the whole of it, as the card of an unfinished
        // one does: gone on with, it does not begin again at nothing. An
        // update, a repair and a pre-download show what the run changes.
        task.progress.base_bytes.store(state.done_bytes, Ordering::Relaxed);
    }
    // The files have been read. What their count shows from here on is
    // the one thing that is downloaded while finishing (see `component`).
    task.scan.total.store(0, Ordering::Relaxed);
    task.scan.done.store(0, Ordering::Relaxed);
    task.set_phase(Phase::Downloading);
    let cfg = EngineConfig {
        mem_budget: p.mem_budget,
        staging_dir: if kind == TaskKind::Preload || staging_dir.is_dir() {
            Some(staging_dir)
        } else {
            None
        },
        stage_only: kind == TaskKind::Preload,
        journal: if kind == TaskKind::Preload {
            None
        } else {
            Some(folder.journal(&p.branch.tag))
        },
    };
    let ran = engine::run(
        plan,
        cfg,
        p.tuning.clone(),
        task.progress.clone(),
        task.control.clone(),
    )
    .await;
    if kind != TaskKind::Preload {
        // How far it got, for what is shown should it stop here.
        let written = task.progress.done_bytes.load(Ordering::Relaxed);
        state.done_bytes = state.done_bytes.saturating_add(written).min(state.total_bytes);
        if let Err(e) = state.save_behind(&p.game_dir).await {
            // The folder will not take its record, and Windows names none
            // of the reasons that are a file's own: the drive is no longer
            // there. What was written last may be gone with it, and the
            // record that is there still says to go by the journal.
            let its_disk = e.chain().find_map(|e| e.downcast_ref::<std::io::Error>()).is_none_or(failure::disk_in_doubt);
            if its_disk {
                crate::note!("the record in {} could not be written ({:#}): kept with the settings that its files are to be read first", p.game_dir.display(), e);
                tell_doubt(&p.doubt, true).await;
            }
        }
    }
    ran
}

/// Give a Bilibili edition what it signs in with. Before the version counts
/// as installed: one that cannot sign in is not one, and is finished by
/// trying again. `false`: stopped.
async fn component(task: &GameTask, p: &TaskParams) -> Result<bool> {
    let fresh = task.kind == TaskKind::Repair;
    // Its download is shown as the files read were: nothing is being
    // read by now.
    let download = crate::channel::Download { cancel: &task.control.cancel, progress: &task.scan, tuning: &p.tuning };
    crate::channel::ensure(&p.api, p.source, &p.game_id, &p.game_dir, fresh, download)
        .await
        .context("the Bilibili sign-in component could not be installed")
}

/// The end of a task whose download is done: the version in the folder
/// becomes the one that is installed there. Blocking.
struct Finish {
    game_dir: PathBuf,
    game_id: String,
    source: Source,
    biz: String,
    tag: String,
    offered: Option<String>,
    from: Option<String>,
    fields: Vec<String>,
    obsolete: Vec<PathBuf>,
    state: InstallState,
}

impl Finish {
    fn run(self) -> Result<()> {
        let Finish { game_dir, tag, source, fields, mut state, .. } = self;
        let folder = GameFolder(&game_dir);
        remove_obsolete(&self.obsolete);
        if self.from.is_some() {
            // While the lists of the server left behind are still there
            // to say which folders its files were in.
            let old: Vec<String> = state
                .fields
                .iter()
                .filter_map(|field| load_saved_manifest(&game_dir, field))
                .flat_map(|m| m.assets.into_iter().map(|a| a.asset_name))
                .collect();
            crate::convert::settle(&game_dir, &self.game_id, old.iter().map(String::as_str));
            if !source.bilibili() {
                // What a Bilibili edition signs in with is no part of this
                // one, except where this one's own lists name the file.
                let fold = |name: &str| name.replace('\\', "/").to_lowercase();
                let listed: HashSet<String> = manifests_in(&folder.pending()).iter().flat_map(|m| m.assets.iter().map(|a| fold(&a.asset_name))).collect();
                crate::channel::remove(&game_dir, |name| listed.contains(&fold(name)));
            }
        }
        // Before the version counts as installed: cut short after this, the
        // task is gone on with and writes it again.
        settle_config_ini(&game_dir, &tag, source, &self.biz, self.from.is_some())?;
        adopt_pending(&game_dir, &fields)?;
        state.tag = tag.clone();
        state.server = Some(self.game_id);
        state.fields = fields;
        state.in_progress = None;
        state.needs_verify = false;
        state.journal_complete = false;
        state.removing = false;
        // A pre-download of the version after this one is still good.
        let preloaded = state.preload_tag.take().filter(|next| still_of_use(next, &tag, Some(next), self.offered.as_deref()));
        state.preload_tag = preloaded.clone();
        state.save(&game_dir)?;
        // Clean up resume data and pre-downloaded chunks.
        folder.forget_download();
        clear_staging(&game_dir, &tag, preloaded.as_deref(), self.offered.as_deref());
        Ok(())
    }
}

/// Whether what was fetched ahead for the version `fetched` can still be
/// installed from, once `installed` is the version in the folder. Not what
/// was for that one or for one before it: no server offers those again. Of
/// a later one it can, whether all of it is there (`preloaded`) or a part,
/// for that is what a pre-download that was stopped goes on from; unless
/// the servers are known to offer another by now (`offered`), which has
/// taken its place. That they offer none may only mean that they were not
/// asked, or that the version is about to come out: it takes the next
/// version to be installed to tell, and what is left goes then.
fn still_of_use(fetched: &str, installed: &str, preloaded: Option<&str>, offered: Option<&str>) -> bool {
    let over = fetched == installed || crate::version::compare(fetched, installed) == std::cmp::Ordering::Less;
    !over && (preloaded == Some(fetched) || offered.is_none_or(|offered| offered == fetched))
}

/// Delete what was fetched ahead and is of no use any more: see
/// `still_of_use`.
pub(super) fn clear_staging(game_dir: &Path, installed: &str, preloaded: Option<&str>, offered: Option<&str>) {
    let staging = GameFolder(game_dir).stagings();
    for e in std::fs::read_dir(&staging).into_iter().flatten().flatten() {
        let keep = e.file_name().to_str().is_some_and(|name| still_of_use(name, installed, preloaded, offered));
        if !keep {
            let _ = std::fs::remove_dir_all(e.path());
        }
    }
    // Goes only when nothing is left in it.
    let _ = std::fs::remove_dir(&staging);
}

/// Delete the files the version just installed no longer has, or a voice
/// pack that was unticked. Their names are in the manifests that are about
/// to be replaced, so this is the one time they are known: a file another
/// program holds for a moment is waited for, and one that stays is put in
/// the log. Returns how many stayed.
pub(super) fn remove_obsolete(files: &[PathBuf]) -> usize {
    // Waited for a few times only: files that will not be deleted at all
    // (a folder made read-only) would be waited for one by one otherwise.
    const PATIENT_FOR: usize = 3;
    const MOST_NOTED: usize = 10;
    let mut left = 0;
    for f in files {
        let gone = match left < PATIENT_FOR {
            true => crate::fsx::patiently("deleting", f, || std::fs::remove_file(f)),
            false => std::fs::remove_file(f),
        };
        match gone {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => {
                left += 1;
                if left <= MOST_NOTED {
                    crate::note!("{} is no longer part of the game and could not be deleted: {}", f.display(), e);
                }
            }
        }
    }
    if left > MOST_NOTED {
        crate::note!("and {} more files that are no longer part of the game", left - MOST_NOTED);
    }
    left
}

/// `write_config_ini`, and what it means to a task that it could not be
/// done. A Bilibili edition, or a game that was another server's until now
/// (`converted`), would sign in with the wrong accounts by what the file
/// says or lacks: that is not a game that is installed, and the task fails,
/// to be tried again. To any other the file is a courtesy.
pub(super) fn settle_config_ini(game_dir: &Path, tag: &str, source: Source, biz: &str, converted: bool) -> Result<()> {
    let matters = source.bilibili() || converted;
    match write_config_ini(game_dir, tag, source, biz, converted) {
        Err(e) if matters => Err(e.context("the game cannot be told which server it is of")),
        Err(e) => {
            crate::note!("config.ini does not say that the game is at {} now: {:#}", tag, e);
            Ok(())
        }
        Ok(()) => Ok(()),
    }
}

/// Keep `config.ini` in the format the official launcher writes, so the game
/// and other launchers can read the installed version. A file that is there
/// and would not be read is an error: taken for none, what it says of the
/// channel, and whatever others have put in it, would be written over.
/// Blocking, and patient where another program holds the file for a moment.
fn write_config_ini(game_dir: &Path, tag: &str, source: Source, biz: &str, converted: bool) -> Result<()> {
    let path = GameFolder(game_dir).config();
    let there = match crate::fsx::patiently("reading", &path, || std::fs::read(&path)) {
        Ok(data) => Some(data),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
        Err(e) => return Err(anyhow::Error::new(e).context(format!("cannot read {}", path.display()))),
    };
    // Each byte is taken for a character and put back as that byte: what is
    // looked for and put in is plain ASCII, and the rest is to stay as it
    // is in whatever encoding it was written, a Chinese one as like as not.
    let existing: Option<String> = match &there {
        // Nothing in it, as a power cut leaves a file that was not written
        // whole: what is missing is all of it, the section's name too.
        Some(data) if data.iter().all(u8::is_ascii_whitespace) => None,
        // No text of that kind: two bytes to a character, or the zeros a
        // power cut leaves. Kept beside the records, for whoever misses it.
        Some(data) if data.contains(&0) => {
            let aside = GameFolder(game_dir).config_aside();
            crate::note!("{} is not a text the launcher can read: it is written anew, and what was there is kept as {}", path.display(), aside.display());
            util::write_atomic_patiently(&aside, data).with_context(|| format!("cannot write {}", aside.display()))?;
            None
        }
        Some(data) => Some(data.iter().map(|b| *b as char).collect()),
        None => None,
    };
    let says = config_ini_as(existing.as_deref(), tag, source, biz, converted);
    let text: Vec<u8> = says.chars().map(|c| c as u8).collect();
    // One that says it all already is left alone: it may be read-only.
    if there.as_deref() == Some(text.as_slice()) {
        return Ok(());
    }
    let written = util::write_atomic_patiently(&path, &text).with_context(|| format!("cannot write {}", path.display())).inspect_err(|_| {
        // What was to take its place: nothing would come back for it, and
        // an uninstall does not know it.
        let _ = std::fs::remove_file(game_dir.join("config.ini.tmp"));
    });
    match (written, existing) {
        // It names the right server, and only the version is out of date in
        // it: it may have been made read-only to keep it so. The game signs
        // in where it should, and an update of it is not to fail over that.
        (Err(e), Some(had)) if but_version(&had).eq(but_version(&says)) => {
            crate::note!("config.ini does not say that the game is at {} now, but which server it is of: {:#}", tag, e);
            Ok(())
        }
        (written, _) => written,
    }
}

/// What a `config.ini` says line by line, the version of the game apart.
fn but_version(text: &str) -> impl Iterator<Item = (&str, &str)> {
    text.lines().map(|line| line.split_once('=').unwrap_or((line, ""))).map(|(key, value)| (key.trim(), value.trim())).filter(|(key, _)| *key != "game_version")
}

/// What `config.ini` is to say, given what it says now. The lines that name
/// the channel are how the game knows whose accounts to sign in with.
#[cfg(test)]
pub(super) fn config_ini(existing: Option<&str>, tag: &str, source: Source, biz: &str) -> String {
    config_ini_as(existing, tag, source, biz, false)
}

/// `config_ini`, where `converted` says that the game was another server's
/// until now (see `convert`): what the file says of the channel and of the
/// game is then that server's, and is put right like the version.
pub(super) fn config_ini_as(existing: Option<&str>, tag: &str, source: Source, biz: &str, converted: bool) -> String {
    // channel, publisher, sub-channel.
    let (channel, cps, sub) = match source {
        s if s.bilibili() => ("14", "bilibili", "0"),
        Source::Global => ("1", "hoyoverse", "0"),
        _ => ("1", "mihoyo", "1"),
    };
    let Some(existing) = existing else {
        return format!(
            "[General]\r\nchannel={}\r\ncps={}\r\ngame_version={}\r\nsub_channel={}\r\ngame_biz={}\r\n",
            channel, cps, tag, sub, biz
        );
    };
    // A file that is there keeps what it says, the version apart. Not so
    // for a Bilibili edition: a folder of the official one taken over for
    // it would go on signing in with miHoYo's accounts.
    let mut set = vec![("game_version", tag)];
    if source.bilibili() || converted {
        set.extend([("channel", channel), ("cps", cps), ("sub_channel", sub)]);
    }
    if converted {
        set.push(("game_biz", biz));
    }
    let mut lines: Vec<String> = existing
        .lines()
        .map(|line| {
            let name = line.split('=').next().unwrap_or("").trim();
            match set.iter().position(|(key, _)| *key == name) {
                Some(at) if line.contains('=') => {
                    let (key, value) = set.remove(at);
                    format!("{}={}", key, value)
                }
                _ => line.to_string(),
            }
        })
        .collect();
    lines.extend(set.iter().map(|(key, value)| format!("{}={}", key, value)));
    lines.join("\r\n") + "\r\n"
}
