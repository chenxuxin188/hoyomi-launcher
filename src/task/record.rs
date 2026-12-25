//! What the launcher has on record of an installation, in the game folder's
//! `.hoyomi`: its state, the lists of the files it was installed from and
//! those of an update under way.

use super::*;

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
    pub(super) fn for_task(game_dir: &Path) -> Result<Option<Self>> {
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
    pub(super) async fn save_behind(&self, game_dir: &Path) -> Result<()> {
        let (state, dir) = (self.clone(), game_dir.to_path_buf());
        tokio::task::spawn_blocking(move || state.save(&dir)).await?
    }
}

/// How the files in a game folder are to be compared with a version's
/// manifests, given what is on record about the folder.
pub(super) struct Trust {
    pub(super) mode: ScanMode,
    /// In `Fast` mode: only the journal counts, not the installed manifests.
    pub(super) journal_only: bool,
}

/// What a task of `kind` towards version `tag` may take for granted.
/// `fresh_foreign`: a game is there, and no record of ours. `journal`: the
/// resume journal for `tag` exists. `crashed`: the computer went down without
/// warning since the download was last started. `distrust`: the folder's
/// drive went from under a download, and the record could not be made to
/// say so (see `TaskParams::distrust`).
pub(super) fn trust(kind: TaskKind, state: &InstallState, tag: &str, fresh_foreign: bool, journal: bool, crashed: bool, distrust: bool) -> Trust {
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
pub(super) fn nothing_to_doubt(recorded: bool, journal: bool, has_exe: bool) -> bool {
    !recorded && !journal && !has_exe
}

/// The folder a download's manifests wait in until it is finished; they
/// name the files it has put there, which an uninstall has to know.
pub(super) fn pending_dir(game_dir: &Path) -> PathBuf {
    game_dir.join(META_DIR).join("manifests-pending")
}

pub(super) fn manifest_file(field: &str) -> String {
    let safe: String = field
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() || c == '-' || c == '_' { c } else { '_' })
        .collect();
    format!("{}.pb.zst", safe)
}

/// Every manifest stored in `dir` that can still be read.
pub(super) fn manifests_in(dir: &Path) -> Vec<crate::sophon::proto::SophonManifestProto> {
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
pub(super) fn write_pending<'a>(game_dir: &Path, manifests: impl Iterator<Item = (&'a str, &'a [u8])>) -> Result<()> {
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
pub(super) fn adopt_pending(game_dir: &Path, fields: &[String]) -> Result<()> {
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
pub(super) fn forget_notes(game_dir: &Path) -> std::io::Result<()> {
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
pub(super) fn put_in_doubt(game_dir: &Path) -> Result<()> {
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
pub(super) fn write_journal(path: &Path, keys: &[u64]) -> Result<()> {
    let mut data = Vec::with_capacity(keys.len() * 8);
    for k in keys {
        data.extend_from_slice(&k.to_le_bytes());
    }
    util::write_atomic_patiently(path, &data).with_context(|| format!("cannot write {}", path.display()))
}

pub(super) fn manifest_path(game_dir: &Path, field: &str) -> PathBuf {
    game_dir.join(META_DIR).join("manifests").join(manifest_file(field))
}

pub(crate) fn load_saved_manifest(game_dir: &Path, field: &str) -> Option<crate::sophon::proto::SophonManifestProto> {
    let data = std::fs::read(manifest_path(game_dir, field)).ok()?;
    let raw = zstd::stream::decode_all(&data[..]).ok()?;
    decode_manifest(&raw).ok()
}

/// The error for a list of the game's files that is gone or damaged: an
/// uninstall deletes by these lists, and says so before it deletes anything.
pub(super) fn no_list(path: &Path, why: impl std::fmt::Display) -> anyhow::Error {
    failure::marked(
        Cause::NoList,
        format!("the list of the game's files at {} cannot be read ({}); nothing was deleted", path.display(), why),
    )
}

/// The manifest stored at `path`, for an uninstall, which deletes by it:
/// one that another program holds for a moment is waited for rather than
/// taken for none, and one that is damaged is an error, not a list of
/// nothing. `None`: there is no such file.
pub(super) fn read_list(path: &Path) -> Result<Option<crate::sophon::proto::SophonManifestProto>> {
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
pub(super) fn lists_in(dir: &Path) -> Result<Vec<crate::sophon::proto::SophonManifestProto>> {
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
