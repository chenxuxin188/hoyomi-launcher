//! A game's settings page: its folder, voice packs, repair, uninstall and
//! the game's own settings.

use super::*;

impl LauncherApp {
    pub(super) fn game_page(&mut self, ctx: &egui::Context, entry: Option<&Arc<GameEntry>>) {
        let back = self.t("返回", "Back");
        let home = settings_panel(
            ctx,
            "game_settings",
            self.t("游戏设置", "Game settings"),
            back,
            |ui| {
                let Some(entry) = entry else {
                    ui.label(self.t("请先选择一个游戏", "Select a game first"));
                    return;
                };
                let shared = self.shared.clone();
                let id = entry.game.id.clone();
                let info = shared.installs.lock().get(&id).cloned();
                let task = shared.active_task(&id);
                let busy = task.as_ref().is_some_and(|t| !t.phase().is_final()) || shared.uninstalling(&id);
                // Started by this launcher, or found running when its
                // folder was last looked at: started from its own shortcut
                // or by another launcher, or by this one before it was
                // closed and opened again.
                let launched = shared.running.lock().contains_key(&id);
                let elsewhere = !launched && info.as_ref().is_some_and(|i| i.in_use);
                let running = launched || elsewhere;
                if elsewhere {
                    // Nothing tells the launcher when such a game exits:
                    // its folder is looked at again every few seconds for
                    // as long as this page says that it runs, behind the
                    // interface, so that what waits for it is not kept
                    // waiting.
                    const LOOK_EVERY: Duration = Duration::from_secs(3);
                    if self.in_use_looked.is_none_or(|at| at.elapsed() >= LOOK_EVERY) && shared.recheck_install(entry, false) {
                        self.in_use_looked = Some(Instant::now());
                    }
                    ui.ctx().request_repaint_after(LOOK_EVERY);
                }
                // Unless the task on show accounts for it: one at work may
                // not have made the folder yet. One that has failed with
                // the drive gone from under it does not, and what would
                // work on the folder is not offered while it is on show.
                let excused = info.as_ref().is_some_and(|i| app::accounts_for(task.as_ref().map(|t| (t.kind, t.phase())), i.reach));
                let unreachable = !excused && info.as_ref().is_some_and(|i| !i.reachable());
                let original: GameSettings = shared.settings.lock().game(&id).clone();
                let mut gs = original.clone();

                section(ui, self.t("安装", "Installation"), |ui| match &info {
                    Some(i) if unreachable => {
                        // What is in the folder is not known: nothing is
                        // offered that would work on it, or install over it.
                        path_label(ui, self.t("位置", "Location"), &i.path);
                        ui.label(
                            RichText::new(self.t("游戏文件夹当前无法访问", "The game folder cannot be reached right now"))
                                .color(DANGER),
                        );
                        ui.add(egui::Label::new(RichText::new(unreachable_hint(self.lang, i.reach)).color(MUTED)).wrap());
                        ui.horizontal_wrapped(|ui| {
                            if ui.button(self.t("重试", "Retry")).clicked() {
                                shared.recheck_install(entry, true);
                            }
                            if ui.button(self.t("重新定位…", "Locate it again…")).clicked() {
                                self.locate_existing(entry);
                            }
                            if ui
                                .button(self.t("移除记录", "Forget this folder"))
                                .on_hover_text(self.t(
                                    "只移除启动器对这个文件夹的记录，不会删除任何文件。",
                                    "Only the launcher's record of the folder goes. No file is deleted.",
                                ))
                                .clicked()
                            {
                                shared.forget_folder(entry);
                            }
                        });
                    }
                    Some(i) => {
                        path_label(ui, self.t("位置", "Location"), &i.path);
                        let ver = i
                            .state
                            .as_ref()
                            .map(|s| s.tag.clone())
                            .filter(|t| !t.is_empty())
                            .unwrap_or_else(|| "-".into());
                        let latest = entry
                            .branch
                            .as_ref()
                            .and_then(|b| b.main.as_ref())
                            .map(|m| m.tag.clone())
                            .unwrap_or_else(|| "-".into());
                        ui.label(format!(
                            "{} {}    {} {}",
                            self.t("已安装版本", "Installed"),
                            ver,
                            self.t("最新版本", "Latest"),
                            latest
                        ));
                        if shared.uninstalling(&id) {
                            // Why the buttons below are not to be had.
                            ui.horizontal(|ui| {
                                ui.add(egui::Spinner::new().size(16.0));
                                ui.label(self.t("正在删除游戏文件…", "Deleting the game's files…"));
                            });
                        } else if i.removing() {
                            ui.label(RichText::new(self.t("卸载未完成", "Uninstall unfinished")).color(DANGER));
                        }
                        ui.horizontal_wrapped(|ui| {
                            if ui.button(self.t("打开游戏目录", "Open folder")).clicked() {
                                launch::open_path(&i.path.to_string_lossy());
                            }
                            let shots = entry
                                .config
                                .as_ref()
                                .map(|c| c.game_screenshot_dir.clone())
                                .unwrap_or_default();
                            if !shots.is_empty() && ui.button(self.t("打开截图目录", "Screenshots")).clicked()
                            {
                                let p = util::safe_join(&i.path, &shots).unwrap_or_default();
                                if p.is_dir() {
                                    launch::open_path(&p.to_string_lossy());
                                } else {
                                    shared.toast(self.t("还没有截图", "No screenshots yet"));
                                }
                            }
                            if ui
                                .add_enabled(
                                    !busy && !running,
                                    egui::Button::new(self.t("校验并修复文件", "Verify & repair")),
                                )
                                .on_disabled_hover_text(self.t(
                                    "游戏运行或有任务进行时不能校验修复",
                                    "Not while the game is running or a task is in progress",
                                ))
                                .clicked()
                            {
                                shared.start_task(entry, TaskKind::Repair);
                                self.page = Page::Home;
                            }
                            if ui
                                .add_enabled(
                                    !busy && !running,
                                    egui::Button::new(self.t("移动位置…", "Move…")),
                                )
                                .on_disabled_hover_text(self.t(
                                    "游戏运行或有任务进行时不能移动",
                                    "Not while the game is running or a task is in progress",
                                ))
                                .clicked()
                            {
                                self.move_dialog = Some((entry.clone(), i.path.to_string_lossy().to_string()));
                            }
                            if i.state.is_none() {
                                // Nothing here was installed by the launcher,
                                // so there is nothing for it to uninstall:
                                // the folder was located, and can be let go.
                                if ui
                                    .add_enabled(!busy && !launched, egui::Button::new(self.t("移除记录", "Forget this folder")))
                                    .on_hover_text(self.t(
                                        "只移除启动器对这个文件夹的记录，不会删除任何文件。",
                                        "Only the launcher's record of the folder goes. No file is deleted.",
                                    ))
                                    .clicked()
                                {
                                    shared.forget_folder(entry);
                                }
                            } else if ui
                                .add_enabled(
                                    !busy && !running,
                                    egui::Button::new(
                                        RichText::new(self.t("卸载", "Uninstall")).color(DANGER),
                                    ),
                                )
                                .on_disabled_hover_text(self.t(
                                    "游戏运行或有任务进行时不能卸载",
                                    "Not while the game is running or a task is in progress",
                                ))
                                .clicked()
                            {
                                self.confirm_uninstall = Some(entry.clone());
                            }
                        });
                    }
                    None => {
                        ui.label(self.t("尚未安装。", "Not installed."));
                        ui.horizontal(|ui| {
                            if ui.button(self.t("安装游戏", "Install")).clicked() {
                                self.open_install_dialog(entry);
                                self.page = Page::Home;
                            }
                            if ui
                                .button(self.t("定位已安装的游戏", "Locate existing install"))
                                .clicked()
                            {
                                self.locate_existing(entry);
                            }
                        });
                    }
                });
                let langs = entry
                    .branch
                    .as_ref()
                    .and_then(|b| b.main.as_ref())
                    .map(task::audio_languages)
                    .unwrap_or_default();
                if !langs.is_empty() {
                    let state = info.as_ref().and_then(|i| i.state.as_ref());
                    // A game that is installed has the packs it has, and
                    // the ticks here are a wish until Apply is pressed:
                    // nothing is kept of them, and no later update or
                    // repair acts on them. Before that (not installed, or a
                    // first install not finished, which has no Apply) the
                    // ticks are the selection itself, kept at once, and what
                    // the install, or going on with it, will fetch: so they
                    // are not to be made while it is at work.
                    let installed = state.is_some_and(|s| !s.tag.is_empty());
                    // Not under an install at work, which took its packs as
                    // it began: see `packs_are_fixed`.
                    let fixed = packs_are_fixed(installed, task.as_ref().map(|t| (t.kind, t.phase())));
                    // What the game has, or what a task at work on it, or
                    // one that was cut short, is bringing it to.
                    let have = match busy {
                        true => gs.audio_langs.clone(),
                        false => task::langs_in_force(&gs.audio_langs, state),
                    };
                    let pending = self.voice_pending.take().filter(|(game, _)| installed && *game == id).map(|(_, wanted)| wanted);
                    let mut wanted = pending.unwrap_or_else(|| if installed { have.clone() } else { gs.audio_langs.clone() });
                    // How large each is, for a game that is installed: the
                    // install dialog says it for one that is not. Asked
                    // once for each visit of the page; until the answer is
                    // there, and if none comes, the names stand alone.
                    if installed && self.voice_sizes.as_ref().is_none_or(|(game, _)| *game != id) {
                        let slot: app::SizesSlot = Default::default();
                        shared.fetch_sizes(entry, slot.clone());
                        self.voice_sizes = Some((id.clone(), slot));
                    }
                    let sizes: Vec<PackageSize> = match &self.voice_sizes {
                        Some((game, slot)) if installed && *game == id => slot.lock().clone().and_then(Result::ok).unwrap_or_default(),
                        _ => Vec::new(),
                    };
                    section(ui, self.t("语音包", "Voice-over packs"), |ui| {
                        ui.horizontal_wrapped(|ui| {
                            for l in &langs {
                                let mut on = wanted.contains(l);
                                let label = match pack_size(&sizes, l) {
                                    0 => lang_name(l, self.lang).to_string(),
                                    size => format!("{} ({})", lang_name(l, self.lang), fmt_bytes(size)),
                                };
                                let tick = ui
                                    .add_enabled(!fixed, egui::Checkbox::new(&mut on, label))
                                    .on_hover_cursor(HAND)
                                    .on_disabled_hover_text(self.t(
                                        "任务进行中不能更改语音包。请先取消任务，更改后再继续。",
                                        "Not while a task is in progress. Cancel it, change the packs, then resume.",
                                    ));
                                if tick.changed() {
                                    if on {
                                        wanted.push(l.clone());
                                    } else {
                                        wanted.retain(|x| x != l);
                                    }
                                }
                            }
                        });
                        // Of the packs the game has on this server: a
                        // selection may name one it no longer offers.
                        let offered = |all: &[String]| -> Vec<String> { langs.iter().filter(|l| all.contains(l)).cloned().collect() };
                        let (want, had) = (offered(&wanted), offered(&have));
                        if !installed {
                            gs.audio_langs = wanted;
                        } else if want != had {
                            ui.horizontal(|ui| {
                                ui.label(
                                    RichText::new(self.t("语音包选择已更改", "Voice-over selection changed"))
                                        .color(ACCENT_DIM),
                                );
                                if ui
                                    .add_enabled(!busy && !running, egui::Button::new(self.t("应用更改", "Apply")))
                                    .on_disabled_hover_text(self.t(
                                        "游戏运行或有任务进行时不能更改语音包",
                                        "Not while the game is running or a task is in progress",
                                    ))
                                    .clicked()
                                {
                                    // The selection is kept by the task as
                                    // it begins, and not if it does not.
                                    shared.start_voice_change(entry, want.clone());
                                    self.page = Page::Home;
                                    return;
                                }
                                // What pressing it would fetch, and free.
                                let sum = |from: &[String], but: &[String]| -> u64 { from.iter().filter(|l| !but.contains(l)).map(|l| pack_size(&sizes, l)).sum() };
                                let (more, less) = (sum(&want, &had), sum(&had, &want));
                                let change = match (more, less) {
                                    (0, 0) => String::new(),
                                    (more, 0) => format!("+{}", fmt_bytes(more)),
                                    (0, less) => format!("−{}", fmt_bytes(less)),
                                    (more, less) => format!("+{}  −{}", fmt_bytes(more), fmt_bytes(less)),
                                };
                                ui.label(RichText::new(change).small().color(MUTED));
                            });
                            self.voice_pending = Some((id.clone(), wanted));
                        }
                    });
                }

                section(ui, self.t("启动选项", "Launch options"), |ui| {
                    ui.horizontal_wrapped(|ui| {
                        // What the row has no room left for goes to the
                        // next, whole.
                        ui.style_mut().wrap_mode = Some(egui::TextWrapMode::Extend);
                        setting_label(ui, |ui| {
                            ui.checkbox(
                                &mut gs.custom_resolution,
                                self.t("自定义分辨率", "Custom resolution"),
                            )
                            .on_hover_cursor(HAND);
                        });
                        ui.add_enabled_ui(gs.custom_resolution, |ui| {
                            ui.add(
                                egui::DragValue::new(&mut gs.width)
                                    .range(640..=7680)
                                    .suffix(" px"),
                            )
                            .on_hover_cursor(HAND);
                            ui.label("×");
                            ui.add(
                                egui::DragValue::new(&mut gs.height)
                                    .range(360..=4320)
                                    .suffix(" px"),
                            )
                            .on_hover_cursor(HAND);
                            ui.checkbox(&mut gs.fullscreen, self.t("全屏", "Fullscreen"))
                                .on_hover_cursor(HAND);
                        });
                        ui.checkbox(&mut gs.borderless, self.t("无边框窗口", "Borderless window"))
                            .on_hover_cursor(HAND);
                        // Only for a game that takes a rate its own menu
                        // does not offer.
                        if gamecfg::unlocked_fps(&entry.game.biz).is_some() {
                            ui.checkbox(&mut gs.unlock_fps, self.t("解锁 120 帧", "Unlock 120 FPS")).on_hover_cursor(HAND).on_hover_text(self.t(
                                "游戏自己的设置里最高只有 60 帧。勾选后，每次从这里启动游戏前都会把帧率设为 120。在游戏里改动画面设置会让它变回 60，下次启动时再设回来。游戏至少运行过一次后才会生效。",
                                "The game's own settings stop at 60 FPS. With this ticked, the frame rate is set to 120 before each start from here. Changing the graphics settings in the game puts it back to 60 until the next start. It takes effect once the game has run at least once.",
                            ));
                        }
                    });
                    setting_row(ui, self.t("附加启动参数", "Extra arguments"), |ui| {
                        ui.add_sized(
                            [ui.available_width(), 34.0],
                            egui::TextEdit::singleline(&mut gs.launch_args).vertical_align(Align::Center),
                        )
                        .on_hover_cursor(HAND);
                    });
                    let preview = launch::build_args(&gs);
                    if !preview.is_empty() {
                        ui.add(
                            egui::Label::new(RichText::new(preview).monospace().small().color(MUTED)).wrap(),
                        );
                    }
                });
                self.game_config_section(ui, entry, gs.custom_resolution.then_some((gs.width, gs.height)));
                section(ui, self.t("游戏时长", "Playtime"), |ui| {
                    ui.horizontal(|ui| {
                        ui.label(fmt_playtime(self.lang, gs.playtime_secs));
                        // Nothing to reset where nothing is counted.
                        if gs.playtime_secs == 0 {
                            return;
                        }
                        // Two clicks: the hours of years are not to go at a
                        // stray one, and there is no way back.
                        let label = match reset_step(reset_armed(ui.ctx(), &id), false) {
                            ResetStep::Wait(_) => RichText::new(self.t("再点一次确认重置", "Click again to reset")).color(DANGER),
                            _ => RichText::new(self.t("重置时长", "Reset playtime")),
                        };
                        let clicked = ui.button(label).clicked();
                        if reset_playtime(ui.ctx(), &id, clicked) {
                            gs.playtime_secs = 0;
                        }
                    });
                });

                if gs != original {
                    // Only what was changed here: the rest of what is kept
                    // about the game may have been written by a task or by
                    // the game's exit since this layout began.
                    shared.settings.lock().game(&id).take_page(&original, gs);
                    shared.settings_changed();
                }
            },
        );
        if home {
            self.page = Page::Home;
        }
    }

    /// The game's own settings (resolution, graphics, volume); see `gamecfg`.
    /// `forced`: the size the launch options start the game at, where they
    /// are set to give it one.
    pub(super) fn game_config_section(&mut self, ui: &mut egui::Ui, entry: &Arc<GameEntry>, forced: Option<(u32, u32)>) {
        let Some(kind) = gamecfg::Kind::of(&entry.game.biz) else { return };
        let id = entry.game.id.clone();
        // Whoever started it: see `game_page`.
        let running = self.shared.running.lock().contains_key(&id) || self.shared.installs.lock().get(&id).is_some_and(|i| i.in_use);
        // The game writes its settings back while it runs and when it exits,
        // so what was read before is stale once it has closed.
        // Also where it ran from start to end while this page was not laid
        // out (the launcher minimized, or another page open with changes
        // made here kept for the way back).
        let played = self.shared.settings.lock().games.get(&id).and_then(|g| g.last_played);
        if (self.gamecfg_running && !running) || played != self.gamecfg_played {
            self.gamecfg = None;
        }
        self.gamecfg_running = running;
        if self.gamecfg.as_ref().is_none_or(|(loaded, _)| *loaded != id) {
            self.gamecfg = Some((id.clone(), gamecfg::load(&entry.settings())));
            self.gamecfg_played = played;
        }
        let lang = self.lang;
        let t = |zh: &'static str, en: &'static str| i18n::tr(lang, zh, en);
        let (mut save, mut reload, mut undo) = (false, false, false);
        let Some((_, state)) = self.gamecfg.as_mut() else { return };
        section(ui, t("游戏内设置", "In-game settings"), |ui| {
            let cfg = match state {
                Ok(cfg) => cfg,
                Err(_) => {
                    ui.label(t(
                        "还没有找到这个游戏保存的设置。请先启动一次游戏并打开它的设置界面，然后重新读取。",
                        "No saved settings found for this game yet. Start the game once, open its settings, then reload.",
                    ));
                    reload = ui.button(t("重新读取", "Reload")).clicked();
                    return;
                }
            };
            ui.spacing_mut().slider_width = 150.0;
            let groups = [
                (Group::Language, t("语言", "Language")),
                (Group::Display, t("显示", "Display")),
                (Group::Graphics, t("画质", "Graphics")),
                (Group::Audio, t("音量", "Volume")),
            ];
            for (n, (group, name)) in groups.into_iter().enumerate() {
                if !cfg.has(group) {
                    continue;
                }
                ui.label(RichText::new(name).strong());
                // Two settings to a row, each a name and what it is set to. A
                // name has half of what the widest control leaves: one that
                // is longer in some language goes on in a second line, so
                // that the rows stay inside the frame.
                const BETWEEN: f32 = 18.0;
                let slider = cfg.fields.iter().any(|f| f.group == group && matches!(f.widget, Widget::Int { min, max } if max - min <= 100));
                let control = if slider { 216.0 } else { 150.0 };
                let name_width = ((ui.available_width() - 3.0 * BETWEEN) / 2.0 - control).max(120.0);
                egui::Grid::new(("gamecfg", n)).num_columns(4).spacing([BETWEEN, 8.0]).max_col_width(name_width).show(ui, |ui| {
                    let mut column = 0;
                    for (i, f) in cfg.fields.iter_mut().enumerate().filter(|(_, f)| f.group == group) {
                        ui.add(egui::Label::new(t(f.zh, f.en)).wrap());
                        match &f.widget {
                            Widget::Choice(options) => {
                                let label = |o: &(Val, &'static str, &'static str)| t(o.1, o.2);
                                let current = options
                                    .iter()
                                    .find(|o| o.0.same(&f.value))
                                    .map(|o| label(o).to_string())
                                    .unwrap_or_else(|| f.value.to_string());
                                egui::ComboBox::from_id_salt(("gamecfg", n, i))
                                    .width(150.0)
                                    .selected_text(current)
                                    .show_ui(ui, |ui| {
                                        for o in options {
                                            if ui
                                                .selectable_label(o.0.same(&f.value), label(o))
                                                .on_hover_cursor(HAND)
                                                .clicked()
                                            {
                                                f.value = o.0.clone();
                                            }
                                        }
                                    })
                                    .response
                                    .on_hover_cursor(HAND);
                            }
                            Widget::Toggle { on, off } => {
                                let mut enabled = f.value.same(on);
                                if ui.checkbox(&mut enabled, "").on_hover_cursor(HAND).changed() {
                                    f.value = if enabled { on.clone() } else { off.clone() };
                                }
                            }
                            Widget::Int { min, max } => {
                                if let Val::I(v) = &mut f.value {
                                    if max - min <= 100 {
                                        // What the game has stored stays as it is until it is
                                        // changed here, also where it is outside what is offered.
                                        ui.add(egui::Slider::new(v, *min..=*max).clamping(egui::SliderClamping::Edits))
                                            .on_hover_cursor(HAND);
                                    } else {
                                        ui.add(egui::DragValue::new(v).range(*min..=*max).clamp_existing_to_range(false))
                                            .on_hover_cursor(HAND);
                                    }
                                }
                            }
                        }
                        column += 1;
                        if column % 2 == 0 {
                            ui.end_row();
                        }
                    }
                });
                if group == Group::Language {
                    ui.label(
                        RichText::new(t(
                            "语音语言需要已安装对应的语音包（在上面的“语音包”里添加）。",
                            "The voice language needs its voice pack installed (add it under Voice-over packs above).",
                        ))
                        .small()
                        .color(MUTED),
                    );
                }
                if let (Group::Display, Some((width, height))) = (group, forced) {
                    // Both are on this page, and the launch option wins:
                    // said where the other one is set.
                    let note = i18n::tr2(
                        lang,
                        "上面的“自定义分辨率”已开启：游戏会按 {1}×{2} 启动，这里的分辨率和全屏设置不起作用。",
                        "Custom resolution above is on: the game starts at {1}×{2}, whatever resolution and fullscreen are set here.",
                        &width.to_string(),
                        &height.to_string(),
                    );
                    ui.label(RichText::new(note).small().color(ACCENT_DIM));
                }
                ui.add_space(4.0);
            }
            if kind != gamecfg::Kind::Zenless && !(cfg.has(Group::Graphics) && cfg.has(Group::Audio)) {
                ui.label(
                    RichText::new(t(
                        "游戏还没有保存过画质或音量设置：在游戏里调整一次并保存后，对应的选项才会出现在这里。",
                        "The game has not saved graphics or volume settings yet: change them once in game and the options appear here.",
                    ))
                    .small()
                    .color(MUTED),
                );
            }
            ui.horizontal(|ui| {
                let ready = cfg.changed() && !running;
                let go = egui::Button::new(RichText::new(t("保存到游戏", "Save to game")).strong().color(Color32::BLACK))
                    .fill(ACCENT);
                save = ui.add_enabled(ready, go).clicked();
                reload = ui.button(t("重新读取", "Reload")).clicked();
                // Only while there is a save to take back.
                if cfg.undoable {
                    let unsaved = cfg.changed();
                    let button = ui
                        .add_enabled(undo_ready(unsaved, running), egui::Button::new(t("撤销上次保存", "Undo last save")))
                        .on_hover_text(t(
                            "把上次在这里保存时改动的设置恢复成保存之前的值；之后在游戏里对这些设置的修改也会被覆盖。",
                            "Puts the settings changed by the last save here back to what they were before it. What was changed about them in the game since is lost too.",
                        ));
                    // Why it cannot be pressed, where that is for the user
                    // to end (of a game that runs, the note below tells).
                    let button = if unsaved {
                        button.on_disabled_hover_text(t(
                            "页面上有未保存的更改：请先保存到游戏或重新读取，再撤销上次保存。撤销后会重新读取设置，未保存的更改会丢失。",
                            "There are unsaved changes on this page: save them to the game or reload first. Undoing reads the settings afresh, and unsaved changes would be lost.",
                        ))
                    } else {
                        button
                    };
                    undo = button.clicked();
                }
                // Every other section of the page saves by itself; this one
                // waits for its button, and says so while it does.
                if cfg.changed() {
                    ui.label(RichText::new(t("有未保存的更改", "Unsaved changes")).small().color(ACCENT_DIM));
                }
            });
            let note = if running {
                t(
                    "游戏正在运行：退出游戏后再保存，否则游戏退出时会把这些设置写回去。",
                    "The game is running: save after it exits, or it will write its own settings back when it closes.",
                )
            } else if kind == gamecfg::Kind::Zenless {
                t(
                    "绝区零的画质设置保存在加密文件里，这里只能改分辨率和全屏。修改前的原始值会备份到启动器数据目录的 backups 文件夹。",
                    "Zenless Zone Zero keeps its graphics settings in an encrypted file, so only resolution and fullscreen can be changed here. Original values are backed up to the backups folder in the launcher's data folder.",
                )
            } else {
                t(
                    "下次启动游戏时生效。修改前的原始值会备份到启动器数据目录的 backups 文件夹。",
                    "Takes effect the next time the game starts. Original values are backed up to the backups folder in the launcher's data folder.",
                )
            };
            ui.label(RichText::new(note).small().color(MUTED));
        });
        if save {
            self.save_game_config();
        }
        if undo {
            self.undo_game_config();
        }
        if reload {
            self.gamecfg = None;
        }
    }

    /// What "Save to game" does: the in-game settings changed on the page
    /// are written to the game.
    pub(super) fn save_game_config(&mut self) {
        let Some((id, Ok(cfg))) = self.gamecfg.as_mut() else { return };
        match cfg.save() {
            Ok(n) => {
                // What was chosen here replaces a language still
                // waiting from the install dialog.
                let mut s = self.shared.settings.lock();
                let gs = s.game(id);
                if gs.pending_text_lang.is_some() || gs.pending_voice_lang.is_some() {
                    gs.pending_text_lang = None;
                    gs.pending_voice_lang = None;
                    s.save();
                }
                drop(s);
                self.shared.toast(format!("{} {}", self.t("已保存设置：", "Settings saved:"), n));
            }
            Err(e) => self.shared.toast(format!("{} {:#}", self.t("保存失败：", "Could not save:"), e)),
        }
    }

    /// What "Undo last save" does: the settings the last save changed go
    /// back to what they were, and the page reads them afresh. Not while
    /// that would lose something (see `undo_ready`), by whatever way this
    /// is come to.
    pub(super) fn undo_game_config(&mut self) {
        let Some((id, Ok(cfg))) = self.gamecfg.as_mut() else { return };
        if !undo_ready(cfg.changed(), self.shared.running.lock().contains_key(id.as_str())) {
            return;
        }
        match cfg.undo() {
            Ok(_) => self.shared.toast(self.t("已恢复到上次保存之前的设置。", "The settings are back to what they were before the last save.")),
            Err(e) => self.shared.toast(format!("{} {:#}", self.t("撤销失败：", "Could not undo:"), e)),
        }
        // What is shown is from before.
        self.gamecfg = None;
    }
}
