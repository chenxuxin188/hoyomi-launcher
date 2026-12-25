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
    /// Why nothing is arriving, while nothing is: the last error, for as
    /// long as the download keeps trying without getting anywhere.
    pub trouble: Mutex<Option<String>>,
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
    fatal: Mutex<Option<(String, Option<Cause>)>>,
    mem: Arc<Semaphore>,
    mem_units: u32,
    limiter: Limiter,
    /// Per chunk source: the CDN addresses it is fetched from. Looked up
    /// anew when nothing gets through (see `controller`).
    edges: RwLock<Vec<Arc<Vec<Edge>>>>,
    last_success: Mutex<Instant>,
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

/// One address of the CDN, with its own connections.
struct Edge {
    client: reqwest::Client,
    /// Requests in a row that failed or crawled.
    fails: AtomicU32,
    /// Left alone until then, after too many of those.
    rest_until: Mutex<Option<Instant>>,
}

impl Edge {
    fn new(client: reqwest::Client) -> Self {
        Self {
            client,
            fails: AtomicU32::new(0),
            rest_until: Mutex::new(None),
        }
    }

    fn resting(&self, now: Instant) -> bool {
        self.rest_until.lock().is_some_and(|until| now < until)
    }

    fn failed(&self) {
        if self.fails.fetch_add(1, Ordering::Relaxed) + 1 >= 3 {
            // One more failure after the rest sends it straight back.
            self.fails.store(2, Ordering::Relaxed);
            *self.rest_until.lock() = Some(Instant::now() + Duration::from_secs(30));
        }
    }

    fn worked(&self) {
        self.fails.store(0, Ordering::Relaxed);
    }
}

impl Inner {
    fn fail(&self, msg: String) {
        self.fail_for(msg, None);
    }

    /// End the download over a file that could not be written.
    fn cannot_write(&self, path: &std::path::Path, e: &std::io::Error) {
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

    /// Put a chunk back after a failed attempt. Returns false if we gave up.
    fn requeue(&self, idx: u32, why: &str) -> bool {
        self.progress.retries.fetch_add(1, Ordering::Relaxed);
        self.errors.fetch_add(1, Ordering::Relaxed);
        if why.starts_with("HTTP 4") {
            self.refusals.fetch_add(1, Ordering::Relaxed);
        }
        *self.last_error.lock() = Some(why.to_string());
        let quiet = self.last_success.lock().elapsed();
        if !counts_against_chunk(why, quiet) {
            // The line is down. The download waits for it however long that
            // takes, saying so on screen (see `controller`), whether a
            // hundred thousand chunks are left or three.
            self.queue.lock().push_back(idx);
            return true;
        }
        let n = self.attempts[idx as usize].fetch_add(1, Ordering::Relaxed) + 1;
        let stale = quiet > Duration::from_secs(45);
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
        // Not once the download is ending. A file that stays held is waited
        // for under this lock, and every thread with a chunk of it queues
        // here meanwhile: when the first has given up and ended the
        // download, the others are not to wait their two seconds each.
        if self.ctl.cancel.is_cancelled() {
            return Err(std::io::ErrorKind::Interrupted.into());
        }
        let path = &self.plan.files[idx as usize].path;
        let opened = patiently("opening", path, || {
            OpenOptions::new().write(true).create(true).truncate(false).open(path)
        });
        match opened {
            Ok(f) => {
                let f = Arc::new(f);
                *slot = Some(f.clone());
                Ok(f)
            }
            Err(e) => {
                // Put on record before the lock is let go, or the thread
                // that is next in line here would not find the download
                // ended yet and would wait its own two seconds. A download
                // the user stopped meanwhile has not failed.
                if !self.ctl.cancel.is_cancelled() {
                    self.cannot_write(path, &e);
                }
                Err(e)
            }
        }
    }

    fn finished(&self) -> bool {
        self.remaining.load(Ordering::Acquire) == 0
    }

    /// Have the files written in the last minute, and the journal, put on
    /// the disk. Older writes Windows has long seen to by itself; should the
    /// computer go down before it has, the next run notices that it did
    /// (`util::crashed_since`) and reads the files again.
    fn settle(&self) {
        // At the end of a download more is made sure of: from then on the
        // game counts as installed, and nothing looks at its files again.
        let (recent_ms, most) = if self.finished() { (300_000, usize::MAX) } else { (60_000, 4000) };
        let now = self.started.elapsed().as_millis() as u64;
        let mut synced = 0;
        for (file, touched) in self.plan.files.iter().zip(&self.touched) {
            let at = touched.load(Ordering::Relaxed);
            if at == 0 || now.saturating_sub(at) > recent_ms || synced >= most {
                continue;
            }
            if let Ok(f) = OpenOptions::new().write(true).open(&file.path) {
                let _ = f.sync_data();
                synced += 1;
            }
        }
        if let Some(j) = &self.journal {
            let mut j = j.lock();
            let _ = j.flush();
            let _ = j.get_ref().sync_data();
        }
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
        // The errors keep their kind: a full disk and a file in use are
        // told to the user as such (see `failure`).
        let file = patiently("opening", &f.path, || OpenOptions::new().write(true).create(true).truncate(false).open(&f.path))
            .with_context(|| format!("cannot open {}", f.path.display()))?;
        if file.metadata()?.len() != f.size {
            file.set_len(f.size).with_context(|| format!("cannot allocate {}", f.path.display()))?;
        }
    }
    Ok(())
}

fn client_builder() -> reqwest::ClientBuilder {
    reqwest::Client::builder()
        // A chunk is checked against the manifest whatever it came over, but
        // the server is not to be made to talk to just anything.
        .https_only(true)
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

/// The addresses every chunk source is served from: one list per source,
/// shared by the sources that have the same host.
async fn resolve_edges(plan: &Plan) -> Vec<Arc<Vec<Edge>>> {
    let mut by_prefix: HashMap<&str, Arc<Vec<Edge>>> = HashMap::new();
    let mut out = Vec::new();
    for s in &plan.sources {
        if !by_prefix.contains_key(s.prefix.as_str()) {
            let edges = clients_for(&s.prefix).await.into_iter().map(Edge::new).collect();
            by_prefix.insert(&s.prefix, Arc::new(edges));
        }
        out.push(by_prefix[s.prefix.as_str()].clone());
    }
    out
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
        edges: RwLock::new(edges),
        last_success: Mutex::new(Instant::now()),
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
        Adaptive::start(max_conns)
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
        let inner = inner.clone();
        let _ = tokio::task::spawn_blocking(move || inner.settle()).await;
    }

    if let Some((msg, cause)) = inner.fatal.lock().take() {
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
                let _ = tx.send(Job {
                    idx,
                    data,
                    from_stage: false,
                    _permit: permit,
                });
            }
            Err(FetchError::Slow) => {
                drop(permit);
                edge.failed();
                inner.progress.retries.fetch_add(1, Ordering::Relaxed);
                inner.attempts[idx as usize].fetch_add(1, Ordering::Relaxed);
                // Front of the queue: this was a hedge, not a failure.
                inner.queue.lock().push_front(idx);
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
                // A file just made is what a virus scanner looks at next,
                // and this happens once for every chunk: see `patiently`.
                let res = patiently("writing", &tmp, || std::fs::write(&tmp, &job.data[..]))
                    .and_then(|_| patiently("renaming", &tmp, || std::fs::rename(&tmp, &dst)));
                if let Err(e) = res {
                    inner.cannot_write(&dst, &e);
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
                // Stopped meanwhile, by the user or by a write that failed
                // elsewhere: nothing more is begun, and nothing waited for.
                if inner.ctl.cancel.is_cancelled() {
                    failed = true;
                    break;
                }
                let path = &inner.plan.files[t.file as usize].path;
                let res = inner
                    .file(t.file)
                    .and_then(|f| patiently("writing", path, || write_all_at(&f, data, t.offset)));
                if let Err(e) = res {
                    // What fails once the download is ending is not what
                    // ended it: the failure that did is on record already,
                    // and a download the user stopped has not failed.
                    if !inner.ctl.cancel.is_cancelled() {
                        inner.cannot_write(path, &e);
                    }
                    failed = true;
                    break;
                }
                if let Some(j) = &inner.journal {
                    let _ = j.lock().write_all(&t.key.to_le_bytes());
                }
                inner.touched[t.file as usize].store(inner.started.elapsed().as_millis().max(1) as u64, Ordering::Relaxed);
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
        inner.errors.store(0, Ordering::Relaxed);
        inner.refusals.store(0, Ordering::Relaxed);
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

    let began = Instant::now();
    let mut period_start = Instant::now();
    let mut period_bytes = p.net_bytes.load(Ordering::Relaxed);
    let mut period_chunks = p.done_chunks.load(Ordering::Relaxed);
    let mut adaptive = Adaptive::default();
    let mut resolved = Instant::now();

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

        if !n.is_multiple_of(4) {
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

        // Nothing getting through? Say why, look the addresses up again (a
        // changed network or VPN leaves the old ones unreachable), and give
        // up only where the server itself says no.
        let quiet = inner.last_success.lock().elapsed();
        let errors = inner.errors.load(Ordering::Relaxed);
        if errors >= 5 && quiet > Duration::from_secs(15) && !inner.ctl.paused.load(Ordering::Relaxed) {
            *p.trouble.lock() = inner.last_error.lock().clone();
            if errors >= 60 && quiet > Duration::from_secs(60) && inner.refusals.load(Ordering::Relaxed) >= errors {
                let why = inner.last_error.lock().clone().unwrap_or_default();
                inner.fail(format!("the download server refuses the files: {}", why));
            } else if resolved.elapsed() > Duration::from_secs(30) {
                resolved = Instant::now();
                let fresh = resolve_edges(&inner.plan).await;
                p.edges.store(fresh.iter().map(|e| e.len()).max().unwrap_or(1), Ordering::Relaxed);
                *inner.edges.write() = fresh;
            }
        } else if errors == 0 && p.trouble.lock().is_some() {
            *p.trouble.lock() = None;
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
        if secs < adaptive.period() {
            continue;
        }
        let chunks = p.done_chunks.load(Ordering::Relaxed);
        let rate = Rate {
            bytes: (net - period_bytes) as f64 / secs,
            chunks: chunks.saturating_sub(period_chunks) as f64 / secs,
        };
        period_start = now;
        period_bytes = net;
        period_chunks = chunks;
        let limit = p.limit.load(Ordering::Relaxed);
        let next = adaptive.step(began.elapsed().as_secs_f64(), limit, rate, max);
        p.limit.store(next.clamp(1, max), Ordering::Relaxed);
    }
}

/// What a few seconds of downloading brought: bytes and chunks a second.
#[derive(Clone, Copy, Default)]
struct Rate {
    bytes: f64,
    chunks: f64,
}

impl Rate {
    /// How much more this is than `before`. A game is large files in large
    /// chunks here and thousands of small ones there, and going from one to
    /// the other changes the bytes a second several times over whatever the
    /// connections do; the chunks a second then change the other way. So
    /// the better of the two counts: both fall only if less gets through.
    fn gain(self, before: Rate) -> f64 {
        let ratio = |now: f64, before: f64| if before > 0.0 { now / before } else { f64::INFINITY };
        ratio(self.bytes, before.bytes).max(ratio(self.chunks, before.chunks))
    }

    /// Each connection is getting little, and not because the chunks are
    /// small and soon done: the connections are sharing a line that is full.
    fn thin(self, limit: usize) -> bool {
        let each = limit.max(1) as f64;
        self.bytes / each < Adaptive::THIN && self.chunks / each < 1.0
    }
}

/// How many connections to use, learnt from what each few seconds of
/// downloading brought in.
///
/// It starts low and doubles while that pays, which takes a fast line to
/// its full speed within seconds; then it stays where more connections
/// stopped helping. From there it tries more from time to time (less often
/// while that keeps bringing nothing, at once when the speed sags), and
/// tries fewer where each connection gets so little that they are plainly
/// sharing a line that is already full: the same speed over fewer
/// connections leaves the line usable for everything else on it.
#[derive(Default)]
struct Adaptive {
    /// The change being tried, and what there was before it.
    trial: Option<Trial>,
    /// Staying put: until when, and the rate that is held.
    hold: Option<Hold>,
    /// Seconds to the next try at more connections.
    gap: f64,
    /// No try at fewer before then.
    no_less_before: f64,
    /// The connections are up and chunks have begun to arrive.
    warm: bool,
}

#[derive(Clone, Copy, PartialEq)]
enum Way {
    /// Doubling at the start.
    Ramp,
    More,
    Fewer,
}

struct Trial {
    way: Way,
    from: usize,
    rate: Rate,
}

struct Hold {
    until: f64,
    rate: Rate,
    low: u32,
}

impl Adaptive {
    const FIRST: usize = 32;
    const FEWEST: usize = 4;
    /// Below this per connection (bytes a second) a chunk takes many
    /// seconds, and the connections are in each other's way.
    const THIN: f64 = 256.0 * 1024.0;
    const GAP: f64 = 30.0;
    const LONGEST_GAP: f64 = 120.0;
    /// After fewer connections turned out slower: not tried again for this long.
    const NO_LESS: f64 = 300.0;

    fn start(max: usize) -> usize {
        max.clamp(1, Self::FIRST)
    }

    /// Seconds of downloading to judge a step by: short while doubling.
    fn period(&self) -> f64 {
        match &self.trial {
            Some(t) if t.way == Way::Ramp => 2.0,
            None if self.hold.is_none() => 2.0,
            _ => 4.0,
        }
    }

    fn settle(&mut self, now: f64, limit: usize, rate: Rate) {
        // Where the connections are thin, fewer are tried next thing.
        let thin = rate.thin(limit) && limit > Self::FEWEST && now >= self.no_less_before;
        if self.gap == 0.0 {
            self.gap = Self::GAP;
        }
        self.hold = Some(Hold {
            until: if thin { now } else { now + self.gap },
            rate,
            low: 0,
        });
    }

    /// `now`: seconds since the download began. `limit`: connections in use
    /// over the period just ended, `rate`: what it brought, `max`: the most
    /// the settings allow. Returns the limit to go on with.
    fn step(&mut self, now: f64, limit: usize, rate: Rate, max: usize) -> usize {
        let more = |l: usize| (l + (l / 3).max(4)).min(max);
        let fewer = |l: usize| (l * 3 / 4).max(Self::FEWEST);

        if !self.warm {
            // Nothing is learnt from the seconds in which the connections
            // are being made and the first chunks are on their way: little
            // arrives then on any line, and it would pass for a slow one.
            self.warm = rate.chunks > 0.0;
            return limit;
        }
        if rate.bytes <= 0.0 && rate.chunks <= 0.0 {
            // Nothing arrived at all: the line is down. Nothing is learnt
            // about connections from that, least of all that more of them
            // would help; it goes on as it was when the line is back.
            return limit;
        }

        if let Some(hold) = &mut self.hold {
            // Less than there was, whichever way it is counted.
            let sagging = rate.gain(hold.rate) < 0.7;
            hold.low = if sagging { hold.low + 1 } else { 0 };
            if !sagging {
                hold.rate.bytes = hold.rate.bytes.max(rate.bytes * 0.9);
                hold.rate.chunks = hold.rate.chunks.max(rate.chunks * 0.9);
            }
            let sagged = hold.low >= 2;
            if now < hold.until && !sagged {
                return limit;
            }
            let way = if !sagged && rate.thin(limit) && limit > Self::FEWEST && now >= self.no_less_before {
                Way::Fewer
            } else if limit < max {
                Way::More
            } else {
                hold.until = now + self.gap;
                hold.rate = rate;
                hold.low = 0;
                return limit;
            };
            self.hold = None;
            self.trial = Some(Trial { way, from: limit, rate });
            return if way == Way::Fewer { fewer(limit) } else { more(limit) };
        }

        match self.trial.take() {
            None => {
                // Thin already: the line is full, and more would only crowd it.
                if limit >= max || rate.thin(limit) {
                    self.settle(now, limit, rate);
                    return limit;
                }
                self.trial = Some(Trial { way: Way::Ramp, from: limit, rate });
                (limit * 2).min(max)
            }
            Some(Trial { way: Way::Ramp, from, rate: before }) => {
                let gain = rate.gain(before);
                if gain > 1.10 && limit < max {
                    self.trial = Some(Trial { way: Way::Ramp, from: limit, rate });
                    return (limit * 2).min(max);
                }
                // The extra connections stay only if they brought something.
                let keep = if gain > 1.03 { limit } else { from };
                self.settle(now, keep, if keep == limit { rate } else { before });
                keep
            }
            Some(Trial { way: Way::More, from, rate: before }) => {
                let gain = rate.gain(before);
                if gain > 1.03 {
                    self.gap = Self::GAP;
                    if limit < max {
                        // A third more brought a good deal more: there is
                        // far to go, and it is gone in doubles again.
                        let way = if gain > 1.10 { Way::Ramp } else { Way::More };
                        self.trial = Some(Trial { way, from: limit, rate });
                        return if way == Way::Ramp { (limit * 2).min(max) } else { more(limit) };
                    }
                    self.settle(now, limit, rate);
                    limit
                } else {
                    self.gap = (self.gap.max(Self::GAP) * 2.0).min(Self::LONGEST_GAP);
                    self.settle(now, from, before);
                    from
                }
            }
            Some(Trial { way: Way::Fewer, from, rate: before }) => {
                if rate.gain(before) >= 0.97 {
                    // As fast with fewer: stay, and see whether fewer still will do.
                    self.settle(now, limit, rate);
                    limit
                } else {
                    self.no_less_before = now + Self::NO_LESS;
                    self.settle(now, from, before);
                    from
                }
            }
        }
    }
}

/// Read a resume journal: the set of chunk keys that were already written.
pub fn read_journal(path: &std::path::Path) -> HashSet<u64> {
    let mut out = HashSet::new();
    if let Ok(data) = std::fs::read(path) {
        for c in data.as_chunks::<8>().0 {
            out.insert(u64::from_le_bytes(*c));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    const KB: f64 = 1024.0;
    const MB: f64 = 1024.0 * 1024.0;

    /// A line to download over, and what is downloaded.
    struct Line {
        /// Bytes a second it carries in all.
        all: f64,
        /// The most one connection gets of that.
        each: f64,
        /// Seconds a request takes before its first byte.
        wait: f64,
        /// Size of the chunks being downloaded, by the second.
        chunk: fn(usize) -> f64,
    }

    impl Line {
        fn rate(&self, conns: usize, second: usize) -> Rate {
            let size = (self.chunk)(second);
            let each = self.each.min(self.all / conns as f64);
            let chunks = conns as f64 / (self.wait + size / each);
            Rate { bytes: chunks * size, chunks }
        }
    }

    /// Run the controller against `line`. Returns the limit second by second.
    fn simulate(line: &Line, max: usize, secs: usize) -> Vec<usize> {
        simulate_from(line, max, secs, 0)
    }

    /// The same, with nothing arriving for the first `dead` seconds and
    /// the speed building up over the four after them.
    fn simulate_from(line: &Line, max: usize, secs: usize, dead: usize) -> Vec<usize> {
        let mut a = Adaptive::default();
        let mut limit = Adaptive::start(max);
        let (mut since, mut got) = (0.0, Rate::default());
        let mut out = Vec::new();
        for t in 1..=secs {
            // A little unevenness, the same on every run.
            let wobble = 1.0 + 0.01 * ((t * 7919 % 13) as f64 - 6.0) / 6.0;
            let rate = line.rate(limit, t);
            let up = if dead > 0 { (t.saturating_sub(dead) as f64 / 4.0).min(1.0) } else { 1.0 };
            got.bytes += rate.bytes * wobble * up;
            got.chunks += rate.chunks * wobble * up;
            since += 1.0;
            if since >= a.period() {
                let over = Rate { bytes: got.bytes / since, chunks: got.chunks / since };
                limit = a.step(t as f64, limit, over, max).clamp(1, max);
                since = 0.0;
                got = Rate::default();
            }
            out.push(limit);
        }
        out
    }

    fn share_at(limits: &[usize], limit: usize) -> f64 {
        limits.iter().filter(|l| **l == limit).count() as f64 / limits.len() as f64
    }

    #[test]
    fn a_fast_line_is_filled_within_seconds_and_stays_filled() {
        // 200 MB/s to be had, 3.5 MB/s per connection: it takes them all.
        let line = Line { all: 200.0 * MB, each: 3.5 * MB, wait: 0.05, chunk: |_| MB };
        let limits = simulate(&line, 64, 600);
        assert_eq!(limits[7], 64, "at full strength after eight seconds: {:?}", &limits[..10]);
        assert!(limits[8..].iter().all(|l| *l == 64), "and never below it again");
    }

    #[test]
    fn connections_that_bring_nothing_are_not_kept() {
        // The same line with 128 allowed, and nothing to be had from
        // overlapping the waits: 64 is where it stops paying.
        let line = Line { all: 200.0 * MB, each: 3.5 * MB, wait: 0.0, chunk: |_| MB };
        let limits = simulate(&line, 128, 900);
        let settled = &limits[20..];
        assert!(share_at(settled, 64) >= 0.9, "mostly at 64, the rest brief tries at more");
        assert!(settled.iter().all(|l| *l >= 64), "a full line is never tried with fewer");
        assert_eq!(*limits.last().unwrap(), 64);
    }

    #[test]
    fn a_slow_line_ends_up_with_few_connections() {
        // 10 Mbit/s: the connections it begins with would get 39 KB/s each.
        let line = Line { all: 1.25 * MB, each: 3.5 * MB, wait: 0.05, chunk: |_| MB };
        let limits = simulate(&line, 64, 900);
        assert!(limits.iter().all(|l| *l <= Adaptive::FIRST), "never more than it began with");
        assert_eq!(limits[59], 4, "down to the fewest within the first minute: {:?}", &limits[..60]);
        assert!(share_at(&limits[60..], 4) >= 0.9, "and mostly staying there");
    }

    #[test]
    fn a_line_in_between_keeps_what_it_began_with() {
        // 100 Mbit/s: full with four connections, comfortable with what
        // it begins with (375 KB/s each). Neither more nor fewer.
        let line = Line { all: 12.0 * MB, each: 3.5 * MB, wait: 0.0, chunk: |_| MB };
        let limits = simulate(&line, 64, 300);
        assert!(share_at(&limits[10..], Adaptive::FIRST) >= 0.9);
    }

    #[test]
    fn smaller_files_coming_up_do_not_pass_for_a_full_line() {
        // Large chunks for the first seconds, then thousands of small ones:
        // the bytes a second fall to less than half just as more connections
        // are being tried. That is the files, not the line, which carries
        // four times as much with four times the connections.
        let line = Line {
            all: 200.0 * MB,
            each: 3.5 * MB,
            wait: 0.05,
            chunk: |second| if second <= 4 { 2.0 * MB } else { 100.0 * KB },
        };
        let limits = simulate(&line, 64, 300);
        assert_eq!(limits[11], 64, "all of them within twelve seconds: {:?}", &limits[..14]);
        assert!(limits[12..].iter().all(|l| *l == 64));
        // The other way about: small ones first.
        let line = Line {
            all: 200.0 * MB,
            each: 3.5 * MB,
            wait: 0.05,
            chunk: |second| if second <= 4 { 100.0 * KB } else { 2.0 * MB },
        };
        let limits = simulate(&line, 64, 300);
        assert_eq!(limits[11], 64, "{:?}", &limits[..14]);
        // And changing back and forth for good, every seven seconds.
        let line = Line {
            all: 200.0 * MB,
            each: 3.5 * MB,
            wait: 0.05,
            chunk: |second| if second / 7 % 2 == 0 { 2.0 * MB } else { 60.0 * KB },
        };
        let limits = simulate(&line, 64, 600);
        assert!(share_at(&limits[30..], 64) >= 0.95, "at 64 for {:.0}% of the time", share_at(&limits[30..], 64) * 100.0);
    }

    #[test]
    fn a_slow_start_is_not_a_slow_line() {
        // Twelve seconds until the server answers at all, then a few more
        // until the connections are up to speed.
        let line = Line { all: 200.0 * MB, each: 1.6 * MB, wait: 0.05, chunk: |_| MB };
        let limits = simulate_from(&line, 64, 300, 12);
        assert!(limits[..12].iter().all(|l| *l == Adaptive::FIRST), "nothing is decided while nothing arrives");
        assert_eq!(limits[23], 64, "all of them twelve seconds after the first chunk: {:?}", &limits[10..26]);
        assert!(limits[24..].iter().all(|l| *l == 64));
        // A line that really is slow is still found out.
        let slow = Line { all: 1.25 * MB, each: 3.5 * MB, wait: 0.05, chunk: |_| MB };
        let limits = simulate_from(&slow, 64, 600, 12);
        assert!(limits.iter().all(|l| *l <= Adaptive::FIRST));
        assert!(share_at(&limits[90..], 4) >= 0.9);
    }

    #[test]
    fn settled_too_low_it_is_soon_back_up() {
        // Held at sixteen (a hiccup while doubling, say), the next try at
        // more pays, and it goes on in doubles.
        let line = Line { all: 200.0 * MB, each: 1.6 * MB, wait: 0.05, chunk: |_| MB };
        let mut a = Adaptive { warm: true, ..Default::default() };
        let at = |limit: usize| line.rate(limit, 1);
        a.settle(10.0, 16, at(16));
        let mut limit = 16;
        let mut seen = vec![];
        for t in (14..80).step_by(4) {
            limit = a.step(t as f64, limit, at(limit), 64);
            seen.push(limit);
        }
        let first = seen.iter().position(|l| *l > 16).unwrap();
        assert_eq!(&seen[first..first + 3], [21, 42, 64], "{:?}", seen);
    }

    #[test]
    fn a_dead_line_teaches_nothing() {
        let line = Line { all: 200.0 * MB, each: 3.5 * MB, wait: 0.05, chunk: |_| MB };
        let mut a = Adaptive { warm: true, ..Default::default() };
        a.settle(10.0, 32, line.rate(32, 1));
        // Two minutes of nothing, then the line is back.
        let mut limit = 32;
        for t in (14..134).step_by(4) {
            limit = a.step(t as f64, limit, Rate::default(), 64);
            assert_eq!(limit, 32, "at {} s", t);
        }
        for t in (134..174).step_by(4) {
            limit = a.step(t as f64, limit, line.rate(limit, 1), 64);
            assert!(limit >= 32, "not fewer for having been cut off: {} at {} s", limit, t);
        }
        assert_eq!(limit, 64);
    }

    #[test]
    fn small_files_are_not_a_thin_line() {
        // Twenty-kilobyte files over a fast line: little per connection in
        // bytes, but each is done in a moment. Not a reason for fewer.
        let line = Line { all: 200.0 * MB, each: 3.5 * MB, wait: 0.08, chunk: |_| 20.0 * KB };
        assert!(line.rate(16, 1).bytes / 16.0 < Adaptive::THIN);
        let limits = simulate(&line, 64, 300);
        assert_eq!(limits[7], 64, "{:?}", &limits[..10]);
        assert!(limits[8..].iter().all(|l| *l == 64));
    }

    #[test]
    fn a_dead_line_is_not_held_against_the_chunks() {
        let secs = Duration::from_secs;
        // Chunks still arriving: a failure is this chunk's.
        assert!(counts_against_chunk("connection stalled", secs(2)));
        assert!(counts_against_chunk("error sending request", secs(9)));
        // Nothing arriving: it is the line's.
        assert!(!counts_against_chunk("connection stalled", secs(11)));
        assert!(!counts_against_chunk("timed out waiting for response", secs(3600)));
        assert!(!counts_against_chunk("simulated outage", secs(60)));
        // What the server says, and wrong data, count whatever else goes on.
        assert!(counts_against_chunk("HTTP 404 Not Found", secs(3600)));
        assert!(counts_against_chunk("HTTP 503 Service Unavailable", secs(60)));
        assert!(counts_against_chunk("corrupted chunk (hash mismatch)", secs(60)));
        assert!(counts_against_chunk("size mismatch: got 3 of 9 bytes", secs(60)));
    }

    #[test]
    fn an_address_that_keeps_failing_is_rested() {
        let edge = Edge::new(reqwest::Client::new());
        let now = Instant::now();
        edge.failed();
        edge.failed();
        assert!(!edge.resting(now));
        edge.failed();
        assert!(edge.resting(now));
        assert!(!edge.resting(now + Duration::from_secs(31)));
        // One more failure after the rest is enough.
        *edge.rest_until.lock() = None;
        edge.failed();
        assert!(edge.resting(Instant::now()));
        edge.worked();
        assert_eq!(edge.fails.load(Ordering::Relaxed), 0);
    }
    /// An engine with `plan` to write and no network: all that the threads
    /// which check and write a chunk need of it.
    fn writer(plan: Plan, cfg: EngineConfig) -> Arc<Inner> {
        let tuning = Arc::new(Tuning::new(1, false, 0));
        let (n_chunks, n_files) = (plan.chunks.len(), plan.files.len());
        Arc::new(Inner {
            queue: Mutex::new(VecDeque::new()),
            attempts: (0..n_chunks).map(|_| AtomicU8::new(0)).collect(),
            remaining: AtomicUsize::new(n_chunks),
            handles: (0..n_files).map(|_| Mutex::new(None)).collect(),
            journal: None,
            staged: Mutex::new(HashSet::new()),
            fatal: Mutex::new(None),
            mem: Arc::new(Semaphore::new(1024)),
            mem_units: 1024,
            limiter: Limiter { tuning: tuning.clone(), state: Mutex::new((0.0, Instant::now())) },
            edges: RwLock::new(Vec::new()),
            last_success: Mutex::new(Instant::now()),
            errors: AtomicU32::new(0),
            refusals: AtomicU32::new(0),
            last_error: Mutex::new(None),
            touched: (0..n_files).map(|_| AtomicU64::new(0)).collect(),
            started: Instant::now(),
            outage: None,
            plan,
            cfg,
            tuning,
            progress: Arc::new(Progress::default()),
            ctl: Arc::new(Control::default()),
        })
    }

    /// A plan of one file that is one chunk, `data`.
    fn one_chunk(path: PathBuf, data: &[u8]) -> Plan {
        use crate::sophon::plan::{PlanChunk, PlanFile, Target};
        let len = data.len() as u32;
        Plan {
            sources: vec![crate::sophon::ChunkSource { prefix: String::new(), suffix: String::new(), compressed: false }],
            files: vec![PlanFile { path, size: len as u64, pending: AtomicU32::new(1) }],
            chunks: vec![PlanChunk {
                name: "chunk".into(),
                source: 0,
                csize: len,
                dsize: len,
                md5: Md5::digest(data).into(),
                targets: vec![Target { file: 0, offset: 0, key: 1 }],
            }],
            dirs: Vec::new(),
            obsolete: Vec::new(),
            known: Vec::new(),
            total_bytes: len as u64,
            total_net: len as u64,
            alloc_bytes: 0,
            install_bytes: len as u64,
        }
    }

    /// Has the one chunk of `inner`'s plan, arrived as `data`, checked and
    /// written, as a thread of the download does. Returns how long it took.
    fn write_chunk(inner: &Arc<Inner>, data: &[u8]) -> Duration {
        let (tx, rx) = crossbeam_channel::unbounded();
        let permit = inner.mem.clone().try_acquire_owned().unwrap();
        tx.send(Job { idx: 0, data: Bytes::copy_from_slice(data), from_stage: false, _permit: permit }).unwrap();
        drop(tx);
        let began = Instant::now();
        process_loop(inner.clone(), rx);
        began.elapsed()
    }

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("hoyomi-engine-test-{}-{}", name, std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    const NO_STAGING: EngineConfig = EngineConfig { mem_budget: 0, staging_dir: None, stage_only: false, journal: None };

    /// What another program does to a file it is looking at, for a moment:
    /// has it open so that nobody else can open it, or has it locked so
    /// that nobody else can write to it.
    #[cfg(windows)]
    #[test]
    fn a_file_another_program_holds_for_a_moment_does_not_end_the_download() {
        use std::os::windows::fs::OpenOptionsExt;
        let dir = scratch("held");
        let path = dir.join("data.bin");
        let data = b"what the chunk holds".to_vec();
        let hold = |locked: bool| {
            let held = OpenOptions::new().read(true).write(true).create(true).truncate(false).share_mode(if locked { 7 } else { 0 }).open(&path).unwrap();
            if locked {
                held.lock().unwrap();
            }
            std::thread::spawn(move || {
                std::thread::sleep(Duration::from_millis(250));
                drop(held);
            })
        };

        // Not to be opened while the files are made ready...
        let plan = one_chunk(path.clone(), &data);
        let holding = hold(false);
        prepare(&plan).expect("made ready once the file was let go");
        holding.join().unwrap();
        assert_eq!(std::fs::metadata(&path).unwrap().len(), data.len() as u64);

        // ... nor when the chunk is to be written...
        let inner = writer(plan, NO_STAGING);
        let holding = hold(false);
        let took = write_chunk(&inner, &data);
        holding.join().unwrap();
        assert_eq!(*inner.fatal.lock(), None);
        assert!(inner.finished() && took >= Duration::from_millis(100), "written after a wait: {:?}", took);
        assert_eq!(std::fs::read(&path).unwrap(), data);

        // ... and open, but locked against writing.
        std::fs::write(&path, vec![0u8; data.len()]).unwrap();
        let inner = writer(one_chunk(path.clone(), &data), NO_STAGING);
        let holding = hold(true);
        let took = write_chunk(&inner, &data);
        holding.join().unwrap();
        assert_eq!(*inner.fatal.lock(), None);
        assert!(inner.finished() && took >= Duration::from_millis(100), "written after a wait: {:?}", took);
        assert_eq!(std::fs::read(&path).unwrap(), data);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(windows)]
    #[test]
    fn a_chunk_downloaded_ahead_is_put_in_place_once_its_name_is_free() {
        use std::os::windows::fs::OpenOptionsExt;
        let dir = scratch("staged");
        let data = b"a chunk as the server sends it".to_vec();
        let cfg = EngineConfig { mem_budget: 0, staging_dir: Some(dir.clone()), stage_only: true, journal: None };
        let inner = writer(one_chunk(dir.join("unused.bin"), &data), cfg);
        // Left there by a run before, and something has it open.
        std::fs::write(dir.join("chunk"), b"old").unwrap();
        let held = OpenOptions::new().read(true).share_mode(3).open(dir.join("chunk")).unwrap();
        let holding = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(250));
            drop(held);
        });
        let took = write_chunk(&inner, &data);
        holding.join().unwrap();
        assert_eq!(*inner.fatal.lock(), None);
        assert!(inner.finished() && took >= Duration::from_millis(100), "put in place after a wait: {:?}", took);
        assert_eq!(std::fs::read(dir.join("chunk")).unwrap(), data);
        assert!(!dir.join("chunk.part").exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_folder_that_is_gone_ends_the_download_at_once() {
        let dir = scratch("gone");
        let data = b"what the chunk holds".to_vec();
        // The folder the file belongs in was made when the download began,
        // and has been taken away since: waiting does not bring it back.
        let inner = writer(one_chunk(dir.join("removed").join("data.bin"), &data), NO_STAGING);
        let took = write_chunk(&inner, &data);
        let (why, cause) = inner.fatal.lock().clone().expect("the download has failed");
        assert!(why.starts_with("cannot write ") && why.contains("data.bin"), "{}", why);
        assert_eq!(cause, None, "a folder that is gone is none of the causes there is advice for");
        assert!(inner.ctl.cancel.is_cancelled() && !inner.finished());
        assert!(took < Duration::from_secs(1), "and was not waited for: {:?}", took);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A plan of one file made of `parts` chunks, each of them `data`.
    fn chunks_of_one_file(path: PathBuf, data: &[u8], parts: u32) -> Plan {
        let mut plan = one_chunk(path, data);
        let len = data.len() as u32;
        let first = plan.chunks.remove(0);
        for i in 0..parts {
            plan.chunks.push(crate::sophon::plan::PlanChunk {
                name: format!("chunk{}", i).into(),
                source: 0,
                csize: len,
                dsize: len,
                md5: first.md5,
                targets: vec![crate::sophon::plan::Target { file: 0, offset: (i * len) as u64, key: i as u64 + 1 }],
            });
        }
        plan.files[0].size = (parts * len) as u64;
        plan.files[0].pending = AtomicU32::new(parts);
        plan
    }

    /// The threads of a download, one for each chunk of `inner`'s plan, all
    /// of which have arrived as `data`.
    fn write_chunks(inner: &Arc<Inner>, data: &[u8]) -> Vec<std::thread::JoinHandle<()>> {
        let (tx, rx) = crossbeam_channel::unbounded();
        for idx in 0..inner.plan.chunks.len() as u32 {
            let permit = inner.mem.clone().try_acquire_owned().unwrap();
            tx.send(Job { idx, data: Bytes::copy_from_slice(data), from_stage: false, _permit: permit }).unwrap();
        }
        (0..inner.plan.chunks.len())
            .map(|_| {
                let (inner, rx) = (inner.clone(), rx.clone());
                std::thread::spawn(move || process_loop(inner, rx))
            })
            .collect()
    }

    #[cfg(windows)]
    #[test]
    fn a_file_that_stays_held_is_waited_for_once_not_by_every_thread_in_turn() {
        use std::os::windows::fs::OpenOptionsExt;
        let dir = scratch("stays-held");
        let path = dir.join("data.bin");
        let data = b"what each chunk holds".to_vec();
        // Held from before the first chunk is there until after the last
        // thread has given up: six threads, each with a chunk of the file.
        let held = OpenOptions::new().write(true).create(true).truncate(false).share_mode(0).open(&path).unwrap();
        let inner = writer(chunks_of_one_file(path.clone(), &data, 6), NO_STAGING);
        let began = Instant::now();
        for thread in write_chunks(&inner, &data) {
            thread.join().unwrap();
        }
        let took = began.elapsed();
        drop(held);
        let (why, _) = inner.fatal.lock().clone().expect("the download has failed");
        assert!(why.starts_with("cannot write ") && why.contains("data.bin") && !why.contains("interrupted"), "{}", why);
        assert!(inner.ctl.cancel.is_cancelled() && !inner.finished());
        // One wait of not quite two seconds; two in turn would be nearly
        // four, six would be eleven.
        assert!(took >= Duration::from_secs(1) && took < Duration::from_secs(3), "{:?}", took);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_download_that_is_stopped_while_a_chunk_waits_to_be_written_has_not_failed() {
        let dir = scratch("stopped");
        let data = b"what the chunk holds".to_vec();
        // A file that cannot be opened, to show that it is not tried.
        let inner = writer(one_chunk(dir.join("removed").join("data.bin"), &data), NO_STAGING);
        // Another thread is opening the file: the chunk waits for it...
        let opening = inner.handles[0].lock();
        let threads = write_chunks(&inner, &data);
        std::thread::sleep(Duration::from_millis(150));
        // ... and the user stops the download meanwhile.
        inner.ctl.cancel.cancel();
        drop(opening);
        for thread in threads {
            thread.join().unwrap();
        }
        assert_eq!(*inner.fatal.lock(), None, "stopped, not failed");
        assert!(!inner.finished());
        assert_eq!(inner.progress.done_bytes.load(Ordering::Relaxed), 0);
        // Nor is a file opened for a chunk that comes to it afterwards.
        assert_eq!(inner.file(0).unwrap_err().kind(), std::io::ErrorKind::Interrupted);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
