//! The launcher's settings page.

use super::*;

impl LauncherApp {
    pub(super) fn settings_page(&mut self, ctx: &egui::Context) {
        let back = self.t("返回", "Back");
        let home = settings_panel(
            ctx,
            "launcher_settings",
            self.t("启动器设置", "Launcher settings"),
            back,
            |ui| {
                let shared = self.shared.clone();
                let mut s = shared.settings.lock().clone();
                let before_lang = s.language;
                let mut changed = false;
                section(ui, self.t("语言", "Language"), |ui| {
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
                section(ui, self.t("下载", "Downloads"), |ui| {
                    setting_row(ui, self.t("最大连接数", "Max connections"), |ui| {
                        changed |= ui
                            .add(egui::Slider::new(&mut s.max_conns, 4..=128))
                            .on_hover_cursor(HAND)
                            .changed();
                    });
                    setting_row(ui, self.t("自适应并发", "Adaptive concurrency"), |ui| {
                        changed |= ui
                            .checkbox(
                                &mut s.adaptive,
                                self.t(
                                    "自动寻找跑满带宽所需的连接数",
                                    "Adjust connections automatically to use the available bandwidth",
                                ),
                            )
                            .on_hover_cursor(HAND)
                            .changed();
                    });
                    setting_row(ui, self.t("限速", "Speed limit"), |ui| {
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
                            RichText::new(self.t("0 = 不限速", "0 = unlimited"))
                                .small()
                                .color(MUTED),
                        );
                    });
                    // One setting with three choices, and the speed that
                    // goes with the second of them.
                    setting_row(ui, self.t("游戏运行时的下载", "Downloads while a game runs"), |ui| {
                        use crate::settings::WhilePlaying;
                        // A choice the row has no room left for goes
                        // under the first, whole.
                        ui.style_mut().wrap_mode = Some(egui::TextWrapMode::Extend);
                        let choices = [
                            (WhilePlaying::Continue, self.t("照常下载", "Carry on")),
                            (WhilePlaying::Limit, self.t("限速至", "Limit to")),
                            (WhilePlaying::Pause, self.t("暂停下载", "Pause them")),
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
                            "只在由本启动器启动的游戏运行期间生效，游戏退出后下载恢复原样；暂停期间仍可在下载卡片上手动继续。",
                            "Counts while a game started from this launcher runs, and ends when it exits. A download paused this way can still be resumed from its card.",
                        ))
                        .small()
                        .color(MUTED),
                    );
                    setting_row(
                        ui,
                        self.t("下载缓冲内存上限", "Download buffer memory"),
                        |ui| {
                            changed |= ui
                                .add(egui::Slider::new(&mut s.mem_budget_mb, 64..=1024).suffix(" MB"))
                                .on_hover_cursor(HAND)
                                .changed();
                        },
                    );
                    ui.label(
                        RichText::new(self.t(
                            "连接数和限速对正在进行的下载立即生效。",
                            "Connection and speed settings apply to running downloads immediately.",
                        ))
                        .small()
                        .color(MUTED),
                    );
                });
                section(ui, self.t("窗口", "Window"), |ui| {
                    changed |= ui
                        .checkbox(&mut s.lock_window_size, self.t("锁定窗口大小", "Lock the window size"))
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
                                choice.on_disabled_hover_text(self.t("比屏幕大", "Larger than the screen"))
                            };
                            if choice.clicked() && s.window_size != size {
                                s.window_size = size;
                                changed = true;
                            }
                        }
                    });
                    ui.label(
                        RichText::new(self.t(
                            "不锁定时可以拖动窗口边缘调整大小。",
                            "When not locked, drag the window's edges to resize it.",
                        ))
                        .small()
                        .color(MUTED),
                    );
                });
                section(ui, self.t("行为", "Behaviour"), |ui| {
                    changed |= ui
                        .checkbox(
                            &mut s.minimize_on_launch,
                            self.t(
                                "启动游戏后最小化启动器",
                                "Minimize the launcher when a game starts",
                            ),
                        )
                        .on_hover_cursor(HAND)
                        .changed();
                    changed |= ui
                        .checkbox(
                            &mut s.video_background,
                            self.t("播放游戏的动态背景视频", "Play the game's video wallpaper"),
                        )
                        .on_hover_text(self.t(
                            "只在主页播放；窗口不在前台、游戏运行或隐藏到托盘时自动停止。关闭后显示静态背景图。",
                            "Plays on the home page only, and stops while the window is in the background, a game runs or the launcher is in the tray. Off: the still wallpaper.",
                        ))
                        .changed();
                    if let (true, Some(obstacle)) = (s.video_background, self.video_obstacle) {
                        // Ticked, and nothing moves: why.
                        let why = match obstacle {
                            crate::video::Obstacle::NoDecoder => self.t(
                                "这台电脑的显卡不支持硬件解码这种视频（VP9），因此只显示静态背景图：改用处理器解码会一直占用半个核心。",
                                "This PC's graphics card cannot decode these videos (VP9), so the still wallpaper is shown: decoding them on the processor would keep half a core busy.",
                            ),
                            crate::video::Obstacle::NoMediaFoundation => self.t(
                                "动态背景视频需要“媒体功能包”，而这个版本的 Windows（N 或 KN 版）没有自带它，因此只显示静态背景图。可以在 Windows 设置的“可选功能”里添加。",
                                "Video wallpapers need the Media Feature Pack, which this edition of Windows (N or KN) comes without, so the still wallpaper is shown. It can be added under Optional features in the settings of Windows.",
                            ),
                            crate::video::Obstacle::FramesLeaveCard => self.t(
                                "这台电脑的显卡虽然列出了这种视频（VP9）的解码能力，解码出的画面却没有留在显卡上，因此只显示静态背景图：把每一帧读回再传上去，对背景来说开销太大。",
                                "This PC's graphics card lists a decoder for these videos (VP9), but the frames it decodes do not stay on the card, so the still wallpaper is shown: reading every frame back and sending it up again would cost too much for a background.",
                            ),
                        };
                        ui.label(RichText::new(why).small().color(MUTED));
                    }
                    {
                        changed |= ui
                            .checkbox(
                                &mut s.close_to_tray,
                                self.t(
                                    "关闭窗口时隐藏到托盘，下载在后台继续",
                                    "Closing the window hides it to the tray; downloads keep running",
                                ),
                            )
                            .on_hover_cursor(HAND)
                            .changed();
                    }
                    changed |= ui
                        .checkbox(
                            &mut s.notify_updates,
                            self.t(
                                "在托盘或最小化时，游戏有新版本或开放预下载时通知我",
                                "While in the tray or minimized, notify me of new game versions and pre-downloads",
                            ),
                        )
                        .on_hover_cursor(HAND)
                        .on_hover_text(self.t(
                            "启动器每半小时询问一次已安装游戏的版本，有新版本、预下载开放或启动器自身有更新时，在托盘弹出一次通知。关闭后，隐藏期间不再询问。",
                            "Every half hour the launcher asks for the versions of the installed games, and says once, in a tray notification, when one has a new version, a pre-download has opened or the launcher itself has an update. Off: nothing is asked while the window is away.",
                        ))
                        .changed();
                });
                section(ui, self.t("安装", "Installation"), |ui| {
                    path_label(
                        ui,
                        self.t("默认安装目录", "Default install folder"),
                        &s.install_root(),
                    );
                    ui.horizontal(|ui| {
                        if ui.button(self.t("更改…", "Change…")).clicked() {
                            if let Some(dir) = shell::pick_folder(self.hwnd) {
                                s.install_root = Some(dir);
                                changed = true;
                            }
                        }
                        if s.install_root.is_some()
                            && ui.button(self.t("恢复默认", "Reset to default")).clicked()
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
                                "每个游戏按“游戏\\区服”装在此目录下，例如",
                                "Each game goes in <game>\\<server> below it, for example",
                            ),
                            s.install_root().join(example).display()
                        ))
                        .small()
                        .color(MUTED),
                    );
                    let note = self.t(
                        "Program Files 这类目录首次安装时会请求一次管理员权限；已安装的游戏不会移动。",
                        "Installing to Program Files may ask for administrator permission once. Installed games stay in place.",
                    );
                    ui.label(RichText::new(note).small().color(MUTED));
                });
                section(ui, self.t("缓存", "Cache"), |ui| {
                    if ui.button(self.t("清除图片和视频缓存", "Clear image and video cache")).clicked() {
                        // A video that is playing is in use and stays.
                        for folder in ["img", "video"] {
                            for file in std::fs::read_dir(util::cache_dir().join(folder)).into_iter().flatten().flatten() {
                                let _ = std::fs::remove_file(file.path());
                            }
                        }
                        self.tex.clear();
                        shared.toast(self.t("已清除", "Cleared"));
                    }
                });
                // Come here by the top bar's update button: the update is
                // in the last of the sections, below what the window shows.
                if std::mem::take(&mut self.to_update) {
                    ui.scroll_to_cursor(Some(Align::TOP));
                }
                section(ui, self.t("关于", "About"), |ui| {
                    ui.horizontal(|ui| {
                        ui.label(format!("hoyoMI Launcher {}", version::CURRENT));
                        // Where the source, the releases and the issues are.
                        let page = format!("https://github.com/{}", update::REPO);
                        if ui
                            .button(self.t("GitHub 仓库", "GitHub repository"))
                            .on_hover_cursor(HAND)
                            .on_hover_text(&page)
                            .clicked()
                        {
                            launch::open_path(&page);
                        }
                        // What the launcher did of late: asked for with a bug report.
                        if ui.button(self.t("打开日志文件夹", "Open the log folder")).on_hover_cursor(HAND).clicked() {
                            open_log_folder();
                        }
                    });
                    let state = shared.update.lock().clone();
                    ui.horizontal_wrapped(|ui| match &state {
                        update::State::Checking => {
                            ui.spinner();
                            ui.label(self.t("正在检查更新…", "Checking for updates…"));
                        }
                        update::State::Downloading(release, fraction) => {
                            ui.add(egui::ProgressBar::new(*fraction).desired_width(240.0).show_percentage());
                            ui.label(format!("{} {}", self.t("正在下载", "Downloading"), release.version));
                        }
                        _ => {
                            if ui.button(self.t("检查更新", "Check for updates")).clicked() {
                                shared.check_update();
                            }
                            match &state {
                                // Also one that could not be put in place:
                                // it is there to be tried again as it is.
                                update::State::Available(release) | update::State::Failed(update::Failure { retry: Some(release), .. }) => {
                                    self.update_offer(ui, release);
                                }
                                update::State::UpToDate => {
                                    ui.label(RichText::new(self.t("已是最新版本", "Up to date")).color(MUTED));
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
                        .checkbox(&mut s.check_updates, self.t("自动检查启动器更新", "Check for launcher updates automatically"))
                        .on_hover_cursor(HAND)
                        .changed();
                    // Its folder was asked of the disk when the window was made, not
                    // at every layout.
                    if let Some(dir) = self.own_dir.clone() {
                        path_label(ui, self.t("启动器安装位置", "Launcher location"), &dir);
                        ui.horizontal(|ui| {
                            if ui.button(self.t("打开安装目录", "Open folder")).clicked() {
                                launch::open_path(&dir.to_string_lossy());
                            }
                            if ui
                                .button(RichText::new(self.t("卸载启动器", "Uninstall launcher")).color(DANGER))
                                .clicked()
                            {
                                self.confirm_self_uninstall = true;
                            }
                        });
                        if setup::unprotected() {
                            ui.label(
                                RichText::new(self.t(
                                    "启动器所在的文件夹目前不需要管理员权限就能修改。设为仅管理员可改之后，每次更新启动器会请求一次管理员权限。",
                                    "The launcher's folder can be changed without administrator rights at present. Once it is protected, each launcher update asks for administrator permission.",
                                ))
                                .small()
                                .color(MUTED),
                            );
                            if ui.button(self.t("设为仅管理员可改", "Protect the folder")).on_hover_cursor(HAND).clicked() {
                                self.shared.protect_launcher();
                            }
                        }
                    }
                    ui.label(
                        RichText::new(self.t(
                            "非官方的第三方启动器，与米哈游 / HoYoverse 无关联。",
                            "Unofficial third-party launcher, not affiliated with miHoYo / HoYoverse.",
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
        let text = i18n::tr1(self.lang, "更新到 {} 并重启", "Update to {} and restart", &release.version);
        let go = egui::Button::new(RichText::new(text).strong().color(Color32::BLACK)).fill(ACCENT);
        // What the restart does to the tasks at work is said before it is
        // asked for.
        let (moving, working) = self.shared.across_restart();
        let note = match (moving, working) {
            (true, _) => Some(self.t(
                "有游戏正在移动，移动完成后才能更新启动器。",
                "A game is being moved: the launcher can be updated once that has finished.",
            )),
            (false, true) => Some(self.t(
                "正在进行的下载或校验会暂停片刻，重启后自动继续。",
                "Downloads and repairs under way pause for a moment and go on by themselves after the restart.",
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
        if is_web_link(&release.page) && ui.link(self.t("更新内容", "What's new")).clicked() {
            launch::open_path(&release.page);
        }
        if let Some(note) = note {
            ui.label(RichText::new(note).small().color(MUTED));
        }
    }
}
