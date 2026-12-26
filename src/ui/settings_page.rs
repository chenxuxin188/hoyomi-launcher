//! The launcher's settings page.

use super::*;

impl LauncherApp {
    pub(super) fn settings_page(&mut self, ctx: &egui::Context) {
        let back = self.t(Text::Back);
        let home = settings_panel(
            ctx,
            "launcher_settings",
            self.t(Text::LauncherSettings),
            back,
            |ui| {
                let shared = self.shared.clone();
                let mut s = shared.settings.lock().clone();
                let before_lang = s.language;
                let mut changed = false;
                section(ui, self.t(Text::Language), |ui| {
                    // Each language under its own name, whatever the current
                    // one, and all of them in sight: in a list that opens,
                    // who cannot read the current one would have to find it.
                    const IN_A_ROW: usize = 5;
                    egui::Grid::new("languages")
                        .num_columns(IN_A_ROW)
                        .min_col_width(156.0)
                        .spacing([12.0, 2.0])
                        .show(ui, |ui| {
                            for (i, lang) in Lang::ALL.into_iter().enumerate() {
                                changed |= ui
                                    .radio_value(&mut s.language, lang, lang.name())
                                    .on_hover_cursor(HAND)
                                    .changed();
                                if i % IN_A_ROW == IN_A_ROW - 1 {
                                    ui.end_row();
                                }
                            }
                        });
                });
                section(ui, self.t(Text::Downloads), |ui| {
                    setting_row(ui, self.t(Text::MaxConnections), |ui| {
                        changed |= ui
                            .add(egui::Slider::new(&mut s.max_conns, 4..=128))
                            .on_hover_cursor(HAND)
                            .changed();
                    });
                    setting_row(ui, self.t(Text::AdaptiveConcurrency), |ui| {
                        changed |= ui
                            .checkbox(
                                &mut s.adaptive,
                                self.t(
                                    Text::AdjustConnectionsAutomaticallyUseAvailable,
                                ),
                            )
                            .on_hover_cursor(HAND)
                            .changed();
                    });
                    setting_row(ui, self.t(Text::SpeedLimit), |ui| {
                        changed |= ui
                            .add(
                                egui::DragValue::new(&mut s.speed_limit_mb)
                                    .range(0.0..=10000.0)
                                    .speed(0.5)
                                    .suffix(" MB/s"),
                            )
                            .on_hover_cursor(HAND)
                            .changed();
                        ui.label(
                            RichText::new(self.t(Text::ZeroIsUnlimited))
                                .small()
                                .color(MUTED),
                        );
                    });
                    // One setting with three choices, and the speed that
                    // goes with the second of them.
                    setting_row(ui, self.t(Text::DownloadsGameRuns), |ui| {
                        use crate::settings::WhilePlaying;
                        // A choice the row has no room left for goes
                        // under the first, whole.
                        ui.style_mut().wrap_mode = Some(egui::TextWrapMode::Extend);
                        let choices = [
                            (WhilePlaying::Continue, self.t(Text::CarryOn)),
                            (WhilePlaying::Limit, self.t(Text::LimitTo)),
                            (WhilePlaying::Pause, self.t(Text::PauseThem)),
                        ];
                        for (choice, name) in choices {
                            changed |= ui.radio_value(&mut s.while_playing, choice, name).on_hover_cursor(HAND).changed();
                            if choice == WhilePlaying::Limit {
                                let speed = egui::DragValue::new(&mut s.play_limit_mb).range(0.1..=10000.0).speed(0.5).suffix(" MB/s");
                                changed |= ui.add_enabled(s.while_playing == WhilePlaying::Limit, speed).on_hover_cursor(HAND).changed();
                            }
                        }
                    });
                    ui.label(
                        RichText::new(self.t(
                            Text::CountsGameStartedLauncherRuns,
                        ))
                        .small()
                        .color(MUTED),
                    );
                    setting_row(
                        ui,
                        self.t(Text::DownloadBufferMemory),
                        |ui| {
                            changed |= ui
                                .add(egui::Slider::new(&mut s.mem_budget_mb, 64..=1024).suffix(" MB"))
                                .on_hover_cursor(HAND)
                                .changed();
                        },
                    );
                    ui.label(
                        RichText::new(self.t(
                            Text::ConnectionSpeedSettingsApplyRunning,
                        ))
                        .small()
                        .color(MUTED),
                    );
                });
                section(ui, self.t(Text::Window), |ui| {
                    changed |= ui
                        .checkbox(&mut s.lock_window_size, self.t(Text::LockWindowSize))
                        .on_hover_cursor(HAND)
                        .changed();
                    // A size the screen has no room for is not offered.
                    let work = self.work_area;
                    ui.horizontal(|ui| {
                        for size in WindowSize::ALL {
                            let fits = size.fits(work);
                            let choice = ui.add_enabled(
                                s.lock_window_size && (fits || s.window_size == size),
                                egui::RadioButton::new(s.window_size == size, size.name()),
                            );
                            let choice = if fits {
                                choice.on_hover_cursor(HAND)
                            } else {
                                choice.on_disabled_hover_text(self.t(Text::LargerScreen))
                            };
                            if choice.clicked() && s.window_size != size {
                                s.window_size = size;
                                changed = true;
                            }
                        }
                    });
                    ui.label(
                        RichText::new(self.t(
                            Text::NotLockedDragWindowEdges,
                        ))
                        .small()
                        .color(MUTED),
                    );
                });
                section(ui, self.t(Text::Behaviour), |ui| {
                    changed |= ui
                        .checkbox(
                            &mut s.minimize_on_launch,
                            self.t(
                                Text::MinimizeLauncherGameStarts,
                            ),
                        )
                        .on_hover_cursor(HAND)
                        .changed();
                    changed |= ui
                        .checkbox(
                            &mut s.video_background,
                            self.t(Text::PlayGameVideoWallpaper),
                        )
                        .on_hover_text(self.t(
                            Text::PlaysHomePageOnlyStops,
                        ))
                        .changed();
                    if let (true, Some(obstacle)) = (s.video_background, self.video_obstacle) {
                        // Ticked, and nothing moves: why.
                        let why = match obstacle {
                            crate::video::Obstacle::NoDecoder => self.t(
                                Text::PcGraphicsCardCannotDecode,
                            ),
                            crate::video::Obstacle::NoMediaFoundation => self.t(
                                Text::VideoWallpapersNeedMediaFeature,
                            ),
                            crate::video::Obstacle::FramesLeaveCard => self.t(
                                Text::PcGraphicsCardListsDecoder,
                            ),
                        };
                        ui.label(RichText::new(why).small().color(MUTED));
                    }
                    {
                        changed |= ui
                            .checkbox(
                                &mut s.close_to_tray,
                                self.t(
                                    Text::ClosingWindowHidesTrayDownloads,
                                ),
                            )
                            .on_hover_cursor(HAND)
                            .changed();
                    }
                    changed |= ui
                        .checkbox(
                            &mut s.notify_updates,
                            self.t(
                                Text::TrayMinimizedNotifyMeNew,
                            ),
                        )
                        .on_hover_cursor(HAND)
                        .on_hover_text(self.t(
                            Text::EveryHalfHourLauncherAsks,
                        ))
                        .changed();
                });
                section(ui, self.t(Text::Installation), |ui| {
                    path_label(
                        ui,
                        self.t(Text::DefaultInstallFolder),
                        &s.install_root(),
                    );
                    ui.horizontal(|ui| {
                        if ui.button(self.t(Text::Change)).clicked() {
                            if let Some(dir) = shell::pick_folder(self.hwnd) {
                                s.install_root = Some(dir);
                                changed = true;
                            }
                        }
                        if s.install_root.is_some()
                            && ui.button(self.t(Text::ResetDefault)).clicked()
                        {
                            s.install_root = None;
                            changed = true;
                        }
                    });
                    let example = app::install_subdir("hk4e_global", Source::Global, "");
                    ui.label(
                        RichText::new(format!(
                            "{} {}",
                            self.t(
                                Text::EachGameGoesGameServer,
                            ),
                            s.install_root().join(example).display()
                        ))
                        .small()
                        .color(MUTED),
                    );
                    let note = self.t(
                        Text::InstallingProgramFilesMayAsk,
                    );
                    ui.label(RichText::new(note).small().color(MUTED));
                });
                section(ui, self.t(Text::Cache), |ui| {
                    if ui.button(self.t(Text::ClearImageVideoCache)).clicked() {
                        // A video that is playing is in use and stays.
                        for folder in ["img", "video"] {
                            for file in std::fs::read_dir(util::cache_dir().join(folder)).into_iter().flatten().flatten() {
                                let _ = std::fs::remove_file(file.path());
                            }
                        }
                        self.tex.clear();
                        shared.toast(self.t(Text::Cleared));
                    }
                });
                // Come here by the top bar's update button: the update is
                // in the last of the sections, below what the window shows.
                if std::mem::take(&mut self.to_update) {
                    ui.scroll_to_cursor(Some(Align::TOP));
                }
                section(ui, self.t(Text::About), |ui| {
                    ui.horizontal(|ui| {
                        ui.label(format!("hoyoMI Launcher {}", version::CURRENT));
                        // Where the source, the releases and the issues are.
                        let page = format!("https://github.com/{}", update::REPO);
                        if ui
                            .button(self.t(Text::GithubRepository))
                            .on_hover_cursor(HAND)
                            .on_hover_text(&page)
                            .clicked()
                        {
                            launch::open_path(&page);
                        }
                        // What the launcher did of late: asked for with a bug report.
                        if ui.button(self.t(Text::OpenLogFolder)).on_hover_cursor(HAND).clicked() {
                            open_log_folder();
                        }
                    });
                    let state = shared.update.lock().clone();
                    ui.horizontal_wrapped(|ui| match &state {
                        update::State::Checking => {
                            ui.spinner();
                            ui.label(self.t(Text::CheckingUpdates));
                        }
                        update::State::Downloading(release, fraction) => {
                            ui.add(egui::ProgressBar::new(*fraction).desired_width(240.0).show_percentage());
                            ui.label(format!("{} {}", self.t(Text::DownloadingUpdate), release.version));
                        }
                        _ => {
                            if ui.button(self.t(Text::CheckUpdates)).clicked() {
                                shared.check_update();
                            }
                            match &state {
                                // Also one that could not be put in place:
                                // it is there to be tried again as it is.
                                update::State::Available(release) | update::State::Failed(update::Failure { retry: Some(release), .. }) => {
                                    self.update_offer(ui, release);
                                }
                                update::State::UpToDate => {
                                    ui.label(RichText::new(self.t(Text::UpToDate)).color(MUTED));
                                }
                                _ => {}
                            }
                        }
                    });
                    if let update::State::Failed(failure) = &state {
                        // What happened, in the language of the interface,
                        // and under it the error as it reads: that is
                        // English, and what a report of it is asked for.
                        ui.add(egui::Label::new(RichText::new(failure.said(self.lang)).color(DANGER)).wrap());
                        ui.add(egui::Label::new(RichText::new(&failure.detail).small().color(MUTED)).wrap());
                    }
                    changed |= ui
                        .checkbox(&mut s.check_updates, self.t(Text::CheckLauncherUpdatesAutomatically))
                        .on_hover_cursor(HAND)
                        .changed();
                    // Its folder was asked of the disk when the window was made, not
                    // at every layout.
                    if let Some(dir) = self.own_dir.clone() {
                        path_label(ui, self.t(Text::LauncherLocation), &dir);
                        ui.horizontal(|ui| {
                            if ui.button(self.t(Text::OpenLauncherFolder)).clicked() {
                                launch::open_path(&dir.to_string_lossy());
                            }
                            if ui
                                .button(RichText::new(self.t(Text::UninstallLauncherButton)).color(DANGER))
                                .clicked()
                            {
                                self.dialog = Some(Dialog::UninstallLauncher);
                            }
                        });
                        if setup::unprotected() {
                            ui.label(
                                RichText::new(self.t(
                                    Text::LauncherFolderChangedWithoutAdministrator,
                                ))
                                .small()
                                .color(MUTED),
                            );
                            if ui.button(self.t(Text::ProtectFolder)).on_hover_cursor(HAND).clicked() {
                                self.shared.protect_launcher();
                            }
                        }
                    }
                    ui.label(
                        RichText::new(self.t(
                            Text::UnofficialThirdPartyLauncherNot,
                        ))
                        .small()
                        .color(MUTED),
                    );
                });
                if changed {
                    let lang_changed = s.language != before_lang;
                    // Only what this page edits: the rest may have been
                    // changed by other threads meanwhile.
                    shared.settings.lock().take_page(s);
                    // Written once the slider or the typing has come to rest.
                    shared.settings_changed();
                    shared.apply_tuning();
                    // The next layout is what acts on a change to the window's size.
                    ui.ctx().request_repaint();
                    if lang_changed {
                        // Another script may need another font; names, news
                        // and banners come in the new language.
                        let lang = shared.settings.lock().language;
                        if let Err(e) = setup_fonts(ui.ctx(), lang) {
                            crate::note!("fonts: {:#}", e);
                        }
                        self.reload_catalogs();
                    }
                }
            },
        );
        if home {
            self.page = Page::Home;
        }
    }

    /// The button that puts `release` in place of this launcher, what the
    /// restart it ends with does to the tasks at work, and the way to what
    /// is new in it.
    fn update_offer(&self, ui: &mut egui::Ui, release: &update::Release) {
        let text = i18n::tr1(self.lang, Text::UpdateRestart, &release.version);
        let go = egui::Button::new(RichText::new(text).strong().color(Color32::BLACK)).fill(ACCENT);
        // What the restart does to the tasks at work is said before it is
        // asked for.
        let (moving, working) = self.shared.across_restart();
        let note = match (moving, working) {
            (true, _) => Some(self.t(
                Text::GameBeingMovedLauncherUpdated,
            )),
            (false, true) => Some(self.t(
                Text::DownloadsRepairsUnderWayPause,
            )),
            (false, false) => None,
        };
        let mut go = ui.add_enabled(!moving, go);
        if let Some(note) = note {
            go = go.on_hover_text(note).on_disabled_hover_text(note);
        }
        if go.clicked() {
            self.shared.install_update();
        }
        if is_web_link(&release.page) && ui.link(self.t(Text::WhatNew)).clicked() {
            launch::open_path(&release.page);
        }
        if let Some(note) = note {
            ui.label(RichText::new(note).small().color(MUTED));
        }
    }
}
