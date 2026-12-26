use super::*;
use serde_json::json;

/// A game as a launcher lists it: (id, biz, servers as (id, package, name)).
type Listed<'a> = (&'a str, &'a str, &'a [(&'a str, &'a str, &'a str)]);

/// What a launcher says of its games.
fn raw(games: &[Listed<'_>]) -> RawCatalog {
    let mut ids: Vec<&str> = Vec::new();
    let listed: Vec<_> = games
        .iter()
        .map(|(id, biz, servers)| {
            ids.extend(if servers.is_empty() { vec![*id] } else { servers.iter().map(|s| s.0).collect() });
            let servers: Vec<_> = servers
                .iter()
                .map(|(id, package, name)| json!({"game_id": id, "package_name": package, "i18n_description": name, "auto_scan_registry_key": format!("reg {}", id)}))
                .collect();
            json!({"id": id, "biz": biz, "display": {"name": format!("name of {}", id)}, "game_server_configs": servers})
        })
        .collect();
    let of = |what: &dyn Fn(&str) -> serde_json::Value| ids.iter().map(|id| what(id)).collect::<Vec<_>>();
    RawCatalog {
        games: json!({ "games": listed }),
        basic: json!({ "game_info_list": of(&|id| json!({"game": {"id": id}, "backgrounds": [{"background": {"url": format!("https://x/{}.webp", id)}}]})) }),
        branches: json!({ "game_branches": of(&|id| json!({"game": {"id": id}, "main": {"tag": format!("1.0-{}", id)}})) }),
        configs: json!({ "launch_configs": of(&|id| json!({"game": {"id": id}, "exe_file_name": format!("{}.exe", id)})) }),
        fetched: 0,
    }
}

fn ready(source: Source, raw: &RawCatalog) -> SourceState {
    SourceState::Ready(entries_of(source, raw, Lang::En).unwrap())
}

const HONKAI: &[(&str, &str, &str)] = &[("g4", "glb_official", "Europe & Americas"), ("g5", "jp_official", "JP Server "), ("g6", "new_official", "New")];

fn sources() -> HashMap<Source, SourceState> {
    let global = raw(&[("g2", "hkrpg_global", &[]), ("g1", "hk4e_global", &[]), ("g4", "bh3_global", HONKAI)]);
    let china = raw(&[("c2", "hkrpg_cn", &[]), ("c1", "hk4e_cn", &[]), ("c4", "bh3_cn", &[]), ("c9", "new_cn", &[])]);
    let mut bili = raw(&[("b1", "hk4e_cn", &[])]);
    bili.basic = serde_json::Value::Null;
    HashMap::from([
        (Source::Global, ready(Source::Global, &global)),
        (Source::China, ready(Source::China, &china)),
        (Source::BiliGenshin, ready(Source::BiliGenshin, &bili)),
    ])
}

/// The games and their servers, as `key: id id id`.
fn listed(state: &CatalogState) -> Vec<String> {
    let CatalogState::Ready(catalog) = state else { return vec!["not ready".into()] };
    let ids = |g: &GameGroup| g.servers.iter().map(|s| s.game.id.as_str()).collect::<Vec<_>>().join(" ");
    catalog.games.iter().map(|g| format!("{}: {}", g.key, ids(g))).collect()
}

/// A folder to put a pretended game in, gone again afterwards.
struct Scratch(PathBuf);

impl Scratch {
    fn new(name: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("hoyomi-test-app-{}-{}", name, std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        Scratch(dir)
    }

    /// A game folder below it, with these files in it.
    fn game(&self, name: &str, files: &[(&str, &str)]) -> PathBuf {
        let dir = self.0.join(name);
        std::fs::create_dir_all(&dir).unwrap();
        for (rel, text) in files {
            let path = dir.join(rel);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, text).unwrap();
        }
        dir
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

const RECORD: &str = ".hoyomi/state.json";
const WHOLE: &str = r#"{"tag":"4.8.0","fields":["game"],"in_progress":null}"#;
const BEGUN: &str = r#"{"tag":"","in_progress":"4.8.0","total_bytes":100,"done_bytes":40}"#;
const REMOVING: &str = r#"{"tag":"","fields":["game"],"in_progress":null,"needs_verify":true,"removing":true}"#;

#[test]
fn a_game_folder_is_read_for_what_it_holds() {
    let scratch = Scratch::new("holds");
    let look = |dir: PathBuf| InstallInfo::read(dir, Some("Game.exe"));
    // Installed by the launcher.
    let whole = look(scratch.game("whole", &[(RECORD, WHOLE), ("Game.exe", "x")]));
    assert_eq!((whole.reach, whole.complete(), whole.has_exe), (Reach::There, true, true));
    assert_eq!((whole.standing(false), whole.holds_nothing()), (Standing::Installed, false));
    // An install that was begun.
    let begun = look(scratch.game("begun", &[(RECORD, BEGUN)]));
    assert!(begun.reachable() && begun.never_finished() && !begun.has_exe);
    assert_eq!((begun.standing(false), begun.holds_nothing()), (Standing::Begun, false));
    // An uninstall that was begun: no game to play or to copy from, no
    // install to go on with or to discard, and no folder to forget.
    let removing = look(scratch.game("removing", &[(RECORD, REMOVING), ("Game.exe", "x")]));
    assert!(removing.removing() && !removing.complete() && !removing.never_finished());
    assert_eq!((removing.standing(false), removing.holds_nothing()), (Standing::Begun, false));
    assert!(!whole.removing() && !begun.removing());
    // Located by the user: the game's files and no record.
    let located = look(scratch.game("located", &[("Game.exe", "x")]));
    assert!(located.reachable() && located.state.is_none() && located.has_exe);
    assert_eq!((located.standing(false), located.holds_nothing()), (Standing::Begun, false));
    // A record that does not read as one is no record: the files are still there to be taken over.
    let spoilt = look(scratch.game("spoilt", &[(RECORD, "{\"tag\":"), ("Game.exe", "x")]));
    assert!(spoilt.reachable() && spoilt.state.is_none() && spoilt.has_exe);
    // The program is looked for by the server's name inside the folder only.
    let outside = InstallInfo::read(scratch.game("outside", &[]), Some("..\\whole\\Game.exe"));
    assert!(!outside.has_exe);
    // A folder in which nothing has been put.
    let bare = look(scratch.game("bare", &[]));
    assert_eq!((bare.reach, bare.standing(false), bare.holds_nothing()), (Reach::There, Standing::Begun, true));
}

#[test]
fn a_folder_another_game_is_on_record_in_is_not_free_for_a_second() {
    let scratch = Scratch::new("taken");
    let china = scratch.game("Honkai Star Rail", &[("StarRail.exe", "x")]);
    let genshin = scratch.game("Genshin Impact", &[]);
    let on_record = vec![("china".to_string(), china.clone()), ("genshin".to_string(), genshin.clone())];
    let (found, not_found) = (|_: &str| true, |_: &str| false);
    let taken = |id: &str, dir: &Path| taken_by(&on_record, found, id, dir);
    // The folder itself, one inside it and one around it.
    assert_eq!(taken("bilibili", &china).as_deref(), Some("china"));
    assert_eq!(taken("bilibili", &china.join("Bilibili")).as_deref(), Some("china"));
    assert_eq!(taken("zenless", &genshin.join("a").join("b")).as_deref(), Some("genshin"));
    assert!(taken("zenless", &scratch.0).is_some());
    // However it is spelt: Windows takes the two for one folder.
    let spelt = PathBuf::from(format!("{}/", china.to_string_lossy().to_uppercase().replace('\\', "/")));
    assert_eq!(taken("bilibili", &spelt).as_deref(), Some("china"));
    // A game is not in its own way, and one beside it is in nobody's.
    assert_eq!(taken("china", &china), None);
    assert_eq!(taken("china", &china.join("Game")), None);
    assert_eq!(taken("bilibili", &scratch.0.join("Honkai Star Rail 2")), None);
    assert_eq!(taken("bilibili", &scratch.0.join("Honkai Star Rail 2").join("Bilibili")), None);
    // A game being moved is on record twice, where it is and where it
    // is going (`Installs::moving_to`): the folder it is going to, which
    // is not made yet, is no other game's, and it is not in its own way.
    let going = scratch.0.join("Moved").join("Star Rail");
    let moving = vec![("china".to_string(), china.clone()), ("china".to_string(), going.clone())];
    let taken = |id: &str, dir: &Path| taken_by(&moving, not_found, id, dir);
    assert_eq!(taken("bilibili", &going).as_deref(), Some("china"));
    assert_eq!(taken("bilibili", &going.join("Bilibili")).as_deref(), Some("china"));
    assert_eq!(taken("bilibili", &scratch.0.join("Moved")).as_deref(), Some("china"));
    assert_eq!(taken("china", &going), None);
    assert_eq!(taken("bilibili", &scratch.0.join("Moved 2")), None);
    // By another name the disk has for the folder: the disk is asked,
    // but only about folders that were found when last looked at.
    #[cfg(windows)]
    {
        let other_name = PathBuf::from(format!(r"\\?\{}", china.display()));
        assert!(!task::overlap_as_written(&other_name, &china));
        assert_eq!(taken_by(&on_record, found, "bilibili", &other_name).as_deref(), Some("china"));
        assert_eq!(taken_by(&on_record, not_found, "bilibili", &other_name), None);
    }
}

/// A game on a drive that is unplugged is in the way of what is written
/// as its folder, and of nothing else: no install waits for the drive,
/// and none is refused for what cannot be told.
#[cfg(windows)]
#[test]
fn a_game_on_a_drive_that_is_not_there_is_in_the_way_of_its_own_folder_only() {
    let Some(letter) = ('D'..='Z').rev().find(|l| std::fs::metadata(format!("{}:\\", l)).is_err()) else { return };
    let scratch = Scratch::new("taken-away");
    let away = PathBuf::from(format!("{}:\\Games\\Honkai Star Rail\\China", letter));
    let on_record = vec![("away".to_string(), away.clone())];
    for found in [true, false] {
        let taken = |dir: &Path| taken_by(&on_record, |_: &str| found, "new", dir);
        assert_eq!(taken(&away).as_deref(), Some("away"));
        assert_eq!(taken(&away.join("Bilibili")).as_deref(), Some("away"));
        assert_eq!(taken(&away.with_file_name("Bilibili")), None);
        assert_eq!(taken(&scratch.game("Elsewhere", &[])), None);
    }
}

#[test]
fn a_folder_that_is_not_there_is_not_a_game_that_is_not_installed() {
    let scratch = Scratch::new("gone");
    // Deleted, on a drive that is there.
    let dir = scratch.game("deleted", &[(RECORD, WHOLE), ("Game.exe", "x")]);
    std::fs::remove_dir_all(&dir).unwrap();
    let gone = InstallInfo::read(dir, Some("Game.exe"));
    assert_eq!((gone.reach, gone.reachable(), gone.complete(), gone.never_finished()), (Reach::Gone, false, false, false));
    assert_eq!(gone.standing(false), Standing::Unreachable, "neither installed nor begun");
    assert!(gone.holds_nothing(), "known to hold nothing");
    // Unless a task is at work that has yet to make the folder.
    assert_eq!(gone.standing(true), Standing::Begun);
    // A file by the folder's name.
    let file = scratch.game("x", &[("file", "x")]).join("file");
    assert_eq!(Reach::of(&file), Reach::Gone);
    // A path that begins nowhere is on no drive that could be missing.
    assert_eq!(Reach::of(Path::new("no such folder here\\game")), Reach::Gone);
}

#[cfg(windows)]
#[test]
fn a_folder_on_a_drive_that_is_not_there_is_out_of_reach() {
    // A drive letter this PC has nothing on; one that has them all in
    // use cannot run this.
    let Some(letter) = ('D'..='Z').rev().find(|l| std::fs::metadata(format!("{}:\\", l)).is_err()) else { return };
    let away = InstallInfo::read(PathBuf::from(format!("{}:\\Games\\Honkai Star Rail\\China", letter)), Some("StarRail.exe"));
    assert_eq!((away.reach, away.reachable(), away.complete()), (Reach::Offline, false, false));
    assert_eq!(away.standing(false), Standing::Unreachable);
    // The whole game may be there: nothing is to be done as if it were not.
    assert!(!away.holds_nothing());
}

#[cfg(windows)]
#[test]
fn a_record_that_will_not_be_read_is_not_waited_for_where_the_interface_is_drawn() {
    use std::os::windows::fs::OpenOptionsExt;
    let scratch = Scratch::new("held");
    let dir = scratch.game("held", &[(RECORD, WHOLE), ("Game.exe", "x")]);
    // Held by another program, for longer than a click may take.
    let held = std::fs::OpenOptions::new().read(true).share_mode(0).open(dir.join(RECORD)).unwrap();
    let began = Instant::now();
    let info = InstallInfo::read_at_once(dir.clone(), Some("Game.exe"));
    assert!(began.elapsed() < Duration::from_secs(1), "{:?}", began.elapsed());
    // Out of reach for now: not a folder with no game in it, to be forgotten.
    assert_eq!((info.reach, info.complete()), (Reach::Offline, false));
    assert!(!info.holds_nothing());
    // Let go, it reads as what it is.
    drop(held);
    let info = InstallInfo::read_at_once(dir, Some("Game.exe"));
    assert_eq!((info.reach, info.complete(), info.has_exe), (Reach::There, true, true));
}

/// The program of a game the launcher is starting is not opened to ask
/// whether it runs: Windows starts nothing from a file that is open so.
#[cfg(windows)]
#[test]
fn the_program_of_a_game_the_launcher_started_is_not_asked_whether_it_runs() {
    use std::os::windows::fs::OpenOptionsExt;
    let scratch = Scratch::new("probe");
    let dir = scratch.game("probe", &[(RECORD, WHOLE), ("Game.exe", "x")]);
    // Held as Windows holds the program of a game that runs: nobody
    // else may write to it, so a look that asks finds it in use.
    let held = std::fs::OpenOptions::new().read(true).share_mode(1).open(dir.join("Game.exe")).unwrap();
    // Not asked, by either look: everything else is seen as it is.
    for unasked in [InstallInfo::read(dir.clone(), Some("Game.exe")), InstallInfo::read_at_once(dir.clone(), Some("Game.exe"))] {
        assert!(!unasked.in_use && unasked.has_exe && unasked.complete());
        assert_eq!(unasked.reach, Reach::There);
    }
    let asked = InstallInfo::read(dir.clone(), Some("Game.exe")).asked_if_in_use(Some("Game.exe"));
    assert!(asked.in_use && asked.has_exe && asked.complete());
    // Let go of, it is in use no longer.
    drop(held);
    assert!(!InstallInfo::read(dir.clone(), Some("Game.exe")).asked_if_in_use(Some("Game.exe")).in_use);
    // Nothing to ask: no program by that name, none known by name, and
    // none in a folder that is not there.
    let held = std::fs::OpenOptions::new().read(true).share_mode(1).open(dir.join("Game.exe")).unwrap();
    assert!(!InstallInfo::read(dir.clone(), Some("Other.exe")).asked_if_in_use(Some("Other.exe")).in_use);
    assert!(!InstallInfo::read(dir.clone(), None).asked_if_in_use(None).in_use);
    assert!(!InstallInfo::read(dir.join("none"), Some("Game.exe")).asked_if_in_use(Some("Game.exe")).in_use);
    drop(held);
}

#[test]
fn a_task_that_has_ended_is_told_of_once_and_kept_until_seen() {
    // (told now, taken off show), for (phase, told before, its home page on show).
    let acknowledge = |phase, told, at_home| acknowledge(phase, told, at_home, false);
    // Finished while another page was open: said there, and kept as a mark.
    assert_eq!(acknowledge(Phase::Done, false, false), (true, false));
    assert_eq!(acknowledge(Phase::Done, true, false), (false, false), "not said twice");
    // Its game's home page is looked at: the mark goes.
    assert_eq!(acknowledge(Phase::Done, true, true), (false, true));
    // Finished with its own page on show: said and gone at once.
    assert_eq!(acknowledge(Phase::Done, false, true), (true, true));
    // A failure stays until it is dismissed; its own page says it in full.
    assert_eq!(acknowledge(Phase::Failed, false, false), (true, false));
    assert_eq!(acknowledge(Phase::Failed, true, false), (false, false));
    assert_eq!(acknowledge(Phase::Failed, false, true), (false, false));
    // Cancelled: nothing to say, nothing to keep, wherever the user is.
    assert_eq!(acknowledge(Phase::Cancelled, false, false), (false, true));
    assert_eq!(acknowledge(Phase::Cancelled, false, true), (false, true));
    // Still at work.
    for phase in [Phase::Preparing, Phase::Scanning, Phase::Reusing, Phase::Downloading, Phase::Finalizing] {
        assert_eq!(acknowledge(phase, false, true), (false, false), "{:?}", phase);
    }
}

#[test]
fn a_task_the_shutdown_stopped_is_left_as_it_is() {
    // The launcher goes to make way for a newer one, which goes on with
    // the install: stopped for that, it is not dismissed like one the
    // user stopped, or the folder chosen for it would be forgotten.
    for at_home in [false, true] {
        assert_eq!(acknowledge(Phase::Cancelled, false, at_home, true), (false, false));
        // Nor is anything else said or taken off show by a launcher on its way out.
        for phase in [Phase::Done, Phase::Failed, Phase::Downloading] {
            assert_eq!(acknowledge(phase, false, at_home, true), (false, false), "{:?}", phase);
        }
    }
}

#[test]
fn only_a_task_that_explains_it_excuses_a_folder_that_was_not_found() {
    use TaskKind::*;
    let all = [Install, Update, Repair, Preload, Move];
    // At work: the folder may be yet to be made, or the task about to fail over it.
    for kind in all {
        for phase in [Phase::Preparing, Phase::Scanning, Phase::Reusing, Phase::Downloading, Phase::Finalizing] {
            for reach in [Reach::Gone, Reach::Offline] {
                assert!(accounts_for(Some((kind, phase)), reach), "{:?} {:?} {:?}", kind, phase, reach);
            }
        }
    }
    for phase in [Phase::Failed, Phase::Cancelled, Phase::Done] {
        // An install that ended before it made its folder (leave to
        // write there was declined): that is no folder gone missing.
        assert!(accounts_for(Some((Install, phase)), Reach::Gone), "{:?}", phase);
        // The drive dropped under it: out of reach, whatever failed.
        for kind in all {
            assert!(!accounts_for(Some((kind, phase)), Reach::Offline), "{:?} {:?}", kind, phase);
        }
        // A game that was there, and whose folder is gone after an update or a repair failed.
        for kind in [Update, Repair, Preload, Move] {
            assert!(!accounts_for(Some((kind, phase)), Reach::Gone), "{:?} {:?}", kind, phase);
        }
    }
    assert!(!accounts_for(None, Reach::Gone) && !accounts_for(None, Reach::Offline));
    // So a drive that dropped under an update shows as what it is, in
    // the list of servers too, while the failure is still on show.
    let scratch = Scratch::new("excuse");
    let dir = scratch.game("was here", &[]);
    std::fs::remove_dir_all(&dir).unwrap();
    let gone = InstallInfo::read(dir, Some("Game.exe"));
    let standing = |task| gone.standing(accounts_for(task, gone.reach));
    assert_eq!(standing(Some((Update, Phase::Failed))), Standing::Unreachable);
    assert_eq!(standing(Some((Install, Phase::Failed))), Standing::Begun);
    assert_eq!(standing(Some((Install, Phase::Preparing))), Standing::Begun);
    assert_eq!(standing(None), Standing::Unreachable);
}

#[test]
fn the_log_says_a_folder_is_missing_when_one_is() {
    use FolderNote::*;
    let (gone, off, there) = (Some(Reach::Gone), Some(Reach::Offline), Some(Reach::There));
    let mut noted = HashSet::new();
    // The first look at start-up: a folder on record that is not found is what the line is for.
    assert_eq!(folder_note(&mut noted, "a", None, gone, false), Some(Missing));
    // Once, not with every look that finds the same.
    assert_eq!(folder_note(&mut noted, "a", gone, gone, false), None);
    // Another way of not being there is said again.
    assert_eq!(folder_note(&mut noted, "a", gone, off, false), Some(Missing));
    // Back, once.
    assert_eq!(folder_note(&mut noted, "a", off, there, false), Some(Back));
    assert_eq!(folder_note(&mut noted, "a", there, there, false), None);
    assert!(noted.is_empty());

    // A new install: the folder chosen for it is yet to be made, and is not missing.
    assert_eq!(folder_note(&mut noted, "b", None, gone, true), None);
    // Nor is it "there again" when the install has made it.
    assert_eq!(folder_note(&mut noted, "b", gone, there, false), None);
    // The same over a folder that was on record before and held nothing.
    assert_eq!(folder_note(&mut noted, "b", there, gone, true), None);
    assert_eq!(folder_note(&mut noted, "b", gone, there, true), None);
    // An install that ended without making its folder leaves nothing to note either.
    assert_eq!(folder_note(&mut noted, "c", None, gone, true), None);
    assert_eq!(folder_note(&mut noted, "c", gone, gone, false), None);
    assert!(noted.is_empty());

    // Each game for itself; one that is forgotten while missing is not "back" in its next folder.
    assert_eq!(folder_note(&mut noted, "a", there, off, false), Some(Missing));
    assert_eq!(folder_note(&mut noted, "d", there, gone, false), Some(Missing));
    assert_eq!(folder_note(&mut noted, "d", gone, None, false), None);
    assert_eq!(folder_note(&mut noted, "d", None, gone, true), None);
    assert_eq!(folder_note(&mut noted, "d", gone, there, false), None);
    assert_eq!(folder_note(&mut noted, "a", off, there, true), Some(Back));
    // A drive that drops under an install is noted, and noted as back.
    assert_eq!(folder_note(&mut noted, "e", there, off, true), Some(Missing));
    assert_eq!(folder_note(&mut noted, "e", off, off, false), None);
    assert_eq!(folder_note(&mut noted, "e", off, there, false), Some(Back));
}

#[test]
fn an_empty_folder_is_not_forgotten_from_under_what_came_after() {
    let read = Path::new("D:\\Games\\Honkai Star Rail\\China");
    let ended = GameTask::new(TaskKind::Install, "a".into(), "4.8.0".into());
    // Dismissed, and nothing has happened since: forgotten.
    assert!(may_forget(Some(read), read, None, Some(&ended)));
    // As the launcher goes, the task is still on show: itself, no other.
    assert!(may_forget(Some(read), read, Some(&ended), Some(&ended)));
    // While the disk was read, the user began the install again in the same folder.
    let again = GameTask::new(TaskKind::Install, "a".into(), "4.8.0".into());
    assert!(!may_forget(Some(read), read, Some(&again), Some(&ended)));
    // ... or chose another folder, or located the game somewhere.
    assert!(!may_forget(Some(Path::new("E:\\Games\\China")), read, None, Some(&ended)));
    // ... or had the folder forgotten already.
    assert!(!may_forget(None, read, None, Some(&ended)));
    // An install left by the launcher before this one that is not gone
    // on with: forgotten, unless a task is on show for the game by now.
    assert!(may_forget(Some(read), read, None, None));
    assert!(!may_forget(Some(read), read, Some(&again), None));
}

#[test]
fn only_an_install_refused_its_folder_for_a_move_leaves_the_folder_to_the_game_moved_there() {
    let task = |spec: &str| GameTask::pretend(spec, "a".into(), |_| "4.8.0".into()).unwrap();
    let refused = task("install:failed:taken");
    assert!(lost_its_folder(&refused));
    // Another launcher at work in the folder, which is the game's own
    // for all that, and whatever else an install fails over: the
    // folder stays on record, to be tried again in.
    for why in ["busy", "offline", "space", "declined", "other"] {
        assert!(!lost_its_folder(&task(&format!("install:failed:{}", why))), "{}", why);
    }
    // A game that is on record there as installed keeps its folder,
    // whatever was in the way of its task.
    for kind in ["update", "repair", "preload"] {
        assert!(!lost_its_folder(&task(&format!("{}:failed:taken", kind))), "{}", kind);
    }
    assert!(!lost_its_folder(&task("install:downloading:40")) && !lost_its_folder(&task("install:done")));
    // It is still on show when the folder is taken off record: itself,
    // and not an install begun since, nor after another folder was chosen.
    let read = Path::new("D:\\Games\\Honkai Star Rail\\China");
    assert!(may_forget(Some(read), read, Some(&refused), Some(&refused)));
    assert!(!may_forget(Some(read), read, Some(&task("install:preparing")), Some(&refused)));
    assert!(!may_forget(Some(Path::new("E:\\Games\\China")), read, Some(&refused), Some(&refused)));
}

#[test]
fn a_game_is_named_with_its_server_where_it_has_several() {
    let CatalogState::Ready(catalog) = put_together(&sources(), Lang::En, None) else { panic!() };
    // One server: the name says it all.
    assert_eq!(catalog.title_of("c9", Lang::En).as_deref(), Some("name of c9"));
    // Several: which of them, as the list of servers names it.
    assert_eq!(catalog.title_of("g2", Lang::En).as_deref(), Some("name of g2 · Global"));
    assert_eq!(catalog.title_of("c2", Lang::En).as_deref(), Some("name of c2 · Mainland China"));
    assert_eq!(catalog.title_of("b1", Lang::En).as_deref(), Some("name of b1 · Bilibili"));
    assert_eq!(catalog.title_of("g5", Lang::En).as_deref(), Some("name of g4 · JP Server"));
    assert_eq!(catalog.title_of("c2", Lang::Zh).as_deref(), Some("name of c2 · 国服"));
    assert_eq!(catalog.title_of("no such id", Lang::En), None);
}

#[test]
fn a_play_session_is_counted_once_by_whoever_ends_it() {
    let began = Instant::now();
    let from = |since: Instant| Session { since, process: None };
    let mut running = HashMap::from([("a".to_string(), from(began)), ("b".to_string(), from(began + Duration::from_secs(600)))]);
    let mut s = Settings::default();
    s.game("a").playtime_secs = 3600;
    // The launcher shuts down three hours and seven seconds in: both count up to then.
    let quit = began + Duration::from_secs(3 * 3600 + 7);
    for id in ["a", "b"] {
        let secs = end_session(&mut running, id, quit).unwrap();
        count_play(&mut s, id, secs, 1_800_000_000);
    }
    assert_eq!((s.games["a"].playtime_secs, s.games["b"].playtime_secs), (3600 + 3 * 3600 + 7, 3 * 3600 + 7 - 600));
    assert_eq!(s.games["a"].last_played, Some(1_800_000_000));
    assert!(running.is_empty());
    // The game exits a moment later, in the same process: nothing is left for its thread to count.
    assert_eq!(end_session(&mut running, "a", quit + Duration::from_secs(2)), None);
    assert_eq!(s.games["a"].playtime_secs, 4 * 3600 + 7);
    // The usual way round: the game exits, and a shutdown after it finds no session.
    running.insert("a".to_string(), from(began));
    assert_eq!(end_session(&mut running, "a", began + Duration::from_secs(59)), Some(59));
    assert_eq!(end_session(&mut running, "a", began + Duration::from_secs(90)), None);
    // A game that was never started has none, and a clock that reads earlier than the start counts nothing.
    assert_eq!(end_session(&mut running, "c", quit), None);
    running.insert("c".to_string(), from(quit));
    assert_eq!(end_session(&mut running, "c", began), Some(0));
    // A total that is already as large as it can be stays there.
    s.game("b").playtime_secs = u64::MAX - 1;
    count_play(&mut s, "b", 10, 5);
    assert_eq!((s.games["b"].playtime_secs, s.games["b"].last_played), (u64::MAX, Some(5)));
}

#[test]
fn a_session_noted_as_it_goes_is_counted_once_however_it_ends() {
    let began = Instant::now();
    let at = |secs: u64| began + Duration::from_secs(secs);
    let start = || HashMap::from([("a".to_string(), Session { since: began, process: None })]);
    let mut s = Settings::default();
    s.game("a").playtime_secs = 1000;
    s.game("a").last_played = Some(5);
    let mut running = start();
    // Nothing to save while not a second has passed; then the whole of the session each time.
    assert!(!note_play(&mut s, &running, "a", began));
    assert!(note_play(&mut s, &running, "a", at(300)));
    assert!(note_play(&mut s, &running, "a", at(600)) && !note_play(&mut s, &running, "a", at(600)));
    // What the pages go by stays: the play time, to which they add what has passed of the
    // session, and when the game was last played, which has them read its settings again.
    let kept = |s: &Settings| (s.games["a"].playtime_secs, s.games["a"].last_played, s.games["a"].playing_secs);
    assert_eq!(kept(&s), (1000, Some(5), 600));
    assert_eq!(running["a"].since, began);
    // The PC goes off now: the launcher started next has the ten minutes from the file, once.
    let file = serde_json::to_string(&s).unwrap();
    let mut next: Settings = serde_json::from_str(&file).unwrap();
    count_cut_short(&mut next);
    assert_eq!(kept(&next), (1600, Some(5), 0));
    count_cut_short(&mut next);
    assert_eq!(kept(&next), (1600, Some(5), 0));
    // The PC slept for eight hours in between: one note takes the place of the other.
    assert!(note_play(&mut s, &running, "a", at(600 + 8 * 3600)));
    assert_eq!(kept(&s), (1000, Some(5), 600 + 8 * 3600));
    // The game exits, or the launcher goes and hands it over: all of it is counted, and no note is left.
    let secs = end_session(&mut running, "a", at(30_000)).unwrap();
    // A note that comes between the two finds the session ended.
    assert!(!note_play(&mut s, &running, "a", at(30_001)));
    count_play(&mut s, "a", secs, 9);
    assert!(!note_play(&mut s, &running, "a", at(30_002)));
    assert_eq!(kept(&s), (31_000, Some(9), 0));
    count_cut_short(&mut s);
    assert_eq!(kept(&s), (31_000, Some(9), 0));
    // The launcher it was handed to notes only what is still to be counted.
    let running = HashMap::from([("a".to_string(), Session { since: at(30_000), process: None })]);
    assert!(note_play(&mut s, &running, "a", at(30_300)));
    assert_eq!(kept(&s), (31_000, Some(9), 300));
    // A clock that reads earlier than the start notes nothing played.
    assert!(note_play(&mut s, &running, "a", began));
    assert_eq!(kept(&s).2, 0);
}

#[test]
fn a_game_that_did_not_start_is_reported_unless_the_user_said_no() {
    use crate::failure::{marked, Cause};
    let exe = "D:\\Games\\Honkai Star Rail\\China\\StarRail.exe";
    let of_windows = |code: i32| anyhow::Error::new(std::io::Error::from_raw_os_error(code)).context(format!("failed to start {}", exe));
    for lang in Lang::ALL {
        // The prompt for administrator rights answered with No: nothing to tell.
        let declined = marked(Cause::Declined, format!("{} was not started: the Windows prompt was answered with No", exe));
        assert_eq!(not_started_notice(lang, &declined), None, "{:?}", lang);
        // The program is gone (file or folder): where to put that right, and no path.
        let missing = not_started_notice(lang, &of_windows(2)).unwrap();
        assert_eq!(not_started_notice(lang, &of_windows(3)).as_ref(), Some(&missing));
        assert_eq!(missing, i18n::tr(lang, Text::GameProgramMissingRunVerify));
        // Anything else: that it did not start, in the reader's language,
        // and why in the words of Windows, without the path.
        let blocked = of_windows(5);
        let notice = not_started_notice(lang, &blocked).unwrap();
        let lead = i18n::tr1(lang, Text::GameCouldNotStarted, "");
        assert!(notice.starts_with(&lead) && notice.len() > lead.len() && !notice.contains("StarRail.exe"), "{:?}: {}", lang, notice);
        assert!(notice.ends_with(&std::io::Error::from_raw_os_error(5).to_string()), "{:?}: {}", lang, notice);
        // An error Windows had no part in is given as it reads.
        let odd = not_started_notice(lang, &anyhow::anyhow!("game exited with 3")).unwrap();
        assert!(odd.ends_with("game exited with 3") && odd.starts_with(&lead), "{:?}: {}", lang, odd);
    }
    assert_ne!(not_started_notice(Lang::Ja, &of_windows(2)), not_started_notice(Lang::En, &of_windows(2)));
    assert_ne!(not_started_notice(Lang::Ko, &of_windows(2)), not_started_notice(Lang::En, &of_windows(2)));
}

#[test]
fn a_game_asked_for_twice_is_started_once() {
    let asked = Instant::now();
    let mut running = HashMap::new();
    // Chosen in the tray icon's menu: it counts as running from then, before its folder is read.
    assert!(begin_session(&mut running, "a", asked));
    assert_eq!(running["a"].since, asked);
    assert!(running["a"].process.is_none());
    // Chosen again while the drive wakes up, or in the window meanwhile: that start is dropped,
    // and the session that is there stays as it is.
    assert!(!begin_session(&mut running, "a", asked + Duration::from_secs(4)));
    assert_eq!((running.len(), running["a"].since), (1, asked));
    // Another game is its own matter.
    assert!(begin_session(&mut running, "b", asked));
    // Once the game has exited it can be started again.
    assert_eq!(end_session(&mut running, "a", asked + Duration::from_secs(60)), Some(60));
    assert!(begin_session(&mut running, "a", asked + Duration::from_secs(61)));
}

#[test]
fn a_game_left_running_across_a_restart_is_counted_once_and_in_full() {
    // A session of 2 h 30 min in all. An hour in, the launcher is updated: it counts
    // the hour as it goes and leaves the game with its clock set going anew then.
    let began = Instant::now() + Duration::from_secs(10_000);
    let handed_at = 1_800_000_000;
    let mut first = HashMap::from([("a".to_string(), Session { since: began, process: None })]);
    let mut s = Settings::default();
    let quit = began + Duration::from_secs(3600);
    count_play(&mut s, "a", end_session(&mut first, "a", quit).unwrap(), handed_at);
    // The launcher started in its place is there four seconds later and takes the
    // game up from where the first stopped counting, not from its own start.
    let started = quit + Duration::from_secs(4);
    let since = resumed_clock(handed_at, handed_at + 4, started);
    assert_eq!(since, quit);
    let mut second = HashMap::from([("a".to_string(), Session { since, process: None })]);
    // The game exits an hour and a half after the update.
    let exited = quit + Duration::from_secs(5400);
    count_play(&mut s, "a", end_session(&mut second, "a", exited).unwrap(), handed_at + 5400);
    assert_eq!(s.games["a"].playtime_secs, 9000);
    // Updated again while the game still runs: the second launcher counts its part
    // likewise, and nothing is left for the thread that waits in it.
    assert_eq!(end_session(&mut second, "a", exited + Duration::from_secs(1)), None);
    // A clock that was set back between the two launchers: counted from the start of
    // the second, never from a time yet to come.
    assert_eq!(resumed_clock(handed_at, handed_at - 500, started), started);
    // And never from further back than a note is followed at all.
    let longest = Duration::from_secs(handover::FRESH_SECS as u64);
    assert_eq!(resumed_clock(handed_at, handed_at + 86_400, started), started - longest);
    assert_eq!(resumed_clock(i64::MIN, i64::MAX, started), started - longest);
}

#[test]
fn a_game_with_several_servers_is_one_game_on_each() {
    let global = raw(&[("g1", "hk4e_global", &[]), ("g4", "bh3_global", HONKAI)]);
    let entries = entries_of(Source::Global, &global, Lang::En).unwrap();
    let seen: Vec<_> = entries.iter().map(|e| (e.game.id.as_str(), e.package.as_str(), e.server.as_str())).collect();
    assert_eq!(seen, [("g1", "", ""), ("g4", "glb_official", "Europe & Americas"), ("g5", "jp_official", "JP Server"), ("g6", "new_official", "New")]);
    // Each with its own version, executable, picture and settings.
    let jp = &entries[2];
    assert_eq!(jp.branch.as_ref().unwrap().main.as_ref().unwrap().tag, "1.0-g5");
    assert_eq!(jp.config.as_ref().unwrap().exe_file_name, "g5.exe");
    assert_eq!((jp.background.as_str(), jp.product.as_str()), ("https://x/g5.webp", "reg g5"));
    assert_eq!((jp.game.biz.as_str(), jp.key(), jp.game.display.name.as_str()), ("bh3_global", "bh3", "name of g4"));
    assert_eq!(jp.news, (Source::Global, "g5".to_string()));
    // And a folder of its own; the first where it always was.
    let folders: Vec<_> = entries.iter().map(|e| e.folder().to_string_lossy().replace('\\', "/")).collect();
    assert_eq!(folders, ["Genshin Impact/Global", "Honkai Impact 3rd/Global", "Honkai Impact 3rd/Japan", "Honkai Impact 3rd/new_official"]);
    assert_eq!(install_subdir("hk4e_cn", Source::BiliGenshin, ""), PathBuf::from("Genshin Impact").join("Bilibili"));
    assert_eq!(install_subdir("hk4e_cn", Source::China, ""), PathBuf::from("Genshin Impact").join("China"));
    assert_eq!(install_subdir("bh3_global", Source::Global, "..\\up"), PathBuf::from("Honkai Impact 3rd").join("Global"));
}

#[test]
fn the_servers_of_a_game_come_from_every_launcher() {
    let sources = sources();
    assert_eq!(
        listed(&put_together(&sources, Lang::En, None)),
        ["hkrpg: g2 c2", "hk4e: g1 c1 b1", "bh3: g4 g5 g6 c4", "new: c9"],
        "as the launchers list them, the reader's side first"
    );
    assert_eq!(listed(&put_together(&sources, Lang::Zh, None)), ["hkrpg: c2 g2", "hk4e: c1 b1 g1", "bh3: c4 g4 g5 g6", "new: c9"]);
    // Bilibili's edition shows the news and pictures of the game in China.
    let CatalogState::Ready(catalog) = put_together(&sources, Lang::En, None) else { panic!() };
    let bili = &catalog.games[1].servers[2];
    assert_eq!(bili.news, (Source::China, "c1".to_string()));
    assert_eq!((bili.background.as_str(), bili.region()), ("https://x/c1.webp", Region::China));
    assert_eq!(bili.folder(), PathBuf::from("Genshin Impact").join("Bilibili"));
}

#[test]
fn one_launcher_that_answers_is_enough() {
    let mut sources = sources();
    // The side that cannot be reached is missing, the rest is there.
    sources.insert(Source::Global, SourceState::Failed("no route".into()));
    assert_eq!(listed(&put_together(&sources, Lang::En, None)), ["hkrpg: c2", "hk4e: c1 b1", "bh3: c4", "new: c9"]);
    // Bilibili's alone are waited with while the others may still answer.
    sources.insert(Source::China, SourceState::Loading);
    assert!(matches!(put_together(&sources, Lang::En, None), CatalogState::Loading));
    sources.insert(Source::China, SourceState::Failed("no route either".into()));
    assert_eq!(listed(&put_together(&sources, Lang::En, None)), ["hk4e: b1"]);
    // None at all: what went wrong.
    sources.insert(Source::BiliGenshin, SourceState::Failed("nor this".into()));
    assert!(matches!(put_together(&sources, Lang::En, None), CatalogState::Failed(why) if why == "no route"));
    sources.insert(Source::Global, SourceState::Loading);
    assert!(matches!(put_together(&sources, Lang::En, None), CatalogState::Loading));
}

/// What the settings of somebody on the side `region` have, with these
/// servers chosen or installed and this game being shown.
fn awaited(region: Region, ids: &[&str], game: Option<&str>) -> Awaited {
    Awaited { region, ids: ids.iter().map(|id| id.to_string()).collect(), game: game.map(str::to_string), hidden: BTreeSet::new(), old: false }
}

#[test]
fn a_launcher_is_waited_for_only_where_it_could_change_what_is_shown() {
    let all = ["hkrpg: g2 c2", "hk4e: g1 c1 b1", "bh3: g4 g5 g6 c4", "new: c9"];
    // Global, China and Bilibili's Genshin are kept from last time; the
    // other two of Bilibili's have never answered, and may never.
    let sources = sources();
    let shown = |who: &Awaited| listed(&put_together(&sources, Lang::En, Some(who)));
    let waits = |who: &Awaited, sources: &HashMap<Source, SourceState>| matches!(put_together(sources, Lang::En, Some(who)), CatalogState::Loading);
    // Nothing chosen: at once. So with games chosen and installed that
    // the launchers heard from have, Bilibili's edition included.
    assert_eq!(shown(&awaited(Region::China, &[], None)), all);
    assert_eq!(shown(&awaited(Region::Global, &["c2", "b1", "g5"], Some("bh3"))), all);
    // A server chosen or installed that none of them names may be one
    // of a launcher yet to answer: the game is not shown elsewhere first.
    assert!(waits(&awaited(Region::China, &["c2", "b2"], Some("hkrpg")), &sources));
    // Nor is another game shown in place of the one chosen.
    assert!(waits(&awaited(Region::China, &[], Some("nap")), &sources));
    // Once that launcher has answered, there is nothing left to wait for.
    let mut answered = sources;
    answered.insert(Source::BiliStarRail, ready(Source::BiliStarRail, &raw(&[("b2", "hkrpg_cn", &[])])));
    assert!(!waits(&awaited(Region::China, &["c2", "b2"], Some("hkrpg")), &answered));

    // The side the games begin on is waited for: its own launcher...
    let mut sources = answered;
    sources.insert(Source::China, SourceState::Loading);
    assert!(waits(&awaited(Region::China, &[], None), &sources));
    // ... and not the other side's, which only adds servers.
    assert_eq!(listed(&put_together(&sources, Lang::En, Some(&awaited(Region::Global, &["g1"], Some("hk4e"))))), ["hkrpg: g2 b2", "hk4e: g1 b1", "bh3: g4 g5 g6"]);
    // Unless a game is installed there.
    assert!(waits(&awaited(Region::Global, &["g1", "c4"], Some("hk4e")), &sources));
    // Nor is this side's own waited for where the game shown is on
    // record on a server already known, or has one chosen: that is
    // where it is shown whatever this side's launcher says. With the
    // game chosen, and with none chosen, which is Genshin Impact.
    let elsewhere = ["hkrpg: g2 b2", "hk4e: g1 b1", "bh3: g4 g5 g6"];
    assert_eq!(listed(&put_together(&sources, Lang::En, Some(&awaited(Region::China, &["g1"], Some("hk4e"))))), elsewhere);
    assert_eq!(listed(&put_together(&sources, Lang::En, Some(&awaited(Region::China, &["g1"], None)))), elsewhere);
    assert!(!waits(&awaited(Region::China, &["b2"], Some("hkrpg")), &sources), "Bilibili's edition is a server like another");
    let off_the_rail = |keys: &[&str], who: Awaited| Awaited { hidden: keys.iter().map(|key| key.to_string()).collect(), ..who };
    assert!(!waits(&off_the_rail(&["bh3"], awaited(Region::China, &["g1"], None)), &sources), "another game is off the rail");
    // Another game than the one on record: its server is this side's.
    assert!(waits(&awaited(Region::China, &["g1"], Some("hkrpg")), &sources));
    // Genshin Impact is off the rail and no game is chosen: the first
    // on the rail is shown, which this side's launcher may yet name.
    assert!(waits(&off_the_rail(&["hk4e"], awaited(Region::China, &["g1"], None)), &sources));
    assert!(waits(&off_the_rail(&["hk4e"], awaited(Region::China, &["g1"], Some("hk4e"))), &sources));
    // Nor is it known which game is shown while that is kept as old
    // versions kept it, by an id only this side's launcher can read:
    // of the game being shown, or of one taken off the rail.
    assert!(waits(&Awaited { old: true, ..awaited(Region::China, &["g1"], None) }, &sources));
    assert!(waits(&off_the_rail(&["c1"], awaited(Region::China, &["g1"], Some("hk4e"))), &sources));
    // A launcher that has failed is not waited for: it has answered.
    sources.insert(Source::China, SourceState::Failed("no route".into()));
    sources.insert(Source::BiliZenless, SourceState::Failed("gone".into()));
    assert!(!waits(&awaited(Region::China, &["c4"], Some("new")), &sources), "all have answered");
    // The first run: nothing is kept, and the first answer is the other side's.
    let mut first = HashMap::from([(Source::Global, ready(Source::Global, &raw(&[("g1", "hk4e_global", &[])])))]);
    assert!(waits(&awaited(Region::China, &[], None), &first));
    first.insert(Source::China, ready(Source::China, &raw(&[("c1", "hk4e_cn", &[])])));
    assert_eq!(listed(&put_together(&first, Lang::Zh, Some(&awaited(Region::China, &[], None)))), ["hk4e: c1 g1"], "Bilibili's are not waited for");
    // Nobody is waited for once the moment is over.
    first.remove(&Source::China);
    assert_eq!(listed(&put_together(&first, Lang::Zh, None)), ["hk4e: g1"]);
}

#[test]
fn what_the_settings_have_says_whom_to_wait_for() {
    let mut s = Settings { region: Region::China, selected_game: Some("hkrpg".into()), ..Settings::default() };
    s.servers.insert("hkrpg".into(), "b2".into());
    s.game("c1").install_path = Some(PathBuf::from("D:\\Games\\Genshin Impact\\China"));
    // Play time and the like of a game that is on record nowhere.
    s.game("g4").playtime_secs = 60;
    s.hidden_games.insert("bh3".into());
    // What an old version kept of the other side says nothing here.
    s.selected.insert("global".into(), "g2".into());
    let who = Awaited::of(&s);
    assert_eq!((who.region, who.game.as_deref(), who.old), (Region::China, Some("hkrpg"), false));
    assert_eq!(who.hidden.iter().collect::<Vec<_>>(), ["bh3"]);
    let mut ids = who.ids.clone();
    ids.sort();
    assert_eq!(ids, ["b2", "c1"]);
    // The game an old version kept by its id on this side is not known
    // by its key until a launcher has named that id.
    s.selected.insert("cn".into(), "c2".into());
    assert!(!Awaited::of(&s).old, "a game chosen since comes first");
    s.selected_game = None;
    assert!(Awaited::of(&s).old);
}

#[test]
fn what_went_wrong_stays_on_show_while_the_launchers_are_asked_again() {
    // No launcher could be reached, and nothing is kept from last time.
    let mut sources: HashMap<Source, SourceState> = Source::ALL.into_iter().map(|s| (s, SourceState::Failed("no route".into()))).collect();
    let who = awaited(Region::China, &[], None);
    let failed = put_together(&sources, Lang::Zh, Some(&who));
    assert!(matches!(&failed, CatalogState::Failed(why) if why == "no route"));
    // A minute later all are asked again. That is a wait, which does
    // not take the place of the page that says what went wrong.
    for source in Source::ALL {
        sources.insert(source, SourceState::Loading);
    }
    let asking = put_together(&sources, Lang::Zh, Some(&who));
    assert!(matches!(asking, CatalogState::Loading) && !takes_the_place(Some(&failed), &asking));
    // The other side's launcher is the first to answer: its servers
    // are not shown before this side's own has answered.
    sources.insert(Source::Global, ready(Source::Global, &raw(&[("g1", "hk4e_global", &[])])));
    let first = put_together(&sources, Lang::Zh, Some(&who));
    assert!(matches!(first, CatalogState::Loading) && !takes_the_place(Some(&failed), &first));
    sources.insert(Source::China, ready(Source::China, &raw(&[("c1", "hk4e_cn", &[])])));
    let both = put_together(&sources, Lang::Zh, Some(&who));
    assert_eq!(listed(&both), ["hk4e: c1 g1"]);
    assert!(takes_the_place(Some(&failed), &both));
    // Had this side's own taken too long, the other's would have done.
    sources.insert(Source::China, SourceState::Loading);
    let late = put_together(&sources, Lang::Zh, None);
    assert_eq!(listed(&late), ["hk4e: g1"]);
    assert!(takes_the_place(Some(&failed), &late));
    // Unreachable once more: what went wrong this time is what is said.
    assert!(takes_the_place(Some(&failed), &CatalogState::Failed("no route yet".into())));
    // Anywhere else a wait is shown as one: at the start, after Retry.
    assert!(takes_the_place(None, &asking) && takes_the_place(Some(&asking), &asking) && takes_the_place(Some(&both), &asking));
}

#[test]
fn a_launcher_that_could_not_be_reached_is_due_again_in_a_minute() {
    let ago = |secs: u64| Instant::now() - Duration::from_secs(secs);
    let mut asked = HashMap::new();
    assert!(Asked::due(asked.get(&Source::China)), "never asked");
    assert_eq!(next_retry(&asked), None);
    // One that is being asked, or has answered: nothing to wake up for.
    asked.insert(Source::Global, Asked { at: ago(50), ok: true });
    assert!(!Asked::due(asked.get(&Source::Global)));
    assert_eq!(next_retry(&asked), None);
    // The one that failed first is the next.
    asked.insert(Source::China, Asked { at: ago(20), ok: false });
    asked.insert(Source::BiliGenshin, Asked { at: ago(50), ok: false });
    assert!(!Asked::due(asked.get(&Source::BiliGenshin)));
    let next = next_retry(&asked).unwrap();
    assert!(next <= RETRY - Duration::from_secs(50) && next > RETRY - Duration::from_secs(55), "{:?}", next);
    asked.insert(Source::BiliGenshin, Asked { at: ago(61), ok: false });
    assert!(Asked::due(asked.get(&Source::BiliGenshin)));
    assert_eq!(next_retry(&asked), Some(Duration::ZERO));
}

#[test]
fn an_answer_is_kept_whole_by_as_many_as_keep_it_at_once() {
    let scratch = Scratch::new("kept");
    let path = scratch.0.join("api").join("catalog-cn-zh-cn.json");
    let answer = raw(&[("c2", "hkrpg_cn", &[]), ("c1", "hk4e_cn", &[])]);
    // A retry while the first try is still out, and then some.
    std::thread::scope(|threads| {
        for _ in 0..8 {
            threads.spawn(|| {
                for _ in 0..20 {
                    keep_at(&path, &answer);
                }
            });
        }
    });
    let back: RawCatalog = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    assert_eq!(serde_json::to_vec(&back).unwrap(), serde_json::to_vec(&answer).unwrap());
    let left: Vec<_> = std::fs::read_dir(path.parent().unwrap()).unwrap().map(|e| e.unwrap().file_name()).collect();
    assert_eq!(left, ["catalog-cn-zh-cn.json"], "nothing beside it");
}
