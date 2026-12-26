//! How many connections a download uses: learnt while it runs from what they
//! bring, by the one task that looks at it every second.

use super::*;

/// Where the counters stood when a period began that the controller judges
/// the number of connections by. All of them are taken together or not at
/// all: a period that begins anew with one of them left behind counts what
/// came before it, and passes for a gain that nobody made.
#[derive(Clone, Copy)]
pub(super) struct Period {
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
pub(super) async fn controller(inner: Arc<Inner>) {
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

/// How many connections suit a speed limit of `rate` bytes a second, of the
/// `max` the settings allow: one for every half megabyte a second, and two
/// at the least. More would share the limit in slices so thin that a chunk
/// of a megabyte takes half a minute, and a download that is stopped throws
/// away what each of them had got of its chunk.
///
/// It is what a download begins with, and stays at while the limit is
/// reached. Where it is not, more are tried as without a limit (see
/// `conns_to_try`).
pub(super) fn conns_under_limit(rate: u64, max: usize) -> usize {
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
pub(super) fn conns_to_try(all: usize, limit: usize, speed_limit: u64, taken: f64) -> usize {
    /// Of the limit: what counts as reaching it.
    const REACHED: f64 = 0.9;
    let all = all.max(1);
    if speed_limit != 0 && taken >= REACHED * speed_limit as f64 {
        limit.clamp(1, all)
    } else {
        all
    }
}

/// What a few seconds of downloading brought: bytes and chunks a second.
#[derive(Clone, Copy, Default)]
pub(super) struct Rate {
    pub(super) bytes: f64,
    pub(super) chunks: f64,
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
pub(super) struct Adaptive {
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
    pub(super) const FIRST: usize = 32;
    pub(super) const FEWEST: usize = 4;
    /// Below this per connection (bytes a second) a chunk takes many
    /// seconds, and the connections are in each other's way.
    pub(super) const THIN: f64 = 256.0 * 1024.0;
    const GAP: f64 = 30.0;
    const LONGEST_GAP: f64 = 120.0;
    /// After fewer connections turned out slower: not tried again for this long.
    const NO_LESS: f64 = 300.0;

    pub(super) fn start(max: usize) -> usize {
        max.clamp(1, Self::FIRST)
    }

    /// One whose connections are up, for a test that begins there.
    #[cfg(test)]
    pub(super) fn warmed() -> Self {
        Self { warm: true, ..Default::default() }
    }

    /// Seconds of downloading to judge a step by: short while doubling.
    pub(super) fn period(&self) -> f64 {
        match &self.trial {
            Some(t) if t.way == Way::Ramp => 2.0,
            None if self.hold.is_none() => 2.0,
            _ => 4.0,
        }
    }

    pub(super) fn settle(&mut self, now: f64, limit: usize, rate: Rate) {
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
    pub(super) fn step(&mut self, now: f64, limit: usize, rate: Rate, max: usize) -> usize {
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
