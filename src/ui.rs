//! The launcher window (egui, GPU rendered, no WebView).

use crate::api::{Api, Source};
use crate::app::{self, Catalog, CatalogState, GameEntry, GameGroup, InstallInfo, PackageSize, Reach, Shared, Standing};
use crate::gamecfg::{self, GameConfig, Group, Val, Widget};
use crate::i18n;
use crate::launch;
use crate::settings::{self, GameSettings, Lang, WindowSize};
use crate::task::{self, GameTask, Phase, TaskKind};
use crate::textures::Textures;
use crate::titles::Titles;
use crate::shell::{self, Shell};
use crate::tray::{self, Tray};
use crate::update;
use crate::util::{self, fmt_bytes, fmt_duration, fmt_speed};
use crate::{setup, version, video};
use crate::gfx::Gfx;
use egui::{
    self, Align, Align2, Color32, CornerRadius, FontFamily, FontId, Layout, Margin, RichText, Sense, Stroke,
    Vec2,
};
use parking_lot::Mutex;
use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::{Duration, Instant};

mod dialogs;
mod game_page;
mod home;
mod settings_page;
mod widgets;

use widgets::*;

const NAV_W: f32 = 84.0;
/// Where it is noted, frame by frame, whether a text field has the keyboard.
const TYPING: &str = "typing_as_the_frame_began";
/// The smallest the window can be dragged to, in points.
const MIN_SIZE: [f32; 2] = [1040.0, 620.0];
pub(crate) const MUTED: Color32 = Color32::from_rgb(171, 181, 202);
pub(crate) const DANGER: Color32 = Color32::from_rgb(255, 139, 139);
const PANEL: Color32 = Color32::from_rgb(28, 33, 46);
/// Cursor shown over everything that reacts to a click.
pub(crate) const HAND: egui::CursorIcon = egui::CursorIcon::PointingHand;
pub(crate) const ACCENT: Color32 = Color32::from_rgb(255, 204, 64);
const ACCENT_DIM: Color32 = Color32::from_rgb(120, 170, 255);
/// How long a picture that has had its turn stays on show while the one
/// that takes its place is on its way: the wallpaper of the game shown
/// before (see `LauncherApp::paint_background`), and a news banner.
const HOLD: Duration = Duration::from_millis(1000);

pub fn run() -> anyhow::Result<()> {
    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .worker_threads(
            std::thread::available_parallelism()
                .map(|n| n.get())
                .unwrap_or(4)
                .clamp(2, 6),
        )
        .max_blocking_threads(8)
        .thread_name("hoyomi-rt")
        .build()?;
    // What outlives the window: the launcher's state, its background work
    // and the tray icon. The window and the interface in it come and go.
    let shared = Shared::new(Api::new()?, rt.handle().clone());
    // What a launcher that was updated a moment ago left to be gone on with.
    shared.take_over();
    // From here on the launcher looks around now and then by itself, and
    // goes on doing so while its window is away.
    shared.watch();
    if shared.settings.lock().check_updates {
        shared.check_update();
    }
    // In a while, when starting up is out of the way.
    rt.spawn(async {
        tokio::time::sleep(Duration::from_secs(20)).await;
        let _ = tokio::task::spawn_blocking(crate::textures::prune).await;
    });
    let shell = Shell::new()?;
    let tray = tray::start(shared.clone(), shell.waker());
    // The window starts as the settings have it; a change made while it is
    // open is seen to by `LauncherApp::fit_window`.
    let (locked, size, free) = {
        let s = shared.settings.lock();
        (s.lock_window_size, s.window_size, s.window_free_size)
    };
    let options = shell::Options {
        title: "hoyoMI Launcher",
        // Locked: the chosen size. Free: the size it was last dragged to.
        size: match free {
            _ if locked => size.points(),
            Some([w, h]) => [w.max(MIN_SIZE[0]), h.max(MIN_SIZE[1])],
            None => WindowSize::default().points(),
        },
        min_size: Some(MIN_SIZE),
        // No Windows title bar or frame: the top bar is dragged to move
        // the window and carries its own close button.
        decorations: false,
        resizable: !locked,
        centered: false,
        clear: [0.05, 0.06, 0.08, 1.0],
    };
    let result = {
        let shared = shared.clone();
        shell.run(options, move |c| Ok(Box::new(LauncherApp::new(c, shared.clone(), tray.clone())?)))
    };
    tray::remove();
    shared.flush_settings(true);
    // Stop downloads cleanly, and wait for them to have written their
    // resume journals before the runtime under them is taken away.
    shared.shutdown(Duration::from_secs(3));
    rt.shutdown_timeout(Duration::from_secs(3));
    result
}
#[derive(Clone, Copy, PartialEq, Eq)]
enum Page {
    Home,
    Game,
    Settings,
}

struct InstallDialog {
    entry: Arc<GameEntry>,
    path: String,
    langs: Vec<(String, bool)>,
    sizes: crate::app::SizesSlot,
    /// The server the game is installed on already, if on any: what it
    /// shares with this one is copied from there.
    reuse_from: Option<String>,
    /// Languages the game can be set to, and the ones chosen (`None`: leave
    /// the game's own choice alone).
    text_choices: Vec<&'static str>,
    voice_choices: Vec<&'static str>,
    text_lang: Option<&'static str>,
    voice_lang: Option<&'static str>,
}

/// A picture that was a game's wallpaper, drawn a moment longer.
enum Backdrop {
    Still(egui::TextureHandle),
    /// The frame a video stopped at: a texture that has to be given back
    /// to `Gfx`.
    Frame(egui::TextureId, Vec2),
}

/// What a game's tile on the rail says of the game's tasks.
#[derive(Clone, Copy, PartialEq, Debug)]
enum TileMark {
    /// At work, and how far its phase has got, where that is known.
    Working(Option<f32>),
    Paused(Option<f32>),
    Failed,
    /// Finished, and the game's page not looked at since.
    Finished,
}

impl TileMark {
    /// Which of two is shown, for a game that has tasks on two servers:
    /// what asks for the user first.
    fn weight(self) -> u8 {
        match self {
            TileMark::Failed => 3,
            TileMark::Working(_) => 2,
            TileMark::Paused(_) => 1,
            TileMark::Finished => 0,
        }
    }
}

/// The mark for a game's tile, given the tasks of the game's servers: the
/// server each is on, its kind and phase, whether it is paused, how far
/// along it is. With the mark, the server and the kind of the task it is
/// about. Of two tasks that ask for the user alike, the one given first.
fn tile_mark<S>(tasks: impl Iterator<Item = (S, TaskKind, Phase, bool, Option<f32>)>) -> Option<(S, TaskKind, TileMark)> {
    let mut found: Option<(S, TaskKind, TileMark)> = None;
    for (server, kind, phase, paused, fraction) in tasks {
        let mark = match phase {
            Phase::Failed => TileMark::Failed,
            Phase::Done => TileMark::Finished,
            // Gone with the next layout, and nothing to tell.
            Phase::Cancelled => continue,
            _ if paused => TileMark::Paused(fraction),
            _ => TileMark::Working(fraction),
        };
        if found.as_ref().is_none_or(|(_, _, before)| mark.weight() > before.weight()) {
            found = Some((server, kind, mark));
        }
    }
    found
}

/// What the mark on a game's tile is about: the id the game has on the
/// server its task is on, the kind of task, the mark, and that server's
/// name where the game has several.
type Marked = (String, TaskKind, TileMark, Option<String>);

/// The mark for the tile of `game`, which is the game on the server it is
/// shown on, given the tasks there are: those of every server of the game
/// count, not only of that one.
fn mark_of(tasks: &[Arc<GameTask>], catalog: Option<&Catalog>, game: &GameEntry, lang: Lang) -> Option<Marked> {
    let servers = catalog.and_then(|c| c.games.iter().find(|g| g.key == game.key())).map(|g| g.servers.as_slice()).unwrap_or_default();
    // The server the game is shown on first: of two tasks that ask alike,
    // the mark is about the one on show.
    let others = servers.iter().map(|s| s.as_ref()).filter(|s| s.game.id != game.game.id);
    let its = std::iter::once(game).chain(others).filter_map(|s| Some((s, tasks.iter().find(|t| t.game_id == s.game.id)?)));
    let (server, kind, mark) = tile_mark(its.map(|(s, t)| (s, t.kind, t.phase(), t.is_paused(), t.fraction())))?;
    Some((server.game.id.clone(), kind, mark, (servers.len() > 1).then(|| server.server_name(lang))))
}

/// What a game's tile says when the pointer rests on it: the game, and
/// under it its mark in words. `server` names the server the mark is about,
/// for a game that has several: the task may be on another than the one
/// the game is shown on.
fn tile_hover(game: &str, server: Option<&str>, mark: &str) -> String {
    match server {
        Some(server) => format!("{}\n{} · {}", game, server, mark),
        None => format!("{}\n{}", game, mark),
    }
}

/// What a task of `kind` is called while it is at work.
fn task_title(lang: Lang, kind: TaskKind) -> &'static str {
    match kind {
        TaskKind::Install => i18n::tr(lang, "安装", "Installing"),
        TaskKind::Update => i18n::tr(lang, "更新", "Updating"),
        TaskKind::Repair => i18n::tr(lang, "校验修复", "Repairing"),
        TaskKind::Preload => i18n::tr(lang, "预下载", "Pre-download"),
        TaskKind::Move => i18n::tr(lang, "移动", "Moving"),
    }
}

/// A tile's mark in words, for the text shown when the pointer rests on it.
fn mark_text(lang: Lang, kind: TaskKind, mark: TileMark) -> String {
    let title = task_title(lang, kind);
    match mark {
        TileMark::Working(Some(f)) => format!("{} {:.0}%", title, f * 100.0),
        TileMark::Working(None) => format!("{}…", title),
        TileMark::Paused(_) => format!("{} · {}", title, i18n::tr(lang, "已暂停", "paused")),
        TileMark::Failed => i18n::tr1(lang, "{}失败", "{} failed", title),
        TileMark::Finished => format!("{} · {}", title, i18n::tr(lang, "已完成", "finished")),
    }
}

/// Draw `mark` on the lower right corner of the tile at `rect`: a few
/// shapes, on frames that are drawn anyway.
fn paint_tile_mark(painter: &egui::Painter, rect: egui::Rect, mark: TileMark) {
    let c = rect.right_bottom() - Vec2::splat(8.0);
    // A disc of the rail's own colour under it sets it off from the icon.
    painter.circle_filled(c, 10.0, Color32::from_rgb(13, 17, 26));
    match mark {
        TileMark::Working(fraction) | TileMark::Paused(fraction) => {
            let color = if matches!(mark, TileMark::Paused(_)) { MUTED } else { ACCENT };
            let radius = 6.0;
            painter.circle_stroke(c, radius, Stroke::new(2.5_f32, Color32::from_white_alpha(46)));
            match fraction {
                Some(f) if f > 0.004 => {
                    // From twelve o'clock, clockwise.
                    let steps = (f * 32.0).ceil().max(2.0) as usize;
                    let start = -std::f32::consts::FRAC_PI_2;
                    let points = (0..=steps)
                        .map(|i| c + radius * Vec2::angled(start + std::f32::consts::TAU * f * i as f32 / steps as f32))
                        .collect();
                    painter.add(egui::Shape::line(points, Stroke::new(2.5_f32, color)));
                }
                Some(_) => {}
                // How far is not known: a dot says that something is going on.
                None => {
                    painter.circle_filled(c, 2.2, color);
                }
            }
        }
        TileMark::Failed => {
            painter.circle_filled(c, 8.0, Color32::from_rgb(214, 69, 65));
            let stroke = Stroke::new(2.0_f32, Color32::WHITE);
            painter.line_segment([c + egui::vec2(0.0, -4.5), c + egui::vec2(0.0, 1.0)], stroke);
            painter.circle_filled(c + egui::vec2(0.0, 4.0), 1.2, Color32::WHITE);
        }
        TileMark::Finished => {
            painter.circle_filled(c, 8.0, ACCENT);
            painter.add(egui::Shape::line(
                vec![c + egui::vec2(-4.0, 0.3), c + egui::vec2(-1.2, 3.1), c + egui::vec2(4.0, -2.8)],
                Stroke::new(2.0_f32, Color32::BLACK),
            ));
        }
    }
}

struct LauncherApp {
    shared: Arc<Shared>,
    tex: Textures,
    /// Titles of the pages the news banners link to.
    titles: Titles,
    /// The video wallpaper, while one is playing.
    video: Option<video::Player>,
    /// What keeps this PC from playing video wallpapers at all, if
    /// anything does: its graphics card, asked when the window was made,
    /// or a Windows without Media Foundation. The settings say which.
    video_obstacle: Option<video::Obstacle>,
    /// The still wallpaper as it was last drawn; `None` when a video frame
    /// or nothing was.
    last_still: Option<egui::TextureHandle>,
    /// The wallpaper of the game shown before this one, and since when it
    /// has been kept: see `paint_background`.
    held: Option<(Backdrop, Instant)>,
    /// The banner last drawn: shown a moment longer while the one whose
    /// turn it is loads.
    banner_drawn: Option<egui::TextureHandle>,
    /// Scroll the launcher's settings to where the update is, once.
    to_update: bool,
    /// Whether the launcher is the window being worked in. The video rests
    /// while it is not.
    focused: bool,
    /// Whether this window has had the folder of the game it shows looked
    /// at again: see `update`.
    rechecked: bool,
    page: Page,
    lang: Lang,
    shown_game: Option<String>,
    install_dialog: Option<InstallDialog>,
    /// Moving an installed game: the game and the folder typed so far.
    move_dialog: Option<(Arc<GameEntry>, String)>,
    confirm_uninstall: Option<Arc<GameEntry>>,
    /// Going on with an unfinished install of a game that is installed on
    /// another server: the game, the task, and that server's name.
    confirm_resume: Option<(Arc<GameEntry>, TaskKind, String)>,
    confirm_self_uninstall: bool,
    tray: Arc<Tray>,
    /// The in-game settings of the game whose page was opened last, by game id.
    gamecfg: Option<(String, Result<GameConfig, gamecfg::Unavailable>)>,
    /// Whether that game was running when its settings were last shown.
    gamecfg_running: bool,
    banner_idx: usize,
    banner_at: Instant,
    post_tab: usize,
    /// Whether the list behind the grid button is open: which games are on the rail.
    games_menu: bool,
    /// Hold the list of servers open while the game with this id is the
    /// one shown (UI testing).
    servers_list: Option<String>,
    /// The id of the game shown, as last written to the log.
    logged_game: Mutex<Option<String>>,
    /// What this window has been told about its size: locked or not, and
    /// to which size. `None` until the first layout.
    window_mode: Option<(bool, WindowSize)>,
    /// Room for windows on the monitor the window is on, in points.
    work_area: Option<[f32; 2]>,
    /// What HOYOMI_DEBUG_ACTION asks for, the next to be carried out first.
    debug_actions: VecDeque<String>,
    /// When the next of them is to be carried out, if not at once.
    debug_at: Option<Instant>,
}

impl Drop for LauncherApp {
    fn drop(&mut self) {
        // The window is going: nothing is left for background work to
        // repaint, and what comes up from here on is told by the tray icon.
        self.shared.ctx.set(None);
        self.shared.set_away(true);
        self.shared.flush_settings(true);
    }
}

/// Where Windows keeps its fonts.
fn fonts_dir() -> PathBuf {
    PathBuf::from(std::env::var_os("SystemRoot").unwrap_or_else(|| "C:\\Windows".into())).join("Fonts")
}

/// Whether `bytes` begin as a font file or a collection of fonts does: egui
/// stops the launcher over a file it cannot read as one.
fn looks_like_font(bytes: &[u8]) -> bool {
    matches!(bytes.get(..4), Some([0, 1, 0, 0] | b"OTTO" | b"true" | b"ttcf"))
}

/// A system font file, mapped into memory once for as long as the launcher
/// runs (the interface is set up anew each time its window comes back).
fn font_file(name: &'static str) -> Option<&'static [u8]> {
    static FILES: Mutex<Vec<(&'static str, &'static memmap2::Mmap)>> = Mutex::new(Vec::new());
    // HOYOMI_DEBUG_NO_FONTS: as on a PC where not one of the files can be
    // opened (testing what the launcher says then).
    if std::env::var_os("HOYOMI_DEBUG_NO_FONTS").is_some() {
        return None;
    }
    let mut files = FILES.lock();
    if let Some((_, map)) = files.iter().find(|(n, _)| *n == name) {
        return Some(&map[..]);
    }
    let file = std::fs::File::open(fonts_dir().join(name)).ok()?;
    let map = unsafe { memmap2::Mmap::map(&file) }.ok()?;
    if !looks_like_font(&map) {
        return None;
    }
    let map: &'static memmap2::Mmap = Box::leak(Box::new(map));
    files.push((name, map));
    Some(&map[..])
}

/// Candidate files for one kind of text, and how far to lower its glyphs
/// (as a fraction of the font size) to sit on the same baseline as the rest.
type Script = (&'static [&'static str], f32);
const CHINESE: Script = (
    &[
        "msyh.ttc",
        "msyh.ttf",
        "Deng.ttf",
        "simhei.ttf",
        "simsun.ttc",
        // Not on Windows: a whole path stands for itself.
        "/System/Library/Fonts/PingFang.ttc",
        "/usr/share/fonts/opentype/noto/NotoSansCJK-Regular.ttc",
    ],
    0.0,
);
// Yu Gothic keeps its baseline well above where the others have theirs.
const JAPANESE: Script = (&["YuGothM.ttc", "meiryo.ttc"], 0.29);
const KOREAN: Script = (&["malgun.ttf", "gulim.ttc"], 0.0);
const LATIN: Script = (&["segoeui.ttf", "arial.ttf", "tahoma.ttf"], 0.0);
/// Folder paths and the download speed in the top bar.
const FIXED_WIDTH: Script = (&["consola.ttf", "cour.ttf", "lucon.ttf"], 0.0);
/// Signs and pictographs that the titles of news can hold and the text
/// fonts lack. Segoe UI Emoji draws as outlines here, in the text's colour.
const SYMBOLS: Script = (&["seguisym.ttf"], 0.0);
const EMOJI: Script = (&["seguiemj.ttf"], 0.0);

/// What text is drawn with, in the order a character is looked for. One
/// font per script, the interface language's own first: Chinese, Japanese
/// and Korean share many characters and each draws them its own way.
fn text_scripts(lang: Lang) -> Vec<Script> {
    // Japanese and Korean fonts draw the backslash of a path as a yen or
    // won sign, so Latin text gets a font of its own ahead of them. The
    // Chinese font has Latin letters and kana as well; there the Latin font
    // only stands in when no Chinese font is to be had. Korean letters are
    // always wanted: the language list shows each language's own name.
    let mut scripts = match lang {
        Lang::Ja => vec![LATIN, JAPANESE, CHINESE, KOREAN],
        Lang::Ko => vec![LATIN, KOREAN, CHINESE],
        Lang::Zh | Lang::En => vec![CHINESE, KOREAN, LATIN],
    };
    scripts.extend([SYMBOLS, EMOJI]);
    scripts
}

/// The fonts for `lang`: every one a system font file, memory-mapped so that
/// only the pages actually used count against the launcher's memory, and
/// none carried in the exe. `None` when not one file for text could be opened;
/// egui cannot lay out a single frame without a font.
fn font_definitions(lang: Lang) -> Option<egui::FontDefinitions> {
    let mut fonts = egui::FontDefinitions::empty();
    let mut add = |script: &Script, families: &[FontFamily]| {
        let (candidates, lower) = script;
        let Some((name, bytes)) = candidates.iter().find_map(|name| Some((*name, font_file(name)?))) else {
            return;
        };
        let data = egui::FontData::from_static(bytes).tweak(egui::FontTweak {
            y_offset_factor: *lower,
            ..Default::default()
        });
        fonts.font_data.insert(name.to_string(), Arc::new(data));
        for family in families {
            fonts.families.entry(family.clone()).or_default().push(name.to_string());
        }
    };
    // Fixed-width text falls back on the text fonts for what its own font
    // lacks: a folder can have a Chinese name.
    add(&FIXED_WIDTH, &[FontFamily::Monospace]);
    for script in text_scripts(lang) {
        add(&script, &[FontFamily::Proportional, FontFamily::Monospace]);
    }
    (!fonts.families[&FontFamily::Proportional].is_empty()).then_some(fonts)
}

/// Give the interface its fonts for `lang`. An error when Windows has none
/// of them: the fonts set before, if any, are then left as they were.
pub(crate) fn setup_fonts(ctx: &egui::Context, lang: Lang) -> anyhow::Result<()> {
    let Some(fonts) = font_definitions(lang) else {
        anyhow::bail!(i18n::tr1(
            lang,
            "在 {} 中找不到可用的字体文件，无法显示界面。",
            "No usable font file was found in {}, so the interface cannot be shown.",
            &fonts_dir().to_string_lossy(),
        ));
    };
    ctx.set_fonts(fonts);
    Ok(())
}

pub(crate) fn setup_style(ctx: &egui::Context) {
    let mut visuals = egui::Visuals::dark();
    visuals.window_fill = Color32::from_rgb(22, 24, 32);
    visuals.panel_fill = Color32::from_rgb(16, 18, 24);
    visuals.window_corner_radius = CornerRadius::same(12);
    visuals.selection.bg_fill = Color32::from_rgb(70, 110, 190);
    visuals.slider_trailing_fill = true;
    visuals.widgets.inactive.bg_fill = Color32::from_rgb(63, 78, 106);
    visuals.widgets.inactive.fg_stroke.color = Color32::from_rgb(217, 225, 241);
    visuals.widgets.noninteractive.fg_stroke.color = Color32::from_gray(215);
    visuals.widgets.inactive.corner_radius = CornerRadius::same(6);
    visuals.widgets.hovered.corner_radius = CornerRadius::same(6);
    visuals.widgets.active.corner_radius = CornerRadius::same(6);
    visuals.widgets.inactive.weak_bg_fill = Color32::from_rgb(46, 55, 74);
    visuals.widgets.hovered.weak_bg_fill = Color32::from_rgb(61, 74, 100);
    visuals.widgets.active.weak_bg_fill = Color32::from_rgb(55, 81, 130);
    visuals.extreme_bg_color = Color32::from_rgb(14, 18, 26);
    visuals.interact_cursor = Some(HAND);
    ctx.set_visuals(visuals);
    ctx.style_mut(|s| {
        use egui::TextStyle::*;
        s.text_styles.insert(Body, FontId::proportional(15.0));
        s.text_styles.insert(Button, FontId::proportional(15.0));
        s.text_styles.insert(Heading, FontId::proportional(22.0));
        s.text_styles.insert(Small, FontId::proportional(12.5));
        s.spacing.item_spacing = egui::vec2(8.0, 8.0);
        s.spacing.button_padding = egui::vec2(14.0, 5.0);
        s.spacing.interact_size.y = 34.0;
        s.spacing.icon_width = 18.0;
        s.spacing.icon_spacing = 7.0;
        s.spacing.scroll.bar_width = 8.0;
        s.spacing.scroll.floating_width = 3.0;
        s.spacing.scroll.dormant_handle_opacity = 0.45;
        s.spacing.slider_width = 250.0;
    });
}

/// Windows 11 squares off a window that has no frame; ask for the usual
/// rounded corners (and the shadow that comes with them) back.
#[cfg(windows)]
fn round_corners(hwnd: isize) {
    use windows_sys::Win32::Graphics::Dwm::{DwmSetWindowAttribute, DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_ROUND};
    let preference = DWMWCP_ROUND;
    unsafe {
        DwmSetWindowAttribute(
            hwnd as _,
            DWMWA_WINDOW_CORNER_PREFERENCE as u32,
            &preference as *const _ as *const _,
            std::mem::size_of_val(&preference) as u32,
        );
    }
}

#[cfg(not(windows))]
fn round_corners(_hwnd: isize) {}

/// The window has no frame to resize it by, so its edges do that themselves.
fn window_resize(ctx: &egui::Context) {
    use egui::viewport::ResizeDirection as Dir;
    use egui::CursorIcon as Cursor;
    const EDGE: f32 = 6.0;
    let rect = ctx.screen_rect();
    let Some(pos) = ctx.input(|i| i.pointer.hover_pos()) else { return };
    let west = pos.x < rect.left() + EDGE;
    let east = pos.x > rect.right() - EDGE;
    let north = pos.y < rect.top() + EDGE;
    let south = pos.y > rect.bottom() - EDGE;
    let (dir, cursor) = match (west, east, north, south) {
        (true, _, true, _) => (Dir::NorthWest, Cursor::ResizeNwSe),
        (_, true, true, _) => (Dir::NorthEast, Cursor::ResizeNeSw),
        (true, _, _, true) => (Dir::SouthWest, Cursor::ResizeNeSw),
        (_, true, _, true) => (Dir::SouthEast, Cursor::ResizeNwSe),
        (true, ..) => (Dir::West, Cursor::ResizeHorizontal),
        (_, true, ..) => (Dir::East, Cursor::ResizeHorizontal),
        (_, _, true, _) => (Dir::North, Cursor::ResizeVertical),
        (_, _, _, true) => (Dir::South, Cursor::ResizeVertical),
        _ => return,
    };
    ctx.set_cursor_icon(cursor);
    if ctx.input(|i| i.pointer.primary_pressed()) {
        ctx.send_viewport_cmd(egui::ViewportCommand::BeginResize(dir));
    }
}

fn card() -> egui::Frame {
    egui::Frame::new()
        .fill(Color32::from_rgba_unmultiplied(16, 20, 31, 241))
        .corner_radius(CornerRadius::same(14))
        .inner_margin(Margin::same(16))
        .stroke(Stroke::new(1.0_f32, Color32::from_white_alpha(20)))
}

fn cover_uv(img: Vec2, rect: egui::Rect) -> egui::Rect {
    let ir = img.x / img.y.max(1.0);
    let rr = rect.width() / rect.height().max(1.0);
    if ir > rr {
        let w = rr / ir;
        egui::Rect::from_min_max(egui::pos2((1.0 - w) / 2.0, 0.0), egui::pos2((1.0 + w) / 2.0, 1.0))
    } else {
        let h = ir / rr;
        egui::Rect::from_min_max(egui::pos2(0.0, (1.0 - h) / 2.0), egui::pos2(1.0, (1.0 + h) / 2.0))
    }
}

fn is_web_link(s: &str) -> bool {
    s.starts_with("https://") || s.starts_with("http://")
}

/// Show the folder the launcher's log is in: what it did of late, asked
/// for with a report of something that went wrong.
fn open_log_folder() {
    let dir = crate::log::dir();
    let _ = std::fs::create_dir_all(&dir);
    launch::open_path(&dir.to_string_lossy());
}

/// The name of a voice-over pack's language.
fn lang_name(code: &str, ui: Lang) -> &'static str {
    match code {
        "zh-cn" => i18n::tr(ui, "中文", "Chinese"),
        "en-us" => i18n::tr(ui, "英语", "English"),
        "ja-jp" => i18n::tr(ui, "日语", "Japanese"),
        "ko-kr" => i18n::tr(ui, "韩语", "Korean"),
        _ => "?",
    }
}

/// What to do about a game folder that cannot be reached.
fn unreachable_hint(lang: Lang, reach: Reach) -> &'static str {
    match reach {
        Reach::Gone => i18n::tr(
            lang,
            "磁盘还在，但这个文件夹不在了。如果游戏被移到了别处，请重新定位；如果已经删除，请移除记录。",
            "The drive is there, but this folder is not. If the game was moved, locate it again; if it was deleted, forget this folder.",
        ),
        _ => i18n::tr(
            lang,
            "它所在的磁盘或网络位置没有连接，或暂时无法读取。接好之后请重试。",
            "The drive or network location it is on is not connected, or cannot be read right now. Connect it, then retry.",
        ),
    }
}

/// What the main button should offer for a game.
#[derive(Clone, PartialEq)]
enum Status {
    Unavailable,
    NotInstalled,
    /// An install or update was started and not finished.
    Partial,
    /// Files exist but were not installed by this launcher yet.
    Foreign,
    /// The game is on record in a folder that cannot be reached: whether
    /// it is installed there is not known.
    Unreachable,
    Installed(String),
    Update(String, String),
}

fn status_of(entry: &GameEntry, info: Option<&Arc<InstallInfo>>) -> Status {
    // Before anything else: not to be mistaken for a game that is not
    // installed, and installed over.
    if info.is_some_and(|i| !i.reachable()) {
        return Status::Unreachable;
    }
    let Some(main) = entry.branch.as_ref().and_then(|b| b.main.as_ref()) else {
        return Status::Unavailable;
    };
    let Some(info) = info else {
        return Status::NotInstalled;
    };
    match &info.state {
        None => {
            if info.has_exe {
                Status::Foreign
            } else {
                Status::NotInstalled
            }
        }
        Some(s) => {
            if s.tag.is_empty() || s.in_progress.is_some() {
                Status::Partial
            } else if s.tag != main.tag {
                Status::Update(s.tag.clone(), main.tag.clone())
            } else {
                Status::Installed(s.tag.clone())
            }
        }
    }
}

impl LauncherApp {
    /// The interface for a window that has just been made: at the start,
    /// and each time the launcher comes back from behind its tray icon.
    fn new(c: &shell::Creation<'_>, shared: Arc<Shared>, tray: Arc<Tray>) -> anyhow::Result<Self> {
        setup_style(c.ctx);
        let lang = shared.settings.lock().language;
        setup_fonts(c.ctx, lang)?;
        round_corners(c.hwnd);
        shared.ctx.set(Some(c.ctx.clone()));
        shared.set_away(false);
        // No games yet: the folders are about to be read with them.
        let rechecked = !matches!(*shared.catalog.lock(), Some(CatalogState::Ready(_)));
        Ok(Self {
            shared,
            tex: Textures::new(),
            titles: Titles::new(),
            video: None,
            // Until the first layout, which asks.
            video_obstacle: None,
            last_still: None,
            held: None,
            banner_drawn: None,
            to_update: false,
            focused: false,
            rechecked,
            // HOYOMI_DEBUG_PAGE lets a page be opened directly (used for UI testing).
            page: match std::env::var("HOYOMI_DEBUG_PAGE").as_deref() {
                Ok("game") => Page::Game,
                Ok("settings") => Page::Settings,
                _ => Page::Home,
            },
            lang,
            shown_game: None,
            install_dialog: None,
            move_dialog: None,
            confirm_uninstall: None,
            confirm_resume: None,
            confirm_self_uninstall: false,
            tray,
            gamecfg: None,
            gamecfg_running: false,
            banner_idx: 0,
            banner_at: Instant::now(),
            post_tab: 0,
            games_menu: false,
            servers_list: None,
            logged_game: Mutex::new(None),
            window_mode: None,
            work_area: None,
            // Once per run, not once per window.
            debug_actions: {
                static USED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
                std::env::var("HOYOMI_DEBUG_ACTION")
                    .ok()
                    .filter(|_| !USED.swap(true, std::sync::atomic::Ordering::Relaxed))
                    .map(|all| all.split(";;").map(str::to_string).collect())
                    .unwrap_or_default()
            },
            debug_at: None,
        })
    }

    fn t(&self, zh: &'static str, en: &'static str) -> &'static str {
        i18n::tr(self.lang, zh, en)
    }

    /// The server of a game to show: see `Settings::pick_server`.
    fn server_of(&self, game: &GameGroup) -> Option<Arc<GameEntry>> {
        let standings = self.shared.standings(game.servers.iter().map(|e| e.game.id.as_str()));
        let servers: Vec<settings::Server<'_>> = game
            .servers
            .iter()
            .zip(standings)
            .map(|(e, standing)| settings::Server {
                id: &e.game.id,
                region: e.region(),
                official: !e.source.bilibili(),
                installed: standing == Standing::Installed,
                started: standing == Standing::Begun,
                unreachable: standing == Standing::Unreachable,
            })
            .collect();
        let at = self.shared.settings.lock().pick_server(&game.key, &servers)?;
        game.servers.get(at).cloned()
    }

    /// The games on the rail, each on the server it is shown on: every game
    /// but the ones taken off the rail with the grid button. Never none:
    /// settings that hide them all are not followed.
    fn rail_games(&self, catalog: &Catalog) -> Vec<Arc<GameEntry>> {
        let hidden: Vec<bool> = {
            let mut s = self.shared.settings.lock();
            // What an older version kept by the id a game has on one server.
            let ids = catalog.games.iter().flat_map(|g| g.servers.iter().map(|e| (e.game.id.as_str(), g.key.as_str())));
            if s.adopt_ids(ids) {
                s.save();
            }
            catalog.games.iter().map(|g| s.is_hidden(&g.key)).collect()
        };
        let all = !hidden.contains(&false);
        catalog
            .games
            .iter()
            .zip(hidden)
            .filter(|(_, hidden)| all || !hidden)
            .filter_map(|(g, _)| self.server_of(g))
            .collect()
    }

    /// The game to show, of those on the rail.
    fn pick_entry(&self, rail: &[Arc<GameEntry>]) -> Option<Arc<GameEntry>> {
        let at = self.shared.settings.lock().pick_game(rail.iter().map(|e| e.key()))?;
        let entry = rail.get(at)?;
        // Which server of a game is shown decides what its button does.
        let mut logged = self.logged_game.lock();
        if logged.as_deref() != Some(entry.game.id.as_str()) {
            let state = match self.shared.standings(std::iter::once(entry.game.id.as_str())).first() {
                Some(Standing::Installed) => "installed",
                Some(Standing::Begun) => "install unfinished",
                Some(Standing::Unreachable) => "folder cannot be reached",
                Some(Standing::Absent) | None => "not installed",
            };
            crate::note!("showing {} on {} ({}): {}", entry.key(), entry.source.key(), entry.game.id, state);
            *logged = Some(entry.game.id.clone());
        }
        Some(entry.clone())
    }

    fn select_game(&mut self, key: &str) {
        let mut s = self.shared.settings.lock();
        s.select_game(key);
        s.save();
    }

    /// What a click on the tile of `game` does: its home page is shown. A
    /// mark for a task that has ended leads to what it is about: where the
    /// task is on another server than the one the game is shown on, that
    /// server is shown. Its page is the one that says what happened, and
    /// the mark goes only when that page has been seen. A task still at
    /// work does not take the click: whoever plays on one server while
    /// another downloads is not to be led away from theirs every time.
    fn open_tile(&mut self, game: &GameEntry, mark: Option<&Marked>) {
        let ended = mark.filter(|(_, _, mark, _)| matches!(mark, TileMark::Failed | TileMark::Finished));
        match ended.map(|(id, ..)| id).filter(|id| **id != game.game.id) {
            Some(id) => self.shared.show_game(game.key(), id),
            None => self.select_game(game.key()),
        }
        self.page = Page::Home;
    }

    /// Show a game on this one of its servers from now on.
    fn select_server(&mut self, server: &GameEntry) {
        let mut s = self.shared.settings.lock();
        s.select_server(server.key(), &server.game.id, server.region());
        s.save();
    }

    /// Whether the window is kept at the size chosen in the settings.
    fn window_locked(&self) -> bool {
        self.window_mode.is_some_and(|(locked, _)| locked)
    }

    /// Make the window what the settings say: locked to one of the sizes,
    /// or free to be resized by its edges. Does nothing while the two agree.
    fn fit_window(&mut self, ctx: &egui::Context) {
        use egui::ViewportCommand as Command;
        let want = {
            let s = self.shared.settings.lock();
            (s.lock_window_size, s.window_size)
        };
        let (maximized, minimized) = ctx.input(|i| (i.viewport().maximized == Some(true), i.viewport().minimized == Some(true)));
        let now = ctx.screen_rect().size();
        if self.window_mode == Some(want) {
            // A free window is found again at the size it was left at.
            if !want.0 && !maximized && !minimized {
                let mut s = self.shared.settings.lock();
                if s.window_free_size.is_none_or(|[w, h]| (w - now.x).abs() > 0.5 || (h - now.y).abs() > 0.5) {
                    s.window_free_size = Some([now.x, now.y]);
                    drop(s);
                    self.shared.settings_changed();
                }
            }
            return;
        }
        self.window_mode = Some(want);
        let (locked, size) = want;
        // Never larger than the screen has room for: a locked window that
        // reaches past the edge cannot be made to fit by hand.
        let target = if locked {
            Some(Vec2::from(size.within(self.work_area)))
        } else {
            self.work_area.map(|[w, h]| now.min(egui::vec2(w, h))).filter(|fit| *fit != now)
        };
        if let Some(target) = target {
            if maximized && locked {
                ctx.send_viewport_cmd(Command::Maximized(false));
            }
            // A window that has just been made usually has the size already.
            if (now - target).abs().max_elem() > 1.0 && !(maximized && !locked) {
                ctx.send_viewport_cmd(Command::InnerSize(target));
            }
        }
        // Without these Windows would still resize or maximize a locked
        // window that is dragged to an edge of the screen.
        ctx.send_viewport_cmd(Command::Resizable(!locked));
        ctx.send_viewport_cmd(Command::EnableButtons {
            close: true,
            minimized: true,
            maximize: !locked,
        });
    }

    fn reload_catalogs(&mut self) {
        self.shared.forget_catalogs();
        self.tex.clear();
    }

    // ------------------------------------------------------------ background

    fn stop_video(&mut self, gfx: &mut Gfx) {
        if let Some(mut video) = self.video.take() {
            video.stop(gfx);
        }
    }

    /// Another game is about to be shown. Its wallpaper takes a moment to
    /// be read and unpacked, longer when it has to be downloaded first; the
    /// one on show stays until then rather than a dark window (see
    /// `paint_background`). One picture is kept, the one that was drawn:
    /// the frame the video stopped at, or the still.
    ///
    /// A video that is the wallpaper of the game shown `next` as well (the
    /// same game on another server, as a rule) goes on playing: ended and
    /// begun anew, it would be fetched and decoded again from its first
    /// frame, beside the frame held from the first time.
    fn hold_wallpaper(&mut self, gfx: &mut Gfx, next: Option<&GameEntry>) {
        let goes_on = self.video.as_ref().is_some_and(|v| next.is_some_and(|e| v.url == e.video));
        let frame = match goes_on {
            // Its picture is the wallpaper of both: nothing to hold.
            true if self.video.as_ref().is_some_and(|v| v.texture().is_some()) => return,
            // Not a frame of it yet: what was drawn is the still.
            true => None,
            false => self.video.take().and_then(|video| video.into_frame()),
        };
        let on_show = match (frame, self.last_still.take()) {
            (Some((id, size)), _) => Some(Backdrop::Frame(id, size)),
            (None, Some(still)) => Some(Backdrop::Still(still)),
            (None, None) => None,
        };
        match on_show {
            Some(backdrop) => {
                self.drop_held(gfx);
                self.held = Some((backdrop, Instant::now()));
            }
            // Nothing of the game that is left was drawn yet (the games
            // are being clicked through): what is on show is the picture
            // held from before, and it stays for this game in turn.
            None => {
                if let Some((_, since)) = self.held.as_mut() {
                    *since = Instant::now();
                }
            }
        }
    }

    /// Let go of the wallpaper kept from the game shown before.
    fn drop_held(&mut self, gfx: &mut Gfx) {
        if let Some((Backdrop::Frame(id, _), _)) = self.held.take() {
            gfx.free_texture(id);
        }
    }

    /// What the top bar's update button does: the launcher's settings, at
    /// the update.
    fn open_update(&mut self) {
        self.page = Page::Settings;
        self.to_update = true;
    }

    fn paint_background(&mut self, ctx: &egui::Context, gfx: &mut Gfx, entry: Option<&Arc<GameEntry>>) {
        self.video_obstacle = video::obstacle(gfx);
        let rect = ctx.screen_rect();
        let painter = ctx.layer_painter(egui::LayerId::background());
        painter.rect_filled(rect, 0.0, Color32::from_rgb(14, 16, 22));
        if let Some(e) = entry {
            // Decode the wallpaper no larger than the window needs (saves a lot of memory).
            let px = rect.width() * ctx.pixels_per_point();
            let max_dim = [1280u32, 1920, 2560, 3840]
                .into_iter()
                .find(|w| *w as f32 >= px)
                .unwrap_or(3840);
            // The video plays on the home page only, and not while a game
            // runs: that is when the processor and graphics card are wanted elsewhere.
            // And only where the PC can play it: see `video::obstacle`.
            let play = self.page == Page::Home
                && !e.video.is_empty()
                && self.shared.settings.lock().video_background
                && self.shared.running.lock().is_empty()
                && self.video_obstacle.is_none();
            if !play {
                self.stop_video(gfx);
            } else if !self.video.as_ref().is_some_and(|v| v.url == e.video && v.max_w == max_dim) {
                self.stop_video(gfx);
                crate::note!("the video wallpaper of {} begins", e.game.id);
                self.video = Some(video::Player::start(&self.shared, gfx, &e.video, max_dim));
            }
            // The frames themselves are put in place between layouts: see `animate`.
            let moving = self.video.as_ref().and_then(|v| v.texture());
            // The still picture until the first video frame is there (and
            // whenever there is no video, or it cannot be played).
            let still = match moving {
                Some(_) => None,
                None => self.tex.get(&self.shared, &e.background, max_dim),
            };
            let own = moving.or(still.as_ref().map(|t| (t.id(), t.size_vec2())));
            self.last_still = still;
            // Until this game's wallpaper is there, the one of the game
            // shown before stays. Not for long, and not when this one's
            // cannot be had: one game's picture is not left under another.
            if let Some((_, since)) = &self.held {
                let waited = since.elapsed();
                if own.is_some() || waited >= HOLD || self.tex.failed(&e.background) {
                    if own.is_none() {
                        crate::note!("no wallpaper for {} after {} ms: the one before was taken down", e.game.id, waited.as_millis());
                    }
                    self.drop_held(gfx);
                } else {
                    ctx.request_repaint_after(HOLD - waited);
                }
            }
            let held = self.held.as_ref().map(|(backdrop, _)| match backdrop {
                Backdrop::Still(t) => (t.id(), t.size_vec2()),
                Backdrop::Frame(id, size) => (*id, *size),
            });
            if let Some((id, size)) = own.or(held) {
                painter.image(id, rect, cover_uv(size, rect), Color32::WHITE);
            }
            if self.page == Page::Home {
                if let Some(t) = self.tex.get(&self.shared, &e.theme, max_dim) {
                    painter.image(t.id(), rect, cover_uv(t.size_vec2(), rect), Color32::WHITE);
                }
            }
        } else {
            self.stop_video(gfx);
            self.drop_held(gfx);
            self.last_still = None;
        }
        // Darken the bottom so the cards and text stay readable.
        let top = rect.bottom() - 300.0;
        let mut mesh = egui::Mesh::default();
        let clear = Color32::from_black_alpha(0);
        let dark = Color32::from_black_alpha(175);
        mesh.colored_vertex(egui::pos2(rect.left(), top), clear);
        mesh.colored_vertex(egui::pos2(rect.right(), top), clear);
        mesh.colored_vertex(egui::pos2(rect.left(), rect.bottom()), dark);
        mesh.colored_vertex(egui::pos2(rect.right(), rect.bottom()), dark);
        mesh.add_triangle(0, 1, 2);
        mesh.add_triangle(2, 1, 3);
        painter.add(egui::Shape::mesh(mesh));
    }

    // ------------------------------------------------------------ navigation

    fn nav(&mut self, ctx: &egui::Context, catalog: Option<&Arc<Catalog>>, games: &[Arc<GameEntry>], current: Option<&Arc<GameEntry>>) {
        let frame = egui::Frame::new()
            .fill(Color32::from_rgba_unmultiplied(13, 17, 26, 246))
            .inner_margin(Margin::symmetric(8, 12));
        egui::SidePanel::left("nav")
            .exact_width(NAV_W)
            .resizable(false)
            .show_separator_line(false)
            .frame(frame)
            .show(ctx, |ui| {
                // The tile clicked, and its mark.
                let mut pick: Option<(Arc<GameEntry>, Option<Marked>)> = None;
                // The tasks there are, for the marks on the tiles.
                let tasks: Vec<Arc<GameTask>> = self.shared.tasks.lock().values().cloned().collect();
                let lang = self.lang;
                // Keep the page controls reachable even with a long game list:
                // the settings button at the bottom, the grid button above it.
                let button = 44.0;
                let footer = button * 2.0 + 10.0;
                let rail_height = (ui.available_height() - footer - 20.0).max(0.0);
                // Start on whole tiles, distributing the spare space between them.
                let slots = ((rail_height + 8.0) / 60.0).floor().max(2.0);
                let tile_gap = ((rail_height - slots * 52.0) / (slots - 1.0)).clamp(8.0, 18.0);
                egui::ScrollArea::vertical()
                    .id_salt("games")
                    .max_height(rail_height)
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        ui.vertical_centered(|ui| {
                            ui.spacing_mut().item_spacing.y = tile_gap;
                            {
                                for g in games {
                                    // The launcher's own settings belong to no game.
                                    let selected = self.page != Page::Settings
                                        && current.is_some_and(|c| c.game.id == g.game.id);
                                    let size = Vec2::splat(52.0);
                                    let (rect, resp) = ui.allocate_exact_size(size, Sense::click());
                                    let mark = if tasks.is_empty() { None } else { mark_of(&tasks, catalog.map(|c| c.as_ref()), g, lang) };
                                    let resp = match &mark {
                                        Some((_, kind, mark, server)) => {
                                            resp.on_hover_text(tile_hover(&g.game.display.name, server.as_deref(), &mark_text(lang, *kind, *mark)))
                                        }
                                        None => resp.on_hover_text(&g.game.display.name),
                                    }
                                    .on_hover_cursor(HAND);
                                    if let Some(t) = self.tex.get(&self.shared, &g.game.display.icon.url, 128)
                                    {
                                        egui::Image::new(&t)
                                            .corner_radius(CornerRadius::same(12))
                                            .paint_at(ui, rect.shrink(2.0));
                                    } else {
                                        ui.painter().rect_filled(rect.shrink(2.0), 12.0, PANEL);
                                        if let Some(initial) = g.game.display.name.chars().next() {
                                            ui.painter().text(
                                                rect.center(),
                                                Align2::CENTER_CENTER,
                                                initial,
                                                FontId::proportional(20.0),
                                                MUTED,
                                            );
                                        }
                                    }
                                    if selected {
                                        ui.painter().rect_stroke(
                                            rect,
                                            CornerRadius::same(13),
                                            Stroke::new(2.0_f32, ACCENT),
                                            egui::StrokeKind::Inside,
                                        );
                                    } else if resp.hovered() {
                                        ui.painter().rect_stroke(
                                            rect,
                                            CornerRadius::same(13),
                                            Stroke::new(1.5_f32, Color32::from_white_alpha(120)),
                                            egui::StrokeKind::Inside,
                                        );
                                    }
                                    if let Some((_, _, mark, _)) = &mark {
                                        paint_tile_mark(ui.painter(), rect, *mark);
                                    }
                                    if resp.clicked() {
                                        pick = Some((g.clone(), mark));
                                    }
                                }
                            }
                        })
                    });
                if let Some((game, mark)) = pick {
                    self.open_tile(&game, mark.as_ref());
                }

                ui.with_layout(Layout::bottom_up(Align::Center), |ui| {
                    ui.spacing_mut().item_spacing.y = 10.0;
                    let on = self.page == Page::Settings;
                    if icon_button(ui, Icon::Gear, button, 12, on)
                        .on_hover_text(self.t("启动器设置", "Launcher settings"))
                        .clicked()
                    {
                        self.page = if on { Page::Home } else { Page::Settings };
                    }
                    // Above it: which games are on the rail.
                    if let Some(cat) = catalog {
                        let mut grid = icon_button(ui, Icon::Grid, button, 12, self.games_menu);
                        if !self.games_menu {
                            grid = grid.on_hover_text(self.t("选择显示的游戏", "Choose games to show"));
                        }
                        let toggled = grid.clicked();
                        if toggled {
                            self.games_menu = !self.games_menu;
                        }
                        if self.games_menu {
                            let at = egui::pos2(NAV_W + 8.0, grid.rect.center().y);
                            self.games_list(ctx, cat, at, toggled);
                        }
                    }
                });
            });
    }

    /// The list behind the grid button: every game, ticked
    /// while it is on the rail. It opens beside the button, `at` being the
    /// middle of its left edge. `opened` says the click that opened it
    /// happened in this very frame.
    fn games_list(&mut self, ctx: &egui::Context, catalog: &Catalog, at: egui::Pos2, opened: bool) {
        let mut shown: Vec<bool> = {
            let s = self.shared.settings.lock();
            catalog.games.iter().map(|g| !s.is_hidden(&g.key)).collect()
        };
        // Each as the server it is shown on names and pictures it.
        let faces: Vec<Option<Arc<GameEntry>>> = catalog.games.iter().map(|g| self.server_of(g)).collect();
        // All hidden is shown as none hidden, which is what the rail does.
        let stale = !shown.contains(&true);
        if stale {
            shown.fill(true);
        }
        let count = shown.iter().filter(|on| **on).count();
        let title = self.t("显示的游戏", "Games shown");
        let keep = self.t("至少显示一个游戏", "At least one game is always shown");
        let mut flip: Option<(String, bool)> = None;
        let area = egui::Area::new(egui::Id::new("games_list"))
            .order(egui::Order::Foreground)
            .pivot(Align2::LEFT_CENTER)
            .fixed_pos(at)
            .constrain_to(ctx.screen_rect().shrink(8.0))
            .show(ctx, |ui| {
                // Opaque: it lies over the news, whose text would show through.
                let frame = card().fill(Color32::from_rgb(18, 22, 33)).inner_margin(Margin::same(10));
                frame.show(ui, |ui| {
                    ui.spacing_mut().item_spacing.y = 2.0;
                    ui.horizontal(|ui| {
                        ui.add_space(8.0);
                        ui.label(RichText::new(title).size(13.0).color(MUTED));
                    });
                    ui.add_space(4.0);
                    for ((group, face), on) in catalog.games.iter().zip(&faces).zip(shown.iter().copied()) {
                        let Some(g) = face else { continue };
                        // The last game on the rail stays there.
                        let locked = on && count == 1;
                        let (rect, resp) = ui.allocate_exact_size(egui::vec2(264.0, 44.0), Sense::click());
                        let resp = if locked {
                            resp.on_hover_text(keep)
                        } else {
                            resp.on_hover_cursor(HAND)
                        };
                        if resp.hovered() && !locked {
                            ui.painter().rect_filled(rect, 8.0, Color32::from_white_alpha(16));
                        }
                        let icon = egui::Rect::from_center_size(
                            egui::pos2(rect.left() + 24.0, rect.center().y),
                            Vec2::splat(32.0),
                        );
                        let tick = egui::Rect::from_center_size(
                            egui::pos2(rect.right() - 20.0, rect.center().y),
                            Vec2::splat(20.0),
                        );
                        // The same picture the rail uses, dimmed for a game that is off it.
                        if let Some(t) = self.tex.get(&self.shared, &g.game.display.icon.url, 128) {
                            egui::Image::new(&t)
                                .corner_radius(CornerRadius::same(8))
                                .tint(if on { Color32::WHITE } else { Color32::from_gray(110) })
                                .paint_at(ui, icon);
                        } else {
                            ui.painter().rect_filled(icon, 8.0, PANEL);
                        }
                        let name = egui::Rect::from_min_max(
                            egui::pos2(icon.right() + 10.0, rect.top()),
                            egui::pos2(tick.left() - 8.0, rect.bottom()),
                        );
                        ui.painter().with_clip_rect(name).text(
                            name.left_center(),
                            Align2::LEFT_CENTER,
                            &g.game.display.name,
                            FontId::proportional(15.0),
                            if on { Color32::from_gray(236) } else { MUTED },
                        );
                        if on {
                            let fill = if locked { ACCENT.gamma_multiply(0.45) } else { ACCENT };
                            ui.painter().rect_filled(tick, 5.0, fill);
                            let c = tick.center();
                            ui.painter().add(egui::Shape::line(
                                vec![
                                    c + egui::vec2(-5.0, 0.5),
                                    c + egui::vec2(-1.5, 4.0),
                                    c + egui::vec2(5.0, -3.5),
                                ],
                                Stroke::new(2.0_f32, Color32::BLACK),
                            ));
                        } else {
                            ui.painter().rect_stroke(
                                tick,
                                CornerRadius::same(5),
                                Stroke::new(1.5_f32, Color32::from_white_alpha(110)),
                                egui::StrokeKind::Inside,
                            );
                        }
                        if resp.clicked() && !locked {
                            flip = Some((group.key.clone(), !on));
                        }
                    }
                });
            });
        if let Some((key, show)) = flip {
            let mut s = self.shared.settings.lock();
            s.set_game_shown(catalog.games.iter().map(|g| g.key.as_str()), &key, show);
            s.save();
        }
        let escape = ctx.input(|i| i.key_pressed(egui::Key::Escape));
        if escape || (!opened && area.response.clicked_elsewhere()) {
            self.games_menu = false;
        }
    }

    fn top_bar(&mut self, ctx: &egui::Context, catalog: Option<&Catalog>, current: Option<&Arc<GameEntry>>) {
        let frame = egui::Frame::new()
            .fill(Color32::from_rgba_unmultiplied(16, 20, 31, 224))
            .inner_margin(Margin::symmetric(18, 9));
        egui::TopBottomPanel::top("top")
            .show_separator_line(false)
            .frame(frame)
            .show(ctx, |ui| {
                // The bar doubles as the title bar: drag it to move the window.
                // Declared first, so the controls on it still get their clicks.
                let bar = ui.max_rect().expand2(egui::vec2(18.0, 9.0));
                let drag = ui.interact(bar, ui.id().with("move_window"), Sense::click_and_drag());
                if drag.drag_started_by(egui::PointerButton::Primary) {
                    ctx.send_viewport_cmd(egui::ViewportCommand::StartDrag);
                }
                ui.horizontal(|ui| {
                    ui.label(RichText::new("hoyoMI").strong().size(17.0).color(ACCENT));
                    ui.label(
                        RichText::new("Launcher")
                            .size(15.0)
                            .color(Color32::from_gray(200)),
                    );
                    ui.separator();
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        // Closing goes through the usual path, so "hide to
                        // tray" applies to this button too.
                        if icon_button(ui, Icon::Close, 34.0, 8, false)
                            .on_hover_text(self.t("关闭", "Close"))
                            .clicked()
                        {
                            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                        }
                        if icon_button(ui, Icon::Minimize, 34.0, 8, false)
                            .on_hover_text(self.t("最小化", "Minimize"))
                            .clicked()
                        {
                            ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(true));
                        }
                        // Combined speed of every running download.
                        let total: u64 = self
                            .shared
                            .tasks
                            .lock()
                            .values()
                            .filter(|t| t.phase() == Phase::Downloading)
                            .map(|t| t.progress.speed.load(Ordering::Relaxed))
                            .sum();
                        if total > 0 {
                            ui.add_space(10.0);
                            ui.label(
                                RichText::new(format!("↓ {}", fmt_speed(total)))
                                    .color(ACCENT_DIM)
                                    .monospace(),
                            );
                        }
                        // A newer launcher, and how far its download has got
                        // once it has been asked for.
                        let newer = match &*self.shared.update.lock() {
                            update::State::Available(r) => Some(r.version.clone()),
                            update::State::Downloading(r, fraction) => Some(format!("{} · {:.0}%", r.version, fraction * 100.0)),
                            _ => None,
                        };
                        if let Some(v) = newer {
                            ui.add_space(10.0);
                            let text = format!("{} {}", self.t("新版本", "Update"), v);
                            if ui
                                .add(egui::Button::new(RichText::new(text).small().color(ACCENT)))
                                .on_hover_text(self.t("打开启动器设置里的更新", "Open the update in the launcher settings"))
                                .clicked()
                            {
                                self.open_update();
                            }
                        }
                        if let Some(e) = current {
                            // The servers the game shown can be played on,
                            // where it has more than one. Not on the
                            // launcher's own settings, which are no game's.
                            let servers = catalog
                                .and_then(|c| c.games.iter().find(|g| g.key == e.key()))
                                .map(|g| g.servers.as_slice())
                                .filter(|s| s.len() > 1 && self.page != Page::Settings)
                                .unwrap_or_default();
                            let mut chosen: Option<Arc<GameEntry>> = None;
                            ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                                let box_width = 168.0;
                                let room = ui.available_width() - if servers.is_empty() { 0.0 } else { box_width + 30.0 };
                                ui.scope(|ui| {
                                    ui.set_max_width(room.max(40.0));
                                    ui.add(
                                        egui::Label::new(RichText::new(&e.game.display.name).size(16.0).strong())
                                            .truncate(),
                                    );
                                });
                                if servers.is_empty() {
                                    return;
                                }
                                ui.add_space(6.0);
                                let standings = self.shared.standings(servers.iter().map(|s| s.game.id.as_str()));
                                let lang = self.lang;
                                if self.servers_list.as_deref() == Some(e.game.id.as_str()) {
                                    let list = ui.make_persistent_id(egui::Id::new("server")).with("popup");
                                    ui.memory_mut(|m| m.open_popup(list));
                                }
                                egui::ComboBox::from_id_salt("server")
                                    .width(box_width)
                                    // All of a game's servers at once: no game has many.
                                    .height(360.0)
                                    .selected_text(e.server_name(lang))
                                    .show_ui(ui, |ui| {
                                        for (s, standing) in servers.iter().zip(standings) {
                                            let mut name = s.server_name(lang);
                                            let note = match standing {
                                                Standing::Installed => Some(i18n::tr(lang, "已安装", "Installed")),
                                                Standing::Begun => Some(i18n::tr(lang, "未装完", "Unfinished")),
                                                Standing::Unreachable => Some(i18n::tr(lang, "文件夹无法访问", "Folder unreachable")),
                                                Standing::Absent => None,
                                            };
                                            if let Some(note) = note {
                                                name = format!("{}  ·  {}", name, note);
                                            }
                                            let on = s.game.id == e.game.id;
                                            if ui.selectable_label(on, name).on_hover_cursor(HAND).clicked() && !on {
                                                chosen = Some(s.clone());
                                            }
                                        }
                                    })
                                    .response
                                    .on_hover_cursor(HAND)
                                    .on_hover_text(self.t("选择区服", "Choose a server"));
                            });
                            if let Some(server) = chosen {
                                self.select_server(&server);
                            }
                        }
                    });
                });
            });
    }

    fn toast(&mut self, ctx: &egui::Context) {
        let msg = {
            let mut t = self.shared.toast.lock();
            match t.as_mut() {
                // Long enough to be read: more for more text.
                Some((m, Some(since))) if since.elapsed() > Duration::from_secs_f32((4.0 + m.chars().count() as f32 / 18.0).min(15.0)) => {
                    *t = None;
                    None
                }
                Some((m, since)) => {
                    since.get_or_insert_with(Instant::now);
                    Some(m.clone())
                }
                None => None,
            }
        };
        if let Some(msg) = msg {
            egui::Area::new(egui::Id::new("toast"))
                .order(egui::Order::Tooltip)
                .anchor(Align2::CENTER_TOP, egui::vec2(0.0, 56.0))
                .show(ctx, |ui| {
                    egui::Frame::new()
                        .fill(Color32::from_rgba_unmultiplied(30, 34, 46, 240))
                        .corner_radius(CornerRadius::same(10))
                        .inner_margin(Margin::symmetric(16, 10))
                        .stroke(Stroke::new(1.0_f32, Color32::from_white_alpha(40)))
                        .show(ui, |ui| {
                            // All of it, on as many lines as it takes: the end
                            // of an error message is where the reason is.
                            ui.set_max_width((ctx.screen_rect().width() - 160.0).min(640.0));
                            ui.add(egui::Label::new(msg).wrap());
                        });
                });
            ctx.request_repaint_after(Duration::from_millis(500));
        }
    }
}

impl shell::App for LauncherApp {
    fn closing(&mut self) -> shell::Closing {
        // What `update` does with a close request, for a window that is
        // minimized and so not laid out.
        if self.shared.settings.lock().close_to_tray {
            self.tray.went_away();
            shell::Closing::Hide
        } else {
            shell::Closing::Close
        }
    }

    fn rest(&mut self, gfx: &mut Gfx) {
        // The video starts again with the next layout, when the window is back.
        self.stop_video(gfx);
        self.drop_held(gfx);
        // Nothing is laid out until then, and nobody would see it: what
        // comes up meanwhile is told by the tray icon.
        self.shared.set_away(true);
    }

    fn animate(&mut self, gfx: &mut Gfx, now: Instant) -> shell::Animation {
        match self.video.as_mut() {
            // Behind other windows the picture stands still and nothing is
            // decoded; the layout that follows the window's return to the
            // front sets it going again.
            Some(video) if self.focused => video.advance(gfx, now),
            _ => shell::Animation::default(),
        }
    }

    fn update(&mut self, ctx: &egui::Context, frame: &mut shell::Frame<'_>) {
        let shared = self.shared.clone();
        {
            // HOYOMI_DEBUG_ACTION=hide does what the close button does, once
            // (UI testing): behind the tray icon, or exit, as the settings say.
            if self.debug_actions.front().map(String::as_str) == Some("hide") {
                self.debug_actions.pop_front();
                ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            }
            let closing = ctx.input(|i| i.viewport().close_requested());
            if closing && shared.settings.lock().close_to_tray {
                // Behind the tray icon the launcher has no window at all:
                // this interface, its pictures and the graphics device go,
                // and are made again when the window is asked back.
                ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
                self.tray.went_away();
                frame.hide();
                return;
            }
        }
        // Laid out, so there to be looked at (again, after being minimized).
        shared.set_away(false);
        // A notification was clicked: at what it was about.
        match shared.wanted.lock().take() {
            Some(app::Wanted::Home) => self.page = Page::Home,
            Some(app::Wanted::Update) => self.open_update(),
            None => {}
        }
        // HOYOMI_DEBUG_FOCUSED=1: as if the launcher were the window being
        // worked in, so that its video plays in a test that must not take
        // the keyboard from whoever is at the PC.
        static AS_IF: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        let as_if = *AS_IF.get_or_init(|| std::env::var_os("HOYOMI_DEBUG_FOCUSED").is_some());
        let focused = as_if || ctx.input(|i| i.viewport().focused).unwrap_or(true);
        let came_to_front = focused && !self.focused;
        self.focused = focused;
        self.tex.poll(ctx);
        self.titles.poll();
        {
            let s = shared.settings.lock();
            self.lang = s.language;
        }
        // HOYOMI_DEBUG_WORK_AREA=<w>x<h> stands in for a smaller screen (UI testing).
        static PRETEND: std::sync::OnceLock<Option<[f32; 2]>> = std::sync::OnceLock::new();
        let pretend = PRETEND.get_or_init(|| {
            let value = std::env::var("HOYOMI_DEBUG_WORK_AREA").ok()?;
            let (w, h) = value.split_once('x')?;
            Some([w.parse().ok()?, h.parse().ok()?])
        });
        self.work_area = pretend.or(frame.work_area);
        self.fit_window(ctx);
        if shared.flush_settings(false) {
            ctx.request_repaint_after(Duration::from_millis(250));
        }
        let state = shared.catalog.lock().clone();
        match state {
            None => shared.load_catalogs(self.lang),
            // Asked again once it has aged; see `Shared::refresh_catalogs`.
            Some(CatalogState::Ready(_)) => shared.refresh_catalogs(self.lang),
            Some(_) => {}
        }
        shared.check_update_if_due();
        let catalog = match &state {
            Some(CatalogState::Ready(c)) => Some(c.clone()),
            _ => None,
        };
        let rail = catalog.as_ref().map(|c| self.rail_games(c)).unwrap_or_default();
        let entry = self.pick_entry(&rail);
        // The folder of the game shown is looked at again when the window
        // is made anew (back from the tray icon), each time it comes to
        // the front, and when another game or server comes on show in
        // place of the one before: a drive may have been plugged in or
        // taken away since that one was last looked at. Behind the
        // interface, which goes on with what it knew meanwhile. A look
        // that has to wait for another to end is asked for again with the
        // next layout.
        let cur = entry.as_ref().map(|e| e.game.id.clone());
        let switched = cur != self.shown_game;
        // Not the first game to be shown: its folder was read with the games.
        let another = switched && self.shown_game.is_some();
        if let Some(e) = entry.as_ref().filter(|_| came_to_front || another || !self.rechecked) {
            self.rechecked = shared.recheck_install(e, false);
        }

        // Switching game drops the previous game's textures to keep memory
        // low: all but the wallpaper on show, which stays until the next
        // game's is there.
        if switched {
            self.hold_wallpaper(frame.gfx, entry.as_deref());
            self.tex.clear_large();
            self.banner_drawn = None;
            self.shown_game = cur;
            self.banner_idx = 0;
            self.banner_at = Instant::now();
            self.post_tab = 0;
        }

        // HOYOMI_DEBUG_ACTION=repair|update starts that task once for the selected
        // game (used for UI testing without driving the mouse).
        // Several, with ;; between them, are carried out one after the
        // other, and after=<seconds>:<action> waits that long with its own.
        let later = self.debug_actions.front().and_then(|a| a.strip_prefix("after=")).and_then(|a| a.split_once(':'));
        if let Some((wait, later)) = later.map(|(wait, later)| (wait.parse().unwrap_or(0.0), later.to_string())) {
            self.debug_at = Some(Instant::now() + Duration::from_secs_f32(wait));
            self.debug_actions[0] = later;
        }
        let wait = self.debug_at.map(|at| at.saturating_duration_since(Instant::now())).filter(|left| !left.is_zero());
        if let (Some(left), false) = (wait, self.debug_actions.is_empty()) {
            ctx.request_repaint_after(left);
        }
        let action = self.debug_actions.front().cloned().filter(|_| wait.is_none());
        if let (Some(e), Some(action)) = (entry.as_ref(), action.as_deref()) {
            let kind = match action {
                "install" => {
                    self.open_install_dialog(e);
                    None
                }
                "move" => {
                    if let Some(i) = shared.installs.lock().get(&e.game.id) {
                        self.move_dialog = Some((e.clone(), i.path.to_string_lossy().to_string()));
                    }
                    None
                }
                "games" => {
                    self.games_menu = true;
                    None
                }
                // The dialogs of an unfinished install: giving it up, and
                // going on with it while the game is installed elsewhere.
                "discard" => {
                    self.confirm_uninstall = Some(e.clone());
                    None
                }
                "resume" => {
                    if let Some((other, _)) = shared.installed_elsewhere(e).first() {
                        self.confirm_resume = Some((e.clone(), TaskKind::Install, other.server_name(self.lang)));
                    }
                    None
                }
                // What the buttons of a game whose folder cannot be reached
                // do: look again, and let go of the folder.
                "retry" => {
                    shared.recheck_install(e, true);
                    None
                }
                "forget" => {
                    shared.forget_folder(e);
                    None
                }
                // What the Dismiss button of a failed task does, and the
                // Cancel button of one at work.
                "dismiss" => {
                    shared.dismiss_task(&e.game.id);
                    None
                }
                "cancel" => {
                    if let Some(task) = shared.active_task(&e.game.id) {
                        task.cancel();
                    }
                    None
                }
                // What the main button does with an installed game.
                "play" => {
                    shared.launch(e);
                    None
                }
                // What "Update to ... and restart" in the settings does,
                // once a newer launcher has been found.
                "update-now" => {
                    shared.install_update();
                    None
                }
                // An install into the folder on record, as confirming the
                // install dialog begins one. Only ever with
                // HOYOMI_DEBUG_OFFLINE or a speed limit: it is a download.
                "install-now" => Some(TaskKind::Install),
                "repair" => Some(TaskKind::Repair),
                "update" => Some(TaskKind::Update),
                // window=free, or window=1600x900 and the like: as if that
                // had just been chosen in the settings (nothing is saved).
                other => {
                    // toast=<text>: a notice with that text.
                    if let Some(text) = other.strip_prefix("toast=") {
                        shared.toast(text);
                    }
                    // server=<game id>: as if that server had been chosen
                    // for its game, which is then the one shown. With
                    // :list after it, the list of servers is opened too.
                    if let Some(id) = other.strip_prefix("server=") {
                        let (id, list) = match id.strip_suffix(":list") {
                            Some(id) => (id, true),
                            None => (id, false),
                        };
                        self.servers_list = list.then(|| id.to_string());
                        let all = catalog.iter().flat_map(|c| c.games.iter().flat_map(|g| g.servers.iter()));
                        if let Some(server) = all.into_iter().find(|s| s.game.id == id).cloned() {
                            self.select_server(&server);
                            self.select_game(server.key());
                        }
                    }
                    // tile=<key>: what a click on the tile of that game on
                    // the rail does.
                    if let Some(game) = other.strip_prefix("tile=").and_then(|key| rail.iter().find(|g| g.key() == key)) {
                        let tasks: Vec<Arc<GameTask>> = shared.tasks.lock().values().cloned().collect();
                        let mark = mark_of(&tasks, catalog.as_deref(), game, self.lang);
                        self.open_tile(game, mark.as_ref());
                    }
                    // install-here=<folder>: what confirming the install
                    // dialog with that folder in it does. Only ever with
                    // HOYOMI_DEBUG_OFFLINE or a speed limit: it is a download.
                    if let Some(folder) = other.strip_prefix("install-here=") {
                        self.open_install_dialog(e);
                        if let Some(mut dialog) = self.install_dialog.take() {
                            dialog.path = folder.to_string();
                            self.confirm_install(dialog);
                        }
                    }
                    // move=<folder>: the game is moved there, as the dialog
                    // that `move` opens would have it.
                    if let Some(to) = other.strip_prefix("move=") {
                        shared.move_game(e, PathBuf::from(to));
                    }
                    // tasks=<kind>:<state>[:<percent or cause>][@<game id>][=<version>],...
                    // puts tasks on show that do nothing, for the game shown
                    // or the one named: see `GameTask::pretend`. Nothing
                    // but stop when they are cancelled, as real ones do.
                    // Each works towards the version its game has on the
                    // server, as a real one would, or towards the one named.
                    if let Some(specs) = other.strip_prefix("tasks=") {
                        for spec in specs.split(',') {
                            let (spec, named) = match spec.split_once('=') {
                                Some((spec, version)) => (spec, Some(version)),
                                None => (spec, None),
                            };
                            let (spec, id) = spec.split_once('@').unwrap_or((spec, e.game.id.as_str()));
                            let version = |kind: TaskKind| {
                                let all = catalog.iter().flat_map(|c| c.games.iter().flat_map(|g| g.servers.iter()));
                                let branch = all.into_iter().find(|s| s.game.id == id).and_then(|s| s.branch.clone());
                                let listed = branch.and_then(|b| if kind == TaskKind::Preload { b.pre_download } else { b.main });
                                named.map(str::to_string).or(listed.map(|b| b.tag)).unwrap_or_default()
                            };
                            if let Some(task) = GameTask::pretend(spec, id.to_string(), version) {
                                shared.rt.spawn(task.clone().stop_when_cancelled());
                                shared.tasks.lock().insert(id.to_string(), task);
                            }
                        }
                    }
                    // page=home|game|settings: that page is opened, as
                    // HOYOMI_DEBUG_PAGE opens one at the start.
                    match other.strip_prefix("page=") {
                        Some("home") => self.page = Page::Home,
                        Some("game") => self.page = Page::Game,
                        Some("settings") => self.page = Page::Settings,
                        _ => {}
                    }
                    // banner=<n>: as if the dot of that banner, counted from
                    // 0, had been clicked.
                    if let Some(n) = other.strip_prefix("banner=").and_then(|n| n.parse().ok()) {
                        self.banner_idx = n;
                        self.banner_at = Instant::now();
                    }
                    // newer=<version>: as if that version of the launcher
                    // had been found. With :open after it, the top bar's
                    // button for it is clicked as well.
                    if let Some(found) = other.strip_prefix("newer=") {
                        let (version, open) = match found.strip_suffix(":open") {
                            Some(version) => (version, true),
                            None => (found, false),
                        };
                        *shared.update.lock() = update::State::Available(update::Release::pretend(version));
                        if open {
                            self.open_update();
                        }
                    }
                    if let Some(value) = other.strip_prefix("window=") {
                        let mut s = shared.settings.lock();
                        s.lock_window_size = value != "free";
                        let named = |w: &WindowSize| w.name().replace(" × ", "x") == value;
                        if let Some(size) = WindowSize::ALL.into_iter().find(named) {
                            s.window_size = size;
                        }
                        ctx.request_repaint();
                    }
                    None
                }
            };
            if let Some(kind) = kind {
                shared.start_task(e, kind);
            }
            self.debug_actions.pop_front();
            self.debug_at = None;
            if !self.debug_actions.is_empty() {
                ctx.request_repaint();
            }
        }

        // How the tasks that have ended did so is said on whatever page is
        // open; the home page of a task's game is where it is looked at.
        let home = entry.as_ref().filter(|_| self.page == Page::Home).map(|e| e.game.id.as_str());
        shared.acknowledge_tasks(home);
        // What this window shows of a new version is not told of again by
        // the tray icon when the window has gone.
        shared.seen(home);

        // In-game settings are read afresh each time the game page is opened:
        // the game may have changed them in the meantime.
        if self.page != Page::Game {
            self.gamecfg = None;
        }
        self.paint_background(ctx, frame.gfx, entry.as_ref());
        self.nav(ctx, catalog.as_ref(), &rail, entry.as_ref());
        self.top_bar(ctx, catalog.as_deref(), entry.as_ref());
        match self.page {
            Page::Home => self.home(ctx, state.as_ref(), entry.as_ref()),
            Page::Game => self.game_page(ctx, entry.as_ref()),
            Page::Settings => self.settings_page(ctx),
        }
        // Escape leaves a settings page, when nothing above it takes the key.
        let covered = self.install_dialog.is_some()
            || self.move_dialog.is_some()
            || self.confirm_uninstall.is_some()
            || self.confirm_resume.is_some()
            || self.confirm_self_uninstall
            || self.games_menu
            || ctx.memory(|m| m.any_popup_open() || m.focused().is_some());
        if self.page != Page::Home && !covered && ctx.input(|i| i.key_pressed(egui::Key::Escape)) {
            self.page = Page::Home;
        }
        self.dialogs(ctx);
        self.toast(ctx);
        if !self.window_locked() {
            window_resize(ctx);
        }

        // Repaint only as often as something on screen actually changes.
        let busy = shared.tasks.lock().values().any(|t| !t.phase().is_final());
        if busy {
            ctx.request_repaint_after(Duration::from_millis(250));
        } else if !shared.running.lock().is_empty() {
            ctx.request_repaint_after(Duration::from_secs(30));
        }
        // Otherwise nothing: whatever changes behind the interface asks for
        // a repaint itself, and an idle window is not laid out at all.
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_tile_shows_the_task_that_asks_for_the_user_first() {
        use TaskKind::*;
        // Whose task it is does not matter here: see the test after this one.
        let mark = |tasks: &[(TaskKind, Phase, bool, Option<f32>)]| tile_mark(tasks.iter().map(|t| ((), t.0, t.1, t.2, t.3))).map(|(_, kind, mark)| (kind, mark));
        assert_eq!(mark(&[]), None);
        assert_eq!(mark(&[(Install, Phase::Downloading, false, Some(0.4))]), Some((Install, TileMark::Working(Some(0.4)))));
        assert_eq!(mark(&[(Preload, Phase::Downloading, true, Some(0.4))]), Some((Preload, TileMark::Paused(Some(0.4)))));
        assert_eq!(mark(&[(Repair, Phase::Preparing, false, None)]), Some((Repair, TileMark::Working(None))));
        assert_eq!(mark(&[(Update, Phase::Finalizing, false, None)]), Some((Update, TileMark::Working(None))));
        assert_eq!(mark(&[(Update, Phase::Failed, false, None)]), Some((Update, TileMark::Failed)));
        assert_eq!(mark(&[(Move, Phase::Done, false, None)]), Some((Move, TileMark::Finished)));
        // One the user stopped is gone with the next layout: no mark for it.
        assert_eq!(mark(&[(Install, Phase::Cancelled, false, None)]), None);
        // Two servers of one game: a failure before work under way, that
        // before a paused one, and one that is finished last, in any order.
        let failed = (Update, Phase::Failed, false, None);
        let working = (Install, Phase::Scanning, false, Some(0.1));
        let paused = (Preload, Phase::Downloading, true, Some(0.9));
        let done = (Repair, Phase::Done, false, None);
        assert_eq!(mark(&[done, paused, working, failed]), Some((Update, TileMark::Failed)));
        assert_eq!(mark(&[failed, working, paused, done]), Some((Update, TileMark::Failed)));
        assert_eq!(mark(&[done, paused, working]), Some((Install, TileMark::Working(Some(0.1)))));
        assert_eq!(mark(&[paused, done]), Some((Preload, TileMark::Paused(Some(0.9)))));
        assert_eq!(mark(&[done, (Install, Phase::Cancelled, false, None)]), Some((Repair, TileMark::Finished)));
    }

    #[test]
    fn a_mark_says_which_server_its_task_is_on() {
        use TaskKind::*;
        let failed = |server| (server, Install, Phase::Failed, false, None);
        let working = |server| (server, Update, Phase::Downloading, false, Some(0.5));
        let done = |server| (server, Install, Phase::Done, false, None);
        // The game is shown on "cn", which is given first; the failure is on "global".
        assert_eq!(tile_mark([working("cn"), failed("global")].into_iter()), Some(("global", Install, TileMark::Failed)));
        assert_eq!(tile_mark([done("global")].into_iter()), Some(("global", Install, TileMark::Finished)));
        // Two that ask alike: the one on the server shown.
        assert_eq!(tile_mark([failed("cn"), failed("global")].into_iter()).map(|m| m.0), Some("cn"));
        assert_eq!(tile_mark([working("cn"), working("bilibili"), done("global")].into_iter()).map(|m| m.0), Some("cn"));
        // In words: the server is named for a game that has several, and only then.
        let text = mark_text(Lang::En, Install, TileMark::Failed);
        assert_eq!(tile_hover("Genshin Impact", Some("Global"), &text), "Genshin Impact\nGlobal · Installing failed");
        assert_eq!(tile_hover("Petit Planet", None, &text), "Petit Planet\nInstalling failed");
    }

    #[test]
    fn a_mark_is_put_in_words_for_every_language() {
        for lang in Lang::ALL {
            let said: Vec<String> = [TileMark::Working(Some(0.372)), TileMark::Working(None), TileMark::Paused(Some(0.5)), TileMark::Failed, TileMark::Finished]
                .into_iter()
                .map(|mark| mark_text(lang, TaskKind::Update, mark))
                .collect();
            assert!(said[0].ends_with(" 37%"), "{:?}: {}", lang, said[0]);
            assert!(said.iter().all(|s| s.contains(task_title(lang, TaskKind::Update)) && !s.contains("{}")), "{:?}: {:?}", lang, said);
            let mut unique = said.clone();
            unique.sort();
            unique.dedup();
            assert_eq!(unique.len(), said.len(), "{:?}: {:?}", lang, said);
        }
        assert_eq!(mark_text(Lang::En, TaskKind::Preload, TileMark::Paused(None)), "Pre-download · paused");
        assert_eq!(mark_text(Lang::Zh, TaskKind::Install, TileMark::Failed), "安装失败");
    }

    #[test]
    fn a_font_file_is_told_by_how_it_begins() {
        assert!(looks_like_font(&[0, 1, 0, 0, 0, 12]));
        assert!(looks_like_font(b"ttcf\0\x02\0\0"));
        assert!(looks_like_font(b"OTTO"));
        assert!(!looks_like_font(b""));
        assert!(!looks_like_font(b"tt"));
        assert!(!looks_like_font(b"MZ\x90\0\x03"));
    }

    #[test]
    fn every_language_ends_in_the_fonts_for_signs_and_names_no_file_twice() {
        for lang in Lang::ALL {
            let scripts = text_scripts(lang);
            assert!(scripts.contains(&LATIN), "{:?}", lang);
            assert_eq!(scripts[scripts.len() - 2..], [SYMBOLS, EMOJI], "{:?}", lang);
            let mut files: Vec<&str> = scripts.iter().chain([&FIXED_WIDTH]).flat_map(|s| s.0.iter().copied()).collect();
            let listed = files.len();
            files.sort_unstable();
            files.dedup();
            assert_eq!(files.len(), listed, "{:?}", lang);
        }
    }

    /// With the fonts of the PC the tests run on, which every Windows has.
    #[cfg(windows)]
    #[test]
    fn text_and_fixed_width_text_have_their_signs_in_every_language() {
        for lang in Lang::ALL {
            let fonts = font_definitions(lang).expect("Windows has fonts");
            for family in [FontFamily::Proportional, FontFamily::Monospace] {
                let names = &fonts.families[&family];
                assert!(!names.is_empty(), "{:?} {:?}", lang, family);
                assert!(names.iter().all(|n| fonts.font_data.contains_key(n)), "{:?} {:?}", lang, family);
            }
            assert!(FIXED_WIDTH.0.contains(&fonts.families[&FontFamily::Monospace][0].as_str()), "{:?}", lang);
            // What the interface itself writes besides letters, and a path.
            let ctx = egui::Context::default();
            ctx.set_fonts(fonts);
            let _ = ctx.run(egui::RawInput::default(), |ctx| {
                for id in [FontId::proportional(15.0), FontId::monospace(12.0)] {
                    let drawn = ctx.fonts(|f| f.has_glyphs(&id, "C:\\Games\\x \u{2193} \u{2192} \u{b7} \u{d7} \u{2026} \u{2014} \u{201c}\u{201d} 1.5 MB/s"));
                    assert!(drawn, "{:?} {:?}", lang, id);
                }
            });
        }
    }
}
