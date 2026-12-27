//! What HOYOMI_DEBUG_ACTION asks for: for testing the interface without
//! driving the mouse. Nothing of it does anything in an ordinary run.

use super::*;

/// The actions this window is to carry out, the next one first.
pub(super) fn asked_for() -> VecDeque<String> {
    // Once per run, not once per window.
    static USED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    std::env::var("HOYOMI_DEBUG_ACTION")
        .ok()
        .filter(|_| !USED.swap(true, std::sync::atomic::Ordering::Relaxed))
        .map(|all| all.split(";;").map(str::to_string).collect())
        .unwrap_or_default()
}

/// Whether the debug action `action` (HOYOMI_DEBUG_ACTION) is carried out
/// in this run, which is on a data folder of its own or is not (`own_data`:
/// `HOYOMI_DATA_DIR` is set, as it is for every run made for testing).
/// `uninstall-now` deletes the files of the game shown and asks nobody:
/// without a data folder of its own the launcher has the user's settings,
/// and that game is the user's. `uninstall-launcher` takes the launcher
/// off the PC and asks nobody either: without a data folder of its own,
/// what goes is the user's shortcuts, the record of the user's install,
/// its entry among the installed apps and the user's cache. `move=<folder>`
/// moves the game shown and asks nobody: the user's game would end up in
/// the folder of a test, which the test then clears away.
/// `install-here=<folder>` puts that folder on record for the game shown
/// and begins a download there, in place of the folder the user's game is
/// on record in if it has one. The other actions open a dialog, let go of
/// a record, or start in the game's own folder what can be stopped and
/// gone on with.
pub(super) fn debug_action_allowed(action: &str, own_data: bool) -> bool {
    let asks_nobody = matches!(action, "uninstall-now" | "uninstall-launcher" | "convert") || action.starts_with("move=") || action.starts_with("install-here=");
    own_data || !asks_nobody
}

impl LauncherApp {
    /// HOYOMI_DEBUG_ACTION=hide does what the close button does, once:
    /// behind the tray icon, or exit, as the settings say. Asked before the
    /// window looks at whether it is being closed, and left alone until a
    /// wait before it (`after=`) is over.
    pub(super) fn debug_hide(&mut self, ctx: &egui::Context) {
        let due = self.debug_at.is_none_or(|at| at <= Instant::now());
        if due && self.debug_actions.front().map(String::as_str) == Some("hide") {
            self.debug_actions.pop_front();
            self.debug_at = None;
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
        }
    }

    /// Carry out the action whose turn it is, if any: once it is known
    /// which game is shown (`entry`), and before the pages are laid out.
    pub(super) fn debug_action(&mut self, ctx: &egui::Context, frame: &mut shell::Frame<'_>, catalog: Option<&Catalog>, rail: &[Arc<GameEntry>], entry: Option<&Arc<GameEntry>>) {
        let shared = self.shared.clone();
        // HOYOMI_DEBUG_ACTION=repair|update starts that task once for the selected
        // game (used for UI testing without driving the mouse).
        // Several, with ;; between them, are carried out one after the
        // other, and after=<seconds>:<action> waits that long with its own.
        let later = self.debug_actions.front().and_then(|a| a.strip_prefix("after=")).and_then(|a| a.split_once(':'));
        if let Some((wait, later)) = later.map(|(wait, later)| (wait.parse().unwrap_or(0.0), later.to_string())) {
            self.debug_at = Some(Instant::now() + Duration::from_secs_f32(wait));
            self.debug_actions[0] = later;
        }
        let wait = self.debug_at.map(|at| at.saturating_duration_since(Instant::now())).filter(|left| !left.is_zero());
        if let (Some(left), false) = (wait, self.debug_actions.is_empty()) {
            ctx.request_repaint_after(left);
        }
        // Whose time came just now, after `debug_hide` had looked: its next
        // look sees to it. Here it would pass for an action nobody knows.
        let hiding = self.debug_actions.front().is_some_and(|a| a == "hide");
        if hiding && wait.is_none() {
            ctx.request_repaint();
        }
        let action = self.debug_actions.front().cloned().filter(|_| wait.is_none() && !hiding);
        if let (Some(e), Some(action)) = (entry, action.as_deref()) {
            let kind = match action {
                "install" => {
                    self.open_install_dialog(e);
                    None
                }
                // The install dialog with "convert" ticked, where the game
                // is installed on another server and can be converted.
                "convert-dialog" => {
                    self.open_install_dialog(e);
                    if let Some(Dialog::Install(d)) = self.dialog.as_mut() {
                        d.convert = d.convert_from.is_some();
                    }
                    None
                }
                // What confirming that dialog does. The other server's
                // install is made into this one's, and nothing asks first:
                // only in a run on a data folder of its own.
                "convert" => {
                    match shared.installed_elsewhere(e).first() {
                        Some((other, _)) if debug_action_allowed(action, std::env::var_os("HOYOMI_DATA_DIR").is_some()) => shared.convert_game(e, other),
                        Some(_) => crate::note!("{} ignored: it converts a game, and is only for a test on a data folder of its own (HOYOMI_DATA_DIR)", action),
                        None => crate::note!("{} ignored: the game is installed on no other server", action),
                    }
                    None
                }
                "move" => {
                    if let Some(i) = shared.installs.get(&e.game.id) {
                        self.dialog = Some(Dialog::Move(e.clone(), i.path.to_string_lossy().to_string()));
                    }
                    None
                }
                "games" => {
                    self.games_menu = true;
                    None
                }
                // The hover text of the top bar's "Not refreshed" is held
                // open, which only the mouse does otherwise.
                "behind" => {
                    self.behind_hint = true;
                    None
                }
                // The dialogs of an unfinished install: giving it up, and
                // going on with it while the game is installed elsewhere.
                "discard" => {
                    self.dialog = Some(Dialog::Uninstall(e.clone()));
                    None
                }
                // What the game's pages show while its files are being
                // deleted: nothing is, and it lasts until the launcher ends.
                "uninstalling" => {
                    shared.pretend_uninstalling(&e.game.id);
                    None
                }
                // What confirming that dialog does, and the button of an
                // uninstall left unfinished: the game's files are deleted,
                // and nothing asks first. So only in a run on a data folder
                // of its own (`HOYOMI_DATA_DIR`: testing), whose games are
                // folders made for the test: without it the games are the
                // user's own, and the action is ignored.
                "uninstall-now" => {
                    if debug_action_allowed(action, std::env::var_os("HOYOMI_DATA_DIR").is_some()) {
                        shared.uninstall(e);
                    } else {
                        crate::note!("{} ignored: it deletes a game, and is only for a test on a data folder of its own (HOYOMI_DATA_DIR)", action);
                    }
                    None
                }
                "resume" => {
                    if let Some((other, _)) = shared.installed_elsewhere(e).first() {
                        self.dialog = Some(Dialog::Resume(e.clone(), TaskKind::Install, other.server_name(self.lang)));
                    }
                    None
                }
                // What the buttons of a game whose folder cannot be reached
                // do: look again, and let go of the folder.
                "retry" => {
                    shared.recheck_install(e, true);
                    None
                }
                "forget" => {
                    shared.forget_folder(e);
                    None
                }
                // What the Retry button of a failed task does, the Dismiss
                // button of one, and the Cancel button of one at work.
                "retry-task" => {
                    shared.retry_task(e);
                    None
                }
                "dismiss" => {
                    shared.dismiss_task(&e.game.id);
                    None
                }
                "cancel" => {
                    if let Some(task) = shared.active_task(&e.game.id) {
                        task.cancel();
                    }
                    None
                }
                // What a Browse button does up to the folder being chosen:
                // Windows' folder dialog, and what came of it in the log.
                "browse" => {
                    let chosen = shell::pick_folder(self.hwnd);
                    crate::note!("the folder dialog closed: {:?}", chosen);
                    None
                }
                // What the main button does with an installed game.
                "play" => {
                    self.start_game(e);
                    None
                }
                // As if the game shown had been started by the launcher
                // and were running, and as if it had exited again: what the
                // pages and the downloads do meanwhile, with no game there.
                "playing" | "played" => {
                    shared.pretend_session(&e.game.id, action == "playing");
                    None
                }
                // What Apply on the game's page does with the voice packs
                // ticked there (see `voices=`). Only ever with
                // HOYOMI_DEBUG_OFFLINE: it is a download.
                "apply-voices" => {
                    if let Some((_, wanted)) = self.voice_pending.take().filter(|(id, _)| *id == e.game.id) {
                        shared.start_voice_change(e, wanted);
                        self.page = Page::Home;
                    }
                    None
                }
                // What the minimize button does. Nothing is laid out from
                // then on, so nothing that follows it here is carried out
                // until the window is back.
                "minimize" => {
                    ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(true));
                    None
                }
                // What "Update to ... and restart" in the settings does,
                // once a newer launcher has been found.
                "update-now" => {
                    shared.install_update();
                    None
                }
                // What "Save to game" and "Undo last save" on the game's
                // page do, which has to be the page open.
                "save-edits" => {
                    self.save_game_config();
                    None
                }
                "undo-save" => {
                    self.undo_game_config();
                    None
                }
                // What a click on "Reset playtime" on the game's page does.
                "reset-playtime" => {
                    if reset_playtime(ctx, &e.game.id, true) {
                        shared.settings.lock().game(&e.game.id).playtime_secs = 0;
                        shared.settings_changed();
                    }
                    None
                }
                // What confirming "Uninstall the launcher" in the settings
                // does. Only an installed copy has anything to uninstall:
                // any other says so and stays.
                // What confirming the dialog of "Uninstall launcher" does,
                // with nothing asked: as `uninstall-now`, only in a run on
                // a data folder of its own.
                "uninstall-launcher" => {
                    if debug_action_allowed(action, std::env::var_os("HOYOMI_DATA_DIR").is_some()) {
                        self.uninstall_launcher(frame.gfx);
                    } else {
                        crate::note!("{} ignored: it removes the launcher that the data folder is of, and is only for a test on a data folder of its own (HOYOMI_DATA_DIR)", action);
                    }
                    None
                }
                // An install into the folder on record, as confirming the
                // install dialog begins one. Only ever with
                // HOYOMI_DEBUG_OFFLINE or a speed limit: it is a download.
                "install-now" => Some(TaskKind::Install),
                "repair" => Some(TaskKind::Repair),
                "update" => Some(TaskKind::Update),
                // window=free, or window=1600x900 and the like: as if that
                // had just been chosen in the settings (nothing is saved).
                other => {
                    // toast=<text>: a notice with that text.
                    if let Some(text) = other.strip_prefix("toast=") {
                        shared.toast(text);
                    }
                    // voices=<code>,<code>: as if those voice packs, and no
                    // others, had been ticked on the page of the game shown.
                    if let Some(codes) = other.strip_prefix("voices=") {
                        let wanted = codes.split(',').filter(|c| !c.is_empty()).map(str::to_string).collect();
                        self.voice_pending = Some((e.game.id.clone(), wanted));
                    }
                    // edit=<name>=<value>: as if that in-game setting had
                    // been changed on the game's page, which has to be the
                    // page open (names as `hoyomi gamecfg` lists them).
                    // Nothing is written: that is what Save to game does.
                    if let (Some((name, value)), Some((_, Ok(cfg)))) = (other.strip_prefix("edit=").and_then(|edit| edit.split_once('=')), self.gamecfg.as_mut()) {
                        if let Err(e) = cfg.set(name, value) {
                            crate::note!("edit: {:#}", e);
                        }
                    }
                    // server=<game id>: as if that server had been chosen
                    // for its game, which is then the one shown. With
                    // :list after it, the list of servers is opened too.
                    if let Some(id) = other.strip_prefix("server=") {
                        let (id, list) = match id.strip_suffix(":list") {
                            Some(id) => (id, true),
                            None => (id, false),
                        };
                        self.servers_list = list.then(|| id.to_string());
                        let all = catalog.iter().flat_map(|c| c.games.iter().flat_map(|g| g.servers.iter()));
                        if let Some(server) = all.into_iter().find(|s| s.game.id == id).cloned() {
                            self.select_server(&server);
                            self.select_game(server.key());
                        }
                    }
                    // tile=<key>: what a click on the tile of that game on
                    // the rail does.
                    if let Some(game) = other.strip_prefix("tile=").and_then(|key| rail.iter().find(|g| g.key() == key)) {
                        let tasks: Vec<Arc<GameTask>> = shared.tasks.all();
                        let mark = mark_of(&tasks, catalog, game, self.lang);
                        self.open_tile(game, mark.as_ref());
                    }
                    // install-here=<folder>: what confirming the install
                    // dialog with that folder in it does. Only ever with
                    // HOYOMI_DEBUG_OFFLINE or a speed limit: it is a download.
                    // Nothing asks first, and the folder goes on record
                    // for the game shown in place of the one it is in: as
                    // `uninstall-now`, only in a run on a data folder of
                    // its own.
                    let own_data = std::env::var_os("HOYOMI_DATA_DIR").is_some();
                    if let Some(folder) = other.strip_prefix("install-here=") {
                        if debug_action_allowed(other, own_data) {
                            self.open_install_dialog(e);
                            if let Some(Dialog::Install(mut dialog)) = self.dialog.take() {
                                dialog.path = folder.to_string();
                                self.confirm_install(dialog);
                            }
                        } else {
                            crate::note!("install-here ignored: it puts a folder on record for a game and downloads into it, and is only for a test on a data folder of its own (HOYOMI_DATA_DIR)");
                        }
                    }
                    // move=<folder>: the game is moved there, as the dialog
                    // that `move` opens would have it. Nothing asks first
                    // here either: only in a run on a data folder of its own.
                    if let Some(to) = other.strip_prefix("move=") {
                        if debug_action_allowed(other, own_data) {
                            shared.move_game(e, PathBuf::from(to));
                        } else {
                            crate::note!("move ignored: it moves a game, and is only for a test on a data folder of its own (HOYOMI_DATA_DIR)");
                        }
                    }
                    // move-dialog=<folder>: the dialog that `move` opens,
                    // with that folder written in it as the new place.
                    if let Some(to) = other.strip_prefix("move-dialog=") {
                        self.dialog = Some(Dialog::Move(e.clone(), to.to_string()));
                    }
                    // tasks=<kind>:<state>[:<percent or cause>][@<game id>][=<version>],...
                    // puts tasks on show that do nothing, for the game shown
                    // or the one named: see `GameTask::pretend`. Nothing
                    // but stop when they are cancelled, as real ones do.
                    // Each works towards the version its game has on the
                    // server, as a real one would, or towards the one named.
                    // <kind>:ends:<seconds> and <kind>:fails:<seconds> look
                    // like a download and end by themselves, after `minimize`
                    // or `hide` as well: for what is said of a task that
                    // ends with nobody at the window.
                    if let Some(specs) = other.strip_prefix("tasks=") {
                        for spec in specs.split(',') {
                            let (spec, named) = match spec.split_once('=') {
                                Some((spec, version)) => (spec, Some(version)),
                                None => (spec, None),
                            };
                            let (spec, id) = spec.split_once('@').unwrap_or((spec, e.game.id.as_str()));
                            let version = |kind: TaskKind| {
                                let all = catalog.iter().flat_map(|c| c.games.iter().flat_map(|g| g.servers.iter()));
                                let branch = all.into_iter().find(|s| s.game.id == id).and_then(|s| s.branch.clone());
                                let listed = branch.and_then(|b| if kind == TaskKind::Preload { b.pre_download } else { b.main });
                                named.map(str::to_string).or(listed.map(|b| b.tag)).unwrap_or_default()
                            };
                            if let Some(task) = GameTask::pretend(spec, id.to_string(), version) {
                                shared.rt.spawn(task.clone().stop_when_cancelled());
                                shared.rt.spawn(task.clone().end_as_pretended(spec.to_string()));
                                shared.tasks.on_show.lock().insert(id.to_string(), task);
                            }
                        }
                        // The tray icon reports on them as on real ones.
                        tray::task_started();
                    }
                    // page=home|game|settings: that page is opened, as
                    // HOYOMI_DEBUG_PAGE opens one at the start.
                    match other.strip_prefix("page=") {
                        Some("home") => self.page = Page::Home,
                        Some("game") => self.page = Page::Game,
                        Some("settings") => self.page = Page::Settings,
                        _ => {}
                    }
                    // banner=<n>: as if the dot of that banner, counted from
                    // 0, had been clicked.
                    if let Some(n) = other.strip_prefix("banner=").and_then(|n| n.parse().ok()) {
                        self.banner_idx = n;
                        self.banner_at = Instant::now();
                    }
                    // newer=<version>: as if that version of the launcher
                    // had been found. With :open after it, the top bar's
                    // button for it is clicked as well.
                    if let Some(found) = other.strip_prefix("newer=") {
                        let (version, open) = match found.strip_suffix(":open") {
                            Some(version) => (version, true),
                            None => (found, false),
                        };
                        *shared.update.state.lock() = update::State::Available(update::Release::pretend(version));
                        if open {
                            self.open_update();
                        }
                    }
                    // work-area=<w>x<h>: as if the window had come onto a
                    // monitor with that much room, in points, in place of
                    // what HOYOMI_DEBUG_WORK_AREA said. Anything else for
                    // the size: the monitor it is really on again.
                    if let Some(value) = other.strip_prefix("work-area=") {
                        self.pretend_area = area_named(value);
                        ctx.request_repaint();
                    }
                    // focus=0: as if another window had been clicked, the
                    // launcher staying where it is behind it. focus=1: as
                    // if the launcher had been. Anything else: as Windows
                    // has it again.
                    if let Some(value) = other.strip_prefix("focus=") {
                        self.pretend_focus = match value {
                            "0" => Some(false),
                            "1" => Some(true),
                            _ => None,
                        };
                        ctx.request_repaint();
                    }
                    // frames: how often the window has been laid out so
                    // far, in the log. Asked twice, some seconds apart, it
                    // tells how often a window is laid out that nobody
                    // touches.
                    if other == "frames" {
                        crate::note!("laid out {} times so far", ctx.cumulative_pass_nr());
                    }
                    if let Some(value) = other.strip_prefix("window=") {
                        let mut s = shared.settings.lock();
                        s.lock_window_size = value != "free";
                        let named = |w: &WindowSize| w.name().replace(" × ", "x") == value;
                        if let Some(size) = WindowSize::ALL.into_iter().find(named) {
                            s.window_size = size;
                        }
                        ctx.request_repaint();
                    }
                    None
                }
            };
            if let Some(kind) = kind {
                shared.start_task(e, kind);
            }
            self.debug_actions.pop_front();
            self.debug_at = None;
            if !self.debug_actions.is_empty() {
                ctx.request_repaint();
            }
        }
    }
}
