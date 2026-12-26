//! Whether a download is to rest or to go on, and for how long it has been
//! at work.

use super::*;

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
    pub(super) wake: Notify,
}

/// Measures how long a download has been at work: stands still while it
/// rests.
pub(super) struct WorkClock {
    pub(super) began: Instant,
    /// All the rests that are over, together.
    pub(super) rested: Duration,
    /// Where it rests now: since when.
    pub(super) resting_since: Option<Instant>,
}

impl WorkClock {
    pub(super) fn at(&self, now: Instant) -> Duration {
        self.resting_since.unwrap_or(now).saturating_duration_since(self.began).saturating_sub(self.rested)
    }

    pub(super) fn rests(&mut self, rests: bool, now: Instant) {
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
pub(super) fn now() -> Instant {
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
    pub(super) fn at_work(&self) -> Duration {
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
