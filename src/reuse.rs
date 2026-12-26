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

use crate::sophon::plan::{chunk_key, ScanProgress, Verified};
use crate::sophon::proto::AssetProperty;
use crate::sophon::LoadedManifest;
use crate::task::{load_saved_manifest, GameFolder, InstallState};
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
pub(crate) type Content = ([u8; 16], u64);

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
    /// The file as the manifest lists it.
    asset: &'a AssetProperty,
}

/// How many files are copied at a time, on a computer with `cores`
/// processors. Reading one disk and writing another, or the same one, more
/// hands than a few only get in each other's way; and where one of the
/// disks has a head to move (`seeks`), a second file is already one more
/// place for it to go to and from.
pub(crate) fn workers(seeks: bool, cores: usize) -> usize {
    if seeks {
        1
    } else {
        cores.clamp(1, 4)
    }
}

/// Files that have arrived are seen onto the disk when there are this many
/// of them, or this many bytes in them: often enough that a copy that is
/// stopped has little left to wait for, and seldom enough that the disk
/// takes many files in one go.
const SETTLE_FILES: usize = 256;
const SETTLE_BYTES: u64 = 256 << 20;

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
/// `verified`: where the files in `root` are about to be read, the notes of
/// that scan: a file that arrives is put down in them as found whole, which
/// it was a moment ago, and is not read a second time.
///
/// `seeks`: one of the disks copied from or to is a hard disk, or may be one
/// (see `fsx::seeks`).
///
/// A file is copied to one side and put in place only once it is known to
/// be right. What was in its place until then (part of a download, say) is
/// not touched by a copy that fails.
///
/// A copy that `root` will not take for a reason that puts its disk in
/// doubt (see `failure::disk_in_doubt`) ends all of it, with an error that
/// says so: files that arrived before may not be on that disk either. One
/// that will not go into its place for a reason of that place's own is left
/// to the download, which writes where the file is: a file in use, or a
/// place behind a link to another drive (a folder of the game kept on a
/// second disk), where a copy made ready in `root` cannot be renamed to.
///
/// What has arrived is on the disk by the time this returns: the task that
/// asked for it may find nothing left to download, put the game on record as
/// installed, and nothing looks at its files again. The journal has each
/// file sooner than that, so that it outlives this process; after a power
/// cut the journal is not gone by (see `util::crashed_since`).
#[allow(clippy::too_many_arguments)]
pub fn copy_shared(
    root: &Path,
    manifests: &[LoadedManifest],
    donors: &[PathBuf],
    done: &mut HashSet<u64>,
    by_record: bool,
    journal: Option<&Path>,
    verified: Option<&Verified>,
    seeks: bool,
    progress: &ScanProgress,
    cancel: &AtomicBool,
) -> Result<Reused> {
    copy_shared_by(root, manifests, donors, done, by_record, journal, verified, seeks, progress, cancel, &crate::sophon::engine::sync_files)
}

/// `copy_shared`, with `see_to` to put the files it is given on the disk: as
/// `engine::sync_files`.
#[allow(clippy::too_many_arguments)]
fn copy_shared_by(
    root: &Path,
    manifests: &[LoadedManifest],
    donors: &[PathBuf],
    done: &mut HashSet<u64>,
    by_record: bool,
    journal: Option<&Path>,
    verified: Option<&Verified>,
    seeks: bool,
    progress: &ScanProgress,
    cancel: &AtomicBool,
    see_to: &(dyn Fn(&[&Path]) -> Option<anyhow::Error> + Sync),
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
        wanted.push(Wanted { from, to, content: (md5, size), keys, asset: a });
    }
    if wanted.is_empty() {
        return Ok(Reused::default());
    }
    if let Some(free) = crate::util::disk_free(root) {
        let need = room + beside + crate::failure::SPARE_BYTES;
        if free < need {
            return Err(crate::failure::no_space(need, free));
        }
    }

    // Where copies are made before they are known to be right.
    let aside = GameFolder(root).copying();
    let _ = std::fs::remove_dir_all(&aside);
    std::fs::create_dir_all(&aside)?;
    let journal = journal.and_then(|path| std::fs::OpenOptions::new().append(true).open(path).ok()).map(Mutex::new);
    progress.done.store(0, Ordering::Relaxed);
    progress.total.store(wanted.iter().map(|w| w.content.1).sum(), Ordering::Relaxed);
    let next = AtomicUsize::new(0);
    let (files, bytes) = (AtomicU64::new(0), AtomicU64::new(0));
    let copied: Vec<AtomicBool> = wanted.iter().map(|_| AtomicBool::new(false)).collect();
    let workers = workers(seeks, std::thread::available_parallelism().map_or(2, |n| n.get()));
    // The first write that failed in a way that puts the disk in doubt.
    let lost: Mutex<Option<anyhow::Error>> = Mutex::new(None);
    let gave_up = AtomicBool::new(false);
    let give_up = |why: anyhow::Error| {
        gave_up.store(true, Ordering::Relaxed);
        lost.lock().unwrap_or_else(|e| e.into_inner()).get_or_insert(why);
    };
    // What has arrived and is not yet seen onto the disk, and its bytes.
    let fresh: Mutex<(Vec<usize>, u64)> = Mutex::new((Vec::new(), 0));
    let settle = |batch: &[usize]| {
        let paths: Vec<&Path> = batch.iter().map(|i| wanted[*i].to.as_path()).collect();
        if let Some(why) = see_to(&paths) {
            give_up(why);
        }
    };
    std::thread::scope(|scope| {
        for _ in 0..workers {
            scope.spawn(|| {
                let mut buf = vec![0u8; 1024 * 1024];
                loop {
                    let i = next.fetch_add(1, Ordering::Relaxed);
                    let Some(w) = wanted.get(i) else { break };
                    if cancel.load(Ordering::Relaxed) || gave_up.load(Ordering::Relaxed) {
                        break;
                    }
                    let part = aside.join(i.to_string());
                    let (whole, read, refused) = copy_one(w.from, &part, w.content, &mut buf, &progress.done, cancel);
                    let placed = if whole { put_in_place(&part, &w.to) } else { Ok(()) };
                    let arrived = whole && placed.is_ok();
                    if let Some(e) = refused.or(placed.err()).filter(crate::failure::disk_in_doubt) {
                        give_up(crate::failure::lost_write(format!("cannot write {}: {}", w.to.display(), e)));
                    }
                    if arrived {
                        // Whole a moment ago, and closed: its length and
                        // time of writing are what the scan will find.
                        let stamp = || std::fs::metadata(&w.to).ok().as_ref().and_then(Verified::stamp);
                        if let Some((notes, stamp)) = verified.zip(stamp()) {
                            notes.note(Verified::key(w.asset), stamp);
                        }
                        if let Some(journal) = &journal {
                            let noted: Vec<u8> = w.keys.iter().flat_map(|k| k.to_le_bytes()).collect();
                            let _ = journal.lock().unwrap_or_else(|e| e.into_inner()).write_all(&noted);
                        }
                        copied[i].store(true, Ordering::Relaxed);
                        files.fetch_add(1, Ordering::Relaxed);
                        bytes.fetch_add(w.content.1, Ordering::Relaxed);
                        let full = {
                            let mut fresh = fresh.lock().unwrap_or_else(|e| e.into_inner());
                            fresh.0.push(i);
                            fresh.1 += w.content.1;
                            (fresh.0.len() >= SETTLE_FILES || fresh.1 >= SETTLE_BYTES).then(|| std::mem::take(&mut *fresh))
                        };
                        if let Some((batch, _)) = full {
                            settle(&batch);
                        }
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
    // The rest of them, of a copy that was stopped too: the journal has them.
    if !gave_up.load(Ordering::Relaxed) {
        settle(&std::mem::take(&mut *fresh.lock().unwrap_or_else(|e| e.into_inner())).0);
    }
    let _ = std::fs::remove_dir_all(&aside);
    if let Some(verified) = verified {
        verified.flush();
    }
    if let Some(lost) = lost.into_inner().unwrap_or_else(|e| e.into_inner()) {
        return Err(lost);
    }
    for (w, _) in wanted.iter().zip(&copied).filter(|(_, ok)| ok.load(Ordering::Relaxed)) {
        done.extend(w.keys.iter().copied());
    }
    if cancel.load(Ordering::Relaxed) {
        bail!("cancelled");
    }
    Ok(Reused { files: files.into_inner(), bytes: bytes.into_inner() })
}

/// Puts the finished copy `part` where the file belongs, at `to`.
pub(crate) fn put_in_place(part: &Path, to: &Path) -> std::io::Result<()> {
    if let Some(dir) = to.parent() {
        std::fs::create_dir_all(dir)?;
    }
    std::fs::rename(part, to)
}

/// Copies `from` to `to`. Says whether what arrived is `content`, how much
/// of the file was read, which is added to `read` as it goes, and the
/// error where it was `to` that would not be written: a file that cannot
/// be read is the other install's affair, and is downloaded instead.
pub(crate) fn copy_one(from: &Path, to: &Path, content: Content, buf: &mut [u8], read: &AtomicU64, cancel: &AtomicBool) -> (bool, u64, Option<std::io::Error>) {
    let mut total = 0u64;
    let mut refused = None;
    let mut run = || -> std::io::Result<bool> {
        let mut source = File::open(from)?;
        if source.metadata()?.len() != content.1 {
            return Ok(false);
        }
        let mut target = match File::create(to) {
            Ok(target) => target,
            Err(e) => {
                refused = Some(e);
                return Ok(false);
            }
        };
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
            if let Err(e) = target.write_all(&buf[..n]) {
                refused = Some(e);
                return Ok(false);
            }
            total += n as u64;
            read.fetch_add(n as u64, Ordering::Relaxed);
        }
        Ok(total == content.1 && hash.finalize()[..] == content.0)
    };
    let whole = run().unwrap_or(false);
    (whole, total, refused)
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
        let reused = copy_shared(&root, &loaded, std::slice::from_ref(&donor), &mut done, true, Some(&journal), None, false, &progress, &cancel).unwrap();

        assert_eq!(reused, Reused { files: 2, bytes: (same.len() + big.len()) as u64 });
        assert_eq!(std::fs::read(root.join("Other_Data/same.bin")).unwrap(), same);
        assert_eq!(std::fs::read(root.join("Other_Data/big.bin")).unwrap(), big);
        // The changed one is not passed on, what was in its place is as it
        // was, and nothing else is made or left lying.
        assert_eq!(std::fs::read(root.join("changed.bin")).unwrap(), b"partly downloaded.");
        assert!(!root.join("ours.bin").exists() && !root.join("theirs.bin").exists() && !GameFolder(&root).copying().exists());
        // What arrived is in the journal.
        let noted: HashSet<u64> = std::fs::read(&journal).unwrap().as_chunks::<8>().0.iter().map(|k| u64::from_le_bytes(*k)).collect();
        assert_eq!(noted, done);
        let expected: HashSet<u64> = [key("Other_Data/same.bin", &same), key("Other_Data/big.bin", &big)].into();
        assert_eq!(done, expected);
        assert_eq!(progress.done.load(Ordering::Relaxed), progress.total.load(Ordering::Relaxed));
        // The install copied from is as it was.
        assert_eq!(std::fs::read(donor.join("changed.bin")).unwrap(), b"not what was put");

        // Again: what is whole and on record is not copied a second time.
        let again = copy_shared(&root, &loaded, std::slice::from_ref(&donor), &mut done, true, None, None, false, &progress, &cancel).unwrap();
        assert_eq!(again, Reused::default());
        // A file that is there but not on record is, when records are what counts.
        let mut none = HashSet::new();
        let fresh = copy_shared(&root, &loaded, std::slice::from_ref(&donor), &mut none, true, None, None, false, &progress, &cancel).unwrap();
        assert_eq!(fresh.files, 2);
        // And is left to be read when they are not.
        let mut none = HashSet::new();
        let read = copy_shared(&root, &loaded, std::slice::from_ref(&donor), &mut none, false, None, None, false, &progress, &cancel).unwrap();
        assert_eq!(read, Reused::default());
        // A file that is missing is copied then too, and put down in the
        // notes of the scan that follows as found whole: one at a time
        // here, as on a hard disk.
        std::fs::remove_file(root.join("Other_Data/big.bin")).unwrap();
        let notes_at = base.join("verified");
        let notes = Verified::open_at(&notes_at, 1000, None, |_| false);
        let mut none = HashSet::new();
        let missing = copy_shared(&root, &loaded, std::slice::from_ref(&donor), &mut none, false, None, Some(&notes), true, &progress, &cancel).unwrap();
        assert_eq!(missing, Reused { files: 1, bytes: big.len() as u64 });
        drop(notes);
        let notes = Verified::open_at(&notes_at, 1001, None, |_| false);
        let stamp_of = |name: &str| Verified::stamp(&std::fs::metadata(root.join(name)).unwrap()).unwrap();
        let wanted_as = |name: &str| loaded[0].proto.assets.iter().find(|a| a.asset_name == name).unwrap();
        assert!(notes.knows(Verified::key(wanted_as("Other_Data/big.bin")), stamp_of("Other_Data/big.bin")));
        assert!(!notes.knows(Verified::key(wanted_as("Other_Data/same.bin")), stamp_of("Other_Data/same.bin")), "not copied this time, so not vouched for");
        drop(notes);

        // An install that is not finished gives nothing.
        let mut state = InstallState::load(&donor).unwrap();
        state.in_progress = Some("1.1".into());
        state.save(&donor).unwrap();
        let _ = std::fs::remove_dir_all(&root);
        let mut done = HashSet::new();
        assert_eq!(copy_shared(&root, &loaded, std::slice::from_ref(&donor), &mut done, true, None, None, false, &progress, &cancel).unwrap(), Reused::default());
        assert!(done.is_empty() && !root.exists());

        // Stopped: nothing half copied stays behind.
        state.in_progress = None;
        state.save(&donor).unwrap();
        cancel.store(true, Ordering::Relaxed);
        assert!(copy_shared(&root, &loaded, std::slice::from_ref(&donor), &mut done, true, None, None, false, &progress, &cancel).is_err());
        assert!(done.is_empty() && !root.join("Other_Data/big.bin").exists());
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn files_are_copied_one_at_a_time_where_a_disk_has_a_head_to_move() {
        for cores in [1, 2, 8, 32] {
            assert_eq!(workers(true, cores), 1, "{} cores", cores);
        }
        for (cores, hands) in [(1, 1), (2, 2), (4, 4), (8, 4), (32, 4)] {
            assert_eq!(workers(false, cores), hands, "{} cores", cores);
        }
    }

    #[test]
    fn a_folder_that_will_not_take_a_copy_ends_it_unless_the_reason_is_the_file_s_own() {
        let base = std::env::temp_dir().join(format!("hoyomi-reuse-lost-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let (donor, root) = (base.join("donor"), base.join("new"));
        let (one, two) = (b"the first of them".to_vec(), b"and the second".to_vec());
        crate::task::write_install_for_test(&donor, "1.0", &manifest(vec![asset("one.bin", &one), asset("Data/two.bin", &two)]));
        std::fs::create_dir_all(donor.join("Data")).unwrap();
        std::fs::write(donor.join("one.bin"), &one).unwrap();
        std::fs::write(donor.join("Data/two.bin"), &two).unwrap();
        let loaded = [LoadedManifest {
            field: "game".into(),
            proto: manifest(vec![asset("one.bin", &one), asset("Data/two.bin", &two)]),
            raw: Vec::new(),
            source: ChunkSource { prefix: String::new(), suffix: String::new(), compressed: false },
        }];
        let (progress, cancel) = (ScanProgress::default(), AtomicBool::new(false));
        let copy = |done: &mut HashSet<u64>| copy_shared(&root, &loaded, std::slice::from_ref(&donor), done, true, None, None, true, &progress, &cancel);

        // Where the folder `Data` belongs there is a file: Windows will not
        // make the folder, and names none of the reasons known to be the
        // file's own. Taken for the disk's doing, as a drive that is gone is.
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(root.join("Data"), b"in the way").unwrap();
        let mut done = HashSet::new();
        let lost = copy(&mut done).unwrap_err();
        assert!(crate::failure::is_lost_write(&lost), "{:#}", lost);
        assert!(lost.to_string().starts_with("cannot write ") && lost.to_string().contains("two.bin"), "{:#}", lost);
        assert!(done.is_empty(), "nothing is taken for in place");
        assert!(!GameFolder(&root).copying().exists());

        // A file that is in use where one is to go is that file's own
        // affair: it is downloaded instead, and the copy goes on.
        std::fs::remove_file(root.join("Data")).unwrap();
        std::fs::create_dir_all(root.join("Data")).unwrap();
        std::fs::write(root.join("Data/two.bin"), b"partly").unwrap();
        #[cfg(windows)]
        {
            use std::os::windows::fs::OpenOptionsExt;
            let held = std::fs::OpenOptions::new().read(true).share_mode(0).open(root.join("Data/two.bin")).unwrap();
            let mut done = HashSet::new();
            let _ = std::fs::remove_file(root.join("one.bin"));
            assert_eq!(copy(&mut done).unwrap(), Reused { files: 1, bytes: one.len() as u64 });
            drop(held);
            assert_eq!(std::fs::read(root.join("Data/two.bin")).unwrap(), b"partly");
            // So is a place on another drive than the copy was made ready
            // on, as behind a link to one: what the rename is told then
            // ("not the same device") ends nothing either.
            let across = std::io::Error::from_raw_os_error(17);
            assert_eq!(across.kind(), std::io::ErrorKind::CrossesDevices);
            assert!(!crate::failure::disk_in_doubt(&across));
        }
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn what_was_copied_is_seen_onto_the_disk_before_it_counts_as_there() {
        let base = std::env::temp_dir().join(format!("hoyomi-reuse-sync-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let (donor, root) = (base.join("donor"), base.join("new"));
        // More than are seen to in one go.
        let files: Vec<(String, Vec<u8>)> = (0..SETTLE_FILES + 40).map(|i| (format!("Data/{}.bin", i), format!("file {}", i).into_bytes())).collect();
        let lists = || manifest(files.iter().map(|(name, data)| asset(name, data)).collect());
        crate::task::write_install_for_test(&donor, "1.0", &lists());
        std::fs::create_dir_all(donor.join("Data")).unwrap();
        for (name, data) in &files {
            std::fs::write(donor.join(name), data).unwrap();
        }
        let loaded = [LoadedManifest { field: "game".into(), proto: lists(), raw: Vec::new(), source: ChunkSource { prefix: String::new(), suffix: String::new(), compressed: false } }];
        let (progress, cancel) = (ScanProgress::default(), AtomicBool::new(false));
        let copy = |done: &mut HashSet<u64>, see_to: &(dyn Fn(&[&Path]) -> Option<anyhow::Error> + Sync)| {
            let _ = std::fs::remove_dir_all(&root);
            std::fs::create_dir_all(&root).unwrap();
            copy_shared_by(&root, &loaded, std::slice::from_ref(&donor), done, true, None, None, false, &progress, &cancel, see_to)
        };

        // Each of them once, in its place, and many at a time.
        let seen: Mutex<Vec<Vec<PathBuf>>> = Mutex::new(Vec::new());
        let mut done = HashSet::new();
        let reused = copy(&mut done, &|paths| {
            assert!(paths.iter().all(|path| path.is_file()));
            seen.lock().unwrap().push(paths.iter().map(|path| path.to_path_buf()).collect());
            None
        });
        assert_eq!(reused.unwrap().files, files.len() as u64);
        let batches = seen.into_inner().unwrap();
        assert_eq!(batches.len(), 2, "not one by one");
        let mut seen: Vec<PathBuf> = batches.into_iter().flatten().collect();
        let mut all: Vec<PathBuf> = files.iter().map(|(name, _)| safe_join(&root, name).unwrap()).collect();
        seen.sort();
        all.sort();
        assert_eq!(seen, all);
        assert_eq!(done.len(), files.len());

        // A disk that will not have them ends the task as one that went
        // from under a download does, and nothing counts as there.
        let mut done = HashSet::new();
        let lost = copy(&mut done, &|_| Some(crate::failure::lost_write("cannot put it on the disk: gone"))).unwrap_err();
        assert!(crate::failure::is_lost_write(&lost), "{:#}", lost);
        assert_eq!(lost.to_string(), "cannot put it on the disk: gone");
        assert!(done.is_empty() && !GameFolder(&root).copying().exists());

        // And with what is really used to see to them.
        assert_eq!(copy(&mut done, &crate::sophon::engine::sync_files).unwrap().files, files.len() as u64);
        let _ = std::fs::remove_dir_all(&base);
    }
}
