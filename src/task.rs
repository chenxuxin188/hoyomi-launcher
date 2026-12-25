//! Install / update / repair / pre-download tasks built on the Sophon engine.

use crate::api::{Api, Branch, Source, SophonBuild, SophonManifestInfo};
use crate::failure::{self, Cause};
use crate::sophon::engine::{self, Control, EngineConfig, Outcome, Progress, Tuning};
use crate::sophon::plan::{self, PlanInput, ScanMode, ScanProgress};
use crate::sophon::{decode_manifest, ChunkSource, LoadedManifest};
use crate::util;
use anyhow::{anyhow, bail, Context, Result};
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use std::sync::Arc;

const VERIFIED: &str = "verified";
/// How long the notes of a "Verify & repair" are gone by, from when one
/// last began them or went on with them (see `plan::Verified::open`): long
/// enough for one that is paused, fails on the network and is tried again,
/// or is carried over an update of the launcher; short enough that one
/// asked for again another day, because the game still misbehaves, reads
/// every file.
const REPAIR_NOTES_SECS: i64 = 6 * 3600;
pub const META_DIR: &str = ".hoyomi";
const LANGS: [&str; 4] = ["zh-cn", "en-us", "ja-jp", "ko-kr"];

/// Written by name (`install`) where a task is put on record: see `handover`.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum TaskKind {
    Install,
    Update,
    Repair,
    Preload,
    /// Move the installation to another folder (see `run_move`).
    Move,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[repr(u8)]
pub enum Phase {
    Preparing = 0,
    Scanning = 1,
    Downloading = 2,
    Finalizing = 3,
    Done = 4,
    Failed = 5,
    Cancelled = 6,
    /// Copying what another server of the game has installed (see `reuse`).
    Reusing = 7,
}

impl Phase {
    fn from_u8(v: u8) -> Phase {
        match v {
            0 => Phase::Preparing,
            1 => Phase::Scanning,
            2 => Phase::Downloading,
            3 => Phase::Finalizing,
            4 => Phase::Done,
            5 => Phase::Failed,
            7 => Phase::Reusing,
            _ => Phase::Cancelled,
        }
    }
    pub fn is_final(self) -> bool {
        matches!(self, Phase::Done | Phase::Failed | Phase::Cancelled)
    }
}

/// Whether the game is not to be started while a task of `kind` is in
/// `phase`. A pre-download only puts the next version's data beside the
/// game and leaves its files alone; every other task writes, moves or reads
/// the very files the game would have open. One that has ended, however
/// it ended, is in nobody's way.
pub fn in_the_way_of_play(kind: TaskKind, phase: Phase) -> bool {
    kind != TaskKind::Preload && !phase.is_final()
}

pub struct GameTask {
    pub kind: TaskKind,
    pub game_id: String,
    /// The version of the game it works towards, as the server tags it.
    /// Empty for a move, which works towards none.
    pub version: String,
    phase: AtomicU8,
    pub progress: Arc<Progress>,
    pub scan: Arc<ScanProgress>,
    pub control: Arc<Control>,
    /// What to do once its pause is lifted: see `rests_until`.
    on_resume: Mutex<Option<Box<dyn FnOnce() + Send>>>,
    pub scan_cancel: Arc<AtomicBool>,
    /// Why it failed: the error as it reads, and its cause where that is
    /// one the interface has a sentence for (see `failure`).
    pub error: Mutex<Option<String>>,
    pub cause: Mutex<Option<Cause>>,
    /// Whether the user has been told how it ended: see `Shared::acknowledge_tasks`.
    pub told: AtomicBool,
    /// A move that went through with files of the original it could not
    /// delete: the folder they are still in.
    pub left_behind: Mutex<Option<PathBuf>>,
    /// Whether the voice packs the settings name are the ones it works
    /// towards: they were chosen for it, or it has put the settings right
    /// as it began (see `langs_in_force`). What a task that is tried again
    /// after this one goes by: see `Shared::retry_task`.
    langs_settled: AtomicBool,
    /// It makes the game of one server into that of another where it
    /// stands, whatever else it does (see `convert`): known once it has
    /// read the record in the folder.
    pub converting: AtomicBool,
}

impl GameTask {
    pub fn new(kind: TaskKind, game_id: String, version: String) -> Arc<Self> {
        Arc::new(Self {
            kind,
            game_id,
            version,
            phase: AtomicU8::new(Phase::Preparing as u8),
            progress: Arc::new(Progress::default()),
            scan: Arc::new(ScanProgress::default()),
            control: Arc::new(Control::default()),
            on_resume: Mutex::new(None),
            scan_cancel: Arc::new(AtomicBool::new(false)),
            error: Mutex::new(None),
            cause: Mutex::new(None),
            told: AtomicBool::new(false),
            left_behind: Mutex::new(None),
            langs_settled: AtomicBool::new(false),
            converting: AtomicBool::new(false),
        })
    }
    /// See the field of the same name.
    pub fn langs_settled(&self) -> bool {
        self.langs_settled.load(Ordering::Relaxed)
    }
    pub fn phase(&self) -> Phase {
        Phase::from_u8(self.phase.load(Ordering::Relaxed))
    }
    fn set_phase(&self, p: Phase) {
        self.phase.store(p as u8, Ordering::Relaxed);
    }
    /// The task has ended with `error`.
    fn fail(&self, error: &anyhow::Error) {
        *self.error.lock() = Some(format!("{:#}", error));
        *self.cause.lock() = failure::classify(error);
        self.set_phase(Phase::Failed);
    }
    /// How far the phase it is in has got, from 0 to 1, where that is
    /// known: what a small mark for the task can show.
    pub fn fraction(&self) -> Option<f32> {
        match self.phase() {
            Phase::Downloading => Some(self.progress.fraction().clamp(0.0, 1.0)),
            // Finishing has progress to show for one thing only: the
            // download of a Bilibili edition's sign-in component.
            Phase::Scanning | Phase::Reusing | Phase::Finalizing => {
                let total = self.scan.total.load(Ordering::Relaxed);
                let done = self.scan.done.load(Ordering::Relaxed);
                (total > 0).then(|| (done as f64 / total as f64).clamp(0.0, 1.0) as f32)
            }
            _ => None,
        }
    }
    /// A task that does nothing and looks as `spec` says: `kind:state`,
    /// with `:percent` after a state that has progress, or `:cause` after
    /// `failed`. For HOYOMI_DEBUG_ACTION=tasks=..., to look at the
    /// interface in states that otherwise take a download to reach. See
    /// `stop_when_cancelled` for the one thing such a task can do.
    /// States of a download besides `downloading`, `paused` and `stalled`:
    /// `allocating` (its files are being made), `applying` (what it writes
    /// was downloaded ahead) and `settling` (over, and on its way to the
    /// disk). `finalizing` with a percentage is the download of a Bilibili
    /// edition's sign-in component.
    /// `version`: which version a task of its kind is to work towards.
    pub fn pretend(spec: &str, game_id: String, version: impl FnOnce(TaskKind) -> String) -> Option<Arc<Self>> {
        let mut parts = spec.split(':');
        let kind = match parts.next()? {
            "install" => TaskKind::Install,
            "update" => TaskKind::Update,
            "repair" => TaskKind::Repair,
            "preload" => TaskKind::Preload,
            "move" => TaskKind::Move,
            _ => return None,
        };
        let state = parts.next()?;
        let arg = parts.next().unwrap_or("");
        let task = Self::new(kind, game_id, version(kind));
        let percent: f64 = arg.parse().unwrap_or(37.0);
        const WHOLE: u64 = 61_800_000_000;
        let part = (WHOLE as f64 * percent / 100.0) as u64;
        match state {
            "preparing" => {}
            "scanning" | "reusing" => {
                task.scan.total.store(WHOLE, Ordering::Relaxed);
                task.scan.done.store(part, Ordering::Relaxed);
                task.set_phase(if state == "reusing" { Phase::Reusing } else { Phase::Scanning });
            }
            "downloading" | "paused" | "stalled" | "applying" | "settling" | "allocating" => {
                let p = &task.progress;
                // An install shows the whole of it, a part of which was
                // there before this run: here, half of what is done.
                let base = if kind == TaskKind::Install { part / 2 } else { 0 };
                p.base_bytes.store(base, Ordering::Relaxed);
                p.total_bytes.store(WHOLE - base, Ordering::Relaxed);
                p.done_bytes.store(part - base, Ordering::Relaxed);
                p.active.store(48, Ordering::Relaxed);
                p.limit.store(64, Ordering::Relaxed);
                p.edges.store(6, Ordering::Relaxed);
                p.retries.store(3, Ordering::Relaxed);
                if state == "downloading" {
                    p.speed.store(38_400_000, Ordering::Relaxed);
                    p.disk_speed.store(71_300_000, Ordering::Relaxed);
                    p.pace.store(69_800_000, Ordering::Relaxed);
                    *p.history.lock() = (0..120).map(|i| 3.4e7 + 6.0e6 * ((i * 7 % 13) as f32 / 13.0)).collect();
                }
                if state == "paused" {
                    // What was on its way when it was paused has landed.
                    p.active.store(0, Ordering::Relaxed);
                }
                if state == "stalled" {
                    *p.trouble.lock() = Some("error sending request: connection timed out".into());
                }
                if state == "applying" {
                    // A pre-downloaded update being installed: nothing
                    // comes from the network, and a good deal is written.
                    p.applying.store(true, Ordering::Relaxed);
                    p.active.store(0, Ordering::Relaxed);
                    p.disk_speed.store(412_000_000, Ordering::Relaxed);
                    p.pace.store(398_000_000, Ordering::Relaxed);
                    *p.history.lock() = vec![0.0; 120].into();
                }
                if state == "allocating" {
                    // The files are being made, `percent` of them so far.
                    const FILES: u64 = 38_214;
                    p.files_total.store(FILES, Ordering::Relaxed);
                    p.files_made.store((FILES as f64 * percent / 100.0) as u64, Ordering::Relaxed);
                    p.done_bytes.store(0, Ordering::Relaxed);
                    p.active.store(0, Ordering::Relaxed);
                }
                if state == "settling" {
                    p.done_bytes.store(WHOLE - base, Ordering::Relaxed);
                    p.active.store(0, Ordering::Relaxed);
                    p.settling.store(true, Ordering::Relaxed);
                }
                task.set_paused(state == "paused");
                task.set_phase(Phase::Downloading);
            }
            "finalizing" => {
                // With a percentage: of a Bilibili edition's sign-in
                // component, which is downloaded while finishing.
                if !arg.is_empty() {
                    const COMPONENT: u64 = 89_128_960;
                    task.scan.total.store(COMPONENT, Ordering::Relaxed);
                    task.scan.done.store((COMPONENT as f64 * percent / 100.0) as u64, Ordering::Relaxed);
                }
                task.set_phase(Phase::Finalizing);
            }
            // A download that ends by itself, after `arg` seconds: see
            // `end_after`. Until then it looks like one at work.
            "ends" | "fails" => {
                task.progress.total_bytes.store(WHOLE, Ordering::Relaxed);
                task.progress.done_bytes.store(WHOLE / 2, Ordering::Relaxed);
                task.progress.speed.store(38_400_000, Ordering::Relaxed);
                task.set_phase(Phase::Downloading);
            }
            "done" => task.set_phase(Phase::Done),
            "failed" => {
                let file = "D:\\Games\\Honkai Star Rail\\China\\StarRail_Data\\StreamingAssets\\Asb\\Windows\\0a1b2c3d.block";
                let of_windows = |code: i32| anyhow::Error::new(std::io::Error::from_raw_os_error(code)).context(format!("cannot write {}", file));
                let error = match arg {
                    "space" => failure::no_space(66_300_000_000, 12_900_000_000),
                    "full" => of_windows(112),
                    "inuse" => of_windows(32),
                    "denied" => of_windows(5),
                    "declined" => crate::access::declined(Path::new("C:\\Program Files\\hoyoMI Launcher\\Games")),
                    "offline" => crate::api::offline().context("failed to query the Sophon build"),
                    "busy" => busy(),
                    "taken" => moved_into(kind, Path::new("D:\\Games\\Star Rail")),
                    _ => anyhow!("chunk 5f3a9c1e77aa4d21_1837465 failed after 8 attempts: HTTP 500 Internal Server Error"),
                };
                task.fail(&error);
            }
            _ => return None,
        }
        Some(task)
    }
    /// Has a task made by `pretend` end as one that was stopped once it is
    /// cancelled, as a task at work does: by its Cancel button, or by the
    /// launcher as it shuts down.
    pub async fn stop_when_cancelled(self: Arc<Self>) {
        self.control.cancel.cancelled().await;
        if !self.phase().is_final() {
            self.set_phase(Phase::Cancelled);
        }
    }
    /// Has a task made by `pretend` as `kind:ends:<seconds>` or
    /// `kind:fails:<seconds>` end that way by itself, unless it is stopped
    /// before: what the launcher says of a task that ends while nobody is
    /// at its window takes a task that ends to look at. Does nothing for
    /// any other `spec`.
    pub async fn end_as_pretended(self: Arc<Self>, spec: String) {
        let mut parts = spec.split(':').skip(1);
        let done = match parts.next() {
            Some("ends") => true,
            Some("fails") => false,
            _ => return,
        };
        let secs: f32 = parts.next().and_then(|s| s.parse().ok()).unwrap_or(5.0);
        tokio::time::sleep(std::time::Duration::from_secs_f32(secs)).await;
        if self.phase().is_final() {
            return;
        }
        match done {
            true => self.set_phase(Phase::Done),
            false => self.fail(&anyhow!("chunk 5f3a9c1e77aa4d21_1837465 failed after 8 attempts: HTTP 500 Internal Server Error")),
        }
    }
    pub fn cancel(&self) {
        self.scan_cancel.store(true, Ordering::Relaxed);
        self.control.cancel.cancel();
    }
    /// What the Pause and Resume buttons do. Resume sets going a download
    /// that is held back while a game is played as well, for as long as
    /// that lasts (see `Control::set_paused`).
    pub fn set_paused(&self, paused: bool) {
        self.control.set_paused(paused);
        if !paused {
            self.wake_the_window();
        }
    }
    /// Tell whoever waits for it that the task no longer rests: see
    /// `rests_until`.
    fn wake_the_window(&self) {
        // Not called with the lock held: it is anybody's code.
        let wake = self.on_resume.lock().take();
        if let Some(wake) = wake {
            wake();
        }
    }
    /// Whether it rests: paused by the user, or held back while a game is
    /// played (see `set_held`).
    pub fn is_paused(&self) -> bool {
        self.control.is_paused()
    }
    /// Whether the user has paused it: what the Pause button undoes, and
    /// what a launcher started in this one's place leaves as it finds it.
    pub fn paused_by_user(&self) -> bool {
        self.control.paused_by_user()
    }
    /// Hold its download back for as long as a game is played, or let go
    /// of it: see `Shared::apply_tuning`. A move is no download, and is
    /// never held: it would be taken for one that rests while it copies.
    pub fn set_held(&self, held: bool) {
        if self.kind != TaskKind::Move {
            let was = self.control.is_held();
            self.control.set_held(held);
            // Let go of once the game has ended: a window that was told
            // nothing moves here (see `rests_until`) is to look again.
            // Only where it was held: this is called far more often than
            // it changes anything.
            if was && !held {
                self.wake_the_window();
            }
        }
    }
    /// Whether it is held back because a game is played, whether or not
    /// the user has paused it as well.
    pub fn is_held(&self) -> bool {
        self.control.is_held()
    }
    /// Whether the task is a paused download or copy of which nothing on
    /// show moves any more: what was on its way when it was paused has
    /// landed, and the speeds, the time left and the graph of the speed
    /// have run down to nothing. From then until the pause is lifted its
    /// card and its mark are the same picture, however often they are
    /// drawn. A task that is being stopped is not at rest: it is about to
    /// be gone.
    pub fn at_rest(&self) -> bool {
        let p = &self.progress;
        let none = |n: &std::sync::atomic::AtomicU64| n.load(Ordering::Relaxed) == 0;
        self.phase() == Phase::Downloading
            && self.is_paused()
            && !self.control.cancel.is_cancelled()
            && !p.making_files()
            && !p.settling.load(Ordering::Relaxed)
            && p.active.load(Ordering::Relaxed) == 0
            && none(&p.speed)
            && none(&p.disk_speed)
            && none(&p.pace)
            && p.history.lock().iter().all(|v| *v == 0.0)
    }
    /// `at_rest`, for the window, which is then not laid out again for
    /// this task until something asks: `wake` is called when the pause is
    /// lifted, by whoever lifts it, in place of what was to be called
    /// before. (The pause's own button is in the window; whatever else
    /// comes to lift one need not know that the window is waiting.)
    pub fn rests_until(&self, wake: impl FnOnce() + Send + 'static) -> bool {
        if !self.at_rest() {
            return false;
        }
        *self.on_resume.lock() = Some(Box::new(wake));
        // Looked at again: a pause lifted between the look and the asking
        // found nobody to tell.
        self.at_rest()
    }
    /// See `in_the_way_of_play`.
    pub fn in_the_way_of_play(&self) -> bool {
        in_the_way_of_play(self.kind, self.phase())
    }
}

/// What the launcher knows about an installation; stored in `<game>/.hoyomi/state.json`.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct InstallState {
    /// Fully installed version, empty if the first install never finished.
    pub tag: String,
    /// Manifest categories (`game`, `zh-cn`, ...) that are installed.
    pub fields: Vec<String>,
    /// Version an install/update is currently in progress for.
    pub in_progress: Option<String>,
    /// Version whose pre-download is complete.
    pub preload_tag: Option<String>,
    /// A verify/repair run was interrupted: file contents cannot be trusted
    /// from records alone, so the next run must hash them again.
    pub needs_verify: bool,
    /// The resume journal of the version in progress lists every chunk that
    /// is in place, the ones that were there before the download began
    /// included. Nothing else is taken for granted when it is resumed: not
    /// the installed version's manifest, whose files the download is busy
    /// replacing, and not a file's length, which is given at the start.
    pub journal_complete: bool,
    /// When the download in progress was last started (Unix time). If the
    /// computer has gone down without warning since, the journal may name
    /// chunks that never reached the disk.
    pub session_started: i64,
    /// The size of the version in progress, and how much of it was in place
    /// when its download last stopped (0: not known). Shown for an install
    /// that is unfinished; nothing is decided by them.
    pub total_bytes: u64,
    pub done_bytes: u64,
    /// An uninstall has begun to delete the files and has not finished:
    /// stopped by a file that was in use, or with the launcher. The folder
    /// holds no game any more (`tag` is empty from then on), nor an install
    /// that never finished: what is left in it is to be removed, by the
    /// lists `fields` still names.
    pub removing: bool,
    /// The server whose game the installed version is, by the id the game
    /// has there: put down whenever a version has been installed. `None`
    /// in a record of before it was, where the game is that of the server
    /// the folder is on record for. A folder that is on record for one
    /// server and holds another's game is being converted: see `convert`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub server: Option<String>,
}

impl InstallState {
    pub fn load(game_dir: &Path) -> Option<Self> {
        Self::read(game_dir).ok().flatten()
    }

    /// What is on record in `game_dir`, for whoever has to tell a folder
    /// with no record from one that would not be read: `None` where there
    /// is no record, or none that reads as one; an error where the folder
    /// (or the drive it is on) did not answer. A record that another
    /// program holds for a moment is waited for, which can take a couple
    /// of seconds: not for the thread the interface is drawn on, which
    /// has `read_once`.
    pub fn read(game_dir: &Path) -> std::io::Result<Option<Self>> {
        let path = game_dir.join(META_DIR).join("state.json");
        Self::parse(crate::fsx::patiently("reading", &path, || std::fs::read(&path)))
    }

    /// `read` in a single try, for the thread the interface is drawn on:
    /// a record that another program holds, or that this user may not
    /// read, is an error at once. The folder is looked at again behind
    /// the interface soon enough (`Shared::recheck_install`).
    pub fn read_once(game_dir: &Path) -> std::io::Result<Option<Self>> {
        Self::parse(std::fs::read(game_dir.join(META_DIR).join("state.json")))
    }

    /// The record a task goes by: `read`, where a record that would not be
    /// read is the failure of the task, to be tried again. Taken for no
    /// record, it would make an installed game a folder nothing is known
    /// of: its voice packs would be those the settings name, which only
    /// Apply may bring about (see `langs_in_force`), and a later look that
    /// does read the record would have the packs outside them deleted.
    fn for_task(game_dir: &Path) -> Result<Option<Self>> {
        Self::read(game_dir).with_context(|| format!("cannot read the record in {}", game_dir.display()))
    }

    fn parse(read: std::io::Result<Vec<u8>>) -> std::io::Result<Option<Self>> {
        match read {
            Ok(data) => Ok(serde_json::from_slice(&data).ok()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e),
        }
    }

    /// Puts the record in `game_dir`, waiting out a moment in which another
    /// program holds it (see `util::write_atomic_patiently`): only a task
    /// writes it, from a thread that may wait.
    pub fn save(&self, game_dir: &Path) -> Result<()> {
        let dir = game_dir.join(META_DIR);
        std::fs::create_dir_all(&dir)?;
        util::write_atomic_patiently(&dir.join("state.json"), &serde_json::to_vec_pretty(self)?)?;
        Ok(())
    }

    /// Whether the game on record here is that of another server than the
    /// one that has the id `id`: the folder was handed to that one to be
    /// converted, and is not its game until that is done.
    pub fn of_another_server(&self, id: &str) -> bool {
        !self.tag.is_empty() && self.server.as_deref().is_some_and(|server| server != id)
    }

    /// `save` from an async task: done on a thread that may wait, so that
    /// none of the few async workers sleeps through it.
    async fn save_behind(&self, game_dir: &Path) -> Result<()> {
        let (state, dir) = (self.clone(), game_dir.to_path_buf());
        tokio::task::spawn_blocking(move || state.save(&dir)).await?
    }
}

/// How the files in a game folder are to be compared with a version's
/// manifests, given what is on record about the folder.
struct Trust {
    mode: ScanMode,
    /// In `Fast` mode: only the journal counts, not the installed manifests.
    journal_only: bool,
}

/// What a task of `kind` towards version `tag` may take for granted.
/// `fresh_foreign`: a game is there, and no record of ours. `journal`: the
/// resume journal for `tag` exists. `crashed`: the computer went down without
/// warning since the download was last started. `distrust`: the folder's
/// drive went from under a download, and the record could not be made to
/// say so (see `TaskParams::distrust`).
fn trust(kind: TaskKind, state: &InstallState, tag: &str, fresh_foreign: bool, journal: bool, crashed: bool, distrust: bool) -> Trust {
    let verify = Trust {
        mode: ScanMode::Verify,
        journal_only: false,
    };
    match kind {
        TaskKind::Preload => {
            return Trust {
                mode: ScanMode::Stage,
                journal_only: false,
            }
        }
        TaskKind::Repair => return verify,
        _ => {}
    }
    if fresh_foreign || state.needs_verify || distrust {
        return verify;
    }
    match state.in_progress.as_deref() {
        // Nothing under way: the installed version is as its manifests say.
        None => Trust {
            mode: ScanMode::Fast,
            journal_only: false,
        },
        Some(t) if t == tag => {
            // A first install has no manifest to go by, so its journal was
            // all there was to trust before `journal_complete` came to be.
            let complete = state.journal_complete || state.tag.is_empty();
            if journal && complete && !crashed {
                Trust {
                    mode: ScanMode::Fast,
                    journal_only: true,
                }
            } else {
                verify
            }
        }
        // A download towards another version was left unfinished. Its files
        // are a mix that no record describes; most of it is still good for
        // this version, and reading them is how to find out which.
        Some(_) => verify,
    }
}

/// Whether a folder that was put in doubt (see `TaskParams::distrust`)
/// holds nothing by now that could be taken for granted wrongly: no record
/// (`recorded`), no journal of the version wanted, and not the game's
/// program. Emptied since, by a discard or by hand: whatever files are still
/// in it, a task goes by none of them without a record or a journal, and
/// an install there is a first one. Read all the same, it would copy from
/// another server before the folder had a record to answer for the files.
fn nothing_to_doubt(recorded: bool, journal: bool, has_exe: bool) -> bool {
    !recorded && !journal && !has_exe
}

/// The folder a download's manifests wait in until it is finished; they
/// name the files it has put there, which an uninstall has to know.
fn pending_dir(game_dir: &Path) -> PathBuf {
    game_dir.join(META_DIR).join("manifests-pending")
}

fn manifest_file(field: &str) -> String {
    let safe: String = field
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() || c == '-' || c == '_' { c } else { '_' })
        .collect();
    format!("{}.pb.zst", safe)
}

/// Every manifest stored in `dir` that can still be read.
fn manifests_in(dir: &Path) -> Vec<crate::sophon::proto::SophonManifestProto> {
    let Ok(entries) = std::fs::read_dir(dir) else { return Vec::new() };
    entries
        .flatten()
        .filter_map(|e| std::fs::read(e.path()).ok())
        .filter_map(|data| zstd::stream::decode_all(&data[..]).ok())
        .filter_map(|raw| decode_manifest(&raw).ok())
        .collect()
}

/// Puts the manifests of the version being installed (their category and
/// what was read from the server) beside the download: they name the files
/// an uninstall has to remove, and become the installed version's.
fn write_pending<'a>(game_dir: &Path, manifests: impl Iterator<Item = (&'a str, &'a [u8])>) -> Result<()> {
    let pending = pending_dir(game_dir);
    let _ = std::fs::remove_dir_all(&pending);
    std::fs::create_dir_all(&pending)?;
    for (field, raw) in manifests {
        let data = zstd::stream::encode_all(raw, 3)?;
        util::write_atomic_patiently(&pending.join(manifest_file(field)), &data)?;
    }
    Ok(())
}

/// The manifests that waited beside the download (see `write_pending`)
/// become the installed version's, those of the categories in `fields`.
/// Should the swap be cut short, the next task finds a manifest missing and
/// reads the files instead.
fn adopt_pending(game_dir: &Path, fields: &[String]) -> Result<()> {
    let pending = pending_dir(game_dir);
    let installed = game_dir.join(META_DIR).join("manifests");
    let _ = std::fs::remove_dir_all(&installed);
    if std::fs::rename(&pending, &installed).is_ok() {
        return Ok(());
    }
    // The folder cannot take the other's place (something has a file of the
    // old one open, and it is still there): its files are copied across.
    std::fs::create_dir_all(&installed)?;
    for field in fields {
        let from = pending.join(manifest_file(field));
        let packed = std::fs::read(&from).with_context(|| format!("cannot read {}", from.display()))?;
        util::write_atomic_patiently(&manifest_path(game_dir, field), &packed)?;
    }
    Ok(())
}

/// Do away with the notes of the files a scan found whole (see
/// `plan::Verified`): nothing in them is to be gone by any more.
fn forget_notes(game_dir: &Path) -> std::io::Result<()> {
    let notes = game_dir.join(META_DIR).join(VERIFIED);
    match crate::fsx::patiently("removing", &notes, || std::fs::remove_file(&notes)) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e),
        _ => Ok(()),
    }
}

/// Put on record in `game_dir` that its files have to be read before
/// anything there is taken for granted: a write to them was lost in a way
/// that puts the disk in doubt (see `failure::disk_in_doubt`), and with it
/// what the journal and the notes say arrived shortly before. An error
/// where the folder will not take that either, as when its drive is gone.
fn put_in_doubt(game_dir: &Path) -> Result<()> {
    let mut state = InstallState::read(game_dir)?.ok_or_else(|| anyhow!("no record in {}", game_dir.display()))?;
    forget_notes(game_dir)?;
    // Where nothing is under way, nothing is gone by but the files of the
    // installed version, which this run has not put on record as changed.
    if state.in_progress.is_some() {
        state.needs_verify = true;
        state.journal_complete = false;
        state.save(game_dir)?;
    }
    Ok(())
}

/// Replace the journal at `path` with one that lists exactly `keys`.
fn write_journal(path: &Path, keys: &[u64]) -> Result<()> {
    let mut data = Vec::with_capacity(keys.len() * 8);
    for k in keys {
        data.extend_from_slice(&k.to_le_bytes());
    }
    util::write_atomic_patiently(path, &data).with_context(|| format!("cannot write {}", path.display()))
}

fn manifest_path(game_dir: &Path, field: &str) -> PathBuf {
    game_dir.join(META_DIR).join("manifests").join(manifest_file(field))
}

pub(crate) fn load_saved_manifest(game_dir: &Path, field: &str) -> Option<crate::sophon::proto::SophonManifestProto> {
    let data = std::fs::read(manifest_path(game_dir, field)).ok()?;
    let raw = zstd::stream::decode_all(&data[..]).ok()?;
    decode_manifest(&raw).ok()
}

/// The error for a list of the game's files that is gone or damaged: an
/// uninstall deletes by these lists, and says so before it deletes anything.
fn no_list(path: &Path, why: impl std::fmt::Display) -> anyhow::Error {
    failure::marked(
        Cause::NoList,
        format!("the list of the game's files at {} cannot be read ({}); nothing was deleted", path.display(), why),
    )
}

/// The manifest stored at `path`, for an uninstall, which deletes by it:
/// one that another program holds for a moment is waited for rather than
/// taken for none, and one that is damaged is an error, not a list of
/// nothing. `None`: there is no such file.
fn read_list(path: &Path) -> Result<Option<crate::sophon::proto::SophonManifestProto>> {
    let data = match crate::fsx::patiently("reading", path, || std::fs::read(path)) {
        Ok(data) => data,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        // Still held, or not to be read: told by what Windows says (see `failure`).
        Err(e) => return Err(anyhow::Error::new(e).context(format!("cannot read {}", path.display()))),
    };
    let raw = zstd::stream::decode_all(&data[..]).map_err(|e| no_list(path, e))?;
    Ok(Some(decode_manifest(&raw).map_err(|e| no_list(path, e))?))
}

/// Every manifest stored in `dir`, for an uninstall: see `read_list`. A
/// folder that is not there holds none.
fn lists_in(dir: &Path) -> Result<Vec<crate::sophon::proto::SophonManifestProto>> {
    let entries = match std::fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(anyhow::Error::new(e).context(format!("cannot read {}", dir.display()))),
    };
    let mut lists = Vec::new();
    for entry in entries {
        let path = entry.with_context(|| format!("cannot read {}", dir.display()))?.path();
        // Whatever else is there was left by a write that was cut short.
        if path.to_string_lossy().ends_with(".pb.zst") {
            lists.extend(read_list(&path)?);
        }
    }
    Ok(lists)
}

/// A complete install of `tag` with the files `manifest` lists, as far as
/// its records go: the files themselves are for the test to write.
#[cfg(test)]
pub fn write_install_for_test(game_dir: &Path, tag: &str, manifest: &crate::sophon::proto::SophonManifestProto) {
    let raw = prost::Message::encode_to_vec(manifest);
    let path = manifest_path(game_dir, "game");
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, zstd::stream::encode_all(&raw[..], 3).unwrap()).unwrap();
    let state = InstallState { tag: tag.into(), fields: vec!["game".into()], ..Default::default() };
    state.save(game_dir).unwrap();
}

fn is_lang_field(field: &str) -> bool {
    LANGS.iter().any(|l| field == *l || field.starts_with(&format!("{}-", l)))
}

/// The voice-over languages among the categories `fields` of an install.
pub fn installed_langs(fields: &[String]) -> Vec<String> {
    let has = |l: &str| fields.iter().any(|f| f == l || f.starts_with(&format!("{}-", l)));
    LANGS.iter().filter(|l| has(l)).map(|l| l.to_string()).collect()
}

/// The voice packs a task goes by where the user has not just chosen them
/// for it: `stored` is the selection in the settings, `state` what is on
/// record in the game's folder. A game that is installed in full, with
/// nothing under way, keeps the packs it has: an update or a repair is not
/// what removes several gigabytes of voices, or fetches as many, because a
/// box was ticked on the game's page once. Only Apply there does that, and
/// the task it starts is given the selection as chosen. Where an install or
/// an update was begun and not finished, `stored` is what it was working
/// towards, and going on with anything else would throw away what it has
/// fetched; the same holds for a folder with no record at all.
pub fn langs_in_force(stored: &[String], state: Option<&InstallState>) -> Vec<String> {
    match state {
        Some(state) if !state.tag.is_empty() && state.in_progress.is_none() => installed_langs(&state.fields),
        _ => stored.to_vec(),
    }
}

/// Whether two selections of voice packs are the same packs.
pub fn same_langs(a: &[String], b: &[String]) -> bool {
    a.iter().all(|l| b.contains(l)) && b.iter().all(|l| a.contains(l))
}

/// Voice-over languages a branch offers.
pub fn audio_languages(branch: &Branch) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for c in &branch.categories {
        for l in LANGS {
            if (c.matching_field == l || c.matching_field.starts_with(&format!("{}-", l)))
                && !out.iter().any(|x| x == l)
            {
                out.push(l.to_string());
            }
        }
    }
    out
}

/// Pick the manifests to install: the base game, every "full" resource
/// category and the selected voice-over languages.
pub fn select_manifests(
    build: &SophonBuild,
    branch: &Branch,
    langs: &[String],
) -> Vec<SophonManifestInfo> {
    build
        .manifests
        .iter()
        .filter(|m| {
            let field = m.matching_field.as_str();
            if field == "game" {
                return true;
            }
            let cat = branch
                .categories
                .iter()
                .find(|c| c.category_id == m.category_id)
                .or_else(|| branch.categories.iter().find(|c| c.matching_field == field));
            let is_audio =
                cat.is_some_and(|c| c.kind == "CATEGORY_TYPE_AUDIO") || is_lang_field(field);
            if is_audio {
                langs
                    .iter()
                    .any(|l| field == l || field.starts_with(&format!("{}-", l)))
            } else {
                cat.is_none_or(|c| {
                    c.scenarios.is_empty()
                        || c.scenarios.iter().any(|s| s == "CATEGORY_SCENARIO_FULL")
                })
            }
        })
        .cloned()
        .collect()
}

pub async fn load_manifests(api: &Api, infos: &[SophonManifestInfo]) -> Result<Vec<LoadedManifest>> {
    let mut set = tokio::task::JoinSet::new();
    for (i, info) in infos.iter().cloned().enumerate() {
        let api = api.clone();
        set.spawn(async move {
            let raw = api.manifest_bytes(&info).await?;
            let (proto, raw) = tokio::task::spawn_blocking(move || -> Result<_> {
                Ok((decode_manifest(&raw)?, raw))
            })
            .await??;
            Ok::<_, anyhow::Error>((
                i,
                LoadedManifest {
                    field: info.matching_field.clone(),
                    source: ChunkSource {
                        prefix: info.chunk_download.url_prefix.clone(),
                        suffix: info.chunk_download.url_suffix.clone(),
                        compressed: info.chunk_download.compression == 1,
                    },
                    proto,
                    raw,
                },
            ))
        });
    }
    let mut out: Vec<Option<LoadedManifest>> = infos.iter().map(|_| None).collect();
    while let Some(r) = set.join_next().await {
        let (i, m) = r??;
        out[i] = Some(m);
    }
    Ok(out.into_iter().flatten().collect())
}

/// What is told the voice packs a task goes by: see `TaskParams::langs_settled`.
pub type LangsSettled = Box<dyn Fn(&[String]) + Send + Sync>;

pub struct TaskParams {
    pub api: Api,
    /// The launcher of miHoYo's the game is from, and its id there.
    pub source: Source,
    pub game_id: String,
    pub biz: String,
    /// The branch to bring the installation to (`main`, or `pre_download` for Preload).
    pub branch: Branch,
    pub game_dir: PathBuf,
    /// Folder to open up if `game_dir` needs administrator rights to write to:
    /// the install root when the game sits under it, so one prompt covers every game.
    pub grant_dir: PathBuf,
    pub exe_name: String,
    pub audio_langs: Vec<String>,
    /// Whether `audio_langs` were chosen for this very task (an install, a
    /// change of voice packs, either of them tried again). Where not, they
    /// are what the settings hold, and a game installed in full keeps the
    /// packs it has whatever those say: see `langs_in_force`.
    pub langs_chosen: bool,
    /// Told the packs the task goes by where those are not `audio_langs`,
    /// before it does anything with them: the settings are put right.
    pub langs_settled: Option<LangsSettled>,
    pub tuning: Arc<Tuning>,
    pub mem_budget: usize,
    /// The folders of other servers of the game that are installed: what
    /// they share with this one is copied from them (see `reuse`).
    pub donors: Vec<PathBuf>,
    /// The other servers of the game, and the version each is at: what is
    /// kept in the folder for one of them (see `convert`) is looked
    /// through when the game here goes on to a new version.
    pub others: Vec<OtherServer>,
    /// The records in the game's folder are not to be gone by until its
    /// files have been read: `doubt` was told so by an earlier task there.
    pub distrust: bool,
    /// Called with `true` when the files in the folder have to be read
    /// before its records are gone by again, and the folder would not take
    /// a note of that: its drive was unplugged, or the share it is on
    /// dropped, while files were being written, and Windows has thrown away
    /// what it had not yet put on the disk, though the journal may name it
    /// as written. Called with `false` once the folder itself says so, or
    /// has nothing left on record to doubt. Whoever is called keeps this
    /// somewhere that is not on the game's drive, and hands it to the next
    /// task there as `distrust`. It may be called from a thread that waits,
    /// and is before the task says it has ended.
    pub doubt: Arc<dyn Fn(bool) + Send + Sync>,
}

/// Puts on record in `game_dir` that the game installed there is that of
/// the server where it has the id `id`, before the folder is handed to
/// another server to be converted: from then on the folder itself says
/// whose game it holds, whatever it is on record for (see `convert`). Only
/// of a game that is installed in full with nothing under way, and not
/// while a task is at work there; nothing is changed where that is not so.
/// A record that names a server already keeps it. Blocking, and patient:
/// not for the thread the interface is drawn on.
pub fn name_server(game_dir: &Path, id: &str) -> Result<()> {
    let _lock = lock_dir(&game_dir.join(META_DIR))?;
    let mut state = InstallState::for_task(game_dir)?.ok_or_else(|| anyhow!("{} holds no record of the launcher's", game_dir.display()))?;
    if state.tag.is_empty() || state.in_progress.is_some() || state.removing {
        bail!("the game in {} is not installed in full", game_dir.display());
    }
    if state.server.is_none() {
        state.server = Some(id.to_string());
        state.save(game_dir).with_context(|| format!("cannot write the record in {}", game_dir.display()))?;
    }
    Ok(())
}

/// Another server of the game a task works on.
pub struct OtherServer {
    pub id: String,
    pub source: Source,
    pub branch: Branch,
}

/// Call `TaskParams::doubt` from an async task: whoever is called writes
/// a file, and none of the few async workers is to wait for that.
async fn tell_doubt(doubt: &Arc<dyn Fn(bool) + Send + Sync>, raised: bool) {
    let doubt = doubt.clone();
    let _ = tokio::task::spawn_blocking(move || doubt(raised)).await;
}

/// Run a task to completion and record the final phase on it.
pub async fn run(task: Arc<GameTask>, p: TaskParams) {
    let what = format!("{:?} of {} ({}, {})", task.kind, p.biz, task.game_id, p.source.key());
    crate::note!("{} begun in {}, to {}", what, p.game_dir.display(), p.branch.tag);
    let began = std::time::Instant::now();
    let (dir, doubt) = (p.game_dir.clone(), p.doubt.clone());
    let res = run_inner(&task, p).await;
    // A pre-download writes into no file of the game, and what it has
    // fetched is checked again when it is used.
    if task.kind != TaskKind::Preload && res.as_ref().is_err_and(failure::is_lost_write) {
        // Before the task counts as ended: the launcher may be on its way
        // out, and waits no longer than that.
        crate::note!("{}: a write was lost in a way that puts the disk in doubt; the files are read before the next task goes by its records", what);
        let noted = tokio::task::spawn_blocking(move || {
            if let Err(e) = put_in_doubt(&dir) {
                crate::note!("that could not be put on record in {} ({:#}): it is kept with the settings", dir.display(), e);
                doubt(true);
            }
        });
        let _ = noted.await;
    }
    let after = began.elapsed().as_secs();
    match res {
        Ok(Outcome::Completed) => {
            crate::note!("{} done after {} s", what, after);
            task.set_phase(Phase::Done)
        }
        Ok(Outcome::Cancelled) => {
            crate::note!("{} stopped after {} s", what, after);
            task.set_phase(Phase::Cancelled)
        }
        Err(e) => {
            if task.control.cancel.is_cancelled() && task.scan_cancel.load(Ordering::Relaxed) {
                crate::note!("{} stopped after {} s", what, after);
                task.set_phase(Phase::Cancelled);
            } else {
                crate::note!("{} failed after {} s: {:#}", what, after, e);
                task.fail(&e);
            }
        }
    }
}

async fn run_inner(task: &Arc<GameTask>, p: TaskParams) -> Result<Outcome> {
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
    let tag = p.branch.tag.clone();
    // Both become parts of file names and of what is written to config.ini.
    if !util::plain_name(&tag, 64) || !util::plain_name(&p.biz, 64) {
        bail!("the server names a version that cannot be one: {:?} of {:?}", tag, p.biz);
    }
    let build = p
        .api
        .sophon_build(p.source.region(), &p.branch)
        .await
        .context("failed to query the Sophon build")?;
    let infos = select_manifests(&build, &p.branch, &langs);
    if infos.is_empty() {
        bail!("no downloadable packages were returned for this game");
    }
    let manifests = load_manifests(&p.api, &infos).await?;
    if task.control.cancel.is_cancelled() {
        return Ok(Outcome::Cancelled);
    }

    let game_dir = p.game_dir.clone();
    let meta = game_dir.join(META_DIR);
    // Not into a folder a move is copying another game into: that move
    // holds no lock a task would meet below, and its mark could be taken
    // away from under it. Asked before anything is made in the folder; a
    // move that begins after this finds the folder no longer empty.
    not_moved_into(&game_dir, task.kind)?;
    std::fs::create_dir_all(&meta)
        .with_context(|| format!("cannot create {}", meta.display()))?;
    // One task per game folder at a time, across launcher instances.
    let _lock = lock_dir(&meta)?;
    // The folder is the game's from here on, whatever a move that was cut
    // short left in it: see `left_by_a_move`. No move holds that mark now.
    let _ = std::fs::remove_file(game_dir.join(MOVING));
    // Read and written on threads that may wait: a record another program
    // holds for a moment is waited for (see `InstallState::read`). One
    // that is held for longer ends the task here, with nothing changed: it
    // was read a moment ago, and is not to count as none now.
    let on_record = {
        let dir = game_dir.clone();
        tokio::task::spawn_blocking(move || InstallState::for_task(&dir)).await??
    };
    let recorded = on_record.is_some();
    let mut state = on_record.unwrap_or_default();
    let journal_path = meta.join(format!("journal-{}.bin", tag));
    let staging_dir = meta.join("staging").join(&tag);

    // ---- Work out what is already on disk.
    task.set_phase(Phase::Scanning);
    let kind = task.kind;
    // The game here is another server's, and the folder was handed to this
    // one: its game is made of that one where it stands (see `convert`).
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
    let was = state.tag.clone();
    let has_exe = util::safe_join(&game_dir, &p.exe_name).is_some_and(|exe| exe.is_file());
    let fresh_foreign =
        state.tag.is_empty() && state.in_progress.is_none() && !journal_path.exists() && has_exe;
    let crashed = util::crashed_since(state.session_started);
    // A pre-download writes into no file of the game, and sees to nothing.
    let doubted = p.distrust && kind != TaskKind::Preload;
    let distrust = doubted && !nothing_to_doubt(recorded, journal_path.exists(), has_exe);
    let Trust { mode, journal_only } = trust(kind, &state, &tag, fresh_foreign, journal_path.is_file(), crashed, distrust);
    if doubted {
        // What an earlier scan noted as whole may have been read out of
        // Windows' memory before it had reached the disk that then went.
        let dir = game_dir.clone();
        tokio::task::spawn_blocking(move || forget_notes(&dir)).await?.context("cannot remove the notes of an earlier scan")?;
    }
    if mode == ScanMode::Verify && state.in_progress.is_some() && !state.needs_verify {
        // The records of the unfinished download are about to be replaced by
        // what reading the files finds. Should that be cut short, there is
        // nothing left to go by, and the next run has to read them again.
        state.needs_verify = true;
        state.journal_complete = false;
        state.save_behind(&game_dir).await?;
    }
    if doubted {
        // The folder says so itself from here on, where it has anything
        // under way; where it has not, its record names nothing that this
        // launcher has not seen onto the disk.
        let what = if distrust { "its files are read before anything is taken for granted" } else { "nothing is on record in it by now, and nothing is taken for granted" };
        crate::note!("the drive of {} went from under a download: {}", game_dir.display(), what);
        tell_doubt(&p.doubt, false).await;
    }

    let scan = task.scan.clone();
    let cancel = task.scan_cancel.clone();
    let old_fields = state.fields.clone();
    let have_installed = !state.tag.is_empty();
    // The lists of a game whose uninstall was cut short still name what is
    // left of it: what the version being installed has no use for goes.
    let listed = have_installed || state.removing;
    let (donors, copying) = (p.donors.clone(), task.clone());
    let (early, version) = (state.clone(), tag.clone());
    let converting = from.clone().map(|from| (from, p.game_id.clone()));
    let (mut plan, manifests, mode, begun) = {
        let game_dir = game_dir.clone();
        let journal_path = journal_path.clone();
        let staging_dir = staging_dir.clone();
        tokio::task::spawn_blocking(move || -> Result<_> {
            let mut mode = mode;
            let mut done = HashSet::new();
            let mut old_files = HashSet::new();
            // The lists of the server a game is converted from.
            let mut had = Vec::new();
            if listed {
                for field in &old_fields {
                    let trusted = have_installed && (mode == ScanMode::Stage || (mode == ScanMode::Fast && !journal_only));
                    let old = load_saved_manifest(&game_dir, field);
                    match &old {
                        Some(old) if trusted => plan::collect_keys(old, &mut done, &mut old_files),
                        Some(old) => plan::collect_keys(old, &mut HashSet::new(), &mut old_files),
                        // A record of the installed version is gone, and with
                        // it the means to tell what has changed: read the files.
                        None if mode == ScanMode::Fast && !journal_only => mode = ScanMode::Verify,
                        None => {}
                    }
                    if converting.is_some() {
                        had.extend(old);
                    }
                }
            }
            if mode != ScanMode::Stage {
                // What an unfinished download has put there counts as there
                // before: files it made that this one does not want (a voice
                // pack since deselected, a version since replaced) go.
                for old in manifests_in(&pending_dir(&game_dir)) {
                    plan::collect_keys(&old, &mut HashSet::new(), &mut old_files);
                }
            }
            if journal_only {
                done = engine::read_journal(&journal_path);
            }
            // A hard disk is read a file or two at a time (see `fsx::seeks`).
            let on_hard_disk = |dir: &Path| crate::fsx::seeks(dir) == Some(true);
            let notes_at = game_dir.join(META_DIR).join(VERIFIED);
            // A scan the user asked for goes by notes only while such a
            // scan began them, or went on with them, within the last hours.
            let notes_age = (kind == TaskKind::Repair).then_some(REPAIR_NOTES_SECS);
            // What another server of the game has installed here is copied
            // from there, and counts as in place like what the journal names.
            let mut begun = None;
            if let Some((from, to)) = converting.as_ref().filter(|_| mode != ScanMode::Stage) {
                copying.set_phase(Phase::Reusing);
                // Before anything is renamed or taken away, the folder is
                // put on record as a download towards the other server's
                // version that only its journal speaks for: the installed
                // lists are those of the server left behind, and from the
                // first file that is renamed they no longer say what is
                // here. The journal begins with what they vouch for.
                // Stopped after this, it is a download to go on with.
                let first = mode == ScanMode::Fast && !journal_only && early.in_progress.is_none();
                if first {
                    let whole: u64 = manifests
                        .iter()
                        .flat_map(|m| m.proto.assets.iter())
                        .filter(|a| !a.is_dir())
                        .map(|a| a.asset_size.max(0) as u64)
                        .sum();
                    write_pending(&game_dir, manifests.iter().map(|m| (m.field.as_str(), m.raw.as_slice())))?;
                    let vouched: Vec<u64> = done.iter().copied().collect();
                    write_journal(&journal_path, &vouched)?;
                    let mut state = early.clone();
                    state.in_progress = Some(version.clone());
                    state.total_bytes = whole;
                    state.done_bytes = 0;
                    state.needs_verify = false;
                    state.journal_complete = true;
                    state.session_started = util::now_unix();
                    // What was fetched ahead for the next version was
                    // fetched for the other server's files.
                    state.preload_tag = None;
                    state.save(&game_dir)?;
                    let _ = std::fs::remove_dir_all(game_dir.join(META_DIR).join("staging"));
                    begun = Some(state);
                }
                let noted = (first || journal_only).then_some(journal_path.as_path());
                let brought = crate::convert::bring_over(&game_dir, &manifests, &had, from, to, &mut done, mode == ScanMode::Fast, noted, &scan, &cancel)?;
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
                scan.total.store(0, Ordering::Relaxed);
                scan.done.store(0, Ordering::Relaxed);
                copying.set_phase(Phase::Scanning);
            }
            if kind == TaskKind::Install && mode != ScanMode::Stage && !donors.is_empty() {
                copying.set_phase(Phase::Reusing);
                // A first install is put on record before anything is copied
                // into its folder, as it is before anything is downloaded:
                // stopped here, it is an unfinished install that can be
                // gone on with or discarded, not files nobody answers for.
                let first = mode == ScanMode::Fast && !have_installed && early.in_progress.is_none() && !journal_path.exists();
                if first {
                    let whole: u64 = manifests
                        .iter()
                        .flat_map(|m| m.proto.assets.iter())
                        .filter(|a| !a.is_dir())
                        .map(|a| a.asset_size.max(0) as u64)
                        .sum();
                    // Room for all of it, not only for what is copied.
                    if let Some(free) = util::disk_free(&game_dir) {
                        let need = whole + failure::SPARE_BYTES;
                        if free < need {
                            return Err(failure::no_space(need, free));
                        }
                    }
                    write_pending(&game_dir, manifests.iter().map(|m| (m.field.as_str(), m.raw.as_slice())))?;
                    write_journal(&journal_path, &[])?;
                    let mut state = early.clone();
                    state.in_progress = Some(version.clone());
                    state.total_bytes = whole;
                    state.done_bytes = 0;
                    state.needs_verify = false;
                    state.journal_complete = true;
                    state.session_started = util::now_unix();
                    state.removing = false;
                    state.save(&game_dir)?;
                    begun = Some(state);
                }
                // Where the journal is all that a resumed download goes by,
                // each file is noted in it as it arrives.
                let noted = (first || journal_only).then_some(journal_path.as_path());
                // Where the files are about to be read, one that has just
                // been copied and found whole is put down as read.
                let notes = (mode == ScanMode::Verify).then(|| plan::Verified::open(&notes_at, notes_age));
                let slow = on_hard_disk(&game_dir) || donors.iter().any(|dir| on_hard_disk(dir));
                if slow {
                    crate::note!("copying one file at a time: a hard disk is read from or written to");
                }
                let reused = crate::reuse::copy_shared(&game_dir, &manifests, &donors, &mut done, mode == ScanMode::Fast, noted, notes.as_ref(), slow, &scan, &cancel)?;
                // Let go before the scan opens them, to find what was added.
                drop(notes);
                crate::note!("{} files ({}) copied from another server of the game", reused.files, util::fmt_bytes(reused.bytes));
                scan.total.store(0, Ordering::Relaxed);
                scan.done.store(0, Ordering::Relaxed);
                copying.set_phase(Phase::Scanning);
            }
            let staged: HashSet<String> = if mode == ScanMode::Stage {
                std::fs::read_dir(&staging_dir)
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
            let verified = (mode == ScanMode::Verify).then(|| plan::Verified::open(&notes_at, notes_age));
            let seeks = mode == ScanMode::Verify && on_hard_disk(&game_dir);
            if seeks {
                crate::note!("reading two files at a time: {} is on a hard disk", game_dir.display());
            }
            let plan = plan::build_plan(PlanInput {
                root: &game_dir,
                manifests: &manifests,
                done: &done,
                old_files: &old_files,
                staged: &staged,
                mode,
                scan: &scan,
                cancel: &cancel,
                verified: verified.as_ref(),
                seeks,
            })?;
            Ok((plan, manifests, mode, begun))
        })
        .await??
    };
    if let Some(begun) = begun {
        state = begun;
    }
    if task.control.cancel.is_cancelled() {
        return Ok(Outcome::Cancelled);
    }

    // ---- Disk space.
    if let Some(free) = util::disk_free(&game_dir) {
        let need = plan.alloc_bytes + failure::SPARE_BYTES;
        if plan.alloc_bytes > 0 && free < need {
            return Err(failure::no_space(need, free));
        }
    }

    // The manifests end here. What the download goes by is in the plan, and
    // the end of the task needs their names and the copies written beside
    // the download below. Kept, they would be tens of megabytes for a game
    // of a hundred thousand chunks, held for as long as the download takes
    // or stays paused.
    let fields: Vec<String> = manifests.iter().map(|m| m.field.clone()).collect();
    if kind == TaskKind::Preload {
        drop(manifests);
    } else {
        // From here on the files change under the installed version's
        // manifests, so what is in place is put on record first: the
        // manifests of the version being installed (they name the files an
        // uninstall has to remove), and a journal of every chunk found good.
        debug_assert!(mode != ScanMode::Stage);
        let (dir, journal) = (game_dir.clone(), journal_path.clone());
        // Only the journal is made from these; the download has no use for them.
        let known = std::mem::take(&mut plan.known);
        state.in_progress = Some(tag.clone());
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
        .await??;
    }

    // ---- Download.
    if kind == TaskKind::Install {
        // An install shows the whole of it, as the card of an unfinished
        // one does: gone on with, it does not begin again at nothing. An
        // update, a repair and a pre-download show what the run changes.
        task.progress.base_bytes.store(state.done_bytes, Ordering::Relaxed);
    }
    // The files have been read. What their count shows from here on is
    // the one thing that is downloaded while finishing (see below).
    task.scan.total.store(0, Ordering::Relaxed);
    task.scan.done.store(0, Ordering::Relaxed);
    task.set_phase(Phase::Downloading);
    let obsolete = plan.obsolete.clone();
    let cfg = EngineConfig {
        mem_budget: p.mem_budget,
        staging_dir: if kind == TaskKind::Preload || staging_dir.is_dir() {
            Some(staging_dir.clone())
        } else {
            None
        },
        stage_only: kind == TaskKind::Preload,
        journal: if kind == TaskKind::Preload {
            None
        } else {
            Some(journal_path.clone())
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
        if let Err(e) = state.save_behind(&game_dir).await {
            // The folder will not take its record, and Windows names none
            // of the reasons that are a file's own: the drive is no longer
            // there. What was written last may be gone with it, and the
            // record that is there still says to go by the journal.
            let its_disk = e.chain().find_map(|e| e.downcast_ref::<std::io::Error>()).is_none_or(failure::disk_in_doubt);
            if its_disk {
                crate::note!("the record in {} could not be written ({:#}): kept with the settings that its files are to be read first", game_dir.display(), e);
                tell_doubt(&p.doubt, true).await;
            }
        }
    }
    let outcome = ran?;
    if outcome == Outcome::Cancelled {
        return Ok(outcome);
    }

    // ---- Finalize.
    task.set_phase(Phase::Finalizing);
    // Before the version counts as installed: a Bilibili edition that
    // cannot sign in is not one, and is finished by trying again.
    if kind != TaskKind::Preload {
        let fresh = kind == TaskKind::Repair;
        // Its download is shown as the files read were: nothing is being
        // read by now.
        let download = crate::channel::Download { cancel: &task.control.cancel, progress: &task.scan, tuning: &p.tuning };
        let had = crate::channel::ensure(&p.api, p.source, &p.game_id, &game_dir, fresh, download)
            .await
            .context("the Bilibili sign-in component could not be installed")?;
        if !had {
            return Ok(Outcome::Cancelled);
        }
    }
    let biz = p.biz.clone();
    let source = p.source;
    let (dir, now, server) = (game_dir.clone(), tag.clone(), p.game_id.clone());
    tokio::task::spawn_blocking(move || -> Result<()> {
        if kind == TaskKind::Preload {
            state.preload_tag = Some(tag.clone());
            state.save(&game_dir)?;
            return Ok(());
        }
        remove_obsolete(&obsolete);
        if from.is_some() {
            // While the lists of the server left behind are still there
            // to say which folders its files were in.
            let old: Vec<String> = state
                .fields
                .iter()
                .filter_map(|field| load_saved_manifest(&game_dir, field))
                .flat_map(|m| m.assets.into_iter().map(|a| a.asset_name))
                .collect();
            crate::convert::settle(&game_dir, &server, old.iter().map(String::as_str));
            if !source.bilibili() {
                // What a Bilibili edition signs in with is no part of this
                // one, except where this one's own lists name the file.
                let fold = |name: &str| name.replace('\\', "/").to_lowercase();
                let listed: HashSet<String> = manifests_in(&pending_dir(&game_dir)).iter().flat_map(|m| m.assets.iter().map(|a| fold(&a.asset_name))).collect();
                crate::channel::remove(&game_dir, |name| listed.contains(&fold(name)));
            }
        }
        adopt_pending(&game_dir, &fields)?;
        state.tag = tag.clone();
        state.server = Some(server);
        state.fields = fields;
        state.in_progress = None;
        state.needs_verify = false;
        state.journal_complete = false;
        state.removing = false;
        // A pre-download of the version after this one is still good: it
        // goes only when it is this version that has just been installed.
        let preloaded = state.preload_tag.take().filter(|next| *next != tag);
        state.preload_tag = preloaded.clone();
        state.save(&game_dir)?;
        // Clean up resume data and pre-downloaded chunks.
        if let Ok(rd) = std::fs::read_dir(game_dir.join(META_DIR)) {
            for e in rd.flatten() {
                let name = e.file_name().to_string_lossy().to_string();
                if name.starts_with("journal-") || name == VERIFIED {
                    let _ = std::fs::remove_file(e.path());
                }
            }
        }
        let staging = game_dir.join(META_DIR).join("staging");
        for e in std::fs::read_dir(&staging).into_iter().flatten().flatten() {
            if preloaded.as_deref() != e.file_name().to_str() {
                let _ = std::fs::remove_dir_all(e.path());
            }
        }
        let _ = std::fs::remove_dir(&staging);
        write_config_ini(&game_dir, &tag, source, &biz, from.is_some());
        Ok(())
    })
    .await??;
    if kind != TaskKind::Preload && was != now {
        look_through_kept(&p, &dir, &langs).await;
    }
    Ok(Outcome::Completed)
}

/// The game in `game_dir` has gone on to a new version. The files kept
/// there for its other servers (see `convert`) were theirs of an earlier
/// one: those that a server's lists of today no longer name are deleted,
/// the rest stay for the day the game is converted back. A server that has
/// not gone on yet loses nothing by this, and is looked at again with the
/// next version. Nothing depends on it: what is kept is only ever used by
/// what it holds, and where the lists cannot be had now (no network, a
/// server that does not answer in time) it is simply left as it is.
async fn look_through_kept(p: &TaskParams, game_dir: &Path, langs: &[String]) {
    let kept = {
        let dir = game_dir.to_path_buf();
        tokio::task::spawn_blocking(move || crate::convert::kept_for(&dir)).await.unwrap_or_default()
    };
    for other in p.others.iter().filter(|o| o.id != p.game_id && kept.contains(&o.id)) {
        let lists = async {
            let build = p.api.sophon_build(other.source.region(), &other.branch).await?;
            let infos = select_manifests(&build, &other.branch, langs);
            if infos.is_empty() {
                bail!("no lists were returned");
            }
            load_manifests(&p.api, &infos).await
        };
        match tokio::time::timeout(std::time::Duration::from_secs(60), lists).await {
            Ok(Ok(lists)) => {
                let (dir, id) = (game_dir.to_path_buf(), other.id.clone());
                let gone = tokio::task::spawn_blocking(move || crate::convert::prune(&dir, &id, &lists)).await.unwrap_or_default();
                crate::note!(
                    "of what is kept for the server {}, {} files ({}) are no longer part of its version {} and were deleted",
                    other.id,
                    gone.0,
                    util::fmt_bytes(gone.1),
                    other.branch.tag
                );
            }
            Ok(Err(e)) => crate::note!("what is kept for the server {} is left as it is: its lists could not be had ({:#})", other.id, e),
            Err(_) => crate::note!("what is kept for the server {} is left as it is: its lists took too long", other.id),
        }
    }
}

/// Delete the files the version just installed no longer has, or a voice
/// pack that was unticked. Their names are in the manifests that are about
/// to be replaced, so this is the one time they are known: a file another
/// program holds for a moment is waited for, and one that stays is put in
/// the log. Returns how many stayed.
fn remove_obsolete(files: &[PathBuf]) -> usize {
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

/// Take an exclusive lock on the game's metadata folder. The lock is released
/// when the returned handle is dropped (or the process dies).
fn lock_dir(meta: &Path) -> Result<std::fs::File> {
    let mut opts = std::fs::OpenOptions::new();
    opts.write(true).create(true).truncate(false);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        opts.share_mode(0);
    }
    let lock = meta.join("lock");
    opts.open(&lock).map_err(|e| match failure::of_io(&e) {
        // Nobody else opens this file, and whoever has it shares it with nobody.
        Some(Cause::InUse) => busy(),
        _ => anyhow::Error::new(e).context(format!("cannot open {}", lock.display())),
    })
}

/// The error for a game folder another launcher process is at work in.
fn busy() -> anyhow::Error {
    failure::marked(Cause::Busy, "another launcher instance is already working on this game folder")
}

/// An error if the game in `game_dir` is running, whoever started it: this
/// launcher before it was closed and opened again, the game's own shortcut,
/// another launcher. `exe_name` is the game's program as the server names
/// it; that Windows will not have it written to is how it is told (see
/// `fsx::in_use`). Asked before anything in the folder is changed, by
/// whatever would update, repair, move or remove the game under it. A
/// program that is in use is asked after for a couple of seconds, so this is
/// for threads that may wait. Nothing else is an error here: no such
/// program, a folder that is not there or may not be written.
pub fn game_in_use(game_dir: &Path, exe_name: &str) -> Result<()> {
    match util::safe_join(game_dir, exe_name) {
        Some(exe) if crate::fsx::stays_in_use(&exe) => {
            Err(failure::marked(Cause::InUse, format!("the game is running: {} is in use", exe.display())))
        }
        _ => Ok(()),
    }
}

/// Keep `config.ini` in the format the official launcher writes, so the game
/// and other launchers can read the installed version.
fn write_config_ini(game_dir: &Path, tag: &str, source: Source, biz: &str, converted: bool) {
    let path = game_dir.join("config.ini");
    let existing = std::fs::read_to_string(&path).ok();
    let _ = std::fs::write(path, config_ini_as(existing.as_deref(), tag, source, biz, converted));
}

/// What `config.ini` is to say, given what it says now. The lines that name
/// the channel are how the game knows whose accounts to sign in with.
#[cfg(test)]
fn config_ini(existing: Option<&str>, tag: &str, source: Source, biz: &str) -> String {
    config_ini_as(existing, tag, source, biz, false)
}

/// `config_ini`, where `converted` says that the game was another server's
/// until now (see `convert`): what the file says of the channel and of the
/// game is then that server's, and is put right like the version.
fn config_ini_as(existing: Option<&str>, tag: &str, source: Source, biz: &str, converted: bool) -> String {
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

/// What is still in a game's folder once the launcher has removed what it
/// put there: what the game fetched and wrote for itself as it ran (data,
/// caches, screenshots), and whatever else was put there by hand.
#[derive(Clone, Copy, Default, Debug, PartialEq, Eq)]
pub struct Leftover {
    pub files: u64,
    pub bytes: u64,
}

impl Leftover {
    /// The files below `dir`, as far as it can be read. What is linked
    /// from elsewhere is not gone into: it is not in the folder.
    fn of(dir: &Path) -> Leftover {
        let mut left = Leftover::default();
        let mut pending = vec![dir.to_path_buf()];
        while let Some(dir) = pending.pop() {
            for entry in std::fs::read_dir(&dir).into_iter().flatten().flatten() {
                match entry.file_type() {
                    Ok(kind) if kind.is_dir() => pending.push(entry.path()),
                    Ok(kind) if kind.is_file() => {
                        left.files += 1;
                        left.bytes += entry.metadata().map_or(0, |m| m.len());
                    }
                    _ => {}
                }
            }
        }
        left
    }
}

/// Remove what the launcher keeps about a game in `meta`, the record last:
/// for as long as anything of it is there, the record says that an
/// uninstall is to be finished.
fn remove_records(meta: &Path) -> std::io::Result<()> {
    for entry in std::fs::read_dir(meta)? {
        let entry = entry?;
        if entry.file_name() == "state.json" {
            continue;
        }
        if entry.file_type()?.is_dir() {
            std::fs::remove_dir_all(entry.path())?;
        } else {
            std::fs::remove_file(entry.path())?;
        }
    }
    std::fs::remove_file(meta.join("state.json"))?;
    // Empty by now, unless something was put there this very moment.
    let _ = std::fs::remove_dir(meta);
    Ok(())
}

/// Remove an installation: only files the launcher installed are deleted.
/// Returns what is in the folder besides. Blocking, and patient where
/// another program holds a record for a moment: not for the thread the
/// interface is drawn on.
pub fn uninstall(game_dir: &Path) -> Result<Leftover> {
    // A record that would not be read is not a folder without one.
    let state = InstallState::read(game_dir)
        .with_context(|| format!("cannot read the launcher's record in {}", game_dir.display()))?
        .ok_or_else(|| anyhow!("{} was not installed by this launcher", game_dir.display()))?;
    let meta = game_dir.join(META_DIR);
    // Not while a task is at work in the folder, here or in another launcher.
    let lock = lock_dir(&meta)?;
    // What stays in the folder afterwards is nothing a move left
    // unfinished: see `left_by_a_move`.
    let _ = std::fs::remove_file(game_dir.join(MOVING));
    // The installed version's files, and those an unfinished install or
    // update has put there: its manifests wait beside it until it is done.
    // All of them are read before anything is deleted. A list that cannot
    // be read would leave its files where they are, and the game would be
    // said to be uninstalled with most of it still on the disk.
    let mut files = HashSet::new();
    let mut keys = HashSet::new();
    for field in &state.fields {
        let path = manifest_path(game_dir, field);
        match read_list(&path)? {
            Some(m) => plan::collect_keys(&m, &mut keys, &mut files),
            // Of a game that is installed, every list is there. Where one
            // is missing with no version on record, an uninstall was cut
            // short as it removed the lists themselves, after the files.
            None if state.tag.is_empty() => {}
            None => return Err(no_list(&path, "it is missing")),
        }
    }
    for m in lists_in(&pending_dir(game_dir))? {
        plan::collect_keys(&m, &mut keys, &mut files);
    }
    // And what a Bilibili edition was given to sign in with.
    let component = crate::channel::Record::read(game_dir).with_context(|| format!("cannot read the launcher's records in {}", meta.display()))?;
    files.extend(component.into_iter().flat_map(|r| r.files));

    // From the first file deleted, the folder holds no game: said on record
    // before that, so that an uninstall cut short (a file in use, the
    // launcher closed, the power gone) is known as one and can be finished,
    // rather than leaving a game that reads as installed and is not there.
    // With no version on record nothing takes the folder for a game to
    // play, to update or to copy from; the lists stay named, to delete by.
    // If the record cannot be written, nothing is deleted.
    if !state.removing {
        let marked = InstallState {
            fields: state.fields.clone(),
            preload_tag: state.preload_tag.clone(),
            needs_verify: true,
            removing: true,
            ..Default::default()
        };
        marked.save(game_dir).with_context(|| format!("cannot write the launcher's record in {}", game_dir.display()))?;
    }

    let mut dirs: HashSet<PathBuf> = HashSet::new();
    let mut kept = 0;
    let mut first: Option<(PathBuf, std::io::Error)> = None;
    for rel in &files {
        if let Some(p) = util::safe_join(game_dir, rel) {
            match std::fs::remove_file(&p) {
                Ok(()) => {}
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => {
                    kept += 1;
                    first.get_or_insert((p.clone(), e));
                }
            }
            let mut d = p.parent().map(|x| x.to_path_buf());
            while let Some(dir) = d {
                if dir == game_dir || !dir.starts_with(game_dir) || !dirs.insert(dir.clone()) {
                    break;
                }
                d = dir.parent().map(|x| x.to_path_buf());
            }
        }
    }
    // Deepest folders first; only empty ones are removed.
    let mut dirs: Vec<PathBuf> = dirs.into_iter().collect();
    dirs.sort_by_key(|d| std::cmp::Reverse(d.components().count()));
    for d in dirs {
        let _ = std::fs::remove_dir(d);
    }
    if let Some((path, error)) = first {
        // The record stays, so that what is left can be removed by trying
        // again once whatever holds the files (the game?) has let go. Why
        // the first of them would not go is why the uninstall did not.
        return Err(anyhow::Error::new(error).context(format!(
            "{} of {} files could not be deleted, for example {}",
            kept,
            files.len(),
            path.display()
        )));
    }
    let _ = std::fs::remove_file(game_dir.join("config.ini"));
    drop(lock);
    // Every file of the game is gone by now: a record another program
    // looks at this very moment is waited for, rather than leaving an
    // uninstall to be finished that has nothing left to delete.
    crate::fsx::patiently("removing", &meta, || remove_records(&meta)).with_context(|| format!("cannot remove {}", meta.display()))?;
    let _ = std::fs::remove_dir(game_dir);
    Ok(Leftover::of(game_dir))
}

// ------------------------------------------------------------ moving an installation

/// `path` as the disk has it: the part of it that exists with every link
/// followed and in the spelling it was made with, the rest as given. `None`
/// if that cannot be told (a `..` in it, or nothing of it exists).
fn resolved(path: &Path) -> Option<PathBuf> {
    use std::path::Component;
    if !path.is_absolute() || path.components().any(|c| matches!(c, Component::ParentDir | Component::CurDir)) {
        return None;
    }
    let there = path.ancestors().find(|p| p.exists())?;
    Some(there.canonicalize().ok()?.join(path.strip_prefix(there).ok()?))
}

/// A path to compare by: Windows takes `D:\Games` and `d:/games/` for one folder.
fn folded(path: &Path) -> String {
    format!("{}\\", path.to_string_lossy().replace('/', "\\").trim_end_matches('\\').to_lowercase())
}

/// Whether one of two folders is the other or lies inside it, going by
/// the paths as they are written and nothing else: the disk is not asked,
/// so this misses what `overlap` finds, and never waits for a drive. A
/// path that is not a full one (nothing at all, a name alone) is written
/// as no folder in particular, and is neither in nor around any.
pub fn overlap_as_written(a: &Path, b: &Path) -> bool {
    if !a.is_absolute() || !b.is_absolute() {
        return false;
    }
    let (a, b) = (folded(a), folded(b));
    a.starts_with(&b) || b.starts_with(&a)
}

/// Whether one of two folders is the other or lies inside it. Windows
/// takes `D:\Games` and `d:\games` for one folder, and a folder can be
/// reached by other names than its own (a link, a short name); comparing
/// the paths as written misses all of that. `None`: it cannot be told (see
/// `resolved`), as of a folder on a drive that is not connected.
pub fn overlap(a: &Path, b: &Path) -> Option<bool> {
    let (a, b) = (resolved(a)?, resolved(b)?);
    Some(overlap_as_written(&a, &b))
}

/// `overlap`, for a move: or that cannot be ruled out. Moving a game into
/// a folder of its own ends with both gone.
pub fn overlapping(a: &Path, b: &Path) -> bool {
    overlap(a, b).unwrap_or(true)
}

/// Whether two folders are on one drive, so that a rename can move between them.
fn same_volume(a: &Path, b: &Path) -> bool {
    use std::path::Component;
    let volume = |p: &Path| match resolved(p)?.components().next()? {
        Component::Prefix(prefix) => Some(prefix.as_os_str().to_string_lossy().to_lowercase()),
        _ => None,
    };
    volume(a).is_some_and(|va| Some(va) == volume(b))
}

/// The folders below a folder, and its files with their sizes.
type Listing = (Vec<PathBuf>, Vec<(PathBuf, u64)>);

/// Every folder and file below `dir`, relative to it; files with their size.
fn list_files(dir: &Path) -> Result<Listing> {
    let mut files = Vec::new();
    let mut dirs = Vec::new();
    let mut pending = vec![PathBuf::new()];
    while let Some(rel) = pending.pop() {
        for entry in std::fs::read_dir(dir.join(&rel)).with_context(|| format!("cannot read {}", dir.join(&rel).display()))? {
            let entry = entry?;
            let kind = entry.file_type()?;
            let rel = rel.join(entry.file_name());
            if kind.is_dir() {
                dirs.push(rel.clone());
                pending.push(rel);
            } else if kind.is_file() {
                files.push((rel, entry.metadata()?.len()));
            } else {
                // A link to somewhere else. Left out, it would be missing
                // from the copy and deleted with the original.
                bail!(
                    "{} is a link to another place; move or remove it first, then move the game",
                    dir.join(&rel).display()
                );
            }
        }
    }
    Ok((dirs, files))
}

/// Copy one file, reporting progress and stopping early when cancelled.
fn copy_file(task: &GameTask, from: &Path, to: &Path) -> Result<Outcome> {
    use std::io::{Read, Write};
    if let Some(dir) = to.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let mut src = std::fs::File::open(from).with_context(|| format!("cannot read {}", from.display()))?;
    let mut dst = std::fs::File::create(to).with_context(|| format!("cannot write {}", to.display()))?;
    let mut buf = vec![0u8; 4 << 20];
    loop {
        while task.is_paused() && !task.control.cancel.is_cancelled() {
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
        if task.control.cancel.is_cancelled() {
            return Ok(Outcome::Cancelled);
        }
        let n = src.read(&mut buf)?;
        if n == 0 {
            break;
        }
        dst.write_all(&buf[..n]).with_context(|| format!("cannot write {}", to.display()))?;
        task.progress.done_bytes.fetch_add(n as u64, Ordering::Relaxed);
    }
    dst.flush()?;
    // Keep the timestamp: the game and its patcher may look at it.
    if let Ok(time) = src.metadata().and_then(|m| m.modified()) {
        let _ = dst.set_modified(time);
    }
    // On the disk before the original is deleted: until then it is the only
    // copy that would survive a power cut.
    dst.sync_all().with_context(|| format!("cannot write {}", to.display()))?;
    Ok(Outcome::Completed)
}

/// What a move puts into the folder it copies to for as long as the copy
/// is not whole: a file that names where the game is moved from, and every
/// folder and file the move puts there. A copy that was cut short with no
/// chance to remove it again (the launcher ended, the power went) is known
/// by it, and makes way for the move when that is tried again; without it,
/// tens of gigabytes would stay in a folder the move refuses for not being
/// empty.
const MOVING: &str = ".hoyomi-moving";

/// The line a mark begins with.
const MOVING_HEAD: &str = "hoyomi move 1";

/// Whether `dir` carries the mark of a move: of one that was cut short, or
/// of one that is copying into it now (see `being_moved_into`). The mark
/// is only ever put into a folder that was empty or new, and is gone
/// before the game is on record there: what it lists is no one's only copy
/// of anything. What else such a folder holds was put there since, by
/// someone else, and is not the launcher's to delete: see `make_way`.
pub fn left_by_a_move(dir: &Path) -> bool {
    dir.join(MOVING).is_file()
}

/// Whether a move is copying into `dir` at this moment, in this launcher
/// or another: it holds the mark open, and lets nobody else write to it.
/// What such a folder holds is not left behind by anything.
pub fn being_moved_into(dir: &Path) -> bool {
    let open = std::fs::OpenOptions::new().write(true).open(dir.join(MOVING));
    open.is_err_and(|e| failure::of_io(&e) == Some(Cause::InUse))
}

/// The folder a move is copying a game into at this moment, if `dir` is
/// that folder or lies in it. Nothing else is to be installed there: the
/// game being moved is on record in the folder it comes from until it has
/// arrived, so the folder it goes to looks like nobody's, and the two
/// would end up in each other's files.
pub fn move_under_way_around(dir: &Path) -> Option<&Path> {
    dir.ancestors().find(|folder| being_moved_into(folder))
}

/// An error where a task of `kind` is about to put a game into a folder
/// that a move is copying another into (see `move_under_way_around`).
fn not_moved_into(dir: &Path, kind: TaskKind) -> Result<()> {
    match move_under_way_around(dir) {
        Some(target) => Err(moved_into(kind, target)),
        None => Ok(()),
    }
}

/// The error of a task of `kind` whose folder is `target`, which a move is
/// copying another game into, or lies in it. An install has put nothing
/// there yet, for the move took the folder empty: the folder is the moved
/// game's, and the install is told that it has none (`Cause::Taken`), not
/// to wait and try again in it. Any other task is of a game that has the
/// folder on record as the one it is in, and waits.
fn moved_into(kind: TaskKind, target: &Path) -> anyhow::Error {
    let cause = if kind == TaskKind::Install { Cause::Taken } else { Cause::Busy };
    failure::marked(cause, format!("a game is being moved into {}: nothing else is put there until that is done", target.display()))
}

/// What a mark says: where its move copied from, and the folders and files
/// it was putting into the folder, each relative to that folder.
#[derive(Debug, PartialEq)]
struct Left {
    from: String,
    dirs: Vec<PathBuf>,
    files: Vec<PathBuf>,
}

impl Left {
    /// What a mark is to say of a move from `from` that copies these.
    fn text(from: &Path, dirs: &[PathBuf], files: &[(PathBuf, u64)]) -> String {
        use std::fmt::Write;
        let mut text = format!("{}\nfrom\t{}\n", MOVING_HEAD, from.display());
        for dir in dirs {
            let _ = writeln!(text, "d\t{}", dir.display());
        }
        for (file, _) in files {
            let _ = writeln!(text, "f\t{}", file.display());
        }
        // How many there were, last: a mark that was not written to its
        // end (the power went) lacks it, and is no list to delete by.
        let _ = writeln!(text, "end\t{}", dirs.len() + files.len());
        text
    }

    /// What `text` says, if it is a whole mark and every path in it is one
    /// below the folder: a list to delete by is not to reach outside it,
    /// whoever wrote it.
    fn read(text: &str) -> Option<Left> {
        let below = |rel: &str| {
            let path = Path::new(rel);
            let inside = path.components().all(|c| matches!(c, std::path::Component::Normal(_)));
            (!rel.is_empty() && inside).then(|| path.to_path_buf())
        };
        let mut lines = text.lines();
        if lines.next()? != MOVING_HEAD {
            return None;
        }
        let from = lines.next()?.strip_prefix("from\t")?.to_string();
        let (mut dirs, mut files) = (Vec::new(), Vec::new());
        while let Some(line) = lines.next() {
            match line.split_once('\t')? {
                ("d", rel) => dirs.push(below(rel)?),
                ("f", rel) => files.push(below(rel)?),
                ("end", count) => {
                    let whole = count.parse() == Ok(dirs.len() + files.len()) && lines.next().is_none() && text.ends_with('\n');
                    return whole.then_some(Left { from, dirs, files });
                }
                _ => return None,
            }
        }
        None
    }
}

/// The mark of a move, held open: by the move that copies, for as long as
/// it does, and by the one that clears away what another left. Nobody else
/// can write to it meanwhile, which is how a move under way is told from
/// one that was cut short. Deleting it is not shut out: whoever holds it
/// takes it away while still holding it, so that at no moment a folder
/// carries a mark that nobody holds and that is not true of it.
struct Mark {
    path: PathBuf,
    file: std::fs::File,
}

impl Mark {
    fn options() -> std::fs::OpenOptions {
        let mut opts = std::fs::OpenOptions::new();
        opts.read(true).write(true);
        #[cfg(windows)]
        {
            use std::os::windows::fs::OpenOptionsExt;
            // FILE_SHARE_READ and FILE_SHARE_DELETE, not FILE_SHARE_WRITE.
            opts.share_mode(1 | 4);
        }
        opts
    }

    /// The error for a folder another move is at work in.
    fn taken(to: &Path) -> anyhow::Error {
        anyhow!("another move is copying into {}", to.display())
    }

    /// Marks `to`, which is empty, as what the move from `from` copies
    /// these folders and files into. On the disk before the first of them
    /// is: what is there after a power cut is on the list.
    fn begin(from: &Path, to: &Path, dirs: &[PathBuf], files: &[(PathBuf, u64)]) -> Result<Mark> {
        use std::io::Write;
        let path = to.join(MOVING);
        let file = Self::options().create_new(true).open(&path).map_err(|e| match e.kind() {
            // Not there a moment ago: another move has just begun here.
            std::io::ErrorKind::AlreadyExists => Self::taken(to),
            _ => anyhow::Error::new(e).context(format!("cannot write {}", path.display())),
        })?;
        let mut mark = Mark { path, file };
        // Asked again now that the mark is there, which keeps the folder
        // from being taken away: since it was found empty, listing the game
        // took its time, and another move may have put its game here by a
        // rename meanwhile. That game is not to be copied into.
        if std::fs::read_dir(to).is_ok_and(|entries| entries.count() > 1) {
            let _ = mark.remove();
            bail!("{} already exists and is not empty", to.display());
        }
        let text = Left::text(from, dirs, files);
        if let Err(e) = mark.file.write_all(text.as_bytes()).and_then(|_| mark.file.sync_all()) {
            let _ = mark.remove();
            return Err(e).with_context(|| format!("cannot write {}", mark.path.display()));
        }
        Ok(mark)
    }

    /// Takes hold of the mark a move left in `to`, with what it says, if
    /// that can be read. Not to be had while that move is still copying.
    fn take(to: &Path) -> Result<(Mark, Option<Left>)> {
        use std::io::Read;
        let path = to.join(MOVING);
        // Waited for a moment: the window that looks whether the mark is
        // held has it open as it looks.
        let mut file = crate::fsx::patiently("opening", &path, || Self::options().open(&path)).map_err(|e| match failure::of_io(&e) {
            Some(Cause::InUse) => Self::taken(to),
            // There a moment ago, and taken away while it was waited for:
            // by a move that cleared the folder for itself, or ended.
            _ if e.kind() == std::io::ErrorKind::NotFound => Self::taken(to),
            _ => anyhow::Error::new(e).context(format!("cannot open {}", path.display())),
        })?;
        let mut text = String::new();
        let left = file.read_to_string(&mut text).ok().and_then(|_| Left::read(&text));
        Ok((Mark { path, file }, left))
    }

    /// Takes the mark away. It is let go of when `self` is dropped: on a
    /// disk where a file that is open goes only then, it goes then.
    fn remove(&self) -> std::io::Result<()> {
        crate::fsx::patiently("removing", &self.path, || std::fs::remove_file(&self.path))
    }
}

/// Clears away what a move that was cut short left in `to`, so that the
/// folder is empty for the next: the folders and files its mark lists, and
/// the mark last, so that a clearing that is cut short itself, or meets a
/// file it cannot delete, leaves a folder that is still known for what it
/// is. Nothing is deleted from a folder that holds anything the mark does
/// not list, or whose mark cannot be read: that was put there since by
/// someone else (the folder was taken into use for other things, another
/// launcher went on with the half copy), and the folder is refused as any
/// other that is not empty.
fn make_way(to: &Path) -> Result<()> {
    let (mark, left) = Mark::take(to)?;
    let full = || anyhow!("{} already exists and is not empty", to.display());
    // What is there now. A link among it is nothing a move put there.
    let Ok((dirs, mut files)) = list_files(to) else {
        return Err(full());
    };
    files.retain(|(rel, _)| !rel.as_os_str().eq_ignore_ascii_case(MOVING));
    let Some(left) = left else {
        // A mark and nothing else: a move that got no further than that.
        if dirs.is_empty() && files.is_empty() {
            return mark.remove().with_context(|| format!("cannot remove {}", mark.path.display()));
        }
        crate::note!("{} carries the mark of a move, which does not say what that move put there: nothing is removed", to.display());
        return Err(full());
    };
    // Windows takes `Data` and `data` for one name.
    let key = |rel: &PathBuf| rel.to_string_lossy().replace('/', "\\").to_lowercase();
    let listed = |of: &[PathBuf]| of.iter().map(key).collect::<HashSet<String>>();
    let (listed_dirs, listed_files) = (listed(&left.dirs), listed(&left.files));
    let other = (dirs.iter().find(|rel| !listed_dirs.contains(&key(rel)))).or_else(|| files.iter().map(|(rel, _)| rel).find(|rel| !listed_files.contains(&key(rel))));
    if let Some(other) = other {
        crate::note!(
            "{} holds what a move from {} left unfinished, and what that move did not put there ({}): nothing is removed",
            to.display(),
            left.from,
            other.display()
        );
        return Err(full());
    }
    crate::note!("{} holds what a move from {} that was cut short left there: removed first", to.display(), left.from);
    let kept = remove_listed(to, &dirs, files.iter().map(|(rel, _)| rel));
    if kept > 0 {
        return Err(failure::marked(
            Cause::InUse,
            format!("cannot remove what an unfinished move left in {}: {} of {} files are in use", to.display(), kept, files.len()),
        ));
    }
    mark.remove().with_context(|| format!("cannot remove {}", mark.path.display()))
}

/// Delete the files and folders listed below `root`, one by one, so that a
/// file that will not go costs that file and not the rest of the folder.
/// `root` itself stays. Returns how many files stayed.
fn remove_listed<'a>(root: &Path, dirs: &[PathBuf], files: impl Iterator<Item = &'a PathBuf>) -> usize {
    let gone = |res: std::io::Result<()>| res.err().is_none_or(|e| e.kind() == std::io::ErrorKind::NotFound);
    let held: Vec<PathBuf> = files.map(|rel| root.join(rel)).filter(|path| !gone(std::fs::remove_file(path))).collect();
    // A file that was just read or written for the copy may be held for a
    // moment by whatever looks at such files (a virus scanner): waited for,
    // until the first that stays held. The rest of them get one more try.
    let mut patient = true;
    let mut kept = 0;
    for path in &held {
        let again = || std::fs::remove_file(path);
        if !gone(if patient { crate::fsx::patiently("deleting", path, again) } else { again() }) {
            patient = false;
            kept += 1;
        }
    }
    // Deepest folders first; only empty ones go.
    let mut dirs: Vec<&PathBuf> = dirs.iter().collect();
    dirs.sort_by_key(|d| std::cmp::Reverse(d.components().count()));
    for dir in dirs {
        let _ = std::fs::remove_dir(root.join(dir));
    }
    kept
}

/// Delete what was copied from `from`: the files and folders listed there
/// before the copy, and the folder itself if nothing is left in it.
/// Returns how many files stayed.
fn remove_original(from: &Path, dirs: &[PathBuf], files: &[(PathBuf, u64)]) -> usize {
    let kept = remove_listed(from, dirs, files.iter().map(|(rel, _)| rel));
    let _ = std::fs::remove_dir(from);
    kept
}

/// Puts the launcher's record of the game at the end of the files a move
/// copies: a copy that is not whole is then never taken for an installed
/// game, whoever finds it.
fn record_last(files: &mut [(PathBuf, u64)]) {
    let record = Path::new(META_DIR).join("state.json");
    files.sort_by_key(|(rel, _)| *rel == record);
}

/// `moved` is called once the game is whole at `to`, before what is left
/// of it at `from` is deleted: from then on `to` is where it lives.
fn move_install(task: &GameTask, from: &Path, to: &Path, grant: &Path, moved: &dyn Fn()) -> Result<Outcome> {
    if !from.is_dir() {
        bail!("{} does not exist", from.display());
    }
    if overlapping(from, to) {
        bail!("the new folder must be outside the current one, and the current one outside it");
    }
    // The game's own folder is nothing a move left unfinished, whatever
    // it was before it was located and taken for the game: the mark does
    // not travel with it.
    let _ = std::fs::remove_file(from.join(MOVING));
    if left_by_a_move(to) {
        make_way(to)?;
    }
    if to.exists() && (!to.is_dir() || std::fs::read_dir(to)?.next().is_some()) {
        bail!("{} already exists and is not empty", to.display());
    }
    // Creates the folder, asking for administrator rights where needed.
    crate::access::ensure_writable(to, grant)?;

    // On the same drive a rename moves everything at once. It needs the
    // target not to exist, so the folder just created is taken away again.
    if same_volume(from, to) {
        std::fs::remove_dir(to)?;
        // Tried for a couple of seconds: a file in the folder that another
        // program has open for a moment (a virus scanner) is in the way of
        // the rename, and what would follow is a copy of the whole game on
        // one disk.
        if crate::fsx::patiently("moving", from, || std::fs::rename(from, to)).is_ok() {
            moved();
            return Ok(Outcome::Completed);
        }
        // Not to be renamed after all (something in it is in use, or the
        // folder above the target is not ours to write in): copied, then,
        // into the folder as it was made.
        crate::access::ensure_writable(to, grant)?;
    }

    // Copy, check, then delete the original.
    let (dirs, mut files) = list_files(from).inspect_err(|_| {
        // Nothing has been copied: the empty folder made for it goes again.
        let _ = std::fs::remove_dir(to);
    })?;
    // A mark that could not be taken off the game's own folder above stays
    // where it is: its name is the one this move's own mark goes by.
    files.retain(|(rel, _)| !rel.as_os_str().eq_ignore_ascii_case(MOVING));
    // The launcher's record of the game is copied last: a copy that is
    // not whole is then never taken for an installed game, whoever finds it.
    record_last(&mut files);
    let total: u64 = files.iter().map(|f| f.1).sum();
    if let Some(free) = util::disk_free(to.parent().unwrap_or(to)) {
        if free < total {
            return Err(failure::no_space(total, free));
        }
    }
    // Held from here to the end of the copy, or of taking it away again.
    let mark = Mark::begin(from, to, &dirs, &files).inspect_err(|_| {
        let _ = std::fs::remove_dir(to);
    })?;
    task.progress.total_bytes.store(total, Ordering::Relaxed);
    task.set_phase(Phase::Downloading);
    let copy = || -> Result<Outcome> {
        // Folders first, so empty ones come along too.
        for rel in &dirs {
            std::fs::create_dir_all(to.join(rel))?;
        }
        for (rel, size) in &files {
            let target = to.join(rel);
            if copy_file(task, &from.join(rel), &target)? == Outcome::Cancelled {
                return Ok(Outcome::Cancelled);
            }
            if std::fs::metadata(&target)?.len() != *size {
                bail!("{} was not copied completely", rel.display());
            }
        }
        // Whole: no longer what a move left unfinished.
        mark.remove().with_context(|| format!("cannot remove {}", mark.path.display()))?;
        Ok(Outcome::Completed)
    };
    // The speed shown is sampled here once a second while the copy runs.
    let outcome = std::thread::scope(|scope| {
        let sampler = scope.spawn(|| {
            let mut last = 0u64;
            // The time left is worked out from a longer stretch than the
            // speed on show, as a download's is.
            let mut pace = engine::Pace::default();
            while task.phase() == Phase::Downloading {
                std::thread::sleep(std::time::Duration::from_secs(1));
                let done = task.progress.done_bytes.load(Ordering::Relaxed);
                task.progress.speed.store(done - last, Ordering::Relaxed);
                task.progress.disk_speed.store(done - last, Ordering::Relaxed);
                if task.is_paused() {
                    pace.clear();
                    task.progress.pace.store(0, Ordering::Relaxed);
                } else {
                    task.progress.pace.store(pace.sample(std::time::Instant::now(), done), Ordering::Relaxed);
                }
                last = done;
            }
        });
        let outcome = copy();
        task.set_phase(Phase::Finalizing);
        let _ = sampler.join();
        outcome
    });
    match outcome {
        Ok(Outcome::Completed) => {
            drop(mark);
            // The copy is complete and checked: the game is at `to` from
            // here on, and said to be before the original goes, which takes
            // a while and may be cut short.
            moved();
            // Asked once more, now that both exist: deleting the original
            // must not be deleting the copy.
            if !overlapping(from, to) {
                // A file that cannot be deleted is left behind rather than
                // failing the move, and said to have been.
                let kept = remove_original(from, &dirs, &files);
                if from.exists() {
                    crate::note!("{} is not gone: {} of its {} files could not be deleted", from.display(), kept, files.len());
                    *task.left_behind.lock() = Some(from.to_path_buf());
                }
            }
            Ok(Outcome::Completed)
        }
        other => {
            // What this move put there is taken away again, and the mark
            // after it: if the launcher is closed before that is done, or a
            // file will not go, the folder is still known for what it is,
            // and the next move to it clears the rest (see `make_way`).
            let kept = remove_listed(to, &dirs, files.iter().map(|(rel, _)| rel));
            if kept == 0 {
                let _ = mark.remove();
                drop(mark);
                let _ = std::fs::remove_dir(to);
            } else {
                crate::note!("{} of the {} files copied to {} could not be removed again: they stay there, marked, for the next move to clear", kept, files.len(), to.display());
            }
            other
        }
    }
}

/// Move the installation in `from` to `to` and record the result on `task`.
/// Returns whether the game now lives in `to`. Blocking; run it off the UI
/// and async threads. `exe`: the game's program, where it is known: a game
/// that is running is not moved (see `game_in_use`).
pub fn run_move(task: &Arc<GameTask>, from: &Path, to: &Path, grant: &Path, exe: Option<&str>, moved: &dyn Fn()) -> bool {
    task.set_phase(Phase::Preparing);
    let what = format!("move of {} from {} to {}", task.game_id, from.display(), to.display());
    crate::note!("{} begun", what);
    // Asked first: a folder with a program that runs in it is not renamed
    // by Windows, and copying a hundred gigabytes instead would end with
    // the files the game holds left behind.
    let free = exe.map_or(Ok(()), |exe| game_in_use(from, exe));
    match free.and_then(|()| move_install(task, from, to, grant, moved)) {
        Ok(Outcome::Completed) => {
            crate::note!("{} done", what);
            task.set_phase(Phase::Done);
            true
        }
        Ok(Outcome::Cancelled) => {
            crate::note!("{} stopped", what);
            task.set_phase(Phase::Cancelled);
            false
        }
        Err(e) => {
            crate::note!("{} failed: {:#}", what, e);
            task.fail(&e);
            false
        }
    }
}

/// `hoyomi move-folder <from> <to>`: the move a game goes through, on any
/// two folders (for testing; the launcher's settings are not touched).
pub fn move_cli(args: &[String]) -> Result<()> {
    let [from, to] = args else {
        bail!("{}", crate::cli::usage("move-folder"));
    };
    let task = GameTask::new(TaskKind::Move, String::new(), String::new());
    let (from, to) = (PathBuf::from(from), PathBuf::from(to));
    let watcher = task.clone();
    // HOYOMI_DEBUG_CANCEL_AT=<bytes>: cancel once that much has been copied.
    let cancel_at: Option<u64> = std::env::var("HOYOMI_DEBUG_CANCEL_AT").ok().and_then(|v| v.parse().ok());
    let printer = std::thread::spawn(move || {
        while !watcher.phase().is_final() {
            // As the tray icon does for a move begun in the window.
            crate::awake::keep(crate::awake::at_work(watcher.phase(), watcher.is_paused()));
            std::thread::sleep(std::time::Duration::from_millis(50));
            let done = watcher.progress.done_bytes.load(Ordering::Relaxed);
            if cancel_at.is_some_and(|at| done >= at) {
                watcher.cancel();
            }
        }
        crate::awake::keep(false);
    });
    let moved = run_move(&task, &from, &to, &to, None, &|| {});
    let _ = printer.join();
    let copied = task.progress.total_bytes.load(Ordering::Relaxed);
    match task.phase() {
        Phase::Done if copied == 0 => println!("moved (renamed)"),
        Phase::Done => println!("moved ({} copied)", util::fmt_bytes(copied)),
        Phase::Cancelled => println!("cancelled"),
        _ => bail!("{}", task.error.lock().clone().unwrap_or_default()),
    }
    if let Some(old) = task.left_behind.lock().as_ref() {
        println!("files that could not be deleted are still in {}", old.display());
    }
    debug_assert!(moved || task.phase() != Phase::Done);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sophon::proto::{AssetChunk, AssetProperty, SophonManifestProto};
    use md5::{Digest, Md5};
    use prost::Message;

    const CHUNK: usize = 1000;

    /// A task that does nothing, of the game "x", as `spec` says.
    fn pretend(spec: &str) -> Option<Arc<GameTask>> {
        GameTask::pretend(spec, "x".into(), |_| "4.8.0".to_string())
    }

    #[test]
    fn the_channel_a_game_is_told_it_is_from() {
        // A game converted from another server says the new one's channel and name.
        let global = "[General]\r\nchannel=1\r\ncps=hoyoverse\r\ngame_version=1.0.0\r\nsub_channel=0\r\ngame_biz=hyg_global\r\n";
        assert_eq!(config_ini_as(Some(global), "1.0.0", Source::China, "hyg_cn", true), "[General]\r\nchannel=1\r\ncps=mihoyo\r\ngame_version=1.0.0\r\nsub_channel=1\r\ngame_biz=hyg_cn\r\n");
        assert_eq!(config_ini_as(Some(global), "1.0.0", Source::China, "hyg_cn", false), global);
        let fresh = |source| config_ini(None, "7.3.0", source, "hk4e_cn");
        assert_eq!(fresh(Source::China), "[General]\r\nchannel=1\r\ncps=mihoyo\r\ngame_version=7.3.0\r\nsub_channel=1\r\ngame_biz=hk4e_cn\r\n");
        assert_eq!(fresh(Source::BiliGenshin), "[General]\r\nchannel=14\r\ncps=bilibili\r\ngame_version=7.3.0\r\nsub_channel=0\r\ngame_biz=hk4e_cn\r\n");
        assert!(config_ini(None, "9.2.0", Source::Global, "bh3_global").contains("cps=hoyoverse\r\ngame_version=9.2.0\r\nsub_channel=0\r\n"));
        // A file that is there keeps what it says, but for the version.
        let theirs = "[General]\r\nchannel=1\r\ncps=pcgw\r\ngame_version=7.2.0\r\nsub_channel=1\r\nother=kept\r\n";
        assert_eq!(config_ini(Some(theirs), "7.3.0", Source::China, "hk4e_cn"), theirs.replace("7.2.0", "7.3.0"));
        // Unless the folder becomes a Bilibili edition's.
        assert_eq!(
            config_ini(Some(theirs), "7.3.0", Source::BiliGenshin, "hk4e_cn"),
            "[General]\r\nchannel=14\r\ncps=bilibili\r\ngame_version=7.3.0\r\nsub_channel=0\r\nother=kept\r\n"
        );
        // Lines it lacks are added.
        assert_eq!(config_ini(Some("[General]\nplugin_sdk_version=1"), "1.0", Source::BiliZenless, "nap_cn"), "[General]\r\nplugin_sdk_version=1\r\ngame_version=1.0\r\nchannel=14\r\ncps=bilibili\r\nsub_channel=0\r\n");
    }

    fn hex(d: &[u8]) -> String {
        d.iter().map(|b| format!("{:02x}", b)).collect()
    }

    /// A manifest for `files`, each cut into chunks of `CHUNK` bytes.
    fn manifest(files: &[(&str, &[u8])]) -> LoadedManifest {
        let assets = files
            .iter()
            .map(|(name, data)| AssetProperty {
                asset_name: name.to_string(),
                asset_type: 0,
                asset_size: data.len() as i64,
                asset_hash_md5: hex(&Md5::digest(data)),
                asset_chunks: data
                    .chunks(CHUNK)
                    .enumerate()
                    .map(|(i, part)| AssetChunk {
                        chunk_name: hex(&Md5::digest(part)),
                        chunk_decompressed_hash_md5: hex(&Md5::digest(part)),
                        chunk_on_file_offset: (i * CHUNK) as i64,
                        chunk_size: part.len() as i64,
                        chunk_size_decompressed: part.len() as i64,
                    })
                    .collect(),
            })
            .collect();
        let proto = SophonManifestProto { assets };
        LoadedManifest {
            field: "game".into(),
            source: ChunkSource {
                prefix: "https://example.invalid".into(),
                suffix: String::new(),
                compressed: false,
            },
            raw: proto.encode_to_vec(),
            proto,
        }
    }

    fn bytes(seed: u8, len: usize) -> Vec<u8> {
        (0..len).map(|i| (i as u8).wrapping_mul(31).wrapping_add(seed).wrapping_add((i / 256) as u8)).collect()
    }

    struct Folder(PathBuf);

    impl Folder {
        fn new(name: &str) -> Self {
            let dir = std::env::temp_dir().join(format!("hoyomi-test-{}-{}", name, std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            Folder(dir)
        }
        fn write(&self, rel: &str, data: &[u8]) {
            let path = self.0.join(rel);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, data).unwrap();
        }
    }

    impl Drop for Folder {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn keys_of(m: &LoadedManifest) -> (HashSet<u64>, HashSet<String>) {
        let (mut keys, mut files) = (HashSet::new(), HashSet::new());
        plan::collect_keys(&m.proto, &mut keys, &mut files);
        (keys, files)
    }

    fn plan_for(root: &Path, target: &LoadedManifest, done: &HashSet<u64>, old_files: &HashSet<String>, mode: ScanMode) -> plan::Plan {
        plan_with(root, target, done, old_files, mode, None)
    }

    fn plan_with(
        root: &Path,
        target: &LoadedManifest,
        done: &HashSet<u64>,
        old_files: &HashSet<String>,
        mode: ScanMode,
        verified: Option<&plan::Verified>,
    ) -> plan::Plan {
        plan::build_plan(PlanInput {
            root,
            manifests: std::slice::from_ref(target),
            done,
            old_files,
            staged: &HashSet::new(),
            mode,
            scan: &ScanProgress::default(),
            cancel: &AtomicBool::new(false),
            verified,
            seeks: false,
        })
        .unwrap()
    }

    #[test]
    fn a_scan_does_not_read_again_what_an_earlier_one_found_whole() {
        let dir = Folder::new("verified");
        let (a, b, c) = (bytes(1, 2500), bytes(2, 1800), bytes(3, 900));
        let m = manifest(&[("a.pck", &a), ("b.pck", &b), ("c.pck", &c)]);
        dir.write("a.pck", &a);
        dir.write("b.pck", &b);
        let mut short = c.clone();
        short[10] ^= 1;
        dir.write("c.pck", &short);
        let notes = dir.0.join("verified");
        let (none, no_files) = (HashSet::new(), HashSet::new());
        let scan = |notes: &plan::Verified| plan_with(&dir.0, &m, &none, &no_files, ScanMode::Verify, Some(notes)).chunks.len();
        // Writes other content of the same length, and says whether the
        // time of writing is to stay what it was.
        let overwrite = |rel: &str, data: &[u8], keep_time: bool| {
            let path = dir.0.join(rel);
            let written = std::fs::metadata(&path).unwrap().modified().unwrap();
            std::fs::write(&path, data).unwrap();
            let later = if keep_time { written } else { written + std::time::Duration::from_secs(5) };
            std::fs::File::options().write(true).open(&path).unwrap().set_modified(later).unwrap();
        };
        let mut bad_a = a.clone();
        bad_a[2000] ^= 1;

        // The first scan reads everything: two files whole, one chunk of the third wrong.
        assert_eq!(scan(&plan::Verified::open_at(&notes, 1000, None, |_| false)), 1);

        // Told apart from "read again" by a change that leaves no trace in
        // length or time: a scan that goes by its notes does not see it.
        overwrite("a.pck", &bad_a, true);
        assert_eq!(scan(&plan::Verified::open_at(&notes, 2000, None, |_| false)), 1, "a.pck was not read again");
        // The file that was not whole is read every time: once put right, it is found right.
        overwrite("c.pck", &c, true);
        assert_eq!(scan(&plan::Verified::open_at(&notes, 2000, None, |_| false)), 0);

        // A file written to since is read again.
        overwrite("b.pck", &bytes(9, 1800), false);
        assert_eq!(scan(&plan::Verified::open_at(&notes, 3000, None, |_| false)), 2, "both chunks of b.pck");
        // So is everything once the computer has gone down since the notes were begun...
        assert_eq!(scan(&plan::Verified::open_at(&notes, 4000, None, |since| since == 1000)), 3, "and the one of a.pck");
        // ... which begins them anew.
        overwrite("a.pck", &a, true);
        overwrite("b.pck", &b, true);
        assert_eq!(scan(&plan::Verified::open_at(&notes, 5000, None, |since| since < 4000)), 0);
        // Without notes, as ever.
        overwrite("a.pck", &bad_a, true);
        assert_eq!(plan_for(&dir.0, &m, &none, &no_files, ScanMode::Verify).chunks.len(), 1);

        // Notes cut off in the middle of a record lose that record only.
        overwrite("a.pck", &a, false);
        assert_eq!(scan(&plan::Verified::open_at(&notes, 6000, None, |_| false)), 0);
        let whole = std::fs::read(&notes).unwrap();
        assert_eq!(whole.len() % 24, 0);
        std::fs::write(&notes, &whole[..whole.len() - 7]).unwrap();
        overwrite("b.pck", &bytes(9, 1800), true);
        let after = scan(&plan::Verified::open_at(&notes, 6000, None, |_| false));
        assert!(after == 0 || after == 2, "b.pck is gone by, or read again, whichever record was cut");
        assert_eq!(std::fs::read(&notes).unwrap().len() % 24, 0);
    }

    #[test]
    fn a_repair_goes_by_its_notes_for_six_hours_from_when_it_last_went_on() {
        let dir = Folder::new("verified-age");
        let (a, b) = (bytes(1, 2500), bytes(2, 1800));
        let m = manifest(&[("a.pck", &a), ("b.pck", &b)]);
        dir.write("a.pck", &a);
        dir.write("b.pck", &b);
        let notes = dir.0.join("verified");
        let (none, no_files) = (HashSet::new(), HashSet::new());
        let scan = |notes: &plan::Verified| plan_with(&dir.0, &m, &none, &no_files, ScanMode::Verify, Some(notes)).chunks.len();
        let open = |now: i64, max_age: Option<i64>| plan::Verified::open_at(&notes, now, max_age, |_| false);
        const HOUR: i64 = 3600;
        let limit = Some(REPAIR_NOTES_SECS);
        assert_eq!(REPAIR_NOTES_SECS, 6 * HOUR);

        // A repair reads both files and finds them whole; it is stopped
        // before it is done, so the notes stay.
        assert_eq!(scan(&open(1000, limit)), 0);
        // Damage that leaves no trace in length or time.
        let mut bad = a.clone();
        bad[2000] ^= 1;
        let written = std::fs::metadata(dir.0.join("a.pck")).unwrap().modified().unwrap();
        dir.write("a.pck", &bad);
        std::fs::File::options().write(true).open(dir.0.join("a.pck")).unwrap().set_modified(written).unwrap();

        // Gone on with five hours later, and five hours after that, to the
        // last second of six: what was read is not read again, though the
        // first of it was read sixteen hours before. The six hours run
        // from when the repair last went on, not from when it first began.
        assert_eq!(scan(&open(1000 + 5 * HOUR, limit)), 0);
        assert_eq!(scan(&open(1000 + 10 * HOUR, limit)), 0);
        let last = 1000 + 16 * HOUR;
        assert_eq!(scan(&open(last, limit)), 0);
        // An install that reads the files goes by notes however old, and
        // makes them no younger for a repair.
        assert_eq!(scan(&open(last + 90 * 24 * HOUR, None)), 0);
        assert_eq!(scan(&open(last + 6 * HOUR, limit)), 0, "the last second");
        // A repair asked for more than six hours after the last reads
        // everything, and finds it.
        let begun = last + 12 * HOUR + 1;
        assert_eq!(scan(&open(begun, limit)), 1, "the damaged chunk of a.pck");
        // That began the notes anew: b.pck, whole, is in them as of now.
        dir.write("a.pck", &a);
        let mut bad_b = b.clone();
        bad_b[100] ^= 1;
        let written = std::fs::metadata(dir.0.join("b.pck")).unwrap().modified().unwrap();
        dir.write("b.pck", &bad_b);
        std::fs::File::options().write(true).open(dir.0.join("b.pck")).unwrap().set_modified(written).unwrap();
        assert_eq!(scan(&open(begun + 60, limit)), 0, "a.pck is read and found right, b.pck gone by");
        // A clock set back to before the notes were last gone on with: as
        // good as too old.
        assert_eq!(scan(&open(begun - 60, limit)), 1, "the damaged chunk of b.pck");
        assert_eq!(scan(&open(begun - 60, None)), 1, "which no notes vouch for any more");

        // Whether the computer has gone down is asked of the time the
        // notes were last gone on with by a repair, each time: a crash
        // between two sittings is not missed for the time having moved on.
        dir.write("b.pck", &b);
        let asked = std::cell::Cell::new(0);
        let open_asking = |now: i64, max_age: Option<i64>, down_since: i64| {
            plan::Verified::open_at(&notes, now, max_age, |since| {
                asked.set(since);
                since <= down_since
            })
        };
        assert_eq!(scan(&open_asking(begun, limit, 0)), 0);
        assert_eq!(asked.get(), begun - 60);
        open_asking(begun + HOUR, None, 0);
        assert_eq!(asked.get(), begun, "gone on with by the repair an hour before");
        open_asking(begun + 2 * HOUR, limit, 0);
        assert_eq!(asked.get(), begun, "left as it was by a scan that holds the notes to no age");
        // Down at some time after that sitting began: nothing in them counts.
        let written_a = std::fs::metadata(dir.0.join("a.pck")).unwrap().modified().unwrap();
        dir.write("a.pck", &bad);
        std::fs::File::options().write(true).open(dir.0.join("a.pck")).unwrap().set_modified(written_a).unwrap();
        assert_eq!(scan(&open_asking(begun + 3 * HOUR, limit, begun + 2 * HOUR)), 1, "read again, and the damage found");
    }

    #[test]
    fn a_hard_disk_is_read_by_fewer_hands_and_found_the_same() {
        let dir = Folder::new("verified-seeks");
        // More files than there are hands either way, one of them damaged
        // and one missing.
        let contents: Vec<(String, Vec<u8>)> = (0..40u8).map(|i| (format!("data/{:02}.pck", i), bytes(i, 1500 + i as usize * 37))).collect();
        let files: Vec<(&str, &[u8])> = contents.iter().map(|(name, data)| (name.as_str(), data.as_slice())).collect();
        let m = manifest(&files);
        for (name, data) in &files {
            dir.write(name, data);
        }
        let mut bad = contents[7].1.clone();
        bad[1200] ^= 1;
        dir.write("data/07.pck", &bad);
        std::fs::remove_file(dir.0.join("data/23.pck")).unwrap();
        let (none, no_files, scan) = (HashSet::new(), HashSet::new(), ScanProgress::default());
        let read = |seeks: bool| {
            let plan = plan::build_plan(PlanInput {
                root: &dir.0,
                manifests: std::slice::from_ref(&m),
                done: &none,
                old_files: &no_files,
                staged: &HashSet::new(),
                mode: ScanMode::Verify,
                scan: &scan,
                cancel: &AtomicBool::new(false),
                verified: None,
                seeks,
            })
            .unwrap();
            assert_eq!(scan.done.load(Ordering::Relaxed), scan.total.load(Ordering::Relaxed), "every file was gone through");
            let mut wanted: Vec<(PathBuf, u64)> = plan.chunks.iter().flat_map(|c| c.targets.iter().map(|t| (plan.files[t.file as usize].path.clone(), t.offset))).collect();
            wanted.sort();
            (wanted, plan.known.len())
        };
        let (any_disk, hard_disk) = (read(false), read(true));
        assert_eq!(any_disk, hard_disk);
        // The damaged chunk of one file, and all three of the missing one.
        let missing = dir.0.join("data/23.pck");
        assert_eq!(hard_disk.0, [(dir.0.join("data/07.pck"), 1000), (missing.clone(), 0), (missing.clone(), 1000), (missing, 2000)]);
    }

    #[test]
    fn a_file_copied_from_another_server_is_not_read_again_by_the_scan_that_follows() {
        let dir = Folder::new("copied-then-scanned");
        let (donor, root) = (dir.0.join("donor"), dir.0.join("game"));
        let (a, b) = (bytes(1, 2500), bytes(2, 1800));
        let m = manifest(&[("a.pck", &a), ("b.pck", &b)]);
        // Another server has both files; the folder located has one, and
        // is read because nothing is on record about it.
        write_install_for_test(&donor, "1.0", &m.proto);
        dir.write("donor/a.pck", &a);
        dir.write("donor/b.pck", &b);
        dir.write("game/b.pck", &b);
        let notes_at = root.join("verified");
        let (scan, cancel) = (ScanProgress::default(), AtomicBool::new(false));
        let mut done = HashSet::new();
        let notes = plan::Verified::open_at(&notes_at, 1000, None, |_| false);
        let manifests = std::slice::from_ref(&m);
        let reused = crate::reuse::copy_shared(&root, manifests, std::slice::from_ref(&donor), &mut done, false, None, Some(&notes), false, &scan, &cancel).unwrap();
        assert_eq!((reused.files, reused.bytes), (1, a.len() as u64));
        drop(notes);

        // Told apart from "read" by damage that leaves no trace in length
        // or time, done to both files behind the launcher's back.
        for (name, data) in [("game/a.pck", &a), ("game/b.pck", &b)] {
            let path = dir.0.join(name);
            let written = std::fs::metadata(&path).unwrap().modified().unwrap();
            let mut bad = data.clone();
            bad[10] ^= 1;
            std::fs::write(&path, &bad).unwrap();
            std::fs::File::options().write(true).open(&path).unwrap().set_modified(written).unwrap();
        }
        let notes = plan::Verified::open_at(&notes_at, 1001, None, |_| false);
        let plan = plan_with(&root, &m, &HashSet::new(), &HashSet::new(), ScanMode::Verify, Some(&notes));
        // b.pck was there before and is read; a.pck was hashed as it was
        // copied a moment ago, and is not read a second time.
        assert_eq!(plan.chunks.len(), 1);
        assert_eq!(plan.files[0].path, root.join("b.pck"));
    }

    #[test]
    fn a_lost_write_is_put_on_record_in_the_folder_where_it_takes_it() {
        let dir = Folder::new("in-doubt");
        let notes = dir.0.join(META_DIR).join(VERIFIED);
        // No record at all: nothing to write the doubt into.
        assert!(put_in_doubt(&dir.0).is_err());
        // An update under way that goes by its journal, and notes of an
        // earlier scan: the files are to be read, and the notes are gone.
        let mut under_way = state("1.0", Some("2.0"));
        under_way.journal_complete = true;
        under_way.save(&dir.0).unwrap();
        std::fs::write(&notes, b"what an earlier scan found whole").unwrap();
        put_in_doubt(&dir.0).unwrap();
        let after = InstallState::load(&dir.0).unwrap();
        assert!(after.needs_verify && !after.journal_complete && after.in_progress.as_deref() == Some("2.0"));
        assert!(!notes.exists());
        assert_eq!(trust(TaskKind::Update, &after, "2.0", false, true, false, false).mode, ScanMode::Verify);
        // Again, with no notes there: nothing to complain of.
        put_in_doubt(&dir.0).unwrap();
        // Nothing under way: the record stays as it is.
        state("1.0", None).save(&dir.0).unwrap();
        put_in_doubt(&dir.0).unwrap();
        assert!(!InstallState::load(&dir.0).unwrap().needs_verify);
        // A folder that is not there, as on a drive that is gone.
        assert!(put_in_doubt(&dir.0.join("gone")).is_err());
        assert!(forget_notes(&dir.0.join("gone")).is_ok(), "no notes to go by is all that is asked");
    }

    fn state(tag: &str, in_progress: Option<&str>) -> InstallState {
        InstallState {
            tag: tag.into(),
            fields: if tag.is_empty() { Vec::new() } else { vec!["game".into()] },
            in_progress: in_progress.map(String::from),
            ..Default::default()
        }
    }

    #[test]
    fn what_a_task_may_take_for_granted() {
        use ScanMode::*;
        let mode = |kind, s: &InstallState, foreign, journal, crashed| {
            let t = trust(kind, s, "2.0", foreign, journal, crashed, false);
            (t.mode, t.journal_only)
        };
        let update = TaskKind::Update;
        // An installed version and nothing under way: its manifests.
        assert_eq!(mode(update, &state("1.0", None), false, false, false), (Fast, false));
        // Nothing at all: a first install.
        assert_eq!(mode(TaskKind::Install, &state("", None), false, false, false), (Fast, false));
        // Somebody else's install.
        assert_eq!(mode(TaskKind::Install, &state("", None), true, false, false), (Verify, false));
        assert_eq!(mode(TaskKind::Repair, &state("2.0", None), false, false, false), (Verify, false));
        assert_eq!(mode(TaskKind::Preload, &state("1.0", None), false, false, false), (Stage, false));

        // Resuming: the journal, and only the journal.
        let mut resumed = state("1.0", Some("2.0"));
        resumed.journal_complete = true;
        assert_eq!(mode(update, &resumed, false, true, false), (Fast, true));
        // ... unless it is gone, or the computer went down while it was written.
        assert_eq!(mode(update, &resumed, false, false, false), (Verify, false));
        assert_eq!(mode(update, &resumed, false, true, true), (Verify, false));
        // An update begun by an earlier launcher version left no such journal.
        assert_eq!(mode(update, &state("1.0", Some("2.0")), false, true, false), (Verify, false));
        // A first install begun by one did: there was nothing else to go by.
        assert_eq!(mode(TaskKind::Install, &state("", Some("2.0")), false, true, false), (Fast, true));

        // Left unfinished for another version: read the files, most are still good.
        let mut other = state("", Some("1.9"));
        other.journal_complete = true;
        assert_eq!(mode(TaskKind::Install, &other, false, false, false), (Verify, false));
        // A scan that was cut short.
        let mut cut = resumed.clone();
        cut.needs_verify = true;
        assert_eq!(mode(update, &cut, false, true, false), (Verify, false));

        // The drive went from under a download, and the folder could not
        // be made to say so: neither its journal nor the installed
        // version's manifests are gone by, whatever the record says.
        let doubted = |kind, s: &InstallState| {
            let t = trust(kind, s, "2.0", false, true, false, true);
            (t.mode, t.journal_only)
        };
        assert_eq!(doubted(update, &resumed), (Verify, false));
        assert_eq!(doubted(TaskKind::Install, &state("", Some("2.0"))), (Verify, false));
        assert_eq!(doubted(update, &state("1.0", None)), (Verify, false));
        assert_eq!(doubted(TaskKind::Repair, &state("2.0", None)), (Verify, false));
        // A pre-download writes into no file of the game.
        assert_eq!(doubted(TaskKind::Preload, &state("1.0", None)), (Stage, false));

        // The doubt outlived what it was about: the unfinished install was
        // discarded, and the folder holds no record, no journal and no
        // game. An install there is a first one, on record before anything
        // is copied or downloaded, and goes by nothing it finds.
        assert!(nothing_to_doubt(false, false, false));
        assert_eq!(mode(TaskKind::Install, &InstallState::default(), false, false, false), (Fast, false));
        // Anything of those three is something a task might go by.
        for (recorded, journal, has_exe) in [(true, false, false), (false, true, false), (false, false, true), (true, true, true)] {
            assert!(!nothing_to_doubt(recorded, journal, has_exe), "{} {} {}", recorded, journal, has_exe);
        }
    }

    /// The case behind `journal_complete`: a file of the installed version
    /// has gone missing, the update makes it anew at full length (zeros), and
    /// is stopped before the data arrives.
    #[test]
    fn a_file_made_but_not_filled_is_not_taken_for_whole() {
        let dir = Folder::new("holes");
        let (a, b) = (bytes(1, 3500), bytes(2, 2500));
        let old = manifest(&[("data/a.bin", &a), ("data/b.bin", &b)]);
        // The new version changes the end of b only.
        let mut b2 = b.clone();
        b2[2200] ^= 0xff;
        let new = manifest(&[("data/a.bin", &a), ("data/b.bin", &b2)]);
        dir.write("data/b.bin", &b);
        // a.bin is missing.
        let (installed, old_files) = keys_of(&old);

        // First plan of the update: the installed manifest counts.
        let first = plan_for(&dir.0, &new, &installed, &old_files, ScanMode::Fast);
        assert_eq!(first.chunks.len(), 4 + 1, "all of a, and the changed chunk of b");
        assert_eq!(first.known.len(), 2, "the two unchanged chunks of b");

        // The download makes a.bin at full length and is stopped right there.
        dir.write("data/a.bin", &vec![0u8; a.len()]);

        // Resumed on the journal alone, a is still to be fetched...
        let journal = dir.0.join("journal.bin");
        write_journal(&journal, &first.known).unwrap();
        let done = engine::read_journal(&journal);
        assert_eq!(done.len(), 2);
        let resumed = plan_for(&dir.0, &new, &done, &old_files, ScanMode::Fast);
        assert_eq!(resumed.chunks.len(), 5);
        // ... which going by the installed manifest again would have missed.
        let naive = plan_for(&dir.0, &new, &installed, &old_files, ScanMode::Fast);
        assert_eq!(naive.chunks.len(), 1);

        // Reading the files finds the same as the journal says.
        let verified = plan_for(&dir.0, &new, &HashSet::new(), &old_files, ScanMode::Verify);
        assert_eq!(verified.chunks.len(), 5);
        let mut known = verified.known.clone();
        known.sort();
        let mut journaled: Vec<u64> = done.into_iter().collect();
        journaled.sort();
        assert_eq!(known, journaled);
    }

    #[test]
    fn only_a_pre_download_leaves_the_game_to_be_played() {
        use Phase::*;
        let all = [Preparing, Scanning, Reusing, Downloading, Finalizing, Done, Failed, Cancelled];
        for phase in all {
            // Under way, paused (which is no phase of its own) or failed: the game can be started.
            assert!(!in_the_way_of_play(TaskKind::Preload, phase), "{:?}", phase);
            for kind in [TaskKind::Install, TaskKind::Update, TaskKind::Repair, TaskKind::Move] {
                assert_eq!(in_the_way_of_play(kind, phase), !phase.is_final(), "{:?} {:?}", kind, phase);
            }
        }
        // As the tasks themselves answer.
        let preload = pretend("preload:paused:40").unwrap();
        assert!(preload.is_paused() && preload.phase() == Downloading && !preload.in_the_way_of_play());
        let update = pretend("update:paused:40").unwrap();
        assert!(update.in_the_way_of_play());
        let failed = pretend("update:failed:space").unwrap();
        assert!(!failed.in_the_way_of_play());
    }

    #[test]
    fn a_task_that_fails_keeps_what_was_said_and_why() {
        let failed = |why: &str| pretend(&format!("install:failed:{}", why)).unwrap();
        let space = failed("space");
        assert_eq!(space.phase(), Phase::Failed);
        assert!(matches!(*space.cause.lock(), Some(Cause::NoSpace(Some((need, free)))) if need > free));
        assert!(space.error.lock().as_deref().unwrap().starts_with("not enough disk space: "));
        assert_eq!(*failed("busy").cause.lock(), Some(Cause::Busy));
        assert_eq!(*failed("taken").cause.lock(), Some(Cause::Taken));
        assert_eq!(*pretend("update:failed:taken").unwrap().cause.lock(), Some(Cause::Busy), "its folder is its own");
        assert_eq!(*failed("declined").cause.lock(), Some(Cause::Declined));
        assert_eq!(*failed("offline").cause.lock(), Some(Cause::Offline));
        assert_eq!(failed("offline").error.lock().as_deref(), Some("failed to query the Sophon build: no connection (simulated)"));
        #[cfg(windows)]
        {
            assert_eq!(*failed("full").cause.lock(), Some(Cause::NoSpace(None)));
            assert_eq!(*failed("inuse").cause.lock(), Some(Cause::InUse));
            assert_eq!(*failed("denied").cause.lock(), Some(Cause::Denied));
            // What Windows said stays to be read under the advice.
            let text = failed("inuse").error.lock().clone().unwrap();
            assert!(text.starts_with("cannot write D:\\Games\\") && text.contains("os error 32"), "{}", text);
        }
        let other = failed("other");
        assert_eq!(*other.cause.lock(), None);
        assert!(other.error.lock().as_deref().unwrap().contains("HTTP 500"));
    }

    #[test]
    fn a_small_mark_shows_how_far_the_phase_has_got() {
        let at = |spec: &str| pretend(spec).unwrap().fraction();
        assert_eq!(at("install:preparing"), None);
        assert_eq!(at("install:finalizing"), None);
        assert_eq!(at("install:failed:space"), None);
        let near = |got: Option<f32>, want: f32| got.is_some_and(|g| (g - want).abs() < 0.001);
        assert!(near(at("install:downloading:25"), 0.25));
        assert!(near(at("preload:paused:80"), 0.8));
        assert!(near(at("repair:scanning:50"), 0.5));
        assert!(near(at("install:reusing:10"), 0.1));
        // Nothing to scan yet: not known, rather than none of it done.
        let bare = GameTask::new(TaskKind::Repair, "x".into(), "4.8.0".into());
        bare.set_phase(Phase::Scanning);
        assert_eq!(bare.fraction(), None);
        assert_eq!(pretend("install:nonsense").map(|t| t.phase()), None);
        assert_eq!(pretend("dance:downloading").map(|t| t.phase()), None);
        // The one thing that is downloaded while finishing.
        assert!(near(at("install:finalizing:40"), 0.4));
    }

    #[test]
    fn an_install_gone_on_with_shows_the_whole_of_it() {
        let whole = |spec: &str| pretend(spec).unwrap().progress.shown();
        let (done, total) = whole("install:downloading:25");
        assert_eq!(total, 61_800_000_000);
        assert_eq!(done, total / 4);
        // Part of that was there before the run, and is no part of what
        // the run has written or has to write.
        let task = pretend("install:downloading:25").unwrap();
        let p = &task.progress;
        let (base, written) = (p.base_bytes.load(Ordering::Relaxed), p.done_bytes.load(Ordering::Relaxed));
        assert!(base > 0 && base + written == done && base + p.total_bytes.load(Ordering::Relaxed) == total);
        // An update is about what it changes: nothing was there before.
        let update = pretend("update:downloading:25").unwrap();
        assert_eq!(update.progress.base_bytes.load(Ordering::Relaxed), 0);
        assert_eq!(update.progress.shown(), (done, total));
    }

    #[test]
    fn the_states_of_a_download_can_be_put_on_show() {
        let of = |spec: &str| pretend(spec).unwrap();
        let on = |flag: &AtomicBool| flag.load(Ordering::Relaxed);
        for spec in ["install:allocating:40", "update:applying:40", "install:settling"] {
            assert_eq!(of(spec).phase(), Phase::Downloading, "{}", spec);
        }
        let allocating = of("install:allocating:40");
        assert!(allocating.progress.making_files() && allocating.progress.done_bytes.load(Ordering::Relaxed) == 0);
        let applying = of("update:applying:40");
        assert!(on(&applying.progress.applying) && !applying.progress.making_files());
        assert!(applying.progress.speed.load(Ordering::Relaxed) == 0 && applying.progress.eta_secs().is_some());
        let settling = of("install:settling");
        assert!(on(&settling.progress.settling) && settling.progress.fraction() == 1.0);
        let downloading = of("install:downloading:40");
        assert!(!on(&downloading.progress.applying) && !on(&downloading.progress.settling) && !downloading.progress.making_files());
        // Finishing has figures only while the component is on its way.
        assert_eq!(of("install:finalizing").scan.total.load(Ordering::Relaxed), 0);
        assert!(of("install:finalizing:40").scan.total.load(Ordering::Relaxed) > 0);
    }

    #[test]
    fn a_paused_download_is_at_rest_once_nothing_of_it_moves() {
        let of = |spec: &str| pretend(spec).unwrap();
        assert!(of("install:paused:40").at_rest());
        assert!(of("move:paused:40").at_rest());
        // At work, or not a download: the figures move, or are about to.
        for spec in ["install:downloading:40", "install:stalled", "update:applying:40", "install:scanning:40", "install:preparing", "install:finalizing", "install:done", "install:failed"] {
            assert!(!of(spec).at_rest(), "{}", spec);
        }
        // Paused a moment ago: each of these is still on its way to nothing.
        let p = |task: &GameTask| task.progress.clone();
        type Set = fn(&Progress, u64);
        let running_down: [(&str, Set); 5] = [
            ("connections", |p, n| p.active.store(n as usize, Ordering::Relaxed)),
            ("speed", |p, n| p.speed.store(n, Ordering::Relaxed)),
            ("disk speed", |p, n| p.disk_speed.store(n, Ordering::Relaxed)),
            ("pace", |p, n| p.pace.store(n, Ordering::Relaxed)),
            ("graph", |p, n| *p.history.lock() = [0.0, n as f32, 0.0].into()),
        ];
        for (what, set) in running_down {
            let task = of("update:paused:40");
            set(&p(&task), 3);
            assert!(!task.at_rest(), "{}", what);
            set(&p(&task), 0);
            assert!(task.at_rest(), "{}", what);
        }
        // Paused while its files are made, or as it ends: those go on.
        let making = of("install:allocating:40");
        making.set_paused(true);
        assert!(!making.at_rest());
        let settling = of("install:settling");
        settling.set_paused(true);
        assert!(!settling.at_rest());
        // Being stopped: about to be gone.
        let stopped = of("install:paused:40");
        stopped.cancel();
        assert!(!stopped.at_rest());
    }

    #[test]
    fn whoever_lifts_a_pause_wakes_the_window_that_waits_for_it() {
        use std::sync::atomic::AtomicUsize;
        let woken = Arc::new(AtomicUsize::new(0));
        let wake = || {
            let woken = woken.clone();
            move || {
                woken.fetch_add(1, Ordering::Relaxed);
            }
        };
        let count = || woken.load(Ordering::Relaxed);
        // Not at rest: nothing to wait for, and nothing is kept to call.
        let working = pretend("install:downloading:40").unwrap();
        assert!(!working.rests_until(wake()));
        working.set_paused(true);
        working.set_paused(false);
        assert_eq!(count(), 0);
        // At rest, and asked about on every layout: one call when it goes on.
        let task = pretend("install:paused:40").unwrap();
        assert!(task.rests_until(wake()));
        assert!(task.rests_until(wake()));
        task.set_paused(true);
        assert_eq!(count(), 0, "a pause wakes nobody");
        task.set_paused(false);
        assert_eq!(count(), 1);
        assert!(!task.at_rest());
        task.set_paused(false);
        assert_eq!(count(), 1, "told once");
        // Paused again and waited for again: told again.
        task.set_paused(true);
        assert!(task.rests_until(wake()));
        task.set_paused(false);
        assert_eq!(count(), 2);
    }

    /// Two tasks cannot be at work in one game folder; the second is told
    /// so in a way the interface can explain.
    #[cfg(windows)]
    #[test]
    fn a_game_folder_another_launcher_works_in_is_known_as_such() {
        let dir = Folder::new("busy");
        let held = lock_dir(&dir.0).unwrap();
        let second = lock_dir(&dir.0).unwrap_err();
        assert_eq!(failure::classify(&second), Some(Cause::Busy));
        assert_eq!(second.to_string(), "another launcher instance is already working on this game folder");
        drop(held);
        lock_dir(&dir.0).unwrap();
        // A folder that is not there is another matter.
        let gone = lock_dir(&dir.0.join("none")).unwrap_err();
        assert_eq!(failure::classify(&gone), None);
        assert!(format!("{:#}", gone).starts_with("cannot open "), "{:#}", gone);
    }

    /// The real thing: a program of this test's own, started from a copy of
    /// `cmd.exe` under the game's name, as the game is started from its exe
    /// by whoever starts it.
    #[cfg(windows)]
    #[test]
    fn a_game_that_runs_is_left_alone_whoever_started_it() {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        let dir = Folder::new("running");
        let game = dir.0.join("game");
        let system = PathBuf::from(std::env::var_os("SystemRoot").unwrap()).join("System32").join("cmd.exe");
        std::fs::create_dir_all(game.join("Data")).unwrap();
        std::fs::copy(system, game.join("Game.exe")).unwrap();
        std::fs::write(game.join("Data").join("a.bin"), b"data").unwrap();
        game_in_use(&game, "Game.exe").unwrap();
        // It stays until it is let go.
        let mut child = std::process::Command::new(game.join("Game.exe"))
            .args(["/c", "pause"])
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::null())
            .creation_flags(CREATE_NO_WINDOW)
            .spawn()
            .unwrap();
        let running = game_in_use(&game, "Game.exe").unwrap_err();
        assert_eq!(failure::classify(&running), Some(Cause::InUse));
        assert!(running.to_string().starts_with("the game is running: ") && running.to_string().contains("Game.exe"), "{}", running);
        // A move is not begun: nothing is copied, and the task says why.
        let (task, to) = (GameTask::new(TaskKind::Move, String::new(), String::new()), dir.0.join("moved"));
        assert!(!run_move(&task, &game, &to, &to, Some("Game.exe"), &|| panic!("nothing was moved")));
        assert_eq!((task.phase(), *task.cause.lock()), (Phase::Failed, Some(Cause::InUse)));
        assert!(!to.exists() && game.join("Data").join("a.bin").is_file());
        drop(child.stdin.take());
        child.wait().unwrap();
        // It has ended: the game is free, and is moved.
        game_in_use(&game, "Game.exe").unwrap();
        let task = GameTask::new(TaskKind::Move, String::new(), String::new());
        assert!(run_move(&task, &game, &to, &to, Some("Game.exe"), &|| {}));
        assert!(to.join("Game.exe").is_file() && !game.exists());
        // What says nothing of a game running: no such program, no name
        // for it, a name that leads out of the folder, no folder.
        game_in_use(&to, "Other.exe").unwrap();
        game_in_use(&to, "").unwrap();
        game_in_use(&to.join("Data"), "..\\Game.exe").unwrap();
        game_in_use(&dir.0.join("none"), "Game.exe").unwrap();
    }

    #[test]
    fn an_installed_game_keeps_its_voice_packs_unless_they_were_chosen_anew() {
        let langs = |l: &[&str]| -> Vec<String> { l.iter().map(|l| l.to_string()).collect() };
        // The languages among what is installed, each once, whatever else is.
        let fields = langs(&["game", "ja-jp", "zh-cn", "ja-jp-extra", "asb"]);
        assert_eq!(installed_langs(&fields), langs(&["zh-cn", "ja-jp"]));
        assert!(installed_langs(&langs(&["game"])).is_empty() && installed_langs(&[]).is_empty());
        let installed = |in_progress: Option<&str>| InstallState { fields: fields.clone(), ..state("1.0", in_progress) };
        // Installed in full: what it has, whatever was ticked and left on
        // record since, be that more, fewer or none.
        for stored in [langs(&["zh-cn"]), langs(&["zh-cn", "ja-jp", "en-us"]), langs(&["ko-kr"]), langs(&[])] {
            assert_eq!(langs_in_force(&stored, Some(&installed(None))), langs(&["zh-cn", "ja-jp"]), "{:?}", stored);
        }
        // An update or a change of packs that was begun and not finished
        // goes on towards what it was begun for.
        assert_eq!(langs_in_force(&langs(&["zh-cn"]), Some(&installed(Some("2.0")))), langs(&["zh-cn"]));
        assert_eq!(langs_in_force(&langs(&["zh-cn", "en-us"]), Some(&installed(Some("1.0")))), langs(&["zh-cn", "en-us"]));
        // A first install that has not finished, a folder that was located
        // and one with nothing in it: what was ticked for the install.
        assert_eq!(langs_in_force(&langs(&["en-us"]), Some(&state("", Some("2.0")))), langs(&["en-us"]));
        assert_eq!(langs_in_force(&langs(&["en-us"]), Some(&state("", None))), langs(&["en-us"]));
        assert_eq!(langs_in_force(&langs(&["en-us"]), None), langs(&["en-us"]));
        // The same packs in another order are the same packs.
        assert!(same_langs(&langs(&["ja-jp", "zh-cn"]), &langs(&["zh-cn", "ja-jp"])));
        assert!(same_langs(&[], &[]));
        assert!(!same_langs(&langs(&["zh-cn"]), &langs(&["zh-cn", "ja-jp"])) && !same_langs(&langs(&["zh-cn", "ja-jp"]), &langs(&["zh-cn"])));
    }

    /// The real thing: the record held by another program for longer than
    /// it is waited for. A task that took that for no record would go by
    /// the voice packs in the settings, on a game that is installed.
    #[cfg(windows)]
    #[test]
    fn a_record_that_will_not_be_read_fails_the_task_and_is_not_taken_for_none() {
        use std::os::windows::fs::OpenOptionsExt;
        let dir = Folder::new("record-held");
        let installed = InstallState { fields: vec!["game".into(), "zh-cn".into(), "ja-jp".into()], ..state("1.0", None) };
        installed.save(&dir.0).unwrap();
        let stored = vec!["zh-cn".to_string()];
        // Read: the game keeps the packs it has, whatever the settings name.
        let read = InstallState::for_task(&dir.0).unwrap();
        assert_eq!(langs_in_force(&stored, read.as_ref()), ["zh-cn", "ja-jp"]);
        let held = std::fs::OpenOptions::new().read(true).share_mode(0).open(dir.0.join(META_DIR).join("state.json")).unwrap();
        let began = std::time::Instant::now();
        let unread = InstallState::for_task(&dir.0).unwrap_err();
        assert!(began.elapsed() >= std::time::Duration::from_secs(1), "it was waited for first: {:?}", began.elapsed());
        // With the sentence there is for it, and Retry.
        assert_eq!(failure::classify(&unread), Some(Cause::InUse));
        assert!(format!("{:#}", unread).starts_with("cannot read the record in ") && format!("{:#}", unread).contains("os error 32"), "{:#}", unread);
        drop(held);
        assert_eq!(InstallState::for_task(&dir.0).unwrap().map(|s| s.tag), Some("1.0".into()));
        // No record, and one that does not read as one, are no failure:
        // a first install, and a folder to be read anew.
        assert!(InstallState::for_task(&dir.0.join("none")).unwrap().is_none());
        dir.write(".hoyomi/state.json", b"{\"tag\":");
        assert!(InstallState::for_task(&dir.0).unwrap().is_none());
    }

    #[test]
    fn files_the_game_no_longer_has_are_deleted_and_those_that_stay_are_counted() {
        let dir = Folder::new("obsolete");
        for name in ["a.pck", "b.pck", "sub/c.pck"] {
            dir.write(name, b"old");
        }
        let all = [dir.0.join("a.pck"), dir.0.join("b.pck"), dir.0.join("sub").join("c.pck"), dir.0.join("never-there.pck")];
        // One that is not there any more is no file left behind.
        assert_eq!(remove_obsolete(&all), 0);
        assert!(all.iter().all(|f| !f.exists()));
        assert_eq!(remove_obsolete(&[]), 0);
        // One that another program holds stays, is counted, and keeps none
        // of the others from going.
        #[cfg(windows)]
        {
            use std::os::windows::fs::OpenOptionsExt;
            dir.write("a.pck", b"old");
            dir.write("held.pck", b"old");
            let held = std::fs::OpenOptions::new().read(true).share_mode(0).open(dir.0.join("held.pck")).unwrap();
            assert_eq!(remove_obsolete(&[dir.0.join("held.pck"), dir.0.join("a.pck")]), 1);
            assert!(dir.0.join("held.pck").is_file() && !dir.0.join("a.pck").exists());
            drop(held);
            assert_eq!(remove_obsolete(&[dir.0.join("held.pck")]), 0);
            assert!(!dir.0.join("held.pck").exists());
        }
    }

    #[test]
    fn a_game_is_not_moved_into_itself() {
        let dir = Folder::new("overlap");
        let game = dir.0.join("Games").join("Genshin Impact");
        std::fs::create_dir_all(game.join("Data")).unwrap();
        let other = dir.0.join("Elsewhere");
        let spelled = |p: &Path, f: fn(&str) -> String| PathBuf::from(f(&p.to_string_lossy()));
        // Outside each other: fine, whether the target exists yet or not.
        assert!(!overlapping(&game, &other));
        assert!(!overlapping(&game, &dir.0.join("Games").join("Genshin Impact 2")));
        // The same folder, inside it, around it.
        assert!(overlapping(&game, &game));
        assert!(overlapping(&game, &game.join("new")));
        assert!(overlapping(&game, &game.join("Data").join("deeper").join("still")));
        assert!(overlapping(&game, &dir.0.join("Games")));
        // In another spelling, which Windows takes for the same folder.
        assert!(overlapping(&game, &spelled(&game, |s| s.to_uppercase()).join("new")));
        assert!(overlapping(&spelled(&game, |s| s.to_lowercase()), &game.join("new")));
        // By a roundabout way, or not to be told at all.
        assert!(overlapping(&game, &game.join("..").join("Genshin Impact").join("new")));
        assert!(overlapping(&game, Path::new("new")));

        // And the move itself refuses, leaving everything where it was.
        std::fs::write(game.join("Data").join("a.bin"), b"data").unwrap();
        let task = GameTask::new(TaskKind::Move, String::new(), String::new());
        let to = spelled(&game, |s| s.to_uppercase()).join("new");
        assert!(!run_move(&task, &game, &to, &to, None, &|| panic!("nothing was moved")));
        assert_eq!(std::fs::read(game.join("Data").join("a.bin")).unwrap(), b"data");
        assert!(!game.join("new").exists());

        // A real move says where the game is before the old folder goes.
        let told = std::cell::Cell::new(false);
        let task = GameTask::new(TaskKind::Move, String::new(), String::new());
        assert!(run_move(&task, &game, &other, &other, None, &|| {
            assert!(other.join("Data").join("a.bin").is_file());
            told.set(true);
        }));
        assert!(told.get() && !game.exists());
    }

    #[test]
    fn folders_are_told_apart_as_written_and_as_the_disk_has_them() {
        let dir = Folder::new("overlap-kinds");
        let game = dir.0.join("Genshin Impact");
        std::fs::create_dir_all(&game).unwrap();
        // As written: the spelling Windows does not care about, and no more.
        let written = |a: &str, b: &str| overlap_as_written(Path::new(a), Path::new(b));
        assert!(written("D:\\Games\\Genshin Impact", "d:/games/genshin impact/"));
        assert!(written("D:\\Games\\Genshin Impact\\China", "D:\\Games\\Genshin Impact"));
        assert!(written("D:\\Games", "D:\\Games\\Genshin Impact"));
        assert!(!written("D:\\Games\\Genshin Impact", "D:\\Games\\Genshin Impact 2"));
        assert!(!written("D:\\Games\\Genshin Impact\\China", "D:\\Games\\Genshin Impact\\Bilibili"));
        assert!(!written("D:\\Games\\A", "E:\\Games\\A"));
        // A field left empty, or a name alone, is no folder: not even one
        // on a share, whose path begins as an empty one ends.
        assert!(!written("", "\\\\nas\\games\\A") && !written("\\\\nas\\games\\A", "") && !written("Games", "Games"));
        assert!(written("\\\\nas\\games\\A\\Bilibili", "\\\\NAS\\Games\\A"));
        // As the disk has them: yes, no, or not to be told.
        assert_eq!(overlap(&game, &game.join("new")), Some(true));
        assert_eq!(overlap(&game, &dir.0.join("Elsewhere")), Some(false));
        assert_eq!(overlap(&game, Path::new("new")), None);
        assert_eq!(overlap(&game, &game.join("..").join("Genshin Impact")), None);
        // A drive that is not there: a move takes that for "may be the same".
        let absent = ('D'..='Z').map(|l| PathBuf::from(format!("{}:\\Games\\X", l))).find(|p| !p.ancestors().last().unwrap().exists());
        if let Some(absent) = absent {
            assert_eq!(overlap(&game, &absent), None);
            assert!(overlapping(&game, &absent));
        }
    }

    /// What is left where a move was cut short with no chance to tidy up
    /// (the launcher ended, the power went) makes way for the next try.
    #[test]
    fn what_a_move_left_unfinished_makes_way_for_the_next() {
        let dir = Folder::new("move-again");
        let (game, to) = (dir.0.join("Game"), dir.0.join("New"));
        std::fs::create_dir_all(game.join("Data")).unwrap();
        std::fs::write(game.join("Data").join("a.bin"), b"data").unwrap();
        // Half a copy, with the mark of the move it is from: of the game
        // as it was then, a version before, and of more than got there.
        std::fs::create_dir_all(to.join("Data")).unwrap();
        std::fs::write(to.join("Data").join("a.bin"), b"da").unwrap();
        std::fs::write(to.join("Data").join("old.bin"), b"of a version before").unwrap();
        marked(&to, &game, &["Data", "Later"], &["Data/a.bin", "Data/old.bin", "Later/never.bin"]);
        assert!(left_by_a_move(&to) && !being_moved_into(&to) && !left_by_a_move(&game));

        let task = GameTask::new(TaskKind::Move, String::new(), String::new());
        assert!(run_move(&task, &game, &to, &to, None, &|| {}), "{:?}", task.error.lock());
        assert_eq!(std::fs::read(to.join("Data").join("a.bin")).unwrap(), b"data");
        assert!(!to.join("Data").join("old.bin").exists(), "what the cut-short move left is gone");
        assert!(!left_by_a_move(&to) && !game.exists());
        assert_eq!(*task.left_behind.lock(), None);
    }

    /// Puts the mark of a move from `from` that copies these into `to`.
    fn marked(to: &Path, from: &Path, dirs: &[&str], files: &[&str]) {
        let dirs: Vec<PathBuf> = dirs.iter().map(PathBuf::from).collect();
        let files: Vec<(PathBuf, u64)> = files.iter().map(|f| (PathBuf::from(f), 0)).collect();
        std::fs::write(to.join(MOVING), Left::text(from, &dirs, &files)).unwrap();
    }

    /// Waits for something another thread is about to bring about.
    fn wait_for(what: &str, is: impl Fn() -> bool) {
        let began = std::time::Instant::now();
        while !is() {
            assert!(began.elapsed() < std::time::Duration::from_secs(20), "waited in vain for {}", what);
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
    }

    #[test]
    fn a_mark_lists_what_its_move_puts_there_and_is_read_whole_or_not_at_all() {
        let from = Path::new("D:\\Games\\Star Rail");
        let dirs = vec![PathBuf::from("Data"), Path::new("Data").join("Deep")];
        let files = vec![(PathBuf::from("a.bin"), 4), (Path::new("Data").join("Deep").join("名前 c.bin"), 9)];
        let text = Left::text(from, &dirs, &files);
        let left = Left::read(&text).expect("what was written is read");
        assert_eq!(left, Left { from: from.to_string_lossy().to_string(), dirs: dirs.clone(), files: files.iter().map(|f| f.0.clone()).collect() });
        assert_eq!(Left::read(&Left::text(from, &[], &[])).map(|l| l.dirs.len() + l.files.len()), Some(0));
        // Cut short anywhere, it is no list: not after a line, not within one.
        for cut in 0..text.len() {
            if text.is_char_boundary(cut) {
                assert_eq!(Left::read(&text[..cut]), None, "cut after {} bytes", cut);
            }
        }
        // Nor is what an earlier build wrote (the folder moved from, and no
        // more), nothing at all, or a list with more after its end.
        assert_eq!(Left::read("D:\\Games\\Star Rail"), None);
        assert_eq!(Left::read(""), None);
        assert_eq!(Left::read(&format!("{}f\tb.bin\n", text)), None);
        // A list that names anything but what is below the folder is not
        // gone by: the folder above, a full path, another drive.
        let naming = |line: &str| Left::read(&format!("{}\nfrom\tD:\\Games\\X\n{}\nend\t1\n", MOVING_HEAD, line));
        assert!(naming("f\tData\\a.bin").is_some() && naming("d\tData").is_some());
        for line in ["f\t..\\thesis.docx", "f\tData\\..\\..\\thesis.docx", "f\tC:\\Windows\\win.ini", "f\t\\Windows\\win.ini", "d\tC:", "d\t\\\\nas\\share\\x", "f\t", "x\ta.bin", "f a.bin"] {
            assert_eq!(naming(line), None, "{:?}", line);
        }
    }

    /// Between a folder being found empty and the mark being put into it,
    /// another move may have renamed its game to that place: such a folder
    /// is not marked as what this move copies into, nor copied into.
    #[test]
    fn a_folder_that_was_filled_since_it_was_found_empty_is_not_marked() {
        let dir = Folder::new("mark-late");
        let (from, to) = (dir.0.join("Game"), dir.0.join("New"));
        std::fs::create_dir_all(&to).unwrap();
        std::fs::write(to.join("theirs.bin"), b"another game").unwrap();
        let refused = Mark::begin(&from, &to, &[], &[(PathBuf::from("a.bin"), 4)]).err().expect("not marked");
        assert!(refused.to_string().ends_with("already exists and is not empty"), "{}", refused);
        assert!(!left_by_a_move(&to));
        assert_eq!(std::fs::read(to.join("theirs.bin")).unwrap(), b"another game");
        // An empty one is, and a second mark is not put beside the first.
        std::fs::remove_file(to.join("theirs.bin")).unwrap();
        let mark = Mark::begin(&from, &to, &[], &[(PathBuf::from("a.bin"), 4)]).unwrap();
        assert!(left_by_a_move(&to));
        let second = Mark::begin(&from, &to, &[], &[]).err().expect("marked already");
        assert!(second.to_string().starts_with("another move is copying into"), "{}", second);
        mark.remove().unwrap();
        drop(mark);
        assert!(!left_by_a_move(&to));
    }

    /// A folder that carries the mark and holds more than the mark lists
    /// has been put to other use since: nothing in it is deleted.
    #[test]
    fn what_was_put_into_the_folder_since_is_not_deleted_with_what_a_move_left() {
        let dir = Folder::new("move-since");
        let (game, to) = (dir.0.join("Game"), dir.0.join("New"));
        std::fs::create_dir_all(game.join("Data")).unwrap();
        std::fs::write(game.join("Data").join("a.bin"), b"data").unwrap();
        let refused = |why: &str| {
            let task = GameTask::new(TaskKind::Move, String::new(), String::new());
            assert!(!run_move(&task, &game, &to, &to, None, &|| panic!("nothing was moved")), "{}", why);
            assert!(task.error.lock().as_deref().is_some_and(|e| e.ends_with("already exists and is not empty")), "{}: {:?}", why, task.error.lock());
            assert_eq!(std::fs::read(game.join("Data").join("a.bin")).unwrap(), b"data");
            assert!(left_by_a_move(&to), "{}: still known for what it is", why);
        };

        // Half a copy, and a file of the user's beside it.
        std::fs::create_dir_all(to.join("Data")).unwrap();
        std::fs::write(to.join("Data").join("a.bin"), b"da").unwrap();
        std::fs::write(to.join("thesis.docx"), b"years of work").unwrap();
        marked(&to, &game, &["Data"], &["Data/a.bin"]);
        refused("a file the move did not put there");
        assert_eq!(std::fs::read(to.join("thesis.docx")).unwrap(), b"years of work");
        assert_eq!(std::fs::read(to.join("Data").join("a.bin")).unwrap(), b"da", "nor is the half copy touched");

        // In a folder the move made, or in one of its own.
        std::fs::remove_file(to.join("thesis.docx")).unwrap();
        std::fs::write(to.join("Data").join("save.dat"), b"theirs").unwrap();
        refused("a file in a folder of the move's");
        std::fs::remove_file(to.join("Data").join("save.dat")).unwrap();
        std::fs::create_dir_all(to.join("Other Game")).unwrap();
        refused("a folder the move did not make");
        assert!(to.join("Other Game").is_dir() && to.join("Data").join("a.bin").is_file());
        std::fs::remove_dir(to.join("Other Game")).unwrap();

        // A mark that does not say what its move put there (cut short as it
        // was written, or of a build that wrote no list) is no leave to
        // delete anything.
        std::fs::write(to.join(MOVING), game.to_string_lossy().as_bytes()).unwrap();
        refused("a mark without a list");
        assert_eq!(std::fs::read(to.join("Data").join("a.bin")).unwrap(), b"da");
        // With nothing beside it, it is all there is to clear.
        std::fs::remove_dir_all(to.join("Data")).unwrap();
        let task = GameTask::new(TaskKind::Move, String::new(), String::new());
        assert!(run_move(&task, &game, &to, &to, None, &|| {}), "{:?}", task.error.lock());
        assert_eq!(std::fs::read(to.join("Data").join("a.bin")).unwrap(), b"data");
        assert!(!left_by_a_move(&to) && !game.exists());
    }

    /// While a move copies into a folder, the folder is not what a move
    /// left unfinished: another move to it is refused, and nothing of the
    /// copy under way is cleared from under it.
    #[cfg(windows)]
    #[test]
    fn a_folder_a_move_is_copying_into_is_not_cleared_by_another() {
        use std::os::windows::fs::OpenOptionsExt;
        const SHARE_READ: u32 = 1;
        let dir = Folder::new("move-two");
        let (one, other, to) = (dir.0.join("One"), dir.0.join("Other"), dir.0.join("New"));
        let data = bytes(9, 3000);
        std::fs::create_dir_all(one.join("Data")).unwrap();
        std::fs::write(one.join("a.bin"), &data).unwrap();
        std::fs::write(one.join("Data").join("b.bin"), &data).unwrap();
        std::fs::create_dir_all(&other).unwrap();
        std::fs::write(other.join("a.bin"), b"another game").unwrap();
        // Held, so that the folder is copied rather than renamed.
        let held = std::fs::OpenOptions::new().read(true).share_mode(SHARE_READ).open(one.join("a.bin")).unwrap();

        // Paused: the copy stays where it is, at its first file.
        let first = GameTask::new(TaskKind::Move, String::new(), String::new());
        first.set_paused(true);
        std::thread::scope(|scope| {
            let copying = scope.spawn(|| run_move(&first, &one, &to, &to, None, &|| {}));
            wait_for("the copy to begin", || first.phase() == Phase::Downloading || first.phase().is_final());
            assert!(left_by_a_move(&to) && being_moved_into(&to), "{:?}", first.error.lock());

            let second = GameTask::new(TaskKind::Move, String::new(), String::new());
            assert!(!run_move(&second, &other, &to, &to, None, &|| panic!("nothing was moved")));
            assert!(second.error.lock().as_deref().is_some_and(|e| e.starts_with("another move is copying into")), "{:?}", second.error.lock());
            assert_eq!(std::fs::read(other.join("a.bin")).unwrap(), b"another game");
            assert!(left_by_a_move(&to) && being_moved_into(&to), "the mark of the first is where it was");

            first.set_paused(false);
            assert!(copying.join().unwrap(), "{:?}", first.error.lock());
        });
        assert_eq!(std::fs::read(to.join("a.bin")).unwrap(), data);
        assert_eq!(std::fs::read(to.join("Data").join("b.bin")).unwrap(), data);
        assert!(!left_by_a_move(&to) && !being_moved_into(&to));
        drop(held);
    }

    /// The game being moved is on record where it comes from, so the
    /// folder it goes to is nobody's as far as the records say: a task
    /// that would install another game there, or in a folder inside it,
    /// is told no for as long as the copy is under way.
    #[cfg(windows)]
    #[test]
    fn no_task_puts_a_game_into_a_folder_a_move_is_copying_into() {
        let dir = Folder::new("move-install");
        let (game, to) = (dir.0.join("Game"), dir.0.join("New"));
        std::fs::create_dir_all(&to).unwrap();
        assert!(not_moved_into(&to, TaskKind::Install).is_ok() && not_moved_into(&to.join("Other").join("China"), TaskKind::Install).is_ok());
        // The copy is under way: its mark is there and held.
        let mark = Mark::begin(&game, &to, &[], &[(PathBuf::from("a.bin"), 1)]).unwrap();
        assert_eq!(move_under_way_around(&to), Some(to.as_path()));
        let inside = to.join("Other").join("China");
        assert_eq!(move_under_way_around(&inside), Some(to.as_path()), "nor in a folder inside it, there or yet to be made");
        assert_eq!(move_under_way_around(&dir.0.join("Elsewhere")), None);
        // A game that is on record there waits for the move to be done. An
        // install has no folder any more: it is not to be tried again in
        // this one, which is the moved game's once the move has arrived.
        for kind in [TaskKind::Update, TaskKind::Repair, TaskKind::Preload] {
            let refused = not_moved_into(&inside, kind).unwrap_err();
            assert_eq!(failure::classify(&refused), Some(Cause::Busy), "{:?}", kind);
            assert!(refused.to_string().starts_with("a game is being moved into"), "{}", refused);
        }
        for folder in [&to, &inside] {
            let refused = not_moved_into(folder, TaskKind::Install).unwrap_err();
            assert_eq!(failure::classify(&refused), Some(Cause::Taken));
            assert!(refused.to_string().starts_with("a game is being moved into"), "{}", refused);
        }
        // Asking took nothing from the move: its mark is where it was.
        assert!(left_by_a_move(&to) && being_moved_into(&to));
        // Cut short, the mark stays and nobody holds it: such a folder is
        // taken over by an install, as before.
        drop(mark);
        assert!(left_by_a_move(&to) && not_moved_into(&to, TaskKind::Install).is_ok() && not_moved_into(&inside, TaskKind::Install).is_ok());
    }

    /// A copy that is stopped and cannot be taken away whole (a file of
    /// it is held by another program; or the launcher is closed before it
    /// is done) keeps its mark for as long as anything of it is there: the
    /// next move clears the rest, once it can.
    #[cfg(windows)]
    #[test]
    fn a_copy_that_cannot_be_taken_away_whole_stays_marked_for_the_next_move() {
        use std::os::windows::fs::OpenOptionsExt;
        const SHARE_READ: u32 = 1;
        const SHARE_WRITE: u32 = 2;
        let dir = Folder::new("move-stuck");
        let (game, to) = (dir.0.join("Game"), dir.0.join("New"));
        let data = bytes(11, 3000);
        std::fs::create_dir_all(game.join("Data")).unwrap();
        std::fs::write(game.join("a.bin"), &data).unwrap();
        std::fs::write(game.join("Data").join("b.bin"), &data).unwrap();
        // Held, so that the folder is copied rather than renamed.
        let held = std::fs::OpenOptions::new().read(true).share_mode(SHARE_READ).open(game.join("a.bin")).unwrap();

        // Paused at its first file, which another program then opens, as
        // a virus scanner does with a file that was just written.
        let task = GameTask::new(TaskKind::Move, String::new(), String::new());
        task.set_paused(true);
        let stuck = std::thread::scope(|scope| {
            let copying = scope.spawn(|| run_move(&task, &game, &to, &to, None, &|| panic!("nothing was moved")));
            let begun = || ["a.bin", "Data/b.bin"].into_iter().map(|rel| to.join(rel)).find(|path| path.is_file());
            wait_for("the copy to begin", || begun().is_some() || task.phase().is_final());
            let stuck = begun().expect("the copy began");
            let scanner = std::fs::OpenOptions::new().read(true).share_mode(SHARE_READ | SHARE_WRITE).open(&stuck).unwrap();
            task.cancel();
            assert!(!copying.join().unwrap());
            (stuck, scanner)
        });
        assert_eq!(task.phase(), Phase::Cancelled);
        assert!(stuck.0.is_file(), "the file that is held is still there");
        assert!(left_by_a_move(&to) && !being_moved_into(&to), "marked, and held by no move");
        assert_eq!(std::fs::read(game.join("a.bin")).unwrap(), data);

        // The next move finds the file still held: the mark stays.
        let again = GameTask::new(TaskKind::Move, String::new(), String::new());
        assert!(!run_move(&again, &game, &to, &to, None, &|| panic!("nothing was moved")));
        assert_eq!(*again.cause.lock(), Some(Cause::InUse), "{:?}", again.error.lock());
        assert!(stuck.0.is_file() && left_by_a_move(&to));

        // Let go of, it is cleared with the rest, and the game is moved.
        drop(stuck);
        drop(held);
        let at_last = GameTask::new(TaskKind::Move, String::new(), String::new());
        assert!(run_move(&at_last, &game, &to, &to, None, &|| {}), "{:?}", at_last.error.lock());
        assert_eq!(std::fs::read(to.join("a.bin")).unwrap(), data);
        assert_eq!(std::fs::read(to.join("Data").join("b.bin")).unwrap(), data);
        assert!(!left_by_a_move(&to) && !game.exists());
    }

    #[test]
    fn a_game_is_not_moved_into_a_folder_that_holds_other_things() {
        let dir = Folder::new("move-taken");
        let (game, to) = (dir.0.join("Game"), dir.0.join("Theirs"));
        std::fs::create_dir_all(&game).unwrap();
        std::fs::write(game.join("a.bin"), b"data").unwrap();
        std::fs::create_dir_all(&to).unwrap();
        std::fs::write(to.join("thesis.docx"), b"years of work").unwrap();
        let task = GameTask::new(TaskKind::Move, String::new(), String::new());
        assert!(!run_move(&task, &game, &to, &to, None, &|| panic!("nothing was moved")));
        assert!(task.error.lock().as_deref().is_some_and(|e| e.ends_with("already exists and is not empty")));
        assert_eq!(std::fs::read(to.join("thesis.docx")).unwrap(), b"years of work");
        assert_eq!(std::fs::read(game.join("a.bin")).unwrap(), b"data");
    }

    /// With a file of the game held open, as by a program that looks at
    /// it: the folder cannot be renamed, so the game is copied as it is to
    /// another drive, and the file that is held cannot be deleted after.
    #[cfg(windows)]
    #[test]
    fn a_file_of_the_original_that_will_not_go_is_left_and_said_to_be() {
        use std::os::windows::fs::OpenOptionsExt;
        const SHARE_READ: u32 = 1;
        let dir = Folder::new("move-held");
        let (game, to) = (dir.0.join("Game"), dir.0.join("New"));
        let data = bytes(7, 3000);
        let record = Path::new(META_DIR).join("state.json");
        for rel in ["a.bin", "Data/b.bin", "Data/Deep/c.bin"] {
            std::fs::create_dir_all(game.join(rel).parent().unwrap()).unwrap();
            std::fs::write(game.join(rel), &data).unwrap();
        }
        std::fs::create_dir_all(game.join("Empty")).unwrap();
        state("1.0", None).save(&game).unwrap();
        let held = std::fs::OpenOptions::new().read(true).share_mode(SHARE_READ).open(game.join("Data").join("b.bin")).unwrap();

        let told = std::cell::Cell::new(false);
        let task = GameTask::new(TaskKind::Move, String::new(), String::new());
        let moved = run_move(&task, &game, &to, &to, None, &|| {
            // Whole, and no longer marked as a move under way, by the time
            // it is put on record as where the game is.
            assert!(!left_by_a_move(&to) && to.join(&record).is_file() && to.join("Empty").is_dir());
            assert!(game.join("a.bin").is_file(), "the original goes after");
            told.set(true);
        });
        assert!(moved && told.get(), "{:?}", task.error.lock());
        assert!(task.progress.total_bytes.load(Ordering::Relaxed) >= 9000, "it was copied, not renamed");
        for rel in ["a.bin", "Data/b.bin", "Data/Deep/c.bin"] {
            assert_eq!(std::fs::read(to.join(rel)).unwrap(), data, "{}", rel);
        }
        // One file costs one file: the rest of the original is gone.
        assert_eq!(task.left_behind.lock().as_deref(), Some(game.as_path()));
        assert!(game.join("Data").join("b.bin").is_file());
        let left = Leftover::of(&game);
        assert_eq!((left.files, left.bytes), (1, 3000));
        assert!(!game.join("Data").join("Deep").exists() && !game.join("Empty").exists() && !game.join(META_DIR).exists());
        drop(held);
    }

    /// Stopped in the middle, the copy is taken away again, mark and all.
    #[cfg(windows)]
    #[test]
    fn a_copy_that_is_stopped_leaves_nothing_where_it_was_going() {
        use std::os::windows::fs::OpenOptionsExt;
        const SHARE_READ: u32 = 1;
        let dir = Folder::new("move-stopped");
        let (game, to) = (dir.0.join("Game"), dir.0.join("New"));
        std::fs::create_dir_all(&game).unwrap();
        std::fs::write(game.join("a.bin"), b"data").unwrap();
        // Held, so that the folder is copied rather than renamed.
        let held = std::fs::OpenOptions::new().read(true).share_mode(SHARE_READ).open(game.join("a.bin")).unwrap();
        let task = GameTask::new(TaskKind::Move, String::new(), String::new());
        task.cancel();
        assert!(!run_move(&task, &game, &to, &to, None, &|| panic!("nothing was moved")));
        assert_eq!(task.phase(), Phase::Cancelled);
        assert!(!to.exists());
        assert_eq!(std::fs::read(game.join("a.bin")).unwrap(), b"data");
        drop(held);
    }

    /// A copy is known as a game only once all of it is there.
    #[test]
    fn the_record_of_a_game_is_the_last_thing_a_move_copies() {
        let record = Path::new(META_DIR).join("state.json");
        let mut files: Vec<(PathBuf, u64)> = vec![(record.clone(), 300), (PathBuf::from("a.bin"), 1), (Path::new(META_DIR).join("lock"), 0), (PathBuf::from("state.json"), 2)];
        record_last(&mut files);
        assert_eq!(files.last().map(|f| f.0.clone()), Some(record));
        assert_eq!(files.len(), 4);
    }

    /// A copy that was cut short, located since and taken for the game, is
    /// the game's folder like any other. Where the game goes from there, or
    /// what an uninstall leaves of it, is not known as something a move
    /// left behind, to be cleared away for the next that comes.
    #[test]
    fn the_mark_of_an_unfinished_move_does_not_stay_with_a_game() {
        let dir = Folder::new("move-mark");
        let (game, to) = (dir.0.join("Game"), dir.0.join("New"));
        std::fs::create_dir_all(&game).unwrap();
        std::fs::write(game.join("a.bin"), b"data").unwrap();
        std::fs::write(game.join(MOVING), b"D:\\Somewhere").unwrap();
        let task = GameTask::new(TaskKind::Move, String::new(), String::new());
        assert!(run_move(&task, &game, &to, &to, None, &|| {}), "{:?}", task.error.lock());
        assert!(to.join("a.bin").is_file() && !left_by_a_move(&to));

        let dir = installed("uninstall-mark");
        dir.write("screenshots/mine.png", b"kept");
        dir.write(MOVING, b"D:\\Somewhere");
        assert_eq!(uninstall(&dir.0).unwrap(), Leftover { files: 1, bytes: 4 });
        assert!(dir.0.join("screenshots/mine.png").exists() && !left_by_a_move(&dir.0));
    }

    #[test]
    fn a_file_renamed_in_case_only_is_not_deleted() {
        let dir = Folder::new("case");
        let data = bytes(3, 1500);
        let old = manifest(&[("Data/Foo.pck", &data), ("Data/Gone.pck", &data)]);
        let new = manifest(&[("data\\foo.pck", &data)]);
        dir.write("Data/Foo.pck", &data);
        dir.write("Data/Gone.pck", &data);
        let (_, old_files) = keys_of(&old);
        let plan = plan_for(&dir.0, &new, &HashSet::new(), &old_files, ScanMode::Verify);
        assert_eq!(plan.obsolete, vec![dir.0.join("Data").join("Gone.pck")]);
        assert!(plan.chunks.is_empty(), "the file is there under its other spelling");
    }

    fn save_manifests(dir: &Path, m: &LoadedManifest) {
        std::fs::create_dir_all(dir).unwrap();
        let packed = zstd::stream::encode_all(&m.raw[..], 3).unwrap();
        std::fs::write(dir.join(manifest_file(&m.field)), packed).unwrap();
    }

    /// What the end of a task does with no manifest left in memory.
    #[cfg(windows)]
    #[test]
    fn the_manifests_beside_a_download_become_the_installed_ones() {
        use std::os::windows::fs::OpenOptionsExt;
        let dir = Folder::new("adopt");
        let installed = dir.0.join(META_DIR).join("manifests");
        let raw_of = |field: &str| prost::Message::encode_to_vec(&load_saved_manifest(&dir.0, field).unwrap());
        let (game, voices) = (manifest(&[("game.exe", &bytes(1, 2500))]), manifest(&[("voices.pck", &bytes(2, 1500))]));
        let pending = |all: &[(&str, &LoadedManifest)]| write_pending(&dir.0, all.iter().map(|(field, m)| (*field, m.raw.as_slice()))).unwrap();
        let fields = |all: &[&str]| all.iter().map(|f| f.to_string()).collect::<Vec<_>>();

        // A first install: the folder that waited takes the place.
        pending(&[("game", &game), ("ko-kr", &voices)]);
        adopt_pending(&dir.0, &fields(&["game", "ko-kr"])).unwrap();
        assert!(!pending_dir(&dir.0).exists());
        assert_eq!(raw_of("game"), game.raw);
        assert_eq!(raw_of("ko-kr"), voices.raw);

        // An update, with another voice pack, while something (a virus
        // scanner, a backup) has a manifest of the installed version open:
        // that folder cannot be removed, and the new ones are copied into it.
        let (game2, voices2) = (manifest(&[("game.exe", &bytes(3, 3500))]), manifest(&[("voices.pck", &bytes(4, 500))]));
        pending(&[("game", &game2), ("zh-cn", &voices2)]);
        let held = std::fs::OpenOptions::new().read(true).share_mode(3).open(installed.join(manifest_file("ko-kr"))).unwrap();
        adopt_pending(&dir.0, &fields(&["game", "zh-cn"])).unwrap();
        drop(held);
        assert_eq!(raw_of("game"), game2.raw);
        assert_eq!(raw_of("zh-cn"), voices2.raw);
        assert!(installed.join(manifest_file("ko-kr")).exists(), "the folder was indeed in the way");

        // Without the copies beside the download there is nothing to go by.
        std::fs::remove_dir_all(pending_dir(&dir.0)).unwrap();
        let held = std::fs::OpenOptions::new().read(true).share_mode(3).open(installed.join(manifest_file("ko-kr"))).unwrap();
        let err = format!("{:#}", adopt_pending(&dir.0, &fields(&["game"])).unwrap_err());
        drop(held);
        assert!(err.contains("manifests-pending"), "{}", err);
    }

    #[test]
    fn uninstalling_an_unfinished_install_removes_its_files() {
        let dir = Folder::new("uninstall");
        let data = bytes(4, 2500);
        let m = manifest(&[("game.exe", &data), ("data/a.bin", &data)]);
        dir.write("game.exe", &data);
        dir.write("data/a.bin", &vec![0u8; 2500]);
        dir.write("screenshots/mine.png", b"kept");
        // Cancelled half way: no installed version, manifests still waiting.
        save_manifests(&pending_dir(&dir.0), &m);
        state("", Some("1.0")).save(&dir.0).unwrap();

        let left = uninstall(&dir.0).unwrap();
        assert!(!dir.0.join("game.exe").exists());
        assert!(!dir.0.join("data").exists());
        assert!(!dir.0.join(META_DIR).exists());
        assert!(dir.0.join("screenshots/mine.png").exists(), "what the launcher did not install stays");
        // And is said to have stayed, with its size.
        assert_eq!(left, Leftover { files: 1, bytes: 4 });
    }

    /// A game of two files, `game.exe` and `data/a.bin`, installed as version 1.0.
    fn installed(name: &str) -> Folder {
        let dir = Folder::new(name);
        let data = bytes(5, 1500);
        let m = manifest(&[("game.exe", &data), ("data/a.bin", &data)]);
        dir.write("game.exe", &data);
        dir.write("data/a.bin", &data);
        save_manifests(&dir.0.join(META_DIR).join("manifests"), &m);
        state("1.0", None).save(&dir.0).unwrap();
        dir
    }

    /// Whether the game `installed` made is all there, and on record as installed.
    fn untouched(dir: &Folder) -> bool {
        let on_record = InstallState::load(&dir.0).is_some_and(|s| s.tag == "1.0" && !s.removing);
        on_record && dir.0.join("game.exe").is_file() && dir.0.join("data/a.bin").is_file()
    }

    #[cfg(windows)]
    #[test]
    fn an_uninstall_that_cannot_finish_is_on_record_as_begun() {
        use std::os::windows::fs::OpenOptionsExt;
        let dir = installed("uninstall-busy");

        // As a running game holds its own files.
        let held = std::fs::OpenOptions::new().read(true).share_mode(0).open(dir.0.join("game.exe")).unwrap();
        let err = uninstall(&dir.0).unwrap_err();
        assert!(err.to_string().contains("1 of 2 files"), "{}", err);
        // Why the file would not go is why the uninstall did not: what the user is told.
        assert_eq!(failure::classify(&err), Some(Cause::InUse));
        assert!(dir.0.join("game.exe").exists() && !dir.0.join("data").exists());
        // No longer a game that is installed, nor an install to go on
        // with: an uninstall to finish, by the lists that are still there.
        let left = InstallState::load(&dir.0).expect("still on record, to be tried again");
        assert!(left.removing && left.tag.is_empty() && left.in_progress.is_none() && left.needs_verify);
        assert_eq!(left.fields, ["game"]);
        // Built on instead, the files are read first: none is taken for whole.
        let mode = trust(TaskKind::Install, &left, "1.0", true, false, false, false).mode;
        assert!(mode == ScanMode::Verify);
        // Nor is it finished while the file is held; it stays what it was.
        assert_eq!(failure::classify(&uninstall(&dir.0).unwrap_err()), Some(Cause::InUse));
        assert!(InstallState::load(&dir.0).is_some_and(|s| s.removing));

        drop(held);
        assert_eq!(uninstall(&dir.0).unwrap(), Leftover::default());
        assert!(!dir.0.exists(), "nothing is left, the folder included");
    }

    /// The record is the first thing an uninstall writes: where it cannot
    /// be written, the game stays whole.
    #[cfg(windows)]
    #[test]
    fn nothing_is_deleted_when_the_record_cannot_be_written() {
        use std::os::windows::fs::OpenOptionsExt;
        const SHARE_READ: u32 = 1;
        let dir = installed("uninstall-record");
        let record = dir.0.join(META_DIR).join("state.json");
        // Read by another program that lets nobody replace it meanwhile.
        let held = std::fs::OpenOptions::new().read(true).share_mode(SHARE_READ).open(&record).unwrap();
        let err = uninstall(&dir.0).unwrap_err();
        assert!(err.to_string().starts_with("cannot write the launcher's record"), "{:#}", err);
        assert!(failure::classify(&err).is_some(), "{:#}", err);
        drop(held);
        assert!(untouched(&dir));

        // Nor when it cannot even be read: that is not a folder without one.
        let held = std::fs::OpenOptions::new().read(true).share_mode(0).open(&record).unwrap();
        let err = uninstall(&dir.0).unwrap_err();
        assert!(err.to_string().starts_with("cannot read the launcher's record"), "{:#}", err);
        assert_eq!(failure::classify(&err), Some(Cause::InUse));
        drop(held);
        assert!(untouched(&dir));
        uninstall(&dir.0).unwrap();
        assert!(!dir.0.exists());
    }

    /// The lists say which files are the launcher's to delete. Without
    /// one, the game would be called uninstalled with all of it still there.
    #[cfg(windows)]
    #[test]
    fn nothing_is_deleted_by_a_list_that_cannot_be_read() {
        use std::os::windows::fs::OpenOptionsExt;
        use std::time::Duration;
        let dir = installed("uninstall-lists");
        let list = manifest_path(&dir.0, "game");
        let whole = std::fs::read(&list).unwrap();

        // Gone.
        std::fs::remove_file(&list).unwrap();
        let err = uninstall(&dir.0).unwrap_err();
        assert_eq!(failure::classify(&err), Some(Cause::NoList), "{:#}", err);
        assert!(untouched(&dir));
        // Damaged: cut off, and not a manifest at all.
        for damaged in [&whole[..whole.len() / 2], b"not a list".as_slice()] {
            std::fs::write(&list, damaged).unwrap();
            assert_eq!(failure::classify(&uninstall(&dir.0).unwrap_err()), Some(Cause::NoList));
            assert!(untouched(&dir));
        }
        std::fs::write(&list, &whole).unwrap();

        // One that waits beside an unfinished update counts as much.
        std::fs::create_dir_all(pending_dir(&dir.0)).unwrap();
        std::fs::write(pending_dir(&dir.0).join(manifest_file("game")), b"not a list").unwrap();
        assert_eq!(failure::classify(&uninstall(&dir.0).unwrap_err()), Some(Cause::NoList));
        assert!(untouched(&dir));
        std::fs::remove_dir_all(pending_dir(&dir.0)).unwrap();

        // Held by another program for longer than is waited: that program
        // is what is in the way, and what the user is told about.
        let held = std::fs::OpenOptions::new().read(true).share_mode(0).open(&list).unwrap();
        let err = uninstall(&dir.0).unwrap_err();
        assert_eq!(failure::classify(&err), Some(Cause::InUse), "{:#}", err);
        assert!(untouched(&dir));
        // Held for a moment, as by a virus scanner or a backup: waited for.
        let letting_go = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(250));
            drop(held);
        });
        assert_eq!(uninstall(&dir.0).unwrap(), Leftover::default());
        letting_go.join().unwrap();
        assert!(!dir.0.exists());
    }

    /// An uninstall that was cut short as it removed its own records, the
    /// files being gone already, is finished by the next: a list that is
    /// missing then is no reason to refuse.
    #[test]
    fn an_uninstall_cut_short_at_its_very_end_is_finished() {
        let dir = Folder::new("uninstall-end");
        dir.write("screenshots/mine.png", b"kept");
        dir.write(&format!("{}/staging/2.0/chunk", META_DIR), b"left");
        let begun = InstallState { fields: vec!["game".into(), "zh-cn".into()], needs_verify: true, removing: true, ..Default::default() };
        begun.save(&dir.0).unwrap();
        assert_eq!(uninstall(&dir.0).unwrap(), Leftover { files: 1, bytes: 4 });
        assert!(!dir.0.join(META_DIR).exists());
        // A folder with no record is not the launcher's to uninstall.
        assert!(uninstall(&dir.0).unwrap_err().to_string().contains("was not installed by this launcher"));
        assert!(dir.0.join("screenshots/mine.png").exists());
    }

    #[test]
    fn a_record_from_before_uninstalls_were_put_on_record_reads_as_ever() {
        let old: InstallState = serde_json::from_str(r#"{"tag":"4.8.0","fields":["game","zh-cn"],"in_progress":null,"preload_tag":null,"needs_verify":false}"#).unwrap();
        assert!(!old.removing && old.tag == "4.8.0");
    }

    #[cfg(windows)]
    #[test]
    fn a_record_another_program_holds_is_waited_for_only_where_waiting_is_allowed() {
        use std::os::windows::fs::OpenOptionsExt;
        use std::time::{Duration, Instant};
        const SHARING_VIOLATION: i32 = 32;
        let dir = Folder::new("held-record");
        state("1.0", None).save(&dir.0).unwrap();
        let record = dir.0.join(META_DIR).join("state.json");
        let held = std::fs::OpenOptions::new().read(true).share_mode(0).open(&record).unwrap();

        // On the interface's own thread: an error at once, not "no record".
        let began = Instant::now();
        assert_eq!(InstallState::read_once(&dir.0).unwrap_err().raw_os_error(), Some(SHARING_VIOLATION));
        assert!(began.elapsed() < Duration::from_secs(1), "{:?}", began.elapsed());
        // Behind it: read once the record is let go.
        let letting_go = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(250));
            drop(held);
        });
        let began = Instant::now();
        let read = InstallState::read(&dir.0).unwrap().expect("the record");
        assert_eq!(read.tag, "1.0");
        assert!(began.elapsed() >= Duration::from_millis(100), "it had to wait");
        letting_go.join().unwrap();

        // Either way: the record as it is, none where it does not read as
        // one, none where there is none.
        assert_eq!(InstallState::read_once(&dir.0).unwrap().map(|s| s.tag).as_deref(), Some("1.0"));
        std::fs::write(&record, b"{").unwrap();
        assert!(InstallState::read_once(&dir.0).unwrap().is_none() && InstallState::read(&dir.0).unwrap().is_none());
        std::fs::remove_file(&record).unwrap();
        assert!(InstallState::read_once(&dir.0).unwrap().is_none() && InstallState::read(&dir.0).unwrap().is_none());
    }
}
