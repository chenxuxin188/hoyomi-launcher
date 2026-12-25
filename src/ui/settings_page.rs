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
                    ui.horizontal(|ui| {
                        // Each language under its own name, whatever the current one.
                        for lang in Lang::ALL {
                            changed |= ui
                                .radio_value(&mut s.language, lang, lang.name())
                                .on_hover_cursor(HAND)
                                .changed();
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
                            if let Some(dir) = rfd::FileDialog::new().pick_folder() {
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
                                update::State::Available(release) => {
                                    let text = i18n::tr1(
                                        self.lang,
                                        "更新到 {} 并重启",
                                        "Update to {} and restart",
                                        &release.version,
                                    );
                                    let go = egui::Button::new(RichText::new(text).strong().color(Color32::BLACK))
                                        .fill(ACCENT);
                                    // What the restart does to the tasks at
                                    // work is said before it is asked for.
                                    let (moving, working) = shared.across_restart();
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
                                        shared.install_update();
                                    }
                                    if is_web_link(&release.page)
                                        && ui.link(self.t("更新内容", "What's new")).clicked()
                                    {
                                        launch::open_path(&release.page);
                                    }
                                    if let Some(note) = note {
                                        ui.label(RichText::new(note).small().color(MUTED));
                                    }
                                }
                                update::State::UpToDate => {
                                    ui.label(RichText::new(self.t("已是最新版本", "Up to date")).color(MUTED));
                                }
                                update::State::Failed(e) => {
                                    ui.add(egui::Label::new(RichText::new(e).color(DANGER)).wrap());
                                }
                                _ => {}
                            }
                        }
                    });
                    changed |= ui
                        .checkbox(&mut s.check_updates, self.t("启动时检查更新", "Check for updates at startup"))
                        .on_hover_cursor(HAND)
                        .changed();
                    if setup::is_installed_copy() {
                        if let Some(dir) = std::env::current_exe().ok().and_then(|e| e.parent().map(PathBuf::from)) {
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
                    {
                        let mut live = shared.settings.lock();
                        // Keep fields other threads may have updated meanwhile.
                        let games = std::mem::take(&mut live.games);
                        let servers = std::mem::take(&mut live.servers);
                        let shown = live.selected_game.take();
                        let region = live.region;
                        *live = s;
                        live.games = games;
                        live.servers = servers;
                        live.selected_game = shown;
                        live.region = region;
                    }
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
}
