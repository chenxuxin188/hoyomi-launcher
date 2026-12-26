use super::*;
use super::install::{install_check, Unfit};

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
