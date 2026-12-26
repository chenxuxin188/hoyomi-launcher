use super::*;
use super::debug::debug_action_allowed;

#[test]
fn a_tile_shows_the_task_that_asks_for_the_user_first() {
    use TaskKind::*;
    // Whose task it is does not matter here: see the test after this one.
    let mark = |tasks: &[(TaskKind, Phase, bool, Option<f32>)]| tile_mark(tasks.iter().map(|t| ((), t.0, t.1, t.2, t.3))).map(|(_, kind, mark)| (kind, mark));
    assert_eq!(mark(&[]), None);
    assert_eq!(mark(&[(Install, Phase::Downloading, false, Some(0.4))]), Some((Install, TileMark::Working(Some(0.4)))));
    assert_eq!(mark(&[(Preload, Phase::Downloading, true, Some(0.4))]), Some((Preload, TileMark::Paused(Some(0.4)))));
    assert_eq!(mark(&[(Repair, Phase::Preparing, false, None)]), Some((Repair, TileMark::Working(None))));
    assert_eq!(mark(&[(Update, Phase::Finalizing, false, None)]), Some((Update, TileMark::Working(None))));
    // Held back while a game is played, from before it downloads and
    // after: it reads files and finishes all the same, and is at work.
    assert_eq!(mark(&[(Repair, Phase::Preparing, true, None)]), Some((Repair, TileMark::Working(None))));
    assert_eq!(mark(&[(Repair, Phase::Scanning, true, Some(0.3))]), Some((Repair, TileMark::Working(Some(0.3)))));
    assert_eq!(mark(&[(Install, Phase::Reusing, true, Some(0.1))]), Some((Install, TileMark::Working(Some(0.1)))));
    assert_eq!(mark(&[(Update, Phase::Finalizing, true, None)]), Some((Update, TileMark::Working(None))));
    // As for staying awake: a task is marked as resting where it rests.
    for phase in [Phase::Preparing, Phase::Scanning, Phase::Reusing, Phase::Downloading, Phase::Finalizing] {
        let resting = matches!(mark(&[(Update, phase, true, None)]), Some((_, TileMark::Paused(_))));
        assert_eq!(resting, !crate::awake::at_work(phase, true), "{:?}", phase);
    }
    assert_eq!(mark(&[(Update, Phase::Failed, false, None)]), Some((Update, TileMark::Failed)));
    assert_eq!(mark(&[(Move, Phase::Done, false, None)]), Some((Move, TileMark::Finished)));
    // One the user stopped is gone with the next layout: no mark for it.
    assert_eq!(mark(&[(Install, Phase::Cancelled, false, None)]), None);
    // Two servers of one game: a failure before work under way, that
    // before a paused one, and one that is finished last, in any order.
    let failed = (Update, Phase::Failed, false, None);
    let working = (Install, Phase::Scanning, false, Some(0.1));
    let paused = (Preload, Phase::Downloading, true, Some(0.9));
    let done = (Repair, Phase::Done, false, None);
    assert_eq!(mark(&[done, paused, working, failed]), Some((Update, TileMark::Failed)));
    assert_eq!(mark(&[failed, working, paused, done]), Some((Update, TileMark::Failed)));
    assert_eq!(mark(&[done, paused, working]), Some((Install, TileMark::Working(Some(0.1)))));
    assert_eq!(mark(&[paused, done]), Some((Preload, TileMark::Paused(Some(0.9)))));
    assert_eq!(mark(&[done, (Install, Phase::Cancelled, false, None)]), Some((Repair, TileMark::Finished)));
}

#[test]
fn a_debug_action_that_deletes_and_asks_nobody_is_only_for_a_run_on_its_own_data_folder() {
    // With the user's own settings, the game shown is the user's own,
    // and so are the shortcuts, the install record and the cache that
    // go with the launcher. So is the game that would be moved into a
    // test's folder, or put on record there in place of where it is.
    for action in ["uninstall-now", "uninstall-launcher", "convert", "move=D:\\scratch\\game", "install-here=D:\\scratch\\game", "move=", "install-here="] {
        assert!(!debug_action_allowed(action, false), "{}", action);
        assert!(debug_action_allowed(action, true), "{}", action);
    }
    // What asks first, deletes nothing or can be gone on with is for
    // any run: the dialogs that a move and an install are confirmed in
    // among them.
    for action in ["discard", "forget", "install", "convert-dialog", "move", "move-dialog=D:\\scratch\\game", "repair", "play", "toast=hello", "page=game", "tasks=install:downloading:40"] {
        assert!(debug_action_allowed(action, false) && debug_action_allowed(action, true), "{}", action);
    }
}

#[test]
fn a_voice_pack_is_as_large_as_all_the_packages_of_its_language() {
    let package = |field: &str, installed: u64| PackageSize { field: field.into(), download: installed / 2, installed };
    let sizes = [package("game", 60_000), package("ja-jp", 9_000), package("ja-jp-extra", 500), package("zh-cn", 7_000), package("zh-cnx", 1), package("en-us", 8_000)];
    assert_eq!(pack_size(&sizes, "ja-jp"), 9_500);
    assert_eq!(pack_size(&sizes, "zh-cn"), 7_000);
    // Not one whose name only begins alike, and none for a language the game has no pack of.
    assert_eq!(pack_size(&sizes, "ko-kr"), 0);
    assert_eq!(pack_size(&sizes, "game"), 60_000);
    assert_eq!(pack_size(&[], "ja-jp"), 0);
}

#[test]
fn voice_packs_are_not_ticked_under_a_first_install_at_work() {
    use TaskKind::*;
    // Not installed, and the install took its packs as it began.
    for phase in [Phase::Preparing, Phase::Scanning, Phase::Reusing, Phase::Downloading, Phase::Finalizing] {
        assert!(packs_are_fixed(false, Some((Install, phase))), "{:?}", phase);
    }
    // Whatever it is that fetches the game: going on with an install, taking over a folder.
    assert!(packs_are_fixed(false, Some((Update, Phase::Downloading))));
    assert!(packs_are_fixed(false, Some((Repair, Phase::Scanning))));
    // Stopped, failed or not begun: the ticks are what the next try goes by.
    assert!(!packs_are_fixed(false, None));
    for phase in [Phase::Failed, Phase::Cancelled, Phase::Done] {
        assert!(!packs_are_fixed(false, Some((Install, phase))), "{:?}", phase);
    }
    // A move of what was fetched so far fetches nothing.
    assert!(!packs_are_fixed(false, Some((Move, Phase::Downloading))));
    // Installed: the ticks are a wish that Apply carries out, and are
    // kept from nobody, whatever is at work.
    assert!(!packs_are_fixed(true, None));
    assert!(!packs_are_fixed(true, Some((Update, Phase::Downloading))));
    assert!(!packs_are_fixed(true, Some((Preload, Phase::Downloading))));
}

#[test]
fn the_install_dialog_opens_with_the_packs_ticked_before() {
    let offered = || vec!["zh-cn".to_string(), "en-us".to_string(), "ja-jp".to_string(), "ko-kr".to_string()];
    let ticked = |packs: Vec<(String, bool)>| -> Vec<String> { packs.into_iter().filter(|(_, on)| *on).map(|(l, _)| l).collect() };
    let of = |before: &[&str]| ticked(proposed_packs(offered(), &before.iter().map(|l| l.to_string()).collect::<Vec<_>>(), "en-us"));
    // Nothing was ever ticked for the game: the launcher's language.
    assert_eq!(of(&[]), ["en-us"]);
    // What was ticked on the game's page, in the order the server has them, and nothing besides.
    assert_eq!(of(&["ja-jp", "zh-cn"]), ["zh-cn", "ja-jp"]);
    assert_eq!(of(&["ko-kr"]), ["ko-kr"]);
    // A pack this server does not offer says nothing; with others, they count.
    assert_eq!(of(&["th-th"]), ["en-us"]);
    assert_eq!(of(&["th-th", "ja-jp"]), ["ja-jp"]);
    // Every pack is listed, ticked or not, and a game without voice packs has none.
    assert_eq!(proposed_packs(offered(), &[], "en-us").len(), 4);
    assert!(proposed_packs(Vec::new(), &["ja-jp".to_string()], "en-us").is_empty());
}

#[test]
fn look_ups_that_hang_leave_threads_for_what_is_on_the_disk() {
    let rt = runtime().unwrap();
    // As many as are asked at once at the start, none of which answers.
    for _ in 0..20 {
        rt.spawn_blocking(|| std::thread::sleep(Duration::from_secs(3)));
    }
    let began = Instant::now();
    rt.block_on(rt.spawn_blocking(|| ())).unwrap();
    assert!(began.elapsed() < Duration::from_secs(1), "{:?}", began.elapsed());
    // Not waited for: they do nothing.
    rt.shutdown_background();
}

#[test]
fn a_paused_download_is_looked_at_once_a_second() {
    use Phase::*;
    // In the window that is being worked in, and not yet at rest.
    let after = |tasks: &[(Phase, bool)], playing: bool| repaint_after(tasks.iter().map(|(phase, paused)| (*phase, *paused, false)), playing, true);
    let (often, seldom) = (Some(Duration::from_millis(250)), Some(Duration::from_secs(1)));
    assert_eq!(after(&[], false), None, "nothing going on: not laid out until something asks");
    assert_eq!(after(&[(Done, false), (Failed, false), (Cancelled, true)], false), None);
    assert_eq!(after(&[], true), Some(Duration::from_secs(30)), "the play time");
    assert_eq!(after(&[(Downloading, false)], true), often);
    assert_eq!(after(&[(Downloading, true)], false), seldom);
    assert_eq!(after(&[(Downloading, true), (Done, false)], true), seldom);
    // One at work among paused ones is what counts.
    assert_eq!(after(&[(Downloading, true), (Downloading, false)], false), often);
    // A pause stops a download and nothing else: what reads files or
    // finishes goes on, and is shown going on.
    for phase in [Preparing, Scanning, Reusing, Finalizing] {
        assert_eq!(after(&[(phase, true)], false), often, "{:?}", phase);
    }
}

#[test]
fn a_window_is_not_laid_out_by_the_clock_for_what_does_not_change() {
    use Phase::*;
    let (often, seldom) = (Some(Duration::from_millis(250)), Some(Duration::from_secs(1)));
    let after = |tasks: &[(Phase, bool, bool)], playing: bool, focused: bool| repaint_after(tasks.iter().copied(), playing, focused);
    let (working, paused, at_rest) = ((Downloading, false, false), (Downloading, true, false), (Downloading, true, true));
    // A download at rest: nothing until its pause is lifted, in front or behind.
    for focused in [true, false] {
        assert_eq!(after(&[at_rest], false, focused), None);
        assert_eq!(after(&[at_rest, at_rest, (Done, false, false)], false, focused), None);
        // The play time goes on counting beside it.
        assert_eq!(after(&[at_rest], true, focused), Some(Duration::from_secs(30)));
        // Still running down: looked at until it has.
        assert_eq!(after(&[paused], false, focused), seldom);
        assert_eq!(after(&[at_rest, paused], true, focused), seldom);
    }
    // At work: four looks a second in the window worked in, one behind others.
    for phase in [Preparing, Scanning, Reusing, Downloading, Finalizing] {
        assert_eq!(after(&[(phase, false, false)], false, true), often, "{:?}", phase);
        assert_eq!(after(&[(phase, false, false)], true, false), seldom, "{:?}", phase);
    }
    assert_eq!(after(&[at_rest, working], false, true), often);
    assert_eq!(after(&[at_rest, working], false, false), seldom);
    assert_eq!(after(&[], false, false), None);
}

#[test]
fn a_window_is_given_the_size_its_monitor_has_room_for() {
    use WindowSize::*;
    let fit = |locked, size, work, now: [f32; 2]| fit_target(locked, size, work, Vec2::from(now), Vec2::from(now), false).map(|v| [v.x, v.y]);
    // Locked at 1600 x 900 on a monitor with room for it, then on a
    // laptop's screen at 150% (1280 x 688 points of room): none of the
    // sizes fits there, so all of the room.
    let (big, full_hd, laptop) = (Some([2560.0, 1400.0]), Some([1920.0, 1040.0]), Some([1280.0, 688.0]));
    assert_eq!(fit(true, W1600, full_hd, [1600.0, 900.0]), None, "has the size already");
    assert_eq!(fit(true, W1600, full_hd, [1600.4, 899.6]), None, "to within a point");
    assert_eq!(fit(true, W1600, laptop, [1600.0, 900.0]), Some([1280.0, 688.0]));
    // Back on the first monitor: the size chosen in the settings again.
    assert_eq!(fit(true, W1600, full_hd, [1280.0, 688.0]), Some([1600.0, 900.0]));
    // The largest size that does fit, where the chosen one does not.
    assert_eq!(fit(true, W1920, full_hd, [1920.0, 1080.0]), Some([1600.0, 900.0]));
    assert_eq!(fit(true, W1920, big, [1600.0, 900.0]), Some([1920.0, 1080.0]));
    // Room not known: the chosen size.
    assert_eq!(fit(true, W1600, None, [1280.0, 720.0]), Some([1600.0, 900.0]));
    assert_eq!(fit(true, W1600, None, [1600.0, 900.0]), None);
    // A free window keeps the size it was dragged to where that fits,
    // and is brought down to the room there is where it does not.
    assert_eq!(fit(false, W1280, full_hd, [1500.0, 800.0]), None);
    assert_eq!(fit(false, W1280, laptop, [1500.0, 800.0]), Some([1280.0, 688.0]));
    assert_eq!(fit(false, W1280, laptop, [1100.0, 800.0]), Some([1100.0, 688.0]));
    assert_eq!(fit(false, W1280, None, [3000.0, 2000.0]), None);
    // Not below the smallest it can be dragged to: Windows would not
    // make it so, and it would be asked for again and again.
    assert_eq!(fit(false, W1280, Some([1024.0, 728.0]), [1500.0, 800.0]), Some([1040.0, 728.0]));
    assert_eq!(fit(false, W1280, Some([1024.0, 600.0]), [1040.0, 620.0]), None);
    // Made smaller for a monitor, it gets the size it had back where
    // there is room for it again, or as much of it as there is room for.
    let back = |work, now: [f32; 2]| fit_target(false, W1280, work, Vec2::from(now), egui::vec2(1500.0, 800.0), false).map(|v| [v.x, v.y]);
    assert_eq!(back(full_hd, [1280.0, 688.0]), Some([1500.0, 800.0]));
    assert_eq!(back(Some([1400.0, 1000.0]), [1280.0, 688.0]), Some([1400.0, 800.0]));
    assert_eq!(back(laptop, [1280.0, 688.0]), None);
    assert_eq!(back(None, [1280.0, 688.0]), None, "room not known: left as it is");
    // Maximized: a free one is Windows' to fit, a locked one is not left so.
    let maximized = |locked, now: [f32; 2]| fit_target(locked, W1280, full_hd, Vec2::from(now), Vec2::from(now), true).map(|v| [v.x, v.y]);
    assert_eq!(maximized(false, [1920.0, 1040.0]), None);
    assert_eq!(maximized(true, [1920.0, 1040.0]), Some([1280.0, 720.0]));
}

#[test]
fn a_window_back_from_the_tray_still_knows_the_size_it_was_left_at() {
    let (full_hd, laptop) = (Some([1920.0, 1040.0]), Some([1280.0, 688.0]));
    // Left at 1500 x 820, made 1280 x 688 for a laptop's screen, closed
    // to the tray and opened again: a new window of that smaller size,
    // on its first layout, with the settings to say what it was.
    let (left_at, now) = (Some([1500.0, 820.0]), egui::vec2(1280.0, 688.0));
    let first = |work| {
        let wanted = wanted_size(None, left_at, now);
        let target = fit_target(false, WindowSize::W1280, work, now, wanted, false);
        (target.map(|v| [v.x, v.y]), smaller_than_wanted(wanted, target, now))
    };
    // Still on the laptop's screen: it stays as it is, and what it
    // remembers keeps that size from being taken for the user's.
    assert_eq!(first(laptop), (None, Some((egui::vec2(1500.0, 820.0), now, now))));
    assert_eq!(first(None), (None, Some((egui::vec2(1500.0, 820.0), now, now))), "room not known");
    // On a monitor with the room, the laptop having been docked while
    // the launcher was in the tray: the size it was left at, at once.
    assert_eq!(first(full_hd), (Some([1500.0, 820.0]), None));
    assert_eq!(first(Some([1400.0, 1000.0])), (Some([1400.0, 820.0]), Some((egui::vec2(1500.0, 820.0), egui::vec2(1400.0, 820.0), now))));
    // What a window remembers itself comes before the settings, which
    // are asked on its first layout only; with neither, the size it has.
    let remembered = egui::vec2(1600.0, 900.0);
    assert_eq!(wanted_size(Some(remembered), left_at, now), remembered);
    assert_eq!(wanted_size(None, None, now), now);
    // An ordinary start: made at the size it was left at, to within the
    // rounding of a scaled screen, so there is nothing to remember.
    let started = egui::vec2(1500.4, 819.6);
    let wanted = wanted_size(None, left_at, started);
    assert_eq!(fit_target(false, WindowSize::W1280, full_hd, started, wanted, false), None);
    assert_eq!(smaller_than_wanted(wanted, None, started), None);
    // Never below the smallest a window can be dragged to.
    assert_eq!(wanted_size(None, Some([800.0, 500.0]), now), Vec2::from(MIN_SIZE));
}

#[test]
fn a_work_area_is_another_only_when_it_differs_by_a_point() {
    assert!(same_area(None, None));
    assert!(same_area(Some([1280.0, 688.0]), Some([1280.4, 687.5])));
    assert!(!same_area(Some([1280.0, 688.0]), Some([1280.0, 720.0])));
    assert!(!same_area(Some([1280.0, 688.0]), Some([1920.0, 688.0])));
    assert!(!same_area(Some([1280.0, 688.0]), None));
    assert!(!same_area(None, Some([1280.0, 688.0])));
    assert_eq!(area_named("1280x688"), Some([1280.0, 688.0]));
    assert_eq!(area_named("real"), None);
    assert_eq!(area_named("1280x"), None);
}

#[test]
fn the_keys_that_zoom_a_browser_leave_the_interface_as_it_is() {
    let ctx = egui::Context::default();
    setup_style(&ctx);
    assert!(!ctx.options(|o| o.zoom_with_keyboard));
    // Ctrl and plus, then Ctrl and minus, as the keyboard sends them.
    for key in [egui::Key::Plus, egui::Key::Equals, egui::Key::Minus] {
        let modifiers = egui::Modifiers::COMMAND | egui::Modifiers::CTRL;
        let press = egui::Event::Key { key, physical_key: None, pressed: true, repeat: false, modifiers };
        let input = egui::RawInput { modifiers, events: vec![press], ..Default::default() };
        let _ = ctx.run(input, |_| {});
        let _ = ctx.run(egui::RawInput::default(), |_| {});
        assert_eq!(ctx.zoom_factor(), 1.0, "{:?}", key);
    }
}

#[test]
fn a_key_is_for_the_open_list_or_field_before_the_page_behind_it() {
    let ctx = egui::Context::default();
    let id = egui::Id::new("list");
    let page = |ctx: &egui::Context| {
        egui::CentralPanel::default().show(ctx, |ui| {
            let button = ui.button("open");
            egui::popup_below_widget(ui, id, &button, egui::PopupCloseBehavior::CloseOnClick, |ui| ui.label("choice"));
            ui.add(egui::TextEdit::singleline(&mut String::new()).id(egui::Id::new("field")));
        });
    };
    let escape = || {
        let press = egui::Event::Key { key: egui::Key::Escape, physical_key: None, pressed: true, repeat: false, modifiers: Default::default() };
        egui::RawInput { events: vec![press], ..Default::default() }
    };
    let opens: [fn(&egui::Context, egui::Id); 2] = [|ctx, id| ctx.memory_mut(|m| m.open_popup(id)), |ctx, _| ctx.memory_mut(|m| m.request_focus(egui::Id::new("field")))];
    for open in opens {
        let _ = ctx.run(Default::default(), page);
        assert!(!takes_keys(&ctx));
        open(&ctx, id);
        let _ = ctx.run(Default::default(), page);
        // What the frame with the key in it is told by the one before ...
        assert!(takes_keys(&ctx));
        let _ = ctx.run(escape(), page);
        // ... for by its end there is nothing left to see of it.
        assert!(!takes_keys(&ctx));
    }
}

#[test]
fn a_download_that_is_over_is_shown_finishing() {
    let pretend = |spec: &str| GameTask::pretend(spec, "x".into(), |_| "4.8.0".into()).unwrap();
    assert_eq!(shown_phase(&pretend("install:downloading:99")), Phase::Downloading);
    let settling = pretend("install:settling");
    assert_eq!((settling.phase(), shown_phase(&settling)), (Phase::Downloading, Phase::Finalizing));
    assert_eq!(shown_phase(&pretend("install:scanning:50")), Phase::Scanning);
}

#[test]
fn a_mark_says_which_server_its_task_is_on() {
    use TaskKind::*;
    let failed = |server| (server, Install, Phase::Failed, false, None);
    let working = |server| (server, Update, Phase::Downloading, false, Some(0.5));
    let done = |server| (server, Install, Phase::Done, false, None);
    // The game is shown on "cn", which is given first; the failure is on "global".
    assert_eq!(tile_mark([working("cn"), failed("global")].into_iter()), Some(("global", Install, TileMark::Failed)));
    assert_eq!(tile_mark([done("global")].into_iter()), Some(("global", Install, TileMark::Finished)));
    // Two that ask alike: the one on the server shown.
    assert_eq!(tile_mark([failed("cn"), failed("global")].into_iter()).map(|m| m.0), Some("cn"));
    assert_eq!(tile_mark([working("cn"), working("bilibili"), done("global")].into_iter()).map(|m| m.0), Some("cn"));
    // In words: the server is named for a game that has several, and only then.
    let text = mark_text(Lang::En, Install, TileMark::Failed);
    assert_eq!(tile_hover("Genshin Impact", Some("Global"), &text), "Genshin Impact\nGlobal · Installing failed");
    assert_eq!(tile_hover("Petit Planet", None, &text), "Petit Planet\nInstalling failed");
}

#[test]
fn a_mark_is_put_in_words_for_every_language() {
    for lang in Lang::ALL {
        let said: Vec<String> = [TileMark::Working(Some(0.372)), TileMark::Working(None), TileMark::Paused(Some(0.5)), TileMark::Failed, TileMark::Finished]
            .into_iter()
            .map(|mark| mark_text(lang, TaskKind::Update, mark))
            .collect();
        assert!(said[0].ends_with(" 37%"), "{:?}: {}", lang, said[0]);
        assert!(said.iter().all(|s| s.contains(task_title(lang, TaskKind::Update)) && !s.contains("{}")), "{:?}: {:?}", lang, said);
        let mut unique = said.clone();
        unique.sort();
        unique.dedup();
        assert_eq!(unique.len(), said.len(), "{:?}: {:?}", lang, said);
    }
    assert_eq!(mark_text(Lang::En, TaskKind::Preload, TileMark::Paused(None)), "Pre-download · paused");
    assert_eq!(mark_text(Lang::Zh, TaskKind::Install, TileMark::Failed), "安装失败");
}

#[test]
fn a_row_of_the_games_list_says_what_goes_on_or_how_the_game_stands() {
    use Standing::*;
    let note = |mark, playing, standings: &[Standing]| row_note(Lang::En, mark, playing, standings, false);
    // Not on this PC, on any server: nothing to say.
    assert_eq!(note(None, false, &[Absent, Absent]), None);
    assert_eq!(note(None, false, &[]), None);
    // The best of its servers speaks for the game.
    assert_eq!(note(None, false, &[Absent, Begun, Installed]).as_deref(), Some("Installed"));
    assert_eq!(note(None, false, &[Unreachable, Begun]).as_deref(), Some("Unfinished"));
    assert_eq!(note(None, false, &[Absent, Unreachable]).as_deref(), Some("Folder unreachable"));
    // What is going on comes before how it stands: a task as its tile
    // has it, then the game being played.
    let failed = Some((TaskKind::Update, TileMark::Failed));
    assert_eq!(note(failed, true, &[Installed]).as_deref(), Some("Updating failed"));
    assert_eq!(note(Some((TaskKind::Install, TileMark::Working(Some(0.3)))), false, &[Begun]).as_deref(), Some("Installing 30%"));
    assert_eq!(note(None, true, &[Installed]).as_deref(), Some("Running"));
    // What an uninstall that was cut short left is no install to go
    // on with, and is not called one: as the game's card and the list
    // of its servers have it.
    let removing = |mark, playing, standings: &[Standing]| row_note(Lang::En, mark, playing, standings, true);
    assert_eq!(removing(None, false, &[Begun]).as_deref(), Some("Uninstall unfinished"));
    assert_eq!(removing(None, false, &[Unreachable, Begun, Absent]).as_deref(), Some("Uninstall unfinished"));
    // It says nothing of a game that stands otherwise, or has something going on.
    assert_eq!(removing(None, false, &[Begun, Installed]).as_deref(), Some("Installed"));
    assert_eq!(removing(None, false, &[Unreachable]).as_deref(), Some("Folder unreachable"));
    assert_eq!(removing(None, false, &[Absent]), None);
    assert_eq!(removing(None, true, &[Begun]).as_deref(), Some("Running"));
    for lang in Lang::ALL {
        let said = [row_note(lang, None, true, &[], false), row_note(lang, None, false, &[Installed], false), row_note(lang, None, false, &[Begun], false), row_note(lang, None, false, &[Begun], true), row_note(lang, None, false, &[Unreachable], false)];
        assert!(said.iter().all(|s| s.as_ref().is_some_and(|s| !s.is_empty())), "{:?}: {:?}", lang, said);
        assert_ne!(said[2], said[3], "{:?}", lang);
    }
}

#[test]
fn play_time_is_said_in_the_words_of_each_language() {
    assert_eq!(fmt_playtime(Lang::En, 12 * 3600 + 5 * 60 + 59), "12h 5m");
    assert_eq!(fmt_playtime(Lang::Zh, 12 * 3600 + 5 * 60), "12 小时 5 分钟");
    assert_eq!(fmt_playtime(Lang::Ja, 3600), "1時間0分");
    assert_eq!(fmt_playtime(Lang::Ko, 59), "0시간 0분");
    // Hours are not turned into days: hundreds of them read as they are.
    assert_eq!(fmt_playtime(Lang::En, 1234 * 3600), "1234h 0m");
    for lang in Lang::ALL {
        assert!(!fmt_playtime(lang, 4000).contains('{'), "{:?}", lang);
    }
}

#[test]
fn play_time_is_reset_by_a_second_click_and_by_nothing_else() {
    let ms = Duration::from_millis;
    // Left alone, and a first click: that one only asks.
    assert_eq!(reset_step(None, false), ResetStep::Rest);
    assert_eq!(reset_step(None, true), ResetStep::Arm);
    // Asking, for as long as is left of the wait.
    assert_eq!(reset_step(Some(ms(1000)), false), ResetStep::Wait(ms(3000)));
    // A second click once the button has said what it will do.
    assert_eq!(reset_step(Some(ms(1000)), true), ResetStep::Reset);
    assert_eq!(reset_step(Some(RESET_READ), true), ResetStep::Reset);
    // The second half of a double click is not that.
    assert_eq!(reset_step(Some(ms(120)), true), ResetStep::Wait(ms(3880)));
    // Not confirmed in time: as if never clicked, and a click begins anew.
    assert_eq!(reset_step(Some(RESET_WITHIN), false), ResetStep::Rest);
    assert_eq!(reset_step(Some(ms(60_000)), true), ResetStep::Arm);
}

#[test]
fn unsaved_game_settings_outlast_a_look_at_another_page_but_not_a_run_of_the_game() {
    // (changed, running, played since)
    assert!(keep_edits(true, false, false));
    // What was only read is read again: the game may have written since.
    assert!(!keep_edits(false, false, false));
    // The game writes its settings as it runs and as it exits.
    assert!(!keep_edits(true, true, false));
    assert!(!keep_edits(true, false, true));
    assert!(!keep_edits(false, true, true));
}

#[test]
fn a_save_is_not_taken_back_over_changes_that_were_not_saved() {
    // (changed, running). Right after a save nothing is changed.
    assert!(undo_ready(false, false));
    // Three settings changed since the save: taking it back would
    // read the page afresh and lose them.
    assert!(!undo_ready(true, false));
    // The game writes its settings back when it exits.
    assert!(!undo_ready(false, true));
    assert!(!undo_ready(true, true));
}

#[test]
fn a_font_file_is_told_by_how_it_begins() {
    assert!(looks_like_font(&[0, 1, 0, 0, 0, 12]));
    assert!(looks_like_font(b"ttcf\0\x02\0\0"));
    assert!(looks_like_font(b"OTTO"));
    assert!(!looks_like_font(b""));
    assert!(!looks_like_font(b"tt"));
    assert!(!looks_like_font(b"MZ\x90\0\x03"));
}

#[test]
fn every_language_ends_in_the_fonts_for_signs_and_names_no_file_twice() {
    for lang in Lang::ALL {
        let scripts = text_scripts(lang);
        assert!(scripts.contains(&LATIN), "{:?}", lang);
        assert_eq!(scripts[scripts.len() - 2..], [SYMBOLS, EMOJI], "{:?}", lang);
        let mut files: Vec<&str> = scripts.iter().chain([&FIXED_WIDTH]).flat_map(|s| s.0.iter().copied()).collect();
        let listed = files.len();
        files.sort_unstable();
        files.dedup();
        assert_eq!(files.len(), listed, "{:?}", lang);
    }
}

/// With the fonts of the PC the tests run on, which every Windows has.
#[cfg(windows)]
#[test]
fn text_and_fixed_width_text_have_their_signs_in_every_language() {
    for lang in Lang::ALL {
        let fonts = font_definitions(lang).expect("Windows has fonts");
        for family in [FontFamily::Proportional, FontFamily::Monospace] {
            let names = &fonts.families[&family];
            assert!(!names.is_empty(), "{:?} {:?}", lang, family);
            assert!(names.iter().all(|n| fonts.font_data.contains_key(n)), "{:?} {:?}", lang, family);
        }
        assert!(FIXED_WIDTH.0.contains(&fonts.families[&FontFamily::Monospace][0].as_str()), "{:?}", lang);
        // What the interface itself writes besides letters, and a path.
        let ctx = egui::Context::default();
        ctx.set_fonts(fonts);
        let _ = ctx.run(egui::RawInput::default(), |ctx| {
            for id in [FontId::proportional(15.0), FontId::monospace(12.0)] {
                let drawn = ctx.fonts(|f| f.has_glyphs(&id, "C:\\Games\\x \u{2193} \u{2192} \u{b7} \u{d7} \u{2026} \u{2014} \u{201c}\u{201d} 1.5 MB/s"));
                assert!(drawn, "{:?} {:?}", lang, id);
            }
        });
    }
}

#[test]
fn a_game_started_outside_the_launcher_counts_as_played_until_a_look_says_otherwise() {
    let found = |in_use| InstallInfo { path: PathBuf::from("C:\\Games\\x"), reach: Reach::There, state: None, has_exe: true, in_use };
    // (started by the launcher, what its folder said, what the pages go by)
    let cases = [
        (false, None, Playing::No),
        (false, Some(found(false)), Playing::No),
        (false, Some(found(true)), Playing::Elsewhere),
        (true, None, Playing::Launched),
        (true, Some(found(false)), Playing::Launched),
        // Read before the launcher started it.
        (true, Some(found(true)), Playing::Launched),
    ];
    for (launched, info, playing) in cases {
        assert_eq!(Playing::of(launched, info.as_ref()), playing);
    }
    // Looked at again only where nothing else tells that it has exited,
    // and seldom for a window that is behind the game.
    for focused in [true, false] {
        assert_eq!(Playing::No.look_again(focused), None);
        assert_eq!(Playing::Launched.look_again(focused), None);
    }
    let (front, behind) = (Playing::Elsewhere.look_again(true).unwrap(), Playing::Elsewhere.look_again(false).unwrap());
    assert!(front <= Duration::from_secs(5) && behind >= Duration::from_secs(20), "{:?} {:?}", front, behind);
}

#[test]
fn the_top_bar_does_not_say_again_what_the_card_says() {
    let said = |tasks: &[(bool, bool, u64)]| speed_of_all(tasks.iter().copied());
    assert_eq!(said(&[]), None);
    // On another page, or with another game's card on show.
    assert_eq!(said(&[(false, false, 30)]), Some(30));
    assert_eq!(said(&[(false, false, 0)]), None, "nothing arrives");
    // The one on show alone, and with others.
    assert_eq!(said(&[(true, false, 30)]), None);
    assert_eq!(said(&[(true, true, 5)]), None);
    assert_eq!(said(&[(true, false, 30), (false, false, 12)]), Some(42));
    assert_eq!(said(&[(false, true, 12), (true, false, 30)]), Some(42), "paused a moment ago, and still landing");
    assert_eq!(said(&[(false, true, 0), (true, false, 30)]), None, "a paused one adds nothing");
    assert_eq!(said(&[(false, false, 0), (true, false, 30)]), Some(30), "it does not come and go with the other's connection");
}
