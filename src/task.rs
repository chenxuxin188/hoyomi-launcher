//! Install / update / repair / pre-download tasks built on the Sophon engine.

use crate::api::{Api, Branch, Region, SophonBuild, SophonManifestInfo};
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

pub const META_DIR: &str = ".hoyomi";
const LANGS: [&str; 4] = ["zh-cn", "en-us", "ja-jp", "ko-kr"];

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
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
            _ => Phase::Cancelled,
        }
    }
    pub fn is_final(self) -> bool {
        matches!(self, Phase::Done | Phase::Failed | Phase::Cancelled)
    }
}

pub struct GameTask {
    pub kind: TaskKind,
    pub game_id: String,
    phase: AtomicU8,
    pub progress: Arc<Progress>,
    pub scan: Arc<ScanProgress>,
    pub control: Arc<Control>,
    pub scan_cancel: Arc<AtomicBool>,
    pub error: Mutex<Option<String>>,
}

impl GameTask {
    pub fn new(kind: TaskKind, game_id: String) -> Arc<Self> {
        Arc::new(Self {
            kind,
            game_id,
            phase: AtomicU8::new(Phase::Preparing as u8),
            progress: Arc::new(Progress::default()),
            scan: Arc::new(ScanProgress::default()),
            control: Arc::new(Control::default()),
            scan_cancel: Arc::new(AtomicBool::new(false)),
            error: Mutex::new(None),
        })
    }
    pub fn phase(&self) -> Phase {
        Phase::from_u8(self.phase.load(Ordering::Relaxed))
    }
    fn set_phase(&self, p: Phase) {
        self.phase.store(p as u8, Ordering::Relaxed);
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
}

impl InstallState {
    pub fn load(game_dir: &Path) -> Option<Self> {
        let data = std::fs::read(game_dir.join(META_DIR).join("state.json")).ok()?;
        serde_json::from_slice(&data).ok()
    }
    pub fn save(&self, game_dir: &Path) -> Result<()> {
        let dir = game_dir.join(META_DIR);
        std::fs::create_dir_all(&dir)?;
        let tmp = dir.join("state.json.tmp");
        std::fs::write(&tmp, serde_json::to_vec_pretty(self)?)?;
        std::fs::rename(&tmp, dir.join("state.json"))?;
        Ok(())
    }
}

fn manifest_path(game_dir: &Path, field: &str) -> PathBuf {
    let safe: String = field
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() || c == '-' || c == '_' { c } else { '_' })
        .collect();
    game_dir.join(META_DIR).join("manifests").join(format!("{}.pb.zst", safe))
}

fn load_saved_manifest(game_dir: &Path, field: &str) -> Option<crate::sophon::proto::SophonManifestProto> {
    let data = std::fs::read(manifest_path(game_dir, field)).ok()?;
    let raw = zstd::stream::decode_all(&data[..]).ok()?;
    decode_manifest(&raw).ok()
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
                cat.map_or(false, |c| c.kind == "CATEGORY_TYPE_AUDIO") || is_lang_field(field);
            if is_audio {
                langs
                    .iter()
                    .any(|l| field == l || field.starts_with(&format!("{}-", l)))
            } else {
                cat.map_or(true, |c| {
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
    pub region: Region,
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
}

/// Run a task to completion and record the final phase on it.
pub async fn run(task: Arc<GameTask>, p: TaskParams) {
    let res = run_inner(&task, p).await;
    match res {
        Ok(Outcome::Completed) => task.set_phase(Phase::Done),
        Ok(Outcome::Cancelled) => task.set_phase(Phase::Cancelled),
        Err(e) => {
            if task.control.cancel.is_cancelled() && task.scan_cancel.load(Ordering::Relaxed) {
                task.set_phase(Phase::Cancelled);
            } else {
                *task.error.lock() = Some(format!("{:#}", e));
                task.set_phase(Phase::Failed);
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
    let build = p
        .api
        .sophon_build(p.region, &p.branch)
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
    let mut state = InstallState::load(&game_dir).unwrap_or_default();
    let journal_path = meta.join(format!("journal-{}.bin", tag));
    let staging_dir = meta.join("staging").join(&tag);

    // ---- Work out what is already on disk.
    task.set_phase(Phase::Scanning);
    let kind = task.kind;
    let has_exe = !p.exe_name.is_empty() && game_dir.join(&p.exe_name).is_file();
    let fresh_foreign =
        state.tag.is_empty() && state.in_progress.is_none() && !journal_path.exists() && has_exe;
    let mode = match kind {
        TaskKind::Preload => ScanMode::Stage,
        TaskKind::Repair => ScanMode::Verify,
        // Files from another launcher with no record of ours, or an
        // interrupted repair: verify them.
        _ if fresh_foreign || state.needs_verify => ScanMode::Verify,
        _ => ScanMode::Fast,
    };
    if kind == TaskKind::Repair {
        let _ = std::fs::remove_file(&journal_path);
    }

    let scan = task.scan.clone();
    let cancel = task.scan_cancel.clone();
    let old_fields = state.fields.clone();
    let have_installed = !state.tag.is_empty();
    let (plan, manifests) = {
        let game_dir = game_dir.clone();
        let journal_path = journal_path.clone();
        let staging_dir = staging_dir.clone();
        tokio::task::spawn_blocking(move || -> Result<_> {
            let mut done = HashSet::new();
            let mut old_files = HashSet::new();
            if have_installed {
                for field in &old_fields {
                    if let Some(old) = load_saved_manifest(&game_dir, field) {
                        if mode == ScanMode::Verify {
                            let mut unused = HashSet::new();
                            plan::collect_keys(&old, &mut unused, &mut old_files);
                        } else {
                            plan::collect_keys(&old, &mut done, &mut old_files);
                        }
                    }
                }
            }
            if mode == ScanMode::Fast {
                done.extend(engine::read_journal(&journal_path));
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
            let plan = plan::build_plan(PlanInput {
                root: &game_dir,
                manifests: &manifests,
                done: &done,
                old_files: &old_files,
                staged: &staged,
                mode,
                scan: &scan,
                cancel: &cancel,
            })?;
            Ok((plan, manifests))
        })
        .await??
    };
    if task.control.cancel.is_cancelled() {
        return Ok(Outcome::Cancelled);
    }

    // ---- Disk space.
    if let Some(free) = util::disk_free(&game_dir) {
        let need = plan.alloc_bytes + 256 * 1024 * 1024;
        if plan.alloc_bytes > 0 && free < need {
            bail!(
                "not enough disk space: {} needed, {} free",
                util::fmt_bytes(need),
                util::fmt_bytes(free)
            );
        }
    }

    if kind != TaskKind::Preload {
        state.in_progress = Some(tag.clone());
        if mode == ScanMode::Verify {
            state.needs_verify = true;
        }
        state.save(&game_dir)?;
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
    let outcome = engine::run(
        plan,
        cfg,
        p.tuning.clone(),
        task.progress.clone(),
        task.control.clone(),
    )
    .await?;
    if outcome == Outcome::Cancelled {
        return Ok(outcome);
    }

    // ---- Finalize.
    task.set_phase(Phase::Finalizing);
    let fields: Vec<String> = manifests.iter().map(|m| m.field.clone()).collect();
    let biz = p.biz.clone();
    let region = p.region;
    tokio::task::spawn_blocking(move || -> Result<()> {
        if kind == TaskKind::Preload {
            state.preload_tag = Some(tag.clone());
            state.save(&game_dir)?;
            return Ok(());
        }
        for f in &obsolete {
            let _ = std::fs::remove_file(f);
        }
        let mdir = game_dir.join(META_DIR).join("manifests");
        let _ = std::fs::remove_dir_all(&mdir);
        std::fs::create_dir_all(&mdir)?;
        for m in &manifests {
            let packed = zstd::stream::encode_all(&m.raw[..], 3)?;
            std::fs::write(manifest_path(&game_dir, &m.field), packed)?;
        }
        state.tag = tag.clone();
        state.fields = fields;
        state.in_progress = None;
        state.needs_verify = false;
        state.preload_tag = None;
        state.save(&game_dir)?;
        // Clean up resume data and pre-downloaded chunks.
        if let Ok(rd) = std::fs::read_dir(game_dir.join(META_DIR)) {
            for e in rd.flatten() {
                let name = e.file_name().to_string_lossy().to_string();
                if name.starts_with("journal-") {
                    let _ = std::fs::remove_file(e.path());
                }
            }
        }
        let _ = std::fs::remove_dir_all(game_dir.join(META_DIR).join("staging"));
        write_config_ini(&game_dir, &tag, region, &biz);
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
    opts.open(meta.join("lock")).map_err(|_| {
        anyhow!("another launcher instance is already working on this game folder")
    })
}

/// Keep `config.ini` in the format the official launcher writes, so the game
/// and other launchers can read the installed version.
fn write_config_ini(game_dir: &Path, tag: &str, region: Region, biz: &str) {
    let path = game_dir.join("config.ini");
    let content = match std::fs::read_to_string(&path) {
        Ok(existing) => {
            let mut found = false;
            let mut lines: Vec<String> = existing
                .lines()
                .map(|l| {
                    if l.trim_start().starts_with("game_version") {
                        found = true;
                        format!("game_version={}", tag)
                    } else {
                        l.to_string()
                    }
                })
                .collect();
            if !found {
                lines.push(format!("game_version={}", tag));
            }
            lines.join("\r\n") + "\r\n"
        }
        Err(_) => {
            let (cps, sub) = match region {
                Region::Global => ("hoyoverse", 0),
                Region::China => ("mihoyo", 1),
            };
            format!(
                "[General]\r\nchannel=1\r\ncps={}\r\ngame_version={}\r\nsub_channel={}\r\ngame_biz={}\r\n",
                cps, tag, sub, biz
            )
        }
    };
    let _ = std::fs::write(path, content);
}

/// Remove an installation: only files the launcher installed are deleted.
pub fn uninstall(game_dir: &Path) -> Result<()> {
    let state = InstallState::load(game_dir)
        .ok_or_else(|| anyhow!("{} was not installed by this launcher", game_dir.display()))?;
    let mut files = HashSet::new();
    let mut keys = HashSet::new();
    for field in &state.fields {
        if let Some(m) = load_saved_manifest(game_dir, field) {
            plan::collect_keys(&m, &mut keys, &mut files);
        }
    }
    let mut dirs: Vec<PathBuf> = Vec::new();
    for rel in &files {
        if let Some(p) = util::safe_join(game_dir, rel) {
            let _ = std::fs::remove_file(&p);
            let mut d = p.parent().map(|x| x.to_path_buf());
            while let Some(dir) = d {
                if dir == game_dir || !dir.starts_with(game_dir) {
                    break;
                }
                if !dirs.contains(&dir) {
                    dirs.push(dir.clone());
                }
                d = dir.parent().map(|x| x.to_path_buf());
            }
        }
    }
    let _ = std::fs::remove_file(game_dir.join("config.ini"));
    let _ = std::fs::remove_dir_all(game_dir.join(META_DIR));
    // Deepest folders first; only empty ones are removed.
    dirs.sort_by_key(|d| std::cmp::Reverse(d.components().count()));
    for d in dirs {
        let _ = std::fs::remove_dir(d);
    }
    let _ = std::fs::remove_dir(game_dir);
    Ok(())
}

// ------------------------------------------------------------ moving an installation

/// Every folder and file below `dir`, relative to it; files with their size.
fn list_files(dir: &Path) -> Result<(Vec<PathBuf>, Vec<(PathBuf, u64)>)> {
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
    Ok(Outcome::Completed)
}

fn move_install(task: &GameTask, from: &Path, to: &Path, grant: &Path) -> Result<Outcome> {
    if !from.is_dir() {
        bail!("{} does not exist", from.display());
    }
    if to == from || to.starts_with(from) || from.starts_with(to) {
        bail!("the new folder must be outside the current one, and the current one outside it");
    }
    if to.exists() && (!to.is_dir() || std::fs::read_dir(to)?.next().is_some()) {
        bail!("{} already exists and is not empty", to.display());
    }
    // Creates the folder, asking for administrator rights where needed.
    crate::access::ensure_writable(to, grant)?;

    // On the same drive a rename moves everything at once. It needs the
    // target not to exist, so the folder just created is taken away again.
    std::fs::remove_dir(to)?;
    if std::fs::rename(from, to).is_ok() {
        return Ok(Outcome::Completed);
    }

    // Another drive: copy, check, then delete the original.
    let (dirs, files) = list_files(from)?;
    let total: u64 = files.iter().map(|f| f.1).sum();
    if let Some(free) = util::disk_free(to.parent().unwrap_or(to)) {
        if free < total {
            bail!(
                "not enough space: {} needed, {} free",
                util::fmt_bytes(total),
                util::fmt_bytes(free)
            );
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
            // The copy is complete and checked; the original can go. A file
            // that cannot be deleted is left behind rather than failing the move.
            let _ = std::fs::remove_dir_all(from);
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
pub fn run_move(task: &Arc<GameTask>, from: &Path, to: &Path, grant: &Path) -> bool {
    task.set_phase(Phase::Preparing);
    match move_install(task, from, to, grant) {
        Ok(Outcome::Completed) => {
            task.set_phase(Phase::Done);
            true
        }
        Ok(Outcome::Cancelled) => {
            task.set_phase(Phase::Cancelled);
            false
        }
        Err(e) => {
            *task.error.lock() = Some(format!("{:#}", e));
            task.set_phase(Phase::Failed);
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
    let task = GameTask::new(TaskKind::Move, String::new());
    let (from, to) = (PathBuf::from(from), PathBuf::from(to));
    let watcher = task.clone();
    // HOYOMI_DEBUG_CANCEL_AT=<bytes>: cancel once that much has been copied.
    let cancel_at: Option<u64> = std::env::var("HOYOMI_DEBUG_CANCEL_AT").ok().and_then(|v| v.parse().ok());
    let printer = std::thread::spawn(move || {
        while !watcher.phase().is_final() {
            std::thread::sleep(std::time::Duration::from_millis(50));
            let done = watcher.progress.done_bytes.load(Ordering::Relaxed);
            if cancel_at.is_some_and(|at| done >= at) {
                watcher.cancel();
            }
        }
    });
    let moved = run_move(&task, &from, &to, &to);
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
