//! What a download shows of itself: how far it is, how fast, and what is
//! in its way.

use super::*;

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
    pub(super) samples: VecDeque<(Instant, u64)>,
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
