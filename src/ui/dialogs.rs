//! Installing a game: where it goes, the install dialog, and the other
//! dialogs that open over a page.

use super::*;
use std::path::Path;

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

/// Why no install can be begun in the folder typed in.
#[derive(Clone, Copy, PartialEq, Debug)]
enum Unfit {
    /// Not a whole path.
    NotWhole,
    /// A whole path on a drive, or in a place, that is not there.
    NotFound,
    /// A move is copying a game into the folder, or into one it lies in.
    Busy,
}

/// What the install dialog makes of the folder typed in: why no install
/// can be begun there, if none can, and by how many bytes its disk may
/// fall short. `busy`: a move is at work there (see `Place::busy`).
/// `installed`: the size of what is to be installed, once
/// known. Short is said, and no more than said: the size is that of the
/// whole game, of which a folder may hold a part already, and a task finds
/// out for itself what it needs (`failure::no_space`). A disk that does
/// not say how much room it has is no reason to refuse either.
fn install_check(absolute: bool, found: bool, busy: bool, free: Option<u64>, installed: Option<u64>) -> (Option<Unfit>, Option<u64>) {
    let unfit = match (absolute, found, busy) {
        (false, ..) => Some(Unfit::NotWhole),
        (true, false, _) => Some(Unfit::NotFound),
        (true, true, true) => Some(Unfit::Busy),
        (true, true, false) => None,
    };
    let short = match (unfit, free, installed) {
        (None, Some(free), Some(installed)) => (installed + crate::failure::SPARE_BYTES).checked_sub(free).filter(|short| *short > 0),
        _ => None,
    };
    (unfit, short)
}

impl LauncherApp {
    /// `<install root>\<game>\<server>`.
    pub(super) fn default_install_path(&self, entry: &GameEntry) -> PathBuf {
        let root = self.shared.settings.lock().install_root();
        root.join(entry.folder())
    }

    pub(super) fn open_install_dialog(&mut self, entry: &Arc<GameEntry>) {
        let recorded = self.shared.installs.lock().get(&entry.game.id).cloned();
        // Never over a game on record in a folder that cannot be reached:
        // to confirm would put another folder on record in its place.
        if recorded.as_ref().is_some_and(|i| !i.reachable()) {
            return;
        }
        // A folder chosen before, in which nothing has been put yet, is
        // proposed again.
        let chosen = recorded.filter(|i| i.holds_nothing()).map(|i| i.path.clone());
        // The voice packs ticked to begin with: those ticked for this game
        // before (on its page, or for an install of it since removed), and
        // the voice-over of the launcher's language where there are none (see
        // `Lang::voice_code`). Looked up only:
        // opening the dialog puts nothing on record for the game.
        let default_lang = self.lang.voice_code(entry.region());
        let ticked = self.shared.settings.lock().games.get(&entry.game.id).map(|g| g.audio_langs.clone()).unwrap_or_default();
        let offered = entry.branch.as_ref().and_then(|b| b.main.as_ref()).map(task::audio_languages).unwrap_or_default();
        let mut langs = proposed_packs(offered, &ticked, default_lang);
        // Game language: what the game is set to already, else the
        // launcher's language for text and the default voice pack for voice.
        let (text_choices, mut voice_choices) = gamecfg::languages(&entry.game.biz);
        if !langs.is_empty() {
            // Only voice languages this game has a pack for.
            voice_choices.retain(|c| langs.iter().any(|(l, _)| l == c));
        }
        let (now_text, now_voice) = gamecfg::current_language(&entry.settings());
        let ui_lang = self.lang.code();
        let text_lang = now_text.or_else(|| text_choices.iter().copied().find(|c| *c == ui_lang));
        let voice_lang = now_voice
            .filter(|c| voice_choices.contains(c))
            .or_else(|| voice_choices.iter().copied().find(|c| *c == default_lang));
        // Ticks made before stand as they were made: the voice language
        // follows the packs then, as it does when one is unticked here.
        let as_before = langs.iter().any(|(l, _)| ticked.contains(l));
        if let Some(voice) = voice_lang.filter(|_| !as_before) {
            for (code, on) in &mut langs {
                *on |= code == voice;
            }
        }
        let sizes = Arc::new(Mutex::new(None));
        self.shared.fetch_sizes(entry, sizes.clone());
        let elsewhere = self.shared.installed_elsewhere(entry).into_iter().next().map(|(other, _)| other);
        self.install_dialog = Some(InstallDialog {
            entry: entry.clone(),
            path: chosen.unwrap_or_else(|| self.default_install_path(entry)).to_string_lossy().to_string(),
            langs,
            sizes,
            reuse_from: elsewhere.as_ref().map(|other| other.server_name(self.lang)),
            convert_from: elsewhere.filter(|_| crate::convert::offered(entry.key())),
            convert: false,
            text_choices,
            voice_choices,
            text_lang,
            voice_lang,
        });
    }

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

    /// Begin the install the dialog `d` was confirmed for.
    pub(super) fn confirm_install(&mut self, d: InstallDialog) {
        // Not a second install: the one that is there is made into this.
        if let Some(other) = d.convert_from.as_ref().filter(|_| d.convert) {
            self.shared.convert_game(&d.entry, other);
            return;
        }
        let path = PathBuf::from(d.path.trim());
        // Not into a folder another game is on record in, nor into one
        // inside it: said, with the dialog back for another to be chosen.
        if let Some(why) = self.shared.folder_refused(&d.entry, &path) {
            self.shared.toast(why);
            self.install_dialog = Some(d);
            return;
        }
        // The folder goes on record as the install begins in it, in one
        // step: see `Shared::start_install`.
        self.shared.start_install(&d.entry, |gs| {
            gs.install_path = Some(path);
            gs.audio_langs = d.langs.iter().filter(|(_, on)| *on).map(|(c, _)| c.clone()).collect();
            gs.pending_text_lang = d.text_lang.map(String::from);
            gs.pending_voice_lang = d.voice_lang.map(String::from);
        });
        // Goes through at once if the game has run on this PC before.
        self.shared.apply_pending_language(&d.entry);
        // With the install on show: its folder, which is yet to be made,
        // is then not taken for one that has gone missing.
        self.shared.refresh_install_at_once(&d.entry.game.id, d.entry.config.as_ref());
    }

    pub(super) fn dialogs(&mut self, ctx: &egui::Context, gfx: &mut Gfx) {
        // ---- install
        // Whether a field is being typed in, as this frame begins: see `dialog_actions`.
        let typing = ctx.memory(|m| m.focused().is_some());
        ctx.data_mut(|d| d.insert_temp(egui::Id::new(TYPING), typing));
        let mut close = false;
        let mut start = false;
        let mut retry_sizes = false;
        let hwnd = self.hwnd;
        if let Some(d) = &mut self.install_dialog {
            let lang = self.lang;
            let t = |text: Text| i18n::tr(lang, text);
            let modal = dialog("install", ctx, 640.0, |ui| {
                ui.add(
                    egui::Label::new(
                        // Which of the game's servers, too: each is an install of its own.
                        RichText::new(i18n::tr1(
                            lang,
                            Text::InstallNamed,
                            &format!("{} · {}", d.entry.game.display.name, d.entry.server_name(lang)),
                        ))
                            .heading()
                            .strong(),
                    )
                    .truncate(),
                );
                ui.separator();
                let mut unfit = None;
                // The disk has not said yet whether the folder leads
                // anywhere: nothing is begun before it has.
                let mut checking = false;
                dialog_body(ui, |ui| {
                    if let Some(other) = &d.convert_from {
                        let ask = i18n::tr1(lang, Text::DoNotInstallAgainConvert, &other.server_name(lang));
                        // New, and tried on one of the three games only.
                        let beta = t(Text::Beta);
                        // A bracket of the Latin kind stands apart from the word before it.
                        let gap = if beta.starts_with('(') { " " } else { "" };
                        ui.checkbox(&mut d.convert, format!("{}{}{}", ask, gap, beta)).on_hover_cursor(HAND);
                        ui.add_space(6.0);
                    }
                    if d.convert {
                        // Nothing else to choose: the folder and the voice
                        // packs are those of the install that is there.
                        ui.label(
                            RichText::new(t(
                                Text::OnlyFilesDifferBetweenTwo,
                            ))
                            .color(MUTED),
                        );
                        return;
                    }
                    if let Some(other) = &d.reuse_from {
                        ui.label(
                            RichText::new(i18n::tr1(
                                lang,
                                Text::GameInstalledFilesBothCopied,
                                other,
                            ))
                            .color(ACCENT),
                        );
                        ui.add_space(6.0);
                    }
                    ui.label(t(Text::InstallLocation));
                    ui.horizontal(|ui| {
                        let browse = t(Text::Browse);
                        let button = button_width(ui, browse, 112.0);
                        let field = ui.available_width() - ui.spacing().item_spacing.x - button;
                        ui.add_sized(
                            [field, 36.0],
                            egui::TextEdit::singleline(&mut d.path).vertical_align(Align::Center),
                        )
                        .on_hover_cursor(HAND)
                        .on_hover_text(&d.path);
                        if ui
                            .add_sized([button, 36.0], egui::Button::new(browse))
                            .clicked()
                        {
                            if let Some(dir) = shell::pick_folder(hwnd) {
                                let sub = d.entry.folder();
                                // Never install straight into a folder that already has other things in it.
                                let target = if dir.ends_with(&sub) { dir } else { dir.join(sub) };
                                d.path = target.to_string_lossy().to_string();
                            }
                        }
                    });
                    // What the disk says of the folder as it now reads. It
                    // is asked behind the interface (see `Probe`): a drive
                    // that has dropped off the network takes its time to
                    // say that it is not there. And never for a path that
                    // starts nowhere.
                    let typed = d.path.trim();
                    let absolute = std::path::Path::new(typed).is_absolute();
                    let said = if absolute { self.probe.of_install(ui.ctx(), &self.shared.ctx, typed) } else { None };
                    checking = absolute && said.is_none();
                    // Until the disk has answered, nothing is said against
                    // the folder, and the button waits.
                    let Place { found, free, busy } = said.unwrap_or(Place { found: true, free: None, busy: false });
                    // Said here rather than by a task that fails a moment
                    // after it was started, in the words of Windows.
                    unfit = install_check(absolute, found, busy, free, None).0;
                    if let Some(why) = unfit {
                        let why = match why {
                            Unfit::NotWhole => t(Text::EnterFullPath),
                            Unfit::NotFound => t(Text::DriveLocationNotFound),
                            // The game being moved is not on record there
                            // yet: a task says no as well (`task::run_task`).
                            Unfit::Busy => t(Text::AnotherMoveCopyingFilesInto),
                        };
                        ui.label(RichText::new(why).small().color(DANGER));
                    } else if checking && self.probe.kept_waiting() {
                        ui.label(RichText::new(t(Text::CheckingFolder)).small().color(MUTED));
                    }

                    let asked = d.sizes.lock().clone();
                    let sizes = asked.as_ref().and_then(|a| a.as_ref().ok());
                    if !d.langs.is_empty() {
                        ui.add_space(4.0);
                        ui.label(t(Text::VoiceOverPacks));
                        egui::Grid::new("voice_packs")
                            .num_columns(2)
                            .min_col_width(270.0)
                            .spacing([12.0, 4.0])
                            .show(ui, |ui| {
                                for (i, (code, on)) in d.langs.iter_mut().enumerate() {
                                    let size = sizes.map_or(0, |s| pack_size(s, code));
                                    let label = if size > 0 {
                                        format!("{} ({})", lang_name(code, lang), fmt_bytes(size))
                                    } else {
                                        lang_name(code, lang).to_string()
                                    };
                                    ui.checkbox(on, label).on_hover_cursor(HAND);
                                    if i % 2 == 1 {
                                        ui.end_row();
                                    }
                                }
                            });
                    }

                    if !d.text_choices.is_empty() || !d.voice_choices.is_empty() {
                        // The voice language follows the packs: it cannot be
                        // one whose pack is not being installed.
                        if let Some(voice) = d.voice_lang {
                            if d.langs.iter().any(|(code, on)| code == voice && !*on) {
                                d.voice_lang = d
                                    .voice_choices
                                    .iter()
                                    .copied()
                                    .find(|v| d.langs.iter().any(|(code, on)| *on && code == v));
                            }
                        }
                        ui.add_space(4.0);
                        ui.label(t(Text::GameLanguage));
                        let keep = t(Text::GameDefault);
                        let mut voice_picked = None;
                        ui.horizontal(|ui| {
                            let rows = [
                                (t(Text::WrittenLanguage), &d.text_choices, &mut d.text_lang, false),
                                (t(Text::SpokenLanguage), &d.voice_choices, &mut d.voice_lang, true),
                            ];
                            for (label, choices, value, is_voice) in rows {
                                if choices.is_empty() {
                                    continue;
                                }
                                ui.label(label);
                                let before = *value;
                                egui::ComboBox::from_id_salt(("install_lang", is_voice))
                                    .width(170.0)
                                    .selected_text(value.map_or(keep, |c| gamecfg::language_name(c, lang)))
                                    .show_ui(ui, |ui| {
                                        ui.selectable_value(value, None, keep).on_hover_cursor(HAND);
                                        for code in choices {
                                            ui.selectable_value(value, Some(*code), gamecfg::language_name(code, lang))
                                                .on_hover_cursor(HAND);
                                        }
                                    })
                                    .response
                                    .on_hover_cursor(HAND);
                                if is_voice && *value != before {
                                    voice_picked = *value;
                                }
                                ui.add_space(12.0);
                            }
                        });
                        if let Some(voice) = voice_picked {
                            // Its pack has to be installed too.
                            for (code, on) in &mut d.langs {
                                *on |= code == voice;
                            }
                        }
                        ui.label(
                            RichText::new(t(
                                Text::WrittenGameOwnSettingsGame,
                            ))
                            .small()
                            .color(MUTED),
                        );
                    }

                    ui.add_space(4.0);
                    let is_lang = |f: &str| {
                        ["zh-cn", "en-us", "ja-jp", "ko-kr"]
                            .iter()
                            .any(|l| f == *l || f.starts_with(&format!("{}-", l)))
                    };
                    match &asked {
                        Some(Err(why)) => {
                            // Installing does not need the sizes; knowing
                            // whether the disk has room for it does.
                            ui.add(
                                egui::Label::new(
                                    RichText::new(format!("{} {}", t(Text::CouldNotQuerySize), why))
                                        .small()
                                        .color(DANGER),
                                )
                                .wrap(),
                            );
                            if ui.button(t(Text::Retry)).clicked() {
                                retry_sizes = true;
                            }
                        }
                        Some(Ok(s)) => {
                            let picked = |p: &&PackageSize| {
                                !is_lang(&p.field)
                                    || d.langs.iter().any(|(c, on)| {
                                        *on && (p.field == *c || p.field.starts_with(&format!("{}-", c)))
                                    })
                            };
                            let dl: u64 = s.iter().filter(picked).map(|p| p.download).sum();
                            let inst: u64 = s.iter().filter(picked).map(|p| p.installed).sum();
                            let short = install_check(absolute, found, busy, free, Some(inst)).1;
                            egui::Frame::new()
                                .fill(Color32::from_black_alpha(60))
                                .corner_radius(10)
                                .inner_margin(14)
                                .show(ui, |ui| {
                                    ui.columns(3, |cols| {
                                        let stats = [
                                            // Less than that where files are copied
                                            // from another server: how much less is
                                            // known only once they are compared.
                                            (
                                                if d.reuse_from.is_some() { t(Text::DownloadMost) } else { t(Text::Download) },
                                                Some(dl),
                                                ACCENT_DIM,
                                            ),
                                            (t(Text::InstalledSize), Some(inst), Color32::WHITE),
                                            (
                                                t(Text::FreeSpace),
                                                free,
                                                if short.is_some() { DANGER } else { Color32::WHITE },
                                            ),
                                        ];
                                        for (col, (name, bytes, color)) in cols.iter_mut().zip(stats) {
                                            col.label(RichText::new(name).small().color(MUTED));
                                            col.label(
                                                RichText::new(
                                                    bytes.map(fmt_bytes).unwrap_or_else(|| "—".into()),
                                                )
                                                .size(17.0)
                                                .color(color),
                                            );
                                        }
                                    });
                                });
                            // What the red figure means. The install can
                            // still be begun: see `install_check`.
                            if let Some(short) = short {
                                let text = i18n::tr1(lang, Text::DriveMayShortRoomNeeded, &fmt_bytes(short));
                                ui.label(RichText::new(text).small().color(DANGER));
                            }
                        }
                        None => {
                            ui.horizontal(|ui| {
                                ui.spinner();
                                ui.label(t(Text::QueryingSize));
                            });
                        }
                    }
                });
                (start, close) = dialog_actions(
                    ui,
                    if d.convert { t(Text::Convert) } else { t(Text::StartInstall) },
                    t(Text::Cancel),
                    ACCENT,
                    // A whole path: one that starts nowhere would be taken
                    // from wherever the launcher happens to have been
                    // started. And one that leads somewhere, as far as the
                    // disk has said. A conversion goes nowhere new.
                    d.convert || (unfit.is_none() && !checking),
                );
            });
            close |= modal.should_close();
        }
        if retry_sizes {
            if let Some(d) = &self.install_dialog {
                self.shared.fetch_sizes(&d.entry, d.sizes.clone());
            }
        }
        if start {
            if let Some(d) = self.install_dialog.take() {
                self.confirm_install(d);
            }
        } else if close {
            self.install_dialog = None;
        }

        // ---- move an installed game
        let mut close = false;
        let mut go: Option<(Arc<GameEntry>, PathBuf)> = None;
        if let Some((entry, path)) = &mut self.move_dialog {
            let lang = self.lang;
            let t = |text: Text| i18n::tr(lang, text);
            let info = self.shared.installs.lock().get(&entry.game.id).cloned();
            let from = info.map(|i| i.path.clone()).unwrap_or_default();
            let modal = dialog("move_game", ctx, 640.0, |ui| {
                ui.add(
                    egui::Label::new(
                        RichText::new(i18n::tr1(lang, Text::MoveNamed, &entry.game.display.name))
                            .heading()
                            .strong(),
                    )
                    .truncate(),
                );
                ui.separator();
                let mut problem = None;
                dialog_body(ui, |ui| {
                    path_label(ui, t(Text::CurrentLocation), &from);
                    ui.add_space(4.0);
                    ui.label(t(Text::NewLocation));
                    ui.horizontal(|ui| {
                        let browse = t(Text::Browse);
                        let button = button_width(ui, browse, 112.0);
                        let field = ui.available_width() - ui.spacing().item_spacing.x - button;
                        ui.add_sized(
                            [field, 36.0],
                            egui::TextEdit::singleline(path).vertical_align(Align::Center),
                        )
                        .on_hover_text(path.as_str());
                        if ui
                            .add_sized([button, 36.0], egui::Button::new(browse))
                            .clicked()
                        {
                            if let Some(dir) = shell::pick_folder(hwnd) {
                                let sub = entry.folder();
                                // Never move straight into a folder that already has other things in it.
                                let target = if dir.ends_with(&sub) { dir } else { dir.join(sub) };
                                *path = target.to_string_lossy().to_string();
                            }
                        }
                    });
                    let to = PathBuf::from(path.trim());
                    // Whether a move to this folder was cut short: what it
                    // left there makes way for this one.
                    let mut left = false;
                    let mut checking = false;
                    problem = if path.trim().is_empty() || to == from {
                        Some("")
                    } else if !to.is_absolute() {
                        Some(t(Text::EnterFullPath))
                    } else {
                        // The disk is asked behind the interface, and the
                        // button waits for its word on this folder.
                        // (`task::run_move` looks again as it begins.)
                        match self.probe.of_move(ui.ctx(), &self.shared.ctx, path, &from) {
                            Some((found, _)) if found.overlapping => {
                                Some(t(Text::NewFolderCannotInsideCurrent))
                            }
                            Some((found, _)) if found.occupied => Some(t(Text::FolderAlreadyExistsNotEmpty)),
                            // Not left by anything: a move is at work in it now.
                            Some((found, _)) if found.busy => Some(t(Text::AnotherMoveCopyingFilesInto)),
                            Some((found, true)) => {
                                left = found.left;
                                None
                            }
                            _ => {
                                checking = self.probe.kept_waiting();
                                Some("")
                            }
                        }
                    };
                    match problem {
                        // Why the button is off, where the disk is long
                        // in answering: a place on the network that is
                        // not there keeps it so for half a minute.
                        Some("") if checking => {
                            ui.label(RichText::new(t(Text::CheckingFolder)).small().color(MUTED));
                        }
                        Some("") => {}
                        Some(p) => {
                            ui.label(RichText::new(p).small().color(DANGER));
                        }
                        None if left => {
                            ui.label(
                                RichText::new(t(
                                    Text::FolderHoldsMoveNotFinished,
                                ))
                                .small()
                                .color(MUTED),
                            );
                        }
                        None => {}
                    }
                    let same_drive = to.components().next() == from.components().next();
                    ui.label(
                        RichText::new(if same_drive {
                            t(
                                Text::SameDriveMoveAlmostInstant,
                            )
                        } else {
                            t(
                                Text::AnotherDriveEveryFileCopied,
                            )
                        })
                        .small()
                        .color(MUTED),
                    );
                });
                dialog_actions(ui, t(Text::Move), t(Text::Cancel), ACCENT, problem.is_none())
            });
            let (yes, cancel) = modal.inner;
            if yes {
                let to = PathBuf::from(path.trim());
                // Not into the folder of another game, nor into one inside
                // it: said, with the dialog left open for another.
                match self.shared.folder_refused(entry, &to) {
                    Some(why) => self.shared.toast(why),
                    None => go = Some((entry.clone(), to)),
                }
            }
            close = go.is_some() || cancel || modal.should_close();
        }
        if close {
            self.move_dialog = None;
        }
        if let Some((entry, to)) = go {
            self.shared.move_game(&entry, to);
            self.page = Page::Home;
        }

        // ---- uninstall confirmation
        if let Some(entry) = self.confirm_uninstall.clone() {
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
            if yes || cancel || modal.should_close() {
                self.confirm_uninstall = None;
            }
        }
        if let Some((entry, kind, other)) = self.confirm_resume.clone() {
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
            if yes || cancel || modal.should_close() {
                self.confirm_resume = None;
            }
        }
        if self.confirm_self_uninstall {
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
            if yes || cancel || modal.should_close() {
                self.confirm_self_uninstall = false;
            }
        }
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
