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
    let mut a = Adaptive::warmed();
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
    let mut a = Adaptive::warmed();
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

/// A server that answers 503 for a while: how many chunks are left when it
/// does must not matter. (What `requeue` says is whether to go on.)
#[test]
fn a_moment_of_refusals_does_not_end_a_download_that_is_almost_done() {
    let (_, rt, dir) = turns("almost-done");
    let data = b"what each chunk holds";
    const BUSY: &str = "HTTP 503 Service Unavailable";
    let secs = Duration::from_secs;
    let fresh = || writer(chunks_of_one_file(dir.join("data.bin"), data, 3), NO_STAGING);
    rt.block_on(async {
        // The chunks before these took long to arrive, with nothing wrong.
        let inner = fresh();
        tokio::time::sleep(secs(300)).await;
        // Many connections at three chunks: thousands of tries each.
        for _ in 0..44 {
            assert!((0..3000).all(|i| inner.requeue(i % 3, BUSY)), "{:?}", inner.fatal.lock());
            tokio::time::sleep(secs(1)).await;
        }
        // One gets through: the server is well again, and a late refusal,
        // or another such while, is no more than it was.
        inner.got_through();
        for _ in 0..40 {
            assert!((0..1000).all(|_| inner.requeue(1, BUSY)), "{:?}", inner.fatal.lock());
            tokio::time::sleep(secs(1)).await;
        }
        // For good, it ends the download as it does anywhere else.
        tokio::time::sleep(secs(6)).await;
        assert!(!inner.requeue(1, BUSY));
        assert!(inner.fatal.lock().as_ref().is_some_and(|(why, _)| why.contains("chunk1") && why.contains("255 or more")), "{:?}", inner.fatal.lock());

        // A chunk that fails while all the others get through is one that
        // is not to be had, however short the time.
        let inner = fresh();
        let tries = (1..=1000).find(|_| {
            inner.got_through();
            !inner.requeue(2, "corrupted chunk (hash mismatch)")
        });
        assert_eq!(tries, Some(HARD_ATTEMPTS as usize));
    });
    let _ = std::fs::remove_dir_all(&dir);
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
        more: Notify::new(),
        attempts: (0..n_chunks).map(|_| AtomicU8::new(0)).collect(),
        alone: Mutex::default(),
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
        last_success: Mutex::new(Duration::ZERO),
        failing_since: Mutex::new(None),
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

#[test]
fn what_a_pause_let_through_is_not_a_gain_from_more_connections() {
    let (inner, rt, dir) = turns("period");
    inner.tuning.max_conns.store(64, Ordering::Relaxed);
    inner.tuning.adaptive.store(true, Ordering::Relaxed);
    inner.progress.limit.store(32, Ordering::Relaxed);
    let secs = Duration::from_secs;
    let limit = || inner.progress.limit.load(Ordering::Relaxed);
    // A line that carries a hundred chunks of a megabyte a second whatever
    // the connections.
    let arrives = |chunks: usize| {
        let inner = inner.clone();
        async move {
            for _ in 0..chunks {
                inner.progress.net_bytes.fetch_add(1 << 20, Ordering::Relaxed);
                inner.progress.done_chunks.fetch_add(1, Ordering::Relaxed);
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        }
    };
    rt.block_on(async {
        let controller = tokio::spawn(controller(inner.clone()));
        // Warm, and then twice the connections, to see what they bring.
        for _ in 0..1000 {
            arrives(1).await;
            if limit() == 64 {
                break;
            }
        }
        assert_eq!(limit(), 64, "all of them tried");
        // Paused right then. What was in flight is written meanwhile, and
        // more than that: a disk that was behind, catching up.
        inner.ctl.set_paused(true);
        tokio::time::sleep(secs(2)).await;
        inner.progress.done_chunks.fetch_add(500, Ordering::Relaxed);
        inner.progress.net_bytes.fetch_add(500 << 20, Ordering::Relaxed);
        tokio::time::sleep(secs(10)).await;
        inner.ctl.set_paused(false);
        // As much as before, over twice as many: they brought nothing.
        arrives(350).await;
        assert_eq!(limit(), 32, "gone back from");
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
    assert!(sync_files(&[]).is_none());
    assert!(sync_files(&[dir.join("data.bin").as_path(), dir.join("other.bin").as_path()]).is_none());
    // A file written a moment ago that something has taken away since,
    // out of a folder that is still there (a virus scanner that minds
    // that one file): the drive is as it was, nothing written to it is
    // in doubt, and the download has ended as well as it had. The file
    // is missed, and fetched, by whatever looks at the folder next.
    assert!(sync_files(&[dir.join("data.bin").as_path(), dir.join("not-there.bin").as_path(), dir.join("other.bin").as_path()]).is_none());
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
    let lost = sync_files(&[dir.join("data.bin").as_path(), gone.as_path()]).unwrap();
    assert!(lost.to_string().starts_with("cannot put ") && lost.to_string().contains("gone.bin"), "{:#}", lost);
    assert!(failure::is_lost_write(&lost) && failure::classify(&lost).is_none());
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

/// A disk that took what was written and turns out to have no room for it
/// when it is to be put there: on record as downloaded, and not on the disk.
#[cfg(windows)]
#[test]
fn a_disk_that_is_full_after_all_has_lost_what_was_written() {
    let windows = std::io::Error::from_raw_os_error;
    for code in [112, 39, 21, 1117] {
        assert!(not_taken(&windows(code)), "{}", code);
    }
    // No such thing as being told to write now; a file in use, or refused.
    for code in [1, 50, 120, 32, 33, 5] {
        assert!(!not_taken(&windows(code)), "{}", code);
    }
    // It ends the download as a full disk does, and what is on record is
    // not gone by until the files have been read.
    let dir = scratch("full-after-all");
    let inner = writer(one_chunk(dir.join("data.bin"), b"what the chunk holds"), NO_STAGING);
    inner.not_on_the_disk(&failure::lost_write_of(failure::of_io(&windows(112)), "cannot put data.bin on the disk"));
    assert!(inner.lost.load(Ordering::Relaxed) && inner.ctl.cancel.is_cancelled());
    let (why, cause) = inner.fatal.lock().clone().unwrap();
    assert_eq!((why.as_str(), cause), ("cannot put data.bin on the disk", Some(Cause::NoSpace(None))));
    let _ = std::fs::remove_dir_all(&dir);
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

/// Connection `me` with nothing to fetch, and the moment it got there.
async fn idle(inner: &Arc<Inner>, me: usize) -> (tokio::task::JoinHandle<Option<u32>>, tokio::time::Instant) {
    let its = inner.clone();
    let next = tokio::spawn(async move { next_chunk(&its, me).await });
    tokio::task::yield_now().await;
    assert!(!next.is_finished());
    (next, tokio::time::Instant::now())
}

#[test]
fn a_chunk_that_comes_back_is_taken_at_once_and_nobody_looks_for_it_meanwhile() {
    let (inner, rt, dir) = turns("comes-back");
    rt.block_on(async {
        inner.queue.lock().push_back(0);
        assert_eq!(next_chunk(&inner, 0).await, Some(0));
        // In flight: the other connections wait for what becomes of it.
        let (first, since) = idle(&inner, 1).await;
        let (second, _) = idle(&inner, 2).await;
        // It comes back a while later, as each way back into the queue has it.
        tokio::time::sleep(Duration::from_secs(3)).await;
        inner.requeue(0, "connection stalled");
        let (one, other) = tokio::join!(
            tokio::time::timeout(Duration::from_millis(1), first),
            tokio::time::timeout(Duration::from_millis(1), second),
        );
        let taken = [&one, &other].iter().filter(|r| matches!(r, Ok(Ok(Some(0))))).count();
        assert_eq!((taken, one.is_err() || other.is_err()), (1, true), "one has it, the other goes on waiting");
        assert!(since.elapsed() < Duration::from_millis(3010), "{:?}", since.elapsed());
        let (next, since) = idle(&inner, 3).await;
        inner.put_back(0, true);
        tokio::task::yield_now().await;
        // Whichever of the two that wait has it, it is no longer queued.
        assert!(inner.queue.lock().is_empty());
        assert_eq!(since.elapsed(), Duration::ZERO, "woken, not found out by looking");
        // The last chunk is written: whoever waits leaves at once.
        write_chunk(&inner, b"what the chunk holds");
        next.await.unwrap();
        assert_eq!(since.elapsed(), Duration::ZERO);
        assert_eq!(next_chunk(&inner, 0).await, None);
    });
    let _ = std::fs::remove_dir_all(&dir);

    // Not what it should be: a thread of the download sends it back.
    let (inner, rt, dir) = turns("comes-back-damaged");
    rt.block_on(async {
        let (next, since) = idle(&inner, 1).await;
        write_chunk(&inner, b"something else entirely");
        assert_eq!(next.await.unwrap(), Some(0));
        assert_eq!(since.elapsed(), Duration::ZERO);
        // The download is stopped: nobody waits on.
        let (next, since) = idle(&inner, 1).await;
        inner.ctl.cancel.cancel();
        assert_eq!(next.await.unwrap(), None);
        assert_eq!(since.elapsed(), Duration::ZERO);
    });
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_chunk_is_not_left_lying_for_a_connection_that_may_not_take_it() {
    let (inner, rt, dir) = turns("not-its-turn");
    rt.block_on(async {
        // Three wait for a chunk; then only the first of them stays in use.
        let (third, _) = idle(&inner, 3).await;
        let (second, _) = idle(&inner, 2).await;
        let (first, since) = idle(&inner, 0).await;
        inner.progress.limit.store(1, Ordering::Relaxed);
        inner.put_back(0, false);
        assert_eq!(first.await.unwrap(), Some(0), "taken by the one that may");
        assert_eq!(since.elapsed(), Duration::ZERO);
        // Put back during a pause: taken as soon as that is lifted, by one
        // that now waits for its turn.
        inner.ctl.set_paused(true);
        inner.put_back(0, false);
        tokio::time::sleep(Duration::from_secs(1)).await;
        assert!(!second.is_finished() && !third.is_finished());
        inner.progress.limit.store(4, Ordering::Relaxed);
        let since = tokio::time::Instant::now();
        inner.ctl.set_paused(false);
        tokio::task::yield_now().await;
        assert!(inner.queue.lock().is_empty());
        assert_eq!(since.elapsed(), Duration::ZERO);
        inner.ctl.cancel.cancel();
        let had = [second.await.unwrap(), third.await.unwrap()];
        assert_eq!(had.iter().flatten().count(), 1, "{:?}", had);
    });
    let _ = std::fs::remove_dir_all(&dir);
}

/// The queue of a download's last seconds, for real: a chunk that is taken,
/// and sent back by a thread at the very moment at which the connection
/// that took it finds the queue empty and lies down to wait. With one
/// connection each wake that is missed costs `LOOK_AGAIN`, with many it is
/// for whoever comes first.
#[test]
fn no_wake_is_missed_however_the_moment_falls() {
    const TIMES: u32 = 100_000;
    for conns in [1, 32] {
        let dir = scratch("no-wake-missed");
        let inner = writer(one_chunk(dir.join("data.bin"), b"what the chunk holds"), NO_STAGING);
        inner.progress.limit.store(conns, Ordering::Relaxed);
        let rt = tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_time().build().unwrap();
        let (tx, rx) = crossbeam_channel::unbounded::<u32>();
        let workers: Vec<_> = (0..conns)
            .map(|me| {
                let (inner, tx) = (inner.clone(), tx.clone());
                rt.spawn(async move {
                    while let Some(idx) = next_chunk(&inner, me).await {
                        tx.send(idx).unwrap();
                    }
                })
            })
            .collect();
        for round in 0..TIMES {
            inner.put_back(0, true);
            let idx = rx.recv_timeout(LOOK_AGAIN / 2).unwrap_or_else(|_| panic!("the chunk lay there in round {} with {} connections", round, conns));
            assert_eq!(idx, 0);
            // A little later each time, to meet every moment there is.
            for _ in 0..round % 200 {
                std::hint::spin_loop();
            }
        }
        // The end is told at any moment as well.
        write_chunk(&inner, b"what the chunk holds");
        let began = Instant::now();
        rt.block_on(async {
            for worker in workers {
                worker.await.unwrap();
            }
        });
        assert!(began.elapsed() < LOOK_AGAIN / 2, "{:?}", began.elapsed());
        let _ = std::fs::remove_dir_all(&dir);
    }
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
fn a_rest_does_not_count_as_time_in_which_nothing_arrived() {
    let began = Instant::now();
    let at = |secs: u64| began + Duration::from_secs(secs);
    let secs = Duration::from_secs;
    let mut clock = WorkClock { began, rested: Duration::ZERO, resting_since: None };
    assert_eq!(clock.at(at(10)), secs(10));
    clock.rests(true, at(10));
    assert_eq!(clock.at(at(4000)), secs(10), "it stands still");
    // Held back by the launcher as well: the same rest, going on.
    clock.rests(true, at(4000));
    clock.rests(false, at(5010));
    assert_eq!(clock.at(at(5015)), secs(15));
    clock.rests(false, at(5015));
    clock.rests(true, at(5020));
    clock.rests(false, at(6020));
    assert_eq!(clock.at(at(6021)), secs(21));

    // What a download makes of it: a dead line is told by the time at work.
    let (inner, rt, dir) = turns("rest-clock");
    rt.block_on(async {
        tokio::time::sleep(secs(20)).await;
        assert_eq!(inner.quiet().as_secs(), 20);
        inner.ctl.set_held(true);
        tokio::time::sleep(secs(3600)).await;
        inner.ctl.set_paused(true);
        inner.ctl.set_held(false);
        tokio::time::sleep(secs(3600)).await;
        assert_eq!(inner.quiet().as_secs(), 20);
        inner.ctl.set_paused(false);
        tokio::time::sleep(secs(5)).await;
        assert_eq!(inner.quiet().as_secs(), 25);
        write_chunk(&inner, b"what the chunk holds");
        assert_eq!(inner.quiet().as_secs(), 0);
    });
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_few_refusals_after_a_long_pause_do_not_end_a_download() {
    let (_, rt, dir) = turns("refused-after-pause");
    let inner = writer(chunks_of_one_file(dir.join("data.bin"), b"what each chunk holds", 8), NO_STAGING);
    inner.progress.limit.store(1, Ordering::Relaxed);
    // Eight connections or more fail at once, each chunk a few times.
    let refused = || {
        for i in 0..64 {
            inner.requeue(i % 8, "HTTP 403 Forbidden");
        }
    };
    rt.block_on(async {
        let controller = tokio::spawn(controller(inner.clone()));
        inner.ctl.set_held(true);
        tokio::time::sleep(Duration::from_secs(2 * 3600)).await;
        inner.ctl.set_held(false);
        refused();
        tokio::time::sleep(Duration::from_secs(10)).await;
        assert_eq!(*inner.fatal.lock(), None);
        assert_eq!(*inner.progress.trouble.lock(), None, "nor is anything said of it yet");
        // A server that goes on refusing for a minute of work is still one
        // that says no.
        tokio::time::sleep(Duration::from_secs(55)).await;
        let (why, _) = inner.fatal.lock().clone().expect("the download has failed");
        assert!(why.starts_with("the download server refuses the files: HTTP 403"), "{}", why);
        assert!(inner.ctl.cancel.is_cancelled());
        controller.abort();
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
