//! The launcher's settings page.

use super::*;
use crate::settings::Settings;

/// How wide the drop-down lists are: the longest of what they say fits.
const CHOICE_WIDTH: f32 = 320.0;

/// A remark under what is set, or beside it.
fn note(ui: &mut egui::Ui, text: &str) {
    ui.label(RichText::new(text).small().color(MUTED));
}

/// The arrow of what folds out: egui's own is half the size, and stands in
/// from the edge that everything else begins at.
fn fold_icon(ui: &mut egui::Ui, openness: f32, header: &egui::Response) {
    let c = header.rect.center() - egui::vec2(3.0, 0.0);
    let turn = egui::emath::Rot2::from_angle((openness - 1.0) * std::f32::consts::FRAC_PI_2);
    let corners = [egui::vec2(-5.0, -3.0), egui::vec2(5.0, -3.0), egui::vec2(0.0, 4.0)];
    let color = ui.style().interact(header).fg_stroke.color;
    ui.painter().add(egui::Shape::convex_polygon(corners.map(|p| c + turn * p).to_vec(), color, Stroke::NONE));
}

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
                section(ui, self.t(Text::General), |ui| changed |= self.general_settings(ui, &mut s));
                section(ui, self.t(Text::Downloads), |ui| changed |= self.download_settings(ui, &mut s));
                section(ui, self.t(Text::Storage), |ui| changed |= self.storage_settings(ui, &mut s));
                // Come here by the top bar's update button: the update is
                // in the last of the sections, below what the window shows.
                if std::mem::take(&mut self.to_update) {
                    ui.scroll_to_cursor(Some(Align::TOP));
                }
                section(ui, self.t(Text::AboutUpdates), |ui| changed |= self.about_settings(ui, &mut s));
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

    /// The language, the window and what the launcher does by itself.
    /// Returns whether `s` was changed, as each of these sections does.
    fn general_settings(&mut self, ui: &mut egui::Ui, s: &mut Settings) -> bool {
        let mut changed = false;
        // The first thing on the page, and "Language" beside the word for
        // it: who cannot read the language that is set has to find the way
        // out of it. In the list each language goes by its own name.
        let mut name = self.t(Text::Language).to_string();
        let known_by = i18n::tr(Lang::En, Text::Language);
        if name != known_by {
            name = format!("{} / {}", name, known_by);
        }
        setting_row(ui, &name, |ui| {
            egui::ComboBox::from_id_salt("language")
                .width(CHOICE_WIDTH)
                // All of them in sight, in the smallest window as well.
                .height(480.0)
                .selected_text(s.language.name())
                .show_ui(ui, |ui| {
                    ui.spacing_mut().interact_size.y = 24.0;
                    ui.spacing_mut().button_padding.y = 1.0;
                    ui.spacing_mut().item_spacing.y = 1.0;
                    for lang in Lang::ALL {
                        changed |= ui.selectable_value(&mut s.language, lang, lang.name()).on_hover_cursor(HAND).changed();
                    }
                })
                .response
                .on_hover_cursor(HAND);
        });
        setting_row(ui, self.t(Text::WindowSize), |ui| {
            let said = |lock: Option<WindowSize>| lock.map_or(self.t(Text::WindowSizeFree), WindowSize::name);
            let work = self.work_area;
            let now = s.window_lock();
            egui::ComboBox::from_id_salt("window_size")
                .width(CHOICE_WIDTH)
                .selected_text(said(now))
                .show_ui(ui, |ui| {
                    for lock in std::iter::once(None).chain(WindowSize::ALL.map(Some)) {
                        // A size the screen has no room for is not offered,
                        // and says why.
                        let fits = lock.is_none_or(|size| size.fits(work));
                        let name = match fits {
                            true => said(lock).to_string(),
                            false => format!("{}  ·  {}", said(lock), self.t(Text::LargerScreen)),
                        };
                        let choice = ui.add_enabled(fits || lock == now, egui::SelectableLabel::new(lock == now, name));
                        if choice.on_hover_cursor(HAND).clicked() && lock != now {
                            s.set_window_lock(lock);
                            changed = true;
                        }
                    }
                })
                .response
                .on_hover_cursor(HAND);
        });
        changed |= ui.checkbox(&mut s.minimize_on_launch, self.t(Text::MinimizeLauncherGameStarts)).on_hover_cursor(HAND).changed();
        changed |= ui
            .checkbox(&mut s.video_background, self.t(Text::PlayGameVideoWallpaper))
            .on_hover_cursor(HAND)
            .on_hover_text(self.t(Text::PlaysHomePageOnlyStops))
            .changed();
        if let (true, Some(obstacle)) = (s.video_background, self.video_obstacle) {
            // Ticked, and nothing moves: why.
            note(ui, self.t(match obstacle {
                crate::video::Obstacle::NoDecoder => Text::PcGraphicsCardCannotDecode,
                crate::video::Obstacle::NoMediaFoundation => Text::VideoWallpapersNeedMediaFeature,
                crate::video::Obstacle::FramesLeaveCard => Text::PcGraphicsCardListsDecoder,
            }));
        }
        changed |= ui.checkbox(&mut s.close_to_tray, self.t(Text::ClosingWindowHidesTrayDownloads)).on_hover_cursor(HAND).changed();
        changed
    }

    /// How fast downloads go, and when; and out of the way, how they are
    /// made, which is right as it is for nearly everyone.
    fn download_settings(&mut self, ui: &mut egui::Ui, s: &mut Settings) -> bool {
        let mut changed = false;
        setting_row(ui, self.t(Text::SpeedLimit), |ui| {
            let speed = egui::DragValue::new(&mut s.speed_limit_mb).range(0.0..=10000.0).speed(0.5).suffix(" MB/s");
            changed |= ui.add(speed).on_hover_cursor(HAND).changed();
            note(ui, self.t(Text::ZeroIsUnlimited));
        });
        // One setting with three choices, and the speed that goes with the
        // second of them.
        setting_row(ui, self.t(Text::DownloadsGameRuns), |ui| {
            use crate::settings::WhilePlaying;
            // A choice the row has no room left for goes under the first,
            // whole.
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
        note(ui, self.t(Text::CountsGameStartedLauncherRuns));
        let advanced = egui::CollapsingHeader::new(self.t(Text::Advanced)).id_salt("downloads_advanced").icon(fold_icon).show_unindented(ui, |ui| {
            setting_row(ui, self.t(Text::MaxConnections), |ui| {
                changed |= ui.add(egui::Slider::new(&mut s.max_conns, 4..=128)).on_hover_cursor(HAND).changed();
            });
            setting_row(ui, self.t(Text::AdaptiveConcurrency), |ui| {
                changed |= ui.checkbox(&mut s.adaptive, self.t(Text::AdjustConnectionsAutomaticallyUseAvailable)).on_hover_cursor(HAND).changed();
            });
            setting_row(ui, self.t(Text::DownloadBufferMemory), |ui| {
                changed |= ui.add(egui::Slider::new(&mut s.mem_budget_mb, 64..=1024).suffix(" MB")).on_hover_cursor(HAND).changed();
            });
        });
        advanced.header_response.on_hover_cursor(HAND);
        // True of the speed limit above and of the connections under Advanced:
        // below both, and in sight whether those are folded away or not.
        note(ui, self.t(Text::ConnectionSpeedSettingsApplyRunning));
        changed
    }

    /// Where games go, and what the launcher itself keeps on the disk.
    fn storage_settings(&mut self, ui: &mut egui::Ui, s: &mut Settings) -> bool {
        let mut changed = false;
        path_label(ui, self.t(Text::DefaultInstallFolder), &s.install_root());
        ui.horizontal(|ui| {
            if ui.button(self.t(Text::Change)).clicked() {
                if let Some(dir) = shell::pick_folder(self.hwnd) {
                    s.install_root = Some(dir);
                    changed = true;
                }
            }
            if s.install_root.is_some() && ui.button(self.t(Text::ResetDefault)).clicked() {
                s.install_root = None;
                changed = true;
            }
        });
        let example = s.install_root().join(app::install_subdir("hk4e_global", Source::Global, ""));
        note(ui, &format!("{} {}", self.t(Text::EachGameGoesGameServer), example.display()));
        note(ui, self.t(Text::InstallingProgramFilesMayAsk));
        ui.add_space(6.0);
        if ui.button(self.t(Text::ClearImageVideoCache)).clicked() {
            crate::cache::clear();
            self.tex.clear();
            self.shared.toast(self.t(Text::Cleared));
        }
        changed
    }

    /// Which launcher this is, a newer one, and where it is installed.
    fn about_settings(&mut self, ui: &mut egui::Ui, s: &mut Settings) -> bool {
        let shared = self.shared.clone();
        let mut changed = false;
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
        let state = shared.update.state.lock().clone();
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
        changed |= ui
            .checkbox(&mut s.notify_updates, self.t(Text::TrayMinimizedNotifyMeNew))
            .on_hover_cursor(HAND)
            .on_hover_text(self.t(Text::EveryHalfHourLauncherAsks))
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
                note(ui, self.t(Text::LauncherFolderChangedWithoutAdministrator));
                if ui.button(self.t(Text::ProtectFolder)).on_hover_cursor(HAND).clicked() {
                    self.shared.protect_launcher();
                }
            }
        }
        note(ui, self.t(Text::UnofficialThirdPartyLauncherNot));
        changed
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
            // On a line of its own: begun beside the button it would break off
            // after a few words.
            ui.end_row();
            ui.label(RichText::new(note).small().color(MUTED));
        }
    }
}
