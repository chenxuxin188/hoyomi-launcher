//! The launcher's own update: looking for a newer version, and putting it in
//! the place of this one.

use super::*;

/// How it stands with the launcher's own update.
#[derive(Default)]
pub struct OwnUpdate {
    /// What there is to show of it.
    pub state: Mutex<update::State>,
    /// When a newer version was last looked for.
    asked: Mutex<Option<Instant>>,
}

impl Shared {
    /// Whether it is time to look for a new version of the launcher: that
    /// was last done long enough ago, and nothing is being done about one.
    pub(super) fn update_check_due(&self) -> bool {
        let every = debug_watch().unwrap_or(UPDATE_EVERY);
        let due = self.update.asked.lock().is_none_or(|at| at.elapsed() >= every);
        // Not in place of an update that could not be put in place: what is
        // said of it is read when the user comes back to the window, which
        // may be hours after the last look.
        let idle = self.update.state.lock().gives_way_to_a_check();
        due && idle && self.settings.lock().check_updates
    }

    /// Look for a new version of the launcher if that was last done long
    /// enough ago: one that stays open for days still hears of updates.
    pub fn check_update_if_due(self: &Arc<Self>) {
        if self.update_check_due() {
            self.check_update();
        }
    }

    pub fn check_update(self: &Arc<Self>) {
        if !self.begin_update_check() {
            return;
        }
        let me = self.clone();
        self.rt.spawn(async move {
            me.finish_update_check().await;
            // Found while the window is away: told by the tray icon.
            if me.is_away() {
                me.tell_news();
                crate::shell::trim_memory();
            }
        });
    }

    /// Put on show that a new version of the launcher is being looked for.
    /// Returns whether it is to be: not while it is being looked for
    /// already, or downloaded. Whoever is told yes goes on with
    /// `finish_update_check`.
    pub(super) fn begin_update_check(&self) -> bool {
        *self.update.asked.lock() = Some(Instant::now());
        let mut state = self.update.state.lock();
        if matches!(*state, update::State::Checking | update::State::Downloading(..)) {
            return false;
        }
        *state = update::State::Checking;
        true
    }

    /// Look for a new version of the launcher and put on show what was
    /// found. Telling of it while the window is away is left to the caller.
    pub(super) async fn finish_update_check(&self) {
        let next = match update::check().await {
            Ok(Some(release)) => {
                crate::note!("launcher {} is available", release.version);
                update::State::Available(release)
            }
            Ok(None) => update::State::UpToDate,
            Err(e) => {
                crate::note!("could not look for a newer launcher: {:#}", e);
                update::State::Failed(update::Failure { kind: update::trouble_of(&e), detail: format!("{:#}", e), retry: None })
            }
        };
        *self.update.state.lock() = next;
        self.ctx.request_repaint();
    }

    /// Download the available update, replace the exe and restart. Also
    /// the one that could not be put in place a moment ago: again, without
    /// looking for it anew.
    pub fn install_update(self: &Arc<Self>) {
        // Not under a move: see `across_restart`. The button says so.
        if self.across_restart().0 {
            return;
        }
        let release = {
            let mut state = self.update.state.lock();
            let (update::State::Available(release) | update::State::Failed(update::Failure { retry: Some(release), .. })) = &*state else { return };
            let release = release.clone();
            *state = update::State::Downloading(release.clone(), 0.0);
            release
        };
        let me = self.clone();
        self.rt.spawn(async move {
            let shown = std::sync::atomic::AtomicU32::new(0);
            let progress = |fraction: f32| {
                // One UI update per percent is plenty.
                let percent = (fraction * 100.0) as u32;
                if shown.swap(percent, Ordering::Relaxed) != percent {
                    *me.update.state.lock() = update::State::Downloading(release.clone(), fraction);
                    me.ctx.request_repaint();
                }
            };
            crate::note!("updating the launcher to {}", release.version);
            match update::install(&release, progress).await {
                Ok(_) => {
                    crate::note!("updated, starting anew");
                    me.restart()
                }
                Err(e) => {
                    crate::note!("the launcher was not updated: {:#}", e);
                    let next = update::not_installed(release.clone(), &e);
                    // The prompt answered with No: the update is on offer
                    // as before, and why nothing happened is said once.
                    let declined = matches!(next, update::State::Available(_));
                    *me.update.state.lock() = next;
                    if declined {
                        let lang = me.settings.lock().language;
                        me.toast(update::Trouble::Declined.advice(lang));
                    }
                    me.ctx.request_repaint();
                }
            }
        });
    }
}
