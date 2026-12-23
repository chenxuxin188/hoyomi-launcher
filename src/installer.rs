//! The window shown when the launcher is started without being installed:
//! choose a folder, install, then hand over to the installed copy.

use crate::settings::{Lang, Settings};
use crate::setup::{self, Shortcuts};
use crate::{ui, version};
use eframe::egui::{self, Align, Color32, Layout, Margin, RichText};
use parking_lot::Mutex;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

enum Step {
    Choose,
    Installing,
    Failed(String),
    Done,
}

struct Installer {
    lang: Lang,
    path: String,
    desktop: bool,
    start_menu: bool,
    step: Arc<Mutex<Step>>,
}

pub fn run() -> anyhow::Result<()> {
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("hoyoMI Launcher")
            .with_icon(eframe::icon_data::from_png_bytes(include_bytes!("../assets/icon.png"))?)
            .with_inner_size([620.0, 430.0])
            .with_resizable(false)
            .with_maximize_button(false),
        centered: true,
        ..Default::default()
    };
    eframe::run_native(
        "hoyoMI Launcher Setup",
        options,
        Box::new(|cc| {
            let lang = Settings::load().language;
            ui::setup_fonts(&cc.egui_ctx, lang);
            ui::setup_style(&cc.egui_ctx);
            Ok(Box::new(Installer {
                lang,
                path: setup::default_dir().to_string_lossy().into_owned(),
                desktop: true,
                start_menu: true,
                step: Arc::new(Mutex::new(Step::Choose)),
            }))
        }),
    )
    .map_err(|e| anyhow::anyhow!("{}", e))
}

impl Installer {
    fn t(&self, zh: &'static str, en: &'static str) -> &'static str {
        crate::i18n::tr(self.lang, zh, en)
    }

    fn start(&self, ctx: &egui::Context) {
        *self.step.lock() = Step::Installing;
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
        // Off the UI thread: this may wait on a UAC prompt.
        std::thread::spawn(move || {
            let result = setup::install_to(&dir, Some(shortcuts)).and_then(|exe| setup::launch(&exe, &[]));
            *step.lock() = match result {
                Ok(()) => Step::Done,
                Err(e) => Step::Failed(format!("{:#}", e)),
            };
            ctx.request_repaint();
        });
    }
}

impl eframe::App for Installer {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        let (installing, error) = match &*self.step.lock() {
            Step::Done => {
                // The installed launcher is starting; this window is finished.
                ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                return;
            }
            Step::Installing => (true, None),
            Step::Failed(e) => (false, Some(e.clone())),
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
                        ui::setup_fonts(ctx, self.lang);
                    }
                });
            });
        });
        egui::CentralPanel::default().frame(frame).show(ctx, |ui| {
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
                            if let Some(dir) = rfd::FileDialog::new().pick_folder() {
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
            ui.label(
                RichText::new(self.t(
                    "安装到 Program Files 会请求一次管理员权限。游戏默认装在此目录下的 Games 文件夹。",
                    "Installing to Program Files asks for administrator permission once. Games go in the Games folder below it by default.",
                ))
                .small()
                .color(ui::MUTED),
            );
            if let Some(e) = error {
                ui.add(egui::Label::new(RichText::new(e).color(ui::DANGER)).wrap());
            }
        });
        if installing {
            ctx.request_repaint_after(Duration::from_millis(200));
        }
    }
}
