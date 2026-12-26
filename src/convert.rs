//! A game installed for one server is made into the same game for another
//! where it stands: the editions of a game are mostly the same files, and
//! only what differs is fetched. The folder holds one server's game at a
//! time; which, is on record in it (`InstallState::server`).
//!
//! A conversion is a download like an update, towards the other server's
//! lists (see `task::run`). What is done here comes before it:
//!
//! * The files of the server left behind that the other has no use for are
//!   kept, under `.hoyomi\swap\<that server's id>`, each by what it holds
//!   (its MD5 and length), for the day the game is converted back.
//! * Files the other server has under another name (the data folder of
//!   Genshin Impact is `YuanShen_Data` on one side and `GenshinImpact_Data`
//!   on the other) are renamed, not fetched; and what was kept of the
//!   server converted to is put back.
//! * What the game itself has put beside files that were renamed goes with
//!   them.
//!
//! What is kept is only ever used by what it holds. The server it was kept
//! for may have had three versions since: a file is put back only where
//! that server's lists of today name a file of exactly that MD5 and length,
//! and only once it has been read and found to be that. The rest of what
//! was kept for a server goes when the game has been converted to it, and
//! what a new version has left no use for goes when the game is updated
//! (`prune`).

use crate::reuse::{copy_one, put_in_place, Content};
use crate::sophon::plan::{chunk_key, ScanProgress};
use crate::sophon::proto::{AssetProperty, SophonManifestProto};
use crate::sophon::LoadedManifest;
use crate::task::GameFolder;
use crate::util::{hex_to_md5, safe_join};
use anyhow::{bail, Result};
use md5::{Digest, Md5};
use std::collections::{HashMap, HashSet};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

/// The games that are offered to be converted, by what they are called on
/// all their servers alike: those whose servers differ by less than a
/// gigabyte. (Zenless Zone Zero differs by ten, Honkai Impact 3rd by most
/// of the game.)
const GAMES: [&str; 3] = ["hyg", "hk4e", "hkrpg"];

/// Whether the game `key` is one that is converted between its servers.
pub fn offered(key: &str) -> bool {
    GAMES.contains(&key)
}

/// Where the files of the server `server` are kept in the game folder
/// `root` while the game there is another server's.
pub fn kept_dir(root: &Path, server: &str) -> PathBuf {
    GameFolder(root).swap().join(server)
}

/// The name a file is kept under: what it holds.
fn kept_name(content: &Content) -> String {
    let mut name: String = content.0.iter().map(|b| format!("{:02x}", b)).collect();
    name.push_str(&format!("-{}", content.1));
    name
}

/// A file name as Windows compares it (as `plan` has it).
fn fold(name: &str) -> String {
    name.replace('\\', "/").to_lowercase()
}

fn content_of(a: &AssetProperty) -> Option<Content> {
    if a.is_dir() || a.asset_size <= 0 {
        return None;
    }
    Some((hex_to_md5(&a.asset_hash_md5)?, a.asset_size as u64))
}

fn length(path: &Path) -> Option<u64> {
    std::fs::metadata(path).ok().filter(|m| m.is_file()).map(|m| m.len())
}

/// A file as one of the lists names it.
struct Listed<'a> {
    asset: &'a AssetProperty,
    path: PathBuf,
    content: Content,
}

/// The files of `assets`, the first of each name.
fn listed<'a>(root: &Path, assets: impl Iterator<Item = &'a AssetProperty>) -> Vec<Listed<'a>> {
    let mut seen = HashSet::new();
    assets
        .filter_map(|a| {
            let content = content_of(a)?;
            let path = safe_join(root, &a.asset_name)?;
            seen.insert(fold(&a.asset_name)).then_some(Listed { asset: a, path, content })
        })
        .collect()
}

/// What `bring_over` did.
#[derive(Default, Debug, PartialEq)]
pub struct Brought {
    /// Files of the server left behind that were kept.
    pub kept: u64,
    pub kept_bytes: u64,
    /// Files that the other server has under another name.
    pub renamed: u64,
    /// Files put back from what was kept of the server converted to.
    pub restored: u64,
    pub restored_bytes: u64,
    /// Files of neither server's lists that followed a folder renamed.
    pub followed: u64,
}

/// Whether `path` holds `content`. What is read is added to `read`.
fn holds(path: &Path, content: Content, buf: &mut [u8], progress: &ScanProgress, cancel: &AtomicBool) -> bool {
    let mut run = || -> std::io::Result<bool> {
        let mut file = std::fs::File::open(path)?;
        if file.metadata()?.len() != content.1 {
            return Ok(false);
        }
        let mut hash = Md5::new();
        loop {
            if cancel.load(Ordering::Relaxed) {
                return Ok(false);
            }
            let n = file.read(buf)?;
            if n == 0 {
                break;
            }
            hash.update(&buf[..n]);
            progress.done.fetch_add(n as u64, Ordering::Relaxed);
        }
        Ok(hash.finalize()[..] == content.0)
    };
    run().unwrap_or(false)
}

/// Makes ready, in the game folder `root`, the conversion of the game from
/// the server `from`, whose lists of the installed version are `had`, to
/// the server `to`, whose lists `wanted` the download that follows works
/// towards: see the top of this file. The chunks of the files it puts in
/// place are added to `done`.
///
/// `by_record`: whether what is in `root` is judged by `done` (a file is
/// brought unless all of it is on record) or will be judged by reading it
/// (a file of the right length is left to that).
///
/// `journal`: the resume journal, where the download goes by it: the chunks
/// of each file are added to it as the file arrives.
///
/// It can be run again after it was cut short, and after part of the
/// download: a file is kept only while it is still what `had` says, renamed
/// only while it is still under its old name, and nothing that is kept is
/// kept twice. A file that will not be kept or brought is not what ends
/// it: the one is fetched again some day, the other now.
///
/// Not so where a copy failed in a way that puts the disk in doubt (see
/// `failure::disk_in_doubt`): the drive went, and may be back a moment later,
/// without the copies made before it, which the journal names by then.
#[allow(clippy::too_many_arguments)]
pub fn bring_over(
    root: &Path,
    wanted: &[LoadedManifest],
    had: &[SophonManifestProto],
    from: &str,
    to: &str,
    done: &mut HashSet<u64>,
    by_record: bool,
    journal: Option<&Path>,
    progress: &ScanProgress,
    cancel: &AtomicBool,
) -> Result<Brought> {
    bring_over_by(root, wanted, had, from, to, done, by_record, journal, progress, cancel, &crate::sophon::engine::sync_files)
}

/// `bring_over`, with `see_to` to put the files it is given on the disk: as
/// `engine::sync_files`.
#[allow(clippy::too_many_arguments)]
fn bring_over_by(
    root: &Path,
    wanted: &[LoadedManifest],
    had: &[SophonManifestProto],
    from: &str,
    to: &str,
    done: &mut HashSet<u64>,
    by_record: bool,
    journal: Option<&Path>,
    progress: &ScanProgress,
    cancel: &AtomicBool,
    see_to: &dyn Fn(&[&Path]) -> Option<anyhow::Error>,
) -> Result<Brought> {
    let wants = listed(root, wanted.iter().flat_map(|m| m.proto.assets.iter()));
    let have = listed(root, had.iter().flat_map(|m| m.assets.iter()));
    // What the server converted to has at each name, and all it has.
    let want_at: HashMap<String, Content> = wants.iter().map(|w| (fold(&w.asset.asset_name), w.content)).collect();
    let want_contents: HashSet<Content> = wants.iter().map(|w| w.content).collect();
    let mut have_by_content: HashMap<Content, Vec<usize>> = HashMap::new();
    for (i, h) in have.iter().enumerate() {
        have_by_content.entry(h.content).or_default().push(i);
    }
    let mut brought = Brought::default();
    let mut buf = vec![0u8; 1024 * 1024];
    // Where copies are made before they are known to be right.
    let aside = GameFolder(root).copying();
    let _ = std::fs::remove_dir_all(&aside);
    std::fs::create_dir_all(&aside)?;
    let part = aside.join("part");

    // ---- Keep what only the server left behind has.
    struct Keep<'a> {
        file: &'a Listed<'a>,
        kept: PathBuf,
        /// The other server has a file of this name: its download writes
        /// into the one that is there, which is copied, not taken away.
        copy: bool,
    }
    let keep_in = kept_dir(root, from);
    let keeps: Vec<Keep> = have
        .iter()
        .filter(|h| !want_contents.contains(&h.content))
        .filter_map(|h| {
            let kept = keep_in.join(kept_name(&h.content));
            // Not twice; and only what is still as long as it was: a file
            // the download has since made into the other server's is not.
            let wanted = length(&kept) != Some(h.content.1) && length(&h.path) == Some(h.content.1);
            wanted.then(|| Keep { file: h, kept, copy: want_at.contains_key(&fold(&h.asset.asset_name)) })
        })
        .collect();
    // What is put back is read first.
    let restore_from = kept_dir(root, to);
    let to_read: u64 = wants.iter().filter(|w| length(&restore_from.join(kept_name(&w.content))).is_some()).map(|w| w.content.1).sum();
    let to_copy: u64 = keeps.iter().filter(|k| k.copy).map(|k| k.file.content.1).sum();
    if let Some(free) = crate::util::disk_free(root) {
        let need = to_copy + crate::failure::SPARE_BYTES;
        if to_copy > 0 && free < need {
            return Err(crate::failure::no_space(need, free));
        }
    }
    progress.done.store(0, Ordering::Relaxed);
    progress.total.store(to_copy + to_read, Ordering::Relaxed);
    if !keeps.is_empty() {
        std::fs::create_dir_all(&keep_in)?;
    }
    for k in &keeps {
        if cancel.load(Ordering::Relaxed) {
            break;
        }
        let kept = if k.copy {
            // Read as it is copied: one the download had begun to write
            // into, and happens to be as long, is not the file it was.
            let (whole, ..) = copy_one(&k.file.path, &part, k.file.content, &mut buf, &progress.done, cancel);
            let placed = whole && std::fs::rename(&part, &k.kept).is_ok();
            if !placed {
                let _ = std::fs::remove_file(&part);
            }
            placed
        } else {
            std::fs::rename(&k.file.path, &k.kept).is_ok()
        };
        if kept {
            brought.kept += 1;
            brought.kept_bytes += k.file.content.1;
        }
    }

    // ---- Bring into place what is here under another name, or was kept.
    let mut journal = journal.and_then(|path| std::fs::OpenOptions::new().append(true).open(path).ok());
    // The bytes of a copy that is not shown.
    let unseen = AtomicU64::new(0);
    // The copies put in place, to be seen onto the disk before the game
    // counts as converted: a file that was only renamed is on it already.
    let mut copied: Vec<&Path> = Vec::new();
    // The first copy that failed in a way that puts the disk in doubt.
    let mut lost: Option<anyhow::Error> = None;
    for w in &wants {
        if cancel.load(Ordering::Relaxed) || lost.is_some() {
            break;
        }
        let a = w.asset;
        let keys: Vec<u64> = a
            .asset_chunks
            .iter()
            .filter_map(|c| hex_to_md5(&c.chunk_decompressed_hash_md5).map(|m| chunk_key(&a.asset_name, c.chunk_on_file_offset as u64, &m)))
            .collect();
        // A chunk without a key is one the download would fetch anyway.
        if keys.len() != a.asset_chunks.len() {
            continue;
        }
        let whole = length(&w.path) == Some(w.content.1) && (!by_record || keys.iter().all(|k| done.contains(k)));
        if whole {
            continue;
        }
        let mut arrived = false;
        // What was kept of this server, if it still is what is wanted.
        let kept = restore_from.join(kept_name(&w.content));
        if length(&kept).is_some() {
            if holds(&kept, w.content, &mut buf, progress, cancel) {
                arrived = put_in_place(&kept, &w.path).is_ok();
                if arrived {
                    brought.restored += 1;
                    brought.restored_bytes += w.content.1;
                }
            } else if !cancel.load(Ordering::Relaxed) {
                // Not what its name says: of no use to anyone.
                let _ = std::fs::remove_file(&kept);
            }
        }
        // The same file under the name the other server has it by.
        for h in have_by_content.get(&w.content).into_iter().flatten().map(|i| &have[*i]) {
            let same_name = fold(&h.asset.asset_name) == fold(&a.asset_name);
            if arrived || same_name || length(&h.path) != Some(w.content.1) {
                continue;
            }
            if want_at.contains_key(&fold(&h.asset.asset_name)) {
                // Wanted where it is as well, or written into there.
                let (whole, _, refused) = copy_one(&h.path, &part, w.content, &mut buf, &unseen, cancel);
                let placed = if whole { put_in_place(&part, &w.path) } else { Ok(()) };
                arrived = whole && placed.is_ok();
                if let Some(e) = refused.or(placed.err()).filter(crate::failure::disk_in_doubt) {
                    lost.get_or_insert_with(|| crate::failure::lost_write(format!("cannot write {}: {}", w.path.display(), e)));
                }
                if arrived {
                    copied.push(&w.path);
                } else {
                    let _ = std::fs::remove_file(&part);
                }
            } else {
                arrived = put_in_place(&h.path, &w.path).is_ok();
            }
            if arrived {
                brought.renamed += 1;
            }
        }
        if arrived {
            if let Some(journal) = &mut journal {
                let noted: Vec<u8> = keys.iter().flat_map(|k| k.to_le_bytes()).collect();
                let _ = journal.write_all(&noted);
            }
            done.extend(keys);
        }
    }
    let _ = std::fs::remove_dir_all(&aside);
    // A power cut would leave them empty or in part, and on record as whole.
    if let Some(lost) = lost.or_else(|| see_to(&copied)) {
        return Err(lost);
    }
    if cancel.load(Ordering::Relaxed) {
        bail!("cancelled");
    }

    // ---- What the game put beside files that were renamed goes with them.
    let had_names: HashSet<String> = have.iter().map(|h| fold(&h.asset.asset_name)).collect();
    for (old, new) in folders_renamed(&wants, &have, &have_by_content, &want_at) {
        if let (Some(old), Some(new)) = (safe_join(root, &old), safe_join(root, &new)) {
            brought.followed += follow(root, &old, &new, &had_names);
        }
    }
    Ok(brought)
}

/// The first part of a name and the rest of it.
fn top(name: &str) -> Option<(&str, &str)> {
    name.split_once(['/', '\\'])
}

/// The folders at the top of the game that the server converted to has
/// under another name: every file the two servers share that is in the one
/// is in the other under the same name below it, and the server converted
/// to has nothing in the old one.
fn folders_renamed(wants: &[Listed], have: &[Listed], have_by_content: &HashMap<Content, Vec<usize>>, want_at: &HashMap<String, Content>) -> Vec<(String, String)> {
    // Old folder, as Windows compares it: as it is written, and what it
    // has become (`None`: no one folder).
    let mut found: HashMap<String, (String, Option<String>)> = HashMap::new();
    for w in wants {
        let Some((new, rest)) = top(&w.asset.asset_name) else { continue };
        for h in have_by_content.get(&w.content).into_iter().flatten().map(|i| &have[*i]) {
            let Some((old, old_rest)) = top(&h.asset.asset_name) else { continue };
            if fold(old) == fold(new) || fold(old_rest) != fold(rest) {
                continue;
            }
            let entry = found.entry(fold(old)).or_insert_with(|| (old.to_string(), Some(new.to_string())));
            if entry.1.as_deref().is_some_and(|known| fold(known) != fold(new)) {
                entry.1 = None;
            }
        }
    }
    found
        .into_iter()
        .filter_map(|(folded, (old, new))| {
            let below = format!("{}/", folded);
            let still_used = want_at.keys().any(|name| name.starts_with(&below));
            (!still_used).then_some((old, new?))
        })
        .collect()
}

/// Moves what is in `old` and is no file of `had_names` (the lists of the
/// server left behind) to the same place below `new`, where nothing is
/// there yet, and removes the folders that leaves empty. Returns how many
/// files went.
fn follow(root: &Path, old: &Path, new: &Path, had_names: &HashSet<String>) -> u64 {
    let mut moved = 0;
    let mut pending = vec![old.to_path_buf()];
    let mut seen = Vec::new();
    while let Some(dir) = pending.pop() {
        seen.push(dir.clone());
        for entry in std::fs::read_dir(&dir).into_iter().flatten().flatten() {
            let path = entry.path();
            match entry.file_type() {
                Ok(kind) if kind.is_dir() => pending.push(path),
                Ok(kind) if kind.is_file() => {
                    let listed = path.strip_prefix(root).ok().is_some_and(|rel| had_names.contains(&fold(&rel.to_string_lossy())));
                    let Ok(below) = path.strip_prefix(old) else { continue };
                    let target = new.join(below);
                    if !listed && !target.exists() && put_in_place(&path, &target).is_ok() {
                        moved += 1;
                    }
                }
                // What is linked from elsewhere is not in the folder.
                _ => {}
            }
        }
    }
    // A folder is met before those inside it: the last first, then.
    for dir in seen.iter().rev() {
        let _ = std::fs::remove_dir(dir);
    }
    moved
}

/// The game in `root` has become that of the server `to`: what is left of
/// the files kept for that server is of versions it no longer has, and
/// goes; so do the folders that the files named `old_names`, those of the
/// server left behind, have left empty.
pub fn settle<'a>(root: &Path, to: &str, old_names: impl Iterator<Item = &'a str>) {
    let _ = std::fs::remove_dir_all(kept_dir(root, to));
    let _ = std::fs::remove_dir(GameFolder(root).swap());
    let mut dirs: HashSet<PathBuf> = HashSet::new();
    for name in old_names {
        let mut dir = safe_join(root, name).and_then(|p| p.parent().map(Path::to_path_buf));
        while let Some(d) = dir {
            if d == root || !d.starts_with(root) || !dirs.insert(d.clone()) {
                break;
            }
            dir = d.parent().map(Path::to_path_buf);
        }
    }
    // Deepest folders first; only empty ones are removed.
    let mut dirs: Vec<PathBuf> = dirs.into_iter().collect();
    dirs.sort_by_key(|d| std::cmp::Reverse(d.components().count()));
    for d in dirs {
        let _ = std::fs::remove_dir(d);
    }
}

/// The servers that files are kept for in the game folder `root`.
pub fn kept_for(root: &Path) -> Vec<String> {
    let Ok(entries) = std::fs::read_dir(GameFolder(root).swap()) else { return Vec::new() };
    entries.flatten().filter(|e| e.file_type().is_ok_and(|k| k.is_dir())).filter_map(|e| e.file_name().into_string().ok()).collect()
}

/// Of what is kept in `root` for the server `server`, deletes what that
/// server no longer has a file for: `wanted` are its lists of today. The
/// game here has gone on to a new version, and so has that server, most
/// likely: a converting back would find those files no longer wanted, and
/// until then they would only take up room. `stop` is asked before
/// each file, and ends it there. Returns how many files went and how many
/// bytes.
pub fn prune(root: &Path, server: &str, wanted: &[LoadedManifest], stop: impl Fn() -> bool) -> (u64, u64) {
    let names: HashSet<String> = wanted.iter().flat_map(|m| m.proto.assets.iter()).filter_map(content_of).map(|c| kept_name(&c)).collect();
    let dir = kept_dir(root, server);
    let (mut files, mut bytes) = (0, 0);
    for entry in std::fs::read_dir(&dir).into_iter().flatten().flatten() {
        if stop() {
            break;
        }
        let wanted = entry.file_name().to_str().is_some_and(|name| names.contains(name));
        let size = entry.metadata().map_or(0, |m| m.len());
        if !wanted && std::fs::remove_file(entry.path()).is_ok() {
            files += 1;
            bytes += size;
        }
    }
    // Gone with the last of them.
    let _ = std::fs::remove_dir(&dir);
    let _ = std::fs::remove_dir(GameFolder(root).swap());
    (files, bytes)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sophon::proto::AssetChunk;
    use crate::sophon::ChunkSource;

    fn md5_hex(data: &[u8]) -> String {
        Md5::digest(data).iter().map(|b| format!("{:02x}", b)).collect()
    }

    fn asset(name: &str, data: &[u8]) -> AssetProperty {
        AssetProperty {
            asset_name: name.into(),
            asset_size: data.len() as i64,
            asset_hash_md5: md5_hex(data),
            asset_chunks: vec![AssetChunk {
                chunk_name: format!("{}-chunk", name),
                chunk_decompressed_hash_md5: md5_hex(data),
                chunk_on_file_offset: 0,
                chunk_size: data.len() as i64,
                chunk_size_decompressed: data.len() as i64,
            }],
            ..Default::default()
        }
    }

    fn loaded(assets: Vec<AssetProperty>) -> [LoadedManifest; 1] {
        [LoadedManifest { field: "game".into(), proto: SophonManifestProto { assets }, raw: Vec::new(), source: ChunkSource { prefix: String::new(), suffix: String::new(), compressed: false } }]
    }

    fn key(name: &str, data: &[u8]) -> u64 {
        chunk_key(name, 0, &hex_to_md5(&md5_hex(data)).unwrap())
    }

    struct Folder(PathBuf);
    impl Folder {
        fn new(name: &str) -> Self {
            let dir = std::env::temp_dir().join(format!("hoyomi-convert-{}-{}", name, std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }
        fn write(&self, name: &str, data: &[u8]) {
            let path = self.0.join(name);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, data).unwrap();
        }
        fn read(&self, name: &str) -> Option<Vec<u8>> {
            std::fs::read(self.0.join(name)).ok()
        }
    }
    impl Drop for Folder {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    // What the two servers have: a file both have under another name, one
    // both have under the same, one of the same name that differs, and one
    // that only each has.
    const SHARED: &[u8] = b"the same on both servers, in another folder";
    const PLAIN: &[u8] = b"the same on both, same name";
    const OURS_A: &[u8] = b"the program as server A has it";
    const OURS_B: &[u8] = b"the program as B has it!";
    const ONLY_A: &[u8] = b"only A has this";
    const ONLY_B: &[u8] = b"only B has this one";

    fn lists_a() -> Vec<AssetProperty> {
        vec![asset("A_Data/blocks/shared.blk", SHARED), asset("plain.dll", PLAIN), asset("game.dll", OURS_A), asset("A_Data/Plugins/a.dll", ONLY_A)]
    }

    fn lists_b() -> Vec<AssetProperty> {
        vec![asset("B_Data/blocks/shared.blk", SHARED), asset("plain.dll", PLAIN), asset("game.dll", OURS_B), asset("B_Data/Plugins/b.dll", ONLY_B)]
    }

    fn installed_a(dir: &Folder) {
        dir.write("A_Data/blocks/shared.blk", SHARED);
        dir.write("plain.dll", PLAIN);
        dir.write("game.dll", OURS_A);
        dir.write("A_Data/Plugins/a.dll", ONLY_A);
        // What the game put there itself.
        dir.write("A_Data/Persistent/fetched.dat", b"fetched by the game");
    }

    /// What the installed lists vouch for: every chunk of every file.
    fn on_record(lists: &[AssetProperty]) -> HashSet<u64> {
        let mut keys = HashSet::new();
        crate::sophon::plan::collect_keys(&SophonManifestProto { assets: lists.to_vec() }, &mut keys, &mut HashSet::new());
        keys
    }

    #[test]
    fn a_game_is_converted_where_it_stands_and_back_without_a_download() {
        let dir = Folder::new("there-and-back");
        let root = &dir.0;
        installed_a(&dir);
        let (a, b) = (SophonManifestProto { assets: lists_a() }, SophonManifestProto { assets: lists_b() });
        let (progress, cancel) = (ScanProgress::default(), AtomicBool::new(false));
        let journal = root.join("journal");
        std::fs::write(&journal, b"").unwrap();

        // ---- A to B.
        let mut done = on_record(&lists_a());
        let brought = bring_over(root, &loaded(lists_b()), std::slice::from_ref(&a), "A", "B", &mut done, true, Some(&journal), &progress, &cancel).unwrap();
        assert_eq!(brought, Brought { kept: 2, kept_bytes: (OURS_A.len() + ONLY_A.len()) as u64, renamed: 1, followed: 1, ..Default::default() });
        // Renamed, not copied; and on record as in place, in the journal too.
        assert_eq!(dir.read("B_Data/blocks/shared.blk").as_deref(), Some(SHARED));
        assert!(dir.read("A_Data/blocks/shared.blk").is_none());
        assert!(done.contains(&key("B_Data/blocks/shared.blk", SHARED)));
        assert_eq!(std::fs::read(&journal).unwrap(), key("B_Data/blocks/shared.blk", SHARED).to_le_bytes());
        // The file both have a name for stays for the download to write
        // into, and is kept as it was; the one only A has is taken away.
        assert_eq!(dir.read("game.dll").as_deref(), Some(OURS_A));
        assert!(dir.read("A_Data/Plugins/a.dll").is_none());
        let kept = |server: &str, data: &[u8]| std::fs::read(kept_dir(root, server).join(kept_name(&(hex_to_md5(&md5_hex(data)).unwrap(), data.len() as u64)))).ok();
        assert_eq!(kept("A", OURS_A).as_deref(), Some(OURS_A));
        assert_eq!(kept("A", ONLY_A).as_deref(), Some(ONLY_A));
        // The game's own files have followed the folder.
        assert_eq!(dir.read("B_Data/Persistent/fetched.dat").as_deref(), Some(&b"fetched by the game"[..]));
        assert!(!GameFolder(root).copying().exists());

        // Cut short and begun again, with the download half way into the
        // program: nothing is kept twice, and what is kept is not replaced
        // by a file that is no longer A's.
        std::fs::write(root.join("game.dll"), vec![b'?'; OURS_A.len()]).unwrap();
        let again = bring_over(root, &loaded(lists_b()), std::slice::from_ref(&a), "A", "B", &mut done, true, Some(&journal), &progress, &cancel).unwrap();
        assert_eq!(again, Brought::default());
        assert_eq!(kept("A", OURS_A).as_deref(), Some(OURS_A));

        // The download brings the rest, and the conversion is settled.
        dir.write("game.dll", OURS_B);
        dir.write("B_Data/Plugins/b.dll", ONLY_B);
        settle(root, "B", a.assets.iter().map(|a| a.asset_name.as_str()));
        assert!(!root.join("A_Data").exists(), "left empty, and gone");
        assert_eq!(kept_for(root), ["A"]);

        // ---- And back: everything A wants is here, nothing is fetched.
        let mut done = on_record(&lists_b());
        let back = bring_over(root, &loaded(lists_a()), std::slice::from_ref(&b), "B", "A", &mut done, true, None, &progress, &cancel).unwrap();
        assert_eq!(
            back,
            Brought {
                kept: 2,
                kept_bytes: (OURS_B.len() + ONLY_B.len()) as u64,
                renamed: 1,
                restored: 2,
                restored_bytes: (OURS_A.len() + ONLY_A.len()) as u64,
                followed: 1,
            }
        );
        for (name, data) in [("A_Data/blocks/shared.blk", SHARED), ("plain.dll", PLAIN), ("game.dll", OURS_A), ("A_Data/Plugins/a.dll", ONLY_A)] {
            assert_eq!(dir.read(name).as_deref(), Some(data), "{}", name);
            assert!(done.contains(&key(name, data)), "{}", name);
        }
        assert_eq!(dir.read("A_Data/Persistent/fetched.dat").as_deref(), Some(&b"fetched by the game"[..]));
        assert_eq!(kept("B", OURS_B).as_deref(), Some(OURS_B));
        assert_eq!(kept("B", ONLY_B).as_deref(), Some(ONLY_B));
        settle(root, "A", b.assets.iter().map(|a| a.asset_name.as_str()));
        assert!(!root.join("B_Data").exists() && !kept_dir(root, "A").exists());
        assert_eq!(kept_for(root), ["B"]);
    }

    #[test]
    fn what_was_kept_is_used_only_where_today_s_lists_still_want_it() {
        let dir = Folder::new("versions");
        let root = &dir.0;
        installed_a(&dir);
        let a = SophonManifestProto { assets: lists_a() };
        let (progress, cancel) = (ScanProgress::default(), AtomicBool::new(false));
        let mut done = on_record(&lists_a());
        bring_over(root, &loaded(lists_b()), std::slice::from_ref(&a), "A", "B", &mut done, true, None, &progress, &cancel).unwrap();
        dir.write("game.dll", OURS_B);
        dir.write("B_Data/Plugins/b.dll", ONLY_B);
        settle(root, "B", a.assets.iter().map(|a| a.asset_name.as_str()));
        let kept = |data: &[u8]| kept_dir(root, "A").join(kept_name(&(hex_to_md5(&md5_hex(data)).unwrap(), data.len() as u64)));
        assert!(kept(OURS_A).is_file() && kept(ONLY_A).is_file());

        // Server A has gone on to a new version since: its program is
        // another, the plugin is as it was. The game here is updated, and
        // what was kept is looked through.
        const NEWER_A: &[u8] = b"the program of A, one version on";
        let newer_a = vec![asset("A_Data/blocks/shared.blk", SHARED), asset("plain.dll", PLAIN), asset("game.dll", NEWER_A), asset("A_Data/Plugins/a.dll", ONLY_A)];
        assert_eq!(prune(root, "A", &loaded(newer_a.clone()), || false), (1, OURS_A.len() as u64));
        assert!(!kept(OURS_A).exists() && kept(ONLY_A).is_file());

        // Converted back without that look (the update was of another
        // day): the old program is kept still, and is not what is put
        // where today's is wanted. That is left to the download.
        std::fs::write(kept(OURS_A), OURS_A).unwrap();
        // And a kept file that is no longer what its name says is not
        // put back either.
        std::fs::write(kept(ONLY_A), vec![b'!'; ONLY_A.len()]).unwrap();
        let b = SophonManifestProto { assets: lists_b() };
        let mut done = on_record(&lists_b());
        let back = bring_over(root, &loaded(newer_a.clone()), std::slice::from_ref(&b), "B", "A", &mut done, true, None, &progress, &cancel).unwrap();
        assert_eq!((back.restored, back.renamed), (0, 1));
        assert_eq!(dir.read("game.dll").as_deref(), Some(OURS_B), "as it was, for the download to make A's of");
        assert!(!done.contains(&key("game.dll", NEWER_A)) && !done.contains(&key("A_Data/Plugins/a.dll", ONLY_A)));
        assert!(dir.read("A_Data/Plugins/a.dll").is_none() && !kept(ONLY_A).exists());
        // Once A is installed, what was kept for it and found no use goes.
        settle(root, "A", b.assets.iter().map(|a| a.asset_name.as_str()));
        assert!(!kept_dir(root, "A").exists());

        // Nothing kept for a server: nothing to look through.
        assert_eq!(prune(root, "C", &loaded(newer_a), || false), (0, 0));
    }

    /// A file wanted at a second place as well is copied there, and is on
    /// the disk before the conversion goes on. A disk that will not have it
    /// ends the task as one that went from under a download does.
    #[test]
    fn what_a_conversion_copies_is_seen_onto_the_disk_or_ends_it() {
        let (a, b) = ([asset("plain.dll", PLAIN)], || loaded(vec![asset("plain.dll", PLAIN), asset("Data/again.dll", PLAIN)]));
        let bring = |dir: &Folder, see_to: &dyn Fn(&[&Path]) -> Option<anyhow::Error>| {
            dir.write("plain.dll", PLAIN);
            let had = [SophonManifestProto { assets: a.to_vec() }];
            let mut done = on_record(&a);
            bring_over_by(&dir.0, &b(), &had, "A", "B", &mut done, true, None, &ScanProgress::default(), &AtomicBool::new(false), see_to)
        };
        let dir = Folder::new("synced");
        let seen = std::cell::RefCell::new(Vec::new());
        let brought = bring(&dir, &|paths| {
            seen.borrow_mut().extend(paths.iter().map(|path| (path.to_path_buf(), std::fs::read(path).unwrap())));
            None
        });
        assert_eq!(brought.unwrap().renamed, 1);
        assert_eq!(seen.into_inner(), [(safe_join(&dir.0, "Data/again.dll").unwrap(), PLAIN.to_vec())]);

        let dir = Folder::new("not-synced");
        let lost = bring(&dir, &|_| Some(crate::failure::lost_write("cannot put it on the disk: gone"))).unwrap_err();
        assert!(crate::failure::is_lost_write(&lost), "{:#}", lost);

        // Not to be written in the first place, and not for a reason of the
        // file's own: a file is where its folder belongs, which reads like a
        // drive that is gone.
        let dir = Folder::new("not-written");
        dir.write("Data", b"in the way");
        let lost = bring(&dir, &|_| None).unwrap_err();
        assert!(crate::failure::is_lost_write(&lost) && lost.to_string().contains("again.dll"), "{:#}", lost);
        assert!(!GameFolder(&dir.0).copying().exists());
    }

    #[test]
    fn only_some_games_are_converted() {
        for key in ["hyg", "hk4e", "hkrpg"] {
            assert!(offered(key), "{}", key);
        }
        for key in ["nap", "bh3", "abc", ""] {
            assert!(!offered(key), "{}", key);
        }
    }
}
