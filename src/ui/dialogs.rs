//! Installing a game: where it goes, the install dialog, and the other
//! dialogs that open over a page.

use super::*;

impl LauncherApp {
    /// `<install root>\<game>\<server>`.
    pub(super) fn default_install_path(&self, entry: &GameEntry) -> PathBuf {
        let root = self.shared.settings.lock().install_root();
        root.join(entry.folder())
    }

    pub(super) fn open_install_dialog(&mut self, entry: &Arc<GameEntry>) {
        let recorded = self.shared.installs.lock().get(&entry.game.id).cloned();
        // Never over a game on record in a folder that cannot be reached:
        // to confirm would put another folder on record in its place.
        if recorded.as_ref().is_some_and(|i| !i.reachable()) {
            return;
        }
        // A folder chosen before, in which nothing has been put yet, is
        // proposed again.
        let chosen = recorded.filter(|i| i.holds_nothing()).map(|i| i.path.clone());
        // The voice pack ticked to begin with: the launcher's language.
        let default_lang = self.lang.api_code(entry.region());
        let mut langs: Vec<(String, bool)> = entry
            .branch
            .as_ref()
            .and_then(|b| b.main.as_ref())
            .map(task::audio_languages)
            .unwrap_or_default()
            .into_iter()
            .map(|l| {
                let on = l == default_lang;
                (l, on)
            })
            .collect();
        // Game language: what the game is set to already, else the
        // launcher's language for text and the default voice pack for voice.
        let (text_choices, mut voice_choices) = gamecfg::languages(&entry.game.biz);
        if !langs.is_empty() {
            // Only voice languages this game has a pack for.
            voice_choices.retain(|c| langs.iter().any(|(l, _)| l == c));
        }
        let (now_text, now_voice) = gamecfg::current_language(&entry.settings());
        let ui_lang = self.lang.code();
        let text_lang = now_text.or_else(|| text_choices.iter().copied().find(|c| *c == ui_lang));
        let voice_lang = now_voice
            .filter(|c| voice_choices.contains(c))
            .or_else(|| voice_choices.iter().copied().find(|c| *c == default_lang));
        if let Some(voice) = voice_lang {
            for (code, on) in &mut langs {
                *on |= code == voice;
            }
        }
        let sizes = Arc::new(Mutex::new(None));
        self.shared.fetch_sizes(entry, sizes.clone());
        self.install_dialog = Some(InstallDialog {
            entry: entry.clone(),
            path: chosen.unwrap_or_else(|| self.default_install_path(entry)).to_string_lossy().to_string(),
            langs,
            sizes,
            reuse_from: self.shared.installed_elsewhere(entry).first().map(|(other, _)| other.server_name(self.lang)),
            text_choices,
            voice_choices,
            text_lang,
            voice_lang,
        });
    }

    pub(super) fn locate_existing(&mut self, entry: &Arc<GameEntry>) {
        let Some(dir) = rfd::FileDialog::new().pick_folder() else {
            return;
        };
        let exe = entry
            .config
            .as_ref()
            .map(|c| c.exe_file_name.clone())
            .unwrap_or_default();
        if exe.is_empty() || !dir.join(&exe).is_file() {
            self.shared.toast(i18n::tr1(
                self.lang,
                "该目录下没有找到 {}",
                "This folder does not contain {}",
                &exe,
            ));
            return;
        }
        {
            let mut s = self.shared.settings.lock();
            let default_lang = self.lang.api_code(entry.region());
            let gs = s.game(&entry.game.id);
            gs.install_path = Some(dir);
            if gs.audio_langs.is_empty() {
                gs.audio_langs = vec![default_lang.to_string()];
            }
            s.save();
        }
        self.shared.refresh_install_at_once(&entry.game.id, entry.config.as_ref());
        // A folder this launcher installed into (one that was moved, or
        // is found again) needs no taking over.
        let known = self.shared.installs.lock().get(&entry.game.id).is_some_and(|i| i.state.is_some());
        self.shared.toast(if known {
            self.t("已定位游戏文件夹。", "The game folder is located.")
        } else {
            self.t(
                "已定位。点击“校验并导入”完成接管",
                "Located. Click \"Verify & import\" to finish",
            )
        });
    }

    /// Begin the install the dialog `d` was confirmed for.
    pub(super) fn confirm_install(&mut self, d: InstallDialog) {
        let path = PathBuf::from(d.path.trim());
        // The folder goes on record as the install begins in it, in one
        // step: see `Shared::start_install`.
        self.shared.start_install(&d.entry, |gs| {
            gs.install_path = Some(path);
            gs.audio_langs = d.langs.iter().filter(|(_, on)| *on).map(|(c, _)| c.clone()).collect();
            gs.pending_text_lang = d.text_lang.map(String::from);
            gs.pending_voice_lang = d.voice_lang.map(String::from);
        });
        // Goes through at once if the game has run on this PC before.
        self.shared.apply_pending_language(&d.entry);
        // With the install on show: its folder, which is yet to be made,
        // is then not taken for one that has gone missing.
        self.shared.refresh_install_at_once(&d.entry.game.id, d.entry.config.as_ref());
    }

    pub(super) fn dialogs(&mut self, ctx: &egui::Context) {
        // ---- install
        // Whether a field is being typed in, as this frame begins: see `dialog_actions`.
        let typing = ctx.memory(|m| m.focused().is_some());
        ctx.data_mut(|d| d.insert_temp(egui::Id::new(TYPING), typing));
        let mut close = false;
        let mut start = false;
        let mut retry_sizes = false;
        if let Some(d) = &mut self.install_dialog {
            let lang = self.lang;
            let t = |zh: &'static str, en: &'static str| i18n::tr(lang, zh, en);
            let modal = dialog("install", ctx, 640.0, |ui| {
                ui.add(
                    egui::Label::new(
                        // Which of the game's servers, too: each is an install of its own.
                        RichText::new(i18n::tr1(
                            lang,
                            "安装 {}",
                            "Install {}",
                            &format!("{} · {}", d.entry.game.display.name, d.entry.server_name(lang)),
                        ))
                            .heading()
                            .strong(),
                    )
                    .truncate(),
                );
                ui.separator();
                dialog_body(ui, |ui| {
                    if let Some(other) = &d.reuse_from {
                        ui.label(
                            RichText::new(i18n::tr1(
                                lang,
                                "这个游戏已在「{}」安装：相同的文件会直接从那里复制，不用重新下载。",
                                "This game is installed on {}: the files both have are copied from there, not downloaded.",
                                other,
                            ))
                            .color(ACCENT),
                        );
                        ui.add_space(6.0);
                    }
                    ui.label(t("安装位置", "Install location"));
                    ui.horizontal(|ui| {
                        let field = ui.available_width() - ui.spacing().item_spacing.x - 112.0;
                        ui.add_sized(
                            [field, 36.0],
                            egui::TextEdit::singleline(&mut d.path).vertical_align(Align::Center),
                        )
                        .on_hover_cursor(HAND)
                        .on_hover_text(&d.path);
                        if ui
                            .add_sized([112.0, 36.0], egui::Button::new(t("浏览…", "Browse…")))
                            .clicked()
                        {
                            if let Some(dir) = rfd::FileDialog::new().pick_folder() {
                                let sub = d.entry.folder();
                                // Never install straight into a folder that already has other things in it.
                                let target = if dir.ends_with(&sub) { dir } else { dir.join(sub) };
                                d.path = target.to_string_lossy().to_string();
                            }
                        }
                    });

                    let asked = d.sizes.lock().clone();
                    let sizes = asked.as_ref().and_then(|a| a.as_ref().ok());
                    if !d.langs.is_empty() {
                        ui.add_space(4.0);
                        ui.label(t("语音包", "Voice-over packs"));
                        egui::Grid::new("voice_packs")
                            .num_columns(2)
                            .min_col_width(270.0)
                            .spacing([12.0, 4.0])
                            .show(ui, |ui| {
                                for (i, (code, on)) in d.langs.iter_mut().enumerate() {
                                    let size: u64 = sizes
                                        .map(|s| {
                                            s.iter()
                                                .filter(|p| {
                                                    p.field == *code
                                                        || p.field.starts_with(&format!("{}-", code))
                                                })
                                                .map(|p| p.installed)
                                                .sum()
                                        })
                                        .unwrap_or(0);
                                    let label = if size > 0 {
                                        format!("{} ({})", lang_name(code, lang), fmt_bytes(size))
                                    } else {
                                        lang_name(code, lang).to_string()
                                    };
                                    ui.checkbox(on, label).on_hover_cursor(HAND);
                                    if i % 2 == 1 {
                                        ui.end_row();
                                    }
                                }
                            });
                    }

                    if !d.text_choices.is_empty() || !d.voice_choices.is_empty() {
                        // The voice language follows the packs: it cannot be
                        // one whose pack is not being installed.
                        if let Some(voice) = d.voice_lang {
                            if d.langs.iter().any(|(code, on)| code == voice && !*on) {
                                d.voice_lang = d
                                    .voice_choices
                                    .iter()
                                    .copied()
                                    .find(|v| d.langs.iter().any(|(code, on)| *on && code == v));
                            }
                        }
                        ui.add_space(4.0);
                        ui.label(t("游戏语言", "Game language"));
                        let keep = t("游戏默认", "Game default");
                        let mut voice_picked = None;
                        ui.horizontal(|ui| {
                            let rows = [
                                (t("文本", "Text"), &d.text_choices, &mut d.text_lang, false),
                                (t("语音", "Voice"), &d.voice_choices, &mut d.voice_lang, true),
                            ];
                            for (label, choices, value, is_voice) in rows {
                                if choices.is_empty() {
                                    continue;
                                }
                                ui.label(label);
                                let before = *value;
                                egui::ComboBox::from_id_salt(("install_lang", is_voice))
                                    .width(170.0)
                                    .selected_text(value.map_or(keep, |c| gamecfg::language_name(c, lang)))
                                    .show_ui(ui, |ui| {
                                        ui.selectable_value(value, None, keep).on_hover_cursor(HAND);
                                        for code in choices {
                                            ui.selectable_value(value, Some(*code), gamecfg::language_name(code, lang))
                                                .on_hover_cursor(HAND);
                                        }
                                    })
                                    .response
                                    .on_hover_cursor(HAND);
                                if is_voice && *value != before {
                                    voice_picked = *value;
                                }
                                ui.add_space(12.0);
                            }
                        });
                        if let Some(voice) = voice_picked {
                            // Its pack has to be installed too.
                            for (code, on) in &mut d.langs {
                                *on |= code == voice;
                            }
                        }
                        ui.label(
                            RichText::new(t(
                                "写入游戏自己的设置。从未运行过的游戏要在首次启动之后才会切换。",
                                "Written to the game's own settings. A game that has never run switches after its first start.",
                            ))
                            .small()
                            .color(MUTED),
                        );
                    }

                    ui.add_space(4.0);
                    let is_lang = |f: &str| {
                        ["zh-cn", "en-us", "ja-jp", "ko-kr"]
                            .iter()
                            .any(|l| f == *l || f.starts_with(&format!("{}-", l)))
                    };
                    match &asked {
                        Some(Err(why)) => {
                            // Installing does not need the sizes; knowing
                            // whether the disk has room for it does.
                            ui.add(
                                egui::Label::new(
                                    RichText::new(format!("{} {}", t("无法查询大小：", "Could not query the size:"), why))
                                        .small()
                                        .color(DANGER),
                                )
                                .wrap(),
                            );
                            if ui.button(t("重试", "Retry")).clicked() {
                                retry_sizes = true;
                            }
                        }
                        Some(Ok(s)) => {
                            let picked = |p: &&PackageSize| {
                                !is_lang(&p.field)
                                    || d.langs.iter().any(|(c, on)| {
                                        *on && (p.field == *c || p.field.starts_with(&format!("{}-", c)))
                                    })
                            };
                            let dl: u64 = s.iter().filter(picked).map(|p| p.download).sum();
                            let inst: u64 = s.iter().filter(picked).map(|p| p.installed).sum();
                            let free = util::disk_free(std::path::Path::new(&d.path));
                            egui::Frame::new()
                                .fill(Color32::from_black_alpha(60))
                                .corner_radius(10)
                                .inner_margin(14)
                                .show(ui, |ui| {
                                    ui.columns(3, |cols| {
                                        let stats = [
                                            // Less than that where files are copied
                                            // from another server: how much less is
                                            // known only once they are compared.
                                            (
                                                if d.reuse_from.is_some() { t("下载大小（最多）", "Download (at most)") } else { t("下载大小", "Download") },
                                                Some(dl),
                                                ACCENT_DIM,
                                            ),
                                            (t("安装后占用", "Installed size"), Some(inst), Color32::WHITE),
                                            (
                                                t("磁盘可用空间", "Free space"),
                                                free,
                                                if free.is_some_and(|f| f <= inst) {
                                                    DANGER
                                                } else {
                                                    Color32::WHITE
                                                },
                                            ),
                                        ];
                                        for (col, (name, bytes, color)) in cols.iter_mut().zip(stats) {
                                            col.label(RichText::new(name).small().color(MUTED));
                                            col.label(
                                                RichText::new(
                                                    bytes.map(fmt_bytes).unwrap_or_else(|| "—".into()),
                                                )
                                                .size(17.0)
                                                .color(color),
                                            );
                                        }
                                    });
                                });
                        }
                        None => {
                            ui.horizontal(|ui| {
                                ui.spinner();
                                ui.label(t("正在查询大小…", "Querying size…"));
                            });
                        }
                    }
                });
                (start, close) = dialog_actions(
                    ui,
                    t("开始安装", "Install"),
                    t("取消", "Cancel"),
                    ACCENT,
                    // A whole path: one that starts nowhere would be taken
                    // from wherever the launcher happens to have been started.
                    std::path::Path::new(d.path.trim()).is_absolute(),
                );
            });
            close |= modal.should_close();
        }
        if retry_sizes {
            if let Some(d) = &self.install_dialog {
                self.shared.fetch_sizes(&d.entry, d.sizes.clone());
            }
        }
        if start {
            if let Some(d) = self.install_dialog.take() {
                self.confirm_install(d);
            }
        } else if close {
            self.install_dialog = None;
        }

        // ---- move an installed game
        let mut close = false;
        let mut go: Option<(Arc<GameEntry>, PathBuf)> = None;
        if let Some((entry, path)) = &mut self.move_dialog {
            let lang = self.lang;
            let t = |zh: &'static str, en: &'static str| i18n::tr(lang, zh, en);
            let info = self.shared.installs.lock().get(&entry.game.id).cloned();
            let from = info.map(|i| i.path.clone()).unwrap_or_default();
            let modal = dialog("move_game", ctx, 640.0, |ui| {
                ui.add(
                    egui::Label::new(
                        RichText::new(i18n::tr1(lang, "移动 {}", "Move {}", &entry.game.display.name))
                            .heading()
                            .strong(),
                    )
                    .truncate(),
                );
                ui.separator();
                let mut problem = None;
                dialog_body(ui, |ui| {
                    path_label(ui, t("当前位置", "Current location"), &from);
                    ui.add_space(4.0);
                    ui.label(t("新位置", "New location"));
                    ui.horizontal(|ui| {
                        let field = ui.available_width() - ui.spacing().item_spacing.x - 112.0;
                        ui.add_sized(
                            [field, 36.0],
                            egui::TextEdit::singleline(path).vertical_align(Align::Center),
                        )
                        .on_hover_text(path.as_str());
                        if ui
                            .add_sized([112.0, 36.0], egui::Button::new(t("浏览…", "Browse…")))
                            .clicked()
                        {
                            if let Some(dir) = rfd::FileDialog::new().pick_folder() {
                                let sub = entry.folder();
                                // Never move straight into a folder that already has other things in it.
                                let target = if dir.ends_with(&sub) { dir } else { dir.join(sub) };
                                *path = target.to_string_lossy().to_string();
                            }
                        }
                    });
                    let to = PathBuf::from(path.trim());
                    problem = if path.trim().is_empty() || to == from {
                        Some("")
                    } else if !to.is_absolute() {
                        Some(t("请填写完整路径", "Enter a full path"))
                    } else if crate::task::overlapping(&from, &to) {
                        Some(t("新位置不能在当前位置里面，也不能包含它", "The new folder cannot be inside the current one, or contain it"))
                    } else if to.is_file() || std::fs::read_dir(&to).is_ok_and(|mut d| d.next().is_some()) {
                        Some(t("该文件夹已存在并且不是空的", "That folder already exists and is not empty"))
                    } else {
                        None
                    };
                    match problem {
                        Some("") | None => {}
                        Some(p) => {
                            ui.label(RichText::new(p).small().color(DANGER));
                        }
                    }
                    let same_drive = to.components().next() == from.components().next();
                    ui.label(
                        RichText::new(if same_drive {
                            t(
                                "同一个磁盘内移动，几乎立刻完成。",
                                "Same drive: the move is almost instant.",
                            )
                        } else {
                            t(
                                "移到另一个磁盘需要复制全部文件，复制完成并核对后才会删除原来的文件；中途取消不会影响现有安装。",
                                "Another drive: every file is copied and checked before the original is deleted. Cancelling leaves the current installation as it is.",
                            )
                        })
                        .small()
                        .color(MUTED),
                    );
                });
                dialog_actions(ui, t("移动", "Move"), t("取消", "Cancel"), ACCENT, problem.is_none())
            });
            let (yes, cancel) = modal.inner;
            if yes {
                go = Some((entry.clone(), PathBuf::from(path.trim())));
            }
            close = yes || cancel || modal.should_close();
        }
        if close {
            self.move_dialog = None;
        }
        if let Some((entry, to)) = go {
            self.shared.move_game(&entry, to);
            self.page = Page::Home;
        }

        // ---- uninstall confirmation
        if let Some(entry) = self.confirm_uninstall.clone() {
            let path = self
                .shared
                .installs
                .lock()
                .get(&entry.game.id)
                .map(|i| i.path.to_string_lossy().to_string())
                .unwrap_or_default();
            // An install that never finished is given up, not uninstalled.
            let unfinished = self.shared.installs.lock().get(&entry.game.id).is_some_and(|i| i.never_finished());
            let (heading, question) = if unfinished {
                (self.t("放弃安装", "Discard the install"), ("确定要放弃安装 {}？", "Discard the unfinished install of {}?"))
            } else {
                (self.t("确认卸载", "Confirm uninstall"), ("确定要卸载 {}？", "Uninstall {}?"))
            };
            let modal = dialog("uninstall", ctx, 480.0, |ui| {
                ui.heading(heading);
                ui.separator();
                dialog_body(ui, |ui| {
                    ui.label(
                        RichText::new(i18n::tr1(
                            self.lang,
                            question.0,
                            question.1,
                            &format!("{} · {}", entry.game.display.name, entry.server_name(self.lang)),
                        ))
                        .size(17.0)
                        .strong(),
                    );
                    ui.add(egui::Label::new(RichText::new(&path).monospace().color(MUTED)).wrap());
                    ui.add_space(6.0);
                    ui.label(RichText::new(self.t(
                        "将删除本启动器安装的全部游戏文件，此操作无法撤销。",
                        "All game files installed by this launcher will be deleted. This cannot be undone.",
                    )).color(DANGER));
                });
                dialog_actions(
                    ui,
                    if unfinished { self.t("放弃并删除", "Discard it") } else { self.t("卸载", "Uninstall") },
                    self.t("取消", "Cancel"),
                    DANGER,
                    true,
                )
            });
            let (yes, cancel) = modal.inner;
            if yes {
                self.shared.uninstall(&entry);
            }
            if yes || cancel || modal.should_close() {
                self.confirm_uninstall = None;
            }
        }
        if let Some((entry, kind, other)) = self.confirm_resume.clone() {
            let modal = dialog("resume", ctx, 480.0, |ui| {
                ui.heading(self.t("继续下载", "Resume"));
                ui.separator();
                dialog_body(ui, |ui| {
                    ui.label(
                        RichText::new(format!("{} · {}", entry.game.display.name, entry.server_name(self.lang)))
                            .size(17.0)
                            .strong(),
                    );
                    ui.add_space(6.0);
                    ui.label(i18n::tr1(
                        self.lang,
                        "这个游戏已经在「{}」装好了，在那里可以直接游玩。这里没装完的是另一个区服。",
                        "This game is installed on {} and can be played there. What is unfinished here is another server of it.",
                        &other,
                    ));
                    ui.add_space(6.0);
                    ui.label(
                        RichText::new(self.t(
                            "继续的话，两边相同的文件会从已装好的区服复制，其余的下载。",
                            "Going on copies the files both have from the installed server and downloads the rest.",
                        ))
                        .color(MUTED),
                    );
                });
                dialog_actions(ui, self.t("继续下载", "Resume"), self.t("取消", "Cancel"), ACCENT, true)
            });
            let (yes, cancel) = modal.inner;
            if yes {
                self.shared.start_task(&entry, kind);
            }
            if yes || cancel || modal.should_close() {
                self.confirm_resume = None;
            }
        }
        if self.confirm_self_uninstall {
            let modal = dialog("self_uninstall", ctx, 480.0, |ui| {
                ui.heading(self.t("卸载启动器", "Uninstall the launcher"));
                ui.separator();
                dialog_body(ui, |ui| {
                    ui.label(self.t(
                        "将删除启动器程序和它的快捷方式，然后退出。",
                        "The launcher and its shortcuts are removed, then it exits.",
                    ));
                    ui.label(
                        RichText::new(self.t(
                            "已安装的游戏和启动器的设置会保留。",
                            "Installed games and the launcher's settings are kept.",
                        ))
                        .color(MUTED),
                    );
                });
                dialog_actions(ui, self.t("卸载", "Uninstall"), self.t("取消", "Cancel"), DANGER, true)
            });
            let (yes, cancel) = modal.inner;
            if yes {
                match setup::uninstall() {
                    Ok(()) => {
                        tray::remove();
                        self.shared.shutdown(Duration::from_secs(3));
                        std::process::exit(0);
                    }
                    Err(e) => self.shared.toast(setup::why_not_removed(self.lang, &e)),
                }
            }
            if yes || cancel || modal.should_close() {
                self.confirm_self_uninstall = false;
            }
        }
    }
}
