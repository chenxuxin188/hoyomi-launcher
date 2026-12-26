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

mod folder;
mod moving;
mod record;
mod steps;
mod tidy;
mod uninstall;
pub use folder::*;
pub use moving::*;
pub use record::*;
use steps::*;
pub use tidy::*;
pub use uninstall::*;

/// How long the notes of a "Verify & repair" are gone by, from when one
/// last began them or went on with them (see `plan::Verified::open`): long
/// enough for one that is paused, fails on the network and is tried again,
/// or is carried over an update of the launcher; short enough that one
/// asked for again another day, because the game still misbehaves, reads
/// every file.
const REPAIR_NOTES_SECS: i64 = 6 * 3600;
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

/// The lists of the version `branch` names, of the game itself and of the
/// voice packs `langs`: what a task works towards.
async fn fetch_lists(api: &Api, source: Source, branch: &Branch, langs: &[String]) -> Result<Vec<LoadedManifest>> {
    let build = api.sophon_build(source.region(), branch).await.context("failed to query the Sophon build")?;
    let infos = select_manifests(&build, branch, langs);
    if infos.is_empty() {
        bail!("no downloadable packages were returned for this game");
    }
    load_manifests(api, &infos).await
}

/// What `asked` comes to, or `None` as soon as `stop` is set off: it is
/// then let go of where it stands. For what may be let go of, as a question
/// to a server may.
pub(crate) async fn unless_stopped<T>(stop: &tokio_util::sync::CancellationToken, asked: impl std::future::Future<Output = Result<T>>) -> Result<Option<T>> {
    tokio::select! {
        biased;
        _ = stop.cancelled() => Ok(None),
        answer = asked => answer.map(Some),
    }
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
    let _lock = claim(game_dir)?;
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

#[cfg(test)]
mod tests;
