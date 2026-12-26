//! The download engine.
//!
//! Design goals: keep the link saturated and the speed flat.
//!
//! * One global chunk queue across all files, so concurrency never drops at
//!   file boundaries (a game is ~100k chunks of ~1 MB spread over thousands of files).
//! * Network, CPU and disk are decoupled: async fetch workers only download into
//!   memory; a pool of threads decompresses (zstd), verifies (MD5) and writes
//!   with positional I/O. A byte budget bounds the memory in flight.
//! * Persistent HTTP/1.1 keep-alive connections, pinned across every CDN edge
//!   address DNS returns, so one slow edge cannot drag the whole download.
//! * An adaptive controller raises the number of connections while throughput
//!   keeps improving and backs off when it stops.
//! * Stalled or abnormally slow requests are dropped and re-queued early.
//! * Every chunk is verified in memory before it touches the disk, and each
//!   completed write is journaled, so resuming never re-hashes or re-downloads.

use super::plan::Plan;
use crate::api::USER_AGENT;
use crate::failure::{self, Cause};
use crate::fsx::{patiently, write_all_at};
use anyhow::{anyhow, Context, Result};
use bytes::{Bytes, BytesMut};
use md5::{Digest, Md5};
use parking_lot::{Mutex, RwLock};
use std::collections::{HashMap, HashSet, VecDeque};
use std::fs::{File, OpenOptions};
use std::io::{BufWriter, Write};
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicU8, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::{Notify, OwnedSemaphorePermit, Semaphore};
use tokio_util::sync::CancellationToken;

mod connections;
mod control;
mod files;
mod limits;
mod progress;
mod servers;
use connections::*;
pub use control::*;
pub use files::*;
pub use limits::*;
pub use progress::*;
use servers::*;

/// Upper bound on fetch workers; the live limit is `Tuning::max_conns`.
pub const HARD_MAX_CONNS: usize = 128;
const BUDGET_UNIT: usize = 4096;
/// How long a connection that waits for its turn, or for a chunk, goes
/// without looking whether it has come. It is woken when it has (see
/// `my_turn` and `next_chunk`); this is for a wake that should ever be
/// missing, which must not leave the download waiting for good.
const LOOK_AGAIN: Duration = Duration::from_secs(5);
/// A chunk that has failed this often ends the download once every chunk
/// has failed for as long as `STALE`.
const SOFT_ATTEMPTS: u8 = 20;
const STALE: Duration = Duration::from_secs(45);
/// And one that has failed this often while others got through ends it
/// whatever becomes of those: see `Inner::requeue`.
const HARD_ATTEMPTS: u8 = 100;

pub struct EngineConfig {
    /// Bytes of chunk data allowed in memory at once.
    pub mem_budget: usize,
    /// Folder with pre-downloaded compressed chunks (read in normal mode,
    /// written in stage mode).
    pub staging_dir: Option<PathBuf>,
    /// Pre-download: only store verified chunks in `staging_dir`.
    pub stage_only: bool,
    /// Append-only journal of completed chunk keys.
    pub journal: Option<PathBuf>,
}

#[derive(Debug, PartialEq, Eq, Clone, Copy)]
pub enum Outcome {
    Completed,
    Cancelled,
}

struct Inner {
    plan: Plan,
    cfg: EngineConfig,
    tuning: Arc<Tuning>,
    progress: Arc<Progress>,
    ctl: Arc<Control>,
    queue: Mutex<VecDeque<u32>>,
    /// Wakes the connections that found the queue empty: a chunk was put
    /// back, or the last one is written (see `next_chunk`).
    more: Notify,
    /// How often each chunk was tried in vain, as far as that is counted
    /// (see `counts_against_chunk`), and no further than there is room for.
    attempts: Vec<AtomicU8>,
    /// Of the chunks that have failed: how often they did with another one
    /// written since the time before, and how many were written by then.
    alone: Mutex<HashMap<u32, (u8, u64)>>,
    remaining: AtomicUsize,
    handles: Vec<Mutex<Option<Arc<File>>>>,
    journal: Option<Mutex<BufWriter<File>>>,
    staged: Mutex<HashSet<String>>,
    fatal: Mutex<Option<(String, Option<Cause>)>>,
    mem: Arc<Semaphore>,
    mem_units: u32,
    /// How much of the memory budget is held by chunks that have arrived
    /// and wait to be checked and written, or are being (see `hand_over`).
    backlog: AtomicUsize,
    /// A write failed in a way that puts the disk itself in doubt (see
    /// `failure::disk_in_doubt`), or the disk did not take in the end what
    /// had been written (see `sync_files`).
    lost: AtomicBool,
    /// Per chunk source: the CDN addresses it is fetched from. Looked up
    /// anew when nothing gets through (see `controller`).
    edges: RwLock<Vec<Arc<Vec<Edge>>>>,
    /// When the last chunk was written, by `Control::at_work`: see `quiet`.
    last_success: Mutex<Duration>,
    /// When the first failure since then was that counts against its chunk,
    /// by the same clock. `None`: there was none.
    failing_since: Mutex<Option<Duration>>,
    /// Failed requests since the last chunk that arrived whole, and how
    /// many of them the server answered with a refusal (HTTP 4xx).
    errors: AtomicU32,
    refusals: AtomicU32,
    last_error: Mutex<Option<String>>,
    /// Per file: when it was last written to, in milliseconds since the
    /// download began (0: not yet).
    touched: Vec<AtomicU64>,
    started: Instant,
    /// HOYOMI_DEBUG_OUTAGE=<from>-<to> (seconds into the download) makes
    /// every request in that time fail as a dead line would; with `:403`
    /// added, as a server that refuses. For testing what the launcher does
    /// when nothing gets through.
    outage: Option<(f64, f64, bool)>,
}

/// Whether a failed request is one more try used up for its chunk. Not
/// while nothing at all has arrived for a while and the failure is of the
/// kind a dead line gives (no connection, no answer): then every chunk
/// fails every time, and how soon one of them has failed twenty times says
/// only how few are left. What the server itself answers (an HTTP status),
/// and data that is not what it should be, always count.
fn counts_against_chunk(why: &str, quiet: Duration) -> bool {
    let own = why.starts_with("HTTP ") || why.contains("mismatch");
    own || quiet < Duration::from_secs(10)
}

impl Inner {
    fn fail(&self, msg: String) {
        self.fail_for(msg, None);
    }

    /// End the download over a file that could not be written.
    fn cannot_write(&self, path: &std::path::Path, e: &std::io::Error) {
        if failure::disk_in_doubt(e) {
            self.lost.store(true, Ordering::Relaxed);
        }
        self.fail_for(format!("cannot write {}: {}", path.display(), e), failure::of_io(e));
    }

    /// The first failure is the one that is reported, with its cause
    /// where it has one of those the interface knows (see `failure`).
    fn fail_for(&self, msg: String, cause: Option<Cause>) {
        let mut f = self.fatal.lock();
        if f.is_none() {
            *f = Some((msg, cause));
        }
        drop(f);
        self.ctl.cancel.cancel();
    }

    /// How long the download has been at work since a chunk last got
    /// through. Not the time it was paused or held back for: after an hour
    /// of that, the first few refusals would end it as if the server had
    /// been refusing for the hour.
    fn quiet(&self) -> Duration {
        let last = *self.last_success.lock();
        self.ctl.at_work().saturating_sub(last)
    }

    /// A chunk is written: what went wrong before it is over.
    fn got_through(&self) {
        *self.last_success.lock() = self.ctl.at_work();
        *self.failing_since.lock() = None;
        self.errors.store(0, Ordering::Relaxed);
        self.refusals.store(0, Ordering::Relaxed);
        self.progress.done_chunks.fetch_add(1, Ordering::Relaxed);
    }

    /// One more try of chunk `idx` was in vain. Returns how many were by
    /// now. A chunk is in one pair of hands at a time, so nobody else counts
    /// it at this moment.
    fn tried(&self, idx: u32) -> u8 {
        let tries = &self.attempts[idx as usize];
        let n = tries.load(Ordering::Relaxed).saturating_add(1);
        tries.store(n, Ordering::Relaxed);
        n
    }

    /// Chunk `idx` has failed once more. Returns how often it has while
    /// others got through: failures with nothing written between them count
    /// as one.
    fn failed_alone(&self, idx: u32) -> u8 {
        let written = self.progress.done_chunks.load(Ordering::Relaxed);
        let mut alone = self.alone.lock();
        let (times, seen) = alone.entry(idx).or_insert((1, written));
        if written > *seen {
            *times = times.saturating_add(1);
            *seen = written;
        }
        *times
    }

    /// Put a chunk back in the queue, at its front or its back, and tell
    /// the connections that wait for one. Every way back into the queue is
    /// through here: they do not look by themselves.
    fn put_back(&self, idx: u32, front: bool) {
        {
            let mut queue = self.queue.lock();
            match front {
                true => queue.push_front(idx),
                false => queue.push_back(idx),
            }
        }
        // All of them, not one: the one that is told may be paused by now,
        // or no longer among those in use, and the chunk would lie there.
        self.more.notify_waiters();
    }

    /// Put a chunk back after a failed attempt. Returns false if we gave up.
    ///
    /// How often a chunk has failed says something of the chunk only while
    /// others get through. Where none does, as from a server that answers
    /// 503 for a moment, it says how few are left: a hundred connections use
    /// up a hundred tries at the last chunk within a second, where in the
    /// middle of a download each is tried once in that time. It is then the
    /// time that decides, near the end as anywhere else: from the first
    /// failure on, not from the last chunk written, which on a slow line may
    /// be a minute ago with nothing wrong at all.
    fn requeue(&self, idx: u32, why: &str) -> bool {
        self.progress.retries.fetch_add(1, Ordering::Relaxed);
        self.errors.fetch_add(1, Ordering::Relaxed);
        if why.starts_with("HTTP 4") {
            self.refusals.fetch_add(1, Ordering::Relaxed);
        }
        *self.last_error.lock() = Some(why.to_string());
        if !counts_against_chunk(why, self.quiet()) {
            // The line is down. The download waits for it however long that
            // takes, saying so on screen (see `controller`), whether a
            // hundred thousand chunks are left or three.
            self.put_back(idx, false);
            return true;
        }
        let n = self.tried(idx);
        let now = self.ctl.at_work();
        let since = *self.failing_since.lock().get_or_insert(now);
        let stale = now.saturating_sub(since) > STALE;
        if self.failed_alone(idx) >= HARD_ATTEMPTS || (n >= SOFT_ATTEMPTS && stale) {
            self.fail(format!(
                "chunk {} failed after {}{} attempts: {}",
                self.plan.chunks[idx as usize].name,
                n,
                if n == u8::MAX { " or more" } else { "" },
                why
            ));
            return false;
        }
        // Back of the queue: spreads retries over time and over connections.
        self.put_back(idx, false);
        true
    }

    fn finished(&self) -> bool {
        self.remaining.load(Ordering::Acquire) == 0
    }
}

pub async fn run(
    plan: Plan,
    cfg: EngineConfig,
    tuning: Arc<Tuning>,
    progress: Arc<Progress>,
    ctl: Arc<Control>,
) -> Result<Outcome> {
    progress.total_bytes.store(plan.total_bytes, Ordering::Relaxed);
    progress.total_chunks.store(plan.chunks.len() as u64, Ordering::Relaxed);
    progress.done_bytes.store(0, Ordering::Relaxed);
    progress.done_chunks.store(0, Ordering::Relaxed);

    // A pre-download writes into no file of the game, and makes none.
    let stage_only = cfg.stage_only;
    progress.files_made.store(0, Ordering::Relaxed);
    progress.files_total.store(if stage_only { 0 } else { plan.files.len() as u64 }, Ordering::Relaxed);
    let (plan, ready) = {
        let (progress, ctl) = (progress.clone(), ctl.clone());
        tokio::task::spawn_blocking(move || -> Result<(Plan, bool)> {
            let ready = stage_only || prepare(&plan, &ctl.cancel, &progress.files_made)?;
            Ok((plan, ready))
        })
        .await??
    };
    if !ready {
        // Stopped while the files were being made: nothing is begun.
        return Ok(Outcome::Cancelled);
    }

    if let Some(dir) = &cfg.staging_dir {
        if stage_only {
            std::fs::create_dir_all(dir)?;
        }
    }
    let staged: HashSet<String> = match (&cfg.staging_dir, stage_only) {
        (Some(dir), false) => std::fs::read_dir(dir)
            .map(|rd| {
                rd.flatten()
                    .filter_map(|e| e.file_name().into_string().ok())
                    .collect()
            })
            .unwrap_or_default(),
        _ => HashSet::new(),
    };

    let journal = match &cfg.journal {
        Some(p) => {
            if let Some(parent) = p.parent() {
                std::fs::create_dir_all(parent)?;
            }
            // Written anew a moment ago, which is when a virus scanner has
            // a look at it.
            let f = patiently("opening", p, || OpenOptions::new().create(true).append(true).open(p))?;
            Some(Mutex::new(BufWriter::with_capacity(64 * 1024, f)))
        }
        None => None,
    };

    let edges = resolve_edges(&plan).await;
    progress.edges.store(edges.iter().map(|e| e.len()).max().unwrap_or(1), Ordering::Relaxed);
    *progress.trouble.lock() = None;

    let mem_units = (cfg.mem_budget / BUDGET_UNIT).max(1024) as u32;
    let n_chunks = plan.chunks.len();
    let n_files = plan.files.len();
    let inner = Arc::new(Inner {
        queue: Mutex::new((0..n_chunks as u32).collect()),
        more: Notify::new(),
        attempts: (0..n_chunks).map(|_| AtomicU8::new(0)).collect(),
        alone: Mutex::default(),
        remaining: AtomicUsize::new(n_chunks),
        handles: (0..n_files).map(|_| Mutex::new(None)).collect(),
        journal,
        staged: Mutex::new(staged),
        fatal: Mutex::new(None),
        mem: Arc::new(Semaphore::new(mem_units as usize)),
        mem_units,
        backlog: AtomicUsize::new(0),
        lost: AtomicBool::new(false),
        edges: RwLock::new(edges),
        last_success: Mutex::new(ctl.at_work()),
        failing_since: Mutex::new(None),
        errors: AtomicU32::new(0),
        refusals: AtomicU32::new(0),
        last_error: Mutex::new(None),
        touched: (0..n_files).map(|_| AtomicU64::new(0)).collect(),
        started: Instant::now(),
        outage: std::env::var("HOYOMI_DEBUG_OUTAGE").ok().and_then(|v| {
            let (span, refused) = match v.strip_suffix(":403") {
                Some(span) => (span.to_string(), true),
                None => (v, false),
            };
            let (from, to) = span.split_once('-')?;
            Some((from.parse().ok()?, to.parse().ok()?, refused))
        }),
        plan,
        cfg,
        tuning,
        progress: progress.clone(),
        ctl: ctl.clone(),
    });

    let max_conns = inner.tuning.max_conns.load(Ordering::Relaxed);
    let initial = if inner.tuning.adaptive.load(Ordering::Relaxed) {
        inner.tuning.first_conns()
    } else {
        max_conns
    };
    progress.limit.store(initial.clamp(1, HARD_MAX_CONNS), Ordering::Relaxed);

    // CPU + disk stage.
    let (tx, rx) = crossbeam_channel::unbounded::<Job>();
    let n_proc = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(4)
        .clamp(3, 16);
    let mut threads = Vec::new();
    for i in 0..n_proc {
        let inner = inner.clone();
        let rx = rx.clone();
        threads.push(
            std::thread::Builder::new()
                .name(format!("sophon-io-{}", i))
                .spawn(move || process_loop(inner, rx))?,
        );
    }
    drop(rx);

    let ctrl = tokio::spawn(controller(inner.clone()));

    let mut workers = Vec::new();
    if n_chunks > 0 {
        for i in 0..HARD_MAX_CONNS {
            workers.push(tokio::spawn(fetch_worker(inner.clone(), i, tx.clone())));
        }
    }
    drop(tx);
    for w in workers {
        let _ = w.await;
    }
    // Workers leave only once everything is written, cancelled or failed.
    let _ = tokio::task::spawn_blocking(move || {
        for t in threads {
            let _ = t.join();
        }
    })
    .await;
    ctrl.abort();
    progress.speed.store(0, Ordering::Relaxed);
    progress.disk_speed.store(0, Ordering::Relaxed);
    progress.active.store(0, Ordering::Relaxed);

    *progress.trouble.lock() = None;
    for h in &inner.handles {
        h.lock().take();
    }
    {
        // What was written last may still be on its way to the disk. Before
        // the journal says so for good (and, when this was the end of the
        // download, before the game is recorded as installed), see it there.
        // That is thousands of files after a run of small ones, and said
        // to be what is going on: nothing is downloading any more.
        progress.settling.store(true, Ordering::Relaxed);
        let inner = inner.clone();
        let _ = tokio::task::spawn_blocking(move || inner.settle()).await;
    }

    if let Some((msg, cause)) = inner.fatal.lock().take() {
        // Said so that the task can tell: the journal may then name chunks
        // that never reached the disk (see `failure::lost_write`).
        if inner.lost.load(Ordering::Relaxed) {
            return Err(failure::lost_write_of(cause, msg));
        }
        return Err(match cause {
            Some(cause) => failure::marked(cause, msg),
            None => anyhow!(msg),
        });
    }
    if inner.finished() {
        Ok(Outcome::Completed)
    } else {
        Ok(Outcome::Cancelled)
    }
}

enum FetchError {
    /// The request was too slow compared to the others; retry elsewhere.
    Slow,
    Other(String),
}

/// Wait until connection `me` may fetch a chunk: the download is not
/// paused, and `me` is among the connections in use. `false`: the download
/// is over, or stopped.
///
/// While neither holds it sleeps until it is woken, by whoever changes
/// what it waits for: a pause lifted (`Control::set_paused`), more
/// connections taken into use (`controller`), the last chunk written
/// (`process_loop`), the download stopped. Of the 128 connections there
/// are, most wait here for most of a download, and all of them for as long
/// as it is paused, which may be hours: looking again several times a
/// second, as they used to, kept the processor from ever going idle.
async fn my_turn(inner: &Inner, me: usize) -> bool {
    loop {
        if inner.ctl.cancel.is_cancelled() || inner.finished() {
            return false;
        }
        let mine = || !inner.ctl.is_paused() && me < inner.progress.limit.load(Ordering::Relaxed);
        if mine() {
            return true;
        }
        // Asked for before the second look: a wake that comes between that
        // look and the wait below is then not lost.
        let woken = inner.ctl.wake.notified();
        if mine() || inner.finished() {
            continue;
        }
        tokio::select! {
            _ = woken => {}
            _ = inner.ctl.cancel.cancelled() => {}
            _ = tokio::time::sleep(LOOK_AGAIN) => {}
        }
    }
}

/// The next chunk for connection `me` to fetch, once it is its turn and
/// there is one. `None`: the download is over, or stopped.
///
/// With nothing queued, the chunks in flight may still come back: too slow,
/// failed, or not what they should be. Whoever finds the queue empty sleeps
/// until one does (`Inner::put_back`), the last one is written
/// (`process_loop`) or the download is stopped. At the end of a download
/// that is every connection there is, for as long as the last chunk takes.
async fn next_chunk(inner: &Inner, me: usize) -> Option<u32> {
    loop {
        if !my_turn(inner, me).await {
            return None;
        }
        let next = || inner.queue.lock().pop_front();
        if let Some(idx) = next() {
            return Some(idx);
        }
        // As in `my_turn`: asked for before the second look, so that what is
        // put back between that look and the wait is not missed. A wake for
        // all reaches whoever has asked, whether it waits yet or not.
        let more = inner.more.notified();
        if let Some(idx) = next() {
            return Some(idx);
        }
        if inner.finished() {
            return None;
        }
        tokio::select! {
            _ = more => {}
            _ = inner.ctl.cancel.cancelled() => {}
            _ = tokio::time::sleep(LOOK_AGAIN) => {}
        }
    }
}

async fn fetch_worker(inner: Arc<Inner>, me: usize, tx: crossbeam_channel::Sender<Job>) {
    let mut streak: u32 = 0;
    while let Some(idx) = next_chunk(&inner, me).await {
        let chunk = &inner.plan.chunks[idx as usize];
        let units = (((chunk.csize as usize + chunk.dsize as usize) / BUDGET_UNIT) as u32 + 1)
            .min(inner.mem_units);
        let permit = tokio::select! {
            _ = inner.ctl.cancel.cancelled() => break,
            p = inner.mem.clone().acquire_many_owned(units) => match p {
                Ok(p) => p,
                Err(_) => break,
            },
        };

        // Pre-downloaded chunk? Use it instead of the network.
        if let Some(dir) = &inner.cfg.staging_dir {
            if !inner.cfg.stage_only && inner.staged.lock().contains(&*chunk.name) {
                if let Ok(data) = tokio::fs::read(dir.join(&*chunk.name)).await {
                    inner.progress.staged_bytes.fetch_add(data.len() as u64, Ordering::Relaxed);
                    let job = Job {
                        idx,
                        data: Bytes::from(data),
                        from_stage: true,
                        permit,
                    };
                    hand_over(&inner, &tx, job);
                    continue;
                }
                inner.staged.lock().remove(&*chunk.name);
            }
        }

        let source = &inner.plan.sources[chunk.source as usize];
        let pool = inner.edges.read()[chunk.source as usize].clone();
        let attempt = inner.attempts[idx as usize].load(Ordering::Relaxed) as usize;
        // Each worker has an address of its own and moves on after a failure;
        // an address that keeps failing is passed over for a while.
        let first = (me + attempt + streak as usize) % pool.len();
        let now = Instant::now();
        let pick = (0..pool.len())
            .map(|i| (first + i) % pool.len())
            .find(|i| !pool[*i].resting(now))
            .unwrap_or(first);
        let edge = &pool[pick];
        let url = format!(
            "{}/{}{}",
            source.prefix.trim_end_matches('/'),
            chunk.name,
            source.suffix
        );

        inner.progress.active.fetch_add(1, Ordering::Relaxed);
        let res = tokio::select! {
            _ = inner.ctl.cancel.cancelled() => {
                inner.progress.active.fetch_sub(1, Ordering::Relaxed);
                break;
            }
            r = fetch(&inner, &edge.client, &url, chunk.csize as usize, attempt < 2) => r,
        };
        inner.progress.active.fetch_sub(1, Ordering::Relaxed);

        match res {
            Ok(data) => {
                streak = 0;
                edge.worked();
                let job = Job {
                    idx,
                    data,
                    from_stage: false,
                    permit,
                };
                hand_over(&inner, &tx, job);
            }
            Err(FetchError::Slow) => {
                drop(permit);
                edge.failed();
                inner.progress.retries.fetch_add(1, Ordering::Relaxed);
                inner.tried(idx);
                // Front of the queue: this was a hedge, not a failure.
                inner.put_back(idx, true);
            }
            Err(FetchError::Other(why)) => {
                drop(permit);
                edge.failed();
                if !inner.requeue(idx, &why) {
                    break;
                }
                streak = (streak + 1).min(6);
                let backoff = Duration::from_millis(150u64 << streak).min(Duration::from_secs(6));
                tokio::select! {
                    _ = inner.ctl.cancel.cancelled() => break,
                    _ = tokio::time::sleep(backoff) => {}
                }
            }
        }
    }
}

async fn fetch(
    inner: &Inner,
    client: &reqwest::Client,
    url: &str,
    expect: usize,
    hedge: bool,
) -> Result<Bytes, FetchError> {
    let other = |e: String| FetchError::Other(e);
    if let Some((from, to, refused)) = inner.outage {
        let at = inner.started.elapsed().as_secs_f64();
        if at >= from && at < to {
            tokio::time::sleep(Duration::from_millis(200)).await;
            return Err(other(if refused { "HTTP 403 Forbidden (simulated)" } else { "simulated outage" }.into()));
        }
    }
    let mut resp = tokio::time::timeout(Duration::from_secs(15), client.get(url).send())
        .await
        .map_err(|_| other("timed out waiting for response".into()))?
        .map_err(|e| other(e.to_string()))?;
    if !resp.status().is_success() {
        return Err(other(format!("HTTP {}", resp.status())));
    }
    let started = Instant::now();
    // No more is taken than the manifest said there would be, and memory is
    // set aside for a chunk of ordinary size: the rest as it arrives.
    let most = if expect > 0 { expect } else { 1 << 30 };
    let mut buf = BytesMut::with_capacity(expect.clamp(16 * 1024, 16 << 20));
    // Whether any of it was taken under a speed limit.
    let mut limited = false;
    loop {
        let piece = tokio::time::timeout(Duration::from_secs(8), resp.chunk())
            .await
            .map_err(|_| other("connection stalled".into()))?
            .map_err(|e| other(e.to_string()))?;
        let Some(piece) = piece else { break };
        inner
            .progress
            .net_bytes
            .fetch_add(piece.len() as u64, Ordering::Relaxed);
        if buf.len() + piece.len() > most {
            return Err(other(format!("size mismatch: more than the {} bytes there should be", most)));
        }
        buf.extend_from_slice(&piece);
        limited |= inner.tuning.take(piece.len()).await;

        // Drop requests that crawl while everyone else is fast. Not one
        // that was held to a speed limit for any of its time, also when
        // the limit has gone since (a game has exited, the setting was
        // changed): what it averages is the limit's doing, and within a
        // second of the line being free again every such request would
        // be thrown away with what it had got, and its address marked.
        if hedge && !limited {
            let el = started.elapsed().as_secs_f64();
            if el > 3.0 {
                let mine = buf.len() as f64 / el;
                let active = inner.progress.active.load(Ordering::Relaxed).max(1) as f64;
                let avg = inner.progress.speed.load(Ordering::Relaxed) as f64 / active;
                let left = expect.saturating_sub(buf.len()) as f64;
                if avg > 0.0 && mine < avg * 0.2 && left > mine * 2.0 {
                    return Err(FetchError::Slow);
                }
            }
        }
    }
    if expect > 0 && buf.len() != expect {
        return Err(other(format!(
            "size mismatch: got {} of {} bytes",
            buf.len(),
            expect
        )));
    }
    Ok(buf.freeze())
}

#[cfg(test)]
mod tests;
