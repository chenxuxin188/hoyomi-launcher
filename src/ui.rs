//! The launcher window (egui, GPU rendered, no WebView).

use crate::api::{Api, Region, Source};
use crate::app::{self, Catalog, CatalogState, GameEntry, GameGroup, InstallInfo, PackageSize, Shared};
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
        shell.run(options, move |c| Ok(Box::new(LauncherApp::new(c, shared.clone(), tray.clone()))))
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
    sizes: Arc<Mutex<Option<Result<Vec<PackageSize>, String>>>>,
    /// Languages the game can be set to, and the ones chosen (`None`: leave
    /// the game's own choice alone).
    text_choices: Vec<&'static str>,
    voice_choices: Vec<&'static str>,
    text_lang: Option<&'static str>,
    voice_lang: Option<&'static str>,
}

struct LauncherApp {
    shared: Arc<Shared>,
    tex: Textures,
    /// Titles of the pages the news banners link to.
    titles: Titles,
    /// The video wallpaper, while one is playing.
    video: Option<video::Player>,
    /// Whether the launcher is the window being worked in. The video rests
    /// while it is not.
    focused: bool,
    page: Page,
    lang: Lang,
    shown_game: Option<String>,
    install_dialog: Option<InstallDialog>,
    /// Moving an installed game: the game and the folder typed so far.
    move_dialog: Option<(Arc<GameEntry>, String)>,
    confirm_uninstall: Option<Arc<GameEntry>>,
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
    /// What this window has been told about its size: locked or not, and
    /// to which size. `None` until the first layout.
    window_mode: Option<(bool, WindowSize)>,
    /// Room for windows on the monitor the window is on, in points.
    work_area: Option<[f32; 2]>,
    debug_action: Option<String>,
}

impl Drop for LauncherApp {
    fn drop(&mut self) {
        // The window is going: nothing is left for background work to repaint.
        self.shared.ctx.set(None);
        self.shared.flush_settings(true);
    }
}

/// A system font file, mapped into memory once for as long as the launcher
/// runs (the interface is set up anew each time its window comes back).
fn font_file(path: &'static str) -> Option<&'static [u8]> {
    static FILES: Mutex<Vec<(&'static str, &'static memmap2::Mmap)>> = Mutex::new(Vec::new());
    let mut files = FILES.lock();
    if let Some((_, map)) = files.iter().find(|(p, _)| *p == path) {
        return Some(&map[..]);
    }
    let file = std::fs::File::open(path).ok()?;
    let map = unsafe { memmap2::Mmap::map(&file) }.ok()?;
    let map: &'static memmap2::Mmap = Box::leak(Box::new(map));
    files.push((path, map));
    Some(&map[..])
}

/// Text comes from system fonts, memory-mapped so only the pages actually
/// used count against the launcher's memory. One font per script, the
/// interface language's own first: Chinese, Japanese and Korean share many
/// characters and each draws them its own way.
pub(crate) fn setup_fonts(ctx: &egui::Context, lang: Lang) {
    /// Candidate files for one script, and how far to lower its glyphs (as
    /// a fraction of the font size) to sit on the same baseline as the rest.
    type Script = (&'static [&'static str], f32);
    const CHINESE: Script = (
        &[
            "C:\\Windows\\Fonts\\msyh.ttc",
            "C:\\Windows\\Fonts\\msyh.ttf",
            "C:\\Windows\\Fonts\\Deng.ttf",
            "C:\\Windows\\Fonts\\simhei.ttf",
            "C:\\Windows\\Fonts\\simsun.ttc",
            "/System/Library/Fonts/PingFang.ttc",
            "/usr/share/fonts/opentype/noto/NotoSansCJK-Regular.ttc",
        ],
        0.0,
    );
    // Yu Gothic keeps its baseline well above where the others have theirs.
    const JAPANESE: Script = (&["C:\\Windows\\Fonts\\YuGothM.ttc", "C:\\Windows\\Fonts\\meiryo.ttc"], 0.29);
    const KOREAN: Script = (&["C:\\Windows\\Fonts\\malgun.ttf", "C:\\Windows\\Fonts\\gulim.ttc"], 0.0);
    // Japanese and Korean fonts draw the backslash of a path as a yen or
    // won sign, so Latin text gets a font of its own ahead of them.
    const LATIN: Script = (&["C:\\Windows\\Fonts\\segoeui.ttf"], 0.0);
    // The Chinese font has Latin letters and kana as well. Korean letters
    // are always wanted: the language list shows each language's own name.
    let scripts: &[Script] = match lang {
        Lang::Ja => &[LATIN, JAPANESE, CHINESE, KOREAN],
        Lang::Ko => &[LATIN, KOREAN, CHINESE],
        Lang::Zh | Lang::En => &[CHINESE, KOREAN],
    };
    let mut fonts = egui::FontDefinitions::default();
    let mut loaded = 0;
    for (candidates, lower) in scripts {
        for path in *candidates {
            let Some(bytes) = font_file(path) else {
                continue;
            };
            let name = format!("system-{}", loaded);
            let data = egui::FontData::from_static(bytes).tweak(egui::FontTweak {
                y_offset_factor: *lower,
                ..Default::default()
            });
            fonts.font_data.insert(name.clone(), Arc::new(data));
            fonts
                .families
                .entry(FontFamily::Proportional)
                .or_default()
                .insert(loaded, name.clone());
            fonts.families.entry(FontFamily::Monospace).or_default().push(name);
            loaded += 1;
            break;
        }
    }
    ctx.set_fonts(fonts);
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

/// What the main button should offer for a game.
#[derive(Clone, PartialEq)]
enum Status {
    Unavailable,
    NotInstalled,
    /// An install or update was started and not finished.
    Partial,
    /// Files exist but were not installed by this launcher yet.
    Foreign,
    Installed(String),
    Update(String, String),
}

fn status_of(entry: &GameEntry, info: Option<&Arc<InstallInfo>>) -> Status {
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
    fn new(c: &shell::Creation<'_>, shared: Arc<Shared>, tray: Arc<Tray>) -> Self {
        setup_style(c.ctx);
        let lang = shared.settings.lock().language;
        setup_fonts(c.ctx, lang);
        round_corners(c.hwnd);
        shared.ctx.set(Some(c.ctx.clone()));
        Self {
            shared,
            tex: Textures::new(),
            titles: Titles::new(),
            video: None,
            focused: false,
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
            confirm_self_uninstall: false,
            tray,
            gamecfg: None,
            gamecfg_running: false,
            banner_idx: 0,
            banner_at: Instant::now(),
            post_tab: 0,
            games_menu: false,
            servers_list: None,
            window_mode: None,
            work_area: None,
            // Once per run, not once per window.
            debug_action: {
                static USED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
                std::env::var("HOYOMI_DEBUG_ACTION")
                    .ok()
                    .filter(|_| !USED.swap(true, std::sync::atomic::Ordering::Relaxed))
            },
        }
    }

    fn t(&self, zh: &'static str, en: &'static str) -> &'static str {
        i18n::tr(self.lang, zh, en)
    }

    /// The server of a game to show: see `Settings::pick_server`.
    fn server_of(&self, game: &GameGroup) -> Option<Arc<GameEntry>> {
        let servers: Vec<settings::Server<'_>> = {
            let installs = self.shared.installs.lock();
            game.servers
                .iter()
                .map(|e| {
                    let installed = installs.get(&e.game.id).map(|i| i.complete());
                    settings::Server {
                        id: &e.game.id,
                        region: e.region(),
                        official: !e.source.bilibili(),
                        installed: installed == Some(true),
                        started: installed == Some(false),
                    }
                })
                .collect()
        };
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
        rail.get(at).cloned()
    }

    fn select_game(&mut self, key: &str) {
        let mut s = self.shared.settings.lock();
        s.select_game(key);
        s.save();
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

    fn paint_background(&mut self, ctx: &egui::Context, gfx: &mut Gfx, entry: Option<&Arc<GameEntry>>) {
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
            let play = self.page == Page::Home
                && !e.video.is_empty()
                && self.shared.settings.lock().video_background
                && self.shared.running.lock().is_empty();
            if !play {
                self.stop_video(gfx);
            } else if !self.video.as_ref().is_some_and(|v| v.url == e.video && v.max_w == max_dim) {
                self.stop_video(gfx);
                self.video = Some(video::Player::start(&self.shared, gfx, &e.video, max_dim));
            }
            // The frames themselves are put in place between layouts: see `animate`.
            let moving = self.video.as_ref().and_then(|v| v.texture());
            // The still picture until the first video frame is there (and
            // whenever there is no video, or it cannot be played).
            let still = match moving {
                Some(_) => None,
                None => self.tex.get(&self.shared, &e.background, max_dim).map(|t| (t.id(), t.size_vec2())),
            };
            if let Some((id, size)) = moving.or(still) {
                painter.image(id, rect, cover_uv(size, rect), Color32::WHITE);
            }
            if self.page == Page::Home {
                if let Some(t) = self.tex.get(&self.shared, &e.theme, max_dim) {
                    painter.image(t.id(), rect, cover_uv(t.size_vec2(), rect), Color32::WHITE);
                }
            }
        } else {
            self.stop_video(gfx);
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
                let mut pick: Option<String> = None;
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
                                    let resp = resp.on_hover_text(&g.game.display.name).on_hover_cursor(HAND);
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
                                    if resp.clicked() {
                                        pick = Some(g.key().to_string());
                                    }
                                }
                            }
                        })
                    });
                if let Some(key) = pick {
                    self.select_game(&key);
                    self.page = Page::Home;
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
                        let newer = match &*self.shared.update.lock() {
                            update::State::Available(r) => Some(r.version.clone()),
                            _ => None,
                        };
                        if let Some(v) = newer {
                            ui.add_space(10.0);
                            let text = format!("{} {}", self.t("新版本", "Update"), v);
                            if ui
                                .add(egui::Button::new(RichText::new(text).small().color(ACCENT)))
                                .on_hover_text(self.t("在启动器设置里更新", "Update in the launcher settings"))
                                .clicked()
                            {
                                self.page = Page::Settings;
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
                                // Whether the game is there (true), or an
                                // install of it was begun (false).
                                let installed: Vec<Option<bool>> = {
                                    let installs = self.shared.installs.lock();
                                    servers.iter().map(|s| installs.get(&s.game.id).map(|i| i.complete())).collect()
                                };
                                let lang = self.lang;
                                if self.servers_list.as_deref() == Some(e.game.id.as_str()) {
                                    let list = ui.make_persistent_id(egui::Id::new("server")).with("popup");
                                    ui.memory_mut(|m| m.open_popup(list));
                                }
                                egui::ComboBox::from_id_salt("server")
                                    .width(box_width)
                                    // All of a game's servers at once: no game has many.
                                    .height(360.0)
                                    .selected_text(server_name(e, lang))
                                    .show_ui(ui, |ui| {
                                        for (s, installed) in servers.iter().zip(installed) {
                                            let mut name = server_name(s, lang);
                                            let note = match installed {
                                                Some(true) => Some(i18n::tr(lang, "已安装", "Installed")),
                                                Some(false) => Some(i18n::tr(lang, "未装完", "Unfinished")),
                                                None => None,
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

    // ------------------------------------------------------------ home page

    fn home(&mut self, ctx: &egui::Context, state: Option<&CatalogState>, entry: Option<&Arc<GameEntry>>) {
        let bounds = ctx.available_rect().shrink(20.0);
        egui::CentralPanel::default()
            .frame(egui::Frame::NONE)
            .show(ctx, |ui| match state {
                None | Some(CatalogState::Loading) => {
                    ui.centered_and_justified(|ui| {
                        ui.spinner();
                    });
                }
                Some(CatalogState::Failed(err)) => {
                    ui.vertical_centered(|ui| {
                        ui.add_space(ui.available_height() * 0.35);
                        ui.label(
                            RichText::new(self.t("无法连接到服务器", "Could not reach the server"))
                                .size(20.0),
                        );
                        egui::ScrollArea::vertical().max_height(120.0).show(ui, |ui| {
                            ui.add(egui::Label::new(RichText::new(err).color(MUTED)).wrap());
                        });
                        if ui.button(self.t("重试", "Retry")).clicked() {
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

    fn news_card(&mut self, ui: &mut egui::Ui, entry: &Arc<GameEntry>, outer_width: f32, height: f32) {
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
                if elapsed >= interval {
                    self.banner_idx = (self.banner_idx + 1) % n;
                    self.banner_at = Instant::now();
                }
                if n > 1 {
                    ui.ctx()
                        .request_repaint_after(interval.saturating_sub(self.banner_at.elapsed()));
                }
                let idx = self.banner_idx % n;
                let b = &content.banners[idx];
                // Leave room for the selector, tabs and four rows at minimum height.
                let size = egui::vec2(width, (width * 320.0 / 690.0).min((height - 250.0).max(80.0)));
                let linked = is_web_link(&b.image.link);
                let sense = if linked { Sense::click() } else { Sense::hover() };
                let (rect, resp) = ui.allocate_exact_size(size, sense);
                if let Some(t) = self.tex.get(&self.shared, &b.image.url, 1024) {
                    egui::Image::new(&t)
                        .corner_radius(CornerRadius::same(8))
                        .paint_at(ui, rect);
                } else {
                    ui.painter().rect_filled(rect, 8.0, Color32::from_gray(36));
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
                ("POST_TYPE_ACTIVITY", self.t("活动", "Events")),
                ("POST_TYPE_ANNOUNCE", self.t("公告", "Notices")),
                ("POST_TYPE_INFO", self.t("资讯", "News")),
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

    fn play_card(&mut self, ui: &mut egui::Ui, entry: &Arc<GameEntry>) {
        let shared = self.shared.clone();
        let id = entry.game.id.clone();
        let info = shared.installs.lock().get(&id).cloned();
        let status = status_of(entry, info.as_ref());
        let running = shared.running.lock().get(&id).copied();

        // A finished task is acknowledged here.
        if let Some(task) = shared.active_task(&id) {
            match task.phase() {
                Phase::Done => {
                    shared.tasks.lock().remove(&id);
                    shared.toast(match task.kind {
                        TaskKind::Preload => self.t("预下载完成", "Pre-download finished"),
                        TaskKind::Repair => self.t("校验完成，游戏文件完整", "Verification finished"),
                        TaskKind::Move => self.t("游戏已移动到新位置", "The game was moved"),
                        _ => self.t("安装完成，可以开始游戏了", "Installation finished"),
                    });
                }
                Phase::Cancelled => {
                    shared.tasks.lock().remove(&id);
                }
                _ => {
                    self.task_block(ui, &task, entry);
                    return;
                }
            }
        }

        // Status line.
        let line = match &status {
            Status::Unavailable => self.t("暂未开放下载", "Not available yet").to_string(),
            Status::NotInstalled => self.t("尚未安装", "Not installed").to_string(),
            Status::Partial => self.t("下载未完成，可继续", "Download unfinished").to_string(),
            Status::Foreign => self
                .t(
                    "发现已有游戏文件，需要校验后导入",
                    "Existing files found; verification needed",
                )
                .to_string(),
            Status::Installed(v) => format!("{} {}", self.t("已安装版本", "Installed version"), v),
            Status::Update(from, to) => {
                format!("{} {} → {}", self.t("有新版本", "Update available"), from, to)
            }
        };
        let secs = shared
            .settings
            .lock()
            .games
            .get(&id)
            .map(|g| g.playtime_secs)
            .unwrap_or(0)
            + running.map(|t| t.elapsed().as_secs()).unwrap_or(0);
        ui.horizontal_wrapped(|ui| {
            ui.label(RichText::new(line).size(16.0).strong());
            if secs > 0 {
                ui.label(
                    RichText::new(format!(
                        " ·  {} {}h {}m",
                        self.t("游戏时长", "Played"),
                        secs / 3600,
                        (secs % 3600) / 60
                    ))
                    .small()
                    .color(MUTED),
                );
            }
        });

        // Pre-download offer.
        let pre = entry.branch.as_ref().and_then(|b| b.pre_download.as_ref());
        if let (Some(pre), Status::Installed(_)) = (pre, &status) {
            let done = info
                .as_ref()
                .and_then(|i| i.state.as_ref())
                .and_then(|s| s.preload_tag.as_ref())
                .map_or(false, |t| *t == pre.tag);
            ui.horizontal(|ui| {
                if done {
                    ui.label(
                        RichText::new(format!(
                            "{} {}",
                            pre.tag,
                            self.t("预下载已完成", "pre-download ready")
                        ))
                        .color(ACCENT_DIM)
                        .small(),
                    );
                } else if ui
                    .button(format!("{} {}", self.t("预下载", "Pre-download"), pre.tag))
                    .clicked()
                {
                    shared.start_task(entry, TaskKind::Preload);
                }
            });
        }

        ui.add_space(2.0);
        ui.horizontal(|ui| {
            let (label, enabled) = if running.is_some() {
                (self.t("游戏运行中", "Running"), false)
            } else {
                match &status {
                    Status::Unavailable => (self.t("暂不可用", "Unavailable"), false),
                    Status::NotInstalled => (self.t("安装游戏", "Install"), true),
                    Status::Partial => (self.t("继续下载", "Resume"), true),
                    Status::Foreign => (self.t("校验并导入", "Verify & import"), true),
                    Status::Installed(_) => (self.t("开始游戏", "Start Game"), true),
                    Status::Update(..) => (self.t("更新游戏", "Update"), true),
                }
            };
            let main_width = ui.available_width() - ui.spacing().item_spacing.x - 54.0;
            let btn = egui::Button::new(RichText::new(label).size(20.0).strong().color(Color32::BLACK))
                .fill(ACCENT)
                .corner_radius(CornerRadius::same(27))
                .min_size(egui::vec2(main_width, 54.0));
            if ui.add_enabled(enabled, btn).on_hover_cursor(HAND).clicked() {
                match &status {
                    Status::NotInstalled => self.open_install_dialog(entry),
                    Status::Partial | Status::Foreign => {
                        let kind = if info
                            .as_ref()
                            .and_then(|i| i.state.as_ref())
                            .map_or(true, |s| s.tag.is_empty())
                        {
                            TaskKind::Install
                        } else {
                            TaskKind::Update
                        };
                        shared.start_task(entry, kind);
                    }
                    Status::Installed(_) => shared.launch(entry),
                    Status::Update(..) => shared.start_task(entry, TaskKind::Update),
                    Status::Unavailable => {}
                }
            }
            // Everything else about the game (repair, folders, voice packs,
            // in-game settings, uninstall) lives on its settings page.
            if icon_button(ui, Icon::Gear, 54.0, 27, false)
                .on_hover_text(self.t("游戏设置", "Game settings"))
                .clicked()
            {
                self.page = Page::Game;
            }
        });
    }

    fn task_block(&mut self, ui: &mut egui::Ui, task: &Arc<GameTask>, entry: &Arc<GameEntry>) {
        let p = &task.progress;
        let title = match task.kind {
            TaskKind::Install => self.t("安装", "Installing"),
            TaskKind::Update => self.t("更新", "Updating"),
            TaskKind::Repair => self.t("校验修复", "Repairing"),
            TaskKind::Preload => self.t("预下载", "Pre-download"),
            TaskKind::Move => self.t("移动", "Moving"),
        };
        let moving = task.kind == TaskKind::Move;
        match task.phase() {
            Phase::Preparing => {
                ui.horizontal(|ui| {
                    ui.spinner();
                    ui.label(format!(
                        "{} · {}",
                        title,
                        if moving {
                            self.t("正在准备…", "preparing…")
                        } else {
                            self.t("正在获取文件清单…", "fetching manifests…")
                        }
                    ));
                });
                if !moving {
                    self.cancel_row(ui, task, false);
                }
            }
            Phase::Scanning => {
                let total = task.scan.total.load(Ordering::Relaxed);
                let done = task.scan.done.load(Ordering::Relaxed);
                ui.label(format!(
                    "{} · {}",
                    title,
                    self.t("正在校验本地文件…", "checking local files…")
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
            Phase::Downloading => {
                let paused = task.is_paused();
                let speed = p.speed.load(Ordering::Relaxed);
                ui.horizontal(|ui| {
                    let status = if paused {
                        format!("{} · {}", title, self.t("已暂停", "paused"))
                    } else if matches!(task.kind, TaskKind::Preload) {
                        self.t("预下载中", "Pre-downloading").to_owned()
                    } else if moving {
                        self.t("正在复制到新位置", "Copying to the new folder").to_owned()
                    } else {
                        format!("{} · {}", title, self.t("下载中", "downloading"))
                    };
                    ui.label(status);
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        ui.label(RichText::new(fmt_speed(speed)).size(18.0).strong().color(ACCENT));
                    });
                });
                let frac = p.fraction();
                ui.add(egui::ProgressBar::new(frac).desired_height(12.0).fill(ACCENT));
                let done = p.done_bytes.load(Ordering::Relaxed);
                let total = p.total_bytes.load(Ordering::Relaxed);
                let eta = p.eta_secs().map(fmt_duration).unwrap_or_else(|| "--:--".into());
                ui.horizontal_wrapped(|ui| {
                    ui.label(RichText::new(format!("{:.1}%", frac * 100.0)).strong());
                    ui.label(
                        RichText::new(format!("{} / {}", fmt_bytes(done), fmt_bytes(total)))
                            .small()
                            .color(MUTED),
                    );
                    ui.label(
                        RichText::new(format!(" ·  {} {}", self.t("剩余", "ETA"), eta))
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
                            self.t("连接", "Conns"),
                            format!(
                                "{}/{}",
                                p.active.load(Ordering::Relaxed),
                                p.limit.load(Ordering::Relaxed)
                            ),
                        );
                        stat(
                            &mut cols[0],
                            self.t("CDN 节点", "CDN edges"),
                            p.edges.load(Ordering::Relaxed).to_string(),
                        );
                        stat(
                            &mut cols[1],
                            self.t("写盘", "Disk"),
                            fmt_speed(p.disk_speed.load(Ordering::Relaxed)),
                        );
                        stat(
                            &mut cols[1],
                            self.t("重试", "Retries"),
                            p.retries.load(Ordering::Relaxed).to_string(),
                        );
                    });
                });
                // Nothing arriving: say why, rather than a bare 0 B/s.
                if let Some(why) = p.trouble.lock().clone().filter(|_| !paused) {
                    let text = format!("{} {}", self.t("连接中断，正在重试：", "No connection, retrying:"), why);
                    ui.add(egui::Label::new(RichText::new(text).small().color(DANGER)).wrap());
                }
                self.cancel_row(ui, task, true);
            }
            Phase::Finalizing => {
                ui.horizontal(|ui| {
                    ui.spinner();
                    ui.label(format!("{} · {}", title, self.t("正在收尾…", "finishing…")));
                });
            }
            Phase::Failed => {
                let err = task.error.lock().clone().unwrap_or_default();
                ui.label(
                    RichText::new(i18n::tr1(self.lang, "{}失败", "{} failed", title))
                        .color(DANGER)
                        .size(15.0),
                );
                egui::ScrollArea::vertical()
                    .id_salt("task_error")
                    .max_height(180.0)
                    .show(ui, |ui| {
                        ui.set_width(ui.available_width() - 12.0);
                        ui.add(egui::Label::new(RichText::new(err).small().color(MUTED)).wrap());
                    });
                ui.horizontal(|ui| {
                    if !moving && ui.button(self.t("重试", "Retry")).clicked() {
                        let kind = task.kind;
                        self.shared.tasks.lock().remove(&task.game_id);
                        self.shared.start_task(entry, kind);
                    }
                    if ui.button(self.t("关闭", "Dismiss")).clicked() {
                        self.shared.tasks.lock().remove(&task.game_id);
                    }
                });
            }
            Phase::Done | Phase::Cancelled => {}
        }
    }

    fn cancel_row(&mut self, ui: &mut egui::Ui, task: &Arc<GameTask>, can_pause: bool) {
        ui.horizontal(|ui| {
            if can_pause {
                let paused = task.is_paused();
                let label = if paused {
                    self.t("继续", "Resume")
                } else {
                    self.t("暂停", "Pause")
                };
                let btn = egui::Button::new(RichText::new(label).color(Color32::BLACK))
                    .fill(ACCENT)
                    .min_size(egui::vec2(
                        (ui.available_width() - ui.spacing().item_spacing.x) * 0.5,
                        38.0,
                    ));
                if ui.add(btn).clicked() {
                    task.set_paused(!paused);
                }
            }
            let btn =
                egui::Button::new(self.t("取消", "Cancel")).min_size(egui::vec2(ui.available_width(), 38.0));
            if ui
                .add(btn)
                .on_hover_text(self.t(
                    "已下载的部分会保留，下次可继续",
                    "Downloaded data is kept and can be resumed",
                ))
                .clicked()
            {
                task.cancel();
            }
        });
    }

    // ------------------------------------------------------------ install

    /// `<install root>\<game>\<server>`.
    fn default_install_path(&self, entry: &GameEntry) -> PathBuf {
        let root = self.shared.settings.lock().install_root();
        root.join(entry.folder())
    }

    fn open_install_dialog(&mut self, entry: &Arc<GameEntry>) {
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
            path: self.default_install_path(entry).to_string_lossy().to_string(),
            langs,
            sizes,
            text_choices,
            voice_choices,
            text_lang,
            voice_lang,
        });
    }

    fn locate_existing(&mut self, entry: &Arc<GameEntry>) {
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
        self.shared.refresh_install(&entry.game.id, entry.config.as_ref());
        self.shared.toast(self.t(
            "已定位。点击“校验并导入”完成接管",
            "Located. Click \"Verify & import\" to finish",
        ));
    }

    fn dialogs(&mut self, ctx: &egui::Context) {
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
                            &format!("{} · {}", d.entry.game.display.name, server_name(&d.entry, lang)),
                        ))
                            .heading()
                            .strong(),
                    )
                    .truncate(),
                );
                ui.separator();
                dialog_body(ui, |ui| {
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
                                            (t("下载大小", "Download"), Some(dl), ACCENT_DIM),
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
                let path = PathBuf::from(d.path.trim());
                {
                    let mut s = self.shared.settings.lock();
                    let gs = s.game(&d.entry.game.id);
                    gs.install_path = Some(path);
                    gs.audio_langs = d
                        .langs
                        .iter()
                        .filter(|(_, on)| *on)
                        .map(|(c, _)| c.clone())
                        .collect();
                    gs.pending_text_lang = d.text_lang.map(String::from);
                    gs.pending_voice_lang = d.voice_lang.map(String::from);
                    s.save();
                }
                // Goes through at once if the game has run on this PC before.
                self.shared.apply_pending_language(&d.entry);
                self.shared
                    .refresh_install(&d.entry.game.id, d.entry.config.as_ref());
                self.shared.start_task(&d.entry, TaskKind::Install);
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
            let modal = dialog("uninstall", ctx, 480.0, |ui| {
                ui.heading(self.t("确认卸载", "Confirm uninstall"));
                ui.separator();
                dialog_body(ui, |ui| {
                    ui.label(
                        RichText::new(i18n::tr1(
                            self.lang,
                            "确定要卸载 {}？",
                            "Uninstall {}?",
                            &entry.game.display.name,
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
                    self.t("卸载", "Uninstall"),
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
                    Err(e) => self.shared.toast(format!("{:#}", e)),
                }
            }
            if yes || cancel || modal.should_close() {
                self.confirm_self_uninstall = false;
            }
        }
    }

    // ------------------------------------------------------------ game settings

    fn game_page(&mut self, ctx: &egui::Context, entry: Option<&Arc<GameEntry>>) {
        let back = self.t("返回", "Back");
        let home = settings_panel(
            ctx,
            "game_settings",
            self.t("游戏设置", "Game settings"),
            back,
            |ui| {
                let Some(entry) = entry else {
                    ui.label(self.t("请先选择一个游戏", "Select a game first"));
                    return;
                };
                let shared = self.shared.clone();
                let id = entry.game.id.clone();
                let info = shared.installs.lock().get(&id).cloned();
                let busy = shared.active_task(&id).map_or(false, |t| !t.phase().is_final()) || shared.uninstalling(&id);
                let original: GameSettings = shared.settings.lock().game(&id).clone();
                let mut gs = original.clone();

                section(ui, self.t("安装", "Installation"), |ui| match &info {
                    Some(i) => {
                        path_label(ui, self.t("位置", "Location"), &i.path);
                        let ver = i
                            .state
                            .as_ref()
                            .map(|s| s.tag.clone())
                            .filter(|t| !t.is_empty())
                            .unwrap_or_else(|| "-".into());
                        let latest = entry
                            .branch
                            .as_ref()
                            .and_then(|b| b.main.as_ref())
                            .map(|m| m.tag.clone())
                            .unwrap_or_else(|| "-".into());
                        ui.label(format!(
                            "{} {}    {} {}",
                            self.t("已安装版本", "Installed"),
                            ver,
                            self.t("最新版本", "Latest"),
                            latest
                        ));
                        ui.horizontal_wrapped(|ui| {
                            if ui.button(self.t("打开游戏目录", "Open folder")).clicked() {
                                launch::open_path(&i.path.to_string_lossy());
                            }
                            let shots = entry
                                .config
                                .as_ref()
                                .map(|c| c.game_screenshot_dir.clone())
                                .unwrap_or_default();
                            if !shots.is_empty() && ui.button(self.t("打开截图目录", "Screenshots")).clicked()
                            {
                                let p = util::safe_join(&i.path, &shots).unwrap_or_default();
                                if p.is_dir() {
                                    launch::open_path(&p.to_string_lossy());
                                } else {
                                    shared.toast(self.t("还没有截图", "No screenshots yet"));
                                }
                            }
                            if ui
                                .add_enabled(
                                    !busy,
                                    egui::Button::new(self.t("校验并修复文件", "Verify & repair")),
                                )
                                .clicked()
                            {
                                shared.start_task(entry, TaskKind::Repair);
                                self.page = Page::Home;
                            }
                            let running = shared.running.lock().contains_key(&id);
                            if ui
                                .add_enabled(
                                    !busy && !running,
                                    egui::Button::new(self.t("移动位置…", "Move…")),
                                )
                                .on_disabled_hover_text(self.t(
                                    "游戏运行或有任务进行时不能移动",
                                    "Not while the game is running or a task is in progress",
                                ))
                                .clicked()
                            {
                                self.move_dialog = Some((entry.clone(), i.path.to_string_lossy().to_string()));
                            }
                            if ui
                                .add_enabled(
                                    !busy && !running,
                                    egui::Button::new(
                                        RichText::new(self.t("卸载", "Uninstall")).color(DANGER),
                                    ),
                                )
                                .on_disabled_hover_text(self.t(
                                    "游戏运行或有任务进行时不能卸载",
                                    "Not while the game is running or a task is in progress",
                                ))
                                .clicked()
                            {
                                self.confirm_uninstall = Some(entry.clone());
                            }
                        });
                    }
                    None => {
                        ui.label(self.t("尚未安装。", "Not installed."));
                        ui.horizontal(|ui| {
                            if ui.button(self.t("安装游戏", "Install")).clicked() {
                                self.open_install_dialog(entry);
                                self.page = Page::Home;
                            }
                            if ui
                                .button(self.t("定位已安装的游戏", "Locate existing install"))
                                .clicked()
                            {
                                self.locate_existing(entry);
                            }
                        });
                    }
                });
                let langs = entry
                    .branch
                    .as_ref()
                    .and_then(|b| b.main.as_ref())
                    .map(task::audio_languages)
                    .unwrap_or_default();
                if !langs.is_empty() {
                    section(ui, self.t("语音包", "Voice-over packs"), |ui| {
                        ui.horizontal_wrapped(|ui| {
                            for l in &langs {
                                let mut on = gs.audio_langs.contains(l);
                                if ui
                                    .checkbox(&mut on, lang_name(l, self.lang))
                                    .on_hover_cursor(HAND)
                                    .changed()
                                {
                                    if on {
                                        gs.audio_langs.push(l.clone());
                                    } else {
                                        gs.audio_langs.retain(|x| x != l);
                                    }
                                }
                            }
                        });
                        let installed_fields: Vec<String> = info
                            .as_ref()
                            .and_then(|i| i.state.as_ref())
                            .map(|s| s.fields.clone())
                            .unwrap_or_default();
                        let installed_langs: Vec<&String> = langs
                            .iter()
                            .filter(|l| installed_fields.iter().any(|f| f.starts_with(l.as_str())))
                            .collect();
                        let mut want: Vec<&String> =
                            langs.iter().filter(|l| gs.audio_langs.contains(l)).collect();
                        want.sort();
                        let mut have = installed_langs.clone();
                        have.sort();
                        if info
                            .as_ref()
                            .and_then(|i| i.state.as_ref())
                            .map_or(false, |s| !s.tag.is_empty())
                            && want != have
                        {
                            ui.horizontal(|ui| {
                                ui.label(
                                    RichText::new(self.t("语音包选择已更改", "Voice-over selection changed"))
                                        .color(ACCENT_DIM),
                                );
                                if ui
                                    .add_enabled(!busy, egui::Button::new(self.t("应用更改", "Apply")))
                                    .clicked()
                                {
                                    // Save first so the task sees the new selection.
                                    let mut s = shared.settings.lock();
                                    *s.game(&id) = gs.clone();
                                    s.save();
                                    drop(s);
                                    shared.start_task(entry, TaskKind::Update);
                                    self.page = Page::Home;
                                }
                            });
                        }
                    });
                }

                section(ui, self.t("启动选项", "Launch options"), |ui| {
                    ui.horizontal_wrapped(|ui| {
                        setting_label(ui, |ui| {
                            ui.checkbox(
                                &mut gs.custom_resolution,
                                self.t("自定义分辨率", "Custom resolution"),
                            )
                            .on_hover_cursor(HAND);
                        });
                        ui.add_enabled_ui(gs.custom_resolution, |ui| {
                            ui.add(
                                egui::DragValue::new(&mut gs.width)
                                    .range(640..=7680)
                                    .suffix(" px"),
                            )
                            .on_hover_cursor(HAND);
                            ui.label("×");
                            ui.add(
                                egui::DragValue::new(&mut gs.height)
                                    .range(360..=4320)
                                    .suffix(" px"),
                            )
                            .on_hover_cursor(HAND);
                            ui.checkbox(&mut gs.fullscreen, self.t("全屏", "Fullscreen"))
                                .on_hover_cursor(HAND);
                        });
                        ui.checkbox(&mut gs.borderless, self.t("无边框窗口", "Borderless window"))
                            .on_hover_cursor(HAND);
                    });
                    setting_row(ui, self.t("附加启动参数", "Extra arguments"), |ui| {
                        ui.add_sized(
                            [ui.available_width(), 34.0],
                            egui::TextEdit::singleline(&mut gs.launch_args).vertical_align(Align::Center),
                        )
                        .on_hover_cursor(HAND);
                    });
                    let preview = launch::build_args(&gs);
                    if !preview.is_empty() {
                        ui.add(
                            egui::Label::new(RichText::new(preview).monospace().small().color(MUTED)).wrap(),
                        );
                    }
                });
                self.game_config_section(ui, entry);
                section(ui, self.t("游戏时长", "Playtime"), |ui| {
                    ui.horizontal(|ui| {
                        ui.label(format!(
                            "{}h {}m",
                            gs.playtime_secs / 3600,
                            (gs.playtime_secs % 3600) / 60
                        ));
                        if ui.button(self.t("重置时长", "Reset playtime")).clicked() {
                            gs.playtime_secs = 0;
                        }
                    });
                });

                if gs != original {
                    *shared.settings.lock().game(&id) = gs;
                    shared.settings_changed();
                }
            },
        );
        if home {
            self.page = Page::Home;
        }
    }

    /// The game's own settings (resolution, graphics, volume); see `gamecfg`.
    fn game_config_section(&mut self, ui: &mut egui::Ui, entry: &Arc<GameEntry>) {
        let Some(kind) = gamecfg::Kind::of(&entry.game.biz) else { return };
        let id = entry.game.id.clone();
        let running = self.shared.running.lock().contains_key(&id);
        // The game writes its settings back while it runs and when it exits,
        // so what was read before is stale once it has closed.
        if self.gamecfg_running && !running {
            self.gamecfg = None;
        }
        self.gamecfg_running = running;
        if self.gamecfg.as_ref().is_none_or(|(loaded, _)| *loaded != id) {
            self.gamecfg = Some((id.clone(), gamecfg::load(&entry.settings())));
        }
        let lang = self.lang;
        let t = |zh: &'static str, en: &'static str| i18n::tr(lang, zh, en);
        let (mut save, mut reload) = (false, false);
        let Some((_, state)) = self.gamecfg.as_mut() else { return };
        section(ui, t("游戏内设置", "In-game settings"), |ui| {
            let cfg = match state {
                Ok(cfg) => cfg,
                Err(_) => {
                    ui.label(t(
                        "还没有找到这个游戏保存的设置。请先启动一次游戏并打开它的设置界面，然后重新读取。",
                        "No saved settings found for this game yet. Start the game once, open its settings, then reload.",
                    ));
                    reload = ui.button(t("重新读取", "Reload")).clicked();
                    return;
                }
            };
            ui.spacing_mut().slider_width = 150.0;
            let groups = [
                (Group::Language, t("语言", "Language")),
                (Group::Display, t("显示", "Display")),
                (Group::Graphics, t("画质", "Graphics")),
                (Group::Audio, t("音量", "Volume")),
            ];
            for (n, (group, name)) in groups.into_iter().enumerate() {
                if !cfg.has(group) {
                    continue;
                }
                ui.label(RichText::new(name).strong());
                egui::Grid::new(("gamecfg", n)).num_columns(4).spacing([18.0, 8.0]).show(ui, |ui| {
                    let mut column = 0;
                    for (i, f) in cfg.fields.iter_mut().enumerate().filter(|(_, f)| f.group == group) {
                        ui.label(t(f.zh, f.en));
                        match &f.widget {
                            Widget::Choice(options) => {
                                let label = |o: &(Val, &'static str, &'static str)| t(o.1, o.2);
                                let current = options
                                    .iter()
                                    .find(|o| o.0.same(&f.value))
                                    .map(|o| label(o).to_string())
                                    .unwrap_or_else(|| f.value.to_string());
                                egui::ComboBox::from_id_salt(("gamecfg", n, i))
                                    .width(150.0)
                                    .selected_text(current)
                                    .show_ui(ui, |ui| {
                                        for o in options {
                                            if ui
                                                .selectable_label(o.0.same(&f.value), label(o))
                                                .on_hover_cursor(HAND)
                                                .clicked()
                                            {
                                                f.value = o.0.clone();
                                            }
                                        }
                                    })
                                    .response
                                    .on_hover_cursor(HAND);
                            }
                            Widget::Toggle { on, off } => {
                                let mut enabled = f.value.same(on);
                                if ui.checkbox(&mut enabled, "").on_hover_cursor(HAND).changed() {
                                    f.value = if enabled { on.clone() } else { off.clone() };
                                }
                            }
                            Widget::Int { min, max } => {
                                if let Val::I(v) = &mut f.value {
                                    if max - min <= 100 {
                                        // What the game has stored stays as it is until it is
                                        // changed here, also where it is outside what is offered.
                                        ui.add(egui::Slider::new(v, *min..=*max).clamping(egui::SliderClamping::Edits))
                                            .on_hover_cursor(HAND);
                                    } else {
                                        ui.add(egui::DragValue::new(v).range(*min..=*max).clamp_existing_to_range(false))
                                            .on_hover_cursor(HAND);
                                    }
                                }
                            }
                        }
                        column += 1;
                        if column % 2 == 0 {
                            ui.end_row();
                        }
                    }
                });
                if group == Group::Language {
                    ui.label(
                        RichText::new(t(
                            "语音语言需要已安装对应的语音包（在上面的“语音包”里添加）。",
                            "The voice language needs its voice pack installed (add it under Voice-over packs above).",
                        ))
                        .small()
                        .color(MUTED),
                    );
                }
                ui.add_space(4.0);
            }
            if kind != gamecfg::Kind::Zenless && !(cfg.has(Group::Graphics) && cfg.has(Group::Audio)) {
                ui.label(
                    RichText::new(t(
                        "游戏还没有保存过画质或音量设置：在游戏里调整一次并保存后，对应的选项才会出现在这里。",
                        "The game has not saved graphics or volume settings yet: change them once in game and the options appear here.",
                    ))
                    .small()
                    .color(MUTED),
                );
            }
            ui.horizontal(|ui| {
                let ready = cfg.changed() && !running;
                let go = egui::Button::new(RichText::new(t("保存到游戏", "Save to game")).strong().color(Color32::BLACK))
                    .fill(ACCENT);
                save = ui.add_enabled(ready, go).clicked();
                reload = ui.button(t("重新读取", "Reload")).clicked();
            });
            let note = if running {
                t(
                    "游戏正在运行：退出游戏后再保存，否则游戏退出时会把这些设置写回去。",
                    "The game is running: save after it exits, or it will write its own settings back when it closes.",
                )
            } else if kind == gamecfg::Kind::Zenless {
                t(
                    "绝区零的画质设置保存在加密文件里，这里只能改分辨率和全屏。修改前的原始值会备份到启动器数据目录的 backups 文件夹。",
                    "Zenless Zone Zero keeps its graphics settings in an encrypted file, so only resolution and fullscreen can be changed here. Original values are backed up to the backups folder in the launcher's data folder.",
                )
            } else {
                t(
                    "下次启动游戏时生效。修改前的原始值会备份到启动器数据目录的 backups 文件夹。",
                    "Takes effect the next time the game starts. Original values are backed up to the backups folder in the launcher's data folder.",
                )
            };
            ui.label(RichText::new(note).small().color(MUTED));
        });
        if save {
            if let Some((_, Ok(cfg))) = self.gamecfg.as_mut() {
                match cfg.save() {
                    Ok(n) => {
                        // What was chosen here replaces a language still
                        // waiting from the install dialog.
                        let mut s = self.shared.settings.lock();
                        let gs = s.game(&id);
                        if gs.pending_text_lang.is_some() || gs.pending_voice_lang.is_some() {
                            gs.pending_text_lang = None;
                            gs.pending_voice_lang = None;
                            s.save();
                        }
                        drop(s);
                        self.shared.toast(format!("{} {}", t("已保存设置：", "Settings saved:"), n));
                    }
                    Err(e) => self.shared.toast(format!("{} {:#}", t("保存失败：", "Could not save:"), e)),
                }
            }
        }
        if reload {
            self.gamecfg = None;
        }
    }

    // ------------------------------------------------------------ launcher settings

    fn settings_page(&mut self, ctx: &egui::Context) {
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
                                    if ui.add(go).clicked() {
                                        shared.install_update();
                                    }
                                    if is_web_link(&release.page)
                                        && ui.link(self.t("更新内容", "What's new")).clicked()
                                    {
                                        launch::open_path(&release.page);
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
                        setup_fonts(ui.ctx(), lang);
                        self.reload_catalogs();
                    }
                }
            },
        );
        if home {
            self.page = Page::Home;
        }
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

fn dialog<R>(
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

/// What a server is called among the servers of its game.
fn server_name(server: &GameEntry, lang: Lang) -> String {
    let t = |zh: &'static str, en: &'static str| i18n::tr(lang, zh, en);
    if server.source.bilibili() {
        t("B 服", "Bilibili").to_string()
    } else if server.region() == Region::China {
        t("国服", "Mainland China").to_string()
    } else if !server.server.is_empty() {
        // One of several a launcher has: as the launcher calls it.
        server.server.clone()
    } else {
        t("国际服", "Global").to_string()
    }
}

fn dialog_body(ui: &mut egui::Ui, contents: impl FnOnce(&mut egui::Ui)) {
    ui.spacing_mut().scroll.floating = false;
    egui::ScrollArea::vertical()
        .auto_shrink([false, true])
        .max_height(ui.ctx().screen_rect().height() - 220.0)
        .show(ui, contents);
}

/// Returns the primary and cancel clicks, in that order.
fn dialog_actions(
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
            .add_sized([144.0, 40.0], |ui: &mut egui::Ui| ui.add_enabled(enabled, go))
            .on_hover_cursor(HAND)
            .clicked();
        let back = ui
            .add_sized([112.0, 40.0], egui::Button::new(cancel))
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
enum Icon {
    Minimize,
    Gear,
    /// Nine dots: the choice of games on the rail.
    Grid,
    Back,
    Close,
}

/// A square button with a drawn icon. `active` marks the page it stands for
/// as the one being shown.
fn icon_button(ui: &mut egui::Ui, icon: Icon, size: f32, radius: u8, active: bool) -> egui::Response {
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
fn settings_panel(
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

fn section(ui: &mut egui::Ui, title: &str, contents: impl FnOnce(&mut egui::Ui)) {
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

fn setting_label(ui: &mut egui::Ui, contents: impl FnOnce(&mut egui::Ui)) {
    ui.allocate_ui(egui::vec2(212.0, 34.0), |ui| {
        ui.set_min_width(212.0);
        contents(ui);
    });
}

fn setting_row(ui: &mut egui::Ui, label: &str, controls: impl FnOnce(&mut egui::Ui)) {
    ui.horizontal(|ui| {
        setting_label(ui, |ui| {
            ui.label(label);
        });
        controls(ui);
    });
}

fn path_label(ui: &mut egui::Ui, label: &str, path: &std::path::Path) {
    ui.label(RichText::new(label).small().color(MUTED));
    ui.add(egui::Label::new(RichText::new(path.to_string_lossy()).monospace()).wrap());
}

/// Download speed over the last minutes; a flat line means a steady download.
fn speed_graph(ui: &mut egui::Ui, history: &VecDeque<f32>, height: f32) {
    let (rect, _) = ui.allocate_exact_size(egui::vec2(ui.available_width(), height), Sense::hover());
    let painter = ui.painter_at(rect);
    painter.rect_filled(rect, 6.0, Color32::from_black_alpha(110));
    if history.len() < 2 {
        return;
    }
    const SLOTS: usize = 120;
    let start = history.len().saturating_sub(SLOTS);
    let peak = history.iter().skip(start).cloned().fold(1.0f32, f32::max);
    let top = peak * 1.15;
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
            if self.debug_action.as_deref() == Some("hide") {
                self.debug_action = None;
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
        self.focused = ctx.input(|i| i.viewport().focused).unwrap_or(true);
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

        // Switching game drops the previous game's textures to keep memory low.
        let cur = entry.as_ref().map(|e| e.game.id.clone());
        if cur != self.shown_game {
            self.tex.clear_large();
            self.shown_game = cur;
            self.banner_idx = 0;
            self.banner_at = Instant::now();
            self.post_tab = 0;
        }

        // HOYOMI_DEBUG_ACTION=repair|update starts that task once for the selected
        // game (used for UI testing without driving the mouse).
        let action = self.debug_action.clone();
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
            self.debug_action = None;
        }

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
