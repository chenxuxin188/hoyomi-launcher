//! The dialogs that open over a page, what the disk has to say of the folder
//! typed into one, and locating a game that is on the disk already.

use super::*;
use std::path::Path;

mod install;
mod moving;
mod packs;

/// What a dialog wants to know of the disk about the folder typed into it.
#[derive(Clone, PartialEq, Debug)]
struct Asked {
    /// The folder, as typed.
    to: String,
    /// In the dialog that moves a game: the folder the game is in.
    from: Option<PathBuf>,
}

/// What the disk said.
#[derive(Clone, Copy, PartialEq, Debug)]
pub(super) struct Answer {
    /// Free space on the drive the folder is on, or would be. Asked where
    /// a game is to be installed, as is the next.
    free: Option<u64>,
    /// The folder, or a folder it would be made in, is there: its drive
    /// or its place on the network is. Never so for a path that starts
    /// nowhere: what that leads to depends on where the launcher happens
    /// to have been started.
    found: bool,
    /// There is something in the folder already, or it is a file. Asked
    /// where a game is to be moved to, as is the next.
    occupied: bool,
    /// What is in the folder is what a move to it that was cut short left
    /// there: it makes way for the next (see `task::left_by_a_move`), and
    /// the folder does not count as occupied.
    left: bool,
    /// Not left by anything: a move is copying into the folder now. Where
    /// a game is to be installed: into it, or into a folder it lies in.
    busy: bool,
    /// The folder lies in the one the game is in, or holds it, or is it;
    /// or that cannot be ruled out.
    overlapping: bool,
}

fn answer(asked: &Asked) -> Answer {
    let to = Path::new(&asked.to);
    match &asked.from {
        None => Answer {
            free: util::disk_free(to),
            found: to.is_absolute() && to.ancestors().any(|p| p.exists()),
            occupied: false,
            left: false,
            // The game being moved is on record where it comes from: the
            // folder it goes to is nobody's as far as the records say.
            busy: task::move_under_way_around(to).is_some(),
            overlapping: false,
        },
        Some(from) => {
            let holds = std::fs::read_dir(to).is_ok_and(|mut d| d.next().is_some());
            let left = holds && task::left_by_a_move(to);
            Answer {
                free: None,
                found: false,
                occupied: to.is_file() || (holds && !left),
                left,
                busy: left && task::being_moved_into(to),
                overlapping: task::overlapping(from, to),
            }
        }
    }
}

/// How long an answer is taken for the state of the disk: the free space
/// goes down while something else is being downloaded, and a folder can be
/// filled from outside the launcher.
const FRESH: Duration = Duration::from_secs(1);
/// How long a look is waited for before another may begin beside it. One
/// takes less than a millisecond on a disk that is there, and half a
/// minute and more at a place on the network that does not answer.
const PATIENCE: Duration = Duration::from_secs(2);
/// The most looks under way at once: those above the first are for what
/// was typed after a look had got stuck. (One more there may be, for a
/// drive that none of them is at: see `Looks::wants`.)
const MOST: usize = 3;
/// How long the last answer stands in for the one on its way in the dialog
/// that moves a game, so that what it says below the field does not go and
/// come back with every letter typed.
const BRIEF: Duration = Duration::from_millis(300);
/// How long the word that a folder is there counts in the install dialog
/// while the disk, asked again, is slow to say so again (see
/// `install_standing`). Longer than a new answer takes on a disk that is
/// merely slow, a share behind a long line: the button there does not go
/// and come back with every look. Short of what a share takes to go to
/// sleep, or a drive to be taken away, between two uses of the dialog.
const RECENT: Duration = Duration::from_secs(5);

/// HOYOMI_DEBUG_SLOW_DISK=<milliseconds>: every look at the disk for a
/// dialog takes that long, as at a place on the network that is slow to
/// answer (UI testing).
fn slow_disk() -> Option<Duration> {
    static SLOW: std::sync::OnceLock<Option<Duration>> = std::sync::OnceLock::new();
    *SLOW.get_or_init(|| Some(Duration::from_millis(std::env::var("HOYOMI_DEBUG_SLOW_DISK").ok()?.parse().ok()?)))
}

#[derive(Default)]
struct Looks {
    /// The answer of the newest look that has ended: its number, what it
    /// was asked, what came of it and when.
    last: Option<(u64, Asked, Answer, Instant)>,
    /// The looks that have not ended: number, question, and when begun.
    under_way: Vec<(u64, Asked, Instant)>,
}

impl Looks {
    /// Whether nothing is to be asked for `asked`: its answer is there and
    /// new enough, or on its way.
    fn settled(&self, asked: &Asked, now: Instant) -> bool {
        let fresh = self.last.as_ref().is_some_and(|(_, of, _, at)| of == asked && now.saturating_duration_since(*at) < FRESH);
        fresh || self.under_way.iter().any(|(_, of, _)| of == asked)
    }

    /// Whether to begin a look for `asked` now.
    fn wants(&self, asked: &Asked, now: Instant) -> bool {
        let since = |at: &Instant| now.saturating_duration_since(*at);
        // One at a time, as long as they come back: every letter typed is
        // another folder, and each look at a place that does not answer
        // is a thread that waits there.
        let room = self.under_way.len() < MOST && self.under_way.iter().all(|(.., began)| since(began) >= PATIENCE);
        // A folder on a drive is not kept waiting by looks at other
        // places: those are stuck at a share whose PC is off or at a
        // drive that is not connected, for as long as Windows waits
        // there, and this drive answers in no time. One such look beside
        // all the others, so that their number still has an end.
        let elsewhere = on_a_drive(&asked.to)
            && self.under_way.len() <= MOST
            && self.under_way.iter().all(|(_, of, _)| !same_root(&of.to, &asked.to));
        !self.settled(asked, now) && (room || elsewhere)
    }

    /// After how long to see again whether a look for `asked` may begin,
    /// where one may not now: when the youngest look under way has been
    /// waited for long enough. `None` where that is not what is in the
    /// way. With the most there may be under way it is the end of one
    /// that is waited for, and that lays the window out by itself.
    fn again_in(&self, asked: &Asked, now: Instant) -> Option<Duration> {
        if self.settled(asked, now) || self.under_way.len() >= MOST {
            return None;
        }
        let youngest = self.under_way.iter().map(|(.., began)| now.saturating_duration_since(*began)).min()?;
        Some(PATIENCE.saturating_sub(youngest)).filter(|wait| !wait.is_zero())
    }

    /// For how long the disk has kept a look waiting that says something
    /// of the last answer about the drive or share of `asked`: the oldest
    /// look out there that began after that answer came, whatever it asks,
    /// or that asks `asked` itself. `None` with none such out.
    ///
    /// A look that was out before the answer came, for another folder, is
    /// stuck at its own place: a folder behind a link to a PC that is off,
    /// one dead branch of a share. The disk has answered since, so it says
    /// nothing against that answer, and were it counted, the answer of a
    /// folder beside it would run out again and again for the half minute
    /// Windows waits there. One that began later and is not back is the
    /// disk no longer answering. And a look for the very folder asked
    /// about is that folder not answering, whenever it began: the word on
    /// a folder beside it does not stand in for it for long.
    fn out_at(&self, asked: &Asked, now: Instant) -> Option<Duration> {
        let answered = self.last.as_ref().map(|(.., at)| *at);
        let since = |began: &Instant| answered.is_none_or(|at| *began >= at);
        let counts = |of: &Asked, began: &Instant| same_root(&of.to, &asked.to) && (since(began) || of == asked);
        self.under_way.iter().filter(|(_, of, began)| counts(of, began)).map(|(.., began)| now.saturating_duration_since(*began)).max()
    }

    /// A look has ended. Its answer is kept unless a later one came first.
    fn ended(&mut self, nr: u64, answer: Answer, now: Instant) {
        if let Some(at) = self.under_way.iter().position(|(n, ..)| *n == nr) {
            let (_, asked, _) = self.under_way.remove(at);
            if self.last.as_ref().is_none_or(|(n, ..)| *n < nr) {
                self.last = Some((nr, asked, answer, now));
            }
        }
    }
}

/// What the move dialog goes by: the answer to what it asks, with `true`;
/// for a moment after the question has changed the answer to the one
/// before, with `false`; else nothing.
fn standing(last: Option<(Asked, Answer)>, asked: &Asked, waited: Duration) -> Option<(Answer, bool)> {
    let (of, answer) = last?;
    if of == *asked {
        Some((answer, true))
    } else if of.from == asked.from && waited < BRIEF {
        Some((answer, false))
    } else {
        None
    }
}

/// What the disk said of the folder a game would be installed to, as far
/// as the install dialog goes by it.
#[derive(Clone, Copy, PartialEq, Debug)]
pub(super) struct Place {
    /// See `Answer::found`.
    pub found: bool,
    /// Free space on its disk, where the disk says.
    pub free: Option<u64>,
    /// A move is copying a game into it, or into a folder it lies in.
    pub busy: bool,
}

/// What the install dialog goes by: the last answer about a folder on the
/// drive or share of the one asked about, which is the same for both but
/// for a folder that is a drive of its own; `None` while the disk has not
/// answered. With it, for how much longer it counts if nothing else
/// happens, where that has an end: the dialog is to be laid out then.
///
/// `last` comes with how old the answer is, and `out` is for how long a
/// look at that drive or share that the answer has to be held against has
/// been out: one begun since, or one for this folder (see `Looks::out_at`). An
/// answer that the folder is there may be as old as the dialog was last
/// open, and a share that has gone to sleep since, or a drive that was
/// taken away, keeps the next look waiting for half a minute: the button
/// is not to be offered on the word of an hour ago meanwhile. So such an
/// answer counts while it is new (`RECENT`), or while every look at the
/// place comes back within a moment (`BRIEF`), as on a disk that is there
/// it does; else there is none. An answer that nothing is there stays,
/// look or no look: nothing is begun on it, and it is put right the moment
/// the disk says otherwise. That a move is copying into the folder is said
/// of that very folder only.
fn install_standing(last: Option<(Asked, Answer, Duration)>, asked: &Asked, out: Option<Duration>) -> Option<(Place, Option<Duration>)> {
    let (of, answer, age) = last?;
    if of.from.is_some() || !same_root(&of.to, &asked.to) {
        return None;
    }
    let place = Place { found: answer.found, free: answer.free, busy: of == *asked && answer.busy };
    let Some(out) = out.filter(|_| answer.found) else {
        return Some((place, None));
    };
    let left = BRIEF.saturating_sub(out).max(RECENT.saturating_sub(age));
    (!left.is_zero()).then_some((place, Some(left)))
}

/// Whether two folders, as typed, are on one drive or one share.
fn same_root(a: &str, b: &str) -> bool {
    let root = |p: &str| match Path::new(p).components().next() {
        Some(std::path::Component::Prefix(prefix)) => Some(prefix.as_os_str().to_ascii_lowercase()),
        _ => None,
    };
    root(a).is_some_and(|ra| Some(ra) == root(b))
}

/// Whether a folder, as typed, begins with the letter of a drive.
fn on_a_drive(folder: &str) -> bool {
    use std::path::{Component, Prefix};
    matches!(Path::new(folder).components().next(), Some(Component::Prefix(prefix)) if matches!(prefix.kind(), Prefix::Disk(_)))
}

/// The disk, asked about the folder typed into a dialog: how much room
/// there is, whether something is in it. Asked behind the interface, on a
/// thread of its own, and the dialog goes by the last answer meanwhile. A
/// folder on a share whose PC is off, on a mapped drive that is not
/// connected or on a disk that has to spin up keeps whoever asks waiting
/// for seconds, up to half a minute and more, and the dialogs used to ask
/// while being laid out: on every letter typed and every move of the
/// mouse, with the window standing still for as long each time.
/// (Not on the threads of the runtime that are for waiting: there are
/// eight, and a download writes its files on them.)
#[derive(Default)]
pub(super) struct Probe {
    /// What is being asked, and since when it is that.
    asking: Option<(Asked, Instant)>,
    /// How many looks have been begun.
    begun: u64,
    looks: Arc<Mutex<Looks>>,
}

impl Probe {
    /// The last answer there is, what it was to and how old it is, having
    /// begun a look for `asked` if one is wanted; and for how long a look
    /// at the drive or share of `asked` has been out, if one is that the
    /// answer is to be held against (see `Looks::out_at`). The
    /// window is laid out again when a look ends, and when one that could
    /// not begin yet may.
    fn look(&mut self, ctx: &egui::Context, ui: &app::UiHandle, asked: &Asked) -> (Option<(Asked, Answer, Duration)>, Option<Duration>) {
        let now = Instant::now();
        if self.asking.as_ref().is_none_or(|(of, _)| of != asked) {
            self.asking = Some((asked.clone(), now));
        }
        let mut looks = self.looks.lock();
        if looks.wants(asked, now) {
            self.begun += 1;
            let nr = self.begun;
            looks.under_way.push((nr, asked.clone(), now));
            let (all, ui, asked) = (self.looks.clone(), ui.clone(), asked.clone());
            let begun = std::thread::Builder::new().name("folder".into()).spawn(move || {
                if let Some(wait) = slow_disk() {
                    std::thread::sleep(wait);
                }
                let answer = answer(&asked);
                all.lock().ended(nr, answer, Instant::now());
                ui.request_repaint();
            });
            if begun.is_err() {
                looks.under_way.retain(|(n, ..)| *n != nr);
            }
        } else if let Some(wait) = looks.again_in(asked, now) {
            // Nothing else may lay the window out by then: the folder was
            // pasted or chosen, and the mouse is not moved.
            ctx.request_repaint_after(wait);
        }
        let last = looks.last.as_ref().map(|(_, of, answer, at)| (of.clone(), *answer, now.saturating_duration_since(*at)));
        (last, looks.out_at(asked, now))
    }

    /// Of the folder a game would be installed to: whether it leads
    /// somewhere, the free space on its disk and whether a move is at
    /// work there. `None` while the disk has not answered. What it said
    /// of another folder on the same drive stands in until this folder's
    /// answer is there, and an answer that the folder is there counts only
    /// for as long as the disk stands by it: see `install_standing`.
    pub(super) fn of_install(&mut self, ctx: &egui::Context, ui: &app::UiHandle, to: &str) -> Option<Place> {
        let asked = Asked { to: to.trim().to_string(), from: None };
        let (last, out) = self.look(ctx, ui, &asked);
        let standing = install_standing(last, &asked, out);
        // Nothing else may lay the dialog out when its moment comes: the
        // folder was pasted or chosen, or the dialog opened on it, and the
        // mouse is not moved.
        let again = match standing {
            // An answer that counts for so long, unless the disk says so again.
            Some((_, left)) => left,
            // None: the dialog says that it is waiting once it has been
            // for a moment (see `kept_waiting`).
            None => Some(BRIEF.saturating_sub(self.asking.as_ref().map_or(Duration::ZERO, |(_, since)| since.elapsed()))),
        };
        if let Some(wait) = again.filter(|wait| !wait.is_zero()) {
            ctx.request_repaint_after(wait);
        }
        standing.map(|(place, _)| place)
    }

    /// What stands in the way of moving a game from `from` to `to`, with
    /// whether that is the disk's word on this very folder (see
    /// `standing`). `None`: not known yet.
    pub(super) fn of_move(&mut self, ctx: &egui::Context, ui: &app::UiHandle, to: &str, from: &Path) -> Option<(Answer, bool)> {
        let asked = Asked { to: to.trim().to_string(), from: Some(from.to_path_buf()) };
        let last = self.look(ctx, ui, &asked).0.map(|(of, answer, _)| (of, answer));
        let waited = self.asking.as_ref().map_or(Duration::ZERO, |(_, since)| since.elapsed());
        let standing = standing(last, &asked, waited);
        if standing.is_none_or(|(_, exact)| !exact) && waited < BRIEF {
            // The answer before stands in no longer than that, answer or
            // none, and from then on the dialog says that it is waiting.
            ctx.request_repaint_after(BRIEF - waited);
        }
        standing
    }

    /// Whether what is being asked has been so for more than a moment: a
    /// dialog that has no answer by then says that it is waiting for one,
    /// and does not say so with every letter typed.
    pub(super) fn kept_waiting(&self) -> bool {
        self.asking.as_ref().is_some_and(|(_, since)| since.elapsed() >= BRIEF)
    }
}

impl LauncherApp {
    pub(super) fn locate_existing(&mut self, entry: &Arc<GameEntry>) {
        let Some(dir) = shell::pick_folder(self.hwnd) else {
            return;
        };
        let exe = entry
            .config
            .as_ref()
            .map(|c| c.exe_file_name.clone())
            .unwrap_or_default();
        if exe.is_empty() || !dir.join(&exe).is_file() {
            self.shared.toast(i18n::tr1(
                self.lang,
                Text::FolderDoesNotContain,
                &exe,
            ));
            return;
        }
        // Not the folder another game, or this one on another server, is
        // on record in: each would take the other's files for its own.
        if let Some(why) = self.shared.folder_refused(entry, &dir) {
            self.shared.toast(why);
            return;
        }
        // With no packs ticked for the game before, those that are in the
        // folder: another would be fetched, gigabytes that nobody asked for,
        // and the ones that are there would be left as they are by every
        // update. The pack of the launcher's language only where none is
        // recognised. Looked for before the settings are taken, which the
        // tasks want as well; a few looks, on the disk just chosen on.
        let offered = entry.branch.as_ref().and_then(|b| b.main.as_ref()).map(task::audio_languages).unwrap_or_default();
        let found = packs::packs_in(&dir, &exe, &offered);
        crate::note!("{} ({}) is located in {}, with the voice packs {:?}", entry.game.biz, entry.game.id, dir.display(), found);
        {
            let mut s = self.shared.settings.lock();
            let gs = s.game(&entry.game.id);
            gs.install_path = Some(dir);
            if gs.audio_langs.is_empty() {
                gs.audio_langs = match found.is_empty() {
                    true => vec![self.lang.voice_code(entry.region()).to_string()],
                    false => found,
                };
            }
        }
        self.shared.settings_changed();
        self.shared.refresh_install_at_once(&entry.game.id, entry.config.as_ref());
        // A folder this launcher installed into (one that was moved, or
        // is found again) needs no taking over.
        let known = self.shared.installs.lock().get(&entry.game.id).is_some_and(|i| i.state.is_some());
        self.shared.toast(if known {
            self.t(Text::GameFolderLocated)
        } else {
            self.t(
                Text::LocatedClickVerifyImportFinish,
            )
        });
    }

    /// Lay out the dialog that is open, if one is.
    pub(super) fn dialogs(&mut self, ctx: &egui::Context, gfx: &mut Gfx) {
        // Whether a field is being typed in, as this frame begins: see `dialog_actions`.
        let typing = ctx.memory(|m| m.focused().is_some());
        ctx.data_mut(|d| d.insert_temp(egui::Id::new(TYPING), typing));
        // Each hands itself back for as long as it stays open.
        let stays = match self.dialog.take() {
            None => None,
            Some(Dialog::Install(d)) => self.install_dialog(ctx, d),
            Some(Dialog::Move(entry, to)) => self.move_dialog(ctx, entry, to),
            Some(Dialog::Uninstall(entry)) => self.uninstall_dialog(ctx, entry),
            Some(Dialog::Resume(entry, kind, other)) => self.resume_dialog(ctx, entry, kind, other),
            Some(Dialog::UninstallLauncher) => self.uninstall_launcher_dialog(ctx, gfx),
        };
        // One that has closed may have opened another, or itself again.
        if stays.is_some() {
            self.dialog = stays;
        }
    }

    /// Whether a game is to be uninstalled, or an unfinished install of it given up.
    fn uninstall_dialog(&mut self, ctx: &egui::Context, entry: Arc<GameEntry>) -> Option<Dialog> {
        let path = self
            .shared
            .installs
            .lock()
            .get(&entry.game.id)
            .map(|i| i.path.to_string_lossy().to_string())
            .unwrap_or_default();
        // An install that never finished is given up, not uninstalled.
        let unfinished = self.shared.installs.lock().get(&entry.game.id).is_some_and(|i| i.never_finished());
        let (heading, question) = if unfinished {
            (self.t(Text::DiscardInstall), Text::DiscardUnfinishedInstall)
        } else {
            (self.t(Text::ConfirmUninstall), Text::UninstallNamedQuestion)
        };
        let modal = dialog("uninstall", ctx, 480.0, |ui| {
            ui.heading(heading);
            ui.separator();
            dialog_body(ui, |ui| {
                ui.label(
                    RichText::new(i18n::tr1(
                        self.lang,
                        question,
                        &format!("{} · {}", entry.game.display.name, entry.server_name(self.lang)),
                    ))
                    .size(17.0)
                    .strong(),
                );
                ui.add(egui::Label::new(RichText::new(&path).monospace().color(MUTED)).wrap());
                ui.add_space(6.0);
                ui.label(RichText::new(self.t(
                    Text::AllGameFilesInstalledLauncher,
                )).color(DANGER));
            });
            dialog_actions(
                ui,
                if unfinished { self.t(Text::DiscardIt) } else { self.t(Text::Uninstall) },
                self.t(Text::Cancel),
                DANGER,
                true,
            )
        });
        let (yes, cancel) = modal.inner;
        if yes {
            self.shared.uninstall(&entry);
        }
        (!yes && !cancel && !modal.should_close()).then_some(Dialog::Uninstall(entry))
    }

    /// Whether to go on with the unfinished install of a game that is
    /// installed on the server named `other`.
    fn resume_dialog(&mut self, ctx: &egui::Context, entry: Arc<GameEntry>, kind: TaskKind, other: String) -> Option<Dialog> {
        let modal = dialog("resume", ctx, 480.0, |ui| {
            ui.heading(self.t(Text::ResumeDownload));
            ui.separator();
            dialog_body(ui, |ui| {
                ui.label(
                    RichText::new(format!("{} · {}", entry.game.display.name, entry.server_name(self.lang)))
                        .size(17.0)
                        .strong(),
                );
                ui.add_space(6.0);
                ui.label(i18n::tr1(
                    self.lang,
                    Text::GameInstalledPlayedUnfinishedHere,
                    &other,
                ));
                ui.add_space(6.0);
                ui.label(
                    RichText::new(self.t(
                        Text::GoingCopiesFilesBothInstalled,
                    ))
                    .color(MUTED),
                );
            });
            dialog_actions(ui, self.t(Text::ResumeDownload), self.t(Text::Cancel), ACCENT, true)
        });
        let (yes, cancel) = modal.inner;
        if yes {
            self.shared.start_task(&entry, kind);
        }
        (!yes && !cancel && !modal.should_close()).then_some(Dialog::Resume(entry, kind, other))
    }

    /// Whether the launcher itself is to be uninstalled.
    fn uninstall_launcher_dialog(&mut self, ctx: &egui::Context, gfx: &mut Gfx) -> Option<Dialog> {
        let modal = dialog("self_uninstall", ctx, 480.0, |ui| {
            ui.heading(self.t(Text::UninstallLauncher));
            ui.separator();
            dialog_body(ui, |ui| {
                ui.label(self.t(
                    Text::LauncherShortcutsRemovedExits,
                ));
                ui.label(
                    RichText::new(self.t(
                        Text::InstalledGamesLauncherSettingsKept,
                    ))
                    .color(MUTED),
                );
            });
            dialog_actions(ui, self.t(Text::Uninstall), self.t(Text::Cancel), DANGER, true)
        });
        let (yes, cancel) = modal.inner;
        if yes {
            self.uninstall_launcher(gfx);
        }
        (!yes && !cancel && !modal.should_close()).then_some(Dialog::UninstallLauncher)
    }

    /// Uninstall the launcher and exit, or say why it was not uninstalled.
    pub(super) fn uninstall_launcher(&mut self, gfx: &mut Gfx) {
        // The cache goes with the launcher, and what is on show is out of
        // it: the video has its file open, so it is let go of first. If
        // nothing is uninstalled after all, video and pictures are back
        // with the next layout.
        self.stop_video(gfx);
        self.tex.clear();
        match setup::uninstall() {
            Ok(()) => {
                crate::note!("the launcher was uninstalled from its window");
                tray::remove();
                self.shared.shutdown(Duration::from_secs(3));
                // Once more, for what was still being written to it.
                setup::remove_cache();
                std::process::exit(0);
            }
            Err(e) => self.shared.toast(setup::why_not_removed(self.lang, &e)),
        }
    }
}

#[cfg(test)]
mod tests;
