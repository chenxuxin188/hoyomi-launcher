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
/// How long a connection that waits for its turn goes without looking
/// whether it has come. It is woken when it has (see `my_turn`); this is
/// for a wake that should ever be missing, which must not leave the
/// download waiting for good.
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
    pub cancel: CancellationToken,
    /// Wakes the connections that wait for their turn: the paused ones,
    /// and those beyond the number in use (see `my_turn`).
    wake: Notify,
}

impl Default for Control {
    fn default() -> Self {
        Self {
            resting: AtomicU8::new(0),
            cancel: CancellationToken::new(),
            wake: Notify::new(),
        }
    }
}

impl Control {
    /// Whether the download rests: paused by the user, held back by the
    /// launcher, or both.
    pub fn is_paused(&self) -> bool {
        let resting = self.resting.load(Ordering::Relaxed);
        resting & BY_USER != 0 || resting & (HELD | LET_GO) == HELD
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
        let mut before = self.resting.load(Ordering::Relaxed);
        while let Err(now) = self.resting.compare_exchange_weak(before, to(before), Ordering::Relaxed, Ordering::Relaxed) {
            before = now;
        }
        // Nobody is woken for what was so already: the launcher says how
        // the downloads are to go far more often than that changes.
        if before != to(before) {
            self.wake.notify_waiters();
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
fn sync_files(paths: &[&std::path::Path]) -> Option<String> {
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

async fn fetch_worker(inner: Arc<Inner>, me: usize, tx: crossbeam_channel::Sender<Job>) {
    let mut streak: u32 = 0;
    loop {
        if !my_turn(&inner, me).await {
            break;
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
        if inner.remaining.fetch_sub(1, Ordering::AcqRel) == 1 {
            // The last one. The connections that wait for a turn have
            // none coming: they are told, and leave.
            inner.ctl.wake.notify_waiters();
        }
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
    let mut period_taken = inner.tuning.taken.load(Ordering::Relaxed);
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
        let quiet = inner.last_success.lock().elapsed();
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
        let taken = inner.tuning.taken.load(Ordering::Relaxed);
        if !inner.tuning.adaptive.load(Ordering::Relaxed) {
            use_conns(all);
            period_start = now;
            period_bytes = net;
            period_taken = taken;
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
            period_start = now;
            period_bytes = net;
            period_taken = taken;
            continue;
        }
        if limit > all {
            p.limit.store(all, Ordering::Relaxed);
        }
        // Held up by the disk, or paused: more connections cannot help,
        // do not learn from this period.
        let held_up = disk_bound(inner.mem.available_permits(), inner.mem_units as usize, inner.backlog.load(Ordering::Relaxed));
        if paused || held_up {
            period_start = now;
            period_bytes = net;
            period_taken = taken;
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
        let limit = p.limit.load(Ordering::Relaxed);
        // Under a speed limit the limit is, to the controller, a line that
        // carries no more: while it is being reached, by this download or
        // by all of them together, more connections are not tried.
        let max = conns_to_try(all, limit, speed_limit, taken.saturating_sub(period_taken) as f64 / secs);
        period_start = now;
        period_bytes = net;
        period_chunks = chunks;
        period_taken = taken;
        let next = adaptive.step(began.elapsed().as_secs_f64(), limit, rate, max);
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
        simulate_with(line, Adaptive::start(max), max, secs, dead, |_, _| max)
    }

    /// The same under a speed limit of `speed_limit` bytes a second, for
    /// the one download there is: `line` is what the limit leaves of the
    /// line, which carries no more than it.
    fn simulate_limited(line: &Line, all: usize, speed_limit: u64, secs: usize) -> Vec<usize> {
        assert!(line.all <= speed_limit as f64);
        let first = Adaptive::start(conns_under_limit(speed_limit, all));
        simulate_with(line, first, all, secs, 0, |limit, taken| conns_to_try(all, limit, speed_limit, taken))
    }

    /// The same, beginning with `first` connections of the `all` the
    /// settings allow, and with `most` to say how many may be tried after
    /// each period: given those in use over it, and the bytes a second it
    /// brought.
    fn simulate_with(line: &Line, first: usize, all: usize, secs: usize, dead: usize, most: impl Fn(usize, f64) -> usize) -> Vec<usize> {
        let mut a = Adaptive::default();
        let mut limit = first;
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
                limit = a.step(t as f64, limit, over, most(limit, over.bytes)).clamp(1, all);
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

    #[test]
    fn the_speed_limit_is_one_for_all_the_downloads_there_are() {
        const PIECE: usize = 64 * 1024;
        let began = Instant::now();
        // What `conns` connections take out of one bucket of a megabyte a
        // second in `secs`, each as soon as it is let: a piece is there the
        // moment it is asked for.
        let taken = |conns: usize, secs: f64| {
            let mut bucket = (0.0, began);
            let mut next = vec![0.0f64; conns];
            let mut total = 0.0;
            loop {
                let (who, at) = next.iter().copied().enumerate().min_by(|a, b| a.1.total_cmp(&b.1)).unwrap();
                if at >= secs {
                    break total;
                }
                let wait = draw(&mut bucket, began + Duration::from_secs_f64(at), MB, PIECE);
                total += PIECE as f64;
                next[who] = at + wait.max(0.001);
            }
        };
        // Two downloads of eight connections each, on the one bucket there
        // is now: the limit, what the bucket holds, and a piece each
        // connection is ahead by.
        let shared = taken(16, 10.0);
        assert!(shared >= 9.5 * MB && shared <= 10.0 * MB + 0.25 * MB + 16.0 * PIECE as f64, "{:.2} MB in ten seconds", shared / MB);
        // On a bucket each, as it was, they took twice the limit.
        assert!(2.0 * taken(8, 10.0) >= 19.0 * MB);
        // A bucket left alone does not save up for more than its burst.
        let mut bucket = (0.0, began);
        assert_eq!(draw(&mut bucket, began + Duration::from_secs(3600), MB, 0), 0.0);
        assert_eq!(bucket.0, 0.25 * MB);
        // What is overdrawn is waited for, two seconds at the most.
        assert_eq!(draw(&mut bucket, began + Duration::from_secs(3600), MB, (0.75 * MB) as usize), 0.5);
        assert_eq!(draw(&mut bucket, began + Duration::from_secs(3600), MB, 100 << 20), 2.0);
    }

    #[test]
    fn what_many_requests_took_beyond_a_low_limit_is_not_paid_back_for_minutes() {
        const PIECE: usize = 16 * 1024;
        // The limit while a game is played, at its lowest, set under 64
        // requests in flight: each goes on taking a piece every two
        // seconds, whatever is owed, until its chunk is done.
        let rate = 0.1 * MB;
        let began = Instant::now();
        let mut bucket = (0.0, began);
        // What `conns` connections take from `from` to `until`, each as
        // soon as it is let.
        let mut taken = |conns: usize, from: f64, until: f64| {
            let mut next = vec![from; conns];
            let mut total = 0.0;
            loop {
                let (who, at) = next.iter().copied().enumerate().min_by(|a, b| a.1.total_cmp(&b.1)).unwrap();
                if at >= until {
                    break total;
                }
                let wait = draw(&mut bucket, began + Duration::from_secs_f64(at), rate, PIECE);
                assert!(wait <= 2.0);
                total += PIECE as f64;
                next[who] = at + wait.max(0.001);
            }
        };
        // A minute of that: several times the limit, as before. The wait
        // of two seconds at most is what a stalled connection is told by,
        // and is not made longer for it.
        let many = taken(64, 0.0, 60.0);
        assert!(many > 4.0 * rate * 60.0, "{:.2} MB in a minute", many / MB);
        // Their chunks are done, and the two connections that suit the
        // limit go on: at the limit, but for the two seconds that are owed
        // and no more. (With all that was taken owed, it was a piece every
        // two seconds each, a sixth of the limit, for minutes.)
        let few = taken(2, 60.0, 80.0);
        assert!(few >= 0.8 * rate * 20.0, "{:.0} KB in twenty seconds at {:.0} KB/s", few / 1024.0, rate / 1024.0);
        assert!(few <= rate * 20.0 + 2.0 * PIECE as f64, "{:.0} KB in twenty seconds", few / 1024.0);

        // Where the wait does keep the limit, nothing has changed: what is
        // owed there never comes near two seconds' worth.
        let mut bucket = (0.0, began);
        assert_eq!(draw(&mut bucket, began, MB, (1.5 * MB) as usize), 1.5);
        assert_eq!(bucket.0, -1.5 * MB);
        assert_eq!(draw(&mut bucket, began, MB, MB as usize), 2.0);
        assert_eq!(bucket.0, -2.0 * MB, "no more is owed than the longest wait brings in");
        assert_eq!(draw(&mut bucket, began + Duration::from_secs(1), MB, 0), 1.0);
    }

    #[test]
    fn two_downloads_draw_on_the_same_limit() {
        const PIECE: usize = 32 * 1024;
        let rate = 2.0 * MB;
        let tuning = Arc::new(Tuning::new(64, true, rate as u64));
        let rt = tokio::runtime::Builder::new_current_thread().enable_time().build().unwrap();
        let download = |tuning: Arc<Tuning>, until: Instant| async move {
            let mut got = 0usize;
            while Instant::now() < until {
                tuning.take(PIECE).await;
                got += PIECE;
            }
            got
        };
        let began = Instant::now();
        let until = began + Duration::from_millis(600);
        let (one, other) = rt.block_on(async { tokio::join!(download(tuning.clone(), until), download(tuning.clone(), until)) });
        // Reckoned by the time it really took: on a busy computer that is
        // more than was asked for, and never is more taken than the limit
        // gives in that time, the burst and the piece each is ahead by.
        let most = rate * began.elapsed().as_secs_f64() + 0.25 * rate + 2.0 * PIECE as f64;
        assert!(one > 0 && other > 0, "both get some: {} and {}", one, other);
        assert!((one + other) as f64 <= most, "{} and {} bytes, {:.0} allowed", one, other, most);

        // Without a limit nothing is reckoned and nothing waited for: a
        // wait would fail here, where there is no clock to wait by.
        let free = Tuning::new(64, true, 0);
        let rt = tokio::runtime::Builder::new_current_thread().build().unwrap();
        rt.block_on(async {
            for _ in 0..1000 {
                assert!(!free.take(1 << 20).await);
            }
        });
    }

    #[test]
    fn a_request_knows_whether_any_of_it_was_held_to_a_speed_limit() {
        // What `fetch` keeps of each piece it takes: a request that was
        // throttled for part of its time is not judged as one that crawls
        // once the limit has gone (a game has exited), by an average that
        // the limit made.
        let tuning = Tuning::new(64, true, 64 << 20);
        let rt = tokio::runtime::Builder::new_current_thread().enable_time().build().unwrap();
        rt.block_on(async {
            let mut limited = false;
            limited |= tuning.take(1000).await;
            assert!(limited, "taken under the limit");
            // The limit is lifted while the request is still at work.
            tuning.speed_limit.store(0, Ordering::Relaxed);
            let now = tuning.take(1000).await;
            assert!(!now, "no limit any more");
            limited |= now;
            assert!(limited, "and still a request that was held back");
            // One begun after that never was.
            assert!(!tuning.take(1000).await);
        });
        assert_eq!(tuning.taken.load(Ordering::Relaxed), 1000, "only what a limit let through is counted");
    }

    #[test]
    fn a_speed_limit_is_shared_by_few_connections() {
        const KB: u64 = 1024;
        // Half a megabyte a second each, two at the least, and never more
        // than the settings allow.
        for (rate, max, conns) in [
            (256 * KB, 64, 2),
            (1024 * KB, 64, 2),
            (5 * 1024 * KB, 64, 10),
            (20 * 1024 * KB, 64, 40),
            (100 * 1024 * KB, 64, 64),
            (100 * 1024 * KB, 128, 128),
            (5 * 1024 * KB, 8, 8),
            (5 * 1024 * KB, 1, 1),
            (1, 0, 1),
        ] {
            assert_eq!(conns_under_limit(rate, max), conns, "{} KB/s, {} allowed", rate / KB, max);
        }
        // What a download begins with.
        let tuning = Tuning::new(64, true, 0);
        assert_eq!(tuning.first_conns(), 32);
        tuning.speed_limit.store(5 * 1024 * KB, Ordering::Relaxed);
        assert_eq!(tuning.first_conns(), 10);
        tuning.speed_limit.store(100 * 1024 * KB, Ordering::Relaxed);
        assert_eq!(tuning.first_conns(), 32, "no more than without a limit");
        tuning.max_conns.store(1000, Ordering::Relaxed);
        tuning.speed_limit.store(0, Ordering::Relaxed);
        assert_eq!(tuning.first_conns(), Adaptive::start(HARD_MAX_CONNS));

        // What it may go on with: all that the settings allow, except
        // while the limit is being reached; then no more than it has.
        const LIMIT: u64 = 1024 * KB;
        let reached = 0.9 * LIMIT as f64;
        assert_eq!(conns_to_try(64, 2, LIMIT, reached), 2);
        assert_eq!(conns_to_try(64, 2, LIMIT, 1.1 * LIMIT as f64), 2, "the quarter second the bucket holds");
        assert_eq!(conns_to_try(64, 2, LIMIT, reached - 1.0), 64);
        assert_eq!(conns_to_try(64, 2, LIMIT, 0.0), 64, "nothing arriving");
        // Two downloads that share the limit reach it together.
        assert_eq!(conns_to_try(64, 2, LIMIT, 2.0 * 0.5 * LIMIT as f64), 2);
        // Without a limit there is nothing to reach.
        assert_eq!(conns_to_try(64, 32, 0, 500.0 * LIMIT as f64), 64);
        // Never more than the settings allow, and one at the least.
        assert_eq!(conns_to_try(8, 20, LIMIT, reached), 8);
        assert_eq!(conns_to_try(0, 0, LIMIT, reached), 1);
        assert_eq!(conns_to_try(0, 0, 0, 0.0), 1);

        // The limiter counts what it lets through, for whoever asks.
        let rt = tokio::runtime::Builder::new_current_thread().enable_time().build().unwrap();
        let limited = Tuning::new(64, true, 64 * 1024 * KB);
        rt.block_on(async {
            limited.take(1000).await;
            limited.take(24).await;
        });
        assert_eq!(limited.taken.load(Ordering::Relaxed), 1024);
    }

    #[test]
    fn memory_used_up_by_requests_in_flight_is_not_a_slow_disk() {
        // In units of 4 KB. A budget of 64 MB, and 32 chunks of a megabyte
        // that barely compress on their way: all of it is taken, and none
        // of it waits for the disk.
        let (budget, chunk) = (16_384, 512);
        assert!(!disk_bound(0, budget, 0));
        // A few of them in the hands of the threads that write, as there
        // always are: still the network's.
        assert!(!disk_bound(0, budget, 4 * chunk));
        assert!(!disk_bound(0, budget, 16 * chunk), "half and half is not more than half");
        // Most of what is held has arrived and waits: the disk is behind.
        assert!(disk_bound(0, budget, 17 * chunk));
        assert!(disk_bound(1024, budget, 28 * chunk));
        // Plenty free: nothing is held up, whatever waits.
        assert!(!disk_bound(budget / 8, budget, 28 * chunk));
        assert!(!disk_bound(budget, budget, 0));
        // The default: 256 MB and 64 connections leave half of it free.
        assert!(!disk_bound(65_536 - 64 * chunk, 65_536, 2 * chunk));
        // Nothing to divide by, nothing to go wrong.
        assert!(!disk_bound(0, 0, 0) && !disk_bound(5, 4, 0));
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
            journal: cfg.journal.as_ref().map(|path| Mutex::new(BufWriter::new(OpenOptions::new().create(true).append(true).open(path).unwrap()))),
            staged: Mutex::new(HashSet::new()),
            fatal: Mutex::new(None),
            mem: Arc::new(Semaphore::new(1024)),
            mem_units: 1024,
            backlog: AtomicUsize::new(0),
            lost: AtomicBool::new(false),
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
        hand_over(inner, &tx, Job { idx: 0, data: Bytes::copy_from_slice(data), from_stage: false, permit });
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

    /// The servers send their chunks packed with zstd, in the format it has
    /// had since 2016: the only one the launcher is built to unpack
    /// (Cargo.toml leaves the older ones out).
    #[test]
    fn a_packed_chunk_is_unpacked_checked_and_written() {
        let dir = scratch("packed");
        let data = b"what the chunk holds, ".repeat(4096);
        let path = dir.join("data.bin");
        let packed = zstd::stream::encode_all(&data[..], 3).unwrap();
        assert!(packed.len() < data.len() / 10, "packed to {} of {}", packed.len(), data.len());
        let packed_plan = || {
            let mut plan = one_chunk(path.clone(), &data);
            plan.sources[0].compressed = true;
            plan.chunks[0].csize = packed.len() as u32;
            plan
        };
        let inner = writer(packed_plan(), NO_STAGING);
        write_chunk(&inner, &packed);
        assert_eq!(*inner.fatal.lock(), None);
        assert!(inner.finished());
        assert_eq!(std::fs::read(&path).unwrap(), data);

        // One that arrived cut short is not written: it is asked for again.
        drop(inner);
        std::fs::remove_file(&path).unwrap();
        let inner = writer(packed_plan(), NO_STAGING);
        write_chunk(&inner, &packed[..packed.len() - 1]);
        assert!(!inner.finished() && !path.exists());
        assert_eq!(inner.queue.lock().len(), 1);
        let _ = std::fs::remove_dir_all(&dir);
    }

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
        let made = AtomicU64::new(0);
        assert!(prepare(&plan, &CancellationToken::new(), &made).expect("made ready once the file was let go"));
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
        assert!(inner.lost.load(Ordering::Relaxed), "and leaves in doubt what was written there before");
        assert!(inner.ctl.cancel.is_cancelled() && !inner.finished());
        assert!(took < Duration::from_secs(1), "and was not waited for: {:?}", took);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_chunk_waits_for_the_disk_from_its_arrival_until_a_thread_is_done_with_it() {
        let dir = scratch("backlog");
        let data = b"what the chunk holds".to_vec();
        let held = |inner: &Arc<Inner>| inner.backlog.load(Ordering::Relaxed);
        let arrived = |inner: &Arc<Inner>, data: &[u8]| {
            let (tx, rx) = crossbeam_channel::unbounded();
            let permit = inner.mem.clone().try_acquire_many_owned(3).unwrap();
            hand_over(inner, &tx, Job { idx: 0, data: Bytes::copy_from_slice(data), from_stage: false, permit });
            rx
        };
        // Arrived, and nobody has taken it up: its three units wait.
        let inner = writer(one_chunk(dir.join("data.bin"), &data), NO_STAGING);
        let rx = arrived(&inner, &data);
        assert_eq!((held(&inner), inner.mem.available_permits()), (3, 1021));
        process_loop(inner.clone(), rx);
        assert!(inner.finished());
        assert_eq!((held(&inner), inner.mem.available_permits()), (0, 1024), "written");
        // Not what it should be: sent back for another try, and done with here.
        let inner = writer(one_chunk(dir.join("other.bin"), &data), NO_STAGING);
        process_loop(inner.clone(), arrived(&inner, b"something else entirely"));
        assert_eq!(inner.queue.lock().len(), 1);
        assert_eq!((held(&inner), inner.mem.available_permits()), (0, 1024), "sent back");
        // A file that cannot be written.
        let inner = writer(one_chunk(dir.join("removed").join("data.bin"), &data), NO_STAGING);
        process_loop(inner.clone(), arrived(&inner, &data));
        assert!(inner.fatal.lock().is_some());
        assert_eq!(held(&inner), 0, "failed");
        // Taken up after the download was stopped, and let go unlooked at.
        let inner = writer(one_chunk(dir.join("late.bin"), &data), NO_STAGING);
        let rx = arrived(&inner, &data);
        inner.ctl.cancel.cancel();
        process_loop(inner.clone(), rx);
        assert_eq!((held(&inner), inner.mem.available_permits()), (0, 1024), "stopped");
        // No thread left to hand it to.
        let (tx, rx) = crossbeam_channel::unbounded();
        drop(rx);
        let permit = inner.mem.clone().try_acquire_many_owned(3).unwrap();
        hand_over(&inner, &tx, Job { idx: 0, data: Bytes::new(), from_stage: false, permit });
        assert_eq!((held(&inner), inner.mem.available_permits()), (0, 1024), "nobody to take it");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_speed_limit_set_or_lifted_changes_the_connections_at_once() {
        let (inner, rt, dir) = turns("limit-changed");
        inner.tuning.max_conns.store(64, Ordering::Relaxed);
        inner.tuning.adaptive.store(true, Ordering::Relaxed);
        inner.progress.limit.store(32, Ordering::Relaxed);
        rt.block_on(async {
            let controller = tokio::spawn(controller(inner.clone()));
            let limit_after = |rate: u64| {
                inner.tuning.speed_limit.store(rate, Ordering::Relaxed);
                let inner = inner.clone();
                async move {
                    // The controller looks once a second.
                    tokio::time::sleep(Duration::from_millis(1100)).await;
                    inner.progress.limit.load(Ordering::Relaxed)
                }
            };
            assert_eq!(limit_after(0).await, 32, "no limit: as it was");
            // One megabyte a second is shared by two...
            assert_eq!(limit_after(1 << 20).await, 2);
            // ... five by ten, and those beyond the two are told to join.
            let (beyond, since) = waiting(&inner, 9).await;
            assert_eq!(limit_after(5 << 20).await, 10);
            assert!(beyond.await.unwrap());
            assert!(since.elapsed() < LOOK_AGAIN, "woken, not found out by looking: {:?}", since.elapsed());
            // Lifted: back to what a download begins with, to learn anew.
            assert_eq!(limit_after(0).await, 32);
            // With the number of connections fixed, a limit changes nothing.
            inner.tuning.adaptive.store(false, Ordering::Relaxed);
            assert_eq!(limit_after(1 << 20).await, 64);
            controller.abort();
        });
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
        plan.total_bytes = plan.files[0].size;
        plan.total_net = plan.files[0].size;
        plan.install_bytes = plan.files[0].size;
        plan
    }

    /// The threads of a download, one for each chunk of `inner`'s plan, all
    /// of which have arrived as `data`.
    fn write_chunks(inner: &Arc<Inner>, data: &[u8]) -> Vec<std::thread::JoinHandle<()>> {
        let (tx, rx) = crossbeam_channel::unbounded();
        for idx in 0..inner.plan.chunks.len() as u32 {
            let permit = inner.mem.clone().try_acquire_owned().unwrap();
            hand_over(inner, &tx, Job { idx, data: Bytes::copy_from_slice(data), from_stage: false, permit });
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
        assert!(!inner.lost.load(Ordering::Relaxed), "a file in use says nothing against the disk");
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

    #[test]
    fn what_was_in_place_before_counts_in_what_is_shown() {
        const GB: u64 = 1 << 30;
        let p = Progress::default();
        assert_eq!((p.shown(), p.fraction()), ((0, 0), 0.0));
        // An install of 100 GB gone on with: 60 in place, 10 of the other 40 written.
        p.total_bytes.store(40 * GB, Ordering::Relaxed);
        p.done_bytes.store(10 * GB, Ordering::Relaxed);
        assert_eq!(p.fraction(), 0.25, "of the run alone, where nothing is said of what was there");
        p.base_bytes.store(60 * GB, Ordering::Relaxed);
        assert_eq!(p.shown(), (70 * GB, 100 * GB));
        assert!((p.fraction() - 0.7).abs() < 1e-6);
        // The time left is the run's own: 30 GB to go at 100 MB a second.
        assert_eq!(p.eta_secs(), None, "not known before the pace is");
        p.pace.store(100 << 20, Ordering::Relaxed);
        assert_eq!(p.eta_secs(), Some(30 * 1024 / 100));
        p.done_bytes.store(40 * GB, Ordering::Relaxed);
        assert_eq!((p.fraction(), p.eta_secs()), (1.0, Some(0)));
    }

    #[test]
    fn the_pace_is_that_of_the_last_twenty_seconds() {
        let began = Instant::now();
        let at = |secs: u64| began + Duration::from_secs(secs);
        let mut pace = Pace::default();
        assert_eq!(pace.sample(at(0), 0), 0, "one look says nothing");
        assert_eq!(pace.sample(at(1), 50), 50);
        // Fast and slow seconds in turn, as small and large chunks make
        // them: 10 and 90 a second are 50 a second.
        let mut count = 50;
        for t in 2..=40 {
            count += if t % 2 == 0 { 10 } else { 90 };
            let rate = pace.sample(at(t), count);
            assert!(t < 10 || (45..=55).contains(&rate), "{} a second at {} s", rate, t);
        }
        // What is older than that is forgotten: twenty seconds of nothing.
        for t in 41..=60 {
            pace.sample(at(t), count);
        }
        assert_eq!(pace.sample(at(61), count), 0);
        assert!(pace.samples.len() <= 22 && pace.samples.capacity() == Pace::default().samples.capacity(), "and no more is kept, nor room made");
        // After a pause it begins anew.
        pace.clear();
        assert_eq!(pace.sample(at(100), count), 0);
        assert_eq!(pace.sample(at(102), count + 400), 200);
    }

    #[test]
    fn the_journal_is_handed_to_windows_before_the_files_are_seen_to() {
        let dir = scratch("journal-first");
        let data = b"what the chunk holds".to_vec();
        let journal = dir.join("journal.bin");
        let cfg = EngineConfig { journal: Some(journal.clone()), ..NO_STAGING };
        let inner = writer(one_chunk(dir.join("data.bin"), &data), cfg);
        write_chunk(&inner, &data);
        assert!(read_journal(&journal).is_empty(), "noted, and still in this process");
        inner.note_journal();
        // Read by path while the journal is open and nothing is let go: as
        // the next launcher would after this one was ended at that moment.
        assert_eq!(read_journal(&journal), HashSet::from([1]));
        // It is what `settle` begins with: there by the time the files
        // written last, which may be thousands, are seen onto the disk.
        let (other, journal) = (dir.join("other.bin"), dir.join("other-journal.bin"));
        let inner = writer(one_chunk(other.clone(), &data), EngineConfig { journal: Some(journal.clone()), ..NO_STAGING });
        write_chunk(&inner, &data);
        let mut seen_to = false;
        inner.settle_by(|files| {
            assert_eq!(files, [other.as_path()]);
            assert_eq!(read_journal(&journal), HashSet::from([1]));
            seen_to = true;
        });
        assert!(seen_to);
        inner.settle();
        assert!(!inner.lost.load(Ordering::Relaxed) && inner.fatal.lock().is_none(), "seen onto the disk");
        assert_eq!(sync_files(&[]), None);
        assert_eq!(sync_files(&[dir.join("data.bin").as_path(), dir.join("other.bin").as_path()]), None);
        // A file written a moment ago that something has taken away since,
        // out of a folder that is still there (a virus scanner that minds
        // that one file): the drive is as it was, nothing written to it is
        // in doubt, and the download has ended as well as it had. The file
        // is missed, and fetched, by whatever looks at the folder next.
        assert_eq!(sync_files(&[dir.join("data.bin").as_path(), dir.join("not-there.bin").as_path(), dir.join("other.bin").as_path()]), None);
        std::fs::remove_file(&other).unwrap();
        inner.settle();
        assert!(!inner.lost.load(Ordering::Relaxed) && !inner.ctl.cancel.is_cancelled() && inner.fatal.lock().is_none());
        drop(inner);

        // A file whose folder is no longer to be found either, as none is
        // on a drive that went: what was written is in doubt, and the
        // download that ends so has not ended well.
        let (gone, journal) = (dir.join("game").join("gone.bin"), dir.join("gone-journal.bin"));
        std::fs::create_dir_all(dir.join("game")).unwrap();
        let inner = writer(one_chunk(gone.clone(), &data), EngineConfig { journal: Some(journal), ..NO_STAGING });
        write_chunk(&inner, &data);
        for h in &inner.handles {
            h.lock().take();
        }
        // (A virus scanner may be looking at the file just made: taken
        // away once it lets go.)
        for _ in 0..200 {
            if std::fs::remove_dir_all(dir.join("game")).is_ok() || !dir.join("game").exists() {
                break;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(!dir.join("game").exists());
        let why = sync_files(&[dir.join("data.bin").as_path(), gone.as_path()]);
        assert!(why.as_deref().is_some_and(|why| why.starts_with("cannot put ") && why.contains("gone.bin")), "{:?}", why);
        inner.settle();
        assert!(inner.lost.load(Ordering::Relaxed) && inner.ctl.cancel.is_cancelled());
        assert!(inner.fatal.lock().as_ref().is_some_and(|(why, _)| why.contains("gone.bin")));
        drop(inner);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(windows)]
    #[test]
    fn a_drive_that_cannot_be_told_to_write_now_has_lost_nothing() {
        let windows = std::io::Error::from_raw_os_error;
        // "Incorrect function", "not supported", "not implemented": what a
        // file system answers that has no such thing.
        for code in [1, 50, 120] {
            assert!(no_such_thing(&windows(code)), "{}", code);
        }
        assert!(no_such_thing(&std::io::Error::from(std::io::ErrorKind::Unsupported)));
        // A device not ready, one that is gone, an error of the disk: those
        // are the drive's, and count as ever.
        for code in [21, 55, 433, 1117, 1167, 2, 3] {
            assert!(!no_such_thing(&windows(code)) && failure::disk_in_doubt(&windows(code)), "{}", code);
        }
    }

    #[test]
    fn making_the_files_is_counted_and_can_be_stopped() {
        let dir = scratch("making");
        let data = b"what the chunk holds".to_vec();
        let mut plan = one_chunk(dir.join("a").join("one.bin"), &data);
        for name in ["two.bin", "three.bin"] {
            plan.files.push(crate::sophon::plan::PlanFile { path: dir.join("b").join(name), size: 7, pending: AtomicU32::new(0) });
        }
        // Stopped before the first: none is made, nor a folder for one.
        let (cancel, made) = (CancellationToken::new(), AtomicU64::new(0));
        cancel.cancel();
        assert!(!prepare(&plan, &cancel, &made).unwrap());
        assert_eq!(made.load(Ordering::Relaxed), 0);
        assert!(!dir.join("a").exists() && !dir.join("b").exists());
        // Left alone, every one of them is, at its size.
        assert!(prepare(&plan, &CancellationToken::new(), &made).unwrap());
        assert_eq!(made.load(Ordering::Relaxed), 3);
        assert_eq!(std::fs::metadata(dir.join("b").join("three.bin")).unwrap().len(), 7);
        assert_eq!(std::fs::metadata(dir.join("a").join("one.bin")).unwrap().len(), data.len() as u64);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A download of one file in five chunks, every one of which was
    /// fetched ahead of time: the folder they are in, and what `run` needs.
    fn all_staged(dir: &std::path::Path, data: &[u8]) -> (Plan, EngineConfig) {
        let staging = dir.join("staging");
        std::fs::create_dir_all(&staging).unwrap();
        let plan = chunks_of_one_file(dir.join("game").join("data.bin"), data, 5);
        for chunk in &plan.chunks {
            std::fs::write(staging.join(&*chunk.name), data).unwrap();
        }
        (plan, EngineConfig { mem_budget: 0, staging_dir: Some(staging), stage_only: false, journal: Some(dir.join("journal.bin")) })
    }

    fn run_alone(plan: Plan, cfg: EngineConfig, progress: &Arc<Progress>, ctl: &Arc<Control>) -> Outcome {
        let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        rt.block_on(run(plan, cfg, Arc::new(Tuning::new(4, false, 0)), progress.clone(), ctl.clone())).unwrap()
    }

    #[test]
    fn what_was_downloaded_ahead_is_put_in_place_without_the_network() {
        let dir = scratch("all-staged");
        let data = b"a chunk as the server sends it".to_vec();
        let (plan, cfg) = all_staged(&dir, &data);
        let (progress, ctl) = (Arc::new(Progress::default()), Arc::new(Control::default()));
        assert_eq!(run_alone(plan, cfg, &progress, &ctl), Outcome::Completed);
        let whole = 5 * data.len() as u64;
        assert_eq!(std::fs::read(dir.join("game").join("data.bin")).unwrap(), data.repeat(5));
        let count = |n: &AtomicU64| n.load(Ordering::Relaxed);
        assert_eq!((count(&progress.done_bytes), count(&progress.staged_bytes), count(&progress.net_bytes)), (whole, whole, 0));
        assert_eq!((count(&progress.files_made), count(&progress.files_total)), (1, 1));
        assert!(!progress.making_files());
        assert!(progress.settling.load(Ordering::Relaxed), "what follows the last chunk is said to be going on");
        assert_eq!(read_journal(&dir.join("journal.bin")), (1..=5).collect::<HashSet<u64>>());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_download_stopped_while_its_files_are_made_begins_nothing() {
        let dir = scratch("stopped-early");
        let data = b"a chunk as the server sends it".to_vec();
        let (plan, cfg) = all_staged(&dir, &data);
        let (progress, ctl) = (Arc::new(Progress::default()), Arc::new(Control::default()));
        ctl.cancel.cancel();
        assert_eq!(run_alone(plan, cfg, &progress, &ctl), Outcome::Cancelled);
        assert!(!dir.join("journal.bin").exists() && !dir.join("game").exists());
        assert_eq!(progress.done_bytes.load(Ordering::Relaxed), 0);
        assert!(progress.making_files() && !progress.settling.load(Ordering::Relaxed));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_folder_that_goes_from_under_a_download_ends_it_as_a_lost_write() {
        let dir = scratch("folder-lost");
        let data = b"a chunk as the server sends it".to_vec();
        let (plan, cfg) = all_staged(&dir, &data);
        let (progress, ctl) = (Arc::new(Progress::default()), Arc::new(Control::default()));
        // Paused from the start: the files are made, and nothing is written.
        ctl.set_paused(true);
        let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        let ended = rt.block_on(async {
            let running = tokio::spawn(run(plan, cfg, Arc::new(Tuning::new(4, false, 0)), progress.clone(), ctl.clone()));
            while progress.making_files() || progress.limit.load(Ordering::Relaxed) == 0 {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
            // The game's folder is gone, as with the drive it is on; then
            // the download goes on. (A virus scanner may be looking at
            // the file just made: taken away once it lets go.)
            for _ in 0..200 {
                if std::fs::remove_dir_all(dir.join("game")).is_ok() || !dir.join("game").exists() {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
            assert!(!dir.join("game").exists());
            ctl.set_paused(false);
            running.await.unwrap()
        });
        let error = ended.expect_err("nothing could be written");
        assert!(failure::is_lost_write(&error), "{:#}", error);
        assert!(error.to_string().starts_with("cannot write ") && error.to_string().contains("data.bin"), "{:#}", error);
        assert_eq!(failure::classify(&error), None);
        assert_eq!(progress.done_bytes.load(Ordering::Relaxed), 0);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn under_a_speed_limit_more_connections_are_tried_only_while_it_is_not_reached() {
        // Ten megabytes a second allowed: twenty connections to begin with.
        const TEN: u64 = 10 << 20;
        assert_eq!(conns_under_limit(TEN, 64), 20);
        // The limit is what holds the download back: to the controller a
        // line that carries ten megabytes and no more. It is reached with
        // the twenty, and none are ever added.
        let limited = Line { all: 10.0 * MB, each: 3.5 * MB, wait: 0.05, chunk: |_| MB };
        let limits = simulate_limited(&limited, 64, TEN, 600);
        assert!(limits.iter().all(|l| *l == 20), "{:?}", &limits[..60]);
        // The line carries far less than the limit allows (10 Mbit/s):
        // the limit changes nothing about it being full with four.
        let slow = Line { all: 1.25 * MB, each: 3.5 * MB, wait: 0.05, chunk: |_| MB };
        let limits = simulate_limited(&slow, 64, TEN, 900);
        assert!(limits.iter().all(|l| *l <= 20));
        assert!(share_at(&limits[90..], 4) >= 0.9, "{:?}", &limits[..90]);

        // One megabyte a second allowed and reached, in chunks of a
        // megabyte: one period ends with one of them done and the next
        // with three. That is no gain, and the two connections it begins
        // with stay two. Left to try more whatever the limit, the
        // controller would take it for one and add to them.
        const ONE: u64 = 1 << 20;
        let uneven = |most: &dyn Fn(usize, f64) -> usize| {
            let mut a = Adaptive::default();
            let mut limit = 2;
            let mut highest = limit;
            for t in (2..600).step_by(2) {
                let rate = Rate { bytes: 0.98 * MB, chunks: if t % 4 == 0 { 0.5 } else { 1.5 } };
                limit = a.step(t as f64, limit, rate, most(limit, rate.bytes)).clamp(1, 64);
                highest = highest.max(limit);
            }
            highest
        };
        assert_eq!(uneven(&|limit, taken| conns_to_try(64, limit, ONE, taken)), 2);
        assert!(uneven(&|_, _| 64) > 2);

        // The same limit, and thousands of files of eight kilobytes, each
        // done in the time a request takes: the two connections it begins
        // with bring a quarter of the limit, and more are added until it
        // is all but reached.
        let small = Line { all: MB, each: 3.5 * MB, wait: 0.05, chunk: |_| 8.0 * KB };
        assert_eq!(conns_under_limit(ONE, 64), 2);
        assert!(small.rate(2, 1).bytes < 0.3 * MB);
        let limits = simulate_limited(&small, 64, ONE, 300);
        assert_eq!(limits[0], 2);
        let settled = *limits.last().unwrap();
        assert!(settled >= 32, "{:?}", &limits[..30]);
        assert!(limits[20..].iter().all(|l| *l == settled), "within twenty seconds, and staying: {:?}", &limits[..30]);
        assert!(small.rate(settled, 1).bytes >= 0.9 * MB, "{:.2} MB/s over {}", small.rate(settled, 1).bytes / MB, settled);
        // With five allowed, the ten it begins with bring 1.3 MB/s, and
        // all that the settings allow more than twice that: still short of
        // the limit, which none of them is kept from trying for.
        const FIVE: u64 = 5 << 20;
        let small = Line { all: 5.0 * MB, each: 3.5 * MB, wait: 0.05, chunk: |_| 8.0 * KB };
        assert!(small.rate(10, 1).bytes < 1.5 * MB);
        let limits = simulate_limited(&small, 64, FIVE, 300);
        let settled = *limits.last().unwrap();
        assert!(settled == 64 && small.rate(settled, 1).bytes >= 3.0 * MB, "{:.2} MB/s over {}", small.rate(settled, 1).bytes / MB, settled);

        // The small files are followed by large ones, which reach the
        // limit over a few connections: those that would only share it in
        // thin slices are let go, down to the fewest there are.
        let mixed = Line { all: MB, each: 3.5 * MB, wait: 0.05, chunk: |second| if second <= 120 { 8.0 * KB } else { MB } };
        let limits = simulate_limited(&mixed, 64, ONE, 420);
        assert!(limits[119] >= 32, "{:?}", &limits[..120]);
        assert!(limits[120..].windows(2).all(|pair| pair[1] <= pair[0]), "never more again: {:?}", &limits[120..]);
        assert_eq!(*limits.last().unwrap(), Adaptive::FEWEST, "{:?}", &limits[120..]);
    }

    /// An engine of one chunk and four connections in use, and a clock
    /// that stands still but for the waits there are: what `my_turn`
    /// takes that long over was not woken, but looked again by itself.
    fn turns(name: &str) -> (Arc<Inner>, tokio::runtime::Runtime, PathBuf) {
        let dir = scratch(name);
        let inner = writer(one_chunk(dir.join("data.bin"), b"what the chunk holds"), NO_STAGING);
        inner.progress.limit.store(4, Ordering::Relaxed);
        let rt = tokio::runtime::Builder::new_current_thread().enable_time().start_paused(true).build().unwrap();
        (inner, rt, dir)
    }

    /// Connection `me` at its wait, and the moment it got there.
    async fn waiting(inner: &Arc<Inner>, me: usize) -> (tokio::task::JoinHandle<bool>, tokio::time::Instant) {
        let its = inner.clone();
        let turn = tokio::spawn(async move { my_turn(&its, me).await });
        tokio::task::yield_now().await;
        assert!(!turn.is_finished());
        (turn, tokio::time::Instant::now())
    }

    #[test]
    fn a_paused_connection_sleeps_until_the_pause_is_lifted() {
        let (inner, rt, dir) = turns("turn-paused");
        rt.block_on(async {
            assert!(my_turn(&inner, 0).await, "one of the four in use, and not paused");
            inner.ctl.set_paused(true);
            let short = Duration::from_millis(50);
            assert!(tokio::time::timeout(short, my_turn(&inner, 0)).await.is_err());
            let (turn, since) = waiting(&inner, 0).await;
            inner.ctl.set_paused(false);
            assert!(turn.await.unwrap());
            assert_eq!(since.elapsed(), Duration::ZERO, "woken, not found out by looking");
            // Stopped while paused: it leaves at once.
            inner.ctl.set_paused(true);
            let (turn, since) = waiting(&inner, 0).await;
            inner.ctl.cancel.cancel();
            assert!(!turn.await.unwrap());
            assert_eq!(since.elapsed(), Duration::ZERO);
        });
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_download_held_back_rests_until_it_is_let_go_of_or_the_user_sets_it_going() {
        let (inner, rt, dir) = turns("turn-held");
        let ctl = &inner.ctl;
        rt.block_on(async {
            // Held back while a game is played: no connection takes a turn.
            ctl.set_held(true);
            assert!(ctl.is_paused() && ctl.is_held() && !ctl.paused_by_user());
            let (turn, since) = waiting(&inner, 0).await;
            // Told again that it is held, as it is whenever a setting changes: nothing comes of it.
            ctl.set_held(true);
            tokio::task::yield_now().await;
            assert!(!turn.is_finished());
            ctl.set_held(false);
            assert!(turn.await.unwrap());
            assert_eq!(since.elapsed(), Duration::ZERO, "woken, not found out by looking");
            assert!(!ctl.is_paused());
            // Paused by the user meanwhile: the game ending does not set it going.
            ctl.set_held(true);
            ctl.set_paused(true);
            let (turn, _) = waiting(&inner, 0).await;
            ctl.set_held(false);
            tokio::task::yield_now().await;
            assert!(!turn.is_finished());
            assert!(ctl.is_paused() && ctl.paused_by_user() && !ctl.is_held());
            // Nor does another game starting take the user's pause away.
            ctl.set_held(true);
            tokio::task::yield_now().await;
            assert!(!turn.is_finished());
            assert!(ctl.is_paused() && ctl.paused_by_user() && ctl.is_held());
            // The user's Resume sets it going, held back or not, and at once.
            let since = tokio::time::Instant::now();
            ctl.set_paused(false);
            assert!(turn.await.unwrap());
            assert_eq!(since.elapsed(), Duration::ZERO);
            assert!(!ctl.is_paused() && !ctl.paused_by_user() && !ctl.is_held());
            // It stays going while that game is played, whatever the launcher says again.
            ctl.set_held(true);
            assert!(!ctl.is_paused() && my_turn(&inner, 0).await);
            // The user can pause it all the same, and set it going once more.
            ctl.set_paused(true);
            assert!(ctl.is_paused() && ctl.paused_by_user());
            ctl.set_paused(false);
            assert!(!ctl.is_paused());
            // Let go of, and held back for the next game: it rests again.
            ctl.set_held(false);
            assert!(!ctl.is_paused());
            ctl.set_held(true);
            assert!(ctl.is_paused() && ctl.is_held());
        });
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_connection_beyond_those_in_use_joins_as_soon_as_more_are() {
        let (inner, rt, dir) = turns("turn-beyond");
        rt.block_on(async {
            let (turn, since) = waiting(&inner, 4).await;
            // What the controller does when it takes more into use.
            inner.progress.limit.store(8, Ordering::Relaxed);
            inner.ctl.wake.notify_waiters();
            assert!(turn.await.unwrap());
            assert_eq!(since.elapsed(), Duration::ZERO, "there for the two seconds the step is judged by");
            // One still beyond them is woken with the rest, and goes on waiting.
            let (turn, _) = waiting(&inner, 8).await;
            inner.ctl.wake.notify_waiters();
            tokio::task::yield_now().await;
            assert!(!turn.is_finished());
            // A change nobody told it of is found by looking, in time.
            inner.progress.limit.store(16, Ordering::Relaxed);
            let since = tokio::time::Instant::now();
            assert!(turn.await.unwrap());
            assert!(since.elapsed() > Duration::ZERO && since.elapsed() <= LOOK_AGAIN, "{:?}", since.elapsed());
        });
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_last_chunk_lets_go_the_connections_that_wait_for_a_turn() {
        let (inner, rt, dir) = turns("turn-last");
        rt.block_on(async {
            let (beyond, since) = waiting(&inner, 100).await;
            // Written by a thread of the download, as the last one is.
            write_chunk(&inner, b"what the chunk holds");
            assert!(inner.finished());
            assert!(!beyond.await.unwrap(), "no turn: the download is over");
            assert_eq!(since.elapsed(), Duration::ZERO);
            assert!(!my_turn(&inner, 0).await);
        });
        let _ = std::fs::remove_dir_all(&dir);
    }
}
