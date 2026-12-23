//! Turns Sophon manifests into a download plan: which chunks have to be
//! fetched and where each one has to be written.
//!
//! Three ways of deciding what is already on disk:
//! * `Fast`   – trust the set of known-good chunk keys (previous manifest of an
//!              installed version + the resume journal). No file content is read.
//! * `Verify` – hash every chunk region on disk (repair / adopting a foreign install).
//! * `Stage`  – pre-download: nothing is written to the game files, chunks that
//!              changed are stored compressed in a staging folder.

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
}

struct Item<'a> {
    source: u16,
    asset: &'a AssetProperty,
    path: PathBuf,
}

pub fn build_plan(input: PlanInput<'_>) -> Result<Plan> {
    let mut sources = Vec::new();
    let mut items: Vec<Item> = Vec::new();
    let mut dirs = Vec::new();
    let mut seen = HashSet::new();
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
                        let known = key.map_or(false, |k| input.done.contains(&k));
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
                        let end = off + c.chunk_size_decompressed as u64;
                        let on_disk = len.map_or(false, |l| l >= end);
                        let known = on_disk
                            && hex_to_md5(&c.chunk_decompressed_hash_md5)
                                .map(|m| chunk_key(&it.asset.asset_name, off, &m))
                                .map_or(false, |k| input.done.contains(&k));
                        !known
                    })
                    .collect();
                (v, len)
            })
            .collect(),
        ScanMode::Verify => verify_all(&items, input.scan, input.cancel)?,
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

    for (it, (need, len)) in items.iter().zip(needed.iter()) {
        let size = it.asset.asset_size.max(0) as u64;
        let any = need.iter().any(|n| *n);
        let stage = input.mode == ScanMode::Stage;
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
            if !seen.contains(old.as_str()) {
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
) -> Result<Vec<(Vec<bool>, Option<u64>)>> {
    let total: u64 = items.iter().map(|i| i.asset.asset_size.max(0) as u64).sum();
    scan.total.store(total, Ordering::Relaxed);
    scan.done.store(0, Ordering::Relaxed);

    let threads = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(4)
        .clamp(2, 12);
    let next = AtomicUsize::new(0);
    let results: Vec<parking_lot::Mutex<Option<(Vec<bool>, Option<u64>)>>> =
        items.iter().map(|_| parking_lot::Mutex::new(None)).collect();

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
                    let r = verify_file(&items[i], scan, cancel, &mut buf);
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
    buf: &mut Vec<u8>,
) -> (Vec<bool>, Option<u64>) {
    let n = it.asset.asset_chunks.len();
    let size = it.asset.asset_size.max(0) as u64;
    let file = match File::open(&it.path) {
        Ok(f) => f,
        Err(_) => {
            scan.done.fetch_add(size, Ordering::Relaxed);
            return (vec![true; n], None);
        }
    };
    let len = file.metadata().map(|m| m.len()).unwrap_or(0);
    let mut need = Vec::with_capacity(n);
    for c in &it.asset.asset_chunks {
        let off = c.chunk_on_file_offset as u64;
        let d = c.chunk_size_decompressed as u64;
        scan.done.fetch_add(d, Ordering::Relaxed);
        if cancel.load(Ordering::Relaxed) {
            need.push(true);
            continue;
        }
        if off + d > len {
            need.push(true);
            continue;
        }
        buf.resize(d as usize, 0);
        let ok = crate::fsx::read_exact_at(&file, buf, off).is_ok()
            && hex_to_md5(&c.chunk_decompressed_hash_md5)
                .map_or(false, |want| Md5::digest(&buf[..]).as_slice() == want);
        need.push(!ok);
    }
    (need, Some(len))
}
