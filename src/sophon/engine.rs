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

/// Upper bound on fetch workers; the live limit is `Tuning::max_conns`.
pub const HARD_MAX_CONNS: usize = 128;
const BUDGET_UNIT: usize = 4096;
/// Files seen onto the disk at a time when a download ends (see `sync_files`).
const SYNC_THREADS: usize = 4;
/// How long a connection that waits for its turn, or for a chunk, goes
/// without looking whether it has come. It is woken when it has (see
/// `my_turn` and `next_chunk`); this is for a wake that should ever be
/// missing, which must not leave the download waiting for good.
const LOOK_AGAIN: Duration = Duration::from_secs(5);
const SOFT_ATTEMPTS: u8 = 20;
const HARD_ATTEMPTS: u8 = 100;

/// Settings that can be changed while a download is running.
pub struct Tuning {
    pub max_conns: AtomicUsize,
    pub adaptive: AtomicBool,
    /// Bytes per second, 0 = unlimited.
    pub speed_limit: AtomicU64,
    /// What the limit leaves to be taken at this moment, and when that was
    /// reckoned (see `draw`). One for all the downloads there are: the
    /// limit is the launcher's, not each download's.
    bucket: Mutex<(f64, Instant)>,
    /// The bytes taken under a speed limit so far, by all the downloads
    /// there are: what tells whether the limit is being reached (see
    /// `conns_to_try`).
    taken: AtomicU64,
}

impl Tuning {
    pub fn new(max_conns: usize, adaptive: bool, speed_limit: u64) -> Self {
        Self {
            max_conns: AtomicUsize::new(max_conns),
            adaptive: AtomicBool::new(adaptive),
            speed_limit: AtomicU64::new(speed_limit),
            bucket: Mutex::new((0.0, Instant::now())),
            taken: AtomicU64::new(0),
        }
    }

    /// Take `n` bytes of what the speed limit allows, waiting where more
    /// has been taken than it does. Without a limit nothing is done.
    /// Returns whether there was a limit when the bytes were taken: it may
    /// be gone by the time this returns.
    pub(crate) async fn take(&self, n: usize) -> bool {
        let rate = self.speed_limit.load(Ordering::Relaxed);
        if rate == 0 {
            return false;
        }
        self.taken.fetch_add(n as u64, Ordering::Relaxed);
        let wait = draw(&mut self.bucket.lock(), Instant::now(), rate as f64, n);
        if wait > 0.0 {
            tokio::time::sleep(Duration::from_secs_f64(wait)).await;
        }
        true
    }

    /// The connections a download that learns their number begins with,
    /// and begins with anew when the speed limit is set, changed or taken
    /// away: as many as `Adaptive` begins with, and under a speed limit as
    /// many as suit it (`conns_under_limit`).
    fn first_conns(&self) -> usize {
        let max = self.max_conns.load(Ordering::Relaxed).clamp(1, HARD_MAX_CONNS);
        Adaptive::start(match self.speed_limit.load(Ordering::Relaxed) {
            0 => max,
            rate => conns_under_limit(rate, max),
        })
    }
}

/// Take `n` bytes at `now` out of a bucket that fills at `rate` bytes a
/// second and holds a quarter of a second's worth. Returns the seconds to
/// wait before more is taken: what the bucket is overdrawn by, two at most.
///
/// No more is owed than those two seconds bring in. Where more is taken
/// than that, the wait did not keep to the limit anyway: a limit set under
/// many requests in flight, which each take a piece every two seconds
/// whatever is owed. What they took beyond it is not paid back afterwards:
/// carried on, the debt of that minute kept every connection, of every
/// download on the bucket, at two seconds a piece for as long as it took
/// to pay back. That is a fraction of the limit over the few connections
/// that suit it, until many more are tried to make it up, each crawling.
fn draw(bucket: &mut (f64, Instant), now: Instant, rate: f64, n: usize) -> f64 {
    bucket.0 = (bucket.0 + now.duration_since(bucket.1).as_secs_f64() * rate).min(rate * 0.25);
    bucket.1 = now;
    bucket.0 = (bucket.0 - n as f64).max(-2.0 * rate);
    if bucket.0 < 0.0 {
        (-bucket.0 / rate).min(2.0)
    } else {
        0.0
    }
}

/// How many connections suit a speed limit of `rate` bytes a second, of the
/// `max` the settings allow: one for every half megabyte a second, and two
/// at the least. More would share the limit in slices so thin that a chunk
/// of a megabyte takes half a minute, and a download that is stopped throws
/// away what each of them had got of its chunk.
///
/// It is what a download begins with, and stays at while the limit is
/// reached. Where it is not, more are tried as without a limit (see
/// `conns_to_try`).
fn conns_under_limit(rate: u64, max: usize) -> usize {
    const EACH: u64 = 512 * 1024;
    let max = max.max(1);
    ((rate / EACH) as usize).clamp(2.min(max), max)
}

/// The most connections the controller may go on with, of the `all` the
/// settings allow, where `limit` are in use: under a speed limit of
/// `speed_limit` bytes a second (0: none) of which `taken` a second were
/// taken over the period just ended, by all the downloads there are.
///
/// A limit that is being reached leaves nothing for more connections to
/// bring: none are tried, and it stays at the few it has, or goes to fewer.
/// (Left to try, it would take the uneven count of a few large chunks from
/// one period to the next for a gain, and keep connections that only slice
/// the limit thinner.) A limit that is not being reached holds nothing
/// back: thousands of small files, each done in the time a request takes,
/// bring a fraction of it over two connections, and as much as the limit
/// allows over thirty. There the number is learnt as without a limit.
fn conns_to_try(all: usize, limit: usize, speed_limit: u64, taken: f64) -> usize {
    /// Of the limit: what counts as reaching it.
    const REACHED: f64 = 0.9;
    let all = all.max(1);
    if speed_limit != 0 && taken >= REACHED * speed_limit as f64 {
        limit.clamp(1, all)
    } else {
        all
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
    /// What this run has to write, and how much of it is written.
    pub total_bytes: AtomicU64,
    pub done_bytes: AtomicU64,
    /// Bytes of the installation that were in place before this run began,
    /// where what is shown is to be the whole of it (see `shown`). The
    /// engine leaves it alone.
    pub base_bytes: AtomicU64,
    /// Every byte received from the network, retries included.
    pub net_bytes: AtomicU64,
    /// Bytes of chunks taken from a pre-download in place of the network.
    pub staged_bytes: AtomicU64,
    pub total_chunks: AtomicU64,
    pub done_chunks: AtomicU64,
    pub active: AtomicUsize,
    pub limit: AtomicUsize,
    pub retries: AtomicU64,
    /// Smoothed network speed, bytes per second.
    pub speed: AtomicU64,
    /// Smoothed write speed (decompressed), bytes per second.
    pub disk_speed: AtomicU64,
    /// Bytes written a second over the last twenty seconds (see `Pace`):
    /// what the time left is worked out from. 0 while it is not known.
    pub pace: AtomicU64,
    /// What is being written comes from a pre-download more than from the
    /// network: nothing is wrong with a network speed of nothing.
    pub applying: AtomicBool,
    /// The files the download writes into are made before it begins: how
    /// many there are, and how many are made. Both 0 where none are.
    pub files_total: AtomicU64,
    pub files_made: AtomicU64,
    /// The download is over, and what it wrote last is on its way to the
    /// disk (see `Inner::settle`).
    pub settling: AtomicBool,
    /// Number of CDN addresses in use.
    pub edges: AtomicUsize,
    /// One sample per second, most recent last.
    pub history: Mutex<VecDeque<f32>>,
    /// Why nothing is arriving, while nothing is: the last error, for as
    /// long as the download keeps trying without getting anywhere.
    pub trouble: Mutex<Option<String>>,
}

impl Progress {
    /// What to show as done and as the whole: this run's bytes on top of
    /// what was in place before it.
    pub fn shown(&self) -> (u64, u64) {
        let base = self.base_bytes.load(Ordering::Relaxed);
        let done = self.done_bytes.load(Ordering::Relaxed);
        let total = self.total_bytes.load(Ordering::Relaxed);
        (base.saturating_add(done), base.saturating_add(total))
    }

    pub fn fraction(&self) -> f32 {
        let (done, total) = self.shown();
        if total == 0 {
            return 0.0;
        }
        (done as f64 / total as f64) as f32
    }

    /// Whether the files are still being made, before anything is downloaded.
    pub fn making_files(&self) -> bool {
        self.files_made.load(Ordering::Relaxed) < self.files_total.load(Ordering::Relaxed)
    }

    /// Estimated seconds remaining: what this run has left to write, at
    /// the pace it has been writing. That holds whether the bytes come
    /// from the network or from a pre-download, and whatever they are
    /// compressed to.
    pub fn eta_secs(&self) -> Option<u64> {
        let pace = self.pace.load(Ordering::Relaxed);
        if pace == 0 {
            return None;
        }
        let total = self.total_bytes.load(Ordering::Relaxed);
        let left = total.saturating_sub(self.done_bytes.load(Ordering::Relaxed));
        Some(left / pace)
    }
}

/// The rate of a counter over the last twenty seconds, from a look at it
/// about once a second. The speed on show is over two seconds, to be seen
/// moving; the time left worked out from that would jump with every run of
/// small or large chunks.
pub struct Pace {
    samples: VecDeque<(Instant, u64)>,
}

impl Default for Pace {
    fn default() -> Self {
        // Room for all it ever holds: nothing is set aside while it runs.
        Self { samples: VecDeque::with_capacity(32) }
    }
}

impl Pace {
    const SPAN: Duration = Duration::from_secs(20);

    /// The counter stands at `count` at `now`. Returns its rate a second,
    /// 0 while there is too little to tell it by.
    pub fn sample(&mut self, now: Instant, count: u64) -> u64 {
        // The oldest one kept is the last that is a whole span old.
        while self.samples.len() >= 2 && now.duration_since(self.samples[1].0) >= Self::SPAN {
            self.samples.pop_front();
        }
        self.samples.push_back((now, count));
        let (since, from) = self.samples[0];
        let secs = now.duration_since(since).as_secs_f64();
        if secs < 0.5 {
            return 0;
        }
        (count.saturating_sub(from) as f64 / secs) as u64
    }

    /// Nothing is being counted for now (a pause): what came before says
    /// nothing about what comes after.
    pub fn clear(&mut self) {
        self.samples.clear();
    }
}

/// The user has paused the download: one of the two that can make it rest.
const BY_USER: u8 = 1;
/// The launcher holds it back for as long as a game is played: the other.
const HELD: u8 = 2;
/// The user has said that it is to go on although it is held back: it
/// does, until the launcher has let go of it and holds it back anew.
const LET_GO: u8 = 4;

pub struct Control {
    /// Who wants the download to rest, `BY_USER` and `HELD`, and whether
    /// the user has overruled the latter (`LET_GO`). A pause of the user's
    /// is neither made nor lifted by the launcher holding the download
    /// back; the user's Resume sets it going whatever holds it.
    resting: AtomicU8,
    /// The time spent at work, which `resting` changes under the lock of.
    clock: Mutex<WorkClock>,
    pub cancel: CancellationToken,
    /// Wakes the connections that wait for their turn: the paused ones,
    /// and those beyond the number in use (see `my_turn`).
    wake: Notify,
}

/// Measures how long a download has been at work: stands still while it
/// rests.
struct WorkClock {
    began: Instant,
    /// All the rests that are over, together.
    rested: Duration,
    /// Where it rests now: since when.
    resting_since: Option<Instant>,
}

impl WorkClock {
    fn at(&self, now: Instant) -> Duration {
        self.resting_since.unwrap_or(now).saturating_duration_since(self.began).saturating_sub(self.rested)
    }

    fn rests(&mut self, rests: bool, now: Instant) {
        match self.resting_since {
            None if rests => self.resting_since = Some(now),
            Some(since) if !rests => {
                self.rested += now.saturating_duration_since(since);
                self.resting_since = None;
            }
            _ => {}
        }
    }
}

/// The time, by the clock that everything here which waits goes by: a test
/// can have that one stand still, or go on by an hour.
fn now() -> Instant {
    tokio::time::Instant::now().into_std()
}

impl Default for Control {
    fn default() -> Self {
        Self {
            resting: AtomicU8::new(0),
            clock: Mutex::new(WorkClock { began: now(), rested: Duration::ZERO, resting_since: None }),
            cancel: CancellationToken::new(),
            wake: Notify::new(),
        }
    }
}

impl Control {
    /// Whether the download rests: paused by the user, held back by the
    /// launcher, or both.
    pub fn is_paused(&self) -> bool {
        rests(self.resting.load(Ordering::Relaxed))
    }

    /// How long the download has been at work, its rests not counted: what
    /// "nothing has arrived for a minute" is measured by. Nothing arrives
    /// during a pause either, and that says nothing about the line.
    fn at_work(&self) -> Duration {
        self.clock.lock().at(now())
    }

    /// Whether the user has paused it, whatever else holds it back.
    pub fn paused_by_user(&self) -> bool {
        self.resting.load(Ordering::Relaxed) & BY_USER != 0
    }

    /// Whether the launcher holds it back (see `set_held`), and the user
    /// has not said since that it is to go on all the same.
    pub fn is_held(&self) -> bool {
        self.resting.load(Ordering::Relaxed) & (HELD | LET_GO) == HELD
    }

    /// Pause the download at the user's wish, or set it going again at the
    /// user's wish: also one the launcher holds back, which then goes on
    /// until the launcher has let go of it and holds it back another time.
    /// The connections are told, and do not have to keep looking.
    pub fn set_paused(&self, paused: bool) {
        self.change(|resting| match paused {
            true => resting | BY_USER,
            false if resting & HELD != 0 => (resting & !BY_USER) | LET_GO,
            false => resting & !BY_USER,
        });
    }

    /// Hold the download back, or let go of it: what the launcher does
    /// while a game is played, where the settings ask for it. A pause of
    /// the user's is neither made nor lifted by it, and a download the
    /// user has set going while it was held stays going while it is held.
    pub fn set_held(&self, held: bool) {
        self.change(|resting| match held {
            true => resting | HELD,
            false => resting & !(HELD | LET_GO),
        });
    }

    fn change(&self, to: impl Fn(u8) -> u8) {
        let mut clock = self.clock.lock();
        let before = self.resting.load(Ordering::Relaxed);
        let after = to(before);
        // Nobody is woken for what was so already: the launcher says how
        // the downloads are to go far more often than that changes.
        if before == after {
            return;
        }
        clock.rests(rests(after), now());
        self.resting.store(after, Ordering::Relaxed);
        drop(clock);
        self.wake.notify_waiters();
    }
}

/// Whether a download rests with `resting` as `Control::resting` has it.
fn rests(resting: u8) -> bool {
    resting & BY_USER != 0 || resting & (HELD | LET_GO) == HELD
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
    /// Its share of the memory budget, given back when it goes.
    permit: OwnedSemaphorePermit,
}

/// A chunk in the hands of a thread that checks and writes it: its share of
/// the memory budget stops counting as waiting for the disk when this goes,
/// however the thread was done with it.
struct InHand<'a>(&'a AtomicUsize, usize);

impl Drop for InHand<'_> {
    fn drop(&mut self) {
        self.0.fetch_sub(self.1, Ordering::Relaxed);
    }
}

/// Hand a chunk that has arrived to the threads that check and write it.
/// From here until one of them is done with it, its share of the memory
/// budget waits for the disk and not for the network (see `disk_bound`).
fn hand_over(inner: &Inner, tx: &crossbeam_channel::Sender<Job>, job: Job) {
    inner.backlog.fetch_add(job.permit.num_permits(), Ordering::Relaxed);
    if let Err(unsent) = tx.send(job) {
        // No thread is left to take it: the download is ending.
        inner.backlog.fetch_sub(unsent.0.permit.num_permits(), Ordering::Relaxed);
    }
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
    attempts: Vec<AtomicU8>,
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
    /// `failure::disk_in_doubt`).
    lost: AtomicBool,
    /// Per chunk source: the CDN addresses it is fetched from. Looked up
    /// anew when nothing gets through (see `controller`).
    edges: RwLock<Vec<Arc<Vec<Edge>>>>,
    /// When the last chunk was written, by `Control::at_work`: see `quiet`.
    last_success: Mutex<Duration>,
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
    fn requeue(&self, idx: u32, why: &str) -> bool {
        self.progress.retries.fetch_add(1, Ordering::Relaxed);
        self.errors.fetch_add(1, Ordering::Relaxed);
        if why.starts_with("HTTP 4") {
            self.refusals.fetch_add(1, Ordering::Relaxed);
        }
        *self.last_error.lock() = Some(why.to_string());
        let quiet = self.quiet();
        if !counts_against_chunk(why, quiet) {
            // The line is down. The download waits for it however long that
            // takes, saying so on screen (see `controller`), whether a
            // hundred thousand chunks are left or three.
            self.put_back(idx, false);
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
        self.put_back(idx, false);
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
        self.settle_by(|paths| {
            if let Some(why) = sync_files(paths) {
                // A drive that went as the download ended takes with it
                // what Windows had not yet written, and no write is left to
                // fail over it: this is where it shows. Not on the disk is
                // not downloaded, whatever the journal says.
                self.lost.store(true, Ordering::Relaxed);
                self.fail(why);
            }
        });
    }

    /// `settle`, with `see_to` to put the files it is given on the disk.
    fn settle_by(&self, see_to: impl FnOnce(&[&std::path::Path])) {
        // The journal goes to Windows before anything else: the launcher
        // may be on its way out with seconds to spare, and what is only in
        // this process then would be downloaded again. On the disk it is
        // made sure of last, as ever: after the files it speaks of.
        self.note_journal();
        // At the end of a download more is made sure of: from then on the
        // game counts as installed, and nothing looks at its files again.
        let (recent_ms, most) = if self.finished() { (300_000, usize::MAX) } else { (60_000, 4000) };
        let now = self.started.elapsed().as_millis() as u64;
        let recent = self.plan.files.iter().zip(&self.touched).filter(|(_, touched)| {
            let at = touched.load(Ordering::Relaxed);
            at != 0 && now.saturating_sub(at) <= recent_ms
        });
        let paths: Vec<&std::path::Path> = recent.map(|(file, _)| file.path.as_path()).take(most).collect();
        see_to(&paths);
        if let Some(j) = &self.journal {
            let mut j = j.lock();
            let _ = j.flush();
            let _ = j.get_ref().sync_data();
        }
    }

    /// Hand what the journal has gathered to Windows. From then on it
    /// outlives this process; a power cut it does not (see `settle`).
    fn note_journal(&self) {
        if let Some(j) = &self.journal {
            let _ = j.lock().flush();
        }
    }
}

/// Have what was written to each of `paths` put on the disk. A few at a
/// time: the disk then takes several in one go, where one after another
/// each waits for a round of its own.
///
/// Returns what went wrong with the first of them that the disk would not
/// take, where that puts the disk itself in doubt (see `sync_file`). A
/// file another program holds at this moment is left to Windows, as all
/// of them were before the last minute.
pub fn sync_files(paths: &[&std::path::Path]) -> Option<String> {
    let next = AtomicUsize::new(0);
    let lost: Mutex<Option<String>> = Mutex::new(None);
    let sync = || {
        while let Some(path) = paths.get(next.fetch_add(1, Ordering::Relaxed)) {
            if let Some(e) = sync_file(path) {
                lost.lock().get_or_insert_with(|| format!("cannot put {} on the disk: {}", path.display(), e));
            }
        }
    };
    std::thread::scope(|scope| {
        for _ in 1..SYNC_THREADS.min(paths.len()) {
            scope.spawn(sync);
        }
        sync();
    });
    lost.into_inner()
}

/// Have what was written to the file at `path` put on the disk. Returns
/// what went wrong where that puts the disk itself in doubt (see
/// `failure::disk_in_doubt`): the drive is gone, or reports errors.
///
/// Not so a file that is no longer there while its folder is: something
/// has taken it away since it was written (a virus scanner that minds one
/// file), on a drive that is as it was. A drive that went leaves no folder
/// to be found either. Nor a file system that has no such thing as putting
/// a file on the disk when asked, as some virtual and encrypted drives
/// have not: nothing is known to be lost there. Both end as they did
/// before this was looked at at all: the download is done, and a file
/// that is missing is fetched by the next task that looks.
fn sync_file(path: &std::path::Path) -> Option<std::io::Error> {
    let file = match OpenOptions::new().write(true).open(path) {
        Ok(file) => file,
        Err(e) => {
            let taken_away = e.kind() == std::io::ErrorKind::NotFound && path.parent().is_some_and(|folder| folder.is_dir());
            return Some(e).filter(|e| !taken_away && failure::disk_in_doubt(e));
        }
    };
    file.sync_data().err().filter(|e| !no_such_thing(e) && failure::disk_in_doubt(e))
}

/// Whether `e` says that what was asked for is not something the file
/// system does at all, rather than something that went wrong.
fn no_such_thing(e: &std::io::Error) -> bool {
    // ERROR_INVALID_FUNCTION, ERROR_NOT_SUPPORTED, ERROR_CALL_NOT_IMPLEMENTED.
    e.kind() == std::io::ErrorKind::Unsupported || (cfg!(windows) && matches!(e.raw_os_error(), Some(1 | 50 | 120)))
}

/// Create folders and size every file the plan is going to write into,
/// counting them in `made` as they are done. `Ok(false)`: stopped by
/// `cancel`, with some of them made.
fn prepare(plan: &Plan, cancel: &CancellationToken, made: &AtomicU64) -> Result<bool> {
    for d in &plan.dirs {
        std::fs::create_dir_all(d).ok();
    }
    for f in &plan.files {
        // A game is tens of thousands of files, and a virus scanner may
        // look at each as it is made: this can take a good while.
        if cancel.is_cancelled() {
            return Ok(false);
        }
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
        made.fetch_add(1, Ordering::Relaxed);
    }
    Ok(true)
}

fn client_builder() -> reqwest::ClientBuilder {
    crate::trust::with_windows(reqwest::Client::builder())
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
            return Err(failure::lost_write(msg));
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
                inner.attempts[idx as usize].fetch_add(1, Ordering::Relaxed);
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
        let _in_hand = InHand(&inner.backlog, job.permit.num_permits());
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
                inner.put_back(job.idx, true);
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

        *inner.last_success.lock() = inner.ctl.at_work();
        inner.errors.store(0, Ordering::Relaxed);
        inner.refusals.store(0, Ordering::Relaxed);
        inner.progress.done_chunks.fetch_add(1, Ordering::Relaxed);
        if inner.remaining.fetch_sub(1, Ordering::AcqRel) == 1 {
            // The last one. The connections that wait for a turn, or for a
            // chunk, have none coming: they are told, and leave.
            inner.ctl.wake.notify_waiters();
            inner.more.notify_waiters();
        }
    }
}

/// Where the counters stood when a period began that the controller judges
/// the number of connections by. All of them are taken together or not at
/// all: a period that begins anew with one of them left behind counts what
/// came before it, and passes for a gain that nobody made.
#[derive(Clone, Copy)]
struct Period {
    start: Instant,
    /// Received from the network, retries included.
    bytes: u64,
    /// Written.
    chunks: u64,
    /// Taken under the speed limit, by all the downloads there are.
    taken: u64,
}

impl Period {
    fn begin(inner: &Inner, now: Instant) -> Self {
        Self {
            start: now,
            bytes: inner.progress.net_bytes.load(Ordering::Relaxed),
            chunks: inner.progress.done_chunks.load(Ordering::Relaxed),
            taken: inner.tuning.taken.load(Ordering::Relaxed),
        }
    }

    /// What came in a second from here to `end`, and how much of the speed
    /// limit was taken a second.
    fn until(self, end: Period) -> (Rate, f64) {
        let secs = end.start.duration_since(self.start).as_secs_f64();
        let each = |from: u64, to: u64| to.saturating_sub(from) as f64 / secs;
        let rate = Rate { bytes: each(self.bytes, end.bytes), chunks: each(self.chunks, end.chunks) };
        (rate, each(self.taken, end.taken))
    }
}

/// Speed sampling, journal flushing and adaptive connection control.
async fn controller(inner: Arc<Inner>) {
    let p = &inner.progress;
    let mut tick = tokio::time::interval(Duration::from_millis(250));
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let mut window: VecDeque<(Instant, u64, u64)> = VecDeque::new();
    let mut n: u64 = 0;

    let began = now();
    let mut period = Period::begin(&inner, began);
    let mut adaptive = Adaptive::default();
    // The speed limit the number of connections was last chosen under.
    let mut shaped = inner.tuning.speed_limit.load(Ordering::Relaxed);
    let mut resolved = Instant::now();
    let mut pace = Pace::default();
    // From the network and from a pre-download, at the last three seconds.
    let mut sources = [(0u64, 0u64); 3];

    loop {
        tick.tick().await;
        n += 1;
        let now = now();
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
        let here = Period::begin(&inner, now);
        {
            let mut h = p.history.lock();
            h.push_back(p.speed.load(Ordering::Relaxed) as f32);
            while h.len() > 180 {
                h.pop_front();
            }
        }
        inner.note_journal();
        let paused = inner.ctl.is_paused();
        if paused {
            pace.clear();
            p.pace.store(0, Ordering::Relaxed);
        } else {
            p.pace.store(pace.sample(now, disk), Ordering::Relaxed);
        }
        // Which of the two most has come from over the last two seconds.
        let staged = p.staged_bytes.load(Ordering::Relaxed);
        sources = [sources[1], sources[2], (net, staged)];
        p.applying.store(staged - sources[0].1 > net - sources[0].0, Ordering::Relaxed);

        // Nothing getting through? Say why, look the addresses up again (a
        // changed network or VPN leaves the old ones unreachable), and give
        // up only where the server itself says no.
        let quiet = inner.quiet();
        let errors = inner.errors.load(Ordering::Relaxed);
        if errors >= 5 && quiet > Duration::from_secs(15) && !paused {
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

        let all = inner
            .tuning
            .max_conns
            .load(Ordering::Relaxed)
            .clamp(1, HARD_MAX_CONNS);
        let limit = p.limit.load(Ordering::Relaxed);
        let speed_limit = inner.tuning.speed_limit.load(Ordering::Relaxed);
        // More connections than before are told so, each time: they join
        // at once, and what they bring is there to be judged by.
        let use_conns = |next: usize| {
            p.limit.store(next, Ordering::Relaxed);
            if next > limit {
                inner.ctl.wake.notify_waiters();
            }
        };
        if !inner.tuning.adaptive.load(Ordering::Relaxed) {
            use_conns(all);
            period = here;
            continue;
        }
        if speed_limit != shaped {
            // A limit set, changed or taken away. What was learnt under
            // the old one says nothing of this one, and the number that
            // suits it is gone to now: held to, the old number would stay
            // until the next try at more, which may be minutes away.
            shaped = speed_limit;
            adaptive = Adaptive::default();
            use_conns(inner.tuning.first_conns());
            period = here;
            continue;
        }
        if limit > all {
            p.limit.store(all, Ordering::Relaxed);
        }
        // Held up by the disk, or paused: more connections cannot help,
        // do not learn from this period.
        let held_up = disk_bound(inner.mem.available_permits(), inner.mem_units as usize, inner.backlog.load(Ordering::Relaxed));
        if paused || held_up {
            period = here;
            continue;
        }

        if now.duration_since(period.start).as_secs_f64() < adaptive.period() {
            continue;
        }
        let (rate, taken) = period.until(here);
        period = here;
        let limit = p.limit.load(Ordering::Relaxed);
        // Under a speed limit the limit is, to the controller, a line that
        // carries no more: while it is being reached, by this download or
        // by all of them together, more connections are not tried.
        let max = conns_to_try(all, limit, speed_limit, taken);
        let next = adaptive.step(now.duration_since(began).as_secs_f64(), limit, rate, max);
        // Within what the settings allow, not within `max`: fewer that
        // turned out slower are gone back from, limit reached or not.
        use_conns(next.clamp(1, all));
    }
}

/// Whether a download is held up by the disk and not by the network: the
/// memory budget is all but used up (`free` of its `units` are left), and
/// more of what is held waits to be checked and written (`backlog`) than is
/// still arriving. A budget used up by the requests in flight alone, as a
/// small one is by a few dozen of them, says nothing about the disk: the
/// chunks are written as fast as they come, and there is as much to be
/// learnt about the connections as ever.
fn disk_bound(free: usize, units: usize, backlog: usize) -> bool {
    free < units / 8 && backlog * 2 > units.saturating_sub(free)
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
mod tests;
