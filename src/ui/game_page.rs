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
                            let running = shared.running.lock().contains_key(&id);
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
                                    .add_enabled(!busy && !running, egui::Button::new(self.t("移除记录", "Forget this folder")))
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
                    section(ui, self.t("语音包", "Voice-over packs"), |ui| {
                        ui.horizontal_wrapped(|ui| {
                            for l in &langs {
                                let mut on = gs.audio_langs.contains(l);
                                if ui
                                    .checkbox(&mut on, lang_name(l, self.lang))
                                    .on_hover_cursor(HAND)
                                    .changed()
                                {
                                    if on {
                                        gs.audio_langs.push(l.clone());
                                    } else {
                                        gs.audio_langs.retain(|x| x != l);
                                    }
                                }
                            }
                        });
                        let installed_fields: Vec<String> = info
                            .as_ref()
                            .and_then(|i| i.state.as_ref())
                            .map(|s| s.fields.clone())
                            .unwrap_or_default();
                        let installed_langs: Vec<&String> = langs
                            .iter()
                            .filter(|l| installed_fields.iter().any(|f| f.starts_with(l.as_str())))
                            .collect();
                        let mut want: Vec<&String> =
                            langs.iter().filter(|l| gs.audio_langs.contains(l)).collect();
                        want.sort();
                        let mut have = installed_langs.clone();
                        have.sort();
                        if info
                            .as_ref()
                            .and_then(|i| i.state.as_ref())
                            .is_some_and(|s| !s.tag.is_empty())
                            && want != have
                        {
                            ui.horizontal(|ui| {
                                ui.label(
                                    RichText::new(self.t("语音包选择已更改", "Voice-over selection changed"))
                                        .color(ACCENT_DIM),
                                );
                                if ui
                                    .add_enabled(!busy, egui::Button::new(self.t("应用更改", "Apply")))
                                    .clicked()
                                {
                                    // Save first so the task sees the new selection.
                                    let mut s = shared.settings.lock();
                                    *s.game(&id) = gs.clone();
                                    s.save();
                                    drop(s);
                                    shared.start_task(entry, TaskKind::Update);
                                    self.page = Page::Home;
                                }
                            });
                        }
                    });
                }

                section(ui, self.t("启动选项", "Launch options"), |ui| {
                    ui.horizontal_wrapped(|ui| {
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
                self.game_config_section(ui, entry);
                section(ui, self.t("游戏时长", "Playtime"), |ui| {
                    ui.horizontal(|ui| {
                        ui.label(format!(
                            "{}h {}m",
                            gs.playtime_secs / 3600,
                            (gs.playtime_secs % 3600) / 60
                        ));
                        if ui.button(self.t("重置时长", "Reset playtime")).clicked() {
                            gs.playtime_secs = 0;
                        }
                    });
                });

                if gs != original {
                    *shared.settings.lock().game(&id) = gs;
                    shared.settings_changed();
                }
            },
        );
        if home {
            self.page = Page::Home;
        }
    }

    /// The game's own settings (resolution, graphics, volume); see `gamecfg`.
    pub(super) fn game_config_section(&mut self, ui: &mut egui::Ui, entry: &Arc<GameEntry>) {
        let Some(kind) = gamecfg::Kind::of(&entry.game.biz) else { return };
        let id = entry.game.id.clone();
        let running = self.shared.running.lock().contains_key(&id);
        // The game writes its settings back while it runs and when it exits,
        // so what was read before is stale once it has closed.
        if self.gamecfg_running && !running {
            self.gamecfg = None;
        }
        self.gamecfg_running = running;
        if self.gamecfg.as_ref().is_none_or(|(loaded, _)| *loaded != id) {
            self.gamecfg = Some((id.clone(), gamecfg::load(&entry.settings())));
        }
        let lang = self.lang;
        let t = |zh: &'static str, en: &'static str| i18n::tr(lang, zh, en);
        let (mut save, mut reload) = (false, false);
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
                egui::Grid::new(("gamecfg", n)).num_columns(4).spacing([18.0, 8.0]).show(ui, |ui| {
                    let mut column = 0;
                    for (i, f) in cfg.fields.iter_mut().enumerate().filter(|(_, f)| f.group == group) {
                        ui.label(t(f.zh, f.en));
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
            if let Some((_, Ok(cfg))) = self.gamecfg.as_mut() {
                match cfg.save() {
                    Ok(n) => {
                        // What was chosen here replaces a language still
                        // waiting from the install dialog.
                        let mut s = self.shared.settings.lock();
                        let gs = s.game(&id);
                        if gs.pending_text_lang.is_some() || gs.pending_voice_lang.is_some() {
                            gs.pending_text_lang = None;
                            gs.pending_voice_lang = None;
                            s.save();
                        }
                        drop(s);
                        self.shared.toast(format!("{} {}", t("已保存设置：", "Settings saved:"), n));
                    }
                    Err(e) => self.shared.toast(format!("{} {:#}", t("保存失败：", "Could not save:"), e)),
                }
            }
        }
        if reload {
            self.gamecfg = None;
        }
    }
}
