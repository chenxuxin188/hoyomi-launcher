//! The window shown when the launcher is started without being installed:
//! choose a folder, install, then hand over to the installed copy.

use crate::failure::{self, Cause};
use crate::settings::{Lang, Settings};
use crate::setup::{self, Shortcuts};
use crate::shell::{self, Shell};
use crate::{ui, version};
use egui::{Align, Color32, Layout, Margin, RichText};
use parking_lot::Mutex;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

#[derive(Clone)]
enum Step {
    Choose,
    Installing,
    /// With the cause, where it is one there is a sentence for (see
    /// `failure`), and the error as it reads.
    Failed(Option<Cause>, String),
    /// Installed, and the launcher started, unless the install was a
    /// test's (see `Installer::hand_over`): the window is finished.
    Done,
    /// Installed, but without shortcuts that were asked for: the window
    /// stays to say so, and the launcher is started when it is closed.
    /// Started at once, it would open in front of this window, and the
    /// one sentence that says where to find it next time would go unread.
    Unlinked(Unlinked),
}

/// An install that stands without some of its shortcuts.
#[derive(Clone)]
struct Unlinked {
    /// The folder the launcher is in.
    dir: PathBuf,
    /// The launcher there, still to be started.
    exe: PathBuf,
    missing: Vec<setup::Link>,
    /// Why the launcher did not start when the window was closed: the
    /// window has stayed to say that as well, and closes when asked again.
    not_started: Option<String>,
    /// Whether the launcher is to be started at all: see
    /// `Installer::hand_over`.
    hand_over: bool,
}

/// The window is closing, or has gone: the install whose launcher is still
/// to be started, if there is one. Taken out of `step`, so that it is
/// started once, whichever way the window went. One that did not start is
/// not tried again: the window would never close. And none where the
/// install was a test's, whose launcher is not started.
fn to_start(step: &mut Step) -> Option<Unlinked> {
    match std::mem::replace(step, Step::Done) {
        Step::Unlinked(unlinked) if unlinked.not_started.is_none() && unlinked.hand_over => Some(unlinked),
        other => {
            *step = other;
            None
        }
    }
}

/// What HOYOMI_DEBUG_INSTALL_TO=<folder> (`to`) asks for: the folder to
/// install in at once, and whether with shortcuts. Only on a data folder
/// of its own (`own_data`: HOYOMI_DATA_DIR), where the record of the
/// install is kept: the user's own is not a test's to point elsewhere. And
/// with shortcuts only where they go to a scratch folder (`scratch_links`:
/// HOYOMI_DEBUG_SHORTCUT_DIR): made in their usual places they would be
/// written over the user's own, which the test's uninstall then removes.
fn debug_install(to: Option<std::ffi::OsString>, own_data: bool, scratch_links: bool) -> Option<(String, bool)> {
    let dir = to.filter(|_| own_data)?;
    Some((dir.to_string_lossy().into_owned(), scratch_links))
}

struct Installer {
    lang: Lang,
    path: String,
    desktop: bool,
    start_menu: bool,
    step: Arc<Mutex<Step>>,
    /// The window, for the folder dialog to belong to.
    hwnd: isize,
    /// Whether the failure on show has been brought into view.
    failure_seen: bool,
    /// Whether the launcher that was installed is started, this window
    /// handing over to it: so for the Install button, not for an install
    /// a test asked for (HOYOMI_DEBUG_INSTALL_TO). That launcher would be
    /// a window and a tray icon on the user's screen that the test did not
    /// start and does not stop, and it would keep the scratch folder in use.
    hand_over: bool,
}

pub fn run() -> anyhow::Result<()> {
    let options = shell::Options {
        title: "hoyoMI Launcher",
        // High enough for the longest of the four languages, and for what
        // is said of an install that did not come about.
        size: [620.0, 500.0],
        min_size: None,
        decorations: true,
        resizable: false,
        centered: true,
        clear: [0.07, 0.08, 0.12, 1.0],
    };
    // Kept here and not with the interface, which is made anew when the
    // graphics device is lost: an install under way, and a launcher that
    // is still to be started, are not to be forgotten with it.
    let step = Arc::new(Mutex::new(Step::Choose));
    let shown = step.clone();
    let window = Shell::new()?.run(options, move |c| {
        let lang = Settings::load().language;
        ui::setup_fonts(c.ctx, lang)?;
        ui::setup_style(c.ctx);
        // HOYOMI_DEBUG_INSTALL_TO=<folder>: install there at once, as the
        // Install button would (UI testing; the button takes a click), as
        // far as a test may: see `debug_install`. The launcher is put
        // there and not started: see `Installer::hand_over`. Not in a
        // copy that is installed, which is nothing to install from.
        let asked = debug_install(
            std::env::var_os("HOYOMI_DEBUG_INSTALL_TO"),
            std::env::var_os("HOYOMI_DATA_DIR").is_some(),
            std::env::var_os("HOYOMI_DEBUG_SHORTCUT_DIR").is_some(),
        )
        .filter(|_| !setup::is_installed_copy());
        let mut installer = Installer {
            lang,
            path: setup::default_dir().to_string_lossy().into_owned(),
            desktop: true,
            start_menu: true,
            step: shown.clone(),
            hwnd: c.hwnd,
            failure_seen: false,
            // Also when the interface is made anew with the install begun.
            hand_over: asked.is_none(),
        };
        let begun = !matches!(*installer.step.lock(), Step::Choose);
        if let Some((dir, shortcuts)) = asked.filter(|_| !begun) {
            installer.path = dir;
            (installer.desktop, installer.start_menu) = (shortcuts, shortcuts);
            installer.start(c.ctx);
        }
        Ok(Box::new(installer))
    });
    // The window has gone without `update` being asked (closed from the
    // taskbar while minimized, or its graphics device gave out): the
    // launcher that was installed is as much to be started.
    let left = to_start(&mut step.lock());
    if let Some(left) = left {
        setup::launch(&left.exe, &[])?;
    }
    window
}

impl Installer {
    fn t(&self, zh: &'static str, en: &'static str) -> &'static str {
        crate::i18n::tr(self.lang, zh, en)
    }

    fn start(&mut self, ctx: &egui::Context) {
        *self.step.lock() = Step::Installing;
        self.failure_seen = false;
        // The language chosen here is the one the launcher starts in.
        let mut settings = Settings::load();
        if settings.language != self.lang {
            settings.language = self.lang;
            settings.save();
        }
        let dir = PathBuf::from(self.path.trim());
        let shortcuts = Shortcuts { desktop: self.desktop, start_menu: self.start_menu };
        let step = self.step.clone();
        let ctx = ctx.clone();
        let hand_over = self.hand_over;
        // Off the UI thread: this may wait on a UAC prompt.
        std::thread::spawn(move || {
            let result = setup::install_to(&dir, Some(shortcuts)).and_then(|done| {
                if done.missing.is_empty() {
                    if hand_over {
                        setup::launch(&done.exe, &[])?;
                    }
                    return Ok(Step::Done);
                }
                // Why, for whoever is asked about it later: the window
                // only says that they are missing.
                crate::log::start();
                for (_, why) in &done.missing {
                    crate::note!("installed to {} without a shortcut: {}", dir.display(), why);
                }
                let missing = done.missing.into_iter().map(|(link, _)| link).collect();
                Ok(Step::Unlinked(Unlinked { dir, exe: done.exe, missing, not_started: None, hand_over }))
            });
            *step.lock() = result.unwrap_or_else(|e| Step::Failed(failure::classify(&e), format!("{:#}", e)));
            ctx.request_repaint();
        });
    }

    /// Start the installed launcher if that is still to be done (see
    /// `to_start`). Why it could not be started, if so: the window then
    /// has that to say, and the install is back in `step` with it.
    fn start_installed(&self) -> Option<String> {
        let unlinked = to_start(&mut self.step.lock())?;
        let why = format!("{:#}", setup::launch(&unlinked.exe, &[]).err()?);
        crate::note!("the installed launcher was not started: {}", why);
        *self.step.lock() = Step::Unlinked(Unlinked { not_started: Some(why.clone()), ..unlinked });
        Some(why)
    }

    /// What is left of the window after an install that could not make
    /// some of its shortcuts: where the launcher is, and a button to close.
    fn without_shortcuts(&self, ctx: &egui::Context, unlinked: &Unlinked) {
        let frame = egui::Frame::new().fill(Color32::from_rgb(18, 21, 30)).inner_margin(Margin::symmetric(30, 24));
        egui::TopBottomPanel::bottom("actions").show_separator_line(false).frame(frame).show(ctx, |ui| {
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                let close = egui::Button::new(RichText::new(self.t("关闭", "Close")).strong().color(Color32::BLACK)).fill(ui::ACCENT);
                if ui.add_sized([132.0, 40.0], close).on_hover_cursor(ui::HAND).clicked() {
                    ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                }
            });
        });
        egui::CentralPanel::default().frame(frame).show(ctx, |ui| {
            ui.spacing_mut().item_spacing.y = 10.0;
            ui.horizontal(|ui| {
                ui.label(RichText::new("hoyoMI").strong().size(26.0).color(ui::ACCENT));
                ui.label(RichText::new("Launcher").size(24.0).color(Color32::from_gray(215)));
                ui.label(RichText::new(version::CURRENT).color(ui::MUTED));
            });
            ui.add_space(8.0);
            ui.add(egui::Label::new(setup::without_shortcuts(self.lang, &unlinked.dir, &unlinked.missing)).wrap());
            match &unlinked.not_started {
                Some(why) => {
                    ui.add(egui::Label::new(RichText::new(why).color(ui::DANGER)).wrap());
                }
                // Not said of a test's install, where it does not.
                None if unlinked.hand_over => {
                    let soon = self.t("关闭此窗口后启动器就会打开。", "The launcher opens when you close this window.");
                    ui.add(egui::Label::new(RichText::new(soon).color(ui::MUTED)).wrap());
                }
                None => {}
            }
            let later = self.t("以后可以运行该文件夹里的 hoyomi.exe 来启动它。", "From now on, run hoyomi.exe in that folder to start it.");
            ui.add(egui::Label::new(RichText::new(later).color(ui::MUTED)).wrap());
        });
    }
}

impl shell::App for Installer {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut shell::Frame<'_>) {
        let step = self.step.lock().clone();
        let (installing, error) = match step {
            Step::Unlinked(mut unlinked) => {
                // The Close button and the title bar's both arrive here. The
                // sentence has been read: now the launcher may take the front.
                let closing = ctx.input(|i| i.viewport().close_requested());
                if let Some(why) = closing.then(|| self.start_installed()).flatten() {
                    // It did not start: the window stays, and says why.
                    ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
                    unlinked.not_started = Some(why);
                }
                return self.without_shortcuts(ctx, &unlinked);
            }
            Step::Done => {
                // The installed launcher is starting, where it is started;
                // this window is finished.
                ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                return;
            }
            Step::Installing => (true, None),
            Step::Failed(cause, e) => (false, Some((cause, e))),
            Step::Choose => (false, None),
        };
        let frame = egui::Frame::new().fill(Color32::from_rgb(18, 21, 30)).inner_margin(Margin::symmetric(30, 24));
        egui::TopBottomPanel::bottom("actions").show_separator_line(false).frame(frame).show(ctx, |ui| {
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                let label = if installing { self.t("正在安装…", "Installing…") } else { self.t("安装", "Install") };
                let go = egui::Button::new(RichText::new(label).strong().color(Color32::BLACK)).fill(ui::ACCENT);
                let ready = !installing && !self.path.trim().is_empty();
                if ui
                    .add_sized([132.0, 40.0], |ui: &mut egui::Ui| ui.add_enabled(ready, go))
                    .on_hover_cursor(ui::HAND)
                    .clicked()
                {
                    self.start(ctx);
                }
                if ui
                    .add_enabled(!installing, egui::Button::new(self.t("取消", "Cancel")).min_size([96.0, 40.0].into()))
                    .clicked()
                {
                    ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                }
                if installing {
                    ui.spinner();
                }
                ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                    let before = self.lang;
                    egui::ComboBox::from_id_salt("language")
                        .selected_text(self.lang.name())
                        .show_ui(ui, |ui| {
                            for lang in Lang::ALL {
                                ui.selectable_value(&mut self.lang, lang, lang.name()).on_hover_cursor(ui::HAND);
                            }
                        })
                        .response
                        .on_hover_cursor(ui::HAND);
                    if self.lang != before {
                        // Without fonts the window would not have opened.
                        let _ = ui::setup_fonts(ctx, self.lang);
                    }
                });
            });
        });
        // The window has one size: what does not fit in it (a long path in
        // what is said of a failure) is scrolled to, never cut off.
        let body = |ui: &mut egui::Ui| {
            ui.spacing_mut().item_spacing.y = 10.0;
            ui.horizontal(|ui| {
                ui.label(RichText::new("hoyoMI").strong().size(26.0).color(ui::ACCENT));
                ui.label(RichText::new("Launcher").size(24.0).color(Color32::from_gray(215)));
                ui.label(RichText::new(version::CURRENT).color(ui::MUTED));
            });
            ui.label(
                RichText::new(self.t(
                    "首次运行需要先安装启动器。之后再打开这个文件会直接启动已安装的版本，版本更新时自动覆盖安装。",
                    "The launcher is installed on first run. Opening this file again starts the installed copy, and updates it when this one is newer.",
                ))
                .color(ui::MUTED),
            );
            ui.add_space(8.0);
            ui.label(self.t("安装位置", "Install location"));
            ui.add_enabled_ui(!installing, |ui| {
                ui.horizontal(|ui| {
                    let browse = self.t("浏览…", "Browse…");
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if ui.button(browse).clicked() {
                            if let Some(dir) = shell::pick_folder(self.hwnd) {
                                // A chosen folder gets its own subfolder unless it already is one.
                                let named = dir.file_name().is_some_and(|n| n == "hoyoMI Launcher");
                                let dir = if named { dir } else { dir.join("hoyoMI Launcher") };
                                self.path = dir.to_string_lossy().into_owned();
                            }
                        }
                        ui.add_sized(
                            [ui.available_width(), 34.0],
                            egui::TextEdit::singleline(&mut self.path).vertical_align(Align::Center),
                        );
                    });
                });
                let (desktop, start_menu) = (
                    self.t("创建桌面快捷方式", "Create a desktop shortcut"),
                    self.t("添加到开始菜单", "Add to the Start menu"),
                );
                ui.checkbox(&mut self.desktop, desktop).on_hover_cursor(ui::HAND);
                ui.checkbox(&mut self.start_menu, start_menu).on_hover_cursor(ui::HAND);
            });
            let Some((cause, e)) = error else {
                ui.label(
                    RichText::new(self.t(
                        "安装到 Program Files 需要管理员权限，之后每次更新启动器也会请求一次。游戏默认装在此目录下的 Games 文件夹。",
                        "Installing to Program Files asks for administrator permission, and so does each launcher update after that. Games go in the Games folder below it by default.",
                    ))
                    .small()
                    .color(ui::MUTED),
                );
                return;
            };
            // In place of the note above: what went wrong is what there is
            // to read now.
            match cause {
                // The prompt answered with No: what that means and what to
                // do, in the language chosen here, and the error as it
                // reads under it. The sentence is the one a game's install
                // has for the same thing, and fits as it is.
                Some(Cause::Declined) => {
                    ui.add(egui::Label::new(RichText::new(Cause::Declined.advice(self.lang)).color(ui::DANGER)).wrap());
                    ui.add(egui::Label::new(RichText::new(e).small().color(ui::MUTED)).wrap());
                }
                _ => {
                    ui.add(egui::Label::new(RichText::new(e).color(ui::DANGER)).wrap());
                }
            }
            if !std::mem::replace(&mut self.failure_seen, true) {
                ui.scroll_to_cursor(Some(Align::BOTTOM));
            }
        };
        egui::CentralPanel::default().frame(frame).show(ctx, |ui| {
            egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, body);
        });
        if installing {
            ctx.request_repaint_after(Duration::from_millis(200));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn unlinked() -> Unlinked {
        Unlinked {
            dir: "C:\\Apps\\hoyoMI Launcher".into(),
            exe: "C:\\Apps\\hoyoMI Launcher\\hoyomi.exe".into(),
            missing: vec![setup::Link::Desktop],
            not_started: None,
            hand_over: true,
        }
    }

    #[test]
    fn the_launcher_is_started_once_when_the_notice_of_a_missing_shortcut_is_closed() {
        let mut step = Step::Unlinked(unlinked());
        // Until the window is closed nothing has taken it: the launcher has not been started.
        assert!(matches!(step, Step::Unlinked(_)));
        assert_eq!(to_start(&mut step).map(|u| u.exe), Some(unlinked().exe));
        // Asked again by `run` once the window has gone: it is started once.
        assert!(matches!(step, Step::Done));
        assert!(to_start(&mut step).is_none());
        assert!(matches!(step, Step::Done));
    }

    #[test]
    fn a_launcher_that_did_not_start_is_not_tried_again_so_that_the_window_can_close() {
        let mut step = Step::Unlinked(Unlinked { not_started: Some("cannot start it".into()), ..unlinked() });
        assert!(to_start(&mut step).is_none());
        // And the window still has it to say.
        assert!(matches!(&step, Step::Unlinked(u) if u.not_started.as_deref() == Some("cannot start it")));
    }

    #[test]
    fn the_launcher_a_test_installed_is_not_started_however_the_window_goes() {
        // HOYOMI_DEBUG_INSTALL_TO, and a shortcut could not be made: the
        // window says so and is closed, or goes by itself.
        let mut step = Step::Unlinked(Unlinked { hand_over: false, ..unlinked() });
        assert!(to_start(&mut step).is_none());
        // Nothing keeps it from closing, and nothing is started after it.
        assert!(matches!(&step, Step::Unlinked(u) if u.not_started.is_none()));
        assert!(to_start(&mut step).is_none());
    }

    #[test]
    fn a_window_closed_at_any_other_step_starts_nothing_and_stays_at_its_step() {
        let mut step = Step::Choose;
        assert!(to_start(&mut step).is_none());
        assert!(matches!(step, Step::Choose));
        step = Step::Installing;
        assert!(to_start(&mut step).is_none());
        assert!(matches!(step, Step::Installing));
        step = Step::Failed(None, "no room".into());
        assert!(to_start(&mut step).is_none());
        assert!(matches!(&step, Step::Failed(None, why) if why == "no room"));
    }

    #[test]
    fn a_test_install_leaves_the_users_own_record_and_shortcuts_alone() {
        let to = || Some(std::ffi::OsString::from("D:\\scratch\\copy"));
        // Without a data folder of its own it would rewrite the user's install record: nothing is installed.
        assert_eq!(debug_install(to(), false, false), None);
        assert_eq!(debug_install(to(), false, true), None);
        // On its own data folder, but with nowhere of its own for shortcuts: installed without any.
        assert_eq!(debug_install(to(), true, false), Some(("D:\\scratch\\copy".to_string(), false)));
        // With a scratch folder for them, as the two boxes ticked.
        assert_eq!(debug_install(to(), true, true), Some(("D:\\scratch\\copy".to_string(), true)));
        // Not asked for.
        assert_eq!(debug_install(None, true, true), None);
    }
}
