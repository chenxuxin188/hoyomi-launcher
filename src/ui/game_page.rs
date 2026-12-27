//! A game's settings page: its folder, voice packs, repair, uninstall and
//! the game's own settings.

use super::*;

impl LauncherApp {
    pub(super) fn game_page(&mut self, ctx: &egui::Context, entry: Option<&Arc<GameEntry>>) {
        let back = self.t(Text::Back);
        let home = settings_panel(
            ctx,
            "game_settings",
            self.t(Text::GameSettings),
            back,
            |ui| {
                let Some(entry) = entry else {
                    ui.label(self.t(Text::SelectGameFirst));
                    return;
                };
                let shared = self.shared.clone();
                let id = entry.game.id.clone();
                let info = shared.installs.get(&id);
                let task = shared.active_task(&id);
                let busy = task.as_ref().is_some_and(|t| !t.phase().is_final()) || shared.uninstalling(&id);
                // What this launcher has started is told apart: see below.
                let playing = self.watch_playing(ui.ctx(), entry);
                let (launched, running) = (playing == Playing::Launched, playing != Playing::No);
                // Unless the task on show accounts for it: one at work may
                // not have made the folder yet. One that has failed with
                // the drive gone from under it does not, and what would
                // work on the folder is not offered while it is on show.
                let excused = info.as_ref().is_some_and(|i| app::accounts_for(task.as_ref().map(|t| (t.kind, t.phase())), i.reach));
                let unreachable = !excused && info.as_ref().is_some_and(|i| !i.reachable());
                let original: GameSettings = shared.settings.lock().game(&id).clone();
                let mut gs = original.clone();

                section(ui, self.t(Text::Installation), |ui| match &info {
                    Some(i) if unreachable => {
                        // What is in the folder is not known: nothing is
                        // offered that would work on it, or install over it.
                        path_label(ui, self.t(Text::Location), &i.path);
                        ui.label(
                            RichText::new(self.t(Text::GameFolderCannotReachedRight))
                                .color(DANGER),
                        );
                        ui.add(egui::Label::new(RichText::new(unreachable_hint(self.lang, i.reach)).color(MUTED)).wrap());
                        ui.horizontal_wrapped(|ui| {
                            if ui.button(self.t(Text::Retry)).clicked() {
                                shared.recheck_install(entry, true);
                            }
                            if ui.button(self.t(Text::LocateAgain)).clicked() {
                                self.locate_existing(entry);
                            }
                            if ui
                                .button(self.t(Text::ForgetFolder))
                                .on_hover_text(self.t(
                                    Text::OnlyLauncherRecordFolderGoes,
                                ))
                                .clicked()
                            {
                                shared.forget_folder(entry);
                            }
                        });
                        if gs.playtime_secs > 0 {
                            playtime_line(ui, self.lang, &id, &mut gs);
                        }
                    }
                    Some(i) => {
                        path_label(ui, self.t(Text::Location), &i.path);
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
                            self.t(Text::InstalledLabel),
                            ver,
                            self.t(Text::Latest),
                            latest
                        ));
                        playtime_line(ui, self.lang, &id, &mut gs);
                        if shared.uninstalling(&id) {
                            // Why the buttons below are not to be had.
                            ui.horizontal(|ui| {
                                ui.add(egui::Spinner::new().size(16.0));
                                ui.label(self.t(Text::DeletingGameFiles));
                            });
                        } else if i.removing() {
                            ui.label(RichText::new(self.t(Text::UninstallUnfinished)).color(DANGER));
                        }
                        ui.horizontal_wrapped(|ui| {
                            if ui.button(self.t(Text::OpenGameFolder)).clicked() {
                                launch::open_path(&i.path.to_string_lossy());
                            }
                            let shots = entry
                                .config
                                .as_ref()
                                .map(|c| c.game_screenshot_dir.clone())
                                .unwrap_or_default();
                            if !shots.is_empty() && ui.button(self.t(Text::Screenshots)).clicked()
                            {
                                let p = util::safe_join(&i.path, &shots).unwrap_or_default();
                                if p.is_dir() {
                                    launch::open_path(&p.to_string_lossy());
                                } else {
                                    shared.toast(self.t(Text::NoScreenshotsYet));
                                }
                            }
                        });
                        // Not for every day, and the last of them takes the
                        // game away: apart from the buttons above.
                        ui.add_space(6.0);
                        ui.label(RichText::new(self.t(Text::Maintenance)).small().color(MUTED));
                        ui.horizontal_wrapped(|ui| {
                            if ui
                                .add_enabled(
                                    !busy && !running,
                                    egui::Button::new(self.t(Text::VerifyRepair)),
                                )
                                .on_disabled_hover_text(self.t(
                                    Text::NotWhileBusyRepair,
                                ))
                                .clicked()
                            {
                                shared.start_task(entry, TaskKind::Repair);
                                self.page = Page::Home;
                            }
                            if ui
                                .add_enabled(
                                    !busy && !running,
                                    egui::Button::new(self.t(Text::MoveElsewhere)),
                                )
                                .on_disabled_hover_text(self.t(
                                    Text::NotWhileBusyMove,
                                ))
                                .clicked()
                            {
                                self.dialog = Some(Dialog::Move(entry.clone(), i.path.to_string_lossy().to_string()));
                            }
                            if i.state.is_none() {
                                // Nothing here was installed by the launcher,
                                // so there is nothing for it to uninstall:
                                // the folder was located, and can be let go.
                                if ui
                                    .add_enabled(!busy && !launched, egui::Button::new(self.t(Text::ForgetFolder)))
                                    .on_hover_text(self.t(
                                        Text::OnlyLauncherRecordFolderGoes,
                                    ))
                                    .clicked()
                                {
                                    shared.forget_folder(entry);
                                }
                            } else if ui
                                .add_enabled(
                                    !busy && !running,
                                    egui::Button::new(
                                        RichText::new(self.t(Text::Uninstall)).color(DANGER),
                                    ),
                                )
                                .on_disabled_hover_text(self.t(
                                    Text::NotWhileBusyUninstall,
                                ))
                                .clicked()
                            {
                                self.dialog = Some(Dialog::Uninstall(entry.clone()));
                            }
                        });
                    }
                    None => {
                        ui.label(self.t(Text::NotInstalledSentence));
                        // The hours outlast the game, and go on from there
                        // once it is back.
                        if gs.playtime_secs > 0 {
                            playtime_line(ui, self.lang, &id, &mut gs);
                        }
                        ui.horizontal(|ui| {
                            if ui.button(self.t(Text::InstallGame)).clicked() {
                                self.open_install_dialog(entry);
                                self.page = Page::Home;
                            }
                            if ui
                                .button(self.t(Text::LocateExistingInstall))
                                .clicked()
                            {
                                self.locate_existing(entry);
                            }
                        });
                    }
                });
                // Of a game with no folder at all, the install dialog asks for
                // the packs, and there is nothing it has saved to set. An
                // install not finished, and a folder that was located and
                // not verified yet, go by the ticks here. Of a folder that
                // cannot be reached it is not known what packs it has, and
                // ticks would pass for the answer; what the game has saved
                // is on this PC all the same.
                let on_record = info.is_some();
                let main = entry.branch.as_ref().and_then(|b| b.main.as_ref()).filter(|_| on_record && !unreachable);
                let langs = main.map(task::audio_languages).unwrap_or_default();
                if !on_record {
                    // Nothing read or ticked for an install that is gone
                    // waits here for the next one.
                    self.voice_pending = None;
                    self.gamecfg = None;
                }
                if !langs.is_empty() {
                    let state = info.as_ref().and_then(|i| i.state.as_ref());
                    // A game that is installed has the packs it has, and
                    // the ticks here are a wish until Apply is pressed:
                    // nothing is kept of them, and no later update or
                    // repair acts on them. Before that (a folder not verified, or a
                    // first install not finished, which have no Apply) the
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
                    section(ui, self.t(Text::VoiceOverPacks), |ui| {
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
                                        Text::NotTaskProgressCancelChange,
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
                                    RichText::new(self.t(Text::VoiceOverSelectionChanged))
                                        .color(ACCENT_DIM),
                                );
                                if ui
                                    .add_enabled(!busy && !running, egui::Button::new(self.t(Text::Apply)))
                                    .on_disabled_hover_text(self.t(
                                        Text::NotWhileBusyVoicePacks,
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

                // The rate is written to the graphics settings the game has saved,
                // or to those of the preset it has saved: not before either.
                let fps_not_yet = gs.unlock_fps
                    && self.gamecfg.as_ref().is_some_and(|(loaded, state)| *loaded == id && !state.as_ref().is_ok_and(|cfg| cfg.takes_unlocked_fps()));
                section(ui, self.t(Text::LaunchOptions), |ui| {
                    setting_row(ui, self.t(Text::DisplayMode), |ui| {
                        egui::ComboBox::from_id_salt("display_mode")
                            .width(240.0)
                            .selected_text(self.t(display_mode_name(gs.display_mode)))
                            .show_ui(ui, |ui| {
                                for mode in DisplayMode::ALL {
                                    ui.selectable_value(&mut gs.display_mode, mode, self.t(display_mode_name(mode))).on_hover_cursor(HAND);
                                }
                            })
                            .response
                            .on_hover_cursor(HAND);
                    });
                    ui.horizontal(|ui| {
                        setting_label(ui, |ui| {
                            ui.checkbox(&mut gs.custom_resolution, self.t(Text::CustomResolution)).on_hover_cursor(HAND);
                        });
                        ui.add_enabled_ui(gs.custom_resolution, |ui| {
                            ui.add(egui::DragValue::new(&mut gs.width).range(640..=7680).suffix(" px")).on_hover_cursor(HAND);
                            ui.label("×");
                            ui.add(egui::DragValue::new(&mut gs.height).range(360..=4320).suffix(" px")).on_hover_cursor(HAND);
                        });
                    });
                    // Only for a game that takes a rate its own menu does
                    // not offer.
                    if gamecfg::unlocked_fps(&entry.game.biz).is_some() {
                        ui.checkbox(&mut gs.unlock_fps, self.t(Text::Unlock120Fps)).on_hover_cursor(HAND).on_hover_text(self.t(Text::Unlock120FpsHint));
                    }
                    if fps_not_yet {
                        ui.label(RichText::new(self.t(Text::Unlock120FpsNotYet)).small().color(ACCENT_DIM));
                    }
                    setting_row(ui, self.t(Text::ExtraArguments), |ui| {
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
                if on_record {
                    self.game_config_section(ui, entry);
                }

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
    pub(super) fn game_config_section(&mut self, ui: &mut egui::Ui, entry: &Arc<GameEntry>) {
        let Some(kind) = gamecfg::Kind::of(&entry.game.biz) else { return };
        // All that could be set of this one here is the size it starts at,
        // and that is among the launch options (see `gamecfg`).
        if kind == gamecfg::Kind::Zenless {
            return;
        }
        let id = entry.game.id.clone();
        // Whoever started it: see `game_page`.
        let running = self.playing(&id) != Playing::No;
        // The game writes its settings back while it runs and when it exits,
        // so what was read before is stale once it has closed.
        // Also where it ran from start to end while this page was not laid
        // out (the launcher minimized, or another page open with changes
        // made here kept for the way back).
        let (played, unlocked) = self.shared.settings.lock().games.get(&id).map_or((None, false), |g| (g.last_played, g.unlock_fps));
        let unlocked = gamecfg::unlocked_fps(&entry.game.biz).filter(|_| unlocked);
        if (self.gamecfg_running && !running) || played != self.gamecfg_played {
            self.gamecfg = None;
        }
        self.gamecfg_running = running;
        if self.gamecfg.as_ref().is_none_or(|(loaded, _)| *loaded != id) {
            self.gamecfg = Some((id.clone(), gamecfg::load(&entry.settings())));
            self.gamecfg_played = played;
        }
        let lang = self.lang;
        let t = |text: Text| i18n::tr(lang, text);
        let (mut save, mut reload, mut undo) = (false, false, false);
        let mut failed = None;
        let Some((_, state)) = self.gamecfg.as_mut() else { return };
        section(ui, t(Text::InGameSettings), |ui| {
            let cfg = match state {
                Ok(cfg) => cfg,
                Err(_) => {
                    ui.label(t(
                        Text::NoSavedSettingsFoundGame,
                    ));
                    reload = ui.button(t(Text::Reload)).clicked();
                    return;
                }
            };
            ui.spacing_mut().slider_width = 150.0;
            let groups = [
                (Group::Language, t(Text::Language)),
                (Group::Graphics, t(Text::Graphics)),
                (Group::Audio, t(Text::Volume)),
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
                        let name = RichText::new(f.label.said(lang));
                        if f.kept {
                            ui.add(egui::Label::new(name.color(ACCENT_DIM)).wrap()).on_hover_text(t(Text::AppliedBeforeEachStart));
                        } else {
                            ui.add(egui::Label::new(name).wrap());
                        }
                        // The tick among the launch options decides it.
                        let fixed = unlocked.filter(|_| f.is_unlocked_fps());
                        match &f.widget {
                            _ if fixed.is_some() => {
                                ui.label(fixed.unwrap_or_default().to_string()).on_hover_text(t(Text::Unlock120Fps));
                            }
                            Widget::Choice(options) => {
                                let label = |o: &(Val, gamecfg::Label)| o.1.said(lang);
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
                            Text::VoiceLanguageNeedsVoicePack,
                        ))
                        .small()
                        .color(MUTED),
                    );
                }
                ui.add_space(4.0);
            }
            if !(cfg.has(Group::Graphics) && cfg.has(Group::Audio)) {
                ui.label(
                    RichText::new(t(
                        Text::GameNotSavedGraphicsVolume,
                    ))
                    .small()
                    .color(MUTED),
                );
            }
            ui.horizontal(|ui| {
                let ready = cfg.changed() && !running;
                let go = egui::Button::new(RichText::new(t(Text::SaveGame)).strong().color(Color32::BLACK))
                    .fill(ACCENT);
                save = ui.add_enabled(ready, go).clicked();
                reload = ui.button(t(Text::Reload)).clicked();
                // Only while there is a save to take back.
                if cfg.undoable {
                    let unsaved = cfg.changed();
                    let button = ui
                        .add_enabled(undo_ready(unsaved, running), egui::Button::new(t(Text::UndoLastSave)))
                        .on_hover_text(t(
                            Text::PutsSettingsChangedLastSave,
                        ));
                    // Why it cannot be pressed, where that is for the user
                    // to end (of a game that runs, the note below tells).
                    let button = if unsaved {
                        button.on_disabled_hover_text(t(
                            Text::UnsavedChangesPageSaveThem,
                        ))
                    } else {
                        button
                    };
                    undo = button.clicked();
                }
                // Every other section of the page saves by itself; this one
                // waits for its button, and says so while it does.
                if cfg.changed() {
                    ui.label(RichText::new(t(Text::UnsavedChanges)).small().color(ACCENT_DIM));
                }
            });
            let note = if running {
                t(
                    Text::GameRunningSaveAfterExits,
                )
            } else {
                t(
                    Text::TakesEffectNextTimeGame,
                )
            };
            ui.label(RichText::new(note).small().color(MUTED));
            if cfg.fields.iter().any(|f| f.kept)
                && ui.button(t(Text::StopApplyingOptions)).on_hover_text(t(Text::StopApplyingOptionsHint)).clicked()
            {
                if let Err(e) = cfg.stop_keeping() {
                    failed = Some(format!("{} {:#}", t(Text::CouldNotSave), e));
                }
            }
        });
        if let Some(why) = failed {
            self.shared.toast(why);
        }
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

    /// What the main button does with an installed game: it starts, with
    /// the changes made on its page also where they were not saved there.
    pub(super) fn start_game(&mut self, entry: &Arc<GameEntry>) {
        let id = &entry.game.id;
        let unsaved = self.gamecfg.as_ref().is_some_and(|(of, state)| of == id && state.as_ref().is_ok_and(GameConfig::changed));
        if unsaved && !self.shared.play.is_running(id) {
            self.save_game_config();
        }
        self.shared.launch(entry);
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
                    self.shared.settings_changed();
                }
                drop(s);
                self.shared.toast(format!("{} {}", self.t(Text::SettingsSaved), n));
            }
            Err(e) => self.shared.toast(format!("{} {:#}", self.t(Text::CouldNotSave), e)),
        }
    }

    /// What "Undo last save" does: the settings the last save changed go
    /// back to what they were, and the page reads them afresh. Not while
    /// that would lose something (see `undo_ready`), by whatever way this
    /// is come to.
    pub(super) fn undo_game_config(&mut self) {
        let Some((id, Ok(cfg))) = self.gamecfg.as_mut() else { return };
        if !undo_ready(cfg.changed(), self.shared.play.is_running(id)) {
            return;
        }
        match cfg.undo() {
            Ok(_) => self.shared.toast(self.t(Text::SettingsBackTheyWereBefore)),
            Err(e) => self.shared.toast(format!("{} {:#}", self.t(Text::CouldNotUndo), e)),
        }
        // What is shown is from before.
        self.gamecfg = None;
    }
}

/// What a display mode is called in the list of them.
fn display_mode_name(mode: DisplayMode) -> Text {
    match mode {
        DisplayMode::Game => Text::DisplayModeGame,
        DisplayMode::Fullscreen => Text::Fullscreen,
        DisplayMode::Windowed => Text::Windowed,
        DisplayMode::Borderless => Text::BorderlessWindow,
    }
}

/// How long the game `id` has been played, and the button that forgets it.
fn playtime_line(ui: &mut egui::Ui, lang: Lang, id: &str, gs: &mut GameSettings) {
    ui.horizontal_wrapped(|ui| {
        ui.label(format!("{} {}", i18n::tr(lang, Text::Playtime), fmt_playtime(lang, gs.playtime_secs)));
        // Nothing to reset where nothing is counted.
        if gs.playtime_secs == 0 {
            return;
        }
        // Two clicks: the hours of years are not to go at a stray one, and
        // there is no way back.
        let label = match reset_step(reset_armed(ui.ctx(), id), false) {
            ResetStep::Wait(_) => RichText::new(i18n::tr(lang, Text::ClickAgainReset)).color(DANGER),
            _ => RichText::new(i18n::tr(lang, Text::ResetPlaytime)),
        };
        let clicked = ui.button(label).clicked();
        if reset_playtime(ui.ctx(), id, clicked) {
            gs.playtime_secs = 0;
        }
    });
}
