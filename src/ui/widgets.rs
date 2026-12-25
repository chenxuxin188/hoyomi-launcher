//! Pieces the pages are made of: dialogs, icon buttons, panels and rows.

use super::*;

pub(super) fn dialog<R>(
    id: &str,
    ctx: &egui::Context,
    width: f32,
    contents: impl FnOnce(&mut egui::Ui) -> R,
) -> egui::ModalResponse<R> {
    egui::Modal::new(egui::Id::new(id))
        .frame(card().fill(PANEL).inner_margin(24))
        .backdrop_color(Color32::from_black_alpha(170))
        .show(ctx, |ui| {
            ui.set_width(width.min(ctx.screen_rect().width() - 80.0));
            ui.set_max_height(ctx.screen_rect().height() - 80.0);
            contents(ui)
        })
}


pub(super) fn dialog_body(ui: &mut egui::Ui, contents: impl FnOnce(&mut egui::Ui)) {
    ui.spacing_mut().scroll.floating = false;
    egui::ScrollArea::vertical()
        .auto_shrink([false, true])
        .max_height(ui.ctx().screen_rect().height() - 220.0)
        .show(ui, contents);
}

/// How wide a button that says `text` is: `least`, and where the word for
/// it is longer in some language, as wide as that takes.
pub(super) fn button_width(ui: &egui::Ui, text: &str, least: f32) -> f32 {
    let font = egui::TextStyle::Button.resolve(ui.style());
    let text = ui.fonts(|f| f.layout_no_wrap(text.to_string(), font, Color32::WHITE)).size().x;
    least.max((text + 2.0 * ui.spacing().button_padding.x + 8.0).ceil())
}

/// Returns the primary and cancel clicks, in that order.
pub(super) fn dialog_actions(
    ui: &mut egui::Ui,
    primary: &str,
    cancel: &str,
    color: Color32,
    enabled: bool,
) -> (bool, bool) {
    ui.add_space(10.0);
    ui.with_layout(Layout::right_to_left(Align::Min), |ui| {
        let go = egui::Button::new(RichText::new(primary).strong().color(Color32::BLACK)).fill(color);
        // `add_sized` centres the label; a bare `min_size` button takes the row's
        // top alignment and leaves the text sitting high.
        let ok = ui
            .add_sized([button_width(ui, primary, 144.0), 40.0], |ui: &mut egui::Ui| ui.add_enabled(enabled, go))
            .on_hover_cursor(HAND)
            .clicked();
        let back = ui
            .add_sized([button_width(ui, cancel, 112.0), 40.0], egui::Button::new(cancel))
            .on_hover_cursor(HAND)
            .clicked();
        // Enter goes ahead, unless it is being typed into a field, and never
        // with something that deletes (the red button): that takes a click.
        // A field lets go of the keyboard at the Enter that ends typing in
        // it, so what counts is whether one had it when the frame began.
        let typing = ui.ctx().data(|d| d.get_temp::<bool>(egui::Id::new(TYPING))).unwrap_or(true);
        let enter = enabled
            && color == ACCENT
            && !typing
            && ui.ctx().memory(|m| m.focused().is_none())
            && ui.input(|i| i.key_pressed(egui::Key::Enter));
        (ok || enter, back)
    })
    .inner
}

#[derive(Clone, Copy)]
pub(super) enum Icon {
    Minimize,
    Gear,
    /// Nine dots: the choice of games on the rail.
    Grid,
    Back,
    Close,
}

/// A square button with a drawn icon. `active` marks the page it stands for
/// as the one being shown.
pub(super) fn icon_button(ui: &mut egui::Ui, icon: Icon, size: f32, radius: u8, active: bool) -> egui::Response {
    let (rect, resp) = ui.allocate_exact_size(Vec2::splat(size), Sense::click());
    let resp = resp.on_hover_cursor(HAND);
    let visuals = ui.style().interact(&resp);
    let (fill, color) = if active {
        (ACCENT, Color32::BLACK)
    } else if matches!(icon, Icon::Close) && resp.hovered() {
        // The red every Windows close button turns.
        (Color32::from_rgb(196, 43, 28), Color32::WHITE)
    } else {
        (visuals.weak_bg_fill, visuals.fg_stroke.color)
    };
    let painter = ui.painter();
    painter.rect_filled(rect, CornerRadius::same(radius), fill);
    let c = rect.center();
    let r = (size * 0.23).min(12.0);
    let stroke = Stroke::new(1.8_f32, color);
    match icon {
        Icon::Gear => {
            const TEETH: usize = 8;
            let step = std::f32::consts::TAU / TEETH as f32;
            let at = |angle: f32, radius: f32| c + radius * Vec2::angled(angle);
            let mut outline = Vec::with_capacity(TEETH * 4);
            for tooth in 0..TEETH {
                let a = tooth as f32 * step;
                outline.push(at(a - 0.30 * step, r * 0.76));
                outline.push(at(a - 0.17 * step, r));
                outline.push(at(a + 0.17 * step, r));
                outline.push(at(a + 0.30 * step, r * 0.76));
            }
            painter.add(egui::Shape::closed_line(outline, stroke));
            painter.circle_stroke(c, r * 0.34, stroke);
        }
        Icon::Grid => {
            let d = r * 0.72;
            for row in -1..=1 {
                for col in -1..=1 {
                    painter.circle_filled(c + egui::vec2(col as f32 * d, row as f32 * d), r * 0.17, color);
                }
            }
        }
        Icon::Minimize => {
            let d = r * 0.62;
            painter.line_segment([c + egui::vec2(-d, d * 0.55), c + egui::vec2(d, d * 0.55)], stroke);
        }
        Icon::Close => {
            let d = r * 0.62;
            painter.line_segment([c + egui::vec2(-d, -d), c + egui::vec2(d, d)], stroke);
            painter.line_segment([c + egui::vec2(-d, d), c + egui::vec2(d, -d)], stroke);
        }
        Icon::Back => {
            let (w, h) = (r * 0.85, r * 0.62);
            let tip = c - egui::vec2(w, 0.0);
            painter.line_segment([tip, c + egui::vec2(w, 0.0)], stroke);
            painter.add(egui::Shape::line(
                vec![tip + egui::vec2(h, -h), tip, tip + egui::vec2(h, h)],
                stroke,
            ));
        }
    }
    resp
}

/// A settings page: a back button and title above a scrolling column of
/// sections. Returns whether the back button was clicked.
pub(super) fn settings_panel(
    ctx: &egui::Context,
    id: &str,
    title: &str,
    back: &str,
    contents: impl FnOnce(&mut egui::Ui),
) -> bool {
    let mut leave = false;
    // Cap the reading width on wide monitors and leave room for the scrollbar.
    let inset = ((ctx.available_rect().width() - 940.0) / 2.0).max(24.0);
    let frame = egui::Frame::new().fill(Color32::from_rgba_unmultiplied(13, 16, 24, 245));
    egui::CentralPanel::default().frame(frame).show(ctx, |ui| {
        let rect = ui.max_rect().shrink2(egui::vec2(inset, 18.0));
        ui.scope_builder(egui::UiBuilder::new().max_rect(rect), |ui| {
            ui.horizontal(|ui| {
                leave = icon_button(ui, Icon::Back, 36.0, 10, false).on_hover_text(back).clicked();
                ui.heading(title);
            });
            ui.add_space(6.0);
            egui::ScrollArea::vertical()
                .id_salt(id)
                .auto_shrink([false, false])
                .show(ui, |ui| {
                    ui.set_width(ui.available_width() - 14.0);
                    ui.spacing_mut().item_spacing.y = 14.0;
                    contents(ui);
                });
        });
    });
    leave
}

pub(super) fn section(ui: &mut egui::Ui, title: &str, contents: impl FnOnce(&mut egui::Ui)) {
    card()
        .fill(PANEL)
        .inner_margin(Margin::symmetric(20, 14))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.spacing_mut().item_spacing = egui::vec2(12.0, 8.0);
            ui.label(RichText::new(title).size(17.0).strong().color(ACCENT));
            contents(ui);
        });
}

/// The column the names of the settings stand in, so that what is set
/// begins at the same place in every row.
const LABEL_COLUMN: f32 = 228.0;

/// A name in that column. One that is longer than the column, as some are
/// in some languages, goes on in a second line and pushes nothing aside.
pub(super) fn setting_label(ui: &mut egui::Ui, contents: impl FnOnce(&mut egui::Ui)) {
    ui.allocate_ui(egui::vec2(LABEL_COLUMN, 34.0), |ui| {
        ui.set_min_width(LABEL_COLUMN);
        ui.set_max_width(LABEL_COLUMN);
        ui.style_mut().wrap_mode = Some(egui::TextWrapMode::Wrap);
        contents(ui);
    });
}

pub(super) fn setting_row(ui: &mut egui::Ui, label: &str, controls: impl FnOnce(&mut egui::Ui)) {
    ui.horizontal(|ui| {
        setting_label(ui, |ui| {
            ui.label(label);
        });
        // What is set stays in the room beside the name: a sentence that
        // is longer goes on in a second line, and of several controls
        // those that have no room left go under the first.
        ui.horizontal_wrapped(controls);
    });
}

pub(super) fn path_label(ui: &mut egui::Ui, label: &str, path: &std::path::Path) {
    ui.label(RichText::new(label).small().color(MUTED));
    ui.add(egui::Label::new(RichText::new(path.to_string_lossy()).monospace()).wrap());
}

/// Download speed over the last minutes; a flat line means a steady download.
pub(super) fn speed_graph(ui: &mut egui::Ui, history: &VecDeque<f32>, height: f32) {
    let (rect, _) = ui.allocate_exact_size(egui::vec2(ui.available_width(), height), Sense::hover());
    let painter = ui.painter_at(rect);
    painter.rect_filled(rect, 6.0, Color32::from_black_alpha(110));
    if history.len() < 2 {
        return;
    }
    const SLOTS: usize = 120;
    let start = history.len().saturating_sub(SLOTS);
    // A line along the bottom, and 0 B/s written at it, while nothing comes
    // over the network: the first moments, a line that is down, an update
    // that was downloaded ahead.
    let peak = history.iter().skip(start).cloned().fold(0.0f32, f32::max);
    let top = peak.max(1.0) * 1.15;
    let n = history.len() - start;
    let inner = egui::Rect::from_min_max(rect.min + egui::vec2(4.0, 20.0), rect.max - Vec2::splat(4.0));
    let points: Vec<egui::Pos2> = history
        .iter()
        .skip(start)
        .enumerate()
        .map(|(i, v)| {
            let x = inner.right() - (n - 1 - i) as f32 / (SLOTS - 1) as f32 * inner.width();
            let y = inner.bottom() - (v / top).clamp(0.0, 1.0) * inner.height();
            egui::pos2(x, y)
        })
        .collect();
    painter.add(egui::Shape::line(points, Stroke::new(1.6_f32, ACCENT)));
    painter.text(
        rect.left_top() + egui::vec2(6.0, 3.0),
        Align2::LEFT_TOP,
        fmt_speed(peak as u64),
        FontId::proportional(11.0),
        MUTED,
    );
}
