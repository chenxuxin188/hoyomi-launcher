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

mod moving;
mod record;
mod uninstall;
pub use moving::*;
pub use record::*;
pub use uninstall::*;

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
    /// The version the servers offer to be fetched ahead, where they are
    /// known to offer one: what is there of it already is kept (see
    /// `still_of_use`).
    pub offered: Option<String>,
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
    let offered = p.offered.clone();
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
        // Before the version counts as installed: cut short after this, the
        // task is gone on with and writes it again.
        settle_config_ini(&game_dir, &tag, source, &biz, from.is_some())?;
        adopt_pending(&game_dir, &fields)?;
        state.tag = tag.clone();
        state.server = Some(server);
        state.fields = fields;
        state.in_progress = None;
        state.needs_verify = false;
        state.journal_complete = false;
        state.removing = false;
        // A pre-download of the version after this one is still good.
        let preloaded = state.preload_tag.take().filter(|next| still_of_use(next, &tag, Some(next), offered.as_deref()));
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
        clear_staging(&game_dir, &tag, preloaded.as_deref(), offered.as_deref());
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
fn clear_staging(game_dir: &Path, installed: &str, preloaded: Option<&str>, offered: Option<&str>) {
    let staging = game_dir.join(META_DIR).join("staging");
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

/// `write_config_ini`, and what it means to a task that it could not be
/// done. A Bilibili edition, or a game that was another server's until now
/// (`converted`), would sign in with the wrong accounts by what the file
/// says or lacks: that is not a game that is installed, and the task fails,
/// to be tried again. To any other the file is a courtesy.
fn settle_config_ini(game_dir: &Path, tag: &str, source: Source, biz: &str, converted: bool) -> Result<()> {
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
    let path = game_dir.join("config.ini");
    let there = match crate::fsx::patiently("reading", &path, || std::fs::read(&path)) {
        Ok(data) => Some(data),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
        Err(e) => return Err(anyhow::Error::new(e).context(format!("cannot read {}", path.display()))),
    };
    // Each byte is taken for a character and put back as that byte: what is
    // looked for and put in is plain ASCII, and the rest is to stay as it
    // is in whatever encoding it was written, a Chinese one as like as not.
    let existing: Option<String> = match &there {
        // No text of that kind: two bytes to a character, or the zeros a
        // power cut leaves. Kept beside the records, for whoever misses it.
        Some(data) if data.contains(&0) => {
            let aside = game_dir.join(META_DIR).join("config.ini.old");
            crate::note!("{} is not a text the launcher can read: it is written anew, and what was there is kept as {}", path.display(), aside.display());
            util::write_atomic_patiently(&aside, data).with_context(|| format!("cannot write {}", aside.display()))?;
            None
        }
        Some(data) => Some(data.iter().map(|b| *b as char).collect()),
        None => None,
    };
    let text: Vec<u8> = config_ini_as(existing.as_deref(), tag, source, biz, converted).chars().map(|c| c as u8).collect();
    // One that says it all already is left alone: it may be read-only.
    if there.as_deref() == Some(text.as_slice()) {
        return Ok(());
    }
    util::write_atomic_patiently(&path, &text).with_context(|| format!("cannot write {}", path.display())).inspect_err(|_| {
        // What was to take its place: nothing would come back for it, and
        // an uninstall does not know it.
        let _ = std::fs::remove_file(game_dir.join("config.ini.tmp"));
    })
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

#[cfg(test)]
mod tests;
