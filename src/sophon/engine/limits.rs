//! What the settings and the memory allow a download: the speed limit all
//! of them share, and the chunks held in memory until the disk has them.

use super::*;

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
    pub(super) taken: AtomicU64,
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
    pub(super) fn first_conns(&self) -> usize {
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
pub(super) fn draw(bucket: &mut (f64, Instant), now: Instant, rate: f64, n: usize) -> f64 {
    bucket.0 = (bucket.0 + now.duration_since(bucket.1).as_secs_f64() * rate).min(rate * 0.25);
    bucket.1 = now;
    bucket.0 = (bucket.0 - n as f64).max(-2.0 * rate);
    if bucket.0 < 0.0 {
        (-bucket.0 / rate).min(2.0)
    } else {
        0.0
    }
}

pub(super) struct Job {
    pub(super) idx: u32,
    pub(super) data: Bytes,
    pub(super) from_stage: bool,
    /// Its share of the memory budget, given back when it goes.
    pub(super) permit: OwnedSemaphorePermit,
}

/// A chunk in the hands of a thread that checks and writes it: its share of
/// the memory budget stops counting as waiting for the disk when this goes,
/// however the thread was done with it.
pub(super) struct InHand<'a>(pub(super) &'a AtomicUsize, pub(super) usize);

impl Drop for InHand<'_> {
    fn drop(&mut self) {
        self.0.fetch_sub(self.1, Ordering::Relaxed);
    }
}

/// Hand a chunk that has arrived to the threads that check and write it.
/// From here until one of them is done with it, its share of the memory
/// budget waits for the disk and not for the network (see `disk_bound`).
pub(super) fn hand_over(inner: &Inner, tx: &crossbeam_channel::Sender<Job>, job: Job) {
    inner.backlog.fetch_add(job.permit.num_permits(), Ordering::Relaxed);
    if let Err(unsent) = tx.send(job) {
        // No thread is left to take it: the download is ending.
        inner.backlog.fetch_sub(unsent.0.permit.num_permits(), Ordering::Relaxed);
    }
}

/// Whether a download is held up by the disk and not by the network: the
/// memory budget is all but used up (`free` of its `units` are left), and
/// more of what is held waits to be checked and written (`backlog`) than is
/// still arriving. A budget used up by the requests in flight alone, as a
/// small one is by a few dozen of them, says nothing about the disk: the
/// chunks are written as fast as they come, and there is as much to be
/// learnt about the connections as ever.
pub(super) fn disk_bound(free: usize, units: usize, backlog: usize) -> bool {
    free < units / 8 && backlog * 2 > units.saturating_sub(free)
}
