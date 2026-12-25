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
    pub scan_cancel: Arc<AtomicBool>,
    /// Why it failed: the error as it reads, and its cause where that is
    /// one the interface has a sentence for (see `failure`).
    pub error: Mutex<Option<String>>,
    pub cause: Mutex<Option<Cause>>,
    /// Whether the user has been told how it ended: see `Shared::acknowledge_tasks`.
    pub told: AtomicBool,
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
            scan_cancel: Arc::new(AtomicBool::new(false)),
            error: Mutex::new(None),
            cause: Mutex::new(None),
            told: AtomicBool::new(false),
        })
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
            Phase::Scanning | Phase::Reusing => {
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
            "downloading" | "paused" | "stalled" => {
                let p = &task.progress;
                p.total_bytes.store(WHOLE, Ordering::Relaxed);
                p.done_bytes.store(part, Ordering::Relaxed);
                p.total_net.store(WHOLE / 2, Ordering::Relaxed);
                p.active.store(48, Ordering::Relaxed);
                p.limit.store(64, Ordering::Relaxed);
                p.edges.store(6, Ordering::Relaxed);
                p.retries.store(3, Ordering::Relaxed);
                if state == "downloading" {
                    p.speed.store(38_400_000, Ordering::Relaxed);
                    p.disk_speed.store(71_300_000, Ordering::Relaxed);
                    *p.history.lock() = (0..120).map(|i| 3.4e7 + 6.0e6 * ((i * 7 % 13) as f32 / 13.0)).collect();
                }
                if state == "stalled" {
                    *p.trouble.lock() = Some("error sending request: connection timed out".into());
                }
                task.set_paused(state == "paused");
                task.set_phase(Phase::Downloading);
            }
            "finalizing" => task.set_phase(Phase::Finalizing),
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
    pub fn cancel(&self) {
        self.scan_cancel.store(true, Ordering::Relaxed);
        self.control.cancel.cancel();
    }
    pub fn set_paused(&self, paused: bool) {
        self.control.paused.store(paused, Ordering::Relaxed);
    }
    pub fn is_paused(&self) -> bool {
        self.control.paused.load(Ordering::Relaxed)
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
/// warning since the download was last started.
fn trust(kind: TaskKind, state: &InstallState, tag: &str, fresh_foreign: bool, journal: bool, crashed: bool) -> Trust {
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
    if fresh_foreign || state.needs_verify {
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
    pub tuning: Arc<Tuning>,
    pub mem_budget: usize,
    /// The folders of other servers of the game that are installed: what
    /// they share with this one is copied from them (see `reuse`).
    pub donors: Vec<PathBuf>,
}

/// Run a task to completion and record the final phase on it.
pub async fn run(task: Arc<GameTask>, p: TaskParams) {
    let what = format!("{:?} of {} ({}, {})", task.kind, p.biz, task.game_id, p.source.key());
    crate::note!("{} begun in {}, to {}", what, p.game_dir.display(), p.branch.tag);
    let began = std::time::Instant::now();
    let res = run_inner(&task, p).await;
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
    {
        // May show a UAC prompt and wait for it, so keep it off the async workers.
        let (dir, grant) = (p.game_dir.clone(), p.grant_dir.clone());
        tokio::task::spawn_blocking(move || crate::access::ensure_writable(&dir, &grant)).await??;
    }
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
    let infos = select_manifests(&build, &p.branch, &p.audio_langs);
    if infos.is_empty() {
        bail!("no downloadable packages were returned for this game");
    }
    let manifests = load_manifests(&p.api, &infos).await?;
    if task.control.cancel.is_cancelled() {
        return Ok(Outcome::Cancelled);
    }

    let game_dir = p.game_dir.clone();
    let meta = game_dir.join(META_DIR);
    std::fs::create_dir_all(&meta)
        .with_context(|| format!("cannot create {}", meta.display()))?;
    // One task per game folder at a time, across launcher instances.
    let _lock = lock_dir(&meta)?;
    // Read and written on threads that may wait: a record another program
    // holds for a moment is waited for (see `InstallState::read`).
    let mut state = {
        let dir = game_dir.clone();
        tokio::task::spawn_blocking(move || InstallState::load(&dir)).await?.unwrap_or_default()
    };
    let journal_path = meta.join(format!("journal-{}.bin", tag));
    let staging_dir = meta.join("staging").join(&tag);

    // ---- Work out what is already on disk.
    task.set_phase(Phase::Scanning);
    let kind = task.kind;
    let has_exe = util::safe_join(&game_dir, &p.exe_name).is_some_and(|exe| exe.is_file());
    let fresh_foreign =
        state.tag.is_empty() && state.in_progress.is_none() && !journal_path.exists() && has_exe;
    let crashed = util::crashed_since(state.session_started);
    let Trust { mode, journal_only } = trust(kind, &state, &tag, fresh_foreign, journal_path.is_file(), crashed);
    if mode == ScanMode::Verify && state.in_progress.is_some() && !state.needs_verify {
        // The records of the unfinished download are about to be replaced by
        // what reading the files finds. Should that be cut short, there is
        // nothing left to go by, and the next run has to read them again.
        state.needs_verify = true;
        state.journal_complete = false;
        state.save_behind(&game_dir).await?;
    }

    let scan = task.scan.clone();
    let cancel = task.scan_cancel.clone();
    let old_fields = state.fields.clone();
    let have_installed = !state.tag.is_empty();
    let (donors, copying) = (p.donors.clone(), task.clone());
    let (early, version) = (state.clone(), tag.clone());
    let (mut plan, manifests, mode, begun) = {
        let game_dir = game_dir.clone();
        let journal_path = journal_path.clone();
        let staging_dir = staging_dir.clone();
        tokio::task::spawn_blocking(move || -> Result<_> {
            let mut mode = mode;
            let mut done = HashSet::new();
            let mut old_files = HashSet::new();
            if have_installed {
                for field in &old_fields {
                    let trusted = mode == ScanMode::Stage || (mode == ScanMode::Fast && !journal_only);
                    match load_saved_manifest(&game_dir, field) {
                        Some(old) if trusted => plan::collect_keys(&old, &mut done, &mut old_files),
                        Some(old) => plan::collect_keys(&old, &mut HashSet::new(), &mut old_files),
                        // A record of the installed version is gone, and with
                        // it the means to tell what has changed: read the files.
                        None if mode == ScanMode::Fast && !journal_only => mode = ScanMode::Verify,
                        None => {}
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
            // What another server of the game has installed here is copied
            // from there, and counts as in place like what the journal names.
            let mut begun = None;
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
                        let need = whole + 256 * 1024 * 1024;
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
                    state.save(&game_dir)?;
                    begun = Some(state);
                }
                // Where the journal is all that a resumed download goes by,
                // each file is noted in it as it arrives.
                let noted = (first || journal_only).then_some(journal_path.as_path());
                let reused = crate::reuse::copy_shared(&game_dir, &manifests, &donors, &mut done, mode == ScanMode::Fast, noted, &scan, &cancel)?;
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
            let verified = (mode == ScanMode::Verify).then(|| plan::Verified::open(&game_dir.join(META_DIR).join(VERIFIED)));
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
        let need = plan.alloc_bytes + 256 * 1024 * 1024;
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
        let _ = state.save_behind(&game_dir).await;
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
        let had = crate::channel::ensure(&p.api, p.source, &p.game_id, &game_dir, fresh, &task.control.cancel)
            .await
            .context("the Bilibili sign-in component could not be installed")?;
        if !had {
            return Ok(Outcome::Cancelled);
        }
    }
    let biz = p.biz.clone();
    let source = p.source;
    tokio::task::spawn_blocking(move || -> Result<()> {
        if kind == TaskKind::Preload {
            state.preload_tag = Some(tag.clone());
            state.save(&game_dir)?;
            return Ok(());
        }
        for f in &obsolete {
            let _ = std::fs::remove_file(f);
        }
        adopt_pending(&game_dir, &fields)?;
        state.tag = tag.clone();
        state.fields = fields;
        state.in_progress = None;
        state.needs_verify = false;
        state.journal_complete = false;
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
        write_config_ini(&game_dir, &tag, source, &biz);
        Ok(())
    })
    .await??;
    Ok(Outcome::Completed)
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

/// Keep `config.ini` in the format the official launcher writes, so the game
/// and other launchers can read the installed version.
fn write_config_ini(game_dir: &Path, tag: &str, source: Source, biz: &str) {
    let path = game_dir.join("config.ini");
    let existing = std::fs::read_to_string(&path).ok();
    let _ = std::fs::write(path, config_ini(existing.as_deref(), tag, source, biz));
}

/// What `config.ini` is to say, given what it says now. The lines that name
/// the channel are how the game knows whose accounts to sign in with.
fn config_ini(existing: Option<&str>, tag: &str, source: Source, biz: &str) -> String {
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
    if source.bilibili() {
        set.extend([("channel", channel), ("cps", cps), ("sub_channel", sub)]);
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

/// Remove an installation: only files the launcher installed are deleted.
pub fn uninstall(game_dir: &Path) -> Result<()> {
    let state = InstallState::load(game_dir)
        .ok_or_else(|| anyhow!("{} was not installed by this launcher", game_dir.display()))?;
    // Not while a task is at work in the folder, here or in another launcher.
    let lock = lock_dir(&game_dir.join(META_DIR))?;
    // The installed version's files, and those an unfinished install or
    // update has put there: its manifests wait beside it until it is done.
    let mut files = HashSet::new();
    let mut keys = HashSet::new();
    for field in &state.fields {
        if let Some(m) = load_saved_manifest(game_dir, field) {
            plan::collect_keys(&m, &mut keys, &mut files);
        }
    }
    for m in manifests_in(&pending_dir(game_dir)) {
        plan::collect_keys(&m, &mut keys, &mut files);
    }
    // And what a Bilibili edition was given to sign in with.
    files.extend(crate::channel::Record::load(game_dir).into_iter().flat_map(|r| r.files));
    let mut dirs: HashSet<PathBuf> = HashSet::new();
    let mut kept: Vec<PathBuf> = Vec::new();
    for rel in &files {
        if let Some(p) = util::safe_join(game_dir, rel) {
            match std::fs::remove_file(&p) {
                Ok(()) => {}
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(_) => kept.push(p.clone()),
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
    if let Some(first) = kept.first() {
        // The record stays, so that what is left can be removed by trying
        // again once whatever holds the files (the game?) has let go.
        bail!(
            "{} of {} files could not be deleted, for example {}",
            kept.len(),
            files.len(),
            first.display()
        );
    }
    let _ = std::fs::remove_file(game_dir.join("config.ini"));
    drop(lock);
    let _ = std::fs::remove_dir_all(game_dir.join(META_DIR));
    let _ = std::fs::remove_dir(game_dir);
    Ok(())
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

/// Whether one of two folders is the other or lies inside it, or that
/// cannot be ruled out. Windows takes `D:\Games` and `d:\games` for one
/// folder, and a folder can be reached by other names than its own (a
/// link, a short name); comparing the paths as written misses all of that,
/// and moving a game into a folder of its own ends with both gone.
pub fn overlapping(a: &Path, b: &Path) -> bool {
    let (Some(a), Some(b)) = (resolved(a), resolved(b)) else { return true };
    let fold = |p: &Path| format!("{}\\", p.to_string_lossy().trim_end_matches('\\').to_lowercase());
    let (a, b) = (fold(&a), fold(&b));
    a.starts_with(&b) || b.starts_with(&a)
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

/// `moved` is called once the game is whole at `to`, before what is left
/// of it at `from` is deleted: from then on `to` is where it lives.
fn move_install(task: &GameTask, from: &Path, to: &Path, grant: &Path, moved: &dyn Fn()) -> Result<Outcome> {
    if !from.is_dir() {
        bail!("{} does not exist", from.display());
    }
    if overlapping(from, to) {
        bail!("the new folder must be outside the current one, and the current one outside it");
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
        if std::fs::rename(from, to).is_ok() {
            moved();
            return Ok(Outcome::Completed);
        }
        // Not to be renamed after all (something in it is in use, or the
        // folder above the target is not ours to write in): copied, then,
        // into the folder as it was made.
        crate::access::ensure_writable(to, grant)?;
    }

    // Copy, check, then delete the original.
    let (dirs, files) = list_files(from).inspect_err(|_| {
        // Nothing has been copied: the empty folder made for it goes again.
        let _ = std::fs::remove_dir(to);
    })?;
    let total: u64 = files.iter().map(|f| f.1).sum();
    if let Some(free) = util::disk_free(to.parent().unwrap_or(to)) {
        if free < total {
            return Err(failure::no_space(total, free));
        }
    }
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
        Ok(Outcome::Completed)
    };
    // The speed shown is sampled here once a second while the copy runs.
    let outcome = std::thread::scope(|scope| {
        let sampler = scope.spawn(|| {
            let mut last = 0u64;
            while task.phase() == Phase::Downloading {
                std::thread::sleep(std::time::Duration::from_secs(1));
                let done = task.progress.done_bytes.load(Ordering::Relaxed);
                task.progress.speed.store(done - last, Ordering::Relaxed);
                task.progress.disk_speed.store(done - last, Ordering::Relaxed);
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
            // The copy is complete and checked: the game is at `to` from
            // here on, and said to be before the original goes, which takes
            // a while and may be cut short.
            moved();
            // Asked once more, now that both exist: deleting the original
            // must not be deleting the copy.
            if !overlapping(from, to) {
                // A file that cannot be deleted is left behind rather than failing the move.
                let _ = std::fs::remove_dir_all(from);
            }
            Ok(Outcome::Completed)
        }
        other => {
            // Nothing was there before, so everything in it is ours to remove.
            let _ = std::fs::remove_dir_all(to);
            other
        }
    }
}

/// Move the installation in `from` to `to` and record the result on `task`.
/// Returns whether the game now lives in `to`. Blocking; run it off the UI
/// and async threads.
pub fn run_move(task: &Arc<GameTask>, from: &Path, to: &Path, grant: &Path, moved: &dyn Fn()) -> bool {
    task.set_phase(Phase::Preparing);
    let what = format!("move of {} from {} to {}", task.game_id, from.display(), to.display());
    crate::note!("{} begun", what);
    match move_install(task, from, to, grant, moved) {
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
        bail!("usage: hoyomi move-folder <from> <to>");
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
    let moved = run_move(&task, &from, &to, &to, &|| {});
    let _ = printer.join();
    let copied = task.progress.total_bytes.load(Ordering::Relaxed);
    match task.phase() {
        Phase::Done if copied == 0 => println!("moved (renamed)"),
        Phase::Done => println!("moved ({} copied)", util::fmt_bytes(copied)),
        Phase::Cancelled => println!("cancelled"),
        _ => bail!("{}", task.error.lock().clone().unwrap_or_default()),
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
        assert_eq!(scan(&plan::Verified::open_at(&notes, 1000, |_| false)), 1);

        // Told apart from "read again" by a change that leaves no trace in
        // length or time: a scan that goes by its notes does not see it.
        overwrite("a.pck", &bad_a, true);
        assert_eq!(scan(&plan::Verified::open_at(&notes, 2000, |_| false)), 1, "a.pck was not read again");
        // The file that was not whole is read every time: once put right, it is found right.
        overwrite("c.pck", &c, true);
        assert_eq!(scan(&plan::Verified::open_at(&notes, 2000, |_| false)), 0);

        // A file written to since is read again.
        overwrite("b.pck", &bytes(9, 1800), false);
        assert_eq!(scan(&plan::Verified::open_at(&notes, 3000, |_| false)), 2, "both chunks of b.pck");
        // So is everything once the computer has gone down since the notes were begun...
        assert_eq!(scan(&plan::Verified::open_at(&notes, 4000, |since| since == 1000)), 3, "and the one of a.pck");
        // ... which begins them anew.
        overwrite("a.pck", &a, true);
        overwrite("b.pck", &b, true);
        assert_eq!(scan(&plan::Verified::open_at(&notes, 5000, |since| since < 4000)), 0);
        // Without notes, as ever.
        overwrite("a.pck", &bad_a, true);
        assert_eq!(plan_for(&dir.0, &m, &none, &no_files, ScanMode::Verify).chunks.len(), 1);

        // Notes cut off in the middle of a record lose that record only.
        overwrite("a.pck", &a, false);
        assert_eq!(scan(&plan::Verified::open_at(&notes, 6000, |_| false)), 0);
        let whole = std::fs::read(&notes).unwrap();
        assert_eq!(whole.len() % 24, 0);
        std::fs::write(&notes, &whole[..whole.len() - 7]).unwrap();
        overwrite("b.pck", &bytes(9, 1800), true);
        let after = scan(&plan::Verified::open_at(&notes, 6000, |_| false));
        assert!(after == 0 || after == 2, "b.pck is gone by, or read again, whichever record was cut");
        assert_eq!(std::fs::read(&notes).unwrap().len() % 24, 0);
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
            let t = trust(kind, s, "2.0", foreign, journal, crashed);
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
        assert!(!run_move(&task, &game, &to, &to, &|| panic!("nothing was moved")));
        assert_eq!(std::fs::read(game.join("Data").join("a.bin")).unwrap(), b"data");
        assert!(!game.join("new").exists());

        // A real move says where the game is before the old folder goes.
        let told = std::cell::Cell::new(false);
        let task = GameTask::new(TaskKind::Move, String::new(), String::new());
        assert!(run_move(&task, &game, &other, &other, &|| {
            assert!(other.join("Data").join("a.bin").is_file());
            told.set(true);
        }));
        assert!(told.get() && !game.exists());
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

        uninstall(&dir.0).unwrap();
        assert!(!dir.0.join("game.exe").exists());
        assert!(!dir.0.join("data").exists());
        assert!(!dir.0.join(META_DIR).exists());
        assert!(dir.0.join("screenshots/mine.png").exists(), "what the launcher did not install stays");
    }

    #[cfg(windows)]
    #[test]
    fn an_uninstall_that_cannot_finish_keeps_its_record() {
        use std::os::windows::fs::OpenOptionsExt;
        let dir = Folder::new("uninstall-busy");
        let data = bytes(5, 1500);
        let m = manifest(&[("game.exe", &data), ("data/a.bin", &data)]);
        dir.write("game.exe", &data);
        dir.write("data/a.bin", &data);
        save_manifests(&dir.0.join(META_DIR).join("manifests"), &m);
        state("1.0", None).save(&dir.0).unwrap();

        // As a running game holds its own files.
        let held = std::fs::OpenOptions::new().read(true).share_mode(0).open(dir.0.join("game.exe")).unwrap();
        let err = uninstall(&dir.0).unwrap_err().to_string();
        assert!(err.contains("1 of 2 files"), "{}", err);
        assert!(dir.0.join("game.exe").exists());
        assert!(InstallState::load(&dir.0).is_some(), "still on record, to be tried again");
        drop(held);
        uninstall(&dir.0).unwrap();
        assert!(!dir.0.join("game.exe").exists());
        assert!(!dir.0.join(META_DIR).exists());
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
