//! The dialog that installs a game, and what confirming it begins.

use super::*;

/// Why no install can be begun in the folder typed in.
#[derive(Clone, Copy, PartialEq, Debug)]
pub(super) enum Unfit {
    /// Not a whole path.
    NotWhole,
    /// A whole path on a drive, or in a place, that is not there.
    NotFound,
    /// A move is copying a game into the folder, or into one it lies in.
    Busy,
}

/// What the install dialog makes of the folder typed in: why no install
/// can be begun there, if none can, and by how many bytes its disk may
/// fall short. `busy`: a move is at work there (see `Place::busy`).
/// `installed`: the size of what is to be installed, once
/// known. Short is said, and no more than said: the size is that of the
/// whole game, of which a folder may hold a part already, and a task finds
/// out for itself what it needs (`failure::no_space`). A disk that does
/// not say how much room it has is no reason to refuse either.
pub(super) fn install_check(absolute: bool, found: bool, busy: bool, free: Option<u64>, installed: Option<u64>) -> (Option<Unfit>, Option<u64>) {
    let unfit = match (absolute, found, busy) {
        (false, ..) => Some(Unfit::NotWhole),
        (true, false, _) => Some(Unfit::NotFound),
        (true, true, true) => Some(Unfit::Busy),
        (true, true, false) => None,
    };
    let short = match (unfit, free, installed) {
        (None, Some(free), Some(installed)) => (installed + crate::failure::SPARE_BYTES).checked_sub(free).filter(|short| *short > 0),
        _ => None,
    };
    (unfit, short)
}

impl LauncherApp {
    /// `<install root>\<game>\<server>`.
    fn default_install_path(&self, entry: &GameEntry) -> PathBuf {
        let root = self.shared.settings.lock().install_root();
        root.join(entry.folder())
    }

    pub(in crate::ui) fn open_install_dialog(&mut self, entry: &Arc<GameEntry>) {
        let recorded = self.shared.installs.lock().get(&entry.game.id).cloned();
        // Never over a game on record in a folder that cannot be reached:
        // to confirm would put another folder on record in its place.
        if recorded.as_ref().is_some_and(|i| !i.reachable()) {
            return;
        }
        // A folder chosen before, in which nothing has been put yet, is
        // proposed again.
        let chosen = recorded.filter(|i| i.holds_nothing()).map(|i| i.path.clone());
        // The voice packs ticked to begin with: those ticked for this game
        // before (on its page, or for an install of it since removed), and
        // the voice-over of the launcher's language where there are none (see
        // `Lang::voice_code`). Looked up only:
        // opening the dialog puts nothing on record for the game.
        let default_lang = self.lang.voice_code(entry.region());
        let ticked = self.shared.settings.lock().games.get(&entry.game.id).map(|g| g.audio_langs.clone()).unwrap_or_default();
        let offered = entry.branch.as_ref().and_then(|b| b.main.as_ref()).map(task::audio_languages).unwrap_or_default();
        let mut langs = proposed_packs(offered, &ticked, default_lang);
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
        // Ticks made before stand as they were made: the voice language
        // follows the packs then, as it does when one is unticked here.
        let as_before = langs.iter().any(|(l, _)| ticked.contains(l));
        if let Some(voice) = voice_lang.filter(|_| !as_before) {
            for (code, on) in &mut langs {
                *on |= code == voice;
            }
        }
        let sizes = Arc::new(Mutex::new(None));
        self.shared.fetch_sizes(entry, sizes.clone());
        let elsewhere = self.shared.installed_elsewhere(entry).into_iter().next().map(|(other, _)| other);
        self.dialog = Some(Dialog::Install(InstallDialog {
            entry: entry.clone(),
            path: chosen.unwrap_or_else(|| self.default_install_path(entry)).to_string_lossy().to_string(),
            langs,
            sizes,
            reuse_from: elsewhere.as_ref().map(|other| other.server_name(self.lang)),
            convert_from: elsewhere.filter(|_| crate::convert::offered(entry.key())),
            convert: false,
            text_choices,
            voice_choices,
            text_lang,
            voice_lang,
        }));
    }

    /// Begin the install the dialog `d` was confirmed for.
    pub(in crate::ui) fn confirm_install(&mut self, d: InstallDialog) {
        // Not a second install: the one that is there is made into this.
        if let Some(other) = d.convert_from.as_ref().filter(|_| d.convert) {
            self.shared.convert_game(&d.entry, other);
            return;
        }
        let path = PathBuf::from(d.path.trim());
        // Not into a folder another game is on record in, nor into one
        // inside it: said, with the dialog back for another to be chosen.
        if let Some(why) = self.shared.folder_refused(&d.entry, &path) {
            self.shared.toast(why);
            self.dialog = Some(Dialog::Install(d));
            return;
        }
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

    /// Installing a game: where to, with which voice packs, in which language.
    pub(super) fn install_dialog(&mut self, ctx: &egui::Context, mut d: InstallDialog) -> Option<Dialog> {
        let mut start = false;
        let mut close = false;
        let mut retry_sizes = false;
        let hwnd = self.hwnd;
        let lang = self.lang;
        let t = |text: Text| i18n::tr(lang, text);
        let modal = dialog("install", ctx, 640.0, |ui| {
            ui.add(
                egui::Label::new(
                    // Which of the game's servers, too: each is an install of its own.
                    RichText::new(i18n::tr1(
                        lang,
                        Text::InstallNamed,
                        &format!("{} · {}", d.entry.game.display.name, d.entry.server_name(lang)),
                    ))
                        .heading()
                        .strong(),
                )
                .truncate(),
            );
            ui.separator();
            let mut unfit = None;
            // The disk has not said yet whether the folder leads
            // anywhere: nothing is begun before it has.
            let mut checking = false;
            dialog_body(ui, |ui| {
                if let Some(other) = &d.convert_from {
                    let ask = i18n::tr1(lang, Text::DoNotInstallAgainConvert, &other.server_name(lang));
                    // New, and tried on one of the three games only.
                    let beta = t(Text::Beta);
                    // A bracket of the Latin kind stands apart from the word before it.
                    let gap = if beta.starts_with('(') { " " } else { "" };
                    ui.checkbox(&mut d.convert, format!("{}{}{}", ask, gap, beta)).on_hover_cursor(HAND);
                    ui.add_space(6.0);
                }
                if d.convert {
                    // Nothing else to choose: the folder and the voice
                    // packs are those of the install that is there.
                    ui.label(
                        RichText::new(t(
                            Text::OnlyFilesDifferBetweenTwo,
                        ))
                        .color(MUTED),
                    );
                    return;
                }
                if let Some(other) = &d.reuse_from {
                    ui.label(
                        RichText::new(i18n::tr1(
                            lang,
                            Text::GameInstalledFilesBothCopied,
                            other,
                        ))
                        .color(ACCENT),
                    );
                    ui.add_space(6.0);
                }
                ui.label(t(Text::InstallLocation));
                ui.horizontal(|ui| {
                    let browse = t(Text::Browse);
                    let button = button_width(ui, browse, 112.0);
                    let field = ui.available_width() - ui.spacing().item_spacing.x - button;
                    ui.add_sized(
                        [field, 36.0],
                        egui::TextEdit::singleline(&mut d.path).vertical_align(Align::Center),
                    )
                    .on_hover_cursor(HAND)
                    .on_hover_text(&d.path);
                    if ui
                        .add_sized([button, 36.0], egui::Button::new(browse))
                        .clicked()
                    {
                        if let Some(dir) = shell::pick_folder(hwnd) {
                            let sub = d.entry.folder();
                            // Never install straight into a folder that already has other things in it.
                            let target = if dir.ends_with(&sub) { dir } else { dir.join(sub) };
                            d.path = target.to_string_lossy().to_string();
                        }
                    }
                });
                // What the disk says of the folder as it now reads. It
                // is asked behind the interface (see `Probe`): a drive
                // that has dropped off the network takes its time to
                // say that it is not there. And never for a path that
                // starts nowhere.
                let typed = d.path.trim();
                let absolute = std::path::Path::new(typed).is_absolute();
                let said = if absolute { self.probe.of_install(ui.ctx(), &self.shared.ctx, typed) } else { None };
                checking = absolute && said.is_none();
                // Until the disk has answered, nothing is said against
                // the folder, and the button waits.
                let Place { found, free, busy } = said.unwrap_or(Place { found: true, free: None, busy: false });
                // Said here rather than by a task that fails a moment
                // after it was started, in the words of Windows.
                unfit = install_check(absolute, found, busy, free, None).0;
                if let Some(why) = unfit {
                    let why = match why {
                        Unfit::NotWhole => t(Text::EnterFullPath),
                        Unfit::NotFound => t(Text::DriveLocationNotFound),
                        // The game being moved is not on record there
                        // yet: a task says no as well (`task::run_task`).
                        Unfit::Busy => t(Text::AnotherMoveCopyingFilesInto),
                    };
                    ui.label(RichText::new(why).small().color(DANGER));
                } else if checking && self.probe.kept_waiting() {
                    ui.label(RichText::new(t(Text::CheckingFolder)).small().color(MUTED));
                }

                let asked = d.sizes.lock().clone();
                let sizes = asked.as_ref().and_then(|a| a.as_ref().ok());
                if !d.langs.is_empty() {
                    ui.add_space(4.0);
                    ui.label(t(Text::VoiceOverPacks));
                    egui::Grid::new("voice_packs")
                        .num_columns(2)
                        .min_col_width(270.0)
                        .spacing([12.0, 4.0])
                        .show(ui, |ui| {
                            for (i, (code, on)) in d.langs.iter_mut().enumerate() {
                                let size = sizes.map_or(0, |s| pack_size(s, code));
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
                    ui.label(t(Text::GameLanguage));
                    let keep = t(Text::GameDefault);
                    let mut voice_picked = None;
                    ui.horizontal(|ui| {
                        let rows = [
                            (t(Text::WrittenLanguage), &d.text_choices, &mut d.text_lang, false),
                            (t(Text::SpokenLanguage), &d.voice_choices, &mut d.voice_lang, true),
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
                            Text::WrittenGameOwnSettingsGame,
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
                                RichText::new(format!("{} {}", t(Text::CouldNotQuerySize), why))
                                    .small()
                                    .color(DANGER),
                            )
                            .wrap(),
                        );
                        if ui.button(t(Text::Retry)).clicked() {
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
                        let short = install_check(absolute, found, busy, free, Some(inst)).1;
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
                                            if d.reuse_from.is_some() { t(Text::DownloadMost) } else { t(Text::Download) },
                                            Some(dl),
                                            ACCENT_DIM,
                                        ),
                                        (t(Text::InstalledSize), Some(inst), Color32::WHITE),
                                        (
                                            t(Text::FreeSpace),
                                            free,
                                            if short.is_some() { DANGER } else { Color32::WHITE },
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
                        // What the red figure means. The install can
                        // still be begun: see `install_check`.
                        if let Some(short) = short {
                            let text = i18n::tr1(lang, Text::DriveMayShortRoomNeeded, &fmt_bytes(short));
                            ui.label(RichText::new(text).small().color(DANGER));
                        }
                    }
                    None => {
                        ui.horizontal(|ui| {
                            ui.spinner();
                            ui.label(t(Text::QueryingSize));
                        });
                    }
                }
            });
            (start, close) = dialog_actions(
                ui,
                if d.convert { t(Text::Convert) } else { t(Text::StartInstall) },
                t(Text::Cancel),
                ACCENT,
                // A whole path: one that starts nowhere would be taken
                // from wherever the launcher happens to have been
                // started. And one that leads somewhere, as far as the
                // disk has said. A conversion goes nowhere new.
                d.convert || (unfit.is_none() && !checking),
            );
        });
        close |= modal.should_close();
        if retry_sizes {
            self.shared.fetch_sizes(&d.entry, d.sizes.clone());
        }
        if start {
            self.confirm_install(d);
            return None;
        }
        (!close).then_some(Dialog::Install(d))
    }
}
