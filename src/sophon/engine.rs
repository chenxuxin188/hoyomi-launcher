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
use crate::fsx::write_all_at;
use anyhow::{anyhow, bail, Result};
use bytes::{Bytes, BytesMut};
use md5::{Digest, Md5};
use parking_lot::Mutex;
use std::collections::{HashMap, HashSet, VecDeque};
use std::fs::{File, OpenOptions};
use std::io::{BufWriter, Write};
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicU8, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::{OwnedSemaphorePermit, Semaphore};
use tokio_util::sync::CancellationToken;

/// Upper bound on fetch workers; the live limit is `Tuning::max_conns`.
pub const HARD_MAX_CONNS: usize = 128;
const BUDGET_UNIT: usize = 4096;
const SOFT_ATTEMPTS: u8 = 20;
const HARD_ATTEMPTS: u8 = 100;

/// Settings that can be changed while a download is running.
pub struct Tuning {
    pub max_conns: AtomicUsize,
    pub adaptive: AtomicBool,
    /// Bytes per second, 0 = unlimited.
    pub speed_limit: AtomicU64,
}

impl Tuning {
    pub fn new(max_conns: usize, adaptive: bool, speed_limit: u64) -> Self {
        Self {
            max_conns: AtomicUsize::new(max_conns),
            adaptive: AtomicBool::new(adaptive),
            speed_limit: AtomicU64::new(speed_limit),
        }
    }
}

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

#[derive(Default)]
pub struct Progress {
    pub total_bytes: AtomicU64,
    pub done_bytes: AtomicU64,
    pub total_net: AtomicU64,
    /// Every byte received from the network, retries included.
    pub net_bytes: AtomicU64,
    pub total_chunks: AtomicU64,
    pub done_chunks: AtomicU64,
    pub active: AtomicUsize,
    pub limit: AtomicUsize,
    pub retries: AtomicU64,
    /// Smoothed network speed, bytes per second.
    pub speed: AtomicU64,
    /// Smoothed write speed (decompressed), bytes per second.
    pub disk_speed: AtomicU64,
    /// Number of CDN addresses in use.
    pub edges: AtomicUsize,
    /// One sample per second, most recent last.
    pub history: Mutex<VecDeque<f32>>,
}

impl Progress {
    pub fn fraction(&self) -> f32 {
        let t = self.total_bytes.load(Ordering::Relaxed);
        if t == 0 {
            return 0.0;
        }
        (self.done_bytes.load(Ordering::Relaxed) as f64 / t as f64) as f32
    }

    /// Estimated seconds remaining, from the current network speed.
    pub fn eta_secs(&self) -> Option<u64> {
        let speed = self.speed.load(Ordering::Relaxed);
        if speed == 0 {
            return None;
        }
        let total_net = self.total_net.load(Ordering::Relaxed) as f64;
        let left = total_net * (1.0 - self.fraction() as f64);
        Some((left / speed as f64) as u64)
    }
}

pub struct Control {
    pub paused: AtomicBool,
    pub cancel: CancellationToken,
}

impl Default for Control {
    fn default() -> Self {
        Self {
            paused: AtomicBool::new(false),
            cancel: CancellationToken::new(),
        }
    }
}

#[derive(Debug, PartialEq, Eq, Clone, Copy)]
pub enum Outcome {
    Completed,
    Cancelled,
}

struct Job {
    idx: u32,
    data: Bytes,
    from_stage: bool,
    _permit: OwnedSemaphorePermit,
}

struct Inner {
    plan: Plan,
    cfg: EngineConfig,
    tuning: Arc<Tuning>,
    progress: Arc<Progress>,
    ctl: Arc<Control>,
    queue: Mutex<VecDeque<u32>>,
    attempts: Vec<AtomicU8>,
    remaining: AtomicUsize,
    handles: Vec<Mutex<Option<Arc<File>>>>,
    journal: Option<Mutex<BufWriter<File>>>,
    staged: Mutex<HashSet<String>>,
    fatal: Mutex<Option<String>>,
    mem: Arc<Semaphore>,
    mem_units: u32,
    limiter: Limiter,
    /// Per chunk source: one client per CDN address.
    clients: Vec<Vec<reqwest::Client>>,
    last_success: Mutex<Instant>,
}

impl Inner {
    fn fail(&self, msg: String) {
        let mut f = self.fatal.lock();
        if f.is_none() {
            *f = Some(msg);
        }
        drop(f);
        self.ctl.cancel.cancel();
    }

    /// Put a chunk back after a failed attempt. Returns false if we gave up.
    fn requeue(&self, idx: u32, why: &str) -> bool {
        self.progress.retries.fetch_add(1, Ordering::Relaxed);
        let n = self.attempts[idx as usize].fetch_add(1, Ordering::Relaxed) + 1;
        let stale = self.last_success.lock().elapsed() > Duration::from_secs(45);
        if n >= HARD_ATTEMPTS || (n >= SOFT_ATTEMPTS && stale) {
            self.fail(format!(
                "chunk {} failed after {} attempts: {}",
                self.plan.chunks[idx as usize].name, n, why
            ));
            return false;
        }
        // Back of the queue: spreads retries over time and over connections.
        self.queue.lock().push_back(idx);
        true
    }

    fn file(&self, idx: u32) -> std::io::Result<Arc<File>> {
        let mut slot = self.handles[idx as usize].lock();
        if let Some(f) = slot.as_ref() {
            return Ok(f.clone());
        }
        let f = Arc::new(
            OpenOptions::new()
                .write(true)
                .create(true)
                .truncate(false)
                .open(&self.plan.files[idx as usize].path)?,
        );
        *slot = Some(f.clone());
        Ok(f)
    }

    fn finished(&self) -> bool {
        self.remaining.load(Ordering::Acquire) == 0
    }
}

/// Create folders and size every file the plan is going to write into.
fn prepare(plan: &Plan) -> Result<()> {
    for d in &plan.dirs {
        std::fs::create_dir_all(d).ok();
    }
    for f in &plan.files {
        if let Some(parent) = f.path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let file = OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(false)
            .open(&f.path)
            .map_err(|e| anyhow!("cannot open {}: {}", f.path.display(), e))?;
        if file.metadata()?.len() != f.size {
            file.set_len(f.size)
                .map_err(|e| anyhow!("cannot allocate {}: {}", f.path.display(), e))?;
        }
    }
    Ok(())
}

fn client_builder() -> reqwest::ClientBuilder {
    reqwest::Client::builder()
        .user_agent(USER_AGENT)
        // HTTP/1.1 on purpose: many independent TCP streams beat one
        // multiplexed HTTP/2 connection for bulk throughput.
        .http1_only()
        .tcp_nodelay(true)
        .pool_max_idle_per_host(HARD_MAX_CONNS * 2)
        .pool_idle_timeout(Duration::from_secs(45))
        .tcp_keepalive(Duration::from_secs(30))
        .connect_timeout(Duration::from_secs(8))
}

/// Build one client per address the CDN host resolves to.
async fn clients_for(prefix: &str) -> Vec<reqwest::Client> {
    let mut out = Vec::new();
    if let Ok(url) = reqwest::Url::parse(prefix) {
        if let (Some(host), Some(port)) = (url.host_str(), url.port_or_known_default()) {
            if let Ok(addrs) = tokio::net::lookup_host((host, port)).await {
                let all: Vec<SocketAddr> = addrs.collect();
                let mut picked: Vec<SocketAddr> = Vec::new();
                // Prefer IPv4; fall back to IPv6 only if that is all there is.
                for want_v4 in [true, false] {
                    for a in &all {
                        if a.is_ipv4() == want_v4 && !picked.contains(a) {
                            picked.push(*a);
                        }
                    }
                    if !picked.is_empty() {
                        break;
                    }
                }
                for addr in picked.into_iter().take(8) {
                    if let Ok(c) = client_builder().resolve(host, addr).build() {
                        out.push(c);
                    }
                }
            }
        }
    }
    if out.is_empty() {
        if let Ok(c) = client_builder().build() {
            out.push(c);
        }
    }
    out
}

/// Token bucket shared by every connection.
struct Limiter {
    tuning: Arc<Tuning>,
    state: Mutex<(f64, Instant)>,
}

impl Limiter {
    async fn take(&self, n: usize) {
        let rate = self.tuning.speed_limit.load(Ordering::Relaxed);
        if rate == 0 {
            return;
        }
        let wait = {
            let mut s = self.state.lock();
            let now = Instant::now();
            let rate = rate as f64;
            s.0 = (s.0 + now.duration_since(s.1).as_secs_f64() * rate).min(rate * 0.25);
            s.1 = now;
            s.0 -= n as f64;
            if s.0 < 0.0 {
                (-s.0 / rate).min(2.0)
            } else {
                0.0
            }
        };
        if wait > 0.0 {
            tokio::time::sleep(Duration::from_secs_f64(wait)).await;
        }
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
    progress.total_net.store(plan.total_net, Ordering::Relaxed);
    progress.total_chunks.store(plan.chunks.len() as u64, Ordering::Relaxed);
    progress.done_bytes.store(0, Ordering::Relaxed);
    progress.done_chunks.store(0, Ordering::Relaxed);

    let stage_only = cfg.stage_only;
    let plan = tokio::task::spawn_blocking(move || -> Result<Plan> {
        if !stage_only {
            prepare(&plan)?;
        }
        Ok(plan)
    })
    .await??;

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
            let f = OpenOptions::new().create(true).append(true).open(p)?;
            Some(Mutex::new(BufWriter::with_capacity(64 * 1024, f)))
        }
        None => None,
    };

    // One client set per distinct CDN host.
    let mut by_prefix: HashMap<String, Vec<reqwest::Client>> = HashMap::new();
    let mut clients = Vec::new();
    for s in &plan.sources {
        if !by_prefix.contains_key(&s.prefix) {
            let c = clients_for(&s.prefix).await;
            by_prefix.insert(s.prefix.clone(), c);
        }
        clients.push(by_prefix[&s.prefix].clone());
    }
    progress.edges.store(
        clients.iter().map(|c| c.len()).max().unwrap_or(1),
        Ordering::Relaxed,
    );

    let mem_units = (cfg.mem_budget / BUDGET_UNIT).max(1024) as u32;
    let n_chunks = plan.chunks.len();
    let n_files = plan.files.len();
    let inner = Arc::new(Inner {
        queue: Mutex::new((0..n_chunks as u32).collect()),
        attempts: (0..n_chunks).map(|_| AtomicU8::new(0)).collect(),
        remaining: AtomicUsize::new(n_chunks),
        handles: (0..n_files).map(|_| Mutex::new(None)).collect(),
        journal,
        staged: Mutex::new(staged),
        fatal: Mutex::new(None),
        mem: Arc::new(Semaphore::new(mem_units as usize)),
        mem_units,
        limiter: Limiter {
            tuning: tuning.clone(),
            state: Mutex::new((0.0, Instant::now())),
        },
        clients,
        last_success: Mutex::new(Instant::now()),
        plan,
        cfg,
        tuning,
        progress: progress.clone(),
        ctl: ctl.clone(),
    });

    let initial = if inner.tuning.adaptive.load(Ordering::Relaxed) {
        inner.tuning.max_conns.load(Ordering::Relaxed).min(32)
    } else {
        inner.tuning.max_conns.load(Ordering::Relaxed)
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

    if let Some(j) = &inner.journal {
        let _ = j.lock().flush();
    }
    for h in &inner.handles {
        h.lock().take();
    }

    if let Some(msg) = inner.fatal.lock().take() {
        bail!(msg);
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

async fn fetch_worker(inner: Arc<Inner>, me: usize, tx: crossbeam_channel::Sender<Job>) {
    let mut streak: u32 = 0;
    loop {
        if inner.ctl.cancel.is_cancelled() || inner.finished() {
            break;
        }
        if inner.ctl.paused.load(Ordering::Relaxed) {
            tokio::time::sleep(Duration::from_millis(150)).await;
            continue;
        }
        if me >= inner.progress.limit.load(Ordering::Relaxed) {
            tokio::time::sleep(Duration::from_millis(120)).await;
            continue;
        }
        let Some(idx) = inner.queue.lock().pop_front() else {
            // Nothing queued, but chunks are still in flight and may come back.
            tokio::time::sleep(Duration::from_millis(40)).await;
            continue;
        };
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
                    let _ = tx.send(Job {
                        idx,
                        data: Bytes::from(data),
                        from_stage: true,
                        _permit: permit,
                    });
                    continue;
                }
                inner.staged.lock().remove(&*chunk.name);
            }
        }

        let source = &inner.plan.sources[chunk.source as usize];
        let pool = &inner.clients[chunk.source as usize];
        let attempt = inner.attempts[idx as usize].load(Ordering::Relaxed) as usize;
        let client = &pool[(me + attempt + streak as usize) % pool.len()];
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
            r = fetch(&inner, client, &url, chunk.csize as usize, attempt < 2) => r,
        };
        inner.progress.active.fetch_sub(1, Ordering::Relaxed);

        match res {
            Ok(data) => {
                streak = 0;
                let _ = tx.send(Job {
                    idx,
                    data,
                    from_stage: false,
                    _permit: permit,
                });
            }
            Err(FetchError::Slow) => {
                drop(permit);
                inner.progress.retries.fetch_add(1, Ordering::Relaxed);
                inner.attempts[idx as usize].fetch_add(1, Ordering::Relaxed);
                // Front of the queue: this was a hedge, not a failure.
                inner.queue.lock().push_front(idx);
            }
            Err(FetchError::Other(why)) => {
                drop(permit);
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
    let mut resp = tokio::time::timeout(Duration::from_secs(15), client.get(url).send())
        .await
        .map_err(|_| other("timed out waiting for response".into()))?
        .map_err(|e| other(e.to_string()))?;
    if !resp.status().is_success() {
        return Err(other(format!("HTTP {}", resp.status())));
    }
    let started = Instant::now();
    let mut buf = BytesMut::with_capacity(expect.max(16 * 1024));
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
        buf.extend_from_slice(&piece);
        inner.limiter.take(piece.len()).await;

        // Drop requests that crawl while everyone else is fast.
        if hedge && inner.tuning.speed_limit.load(Ordering::Relaxed) == 0 {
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

fn process_loop(inner: Arc<Inner>, rx: crossbeam_channel::Receiver<Job>) {
    let mut dctx = match zstd::bulk::Decompressor::new() {
        Ok(d) => d,
        Err(e) => {
            inner.fail(format!("zstd init failed: {}", e));
            return;
        }
    };
    let mut buf: Vec<u8> = Vec::new();
    while let Ok(job) = rx.recv() {
        if inner.ctl.cancel.is_cancelled() {
            continue; // drain
        }
        let chunk = &inner.plan.chunks[job.idx as usize];
        let source = &inner.plan.sources[chunk.source as usize];
        let dsize = chunk.dsize as usize;

        let data: &[u8] = if source.compressed {
            buf.clear();
            buf.reserve(dsize.max(1));
            match dctx.decompress_to_buffer(&job.data[..], &mut buf) {
                Ok(_) => &buf[..],
                Err(_) => &[],
            }
        } else {
            &job.data[..]
        };

        let good = data.len() == dsize && Md5::digest(data).as_slice() == chunk.md5;
        if !good {
            if job.from_stage {
                inner.staged.lock().remove(&*chunk.name);
                inner.queue.lock().push_front(job.idx);
            } else {
                inner.requeue(job.idx, "corrupted chunk (hash mismatch)");
            }
            continue;
        }

        if inner.cfg.stage_only {
            if let Some(dir) = &inner.cfg.staging_dir {
                let tmp = dir.join(format!("{}.part", chunk.name));
                let dst = dir.join(&*chunk.name);
                let res = std::fs::write(&tmp, &job.data[..]).and_then(|_| std::fs::rename(&tmp, &dst));
                if let Err(e) = res {
                    inner.fail(format!("cannot write {}: {}", dst.display(), e));
                    continue;
                }
            }
            inner
                .progress
                .done_bytes
                .fetch_add(dsize as u64, Ordering::Relaxed);
        } else {
            let mut failed = false;
            for t in &chunk.targets {
                let res = inner
                    .file(t.file)
                    .and_then(|f| write_all_at(&f, data, t.offset));
                if let Err(e) = res {
                    inner.fail(format!(
                        "cannot write {}: {}",
                        inner.plan.files[t.file as usize].path.display(),
                        e
                    ));
                    failed = true;
                    break;
                }
                if let Some(j) = &inner.journal {
                    let _ = j.lock().write_all(&t.key.to_le_bytes());
                }
                inner
                    .progress
                    .done_bytes
                    .fetch_add(dsize as u64, Ordering::Relaxed);
                let f = &inner.plan.files[t.file as usize];
                if f.pending.fetch_sub(1, Ordering::AcqRel) == 1 {
                    // Last write for this file: release the handle.
                    inner.handles[t.file as usize].lock().take();
                }
            }
            if failed {
                continue;
            }
        }

        *inner.last_success.lock() = Instant::now();
        inner.progress.done_chunks.fetch_add(1, Ordering::Relaxed);
        inner.remaining.fetch_sub(1, Ordering::AcqRel);
    }
}

/// Speed sampling, journal flushing and adaptive connection control.
async fn controller(inner: Arc<Inner>) {
    let p = &inner.progress;
    let mut tick = tokio::time::interval(Duration::from_millis(250));
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let mut window: VecDeque<(Instant, u64, u64)> = VecDeque::new();
    let mut n: u64 = 0;

    // Adaptive state.
    let mut period_start = Instant::now();
    let mut period_bytes = p.net_bytes.load(Ordering::Relaxed);
    let mut prev: Option<(usize, f64)> = None; // (limit, rate) of the last accepted step
    let mut hold_until: Option<Instant> = None;
    let mut hold_rate = 0.0f64;
    let mut low_periods = 0u32;

    loop {
        tick.tick().await;
        n += 1;
        let now = Instant::now();
        let net = p.net_bytes.load(Ordering::Relaxed);
        let disk = p.done_bytes.load(Ordering::Relaxed);
        window.push_back((now, net, disk));
        while window.len() > 9 {
            window.pop_front();
        }
        if let (Some(first), Some(last)) = (window.front(), window.back()) {
            let dt = last.0.duration_since(first.0).as_secs_f64();
            if dt > 0.2 {
                p.speed
                    .store(((last.1 - first.1) as f64 / dt) as u64, Ordering::Relaxed);
                p.disk_speed
                    .store((last.2.saturating_sub(first.2) as f64 / dt) as u64, Ordering::Relaxed);
            }
        }

        if n % 4 != 0 {
            continue;
        }
        // Once per second.
        {
            let mut h = p.history.lock();
            h.push_back(p.speed.load(Ordering::Relaxed) as f32);
            while h.len() > 180 {
                h.pop_front();
            }
        }
        if let Some(j) = &inner.journal {
            let _ = j.lock().flush();
        }

        let max = inner
            .tuning
            .max_conns
            .load(Ordering::Relaxed)
            .clamp(1, HARD_MAX_CONNS);
        let limit = p.limit.load(Ordering::Relaxed);
        let paused = inner.ctl.paused.load(Ordering::Relaxed);
        let limited = inner.tuning.speed_limit.load(Ordering::Relaxed) > 0;
        if !inner.tuning.adaptive.load(Ordering::Relaxed) {
            p.limit.store(max, Ordering::Relaxed);
            period_start = now;
            period_bytes = net;
            continue;
        }
        if limit > max {
            p.limit.store(max, Ordering::Relaxed);
        }
        // Disk-bound (memory budget exhausted), paused or rate limited:
        // more connections cannot help, do not learn from this period.
        let disk_bound = inner.mem.available_permits() < (inner.mem_units as usize) / 8;
        if paused || limited || disk_bound {
            period_start = now;
            period_bytes = net;
            continue;
        }

        let secs = now.duration_since(period_start).as_secs_f64();
        if secs < 4.0 {
            continue;
        }
        let rate = (net - period_bytes) as f64 / secs;
        period_start = now;
        period_bytes = net;
        let limit = p.limit.load(Ordering::Relaxed);
        let step_up = |l: usize| (l + (l / 3).max(4)).min(max);

        if let Some(until) = hold_until {
            // Holding at a plateau; re-probe periodically or when speed sags.
            if rate < hold_rate * 0.7 {
                low_periods += 1;
            } else {
                low_periods = 0;
                hold_rate = hold_rate.max(rate * 0.9);
            }
            if (now >= until || low_periods >= 2) && limit < max {
                hold_until = None;
                low_periods = 0;
                prev = Some((limit, rate));
                p.limit.store(step_up(limit), Ordering::Relaxed);
            }
            continue;
        }

        match prev {
            None => {
                prev = Some((limit, rate));
                if limit < max {
                    p.limit.store(step_up(limit), Ordering::Relaxed);
                } else {
                    hold_until = Some(now + Duration::from_secs(30));
                    hold_rate = rate;
                }
            }
            Some((prev_limit, prev_rate)) => {
                if rate > prev_rate * 1.03 && limit < max {
                    // Still scaling: keep climbing.
                    prev = Some((limit, rate));
                    p.limit.store(step_up(limit), Ordering::Relaxed);
                } else {
                    // Plateau. Keep the extra connections only if they did not hurt.
                    let keep = if rate >= prev_rate * 0.97 { limit } else { prev_limit };
                    p.limit.store(keep.min(max), Ordering::Relaxed);
                    hold_until = Some(now + Duration::from_secs(30));
                    hold_rate = rate.max(prev_rate);
                    prev = None;
                }
            }
        }
    }
}

/// Read a resume journal: the set of chunk keys that were already written.
pub fn read_journal(path: &std::path::Path) -> HashSet<u64> {
    let mut out = HashSet::new();
    if let Ok(data) = std::fs::read(path) {
        for c in data.chunks_exact(8) {
            out.insert(u64::from_le_bytes(c.try_into().unwrap()));
        }
    }
    out
}
