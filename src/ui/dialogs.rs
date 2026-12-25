//! Installing a game: where it goes, the install dialog, and the other
//! dialogs that open over a page.

use super::*;
use std::path::Path;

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
                "该目录下没有找到 {}",
                "This folder does not contain {}",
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
        {
            let mut s = self.shared.settings.lock();
            let default_lang = self.lang.voice_code(entry.region());
            let gs = s.game(&entry.game.id);
            gs.install_path = Some(dir);
            if gs.audio_langs.is_empty() {
                gs.audio_langs = vec![default_lang.to_string()];
            }
            s.save();
        }
        self.shared.refresh_install_at_once(&entry.game.id, entry.config.as_ref());
        // A folder this launcher installed into (one that was moved, or
        // is found again) needs no taking over.
        let known = self.shared.installs.lock().get(&entry.game.id).is_some_and(|i| i.state.is_some());
        self.shared.toast(if known {
            self.t("已定位游戏文件夹。", "The game folder is located.")
        } else {
            self.t(
                "已定位。点击“校验并导入”完成接管",
                "Located. Click \"Verify & import\" to finish",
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
            let t = |zh: &'static str, en: &'static str| i18n::tr(lang, zh, en);
            let modal = dialog("install", ctx, 640.0, |ui| {
                ui.add(
                    egui::Label::new(
                        // Which of the game's servers, too: each is an install of its own.
                        RichText::new(i18n::tr1(
                            lang,
                            "安装 {}",
                            "Install {}",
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
                        let ask = i18n::tr1(lang, "不另外安装，把「{}」的安装原地转换成这个区服", "Do not install again: convert the installation on {} to this server", &other.server_name(lang));
                        // New, and tried on one of the three games only.
                        let beta = t("（测试）", "(beta)");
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
                                "只下载两个区服不同的文件，不会占用第二份空间。转换后原来的区服不再是已安装状态；被替换的文件会留在游戏文件夹里，转换回去时仍与那个区服当前版本一致的会直接用上，其余的重新下载。",
                                "Only the files that differ between the two servers are downloaded, and the game takes up no second share of the disk. The other server is then no longer installed. The files replaced are kept in the game folder: converting back uses those that still match that server's current version, and downloads the rest.",
                            ))
                            .color(MUTED),
                        );
                        return;
                    }
                    if let Some(other) = &d.reuse_from {
                        ui.label(
                            RichText::new(i18n::tr1(
                                lang,
                                "这个游戏已在「{}」安装：相同的文件会直接从那里复制，不用重新下载。",
                                "This game is installed on {}: the files both have are copied from there, not downloaded.",
                                other,
                            ))
                            .color(ACCENT),
                        );
                        ui.add_space(6.0);
                    }
                    ui.label(t("安装位置", "Install location"));
                    ui.horizontal(|ui| {
                        let browse = t("浏览…", "Browse…");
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
                            Unfit::NotWhole => t("请填写完整路径", "Enter a full path"),
                            Unfit::NotFound => t("找不到这个磁盘或位置", "This drive or location was not found"),
                            // The game being moved is not on record there
                            // yet: a task says no as well (`task::run_task`).
                            Unfit::Busy => t("另一个移动任务正在向这个文件夹复制文件", "Another move is copying files into this folder"),
                        };
                        ui.label(RichText::new(why).small().color(DANGER));
                    } else if checking && self.probe.kept_waiting() {
                        ui.label(RichText::new(t("正在检查该文件夹…", "Checking the folder…")).small().color(MUTED));
                    }

                    let asked = d.sizes.lock().clone();
                    let sizes = asked.as_ref().and_then(|a| a.as_ref().ok());
                    if !d.langs.is_empty() {
                        ui.add_space(4.0);
                        ui.label(t("语音包", "Voice-over packs"));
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
                        ui.label(t("游戏语言", "Game language"));
                        let keep = t("游戏默认", "Game default");
                        let mut voice_picked = None;
                        ui.horizontal(|ui| {
                            let rows = [
                                (t("文本", "Text"), &d.text_choices, &mut d.text_lang, false),
                                (t("语音", "Voice"), &d.voice_choices, &mut d.voice_lang, true),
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
                                "写入游戏自己的设置。从未运行过的游戏要在首次启动之后才会切换。",
                                "Written to the game's own settings. A game that has never run switches after its first start.",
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
                                    RichText::new(format!("{} {}", t("无法查询大小：", "Could not query the size:"), why))
                                        .small()
                                        .color(DANGER),
                                )
                                .wrap(),
                            );
                            if ui.button(t("重试", "Retry")).clicked() {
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
                                                if d.reuse_from.is_some() { t("下载大小（最多）", "Download (at most)") } else { t("下载大小", "Download") },
                                                Some(dl),
                                                ACCENT_DIM,
                                            ),
                                            (t("安装后占用", "Installed size"), Some(inst), Color32::WHITE),
                                            (
                                                t("磁盘可用空间", "Free space"),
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
                                let text = i18n::tr1(lang, "磁盘空间可能不足，还差 {}", "This drive may be {} short of the room needed", &fmt_bytes(short));
                                ui.label(RichText::new(text).small().color(DANGER));
                            }
                        }
                        None => {
                            ui.horizontal(|ui| {
                                ui.spinner();
                                ui.label(t("正在查询大小…", "Querying size…"));
                            });
                        }
                    }
                });
                (start, close) = dialog_actions(
                    ui,
                    if d.convert { t("开始转换", "Convert") } else { t("开始安装", "Install") },
                    t("取消", "Cancel"),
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
            let t = |zh: &'static str, en: &'static str| i18n::tr(lang, zh, en);
            let info = self.shared.installs.lock().get(&entry.game.id).cloned();
            let from = info.map(|i| i.path.clone()).unwrap_or_default();
            let modal = dialog("move_game", ctx, 640.0, |ui| {
                ui.add(
                    egui::Label::new(
                        RichText::new(i18n::tr1(lang, "移动 {}", "Move {}", &entry.game.display.name))
                            .heading()
                            .strong(),
                    )
                    .truncate(),
                );
                ui.separator();
                let mut problem = None;
                dialog_body(ui, |ui| {
                    path_label(ui, t("当前位置", "Current location"), &from);
                    ui.add_space(4.0);
                    ui.label(t("新位置", "New location"));
                    ui.horizontal(|ui| {
                        let browse = t("浏览…", "Browse…");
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
                        Some(t("请填写完整路径", "Enter a full path"))
                    } else {
                        // The disk is asked behind the interface, and the
                        // button waits for its word on this folder.
                        // (`task::run_move` looks again as it begins.)
                        match self.probe.of_move(ui.ctx(), &self.shared.ctx, path, &from) {
                            Some((found, _)) if found.overlapping => {
                                Some(t("新位置不能在当前位置里面，也不能包含它", "The new folder cannot be inside the current one, or contain it"))
                            }
                            Some((found, _)) if found.occupied => Some(t("该文件夹已存在并且不是空的", "That folder already exists and is not empty")),
                            // Not left by anything: a move is at work in it now.
                            Some((found, _)) if found.busy => Some(t("另一个移动任务正在向这个文件夹复制文件", "Another move is copying files into this folder")),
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
                            ui.label(RichText::new(t("正在检查该文件夹…", "Checking the folder…")).small().color(MUTED));
                        }
                        Some("") => {}
                        Some(p) => {
                            ui.label(RichText::new(p).small().color(DANGER));
                        }
                        None if left => {
                            ui.label(
                                RichText::new(t(
                                    "这个文件夹里是上次没有完成的移动留下的文件，移动开始前会先清除；如果里面还有别的文件，则什么都不删除，也不移动。",
                                    "This folder holds what a move that was not finished left there. It is cleared before this move begins; if anything else is in it, nothing is deleted and the game is not moved.",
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
                                "同一个磁盘内移动，几乎立刻完成。",
                                "Same drive: the move is almost instant.",
                            )
                        } else {
                            t(
                                "移到另一个磁盘需要复制全部文件，复制完成并核对后才会删除原来的文件；中途取消不会影响现有安装。",
                                "Another drive: every file is copied and checked before the original is deleted. Cancelling leaves the current installation as it is.",
                            )
                        })
                        .small()
                        .color(MUTED),
                    );
                });
                dialog_actions(ui, t("移动", "Move"), t("取消", "Cancel"), ACCENT, problem.is_none())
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
                (self.t("放弃安装", "Discard the install"), ("确定要放弃安装 {}？", "Discard the unfinished install of {}?"))
            } else {
                (self.t("确认卸载", "Confirm uninstall"), ("确定要卸载 {}？", "Uninstall {}?"))
            };
            let modal = dialog("uninstall", ctx, 480.0, |ui| {
                ui.heading(heading);
                ui.separator();
                dialog_body(ui, |ui| {
                    ui.label(
                        RichText::new(i18n::tr1(
                            self.lang,
                            question.0,
                            question.1,
                            &format!("{} · {}", entry.game.display.name, entry.server_name(self.lang)),
                        ))
                        .size(17.0)
                        .strong(),
                    );
                    ui.add(egui::Label::new(RichText::new(&path).monospace().color(MUTED)).wrap());
                    ui.add_space(6.0);
                    ui.label(RichText::new(self.t(
                        "将删除本启动器安装的全部游戏文件，此操作无法撤销。",
                        "All game files installed by this launcher will be deleted. This cannot be undone.",
                    )).color(DANGER));
                });
                dialog_actions(
                    ui,
                    if unfinished { self.t("放弃并删除", "Discard it") } else { self.t("卸载", "Uninstall") },
                    self.t("取消", "Cancel"),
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
                ui.heading(self.t("继续下载", "Resume"));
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
                        "这个游戏已经在「{}」装好了，在那里可以直接游玩。这里没装完的是另一个区服。",
                        "This game is installed on {} and can be played there. What is unfinished here is another server of it.",
                        &other,
                    ));
                    ui.add_space(6.0);
                    ui.label(
                        RichText::new(self.t(
                            "继续的话，两边相同的文件会从已装好的区服复制，其余的下载。",
                            "Going on copies the files both have from the installed server and downloads the rest.",
                        ))
                        .color(MUTED),
                    );
                });
                dialog_actions(ui, self.t("继续下载", "Resume"), self.t("取消", "Cancel"), ACCENT, true)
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
                ui.heading(self.t("卸载启动器", "Uninstall the launcher"));
                ui.separator();
                dialog_body(ui, |ui| {
                    ui.label(self.t(
                        "将删除启动器程序和它的快捷方式，然后退出。",
                        "The launcher and its shortcuts are removed, then it exits.",
                    ));
                    ui.label(
                        RichText::new(self.t(
                            "已安装的游戏和启动器的设置会保留。",
                            "Installed games and the launcher's settings are kept.",
                        ))
                        .color(MUTED),
                    );
                });
                dialog_actions(ui, self.t("卸载", "Uninstall"), self.t("取消", "Cancel"), DANGER, true)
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
mod tests {
    use super::*;

    fn asked(to: &str, from: Option<&str>) -> Asked {
        Asked { to: to.into(), from: from.map(PathBuf::from) }
    }

    #[test]
    fn the_disk_says_what_is_in_the_way_of_a_move() {
        let dir = std::env::temp_dir().join(format!("hoyomi-h07-probe-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let (game, empty, full) = (dir.join("game"), dir.join("empty"), dir.join("full"));
        for folder in [&game, &empty, &full, &game.join("inside")] {
            std::fs::create_dir_all(folder).unwrap();
        }
        let file = full.join("a file");
        std::fs::write(&file, b"x").unwrap();
        let about = |to: &Path| answer(&Asked { to: to.to_string_lossy().into(), from: Some(game.clone()) });
        let clear = Answer { free: None, found: false, occupied: false, left: false, busy: false, overlapping: false };
        assert_eq!(about(&dir.join("not there")), clear);
        assert_eq!(about(&dir.join("not there").join("nor this")), clear);
        assert_eq!(about(&empty), clear);
        assert_eq!(about(&full), Answer { occupied: true, ..clear });
        assert_eq!(about(&file), Answer { occupied: true, ..clear }, "a file is no folder to move into");
        // The folder the game is in, one inside it, and the one around it.
        assert_eq!(about(&game), Answer { occupied: true, overlapping: true, ..clear });
        assert!(about(&game.join("inside")).overlapping);
        assert!(about(&game.join("inside").join("deeper")).overlapping);
        assert!(about(&dir).overlapping);
        // Where a game is to be installed, the room is what is asked: of a
        // folder that is there, and of one yet to be made.
        let room = |to: &Path| answer(&Asked { to: to.to_string_lossy().into(), from: None });
        for folder in [full.clone(), dir.join("not there").join("nor this")] {
            let found = room(&folder);
            assert!(found.free.is_some_and(|free| free > 0), "{}", folder.display());
            assert_eq!(found, Answer { free: found.free, found: true, ..clear });
        }
        assert_eq!(room(Path::new("no drive in this")).free, None);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_disk_is_asked_one_look_at_a_time_unless_one_is_stuck() {
        let t0 = Instant::now();
        let at = |ms: u64| t0 + Duration::from_millis(ms);
        let (a, b, c, d) = (asked("D:\\a", None), asked("D:\\ab", None), asked("D:\\abc", None), asked("D:\\abcd", None));
        let found = Answer { free: Some(5), found: false, occupied: false, left: false, busy: false, overlapping: false };
        let mut looks = Looks::default();
        assert!(looks.wants(&a, at(0)), "nothing known, nothing under way");
        looks.under_way.push((1, a.clone(), at(0)));
        assert!(!looks.wants(&a, at(10)), "asked already");
        assert!(!looks.wants(&b, at(10)), "another letter typed: the first look is waited for");
        // It comes back: its answer stands for a second, then is asked for again.
        looks.ended(1, found, at(20));
        assert_eq!(looks.last, Some((1, a.clone(), found, at(20))));
        assert!(looks.under_way.is_empty());
        assert!(!looks.wants(&a, at(30)), "known");
        assert!(!looks.wants(&a, at(1000)));
        assert!(looks.wants(&a, at(1020)), "a second old");
        assert!(looks.wants(&b, at(30)), "another folder");
        // A look that does not come back: after a while one more may begin
        // beside it, and one more beside the two, and then no more.
        looks.under_way.push((2, b.clone(), at(30)));
        assert!(!looks.wants(&c, at(2000)));
        assert!(looks.wants(&c, at(2030)));
        assert!(!looks.wants(&b, at(2030)), "not the stuck one's folder again");
        looks.under_way.push((3, c.clone(), at(2030)));
        assert!(!looks.wants(&d, at(4000)));
        assert!(looks.wants(&d, at(4030)));
        looks.under_way.push((4, d.clone(), at(4030)));
        assert!(!looks.wants(&a, at(60_000)), "three are the most");
        // The newest answers first; the older ones end later and are not
        // put in its place.
        looks.ended(4, found, at(4040));
        let late = Answer { free: None, ..found };
        looks.ended(2, late, at(30_000));
        looks.ended(3, late, at(30_000));
        assert_eq!(looks.last, Some((4, d.clone(), found, at(4040))));
        assert!(looks.under_way.is_empty());
        // And one that ended is not ended twice.
        looks.ended(4, late, at(31_000));
        assert_eq!(looks.last, Some((4, d, found, at(4040))));
    }

    #[test]
    fn a_look_that_may_not_begin_yet_is_come_back_to_when_it_may() {
        let t0 = Instant::now();
        let at = |ms: u64| t0 + Duration::from_millis(ms);
        let ms = Duration::from_millis;
        let share = |folder: &str| asked(&format!("\\\\nas\\games\\{}", folder), Some("D:\\game"));
        let (a, b, c, d) = (share("a"), share("ab"), share("abc"), share("abcd"));
        let found = Answer { free: None, found: false, occupied: false, left: false, busy: false, overlapping: false };
        let mut looks = Looks::default();
        assert_eq!(looks.again_in(&a, at(0)), None, "nothing in its way");
        looks.under_way.push((1, a.clone(), at(0)));
        assert_eq!(looks.again_in(&a, at(10)), None, "on its way");
        // Another folder while that look is young: when it no longer is.
        assert!(!looks.wants(&b, at(500)));
        assert_eq!(looks.again_in(&b, at(500)), Some(ms(1500)));
        assert_eq!(looks.again_in(&b, at(1999)), Some(ms(1)));
        assert_eq!(looks.again_in(&b, at(2000)), None);
        assert!(looks.wants(&b, at(2000)), "and then it does begin");
        // It is the youngest of them that is waited for.
        looks.under_way.push((2, b.clone(), at(2000)));
        assert_eq!(looks.again_in(&c, at(2500)), Some(ms(1500)));
        // With as many under way as there may be, no time is set: it is
        // the end of one that is waited for, and that comes by itself.
        looks.under_way.push((3, c.clone(), at(4000)));
        assert!(!looks.wants(&d, at(4500)));
        assert_eq!(looks.again_in(&d, at(4500)), None);
        assert_eq!(looks.again_in(&d, at(60_000)), None);
        // One ends: its answer is not asked for again while it is new, and
        // the next folder begins at once, the others being old enough.
        looks.ended(3, found, at(4600));
        assert_eq!(looks.again_in(&c, at(4700)), None, "known");
        assert_eq!(looks.again_in(&d, at(4700)), None);
        assert!(looks.wants(&d, at(4700)));
    }

    #[test]
    fn a_folder_on_a_drive_is_not_kept_waiting_by_looks_stuck_elsewhere() {
        let t0 = Instant::now();
        let at = |ms: u64| t0 + Duration::from_millis(ms);
        let to = |folder: &str| asked(folder, Some("D:\\game"));
        // A share on a PC that is off, typed letter by letter: three looks
        // that wait there for as long as Windows does.
        let mut looks = Looks::default();
        for (nr, folder) in ["\\\\pc\\share\\g", "\\\\pc\\share\\ga", "\\\\pc\\share\\gam"].into_iter().enumerate() {
            looks.under_way.push((nr as u64 + 1, to(folder), at(nr as u64 * 2000)));
        }
        assert!(!looks.wants(&to("\\\\pc\\share\\game"), at(9000)), "three are the most");
        assert!(!looks.wants(&to("\\\\other\\share\\game"), at(9000)), "and another share is no drive");
        // A folder on a drive, pasted then: looked at at once.
        assert!(looks.wants(&to("E:\\Games\\game"), at(9000)));
        looks.under_way.push((4, to("E:\\Games\\game"), at(9000)));
        // One such look, not one for every drive: were that drive stuck
        // as well, a thread more would wait with every folder typed.
        assert!(!looks.wants(&to("F:\\Games\\game"), at(20_000)));
        assert!(!looks.wants(&to("E:\\Games\\game2"), at(20_000)));

        // Nor does it wait for a look elsewhere to have had its time.
        let mut looks = Looks::default();
        looks.under_way.push((1, to("\\\\pc\\share\\game"), at(0)));
        assert!(looks.wants(&to("E:\\Games\\game"), at(10)));
        assert!(!looks.wants(&to("\\\\other\\share\\game"), at(10)));
        // On the drive a look is at already, it waits as every other: that
        // is the next letter typed, or a drive that is slow itself.
        looks.under_way.push((2, to("E:\\Games\\game"), at(10)));
        assert!(!looks.wants(&to("e:\\Games\\game2"), at(20)));
        assert!(looks.wants(&to("E:\\Games\\game2"), at(2010)));

        // A mapped drive that is not connected holds up no other drive.
        let mut looks = Looks::default();
        for (nr, folder) in ["Z:\\g", "Z:\\ga", "Z:\\gam"].into_iter().enumerate() {
            looks.under_way.push((nr as u64 + 1, to(folder), at(nr as u64 * 2000)));
        }
        assert!(!looks.wants(&to("Z:\\game"), at(9000)));
        assert!(looks.wants(&to("E:\\Games\\game"), at(9000)));

        assert!(on_a_drive("D:\\Games"));
        assert!(on_a_drive("d:"));
        assert!(!on_a_drive("\\\\nas\\games\\a"));
        assert!(!on_a_drive("Games\\a"));
        assert!(!on_a_drive(""));
    }

    #[test]
    fn the_last_answer_stands_in_for_a_moment_in_the_move_dialog() {
        let clear = Answer { free: None, found: false, occupied: false, left: false, busy: false, overlapping: false };
        let full = Answer { occupied: true, ..clear };
        let (ab, abc) = (asked("E:\\ab", Some("D:\\game")), asked("E:\\abc", Some("D:\\game")));
        let (soon, late) = (Duration::from_millis(16), Duration::from_millis(300));
        assert_eq!(standing(None, &abc, soon), None);
        assert_eq!(standing(Some((abc.clone(), full)), &abc, soon), Some((full, true)));
        assert_eq!(standing(Some((abc.clone(), clear)), &abc, late), Some((clear, true)));
        // Another letter typed: what was said of the folder before, but
        // not as the disk's word on this one, and not for long.
        assert_eq!(standing(Some((ab.clone(), full)), &abc, soon), Some((full, false)));
        assert_eq!(standing(Some((ab.clone(), full)), &abc, late), None);
        // Never the answer to another question: another game's folder, or
        // the room that the install dialog asked for.
        assert_eq!(standing(Some((asked("E:\\ab", Some("D:\\other")), full)), &abc, soon), None);
        assert_eq!(standing(Some((asked("E:\\ab", None), full)), &abc, soon), None);
    }

    #[test]
    fn an_old_word_that_the_folder_is_there_counts_only_while_the_disk_still_answers() {
        let ms = Duration::from_millis;
        let there = Answer { free: Some(500 << 30), found: true, occupied: false, left: false, busy: false, overlapping: false };
        let gone = Answer { free: None, found: false, ..there };
        let place = |answer: Answer| Place { found: answer.found, free: answer.free, busy: false };
        let (a, ab) = (asked("\\\\nas\\games\\a", None), asked("\\\\nas\\games\\ab", None));
        // (the last answer: what it was to, what it said, how old it is), what is asked, how long a look has been out
        let hour = Duration::from_secs(3600);
        assert_eq!(install_standing(None, &a, None), None);
        // The folder's own answer, and that of another folder on the share
        // for the moment until its own is there. No look is out: it stands
        // however old it is, and nothing is waited for.
        assert_eq!(install_standing(Some((a.clone(), there, ms(10))), &a, None), Some((place(there), None)));
        assert_eq!(install_standing(Some((a.clone(), there, hour)), &ab, None), Some((place(there), None)));
        // The dialog is come back to after an hour and the disk is asked
        // again, as it is every second: on a disk that is there the look
        // is back in no time, and nothing changes meanwhile. The old
        // answer stands for that moment, and no longer.
        assert_eq!(install_standing(Some((a.clone(), there, hour)), &a, Some(ms(0))), Some((place(there), Some(ms(300)))));
        assert_eq!(install_standing(Some((a.clone(), there, hour)), &ab, Some(ms(299))), Some((place(there), Some(ms(1)))));
        // The share has gone to sleep since, and the look does not come
        // back: the answer of then is none, for the folder it was about
        // and for another on the share alike.
        assert_eq!(install_standing(Some((a.clone(), there, hour)), &a, Some(ms(300))), None);
        assert_eq!(install_standing(Some((a.clone(), there, hour)), &ab, Some(ms(30_000))), None);
        // A disk that is merely slow, a second and more for every look:
        // the answer of a moment ago stands until the next is there, and
        // the button does not go and come back with every look.
        assert_eq!(install_standing(Some((a.clone(), there, ms(1500))), &a, Some(ms(500))), Some((place(there), Some(ms(3500)))));
        assert_eq!(install_standing(Some((a.clone(), there, ms(4999))), &ab, Some(ms(3999))), Some((place(there), Some(ms(1)))));
        // But not for long: a share that dropped while the dialog was open.
        assert_eq!(install_standing(Some((a.clone(), there, ms(5000))), &a, Some(ms(4000))), None);
        // "Not there" stays while the share is asked again: nothing is
        // begun on it, and the line under the field does not come and go.
        assert_eq!(install_standing(Some((a.clone(), gone, hour)), &ab, Some(ms(30_000))), Some((place(gone), None)));
        // Never the answer about another drive, or to what the move dialog asked.
        assert_eq!(install_standing(Some((asked("E:\\Games\\a", None), there, ms(10))), &a, None), None);
        assert_eq!(install_standing(Some((asked("\\\\nas\\games\\a", Some("D:\\game")), there, ms(10))), &a, None), None);

        // That a move is copying into the folder is the word on that very
        // folder: a folder beside it on the drive is none the worse.
        let busy = Answer { busy: true, ..there };
        assert_eq!(install_standing(Some((a.clone(), busy, ms(10))), &a, None), Some((Place { found: true, free: there.free, busy: true }, None)));
        assert_eq!(install_standing(Some((a.clone(), busy, ms(10))), &ab, None), Some((place(there), None)));
        const GB: u64 = 1 << 30;
        assert_eq!(install_check(true, true, true, Some(500 * GB), Some(100 * GB)), (Some(Unfit::Busy), None));
        assert_eq!(install_check(true, false, true, None, None), (Some(Unfit::NotFound), None));
        assert_eq!(install_check(false, true, true, None, None), (Some(Unfit::NotWhole), None));
    }

    #[test]
    fn the_look_longest_out_at_a_drive_is_what_its_answers_wait_on() {
        let t0 = Instant::now();
        let at = |ms: u64| t0 + Duration::from_millis(ms);
        let ms = Duration::from_millis;
        let to = |folder: &str| asked(folder, None);
        let mut looks = Looks::default();
        assert_eq!(looks.out_at(&to("Z:\\Games\\a"), at(0)), None);
        // Stuck at a mapped drive that is not connected, for the folder
        // typed before and for what the move dialog asked; and one at
        // another drive, which says nothing of this one.
        looks.under_way.push((1, to("Z:\\Games\\a"), at(0)));
        looks.under_way.push((2, asked("z:\\Other", Some("D:\\game")), at(2000)));
        looks.under_way.push((3, to("E:\\Games\\a"), at(2900)));
        assert_eq!(looks.out_at(&to("Z:\\Games\\ab"), at(3000)), Some(ms(3000)));
        assert_eq!(looks.out_at(&to("E:\\Games"), at(3000)), Some(ms(100)));
        assert_eq!(looks.out_at(&to("\\\\nas\\games\\a"), at(3000)), None);
        assert_eq!(looks.out_at(&to("Games\\a"), at(3000)), None, "a path that starts nowhere is on no drive");
        // The same with an answer from before any of them began.
        let there = Answer { free: Some(500 << 30), found: true, occupied: false, left: false, busy: false, overlapping: false };
        looks.last = Some((0, to("Z:\\Games"), there, t0));
        assert_eq!(looks.out_at(&to("Z:\\Games\\ab"), at(3000)), Some(ms(3000)));
    }

    /// A folder behind a link to a PC that is off, typed before the one on
    /// show: its look waits there for as long as Windows does, and the
    /// disk it is on answers for every other folder meanwhile.
    #[test]
    fn a_look_stuck_since_before_the_disk_last_answered_says_nothing_against_that_answer() {
        let t0 = Instant::now();
        let at = |ms: u64| t0 + Duration::from_millis(ms);
        let ms = Duration::from_millis;
        let to = |folder: &str| asked(folder, None);
        let there = Answer { free: Some(500 << 30), found: true, occupied: false, left: false, busy: false, overlapping: false };
        let (dead, shown, beside) = (to("C:\\mnt\\nas\\game"), to("C:\\Games\\X"), to("C:\\Games\\XY"));
        let mut looks = Looks::default();
        looks.under_way.push((1, dead.clone(), at(0)));
        looks.under_way.push((2, shown.clone(), at(2000)));
        looks.ended(2, there, at(2001));
        // Not held against the answer of the folder on show, however long
        // it has been out, nor against that answer standing in for a
        // folder beside it: the answer stands, and the dialog sets no time
        // to be laid out again at.
        for now in [2001, 2300, 7001, 40_000] {
            assert_eq!(looks.out_at(&shown, at(now)), None, "{}", now);
            assert_eq!(looks.out_at(&beside, at(now)), None, "{}", now);
            let last = Some((shown.clone(), there, at(now) - at(2001)));
            let place = Place { found: true, free: there.free, busy: false };
            assert_eq!(install_standing(last, &shown, looks.out_at(&shown, at(now))), Some((place, None)), "{}", now);
        }
        // Asked again a second on, as every layout does: for the moment
        // that look is out, and for as long as it takes, should the disk
        // have gone since. The stuck one does not hide it.
        assert!(looks.wants(&shown, at(3100)));
        looks.under_way.push((3, shown.clone(), at(3100)));
        assert_eq!(looks.out_at(&shown, at(3100)), Some(ms(0)));
        assert_eq!(looks.out_at(&shown, at(9000)), Some(ms(5900)));
        assert_eq!(looks.out_at(&beside, at(9000)), Some(ms(5900)), "the disk's silence, whatever was asked");
        assert_eq!(install_standing(Some((shown.clone(), there, ms(6999))), &shown, looks.out_at(&shown, at(9000))), None);
        // Back, and newer than the stuck one still: nothing is out again.
        looks.ended(3, there, at(9100));
        assert_eq!(looks.out_at(&shown, at(9200)), None);
        // The folder of the stuck look itself, typed again: its own look
        // is what its answer waits on, whenever that began, and the word
        // on the folder beside it stands in no longer than for any other.
        assert_eq!(looks.out_at(&dead, at(9200)), Some(ms(9200)));
        assert_eq!(install_standing(Some((shown.clone(), there, ms(100))), &dead, looks.out_at(&dead, at(9200))).map(|(_, left)| left), Some(Some(ms(4900))));
        assert_eq!(install_standing(Some((shown.clone(), there, ms(5000))), &dead, looks.out_at(&dead, at(14_100))), None);
        // What the move dialog asked about that folder is another question.
        assert_eq!(looks.out_at(&asked("C:\\mnt\\nas\\game", Some("D:\\game")), at(9200)), None);
    }

    /// As the disk says it: the folder a move holds its mark in is not one
    /// to install into, nor is a folder inside it.
    #[cfg(windows)]
    #[test]
    fn the_install_dialog_is_told_of_a_move_that_is_copying_into_the_folder() {
        use std::os::windows::fs::OpenOptionsExt;
        let target = std::env::temp_dir().join(format!("hoyomi-probe-move-{}", std::process::id()));
        std::fs::create_dir_all(&target).unwrap();
        let room = |to: &Path| answer(&Asked { to: to.to_string_lossy().to_string(), from: None });
        let mark = target.join(".hoyomi-moving");
        std::fs::write(&mark, b"hoyomi move 1\n").unwrap();
        // A mark nobody holds: left by a move that was cut short, and no
        // reason to refuse the folder.
        assert!(!room(&target).busy);
        {
            // Held as a move holds it: shared for reading and deleting, not for writing.
            let _held = std::fs::OpenOptions::new().read(true).write(true).share_mode(1 | 4).open(&mark).unwrap();
            assert!(room(&target).busy);
            assert!(room(&target.join("Star Rail").join("China")).busy);
            assert!(room(&target).found);
        }
        assert!(!room(&target).busy);
        let _ = std::fs::remove_dir_all(&target);
    }

    #[test]
    fn folders_are_on_one_drive_or_share_by_how_they_begin() {
        assert!(same_root("D:\\Games\\a", "D:\\Games\\ab"));
        assert!(same_root("D:\\Games", "d:\\"));
        assert!(same_root("\\\\nas\\games\\a", "\\\\NAS\\games\\b"));
        assert!(!same_root("D:\\Games", "E:\\Games"));
        assert!(!same_root("\\\\nas\\games\\a", "\\\\nas\\films\\a"));
        // Nothing that says where it is: no drive to be the same.
        assert!(!same_root("Games\\a", "Games\\a"));
        assert!(!same_root("", ""));
    }

    #[test]
    fn the_install_dialog_refuses_a_folder_that_leads_nowhere_and_only_warns_of_a_full_disk() {
        const GB: u64 = 1 << 30;
        let spare = crate::failure::SPARE_BYTES;
        // (a whole path, found, free on its disk, size of the install)
        assert_eq!(install_check(false, false, false, None, None), (Some(Unfit::NotWhole), None));
        // A path that starts nowhere is refused whatever the disk says.
        assert_eq!(install_check(false, true, false, Some(1), Some(100 * GB)), (Some(Unfit::NotWhole), None));
        // A drive letter that is not there: refused, and nothing said of room.
        assert_eq!(install_check(true, false, false, None, Some(100 * GB)), (Some(Unfit::NotFound), None));
        // Room enough, sizes known or not: nothing to say.
        assert_eq!(install_check(true, true, false, Some(500 * GB), None), (None, None));
        assert_eq!(install_check(true, true, false, Some(500 * GB), Some(100 * GB)), (None, None));
        assert_eq!(install_check(true, true, false, Some(100 * GB + spare), Some(100 * GB)), (None, None));
        // Short by what a task would ask for: said, with by how much, and
        // the install can still be begun.
        assert_eq!(install_check(true, true, false, Some(100 * GB), Some(100 * GB)), (None, Some(spare)));
        assert_eq!(install_check(true, true, false, Some(40 * GB), Some(100 * GB)), (None, Some(60 * GB + spare)));
        // A disk that does not say how much room it has is no reason to refuse.
        assert_eq!(install_check(true, true, false, None, Some(100 * GB)), (None, None));
    }

    #[test]
    fn a_folder_is_looked_for_up_to_its_drive() {
        let temp = std::env::temp_dir();
        let made_later = temp.join(format!("hoyomi-probe-{}", std::process::id())).join("Games").join("x");
        let room = |to: &str| answer(&Asked { to: to.into(), from: None });
        let probe = room(&made_later.to_string_lossy());
        assert!(probe.found, "the folders it would be made in are there");
        #[cfg(windows)]
        assert!(probe.free.is_some());
        // A path that starts nowhere leads nowhere, whatever is in the
        // folder the launcher was started in.
        let nowhere = room("Games\\x");
        assert!(!nowhere.found && nowhere.free.is_none());
        assert!(!room("").found);
    }
}
