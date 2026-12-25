//! What was going on when the launcher ended to make way for a newer one,
//! handed to the launcher that starts in its place: the downloads that were
//! at work, and the games that were being played.
//!
//! "Update and restart" stops every task, as any exit does, and nothing is
//! lost by that: each goes on from its journal. But it used to stay stopped
//! until somebody pressed Resume, which after an update clicked on the way
//! out of the room could be the next morning. So the launcher that ends
//! leaves a note of the tasks that were at work, in a small file in the data
//! folder, and the one that starts reads it, removes it and starts them
//! again once it knows the games.
//!
//! A game that is being played goes on running whatever becomes of the
//! launcher that started it. The launcher that ends counts the play time up
//! to then and notes the game's process; the one that starts finds the
//! process again and waits for it as the first did, so the game still
//! counts as running: its files are left alone, and the rest of the session
//! is counted when it ends.
//!
//! The note is not trusted far: it counts for a few minutes only, for games
//! the launcher knows, for a task the game's folder still calls for and
//! towards the version it was working on, and for a process that is the
//! very one that was noted.

use crate::app::InstallInfo;
use crate::launch::ProcessRef;
use crate::task::{Phase, TaskKind};
use crate::util;
use serde::{Deserialize, Serialize};
use std::path::Path;

/// How long after it was written a note is still acted on, in seconds. A
/// restart takes a few of them; a note older than this is from a launcher
/// that did not come back, and its downloads are not begun out of nowhere.
pub const FRESH_SECS: i64 = 5 * 60;
/// No launcher has this many games at work.
const MOST: usize = 32;

/// A task to be started again: on which game, what, and towards which
/// version of the game. It is gone on with towards that version and no
/// other: see `verdict`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Handed {
    pub game_id: String,
    pub kind: TaskKind,
    pub version: String,
}

/// A game that was being played when the note was written.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Playing {
    pub game_id: String,
    /// The game's process: its id and when it was created.
    #[serde(flatten)]
    pub process: ProcessRef,
    /// From when its play is still to be counted, in seconds since 1970:
    /// the session's clock, set going anew by the launcher that left the
    /// note when it counted what had been played until then.
    pub since: i64,
}

/// What a launcher leaves to the one started in its place.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Left {
    pub tasks: Vec<Handed>,
    pub playing: Vec<Playing>,
}

impl Left {
    pub fn is_empty(&self) -> bool {
        self.tasks.is_empty() && self.playing.is_empty()
    }
}

#[derive(Serialize, Deserialize)]
struct Note {
    /// When it was written, in seconds since 1970.
    written: i64,
    #[serde(default)]
    tasks: Vec<Handed>,
    #[serde(default)]
    playing: Vec<Playing>,
}

/// The note's name in the data folder.
const NAME: &str = "resume-after-update.json";

/// Which tasks are handed on, of those there are: (game id, kind, the
/// version it works towards, phase, whether paused). The ones at work. Not
/// one that has ended; not one the user paused, which is found unfinished
/// and waiting, as it was left; and not a move, which cannot be gone on
/// with (it is undone when it is stopped) and is not begun again behind
/// the user's back.
pub fn to_hand_over<'a>(tasks: impl Iterator<Item = (&'a str, TaskKind, &'a str, Phase, bool)>) -> Vec<Handed> {
    let mut handed: Vec<Handed> = tasks
        .filter(|(_, kind, _, phase, paused)| *kind != TaskKind::Move && !phase.is_final() && !paused)
        .map(|(id, kind, version, ..)| Handed { game_id: id.to_string(), kind, version: version.to_string() })
        .collect();
    handed.sort_by(|a, b| a.game_id.cmp(&b.game_id));
    handed
}

/// The note as it is written at `now`.
fn compose(left: &Left, now: i64) -> Vec<u8> {
    let note = Note { written: now, tasks: left.tasks.clone(), playing: left.playing.clone() };
    serde_json::to_vec(&note).unwrap_or_default()
}

/// What a note that reads `data` hands over at `now`: nothing if it does
/// not read as one or was written too long ago (or in the future: the clock
/// was set back since). Of its tasks, those that could be one of ours: a
/// game's id and a version are plain names, each game has one task, a move
/// is never handed on. Of its games, those that could have been played:
/// one process each, and a clock that was set going before now, not long
/// ago.
fn parse(data: &[u8], now: i64) -> Left {
    let Ok(note) = serde_json::from_slice::<Note>(data) else { return Left::default() };
    let recent = |then: i64| (0..=FRESH_SECS).contains(&now.saturating_sub(then));
    if !recent(note.written) {
        return Left::default();
    }
    let mut left = Left::default();
    for task in note.tasks.into_iter().take(MOST) {
        let known = left.tasks.iter().any(|t| t.game_id == task.game_id);
        if util::plain_name(&task.game_id, 64) && util::plain_name(&task.version, 64) && task.kind != TaskKind::Move && !known {
            left.tasks.push(task);
        }
    }
    for game in note.playing.into_iter().take(MOST) {
        let known = left.playing.iter().any(|g| g.game_id == game.game_id || g.process.pid == game.process.pid);
        if util::plain_name(&game.game_id, 64) && game.process.pid != 0 && recent(game.since) && !known {
            left.playing.push(game);
        }
    }
    left
}

/// Leave the note for the launcher that starts next. With nothing to hand
/// over, none is left, and one left before is removed.
pub fn leave(left: &Left) {
    if let Err(e) = leave_in(&util::data_dir(), left, util::now_unix()) {
        crate::note!("what was under way could not be handed on: {}", e);
    }
}

fn leave_in(dir: &Path, left: &Left, now: i64) -> std::io::Result<()> {
    let path = dir.join(NAME);
    if left.is_empty() {
        let _ = std::fs::remove_file(&path);
        return Ok(());
    }
    util::write_atomic(&path, &compose(left, now))
}

/// Read the note a launcher before this one left, if it did, and remove it:
/// it is acted on once, whatever becomes of that.
pub fn take() -> Left {
    match take_from(&util::data_dir(), util::now_unix()) {
        Some(left) => {
            if left.is_empty() {
                crate::note!("a note of what to go on with was found and not followed: too old, or not readable");
            }
            left
        }
        None => Left::default(),
    }
}

/// `None`: there was no note.
fn take_from(dir: &Path, now: i64) -> Option<Left> {
    let path = dir.join(NAME);
    let data = std::fs::read(&path).ok()?;
    let _ = std::fs::remove_file(&path);
    Some(parse(&data, now))
}

/// What becomes of a task that was handed on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Verdict {
    /// It is started again.
    Start,
    /// Not yet: the game's launcher is to say first which version it has.
    Wait,
    /// It is not gone on with, and why.
    Drop(&'static str),
}

/// What to do now with a task that was working towards the version
/// `towards`. `named`: the version the launcher has for it at the moment
/// (the game's, or for a pre-download the one offered ahead); `fresh`:
/// whether that is what the game's launcher has said since this launcher
/// started, and not what was kept from the last time it was asked;
/// `wanted`: whether the game still calls for the task (`still_wanted`).
///
/// The task goes on only towards the version it was working on. What was
/// kept may be older than what the launcher before this one last heard: a
/// task started from that would work towards the version before, take the
/// files already fetched for a download gone wrong, and check the whole
/// game to undo it. So a task whose version is not the one named waits for
/// the answer, and is dropped if that names another one too: the server
/// has moved on, and an update towards a version nobody asked for is not
/// begun unasked.
pub fn verdict(towards: &str, named: Option<&str>, fresh: bool, wanted: impl FnOnce() -> bool) -> Verdict {
    if named != Some(towards) {
        return match fresh {
            true => Verdict::Drop("its server has another version now than the one it was working towards"),
            false => Verdict::Wait,
        };
    }
    match wanted() {
        true => Verdict::Start,
        false => Verdict::Drop("the game does not call for it any more"),
    }
}

/// Whether a task of `kind` is still what the game calls for, given what
/// its folder holds now (`None`: no folder is on record for it), the
/// version the server has of it (`main`) and the one it offers ahead of
/// time (`pre`). The same questions the buttons of the home page ask before
/// they offer the task: what was true when the note was written need not
/// be so any more.
pub fn still_wanted(kind: TaskKind, info: Option<&InstallInfo>, main: Option<&str>, pre: Option<&str>) -> bool {
    let Some(info) = info else { return false };
    let state = info.state.as_ref();
    match kind {
        // A first install that has not finished, or had not put anything
        // in its folder yet (which may then not even be there), or files
        // that were located and are being taken over.
        TaskKind::Install => main.is_some() && !info.complete() && (info.reachable() || info.holds_nothing()),
        // The game is there, and an update of it was begun or is due.
        TaskKind::Update => {
            info.reachable() && info.complete() && state.is_some_and(|s| s.in_progress.is_some() || main.is_some_and(|m| m != s.tag))
        }
        TaskKind::Repair => main.is_some() && info.reachable() && state.is_some(),
        // The game is there in its current version, and the next one is
        // offered and not all here yet.
        TaskKind::Preload => {
            let ready = |s: &crate::task::InstallState| s.in_progress.is_none() && main == Some(s.tag.as_str());
            let fetched = |s: &crate::task::InstallState| s.preload_tag.as_deref() == pre;
            info.reachable() && info.complete() && pre.is_some() && state.is_some_and(|s| ready(s) && !fetched(s))
        }
        TaskKind::Move => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::Reach;
    use crate::task::InstallState;

    fn handed(id: &str, kind: TaskKind) -> Handed {
        Handed { game_id: id.to_string(), kind, version: "4.8.0".to_string() }
    }

    fn playing(id: &str, pid: u32, since: i64) -> Playing {
        Playing { game_id: id.to_string(), process: ProcessRef { pid, created: 134_113_536_000_000_000 + pid as u64 }, since }
    }

    fn tasks(tasks: &[Handed]) -> Left {
        Left { tasks: tasks.to_vec(), playing: Vec::new() }
    }

    #[test]
    fn the_tasks_at_work_are_handed_on_and_no_others() {
        use TaskKind::*;
        let tasks = [
            ("g-install", Install, "4.8.0", Phase::Downloading, false),
            ("g-preparing", Update, "4.8.0", Phase::Preparing, false),
            ("g-scanning", Repair, "4.8.0", Phase::Scanning, false),
            ("g-reusing", Install, "4.8.0", Phase::Reusing, false),
            ("g-finalizing", Preload, "4.9.0", Phase::Finalizing, false),
            // The user stopped it: it waits, as it did.
            ("g-paused", Install, "4.8.0", Phase::Downloading, true),
            // Ended, however.
            ("g-done", Update, "4.8.0", Phase::Done, false),
            ("g-failed", Install, "4.8.0", Phase::Failed, false),
            ("g-cancelled", Repair, "4.8.0", Phase::Cancelled, false),
            // Cannot be gone on with.
            ("g-move", Move, "", Phase::Scanning, false),
        ];
        let got = to_hand_over(tasks.iter().copied());
        // Each with the version it was working towards.
        let preload = Handed { version: "4.9.0".to_string(), ..handed("g-finalizing", Preload) };
        assert_eq!(got, [preload, handed("g-install", Install), handed("g-preparing", Update), handed("g-reusing", Install), handed("g-scanning", Repair)]);
        assert!(to_hand_over(std::iter::empty()).is_empty());
    }

    #[test]
    fn a_note_is_read_back_as_it_was_written() {
        let now = 1_800_000_000;
        let left = Left {
            tasks: vec![handed("64kMb5iAWu", TaskKind::Install), handed("1Z8W5NHUQb", TaskKind::Preload), handed("x6znKlJ0xK", TaskKind::Update), handed("g4", TaskKind::Repair)],
            playing: vec![playing("64kMb5iAWu", 4321, now - 1), playing("EdtUqXfCHh", 77_000, now)],
        };
        let note = compose(&left, now);
        assert_eq!(parse(&note, now + 4), left);
        // In words anybody can read in the file.
        let text = String::from_utf8(note).unwrap();
        assert!(text.contains(r#""kind":"install","version":"4.8.0""#) && text.contains(r#""kind":"preload""#), "{}", text);
        assert!(text.contains(r#"{"game_id":"64kMb5iAWu","pid":4321,"created":134113536000004321,"since":1799999999}"#), "{}", text);
        // Tasks alone, and games alone.
        let only = Left { playing: Vec::new(), ..left.clone() };
        assert_eq!(parse(&compose(&only, now), now), only);
        let only = Left { tasks: Vec::new(), ..left };
        assert_eq!(parse(&compose(&only, now), now), only);
        assert_eq!(parse(br#"{"written":1800000000,"playing":[{"game_id":"g1","pid":8,"created":5,"since":1800000000}]}"#, now).playing.len(), 1);
    }

    #[test]
    fn a_note_that_is_old_is_not_followed() {
        let note = compose(&Left { tasks: vec![handed("g1", TaskKind::Install)], playing: vec![playing("g1", 9, 1_800_000_000)] }, 1_800_000_000);
        let read = |now: i64| parse(&note, now);
        assert_eq!((read(1_800_000_000).tasks.len(), read(1_800_000_000).playing.len()), (1, 1));
        assert_eq!(read(1_800_000_000 + FRESH_SECS).tasks.len(), 1, "to the last second");
        assert!(read(1_800_000_000 + FRESH_SECS + 1).is_empty());
        assert!(read(1_800_000_000 + 86_400).is_empty(), "the launcher was started the next day");
        // Written "later than now": the clock has been set back, and how old it is cannot be said.
        assert!(read(1_799_999_990).is_empty());
        assert!(parse(&compose(&tasks(&[handed("g1", TaskKind::Install)]), i64::MIN), 5).is_empty());
    }

    #[test]
    fn a_note_that_does_not_read_as_one_hands_over_nothing() {
        let now = 1_800_000_000;
        for bad in [
            &b""[..],
            b"{",
            b"null",
            b"[]",
            b"not json at all",
            br#"{"tasks":[{"game_id":"g1","kind":"install"}]}"#,
            br#"{"written":"yesterday","tasks":[]}"#,
            br#"{"written":1800000000,"tasks":"all of them"}"#,
            // A kind this launcher does not know: it does not guess at the rest.
            br#"{"written":1800000000,"tasks":[{"game_id":"g1","kind":"defragment"}]}"#,
            br#"{"written":1800000000,"tasks":[{"game_id":7,"kind":"install","version":"4.8.0"}]}"#,
            // A task that does not say which version it was working towards.
            br#"{"written":1800000000,"tasks":[{"game_id":"g1","kind":"install"}]}"#,
            // A game without a process, and a process that cannot be one.
            br#"{"written":1800000000,"playing":[{"game_id":"g1","since":1800000000}]}"#,
            br#"{"written":1800000000,"playing":[{"game_id":"g1","pid":-4,"created":5,"since":1800000000}]}"#,
            br#"{"written":1800000000,"playing":"all of them"}"#,
            b"\xff\xfe\x00\x00",
        ] {
            assert!(parse(bad, now).is_empty(), "{:?}", String::from_utf8_lossy(bad));
        }
        assert!(parse(br#"{"written":1800000000,"tasks":[]}"#, now).is_empty());
        assert!(parse(br#"{"written":1800000000}"#, now).is_empty());
    }

    #[test]
    fn only_tasks_that_could_be_ours_are_taken_from_a_note() {
        let now = 1_800_000_000;
        let note = br#"{"written":1800000000,"tasks":[
            {"game_id":"g1","kind":"install","version":"4.8.0"},
            {"game_id":"..\\..\\elsewhere","kind":"install","version":"4.8.0"},
            {"game_id":"","kind":"update","version":"4.8.0"},
            {"game_id":"g2","kind":"move","version":"4.8.0"},
            {"game_id":"g1","kind":"repair","version":"4.8.0"},
            {"game_id":"g4","kind":"update","version":""},
            {"game_id":"g5","kind":"update","version":"..\\4.8.0"},
            {"game_id":"g3","kind":"preload","version":"4.8.0","more":"is ignored"}
        ]}"#;
        assert_eq!(parse(note, now), tasks(&[handed("g1", TaskKind::Install), handed("g3", TaskKind::Preload)]));
        // However many it names, only so many are looked at.
        let many: Vec<Handed> = (0..500).map(|i| handed(&format!("g{}", i), TaskKind::Install)).collect();
        assert_eq!(parse(&compose(&tasks(&many), now), now).tasks.len(), MOST);
    }

    #[test]
    fn only_games_that_could_have_been_played_are_taken_from_a_note() {
        let now = 1_800_000_000;
        let note = br#"{"written":1800000000,"playing":[
            {"game_id":"g1","pid":4321,"created":134113536000004321,"since":1799999998},
            {"game_id":"..\\g2","pid":10,"created":5,"since":1799999998},
            {"game_id":"g3","pid":0,"created":5,"since":1799999998},
            {"game_id":"g1","pid":11,"created":5,"since":1799999998},
            {"game_id":"g4","pid":4321,"created":5,"since":1799999998},
            {"game_id":"g5","pid":12,"created":5,"since":1800000100},
            {"game_id":"g6","pid":13,"created":5,"since":1700000000},
            {"game_id":"g7","pid":14,"created":18446744073709551615,"since":1800000000,"more":"is ignored"}
        ]}"#;
        let got = parse(note, now + 2);
        assert!(got.tasks.is_empty());
        // Not: no plain name, no process, a second process for one game, one process for a
        // second game, a clock set going after now, one set going long ago.
        let last = Playing { game_id: "g7".into(), process: ProcessRef { pid: 14, created: u64::MAX }, since: now };
        assert_eq!(got.playing, [playing("g1", 4321, now - 2), last]);
        let many: Vec<Playing> = (1..500).map(|i| playing(&format!("g{}", i), i, now)).collect();
        assert_eq!(parse(&compose(&Left { tasks: Vec::new(), playing: many }, now), now).playing.len(), MOST);
    }

    #[test]
    fn a_task_goes_on_only_towards_the_version_it_was_working_on() {
        use Verdict::*;
        let not_asked = || -> bool { panic!("asked whether the game calls for it") };
        // What the launcher has for the game is the version the task was on: gone on with at
        // once, from what was kept as well as from a new answer, if the game calls for it.
        for fresh in [false, true] {
            assert_eq!(verdict("5.1.0", Some("5.1.0"), fresh, || true), Start);
            assert_eq!(verdict("5.1.0", Some("5.1.0"), fresh, || false), Drop("the game does not call for it any more"));
        }
        // What was kept names the version before (the update came out while the launcher
        // was behind its tray icon): the task waits for the server to be asked ...
        assert_eq!(verdict("5.1.0", Some("5.0.0"), false, not_asked), Wait);
        assert_eq!(verdict("5.1.0", None, false, not_asked), Wait);
        // ... and is dropped if the server names another version too: it has moved on.
        assert!(matches!(verdict("5.1.0", Some("5.2.0"), true, not_asked), Drop(_)));
        assert!(matches!(verdict("5.1.0", None, true, not_asked), Drop(_)));
        // A pre-download likewise, against the version offered ahead.
        assert_eq!(verdict("5.2.0", Some("5.2.0"), false, || true), Start);
        assert_eq!(verdict("5.2.0", Some("5.3.0"), false, not_asked), Wait);
    }

    #[test]
    fn a_note_left_in_a_folder_is_taken_from_it_once() {
        let dir = std::env::temp_dir().join(format!("hoyomi-test-handover-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join(NAME);
        let now = 1_800_000_000;
        assert_eq!(take_from(&dir, now), None, "none was left");
        let left = Left { tasks: vec![handed("g1", TaskKind::Update), handed("g2", TaskKind::Install)], playing: vec![playing("g3", 4321, now)] };
        leave_in(&dir, &left, now).unwrap();
        assert!(file.is_file());
        assert_eq!(take_from(&dir, now + 3), Some(left.clone()));
        assert!(!file.exists(), "removed once read");
        assert_eq!(take_from(&dir, now + 4), None, "and so not followed a second time");
        // One that is too old is removed all the same, and so is one that cannot be read.
        leave_in(&dir, &left, now).unwrap();
        assert_eq!(take_from(&dir, now + FRESH_SECS + 1), Some(Left::default()));
        assert!(!file.exists());
        std::fs::write(&file, b"{\"written\":").unwrap();
        assert_eq!(take_from(&dir, now), Some(Left::default()));
        assert!(!file.exists());
        // With nothing at work and no game played no note is left, and one from before goes.
        leave_in(&dir, &left, now).unwrap();
        leave_in(&dir, &Left::default(), now + 1).unwrap();
        assert!(!file.exists());
        assert_eq!(take_from(&dir, now + 2), None);
        // A game that is played is reason enough for one.
        let game = Left { tasks: Vec::new(), playing: left.playing.clone() };
        leave_in(&dir, &game, now).unwrap();
        assert_eq!(take_from(&dir, now), Some(game));
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn folder(reach: Reach, state: Option<&str>, has_exe: bool) -> InstallInfo {
        InstallInfo {
            path: std::path::PathBuf::from("X:\\Games\\Game"),
            reach,
            state: state.map(|json| serde_json::from_str::<InstallState>(json).unwrap()),
            has_exe,
            in_use: false,
        }
    }

    #[test]
    fn a_task_is_gone_on_with_only_while_the_game_still_calls_for_it() {
        use TaskKind::*;
        let whole = folder(Reach::There, Some(r#"{"tag":"4.8.0"}"#), true);
        let begun = folder(Reach::There, Some(r#"{"tag":"","in_progress":"4.8.0"}"#), false);
        let updating = folder(Reach::There, Some(r#"{"tag":"4.7.0","in_progress":"4.8.0"}"#), true);
        let located = folder(Reach::There, None, true);
        let empty = folder(Reach::There, None, false);
        let not_made_yet = folder(Reach::Gone, None, false);
        let unplugged = folder(Reach::Offline, None, false);
        let (main, pre) = (Some("4.8.0"), Some("4.9.0"));

        // Install: whatever has not become a whole game yet.
        for (info, wanted) in [(&begun, true), (&located, true), (&empty, true), (&not_made_yet, true), (&whole, false), (&updating, false), (&unplugged, false)] {
            assert_eq!(still_wanted(Install, Some(info), main, None), wanted, "install into {:?} {:?}", info.reach, info.state);
        }
        assert!(!still_wanted(Install, None, main, None), "the folder was forgotten meanwhile");
        assert!(!still_wanted(Install, Some(&begun), None, None), "the server lists no version of it any more");

        // Update: a game that is there and behind, or in the middle of one.
        assert!(still_wanted(Update, Some(&updating), main, None));
        assert!(still_wanted(Update, Some(&whole), Some("4.9.0"), None));
        assert!(!still_wanted(Update, Some(&whole), main, None), "it finished after all");
        assert!(!still_wanted(Update, Some(&begun), main, None), "no game there to update");
        assert!(!still_wanted(Update, Some(&unplugged), main, None));
        assert!(!still_wanted(Update, None, main, None));

        // Repair: of a game the launcher has on record.
        assert!(still_wanted(Repair, Some(&whole), main, None));
        assert!(still_wanted(Repair, Some(&updating), main, None));
        assert!(!still_wanted(Repair, Some(&located), main, None));
        assert!(!still_wanted(Repair, Some(&not_made_yet), main, None));
        assert!(!still_wanted(Repair, None, main, None));

        // Pre-download: of a game that is up to date, while one is offered that is not here.
        assert!(still_wanted(Preload, Some(&whole), main, pre));
        assert!(!still_wanted(Preload, Some(&whole), main, None), "none is offered any more");
        let fetched = folder(Reach::There, Some(r#"{"tag":"4.8.0","preload_tag":"4.9.0"}"#), true);
        assert!(!still_wanted(Preload, Some(&fetched), main, pre), "all here already");
        assert!(still_wanted(Preload, Some(&fetched), main, Some("4.9.1")), "another one is offered since");
        assert!(!still_wanted(Preload, Some(&updating), main, pre));
        assert!(!still_wanted(Preload, Some(&whole), Some("4.9.0"), Some("5.0.0")), "the game itself is behind: that comes first");
        assert!(!still_wanted(Preload, Some(&begun), main, pre));

        // A move is never begun again.
        assert!(!still_wanted(Move, Some(&whole), main, pre));
    }
}
