//! The home page: news, the card with the main button, and the progress
//! of a task.

use super::*;

/// What the Cancel button of a task of `kind` says when the pointer rests
/// on it: what cancelling costs. A download is gone on with later; a move
/// is undone, and begins from nothing the next time.
fn cancel_hint(lang: Lang, kind: TaskKind) -> &'static str {
    match kind {
        TaskKind::Move => i18n::tr(lang, Text::CopiedRemovedGameStays),
        _ => i18n::tr(lang, Text::DownloadedDataKeptResumed),
    }
}

/// How long the banner whose turn has come is waited for past its time,
/// while its picture is still on its way.
const LATE: Duration = Duration::from_secs(2);
/// How long the games may be waited for before the spinner gets a word.
/// Every start passes through the wait for a moment; one that lasts (a
/// first start over a line that drops what is sent takes half a minute to
/// give up) is not to look as if nothing were happening.
const SLOW: Duration = Duration::from_secs(3);

impl LauncherApp {
    pub(super) fn home(&mut self, ctx: &egui::Context, state: Option<&CatalogState>, entry: Option<&Arc<GameEntry>>) {
        let bounds = ctx.available_rect().shrink(20.0);
        let slow = self.loading_since.is_some_and(|since| since.elapsed() >= SLOW);
        egui::CentralPanel::default()
            .frame(egui::Frame::NONE)
            .show(ctx, |ui| match state {
                None | Some(CatalogState::Loading) => {
                    // The spinner turns, so this is laid out again without asking.
                    let spinner = ui.centered_and_justified(|ui| ui.spinner()).inner;
                    if slow {
                        // Under the spinner, which is drawn in the middle
                        // of the room it was given.
                        let below = ui.spacing().interact_size.y * 0.5 + 14.0;
                        ui.painter().text(
                            spinner.rect.center() + egui::vec2(0.0, below),
                            Align2::CENTER_TOP,
                            self.t(Text::ConnectingServer),
                            FontId::proportional(14.0),
                            MUTED,
                        );
                    }
                }
                Some(CatalogState::Failed(err)) => {
                    ui.vertical_centered(|ui| {
                        ui.add_space(ui.available_height() * 0.35);
                        ui.label(
                            RichText::new(self.t(Text::CouldNotReachServer))
                                .size(20.0),
                        );
                        // What to do about it, in the reader's language,
                        // and under it the error as it reads.
                        ui.add(
                            egui::Label::new(
                                RichText::new(self.t(
                                    Text::CheckNetworkConnectionAnyProxy,
                                ))
                                .size(14.0),
                            )
                            .wrap(),
                        );
                        egui::ScrollArea::vertical().max_height(120.0).show(ui, |ui| {
                            ui.add(egui::Label::new(RichText::new(err).small().color(MUTED)).wrap());
                        });
                        if ui.button(self.t(Text::Retry)).clicked() {
                            self.shared.retry_catalogs();
                        }
                    });
                }
                Some(CatalogState::Ready(_)) => {}
            });
        let Some(entry) = entry else { return };
        self.shared.load_content(entry, self.lang);

        // Allocate both outer widths together, including the strokes and padding.
        let column = (bounds.width() - 20.0) * 0.5;
        let play_width = column.min(438.0);
        let news_width = (bounds.width() - play_width - 20.0).min(520.0);
        let news = egui::Area::new(egui::Id::new("news_card"))
            .constrain_to(bounds)
            .anchor(Align2::LEFT_BOTTOM, Vec2::ZERO)
            .show(ctx, |ui| self.news_card(ui, entry, news_width, bounds.height()));
        let play = egui::Area::new(egui::Id::new("play_card"))
            .constrain_to(bounds)
            .anchor(Align2::RIGHT_BOTTOM, Vec2::ZERO)
            .show(ctx, |ui| {
                ui.set_max_height(bounds.height());
                let frame = card();
                frame.show(ui, |ui| {
                    ui.set_width(play_width - frame.total_margin().sum().x);
                    self.play_card(ui, entry);
                });
            });

        // Areas anchor using last frame's size. Re-anchor immediately after
        // asynchronous news arrives or a task changes the action card height.
        if [news.response, play.response]
            .iter()
            .any(|r| (r.rect.bottom() - bounds.bottom()).abs() > 1.0)
        {
            ctx.request_discard("Home card height changed");
        }
    }

    pub(super) fn news_card(&mut self, ui: &mut egui::Ui, entry: &Arc<GameEntry>, outer_width: f32, height: f32) {
        let content = self.shared.contents.lock().get(&entry.news.1).cloned().flatten();
        let Some(content) = content else { return };
        if content.banners.is_empty() && content.posts.is_empty() {
            return;
        }
        let frame = card().inner_margin(Margin::same(12));
        let width = outer_width - frame.total_margin().sum().x;
        frame.show(ui, |ui| {
            ui.set_width(width);
            ui.spacing_mut().item_spacing.y = 4.0;
            if !content.banners.is_empty() {
                let n = content.banners.len();
                let elapsed = self.banner_at.elapsed();
                let interval = Duration::from_secs(6);
                if elapsed >= interval && n > 1 {
                    // The next one's picture was asked for when this one
                    // came on show (below). Should it not be there yet, this
                    // one stays a little longer; not for ever, as a picture
                    // that cannot be loaded would stop the round.
                    let next = &content.banners[(self.banner_idx + 1) % n].image.url;
                    if elapsed >= interval + LATE || self.tex.get(&self.shared, next, 1024).is_some() {
                        self.banner_idx = (self.banner_idx + 1) % n;
                        self.banner_at = Instant::now();
                    }
                }
                if n > 1 {
                    // Again when its time is up; a picture that arrives
                    // asks for a repaint itself.
                    let shown = self.banner_at.elapsed();
                    let left = if shown < interval { interval - shown } else { (interval + LATE).saturating_sub(shown) };
                    ui.ctx().request_repaint_after(left);
                }
                let idx = self.banner_idx % n;
                let b = &content.banners[idx];
                // Leave room for the selector, tabs and four rows at minimum height.
                let size = egui::vec2(width, (width * 320.0 / 690.0).min((height - 250.0).max(80.0)));
                let linked = is_web_link(&b.image.link);
                let sense = if linked { Sense::click() } else { Sense::hover() };
                let (rect, resp) = ui.allocate_exact_size(size, sense);
                let own = self.tex.get(&self.shared, &b.image.url, 1024);
                // While it loads (a banner chosen by its dot, which was not
                // asked for ahead), the one shown before stays in its
                // place for a moment rather than a grey box. Only another
                // banner of the same game: nothing is kept across games.
                let shown = self.banner_at.elapsed();
                let before = self.banner_drawn.take().filter(|_| own.is_none() && shown < HOLD && !self.tex.failed(&b.image.url));
                match own.as_ref().or(before.as_ref()) {
                    Some(t) => {
                        egui::Image::new(t).corner_radius(CornerRadius::same(8)).paint_at(ui, rect);
                    }
                    None => {
                        ui.painter().rect_filled(rect, 8.0, Color32::from_gray(36));
                    }
                }
                if own.is_none() && before.is_some() {
                    ui.ctx().request_repaint_after(HOLD - shown);
                }
                self.banner_drawn = own.or(before);
                // The banner whose turn is next, so that it is there by then.
                if n > 1 {
                    let _ = self.tex.get(&self.shared, &content.banners[(idx + 1) % n].image.url, 1024);
                }
                // The banner's title along its bottom edge. The API has none
                // for banners: it is the title of the news entry with the same
                // link, or else of the page the link leads to.
                let title = content
                    .posts
                    .iter()
                    .find(|p| linked && p.link == b.image.link && !p.title.is_empty())
                    .map(|p| p.title.clone())
                    .or_else(|| {
                        let lang = self.lang.api_code(entry.region());
                        linked
                            .then(|| self.titles.get(&self.shared, &b.image.link, lang).map(str::to_string))
                            .flatten()
                    });
                if let Some(title) = title {
                    let strip = egui::Rect::from_min_max(egui::pos2(rect.left(), rect.bottom() - 30.0), rect.max);
                    let corners = CornerRadius { nw: 0, ne: 0, sw: 8, se: 8 };
                    ui.painter().rect_filled(strip, corners, Color32::from_black_alpha(160));
                    let mut job = egui::text::LayoutJob::simple_singleline(
                        title,
                        egui::FontId::proportional(13.5),
                        Color32::WHITE,
                    );
                    job.wrap = egui::text::TextWrapping::truncate_at_width(strip.width() - 24.0);
                    let galley = ui.fonts(|f| f.layout_job(job));
                    let pos = egui::pos2(strip.left() + 12.0, strip.center().y - galley.size().y * 0.5);
                    ui.painter().galley(pos, galley, Color32::WHITE);
                }
                if linked && resp.on_hover_cursor(HAND).clicked() {
                    self.shared.open_link(&b.image.link, self.lang.api_code(entry.region()));
                }
                // Separate hit targets from the banner link.
                if n > 1 {
                    let (strip, _) = ui.allocate_exact_size(egui::vec2(width, 24.0), Sense::hover());
                    let step = (width / n as f32).min(28.0);
                    let start = strip.center().x - step * n as f32 * 0.5;
                    for i in 0..n {
                        let c = egui::pos2(start + (i as f32 + 0.5) * step, strip.center().y);
                        let hit = egui::Rect::from_center_size(c, egui::vec2(step, strip.height()));
                        let r = ui
                            .interact(hit, ui.id().with(("dot", i)), Sense::click())
                            .on_hover_cursor(HAND);
                        if r.clicked() {
                            self.banner_idx = i;
                            self.banner_at = Instant::now();
                        }
                        let color = if i == idx {
                            ACCENT
                        } else if r.hovered() {
                            Color32::WHITE
                        } else {
                            MUTED
                        };
                        let size = egui::vec2(if i == idx { step.min(18.0) } else { step.min(6.0) }, 6.0);
                        ui.painter()
                            .rect_filled(egui::Rect::from_center_size(c, size), 3.0, color);
                    }
                }
            }

            let tabs = [
                ("POST_TYPE_ACTIVITY", self.t(Text::Events)),
                ("POST_TYPE_ANNOUNCE", self.t(Text::Notices)),
                ("POST_TYPE_INFO", self.t(Text::News)),
            ];
            // Keep the banner and tabs stationary when one feed has fewer posts.
            let mut rows = 0;
            let available: Vec<(usize, &str)> = tabs
                .iter()
                .enumerate()
                .filter_map(|(i, (k, label))| {
                    let count = content.posts.iter().filter(|p| p.kind == *k).take(4).count();
                    rows = rows.max(count);
                    (count > 0).then_some((i, *label))
                })
                .collect();
            if available.is_empty() {
                return;
            }
            if !available.iter().any(|(i, _)| *i == self.post_tab) {
                self.post_tab = available[0].0;
            }
            ui.horizontal(|ui| {
                let n = available.len() as f32;
                let tab_width = (width - (n - 1.0) * ui.spacing().item_spacing.x) / n;
                for (i, label) in available {
                    let on = self.post_tab == i;
                    let text = RichText::new(label).color(if on { ACCENT } else { MUTED });
                    let tab = egui::Button::new(text)
                        .min_size(egui::vec2(tab_width, 34.0))
                        .fill(if on {
                            Color32::from_rgba_unmultiplied(255, 204, 64, 28)
                        } else {
                            Color32::TRANSPARENT
                        });
                    let res = ui.add(tab).on_hover_cursor(HAND);
                    if res.hovered() || on {
                        ui.painter().hline(
                            res.rect.x_range(),
                            res.rect.bottom() - 1.0,
                            Stroke::new(2.0_f32, if on { ACCENT } else { MUTED }),
                        );
                    }
                    if res.clicked() {
                        self.post_tab = i;
                    }
                }
            });
            let kind = tabs[self.post_tab].0;
            let mut posts = content.posts.iter().filter(|p| p.kind == kind);
            for _ in 0..rows {
                let Some(p) = posts.next() else {
                    ui.allocate_space(egui::vec2(width, 32.0));
                    continue;
                };
                let linked = is_web_link(&p.link);
                let sense = if linked { Sense::click() } else { Sense::hover() };
                let (row, response) = ui.allocate_exact_size(egui::vec2(width, 32.0), sense);
                if linked && response.hovered() {
                    ui.painter().rect_filled(row, 6.0, Color32::from_white_alpha(16));
                }
                ui.scope_builder(
                    egui::UiBuilder::new()
                        .max_rect(row.shrink2(egui::vec2(5.0, 0.0)))
                        .layout(Layout::right_to_left(Align::Center)),
                    |ui| {
                        ui.style_mut().interaction.selectable_labels = false;
                        ui.allocate_ui(egui::vec2(96.0, 32.0), |ui| {
                            ui.add(egui::Label::new(RichText::new(&p.date).small().color(MUTED)).truncate());
                        });
                        ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                            ui.add(egui::Label::new(RichText::new(&p.title).size(14.0)).truncate());
                        });
                    },
                );
                if linked && response.on_hover_cursor(HAND).clicked() {
                    self.shared.open_link(&p.link, self.lang.api_code(entry.region()));
                }
            }
        });
    }

    pub(super) fn play_card(&mut self, ui: &mut egui::Ui, entry: &Arc<GameEntry>) {
        let shared = self.shared.clone();
        let id = entry.game.id.clone();
        let info = shared.installs.lock().get(&id).cloned();
        let status = status_of(entry, info.as_ref());
        let session = shared.running.lock().get(&id).copied();

        // The game's files are being deleted (an uninstall, or an install
        // given up): the card says so, and offers nothing that would start
        // or go on with what is on its way out. It lasts as long as the
        // deleting does, which on a hard disk is a while.
        if shared.uninstalling(&id) {
            ui.horizontal(|ui| {
                ui.spinner();
                ui.label(self.t(Text::DeletingGameFiles));
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| self.gear_button(ui, 34.0, 8));
            });
            return;
        }

        // A task that has finished or was stopped is seen to before the
        // pages are laid out (`Shared::acknowledge_tasks`); one that ends
        // while this is drawn is seen to with the next layout.
        let task = shared.active_task(&id).filter(|t| !matches!(t.phase(), Phase::Done | Phase::Cancelled));
        if let Some(task) = &task {
            if task.kind != TaskKind::Preload {
                // The game's own files are being worked on: the card is the task's.
                self.task_block(ui, task, entry);
                return;
            }
            // A pre-download leaves the installed game as it is, to be
            // played meanwhile: it takes a few lines above the usual card.
            self.preload_block(ui, task, entry);
            ui.separator();
        }
        // A pre-download on show, under way or failed; and one under way.
        let preload = task.is_some();
        let preloading = task.as_ref().is_some_and(|t| !t.phase().is_final());

        // Whoever started it: a second start would be another copy of the
        // game, and nothing else can be done with its files while it runs.
        let running = self.watch_playing(ui.ctx(), entry) != Playing::No;

        // Status line.
        let line = match &status {
            Status::Unavailable => self.t(Text::NotAvailableYet).to_string(),
            Status::NotInstalled => self.t(Text::NotInstalled).to_string(),
            Status::Partial => {
                let unfinished = self.t(Text::DownloadUnfinished);
                // How far it got when it last stopped, where that is known.
                match info.as_ref().and_then(|i| i.state.as_ref()).filter(|s| s.total_bytes > 0) {
                    Some(s) => format!("{} · {} / {}", unfinished, fmt_bytes(s.done_bytes), fmt_bytes(s.total_bytes)),
                    None => unfinished.to_string(),
                }
            }
            Status::Foreign => self
                .t(
                    Text::ExistingFilesFoundVerificationNeeded,
                )
                .to_string(),
            Status::Unreachable => self.t(Text::GameFolderCannotReachedRight).to_string(),
            Status::Removing => self.t(Text::UninstallUnfinished).to_string(),
            Status::Installed(v) => format!("{} {}", self.t(Text::InstalledVersion), v),
            Status::Update(from, to) => {
                format!("{} {} → {}", self.t(Text::UpdateAvailable), from, to)
            }
        };
        let secs = shared
            .settings
            .lock()
            .games
            .get(&id)
            .map(|g| g.playtime_secs)
            .unwrap_or(0)
            + session.map(|session| session.since.elapsed().as_secs()).unwrap_or(0);
        ui.horizontal_wrapped(|ui| {
            ui.label(RichText::new(line).size(16.0).strong());
            if secs > 0 {
                ui.label(
                    RichText::new(format!(" ·  {} {}", self.t(Text::Played), fmt_playtime(self.lang, secs)))
                    .small()
                    .color(MUTED),
                );
            }
        });

        // Pre-download offer.
        let pre = entry.branch.as_ref().and_then(|b| b.pre_download.as_ref());
        if let (Some(pre), Status::Installed(_), false) = (pre, &status, preload) {
            let done = info
                .as_ref()
                .and_then(|i| i.state.as_ref())
                .and_then(|s| s.preload_tag.as_ref())
                .is_some_and(|t| *t == pre.tag);
            ui.horizontal(|ui| {
                if done {
                    ui.label(
                        RichText::new(format!(
                            "{} {}",
                            pre.tag,
                            self.t(Text::PreDownloadReady)
                        ))
                        .color(ACCENT_DIM)
                        .small(),
                    );
                } else if ui
                    .button(format!("{} {}", self.t(Text::PreDownload), pre.tag))
                    .clicked()
                {
                    shared.start_task(entry, TaskKind::Preload);
                }
            });
        }

        if let (Status::Unreachable, Some(i)) = (&status, info.as_ref()) {
            // Where it is on record, and what can be done about it: wait
            // for the drive, point at where the game is now, or let go.
            ui.add(egui::Label::new(RichText::new(i.path.to_string_lossy()).small().color(MUTED)).wrap());
            ui.add(egui::Label::new(RichText::new(unreachable_hint(self.lang, i.reach)).small().color(MUTED)).wrap());
            ui.horizontal_wrapped(|ui| {
                if ui
                    .link(RichText::new(self.t(Text::LocateAgain)).small())
                    .on_hover_cursor(HAND)
                    .clicked()
                {
                    self.locate_existing(entry);
                }
                ui.add_space(8.0);
                if ui
                    .link(RichText::new(self.t(Text::ForgetFolder)).small())
                    .on_hover_cursor(HAND)
                    .on_hover_text(self.t(
                        Text::OnlyLauncherRecordFolderGoes,
                    ))
                    .clicked()
                {
                    shared.forget_folder(entry);
                }
            });
        }
        if status == Status::Removing {
            // What happened, and the way back for whoever wants the game after all.
            ui.add(
                egui::Label::new(
                    RichText::new(self.t(
                        Text::PartGameFilesDeletedCannot,
                    ))
                    .small()
                    .color(MUTED),
                )
                .wrap(),
            );
        }
        if status == Status::Partial && info.as_ref().is_some_and(|i| i.never_finished()) {
            // A download makes its files at their full size before it fills
            // them: an install given up on holds the room of a whole one.
            ui.horizontal_wrapped(|ui| {
                ui.label(RichText::new(self.t(Text::FilesAlreadyTakeUpTheir)).small().color(MUTED));
                if ui
                    .link(RichText::new(self.t(Text::DiscardIt)).small())
                    .on_hover_cursor(HAND)
                    .clicked()
                {
                    self.dialog = Some(Dialog::Uninstall(entry.clone()));
                }
            });
        }
        ui.add_space(2.0);
        ui.horizontal(|ui| {
            let (label, enabled) = if running {
                (self.t(Text::Running), false)
            } else {
                match &status {
                    Status::Unavailable => (self.t(Text::Unavailable), false),
                    Status::NotInstalled => (self.t(Text::InstallGame), true),
                    Status::Partial => (self.t(Text::ResumeDownload), true),
                    Status::Foreign => (self.t(Text::VerifyImport), true),
                    // Never "Install": that would put another folder on
                    // record in place of the one the game may be in.
                    Status::Unreachable => (self.t(Text::Retry), true),
                    Status::Removing => (self.t(Text::FinishUninstalling), true),
                    Status::Installed(_) => (self.t(Text::StartGame), true),
                    Status::Update(..) => (self.t(Text::UpdateGame), true),
                }
            };
            let main_width = ui.available_width() - ui.spacing().item_spacing.x - 54.0;
            let btn = egui::Button::new(RichText::new(label).size(20.0).strong().color(Color32::BLACK))
                .fill(ACCENT)
                .corner_radius(CornerRadius::same(27))
                .min_size(egui::vec2(main_width, 54.0));
            // One task at a time for a game: while its pre-download is at
            // work, the button starts the game and nothing else.
            let waits = preloading && enabled && !matches!(status, Status::Installed(_) | Status::Unreachable);
            let mut main = ui.add_enabled(enabled && !waits, btn).on_hover_cursor(HAND);
            if waits {
                main = main.on_disabled_hover_text(self.t(Text::UpdateOncePreDownloadEnded));
            }
            if main.clicked() {
                match &status {
                    Status::NotInstalled => self.open_install_dialog(entry),
                    Status::Partial | Status::Foreign => {
                        let kind = if info
                            .as_ref()
                            .and_then(|i| i.state.as_ref())
                            .is_none_or(|s| s.tag.is_empty())
                        {
                            TaskKind::Install
                        } else {
                            TaskKind::Update
                        };
                        // Installed on another server already: said
                        // before another hundred gigabytes are fetched.
                        match shared.installed_elsewhere(entry).first() {
                            // Only for a first install: an update that
                            // was cut short belongs to a game that is here.
                            Some((other, _)) if status == Status::Partial && kind == TaskKind::Install => {
                                self.dialog = Some(Dialog::Resume(entry.clone(), kind, other.server_name(self.lang)));
                            }
                            _ => shared.start_task(entry, kind),
                        }
                    }
                    Status::Unreachable => {
                        shared.recheck_install(entry, true);
                    }
                    // Asked and confirmed once already, when it was begun.
                    Status::Removing => shared.uninstall(entry),
                    Status::Installed(_) => shared.launch(entry),
                    Status::Update(..) => shared.start_task(entry, TaskKind::Update),
                    Status::Unavailable => {}
                }
            }
            // Everything else about the game (repair, folders, voice packs,
            // in-game settings, uninstall) lives on its settings page.
            self.gear_button(ui, 54.0, 27);
        });
        if status == Status::NotInstalled {
            // For whoever has the game already: the way there is behind the
            // gear as well, where nobody looks who is offered "Install".
            ui.scope(|ui| {
                // Under the middle of the main button, not of the card.
                ui.set_max_width(ui.available_width() - ui.spacing().item_spacing.x - 54.0);
                ui.vertical_centered(|ui| {
                    if ui
                        .link(RichText::new(self.t(Text::LocateExistingInstall)).small())
                        .on_hover_cursor(HAND)
                        .clicked()
                    {
                        self.locate_existing(entry);
                    }
                });
            });
        }
    }

    /// The way to the game's settings page. On the card whatever it shows:
    /// the game's folder and its settings are wanted during a download and
    /// after a failed one as much as at any other time.
    fn gear_button(&mut self, ui: &mut egui::Ui, size: f32, radius: u8) {
        if icon_button(ui, Icon::Gear, size, radius, false)
            .on_hover_text(self.t(Text::GameSettings))
            .clicked()
        {
            self.page = Page::Game;
        }
    }

    /// Why a task failed: what to do about it, in the reader's language,
    /// where the cause is one of those known (see `failure`), and under it
    /// the error as it reads.
    fn failure_text(&self, ui: &mut egui::Ui, task: &GameTask, max_height: f32) {
        let error = task.error.lock().clone().unwrap_or_default();
        let cause = *task.cause.lock();
        egui::ScrollArea::vertical()
            .id_salt("task_error")
            .max_height(max_height)
            .show(ui, |ui| {
                ui.set_width(ui.available_width() - 12.0);
                if let Some(cause) = cause {
                    ui.add(egui::Label::new(RichText::new(cause.advice(self.lang)).size(14.0)).wrap());
                }
                ui.add(egui::Label::new(RichText::new(error).small().color(MUTED)).wrap());
            });
    }

    /// What can be done about a failed task: try again, take it off show,
    /// and look at the log, which is what a report of it is asked for.
    fn failure_actions(&mut self, ui: &mut egui::Ui, task: &Arc<GameTask>, entry: &Arc<GameEntry>) {
        // A move is begun anew from the game's settings: it needs its folder.
        // So does an install whose folder went to a game that was being
        // moved there: it is begun anew with Install, in another folder.
        let folderless = task.kind == TaskKind::Move || *task.cause.lock() == Some(crate::failure::Cause::Taken);
        if !folderless && ui.button(self.t(Text::Retry)).clicked() {
            self.shared.retry_task(entry);
        }
        if ui.button(self.t(Text::Dismiss)).clicked() {
            self.shared.dismiss_task(&task.game_id);
        }
        if ui
            .link(RichText::new(self.t(Text::OpenLogFolder)).small())
            .on_hover_cursor(HAND)
            .clicked()
        {
            open_log_folder();
        }
    }

    /// What is said of a download that rests: paused, or, where it is not
    /// the user who paused it, held back while a game is played (see
    /// `Shared::apply_tuning`). Its Resume button sets it going either way.
    fn resting_text(&self, task: &GameTask) -> &'static str {
        if task.is_held() && !task.paused_by_user() {
            self.t(Text::PausedGameRuns)
        } else {
            self.t(Text::Paused)
        }
    }

    /// A pre-download, in a few lines above the card of the installed game:
    /// how far it has got and how fast it goes, with small buttons to
    /// pause and cancel it.
    fn preload_block(&mut self, ui: &mut egui::Ui, task: &Arc<GameTask>, entry: &Arc<GameEntry>) {
        let p = &task.progress;
        let title = match entry.branch.as_ref().and_then(|b| b.pre_download.as_ref()) {
            Some(pre) => format!("{} {}", self.t(Text::PreDownload), pre.tag),
            None => self.t(Text::PreDownload).to_string(),
        };
        let pause = self.t(Text::Pause);
        let resume = self.t(Text::Resume);
        let cancel = self.t(Text::Cancel);
        let kept = self.t(Text::DownloadedDataKeptResumed);
        // What the line says, with the buttons at its right end.
        let line = |ui: &mut egui::Ui, spinner: bool, text: RichText, can_pause: bool, can_cancel: bool| {
            ui.horizontal(|ui| {
                if spinner {
                    ui.add(egui::Spinner::new().size(16.0));
                }
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if can_cancel && ui.button(RichText::new(cancel).small()).on_hover_text(kept).clicked() {
                        task.cancel();
                    }
                    if can_pause {
                        let paused = task.is_paused();
                        if ui.button(RichText::new(if paused { resume } else { pause }).small()).clicked() {
                            task.set_paused(!paused);
                        }
                    }
                    ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                        ui.add(egui::Label::new(text).truncate());
                    });
                });
            });
        };
        ui.scope(|ui| {
            ui.spacing_mut().item_spacing.y = 5.0;
            ui.spacing_mut().interact_size.y = 26.0;
            ui.spacing_mut().button_padding = egui::vec2(10.0, 2.0);
            match shown_phase(task) {
                Phase::Preparing => {
                    let text = format!("{} · {}", title, self.t(Text::FetchingManifests));
                    line(ui, true, RichText::new(text), false, true);
                }
                Phase::Scanning | Phase::Reusing => {
                    let text = format!("{} · {}", title, self.t(Text::CheckingLocalFiles));
                    line(ui, task.fraction().is_none(), RichText::new(text), false, true);
                    if let Some(fraction) = task.fraction() {
                        ui.add(egui::ProgressBar::new(fraction).desired_height(6.0).fill(ACCENT_DIM));
                    }
                }
                Phase::Downloading => {
                    let paused = task.is_paused();
                    let fraction = p.fraction();
                    ui.horizontal(|ui| {
                        // The speed says that it is downloading.
                        if paused {
                            ui.label(format!("{} · {}", title, self.resting_text(task)));
                        } else {
                            ui.label(&title);
                        }
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            if paused {
                                return;
                            }
                            let speed = fmt_speed(p.speed.load(Ordering::Relaxed));
                            ui.label(RichText::new(speed).strong().color(ACCENT));
                            if let Some(left) = p.eta_secs() {
                                let left = format!("{} {}", self.t(Text::Eta), fmt_duration(left));
                                ui.label(RichText::new(left).small().color(MUTED));
                            }
                        });
                    });
                    ui.add(egui::ProgressBar::new(fraction).desired_height(6.0).fill(ACCENT));
                    let (done, total) = p.shown();
                    let numbers = format!("{:.1}%  ·  {} / {}", fraction * 100.0, fmt_bytes(done), fmt_bytes(total));
                    line(ui, false, RichText::new(numbers).small().color(MUTED), true, true);
                    // Nothing arriving: say why, rather than a bare 0 B/s.
                    if let Some(why) = p.trouble.lock().clone().filter(|_| !paused) {
                        let text = format!("{} {}", self.t(Text::NoConnectionRetrying), why);
                        ui.add(egui::Label::new(RichText::new(text).small().color(DANGER)).wrap());
                    }
                }
                Phase::Finalizing => {
                    let text = format!("{} · {}", title, self.t(Text::Finishing));
                    line(ui, true, RichText::new(text), false, false);
                }
                Phase::Failed => {
                    let failed = i18n::tr1(self.lang, Text::TaskFailed, &title);
                    ui.label(RichText::new(failed).color(DANGER));
                    self.failure_text(ui, task, 112.0);
                    ui.horizontal(|ui| self.failure_actions(ui, task, entry));
                }
                Phase::Done | Phase::Cancelled => {}
            }
        });
    }

    pub(super) fn task_block(&mut self, ui: &mut egui::Ui, task: &Arc<GameTask>, entry: &Arc<GameEntry>) {
        let p = &task.progress;
        let title = title_of(self.lang, task);
        let moving = task.kind == TaskKind::Move;
        match shown_phase(task) {
            Phase::Preparing => {
                ui.horizontal(|ui| {
                    ui.spinner();
                    ui.label(format!(
                        "{} · {}",
                        title,
                        if moving {
                            self.t(Text::Preparing)
                        } else {
                            self.t(Text::FetchingManifests)
                        }
                    ));
                    if moving {
                        // No row of buttons below to put it in.
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| self.gear_button(ui, 34.0, 8));
                    }
                });
                if !moving {
                    self.cancel_row(ui, task, false);
                }
            }
            phase @ (Phase::Scanning | Phase::Reusing) => {
                let total = task.scan.total.load(Ordering::Relaxed);
                let done = task.scan.done.load(Ordering::Relaxed);
                ui.label(format!(
                    "{} · {}",
                    title,
                    if phase == Phase::Reusing {
                        self.t(Text::CopyingFilesAnotherServerAlready)
                    } else {
                        self.t(Text::CheckingLocalFiles)
                    }
                ));
                if total > 0 {
                    ui.add(
                        egui::ProgressBar::new(done as f32 / total as f32)
                            .desired_height(10.0)
                            .fill(ACCENT_DIM),
                    );
                    ui.label(
                        RichText::new(format!("{} / {}", fmt_bytes(done.min(total)), fmt_bytes(total)))
                            .small()
                            .color(Color32::from_gray(170)),
                    );
                } else {
                    ui.spinner();
                }
                self.cancel_row(ui, task, false);
            }
            // The files the download writes into are made first: tens of
            // thousands of them for a game, which takes a while where a
            // virus scanner looks at each. Not a download at 0 B/s.
            Phase::Downloading if p.making_files() => {
                let made = p.files_made.load(Ordering::Relaxed);
                let total = p.files_total.load(Ordering::Relaxed);
                ui.horizontal(|ui| {
                    ui.spinner();
                    ui.label(format!("{} · {}", title, self.t(Text::CreatingFiles)));
                });
                ui.add(
                    egui::ProgressBar::new(made as f32 / total.max(1) as f32)
                        .desired_height(10.0)
                        .fill(ACCENT_DIM),
                );
                ui.label(
                    RichText::new(format!("{} / {}", made, total))
                        .small()
                        .color(Color32::from_gray(170)),
                );
                self.cancel_row(ui, task, false);
            }
            Phase::Downloading => {
                let paused = task.is_paused();
                // What was downloaded ahead of time is being put in place:
                // nothing comes over the network, and nothing is wrong. The
                // speed that says something then is the disk's.
                let applying = !paused && p.applying.load(Ordering::Relaxed);
                let speed = if applying { p.disk_speed.load(Ordering::Relaxed) } else { p.speed.load(Ordering::Relaxed) };
                ui.horizontal(|ui| {
                    let status = if paused {
                        format!("{} · {}", title, self.resting_text(task))
                    } else if matches!(task.kind, TaskKind::Preload) {
                        self.t(Text::PreDownloading).to_owned()
                    } else if moving {
                        self.t(Text::CopyingNewFolder).to_owned()
                    } else if applying {
                        format!("{} · {}", title, self.t(Text::ApplyingPreDownload))
                    } else {
                        format!("{} · {}", title, self.t(Text::PhaseDownloading))
                    };
                    // The speed first, at the right end: the words have
                    // the room that leaves, and are cut short where they
                    // are longer than that, not written across the speed.
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        ui.label(RichText::new(fmt_speed(speed)).size(18.0).strong().color(ACCENT));
                        ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                            ui.add(egui::Label::new(status).truncate());
                        });
                    });
                });
                let frac = p.fraction();
                ui.add(egui::ProgressBar::new(frac).desired_height(12.0).fill(ACCENT));
                let (done, total) = p.shown();
                let eta = p.eta_secs().map(fmt_duration).unwrap_or_else(|| "--:--".into());
                ui.horizontal_wrapped(|ui| {
                    ui.label(RichText::new(format!("{:.1}%", frac * 100.0)).strong());
                    ui.label(
                        RichText::new(format!("{} / {}", fmt_bytes(done), fmt_bytes(total)))
                            .small()
                            .color(MUTED),
                    );
                    ui.label(
                        RichText::new(format!(" ·  {} {}", self.t(Text::Eta), eta))
                            .small()
                            .color(MUTED),
                    );
                });
                if moving {
                    // No connections to show for a copy between two disks.
                    self.cancel_row(ui, task, true);
                    return;
                }
                speed_graph(ui, &p.history.lock(), 60.0);
                // Nothing arriving: say why, rather than a bare 0 B/s.
                if let Some(why) = p.trouble.lock().clone().filter(|_| !paused) {
                    let text = format!("{} {}", self.t(Text::NoConnectionRetrying), why);
                    ui.add(egui::Label::new(RichText::new(text).small().color(DANGER)).wrap());
                }
                if self.details_link(ui) {
                    ui.scope(|ui| {
                        ui.spacing_mut().item_spacing.x = 24.0;
                        ui.columns(2, |cols| {
                            let stat = |ui: &mut egui::Ui, label: &str, value: String| {
                                ui.horizontal(|ui| {
                                    ui.label(RichText::new(label).small().color(MUTED));
                                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                        ui.label(RichText::new(value).small());
                                    });
                                });
                            };
                            for col in &mut *cols {
                                col.spacing_mut().item_spacing.x = 4.0;
                                col.spacing_mut().interact_size.y = 22.0;
                                col.spacing_mut().item_spacing.y = 2.0;
                            }
                            stat(
                                &mut cols[0],
                                self.t(Text::Conns),
                                format!(
                                    "{}/{}",
                                    p.active.load(Ordering::Relaxed),
                                    p.limit.load(Ordering::Relaxed)
                                ),
                            );
                            stat(
                                &mut cols[0],
                                self.t(Text::CdnEdges),
                                p.edges.load(Ordering::Relaxed).to_string(),
                            );
                            stat(
                                &mut cols[1],
                                self.t(Text::Disk),
                                fmt_speed(p.disk_speed.load(Ordering::Relaxed)),
                            );
                            stat(
                                &mut cols[1],
                                self.t(Text::Retries),
                                p.retries.load(Ordering::Relaxed).to_string(),
                            );
                        });
                    });
                }
                self.cancel_row(ui, task, true);
            }
            Phase::Finalizing => {
                let total = task.scan.total.load(Ordering::Relaxed);
                let done = task.scan.done.load(Ordering::Relaxed);
                if total > 0 {
                    // The one part of finishing that takes time, and the
                    // one that can be stopped: a Bilibili edition's sign-in
                    // component on its way (see `channel::ensure`).
                    ui.label(format!(
                        "{} · {}",
                        title,
                        self.t(Text::DownloadingBilibiliSignComponent)
                    ));
                    ui.add(
                        egui::ProgressBar::new(done as f32 / total as f32)
                            .desired_height(10.0)
                            .fill(ACCENT_DIM),
                    );
                    ui.label(
                        RichText::new(format!("{} / {}", fmt_bytes(done.min(total)), fmt_bytes(total)))
                            .small()
                            .color(Color32::from_gray(170)),
                    );
                    self.cancel_row(ui, task, false);
                    return;
                }
                ui.horizontal(|ui| {
                    ui.spinner();
                    ui.label(format!("{} · {}", title, self.t(Text::Finishing)));
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| self.gear_button(ui, 34.0, 8));
                });
            }
            Phase::Failed => {
                ui.label(
                    RichText::new(i18n::tr1(self.lang, Text::TaskFailed, title))
                        .color(DANGER)
                        .size(15.0),
                );
                self.failure_text(ui, task, 180.0);
                ui.horizontal(|ui| {
                    ui.scope(|ui| {
                        // Clear of the gear: what there is no room left for
                        // goes under the buttons, whole.
                        ui.set_max_width(ui.available_width() - ui.spacing().item_spacing.x - 34.0);
                        ui.style_mut().wrap_mode = Some(egui::TextWrapMode::Extend);
                        ui.horizontal_wrapped(|ui| self.failure_actions(ui, task, entry));
                    });
                    ui.with_layout
(Layout::right_to_left(Align::Center), |ui| self.gear_button(ui, 34.0, 8));
                });
            }
            Phase::Done | Phase::Cancelled => {}
        }
    }

    /// The link that folds and unfolds the figures of a download that say
    /// how it is done rather than how far it is: whether they are on show.
    /// Kept in the settings, since the window, and all that is known in it,
    /// goes each time the launcher goes behind its tray icon.
    fn details_link(&self, ui: &mut egui::Ui) -> bool {
        let open = self.shared.settings.lock().download_details;
        let clicked = ui.scope(|ui| {
            // Before the row is begun, which is as high as this at least.
            ui.spacing_mut().interact_size.y = 22.0;
            ui.spacing_mut().item_spacing.x = 6.0;
            ui.horizontal(|ui| {
                let (rect, arrow) = ui.allocate_exact_size(egui::vec2(9.0, 22.0), Sense::click());
                let arrow = arrow.on_hover_cursor(HAND);
                // Down where the figures are on show below it, and to the
                // right where they are folded away.
                let (c, r) = (rect.center(), 4.0);
                let tips = match open {
                    true => vec![c + egui::vec2(-r, -r * 0.5), c + egui::vec2(r, -r * 0.5), c + egui::vec2(0.0, r * 0.7)],
                    false => vec![c + egui::vec2(-r * 0.5, -r), c + egui::vec2(r * 0.7, 0.0), c + egui::vec2(-r * 0.5, r)],
                };
                ui.painter().add(egui::Shape::convex_polygon(tips, ui.visuals().hyperlink_color, Stroke::NONE));
                let link = ui.link(RichText::new(self.t(Text::Details)).small()).on_hover_cursor(HAND);
                arrow.clicked() || link.clicked()
            })
            .inner
        });
        let clicked = clicked.inner;
        if clicked {
            self.shared.settings.lock().download_details = !open;
            self.shared.settings_changed();
        }
        open != clicked
    }

    /// The buttons under a task at work: pause where it can be paused,
    /// cancel, and the way to the game's settings.
    pub(super) fn cancel_row(&mut self, ui: &mut egui::Ui, task: &Arc<GameTask>, can_pause: bool) {
        ui.horizontal(|ui| {
            let gap = ui.spacing().item_spacing.x;
            let room = ui.available_width() - 38.0 - gap;
            let width = if can_pause { (room - gap) * 0.5 } else { room };
            if can_pause {
                let paused = task.is_paused();
                let label = if paused {
                    self.t(Text::Resume)
                } else {
                    self.t(Text::Pause)
                };
                let btn = egui::Button::new(RichText::new(label).color(Color32::BLACK))
                    .fill(ACCENT)
                    .min_size(egui::vec2(width, 38.0));
                if ui.add(btn).clicked() {
                    task.set_paused(!paused);
                }
            }
            let btn = egui::Button::new(self.t(Text::Cancel)).min_size(egui::vec2(width, 38.0));
            if ui.add(btn).on_hover_text(cancel_hint(self.lang, task.kind)).clicked() {
                task.cancel();
            }
            self.gear_button(ui, 38.0, 8);
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cancel_says_what_it_costs_a_move_and_what_it_costs_a_download() {
        use TaskKind::*;
        for lang in Lang::ALL {
            let of_move = cancel_hint(lang, Move);
            // Cancelling a move removes what was copied: nothing is kept
            // to go on with, and the button does not say there is.
            for kind in [Install, Update, Repair, Preload] {
                assert_ne!(cancel_hint(lang, kind), of_move, "{:?} {:?}", lang, kind);
                assert_eq!(cancel_hint(lang, kind), cancel_hint(lang, Install), "{:?} {:?}", lang, kind);
            }
        }
        assert_eq!(cancel_hint(Lang::En, Move), "What was copied is removed; the game stays where it is");
        assert_eq!(cancel_hint(Lang::En, Update), "Downloaded data is kept and can be resumed");
        assert_ne!(cancel_hint(Lang::Ja, Move), cancel_hint(Lang::En, Move));
        assert_ne!(cancel_hint(Lang::Ko, Move), cancel_hint(Lang::En, Move));
    }
}
