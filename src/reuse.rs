//! Files a game shares with another server of it that is installed here are
//! copied from that install instead of being downloaded: the Bilibili
//! edition of a game is the official one's files and a sign-in component,
//! and the editions for mainland China and for the rest of the world have
//! much in common.
//!
//! A file is taken from another install only if that install's own record
//! says it has the same length and MD5 as the one wanted, and only once the
//! copy has been hashed and found to be that: an install whose files were
//! changed behind the launcher's back gives nothing wrong, the file is
//! downloaded instead. The other install is only read.

use crate::sophon::plan::{chunk_key, ScanProgress};
use crate::sophon::LoadedManifest;
use crate::task::{load_saved_manifest, InstallState, META_DIR};
use crate::util::{hex_to_md5, safe_join};
use anyhow::{bail, Result};
use md5::{Digest, Md5};
use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::Mutex;

/// A file's contents: its MD5 and its length.
type Content = ([u8; 16], u64);

/// What was copied.
#[derive(Default, Debug, PartialEq)]
pub struct Reused {
    pub files: u64,
    pub bytes: u64,
}

/// The files of the complete installs in `dirs`, by what they hold.
fn on_offer(dirs: &[PathBuf]) -> HashMap<Content, PathBuf> {
    let mut found = HashMap::new();
    for dir in dirs {
        // An install that is being changed is not one to copy from.
        let Some(state) = InstallState::load(dir).filter(|s| !s.tag.is_empty() && s.in_progress.is_none()) else {
            continue;
        };
        for field in &state.fields {
            let Some(manifest) = load_saved_manifest(dir, field) else { continue };
            for a in manifest.assets.iter().filter(|a| !a.is_dir() && a.asset_size > 0) {
                if let (Some(md5), Some(path)) = (hex_to_md5(&a.asset_hash_md5), safe_join(dir, &a.asset_name)) {
                    found.entry((md5, a.asset_size as u64)).or_insert(path);
                }
            }
        }
    }
    found
}

struct Wanted<'a> {
    from: &'a Path,
    to: PathBuf,
    content: Content,
    /// The keys of the file's chunks: what the download goes by.
    keys: Vec<u64>,
}

/// Copies into `root` the files of `manifests` that the installs in
/// `donors` have, and adds their chunks to `done`.
///
/// `by_record`: whether what is in `root` already is judged by `done` (a
/// file is copied unless all of it is on record) or will be judged by
/// reading it (a file of the right length is left to that).
///
/// `journal`: the resume journal, where there is one that a download gone
/// on with relies on: the chunks of each file are added to it as the file
/// arrives, so that a copy cut short is not begun again.
///
/// A file is copied to one side and put in place only once it is known to
/// be right. What was in its place until then (part of a download, say) is
/// not touched by a copy that fails.
#[allow(clippy::too_many_arguments)]
pub fn copy_shared(
    root: &Path,
    manifests: &[LoadedManifest],
    donors: &[PathBuf],
    done: &mut HashSet<u64>,
    by_record: bool,
    journal: Option<&Path>,
    progress: &ScanProgress,
    cancel: &AtomicBool,
) -> Result<Reused> {
    let offer = on_offer(donors);
    if offer.is_empty() {
        return Ok(Reused::default());
    }
    let mut wanted = Vec::new();
    let mut seen = HashSet::new();
    let (mut room, mut beside) = (0u64, 0u64);
    for a in manifests.iter().flat_map(|m| m.proto.assets.iter()) {
        // As the plan has it: of a file listed twice, the first counts.
        if a.is_dir() || a.asset_size <= 0 || !seen.insert(a.asset_name.as_str()) {
            continue;
        }
        let size = a.asset_size as u64;
        let (Some(md5), Some(to)) = (hex_to_md5(&a.asset_hash_md5), safe_join(root, &a.asset_name)) else {
            continue;
        };
        let Some(from) = offer.get(&(md5, size)) else { continue };
        let keys: Vec<u64> = a
            .asset_chunks
            .iter()
            .filter_map(|c| hex_to_md5(&c.chunk_decompressed_hash_md5).map(|m| chunk_key(&a.asset_name, c.chunk_on_file_offset as u64, &m)))
            .collect();
        // A chunk without a key is one the download would fetch anyway.
        if keys.len() != a.asset_chunks.len() || *from == to {
            continue;
        }
        let there = std::fs::metadata(&to).ok().filter(|m| m.is_file()).map(|m| m.len());
        let whole = there == Some(size) && (!by_record || keys.iter().all(|k| done.contains(k)));
        if whole {
            continue;
        }
        room += size.saturating_sub(there.unwrap_or(0));
        // A file that is replaced is there twice for a moment.
        beside = beside.max(there.map_or(0, |_| size));
        wanted.push(Wanted { from, to, content: (md5, size), keys });
    }
    if wanted.is_empty() {
        return Ok(Reused::default());
    }
    if let Some(free) = crate::util::disk_free(root) {
        let need = room + beside + 256 * 1024 * 1024;
        if free < need {
            return Err(crate::failure::no_space(need, free));
        }
    }

    // Where copies are made before they are known to be right.
    let aside = root.join(META_DIR).join("copying");
    let _ = std::fs::remove_dir_all(&aside);
    std::fs::create_dir_all(&aside)?;
    let journal = journal.and_then(|path| std::fs::OpenOptions::new().append(true).open(path).ok()).map(Mutex::new);
    progress.done.store(0, Ordering::Relaxed);
    progress.total.store(wanted.iter().map(|w| w.content.1).sum(), Ordering::Relaxed);
    let next = AtomicUsize::new(0);
    let (files, bytes) = (AtomicU64::new(0), AtomicU64::new(0));
    let copied: Vec<AtomicBool> = wanted.iter().map(|_| AtomicBool::new(false)).collect();
    // Reading one disk and writing another, or the same one: more hands
    // than a few only get in each other's way.
    let workers = std::thread::available_parallelism().map_or(2, |n| n.get()).clamp(1, 4);
    std::thread::scope(|scope| {
        for _ in 0..workers {
            scope.spawn(|| {
                let mut buf = vec![0u8; 1024 * 1024];
                loop {
                    let i = next.fetch_add(1, Ordering::Relaxed);
                    let Some(w) = wanted.get(i) else { break };
                    if cancel.load(Ordering::Relaxed) {
                        break;
                    }
                    let part = aside.join(i.to_string());
                    let (whole, read) = copy_one(w.from, &part, w.content, &mut buf, &progress.done, cancel);
                    let arrived = whole
                        && w.to.parent().is_none_or(|dir| std::fs::create_dir_all(dir).is_ok())
                        && std::fs::rename(&part, &w.to).is_ok();
                    if arrived {
                        if let Some(journal) = &journal {
                            let noted: Vec<u8> = w.keys.iter().flat_map(|k| k.to_le_bytes()).collect();
                            let _ = journal.lock().unwrap_or_else(|e| e.into_inner()).write_all(&noted);
                        }
                        copied[i].store(true, Ordering::Relaxed);
                        files.fetch_add(1, Ordering::Relaxed);
                        bytes.fetch_add(w.content.1, Ordering::Relaxed);
                    } else {
                        // Not what was wanted, or not finished: it is not
                        // put in place, and what is there stays.
                        let _ = std::fs::remove_file(&part);
                        // What is shown is what there is still to copy. The
                        // count of what was read is this file's own: the one
                        // shown is added to by the other threads meanwhile.
                        progress.total.fetch_sub(w.content.1 - read.min(w.content.1), Ordering::Relaxed);
                    }
                }
            });
        }
    });
    let _ = std::fs::remove_dir_all(&aside);
    for (w, _) in wanted.iter().zip(&copied).filter(|(_, ok)| ok.load(Ordering::Relaxed)) {
        done.extend(w.keys.iter().copied());
    }
    if cancel.load(Ordering::Relaxed) {
        bail!("cancelled");
    }
    Ok(Reused { files: files.into_inner(), bytes: bytes.into_inner() })
}

/// Copies `from` to `to`. Says whether what arrived is `content`, and how
/// much of the file was read, which is added to `read` as it goes.
fn copy_one(from: &Path, to: &Path, content: Content, buf: &mut [u8], read: &AtomicU64, cancel: &AtomicBool) -> (bool, u64) {
    let mut total = 0u64;
    let mut run = || -> std::io::Result<bool> {
        let mut source = File::open(from)?;
        if source.metadata()?.len() != content.1 {
            return Ok(false);
        }
        let mut target = File::create(to)?;
        let mut hash = Md5::new();
        loop {
            if cancel.load(Ordering::Relaxed) {
                return Ok(false);
            }
            let n = source.read(buf)?;
            if n == 0 {
                break;
            }
            hash.update(&buf[..n]);
            target.write_all(&buf[..n])?;
            total += n as u64;
            read.fetch_add(n as u64, Ordering::Relaxed);
        }
        Ok(total == content.1 && hash.finalize()[..] == content.0)
    };
    let whole = run().unwrap_or(false);
    (whole, total)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sophon::proto::{AssetChunk, AssetProperty, SophonManifestProto};
    use crate::sophon::ChunkSource;

    fn md5_hex(data: &[u8]) -> String {
        Md5::digest(data).iter().map(|b| format!("{:02x}", b)).collect()
    }

    /// A file of one chunk, as a manifest lists it.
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

    fn manifest(assets: Vec<AssetProperty>) -> SophonManifestProto {
        SophonManifestProto { assets }
    }

    #[test]
    fn what_another_install_has_is_copied_and_the_rest_left_to_the_download() {
        let base = std::env::temp_dir().join(format!("hoyomi-reuse-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let (donor, root) = (base.join("donor"), base.join("new"));
        let (same, big, changed, theirs) = (b"the same in both".to_vec(), vec![7u8; 3_000_000], b"as the record says".to_vec(), b"only there".to_vec());

        // An install with four files, one of them changed since.
        crate::task::write_install_for_test(
            &donor,
            "1.0",
            &manifest(vec![asset("Data/same.bin", &same), asset("Data/big.bin", &big), asset("changed.bin", &changed), asset("theirs.bin", &theirs)]),
        );
        for (name, data) in [("Data/same.bin", &same), ("Data/big.bin", &big), ("theirs.bin", &theirs)] {
            let path = donor.join(name);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, data).unwrap();
        }
        std::fs::write(donor.join("changed.bin"), b"not what was put").unwrap();

        // The game wanted: the same files under other names, and one more.
        let wanted = manifest(vec![
            asset("Other_Data/same.bin", &same),
            asset("Other_Data/big.bin", &big),
            asset("changed.bin", &changed),
            asset("ours.bin", b"only here"),
        ]);
        let loaded = [LoadedManifest { field: "game".into(), proto: wanted, raw: Vec::new(), source: ChunkSource { prefix: String::new(), suffix: String::new(), compressed: false } }];
        let key = |name: &str, data: &[u8]| chunk_key(name, 0, &hex_to_md5(&md5_hex(data)).unwrap());
        let (progress, cancel) = (ScanProgress::default(), AtomicBool::new(false));
        let mut done = HashSet::new();
        // Part of a download is there already for one of the files the
        // other install cannot give.
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(root.join("changed.bin"), b"partly downloaded.").unwrap();
        let journal = base.join("journal");
        std::fs::write(&journal, b"").unwrap();
        let reused = copy_shared(&root, &loaded, std::slice::from_ref(&donor), &mut done, true, Some(&journal), &progress, &cancel).unwrap();

        assert_eq!(reused, Reused { files: 2, bytes: (same.len() + big.len()) as u64 });
        assert_eq!(std::fs::read(root.join("Other_Data/same.bin")).unwrap(), same);
        assert_eq!(std::fs::read(root.join("Other_Data/big.bin")).unwrap(), big);
        // The changed one is not passed on, what was in its place is as it
        // was, and nothing else is made or left lying.
        assert_eq!(std::fs::read(root.join("changed.bin")).unwrap(), b"partly downloaded.");
        assert!(!root.join("ours.bin").exists() && !root.join("theirs.bin").exists() && !root.join(META_DIR).join("copying").exists());
        // What arrived is in the journal.
        let noted: HashSet<u64> = std::fs::read(&journal).unwrap().as_chunks::<8>().0.iter().map(|k| u64::from_le_bytes(*k)).collect();
        assert_eq!(noted, done);
        let expected: HashSet<u64> = [key("Other_Data/same.bin", &same), key("Other_Data/big.bin", &big)].into();
        assert_eq!(done, expected);
        assert_eq!(progress.done.load(Ordering::Relaxed), progress.total.load(Ordering::Relaxed));
        // The install copied from is as it was.
        assert_eq!(std::fs::read(donor.join("changed.bin")).unwrap(), b"not what was put");

        // Again: what is whole and on record is not copied a second time.
        let again = copy_shared(&root, &loaded, std::slice::from_ref(&donor), &mut done, true, None, &progress, &cancel).unwrap();
        assert_eq!(again, Reused::default());
        // A file that is there but not on record is, when records are what counts.
        let mut none = HashSet::new();
        let fresh = copy_shared(&root, &loaded, std::slice::from_ref(&donor), &mut none, true, None, &progress, &cancel).unwrap();
        assert_eq!(fresh.files, 2);
        // And is left to be read when they are not.
        let mut none = HashSet::new();
        let read = copy_shared(&root, &loaded, std::slice::from_ref(&donor), &mut none, false, None, &progress, &cancel).unwrap();
        assert_eq!(read, Reused::default());

        // An install that is not finished gives nothing.
        let mut state = InstallState::load(&donor).unwrap();
        state.in_progress = Some("1.1".into());
        state.save(&donor).unwrap();
        let _ = std::fs::remove_dir_all(&root);
        let mut done = HashSet::new();
        assert_eq!(copy_shared(&root, &loaded, std::slice::from_ref(&donor), &mut done, true, None, &progress, &cancel).unwrap(), Reused::default());
        assert!(done.is_empty() && !root.exists());

        // Stopped: nothing half copied stays behind.
        state.in_progress = None;
        state.save(&donor).unwrap();
        cancel.store(true, Ordering::Relaxed);
        assert!(copy_shared(&root, &loaded, std::slice::from_ref(&donor), &mut done, true, None, &progress, &cancel).is_err());
        assert!(done.is_empty() && !root.join("Other_Data/big.bin").exists());
        let _ = std::fs::remove_dir_all(&base);
    }
}
