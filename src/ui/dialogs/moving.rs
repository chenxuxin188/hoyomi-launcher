//! The dialog that moves an installed game to another folder.

use super::*;

impl LauncherApp {
    /// Moving an installed game to the folder `path`, as typed so far.
    pub(super) fn move_dialog(&mut self, ctx: &egui::Context, entry: Arc<GameEntry>, mut path: String) -> Option<Dialog> {
        let hwnd = self.hwnd;
        let lang = self.lang;
        let t = |text: Text| i18n::tr(lang, text);
        let info = self.shared.installs.lock().get(&entry.game.id).cloned();
        let from = info.map(|i| i.path.clone()).unwrap_or_default();
        let modal = dialog("move_game", ctx, 640.0, |ui| {
            ui.add(
                egui::Label::new(
                    RichText::new(i18n::tr1(lang, Text::MoveNamed, &entry.game.display.name))
                        .heading()
                        .strong(),
                )
                .truncate(),
            );
            ui.separator();
            let mut problem = None;
            dialog_body(ui, |ui| {
                path_label(ui, t(Text::CurrentLocation), &from);
                ui.add_space(4.0);
                ui.label(t(Text::NewLocation));
                ui.horizontal(|ui| {
                    let browse = t(Text::Browse);
                    let button = button_width(ui, browse, 112.0);
                    let field = ui.available_width() - ui.spacing().item_spacing.x - button;
                    ui.add_sized(
                        [field, 36.0],
                        egui::TextEdit::singleline(&mut path).vertical_align(Align::Center),
                    )
                    .on_hover_text(path.as_str());
                    if ui
                        .add_sized([button, 36.0], egui::Button::new(browse))
                        .clicked()
                    {
                        if let Some(dir) = shell::pick_folder(hwnd) {
                            let sub = entry.folder();
                            // Never move straight into a folder that already has other things in it.
                            let target = if dir.ends_with(&sub) { dir } else { dir.join(sub) };
                            path = target.to_string_lossy().to_string();
                        }
                    }
                });
                let to = PathBuf::from(path.trim());
                // Whether a move to this folder was cut short: what it
                // left there makes way for this one.
                let mut left = false;
                let mut checking = false;
                problem = if path.trim().is_empty() || to == from {
                    Some("")
                } else if !to.is_absolute() {
                    Some(t(Text::EnterFullPath))
                } else {
                    // The disk is asked behind the interface, and the
                    // button waits for its word on this folder.
                    // (`task::run_move` looks again as it begins.)
                    match self.probe.of_move(ui.ctx(), &self.shared.ctx, &path, &from) {
                        Some((found, _)) if found.overlapping => {
                            Some(t(Text::NewFolderCannotInsideCurrent))
                        }
                        Some((found, _)) if found.occupied => Some(t(Text::FolderAlreadyExistsNotEmpty)),
                        // Not left by anything: a move is at work in it now.
                        Some((found, _)) if found.busy => Some(t(Text::AnotherMoveCopyingFilesInto)),
                        Some((found, true)) => {
                            left = found.left;
                            None
                        }
                        _ => {
                            checking = self.probe.kept_waiting();
                            Some("")
                        }
                    }
                };
                match problem {
                    // Why the button is off, where the disk is long
                    // in answering: a place on the network that is
                    // not there keeps it so for half a minute.
                    Some("") if checking => {
                        ui.label(RichText::new(t(Text::CheckingFolder)).small().color(MUTED));
                    }
                    Some("") => {}
                    Some(p) => {
                        ui.label(RichText::new(p).small().color(DANGER));
                    }
                    None if left => {
                        ui.label(
                            RichText::new(t(
                                Text::FolderHoldsMoveNotFinished,
                            ))
                            .small()
                            .color(MUTED),
                        );
                    }
                    None => {}
                }
                let same_drive = to.components().next() == from.components().next();
                ui.label(
                    RichText::new(if same_drive {
                        t(
                            Text::SameDriveMoveAlmostInstant,
                        )
                    } else {
                        t(
                            Text::AnotherDriveEveryFileCopied,
                        )
                    })
                    .small()
                    .color(MUTED),
                );
            });
            dialog_actions(ui, t(Text::Move), t(Text::Cancel), ACCENT, problem.is_none())
        });
        let (yes, cancel) = modal.inner;
        if yes {
            let to = PathBuf::from(path.trim());
            // Not into the folder of another game, nor into one inside
            // it: said, with the dialog left open for another.
            match self.shared.folder_refused(&entry, &to) {
                Some(why) => self.shared.toast(why),
                None => {
                    self.shared.move_game(&entry, to);
                    self.page = Page::Home;
                    return None;
                }
            }
        }
        (!cancel && !modal.should_close()).then_some(Dialog::Move(entry, path))
    }
}
