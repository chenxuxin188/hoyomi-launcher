//! Turns Sophon manifests into a download plan: which chunks have to be
//! fetched and where each one has to be written.
//!
//! Three ways of deciding what is already on disk:
//! * `Fast`   – trust the set of known-good chunk keys (previous manifest of an
//!   installed version + the resume journal). No file content is read.
//! * `Verify` – hash every chunk region on disk (repair / adopting a foreign install).
//! * `Stage`  – pre-download: nothing is written to the game files, chunks that
//!   changed are stored compressed in a staging folder.

use super::proto::AssetProperty;
use super::{ChunkSource, LoadedManifest};
use crate::util::{hex_to_md5, safe_join};
use anyhow::{anyhow, bail, Result};
use md5::{Digest, Md5};
use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering};

/// Stable identity of "chunk with this content at this offset of this file".
pub fn chunk_key(rel: &str, offset: u64, md5: &[u8; 16]) -> u64 {
    let mut h = Md5::new();
    h.update(rel.as_bytes());
    h.update(offset.to_le_bytes());
    h.update(md5);
    let d = h.finalize();
    u64::from_le_bytes(d[..8].try_into().unwrap())
}

/// A file name as Windows compares it: case and the kind of slash do not count.
fn fold_name(name: &str) -> String {
    name.replace('\\', "/").to_lowercase()
}

/// Collect the chunk keys and file names described by a manifest.
pub fn collect_keys(
    proto: &super::proto::SophonManifestProto,
    keys: &mut HashSet<u64>,
    files: &mut HashSet<String>,
) {
    for a in &proto.assets {
        if a.is_dir() {
            continue;
        }
        files.insert(a.asset_name.clone());
        for c in &a.asset_chunks {
            if let Some(md5) = hex_to_md5(&c.chunk_decompressed_hash_md5) {
                keys.insert(chunk_key(&a.asset_name, c.chunk_on_file_offset as u64, &md5));
            }
        }
    }
}

pub struct PlanFile {
    pub path: PathBuf,
    pub size: u64,
    /// Chunk writes still outstanding for this file.
    pub pending: AtomicU32,
}

pub struct Target {
    pub file: u32,
    pub offset: u64,
    pub key: u64,
}

pub struct PlanChunk {
    pub name: Box<str>,
    pub source: u16,
    pub csize: u32,
    pub dsize: u32,
    pub md5: [u8; 16],
    pub targets: Vec<Target>,
}

pub struct Plan {
    pub sources: Vec<ChunkSource>,
    /// Files that need at least one write, a resize, or creation.
    pub files: Vec<PlanFile>,
    pub chunks: Vec<PlanChunk>,
    pub dirs: Vec<PathBuf>,
    /// Files of the previous version that no longer exist in this one.
    pub obsolete: Vec<PathBuf>,
    /// Keys of the chunks found in place already (none when staging). Once a
    /// plan has been made, these and the chunks written after it are all
    /// that a resumed download may take for granted: see `task::run_inner`.
    pub known: Vec<u64>,
    /// Decompressed bytes that will be written (or staged).
    pub total_bytes: u64,
    /// Compressed bytes that will be downloaded.
    pub total_net: u64,
    /// Extra disk space the plan needs.
    pub alloc_bytes: u64,
    /// Size of the complete installation described by the manifests.
    pub install_bytes: u64,
}

#[derive(Default)]
pub struct ScanProgress {
    pub total: AtomicU64,
    pub done: AtomicU64,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ScanMode {
    Fast,
    Verify,
    Stage,
}

pub struct PlanInput<'a> {
    pub root: &'a Path,
    pub manifests: &'a [LoadedManifest],
    pub done: &'a HashSet<u64>,
    pub old_files: &'a HashSet<String>,
    pub staged: &'a HashSet<String>,
    pub mode: ScanMode,
    pub scan: &'a ScanProgress,
    pub cancel: &'a AtomicBool,
    /// In `Verify` mode: the files an earlier scan found whole, which are
    /// not read again, and the place to note those this one finds.
    pub verified: Option<&'a Verified>,
    /// In `Verify` mode: the files are on a disk that has to move a head
    /// to get from one of them to another (see `fsx::seeks`).
    pub seeks: bool,
}

/// How many files are read at a time when they are all read, on a
/// computer with `cores` processors. A hard disk reads one file as fast as
/// it reads at all; a dozen at once, and its head spends the time going
/// from one to the next. Two keep it busy while one of them is hashed.
fn readers(seeks: bool, cores: usize) -> usize {
    if seeks {
        2
    } else {
        cores.clamp(2, 12)
    }
}

/// The files a scan has found whole, kept in the game's folder while the
/// task the scan belongs to is unfinished: a hundred gigabytes take minutes
/// to read, and a scan that was stopped, or whose download failed before it
/// had got anywhere, should not have to read them all again.
///
/// A file is taken for whole only while it is as long as it was and was
/// last written when it was, and only until the computer goes down without
/// warning, after which what a file holds may not be what was read from it.
pub struct Verified {
    known: HashMap<u64, (u64, u64)>,
    out: parking_lot::Mutex<Option<(std::io::BufWriter<File>, std::time::Instant)>>,
}

impl Verified {
    const MAGIC: u64 = 0x3144_4549_4649_5256; // "VRIFIED1"
    const RECORD: usize = 24;

    fn record_of(a: u64, b: u64, c: u64) -> [u8; Self::RECORD] {
        let mut r = [0u8; Self::RECORD];
        r[..8].copy_from_slice(&a.to_le_bytes());
        r[8..16].copy_from_slice(&b.to_le_bytes());
        r[16..].copy_from_slice(&c.to_le_bytes());
        r
    }

    /// Read what is in `path`, if it can still be gone by, and go on from there.
    ///
    /// `max_age`: the seconds after which notes are too old to go by, for
    /// a scan the user asked for to find out what is wrong with the files:
    /// one that was stopped and is gone on with within that time skips
    /// what it had read, one asked for days later reads everything. The
    /// time runs from when such a scan last began or went on with the
    /// notes, not from their first record: a scan of a large game that is
    /// gone on with a second time does not lose what it read an hour ago
    /// to what it read in the morning. `None` where the notes are what an
    /// unfinished first scan goes on by, however long ago it was begun;
    /// such a scan leaves their time as it is, and so makes notes of days
    /// ago no younger for a repair that comes after it.
    pub fn open(path: &Path, max_age: Option<i64>) -> Self {
        Self::open_at(path, crate::util::now_unix(), max_age, crate::util::crashed_since)
    }

    pub(crate) fn open_at(path: &Path, now: i64, max_age: Option<i64>, crashed_since: impl Fn(i64) -> bool) -> Self {
        use std::io::Write;
        let field = |r: &[u8], i: usize| u64::from_le_bytes(r[i * 8..i * 8 + 8].try_into().unwrap());
        let data = std::fs::read(path).unwrap_or_default();
        let mut records = data.as_chunks::<{ Self::RECORD }>().0.iter().map(|r| r.as_slice());
        // The first record says when the notes were begun, or last gone on
        // with by a scan that holds them to an age. Later than now, by a
        // clock that has been set back since: as good as too old.
        let usable = records.next().is_some_and(|head| {
            let begun = field(head, 1) as i64;
            let fresh = max_age.is_none_or(|max| (0..=max).contains(&now.saturating_sub(begun)));
            field(head, 0) == Self::MAGIC && fresh && !crashed_since(begun)
        });
        let known: HashMap<u64, (u64, u64)> = if usable {
            records.map(|r| (field(r, 0), (field(r, 1), field(r, 2)))).collect()
        } else {
            HashMap::new()
        };
        let mut options = std::fs::OpenOptions::new();
        options.create(true).write(true);
        let file = options.open(path).ok().and_then(|mut file| {
            use std::io::{Seek, SeekFrom};
            if usable {
                // Cut off a record that was not written whole.
                let whole = (data.len() / Self::RECORD * Self::RECORD) as u64;
                file.set_len(whole).ok()?;
                if max_age.is_some() {
                    // Their age counts from this sitting on. Whether the
                    // computer has gone down since the time that stood
                    // there was asked above, and is asked of this one
                    // by whoever opens them next.
                    file.seek(SeekFrom::Start(8)).ok()?;
                    file.write_all(&(now as u64).to_le_bytes()).ok()?;
                }
                file.seek(SeekFrom::Start(whole)).ok()?;
            } else {
                file.set_len(0).ok()?;
                file.write_all(&Self::record_of(Self::MAGIC, now as u64, 0)).ok()?;
            }
            Some((std::io::BufWriter::new(file), std::time::Instant::now()))
        });
        Self {
            known,
            out: parking_lot::Mutex::new(file),
        }
    }

    /// What tells one state of a file from another: its length and when it
    /// was last written. `None` where that cannot be told.
    pub(crate) fn stamp(meta: &std::fs::Metadata) -> Option<(u64, u64)> {
        let written = meta.modified().ok()?.duration_since(std::time::UNIX_EPOCH).ok()?;
        Some((meta.len(), written.as_nanos() as u64))
    }

    /// The file as the manifest wants it: its name and all of its content.
    pub(crate) fn key(asset: &AssetProperty) -> u64 {
        let mut h = Md5::new();
        h.update(fold_name(&asset.asset_name).as_bytes());
        h.update(asset.asset_size.to_le_bytes());
        h.update(asset.asset_hash_md5.as_bytes());
        for c in &asset.asset_chunks {
            h.update(c.chunk_decompressed_hash_md5.as_bytes());
        }
        u64::from_le_bytes(h.finalize()[..8].try_into().unwrap())
    }

    pub(crate) fn knows(&self, key: u64, stamp: (u64, u64)) -> bool {
        self.known.get(&key) == Some(&stamp)
    }

    /// Put down that the file `key` was found whole in the state `stamp`.
    /// It is known (`knows`) to whoever opens the notes after this.
    pub(crate) fn note(&self, key: u64, stamp: (u64, u64)) {
        use std::io::Write;
        if let Some((out, flushed)) = self.out.lock().as_mut() {
            let _ = out.write_all(&Self::record_of(key, stamp.0, stamp.1));
            // Out of this process twice a second: it may be stopped hard.
            if flushed.elapsed().as_millis() >= 500 {
                let _ = out.flush();
                *flushed = std::time::Instant::now();
            }
        }
    }

    pub(crate) fn flush(&self) {
        use std::io::Write;
        if let Some((out, _)) = self.out.lock().as_mut() {
            let _ = out.flush();
        }
    }
}

struct Item<'a> {
    source: u16,
    asset: &'a AssetProperty,
    path: PathBuf,
}

/// Refuse a file whose description cannot be right. Everything in a
/// manifest is what a server said: a chunk's name becomes part of a web
/// address and (pre-downloaded) of a file's path, and the sizes and places
/// are reckoned with and memory set aside by them.
fn check_asset(a: &AssetProperty) -> Result<()> {
    /// Chunks are a few megabytes; this is far beyond any.
    const LARGEST: i64 = 1 << 30;
    let sound = a.asset_size >= 0
        && a.asset_chunks.iter().all(|c| {
            let (at, size, packed) = (c.chunk_on_file_offset, c.chunk_size_decompressed, c.chunk_size);
            (0..=LARGEST).contains(&size)
                && (0..=LARGEST).contains(&packed)
                && at >= 0
                && at.checked_add(size).is_some_and(|end| end <= a.asset_size)
                && crate::util::plain_name(&c.chunk_name, 128)
        });
    if !sound {
        bail!("the manifest describes {} in a way that cannot be right", a.asset_name);
    }
    Ok(())
}

pub fn build_plan(input: PlanInput<'_>) -> Result<Plan> {
    let mut sources = Vec::new();
    let mut items: Vec<Item> = Vec::new();
    let mut dirs = Vec::new();
    let mut seen = HashSet::new();
    // Windows takes `Data/a.pck` and `data\\A.PCK` for the same file.
    let mut seen_folded = HashSet::new();
    let mut install_bytes = 0u64;

    for (mi, m) in input.manifests.iter().enumerate() {
        sources.push(m.source.clone());
        for a in &m.proto.assets {
            let path = safe_join(input.root, &a.asset_name)
                .ok_or_else(|| anyhow!("manifest contains an unsafe path: {}", a.asset_name))?;
            if a.is_dir() {
                dirs.push(path);
                continue;
            }
            // The same file can be listed by more than one category; first wins.
            if !seen.insert(a.asset_name.as_str()) {
                continue;
            }
            check_asset(a)?;
            seen_folded.insert(fold_name(&a.asset_name));
            install_bytes += a.asset_size.max(0) as u64;
            items.push(Item {
                source: mi as u16,
                asset: a,
                path,
            });
        }
    }

    // Per file: which chunks are missing, and the current length on disk.
    let needed: Vec<(Vec<bool>, Option<u64>)> = match input.mode {
        ScanMode::Stage => items
            .iter()
            .map(|it| {
                let v = it
                    .asset
                    .asset_chunks
                    .iter()
                    .map(|c| {
                        let key = hex_to_md5(&c.chunk_decompressed_hash_md5)
                            .map(|m| chunk_key(&it.asset.asset_name, c.chunk_on_file_offset as u64, &m));
                        let known = key.is_some_and(|k| input.done.contains(&k));
                        !known && !input.staged.contains(c.chunk_name.as_str())
                    })
                    .collect();
                (v, None)
            })
            .collect(),
        ScanMode::Fast => items
            .iter()
            .map(|it| {
                let len = std::fs::metadata(&it.path).ok().filter(|m| m.is_file()).map(|m| m.len());
                let v = it
                    .asset
                    .asset_chunks
                    .iter()
                    .map(|c| {
                        let off = c.chunk_on_file_offset as u64;
                        let end = off.saturating_add(c.chunk_size_decompressed as u64);
                        let on_disk = len.is_some_and(|l| l >= end);
                        let known = on_disk
                            && hex_to_md5(&c.chunk_decompressed_hash_md5)
                                .map(|m| chunk_key(&it.asset.asset_name, off, &m))
                                .is_some_and(|k| input.done.contains(&k));
                        !known
                    })
                    .collect();
                (v, len)
            })
            .collect(),
        ScanMode::Verify => {
            let found = verify_all(&items, input.scan, input.cancel, input.verified, input.seeks);
            if let Some(verified) = input.verified {
                verified.flush();
            }
            found?
        }
    };

    if input.cancel.load(Ordering::Relaxed) {
        bail!("cancelled");
    }

    let mut files = Vec::new();
    let mut chunks: Vec<PlanChunk> = Vec::new();
    let mut by_name: HashMap<&str, u32> = HashMap::new();
    let mut total_bytes = 0u64;
    let mut total_net = 0u64;
    let mut alloc_bytes = 0u64;
    let mut known = Vec::new();

    for (it, (need, len)) in items.iter().zip(needed.iter()) {
        let size = it.asset.asset_size.max(0) as u64;
        let any = need.iter().any(|n| *n);
        let stage = input.mode == ScanMode::Stage;
        if !stage {
            for (c, _) in it.asset.asset_chunks.iter().zip(need.iter()).filter(|(_, n)| !**n) {
                if let Some(md5) = hex_to_md5(&c.chunk_decompressed_hash_md5) {
                    known.push(chunk_key(&it.asset.asset_name, c.chunk_on_file_offset as u64, &md5));
                }
            }
        }
        if !any && (stage || *len == Some(size)) {
            continue;
        }
        let file_idx = files.len() as u32;
        let mut pending = 0u32;
        for (c, n) in it.asset.asset_chunks.iter().zip(need.iter()) {
            if !*n {
                continue;
            }
            let md5 = hex_to_md5(&c.chunk_decompressed_hash_md5)
                .ok_or_else(|| anyhow!("bad chunk hash in manifest for {}", it.asset.asset_name))?;
            let off = c.chunk_on_file_offset as u64;
            let dsize = c.chunk_size_decompressed as u64;
            let target = Target {
                file: file_idx,
                offset: off,
                key: chunk_key(&it.asset.asset_name, off, &md5),
            };
            pending += 1;
            if !stage {
                total_bytes += dsize;
            }
            match by_name.get(c.chunk_name.as_str()) {
                Some(&ci) => {
                    if !stage {
                        chunks[ci as usize].targets.push(target);
                    }
                }
                None => {
                    by_name.insert(c.chunk_name.as_str(), chunks.len() as u32);
                    total_net += c.chunk_size as u64;
                    if stage {
                        total_bytes += dsize;
                    }
                    chunks.push(PlanChunk {
                        name: c.chunk_name.as_str().into(),
                        source: it.source,
                        csize: c.chunk_size as u32,
                        dsize: dsize as u32,
                        md5,
                        targets: if stage { Vec::new() } else { vec![target] },
                    });
                }
            }
        }
        if !stage {
            alloc_bytes += size.saturating_sub(len.unwrap_or(0));
        }
        files.push(PlanFile {
            path: it.path.clone(),
            size,
            pending: AtomicU32::new(pending),
        });
    }
    if input.mode == ScanMode::Stage {
        alloc_bytes = total_net;
        files.clear();
    }

    let mut obsolete = Vec::new();
    if input.mode != ScanMode::Stage {
        for old in input.old_files {
            if !seen_folded.contains(&fold_name(old)) {
                if let Some(p) = safe_join(input.root, old) {
                    if p.is_file() {
                        obsolete.push(p);
                    }
                }
            }
        }
    }

    Ok(Plan {
        sources,
        files,
        chunks,
        dirs,
        obsolete,
        known,
        total_bytes,
        total_net,
        alloc_bytes,
        install_bytes,
    })
}

/// Hash every chunk region of every file on disk, in parallel.
fn verify_all(
    items: &[Item<'_>],
    scan: &ScanProgress,
    cancel: &AtomicBool,
    verified: Option<&Verified>,
    seeks: bool,
) -> Result<Vec<(Vec<bool>, Option<u64>)>> {
    let total: u64 = items.iter().map(|i| i.asset.asset_size.max(0) as u64).sum();
    scan.total.store(total, Ordering::Relaxed);
    scan.done.store(0, Ordering::Relaxed);

    let threads = readers(seeks, std::thread::available_parallelism().map_or(4, |n| n.get()));
    let next = AtomicUsize::new(0);
    // For each file: which of its parts are sound, and when it was changed.
    type Checked = parking_lot::Mutex<Option<(Vec<bool>, Option<u64>)>>;
    let results: Vec<Checked> = items.iter().map(|_| parking_lot::Mutex::new(None)).collect();

    std::thread::scope(|s| {
        for _ in 0..threads {
            s.spawn(|| {
                let mut buf = Vec::new();
                loop {
                    if cancel.load(Ordering::Relaxed) {
                        break;
                    }
                    let i = next.fetch_add(1, Ordering::Relaxed);
                    if i >= items.len() {
                        break;
                    }
                    let r = verify_file(&items[i], scan, cancel, verified, &mut buf);
                    *results[i].lock() = Some(r);
                }
            });
        }
    });

    if cancel.load(Ordering::Relaxed) {
        bail!("cancelled");
    }
    Ok(results
        .into_iter()
        .map(|m| m.into_inner().unwrap_or((Vec::new(), None)))
        .collect())
}

fn verify_file(
    it: &Item<'_>,
    scan: &ScanProgress,
    cancel: &AtomicBool,
    verified: Option<&Verified>,
    buf: &mut Vec<u8>,
) -> (Vec<bool>, Option<u64>) {
    let n = it.asset.asset_chunks.len();
    let size = it.asset.asset_size.max(0) as u64;
    // A file another program holds at this moment is not a file that is
    // missing: taken for one, the whole of it would be fetched again and
    // written over what is there. One that is not there is not waited for.
    let file = match crate::fsx::patiently("opening", &it.path, || File::open(&it.path)) {
        Ok(f) => f,
        Err(_) => {
            scan.done.fetch_add(size, Ordering::Relaxed);
            return (vec![true; n], None);
        }
    };
    let meta = file.metadata().ok();
    let len = meta.as_ref().map(|m| m.len()).unwrap_or(0);
    // Found whole before, and not touched since: not read again.
    let stamp = meta.as_ref().and_then(Verified::stamp).filter(|_| len == size);
    let noted = verified.zip(stamp).map(|(v, stamp)| (v, Verified::key(it.asset), stamp));
    if noted.as_ref().is_some_and(|(v, key, stamp)| v.knows(*key, *stamp)) {
        scan.done.fetch_add(size, Ordering::Relaxed);
        return (vec![false; n], Some(len));
    }
    let mut need = Vec::with_capacity(n);
    for c in &it.asset.asset_chunks {
        let off = c.chunk_on_file_offset as u64;
        let d = c.chunk_size_decompressed as u64;
        scan.done.fetch_add(d, Ordering::Relaxed);
        if cancel.load(Ordering::Relaxed) {
            need.push(true);
            continue;
        }
        if off.checked_add(d).is_none_or(|end| end > len) {
            need.push(true);
            continue;
        }
        buf.resize(d as usize, 0);
        let ok = crate::fsx::read_exact_at(&file, buf, off).is_ok()
            && hex_to_md5(&c.chunk_decompressed_hash_md5)
                .is_some_and(|want| Md5::digest(&buf[..]).as_slice() == want);
        need.push(!ok);
    }
    if let Some((v, key, stamp)) = noted {
        if !need.contains(&true) && !cancel.load(Ordering::Relaxed) {
            v.note(key, stamp);
        }
    }
    (need, Some(len))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_hard_disk_is_read_two_files_at_a_time() {
        // Whatever the processor could hash.
        for cores in [1, 4, 16, 64] {
            assert_eq!(readers(true, cores), 2, "{} cores", cores);
        }
        // Any other disk, and one that does not say what it is: as many
        // as there are processors, between two and twelve.
        for (cores, threads) in [(1, 2), (2, 2), (4, 4), (8, 8), (12, 12), (16, 12), (64, 12)] {
            assert_eq!(readers(false, cores), threads, "{} cores", cores);
        }
    }
}
