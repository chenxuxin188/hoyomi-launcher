//! The window and its event loop.
//!
//! The interface is redrawn only when something asks for it, so an idle
//! window costs nothing. The window can also go away altogether while the
//! process stays (the launcher behind its tray icon): then the window, the
//! graphics device and everything the interface had loaded are given back to
//! the system, and made again when the window is asked for.
//!
//! The graphics device can go by itself as well: its driver is updated, or
//! starts anew after a failure. The window is then made again where it was,
//! and where that does not work yet, tried again after a while, with the
//! process going on without a window as it does behind the tray icon: see
//! `next_try`. Only a window that cannot be made at the very start is the
//! end of it. As a rule it can be made at once, and is drawn by Windows'
//! software renderer until the graphics card is back: see `next_look`.

use crate::gfx::{self, Gfx};
use anyhow::{anyhow, Result};
use parking_lot::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};
use winit::application::ApplicationHandler;
use winit::dpi::{LogicalSize, PhysicalPosition, PhysicalSize};
use winit::event::WindowEvent;
use winit::event_loop::{ActiveEventLoop, ControlFlow, EventLoop, EventLoopProxy};
use winit::raw_window_handle::{HasWindowHandle, RawWindowHandle};
use winit::window::{Window, WindowButtons, WindowId};

pub struct Options {
    pub title: &'static str,
    /// Size of the window's contents, in points.
    pub size: [f32; 2],
    pub min_size: Option<[f32; 2]>,
    /// The title bar and frame that Windows draws.
    pub decorations: bool,
    pub resizable: bool,
    /// In the middle of the screen, rather than where Windows puts it.
    pub centered: bool,
    /// What is behind everything the interface draws.
    pub clear: [f32; 4],
}

/// What an interface is given when its window has been made.
pub struct Creation<'a> {
    pub ctx: &'a egui::Context,
    /// The native handle of the window.
    pub hwnd: isize,
}

/// What an interface is given each time it is laid out.
pub struct Frame<'a> {
    pub gfx: &'a mut Gfx,
    /// Size of the part of the window's monitor that is free for windows
    /// (all of it but the taskbar), in points.
    pub work_area: Option<[f32; 2]>,
    /// The window is being dragged or resized by hand right now, and is
    /// not yet where it is going.
    pub moving: bool,
    hide: bool,
}

impl Frame<'_> {
    /// Take the window away and keep the process: see the module's text.
    pub fn hide(&mut self) {
        self.hide = true;
    }
}

/// How much sooner than it is asked for egui wants a layout that is asked
/// for after a while, in seconds: what it is told a layout takes, and takes
/// off every wait. Told so with each layout, so that it is this and not a
/// figure of egui's choosing.
const HEAD_START: f32 = 1.0 / 60.0;

/// How long to wait with a layout that egui asks for after `asked`.
///
/// A layout wanted after a while is asked of us that much sooner (see
/// `HEAD_START`), and what wants it is, as a rule, waiting for a moment to
/// come: the next banner's turn, the end of a notice. Laid out before that
/// moment, it asked again for what was left of the wait, which by egui's
/// sum was no time at all: one layout after the other until the moment had
/// come, ten of them where one was wanted, at every such moment. The head
/// start is given back. No delay at all is a layout wanted now. (So is,
/// as it reaches us, a wait shorter than the head start: a layout that
/// something else brought about that close to such a moment is still
/// followed by others until it has come.)
fn wake_after(asked: Duration) -> Duration {
    match asked.is_zero() {
        true => asked,
        false => asked + Duration::from_secs_f32(HEAD_START),
    }
}

/// How long a graphics device has to have lasted for its loss to be one of
/// its own, and not one more failure of those before it.
const LASTED: Duration = Duration::from_secs(60);

/// How long to wait before the window is made again, after the graphics
/// device was lost, or could not be made, `failures` times in a row (0:
/// it was lost after it had lasted). At once the first time, as most devices
/// that are lost can be had again right away, then after pauses that grow:
/// a driver that is being updated is back within seconds or a minute, and
/// one that is not is asked after rarely enough to cost nothing.
///
/// `None`: not any more. For ever is only for a process that somebody can
/// still reach (`reachable`): the launcher, by its tray icon and by being
/// started again. The install window has neither, and would be left running
/// with nothing to see or to end it by.
fn next_try(failures: u32, reachable: bool) -> Option<Duration> {
    const PAUSES: [u64; 5] = [0, 1, 2, 5, 10];
    match PAUSES.get(failures as usize) {
        Some(secs) => Some(Duration::from_secs(*secs)),
        None => reachable.then_some(MOST_APART),
    }
}

/// The longest pause of `next_try`.
const MOST_APART: Duration = Duration::from_secs(30);

/// How long after the window came to be drawn by the software renderer,
/// where a graphics card had drawn it before, to look whether the card is
/// back; `looks` is how often that has been done. While its driver is being
/// replaced there is no card, and Windows' software renderer steps in at
/// once and is never lost in its turn: the window would go on being drawn on
/// the processor, and its wallpaper stand still, until it was next made.
/// A card is back within a few minutes, or not before the PC is started
/// again: after these looks, ten minutes in all, nothing wakes for it.
fn next_look(looks: usize) -> Option<Duration> {
    [5, 10, 20, 40, 80, 160, 320].get(looks).copied().map(Duration::from_secs)
}

/// For testing what becomes of the window when the graphics device goes.
/// HOYOMI_DEBUG_DEVICE_LOST=<n>[:<seconds>[:<m>]]: that many seconds (5)
/// after the window was first shown the device counts as lost, once, and the
/// next <n> tries to make another fail. The first <m> (0) times that a
/// graphics card is looked for after those there is none.
fn debug_loss() -> Option<(u32, Duration, u32)> {
    loss_named(&std::env::var("HOYOMI_DEBUG_DEVICE_LOST").ok()?)
}

fn loss_named(value: &str) -> Option<(u32, Duration, u32)> {
    let mut parts = value.splitn(3, ':').map(str::trim);
    let failing = parts.next()?.parse().ok()?;
    let after = parts.next().unwrap_or("5").parse().ok()?;
    let without_card = parts.next().unwrap_or("0").parse().ok()?;
    Some((failing, Duration::from_secs(after), without_card))
}

/// The answer to `App::animate`.
#[derive(Default)]
pub struct Animation {
    /// Something on screen has changed and wants showing.
    pub changed: bool,
    /// When to ask again; `None` when nothing is moving.
    pub next: Option<Instant>,
}

pub trait App {
    /// Lay out the interface.
    fn update(&mut self, ctx: &egui::Context, frame: &mut Frame<'_>);

    /// Move on what moves by itself behind the interface (the video
    /// wallpaper). When only that has changed, the interface is drawn again
    /// as it was last laid out, which costs far less than laying it out.
    fn animate(&mut self, _gfx: &mut Gfx, _now: Instant) -> Animation {
        Animation::default()
    }

    /// The window has been minimized: let go of what is only needed while
    /// it can be seen.
    fn rest(&mut self, _gfx: &mut Gfx) {}

    /// The window was asked to close while it could not be drawn
    /// (minimized), so `update` cannot be asked. Whether it goes for good
    /// or the process stays on without it, as after `Frame::hide`.
    fn closing(&mut self) -> Closing {
        Closing::Close
    }

    /// Whether the window can be made anew right now without costing anybody
    /// what they were at (a dialog, something typed), for a better device to
    /// draw it with: see `next_look`. Not asked while a list is dropped down
    /// or a mouse button held.
    fn can_be_remade(&self) -> bool {
        false
    }
}

pub enum Closing {
    Close,
    Hide,
}

enum Wake {
    /// egui wants the interface laid out again.
    Repaint { at: Instant, pass: u64 },
    /// Bring the window back, or to the front.
    Show,
    /// Something has come up that the window has to tell: its button on
    /// the taskbar says so until the window is looked at.
    Attention,
}

/// A handle with which other threads reach the event loop. With it, whether
/// the window has closed for good: the loop is there a moment longer than
/// anyone who would answer it.
#[derive(Clone)]
pub struct Waker(Arc<Mutex<EventLoopProxy<Wake>>>, Arc<AtomicBool>);

impl Waker {
    /// Show the window: made again if it was taken away, brought to the
    /// front if it is there. Returns whether there is anyone left to ask:
    /// not once the window has closed for good, as the launcher goes.
    pub fn show(&self) -> bool {
        !self.1.load(Ordering::Relaxed) && self.0.lock().send_event(Wake::Show).is_ok()
    }

    /// Have the window's button on the taskbar flash until the window is
    /// looked at: a task has ended while it was minimized or behind other
    /// windows. Nothing for the window that is being worked in, and
    /// nothing while there is no window (behind the tray icon, which says
    /// it in a notification).
    pub fn attention(&self) {
        let _ = self.0.lock().send_event(Wake::Attention);
    }
}

type Creator = Box<dyn FnMut(&Creation<'_>) -> Result<Box<dyn App>>>;

/// A window and all that lives only as long as it.
struct Live {
    // In the order they are to go: the interface, then the device, then the window.
    app: Box<dyn App>,
    state: egui_winit::State,
    ctx: egui::Context,
    info: egui::ViewportInfo,
    actions: egui::ahash::HashSet<egui_winit::ActionRequested>,
    gfx: Gfx,
    window: Window,
    hwnd: isize,
    repaint_at: Option<Instant>,
    animate_at: Option<Instant>,
    /// The window is made invisible, and shown once it has something to show.
    shown: bool,
    /// The interface gave its window another size before it was ever shown;
    /// it is drawn once more at that size first.
    resized_unseen: bool,
    /// When all this was made.
    since: Instant,
}

impl Live {
    /// Where the window is, to be made there again. `None` for a minimized
    /// one, which is nowhere that could be gone back to.
    fn placement(&self) -> Option<Placement> {
        let maximized = self.window.is_maximized();
        (self.window.is_minimized() != Some(true)).then(|| Placement {
            position: self.window.outer_position().ok().filter(|_| !maximized),
            size: (!maximized).then(|| self.window.inner_size()),
        })
    }
}

/// Where the window was when it was taken away.
#[derive(Clone, Copy)]
struct Placement {
    position: Option<PhysicalPosition<i32>>,
    /// `None`: it was maximized.
    size: Option<PhysicalSize<u32>>,
}

/// What became of a frame.
enum Outcome {
    Shown,
    Hide,
    Close,
    /// The graphics device is gone: start over.
    Lost,
}

struct Runner {
    options: Options,
    create: Creator,
    waker: Waker,
    live: Option<Live>,
    hidden: bool,
    /// Kept until a window has been shown there.
    placement: Option<Placement>,
    /// Whether the window is to come to the front when it is shown: it was
    /// asked for. One made again because its device was lost only does if
    /// that is where it was, and does not take the keyboard from a game.
    front: bool,
    /// Whether a window has been shown yet.
    opened: bool,
    /// Whether anybody outside can ask for the window: see `next_try`.
    reachable: bool,
    /// How often in a row the device was lost or could not be made.
    failures: u32,
    /// When to try again to make the window, while it cannot be made.
    retry_at: Option<Instant>,
    /// See `debug_loss`: when the device is to be lost, and how many tries
    /// are to fail after that.
    debug_lost_at: Option<Instant>,
    debug_failing: u32,
    debug_without_card: u32,
    /// Whether a graphics card has drawn the window yet. A PC without one is
    /// not asked for it again and again.
    had_card: bool,
    /// When to look for the graphics card again, while the software renderer
    /// draws in its place, and how often that was done: see `next_look`.
    look_at: Option<Instant>,
    looks: usize,
    /// A second, later pass at giving memory back after the window has gone.
    trim_at: Option<Instant>,
    error: Option<anyhow::Error>,
}

pub struct Shell {
    event_loop: EventLoop<Wake>,
    waker: Waker,
    /// Somebody has been given a handle to ask for the window with.
    reachable: std::cell::Cell<bool>,
}

impl Shell {
    pub fn new() -> Result<Self> {
        let event_loop = EventLoop::<Wake>::with_user_event().build()?;
        let waker = Waker(Arc::new(Mutex::new(event_loop.create_proxy())), Arc::default());
        Ok(Self { event_loop, waker, reachable: Default::default() })
    }

    pub fn waker(&self) -> Waker {
        self.reachable.set(true);
        self.waker.clone()
    }

    /// Show a window and run until it is closed. `create` makes the
    /// interface, again each time the window comes back after `Frame::hide`.
    pub fn run(self, options: Options, create: impl FnMut(&Creation<'_>) -> Result<Box<dyn App>> + 'static) -> Result<()> {
        let mut runner = Runner {
            options,
            create: Box::new(create),
            waker: self.waker,
            live: None,
            hidden: false,
            placement: None,
            front: true,
            opened: false,
            reachable: self.reachable.get(),
            failures: 0,
            retry_at: None,
            debug_lost_at: None,
            debug_failing: 0,
            debug_without_card: 0,
            had_card: false,
            look_at: None,
            looks: 0,
            trim_at: None,
            error: None,
        };
        self.event_loop.run_app(&mut runner)?;
        // The window goes before the caller winds down what it was showing.
        runner.live = None;
        match runner.error {
            Some(e) => Err(e),
            None => Ok(()),
        }
    }
}

/// Give back to the system the memory this process is not using right now.
/// What is needed again comes back by itself, a page at a time.
pub fn trim_memory() {
    #[cfg(windows)]
    unsafe {
        use windows_sys::Win32::System::ProcessStatus::EmptyWorkingSet;
        use windows_sys::Win32::System::Threading::GetCurrentProcess;
        EmptyWorkingSet(GetCurrentProcess());
    }
}

#[cfg(windows)]
fn to_front(hwnd: isize) {
    use windows_sys::Win32::UI::WindowsAndMessaging::SetForegroundWindow;
    unsafe { SetForegroundWindow(hwnd as _) };
}

#[cfg(not(windows))]
fn to_front(_hwnd: isize) {}

/// Ask for a folder, in Windows' own dialog. The dialog belongs to the
/// window `hwnd` (as `Creation` gives it) for as long as it is open: it
/// stays in front of that window, which takes no clicks until it has
/// closed. The interface waits here meanwhile, and a dialog that belongs
/// to no window can end up behind the very window that waits for it: that
/// one then looked stuck, with nothing in sight to say why. `None`: closed
/// without a folder chosen.
pub fn pick_folder(hwnd: isize) -> Option<std::path::PathBuf> {
    use winit::raw_window_handle::{DisplayHandle, HandleError, HasDisplayHandle, Win32WindowHandle, WindowHandle};
    struct Owner(isize);
    impl HasWindowHandle for Owner {
        fn window_handle(&self) -> std::result::Result<WindowHandle<'_>, HandleError> {
            let hwnd = std::num::NonZeroIsize::new(self.0).ok_or(HandleError::Unavailable)?;
            // The window is there for as long as the handle is used: the
            // interface that asks is the one laid out in it.
            Ok(unsafe { WindowHandle::borrow_raw(RawWindowHandle::Win32(Win32WindowHandle::new(hwnd))) })
        }
    }
    impl HasDisplayHandle for Owner {
        fn display_handle(&self) -> std::result::Result<DisplayHandle<'_>, HandleError> {
            Ok(DisplayHandle::windows())
        }
    }
    rfd::FileDialog::new().set_parent(&Owner(hwnd)).pick_folder()
}

/// The part of the window's monitor that windows may use: all of it but
/// the taskbar. The nearest monitor, for a window that is on none.
#[cfg(windows)]
fn work_area(window: &Window) -> Option<(PhysicalPosition<i32>, PhysicalSize<u32>)> {
    use windows_sys::Win32::Graphics::Gdi::{GetMonitorInfoW, MonitorFromWindow, MONITORINFO, MONITOR_DEFAULTTONEAREST};
    let RawWindowHandle::Win32(handle) = window.window_handle().ok()?.as_raw() else { return None };
    let mut info: MONITORINFO = unsafe { std::mem::zeroed() };
    info.cbSize = std::mem::size_of::<MONITORINFO>() as u32;
    let ok = unsafe {
        let monitor = MonitorFromWindow(handle.hwnd.get() as _, MONITOR_DEFAULTTONEAREST);
        GetMonitorInfoW(monitor, &mut info)
    };
    let r = info.rcWork;
    (ok != 0 && r.right > r.left && r.bottom > r.top).then(|| {
        (
            PhysicalPosition::new(r.left, r.top),
            PhysicalSize::new((r.right - r.left) as u32, (r.bottom - r.top) as u32),
        )
    })
}

#[cfg(not(windows))]
fn work_area(window: &Window) -> Option<(PhysicalPosition<i32>, PhysicalSize<u32>)> {
    let monitor = window.current_monitor()?;
    Some((monitor.position(), monitor.size()))
}

/// Where a window of `size` that is at `at` has to be for all of it to be
/// inside the work area. One too large for that starts at its corner.
fn inside(at: PhysicalPosition<i32>, size: PhysicalSize<u32>, origin: PhysicalPosition<i32>, area: PhysicalSize<u32>) -> PhysicalPosition<i32> {
    let fit = |at: i32, size: u32, origin: i32, area: u32| at.min(origin + area as i32 - size as i32).max(origin);
    PhysicalPosition::new(
        fit(at.x, size.width, origin.x, area.width),
        fit(at.y, size.height, origin.y, area.height),
    )
}

/// Move the window, which has or is about to have the size `size`, back to
/// where all of it can be seen and reached: inside `work`, the work area of
/// a monitor as `work_area` gives it.
fn keep_inside(window: &Window, size: PhysicalSize<u32>, work: Option<(PhysicalPosition<i32>, PhysicalSize<u32>)>) {
    let (Some((origin, area)), Ok(at)) = (work, window.outer_position()) else { return };
    if window.is_maximized() || window.is_minimized() == Some(true) {
        return;
    }
    let to = inside(at, size, origin, area);
    if to != at {
        window.set_outer_position(to);
    }
}

/// `keep_inside` the work area of the monitor the window is on.
fn keep_on_monitor(window: &Window, size: PhysicalSize<u32>) {
    keep_inside(window, size, work_area(window));
}

/// Whether a window of this thread is being dragged or resized by hand:
/// from the press of the mouse button to its release Windows runs that in
/// a loop of its own, and says so.
#[cfg(windows)]
fn being_moved() -> bool {
    use windows_sys::Win32::System::Threading::GetCurrentThreadId;
    use windows_sys::Win32::UI::WindowsAndMessaging::{GetGUIThreadInfo, GUITHREADINFO, GUI_INMOVESIZE};
    let mut info: GUITHREADINFO = unsafe { std::mem::zeroed() };
    info.cbSize = std::mem::size_of::<GUITHREADINFO>() as u32;
    unsafe { GetGUIThreadInfo(GetCurrentThreadId(), &mut info) != 0 && info.flags & GUI_INMOVESIZE != 0 }
}

#[cfg(not(windows))]
fn being_moved() -> bool {
    false
}

/// Whether something in the window would be let go of were it made anew at
/// this moment: a list that is dropped down, or a click half done.
fn in_hand(ctx: &egui::Context) -> bool {
    ctx.memory(|m| m.any_popup_open()) || ctx.input(|i| i.pointer.any_down())
}

impl Runner {
    fn open(&mut self, event_loop: &ActiveEventLoop) {
        let waited = self.retry_at.take().is_some();
        if let Err(e) = self.try_open(event_loop) {
            self.failed(e, event_loop);
            return;
        }
        // The first frame is drawn here and now: the window is invisible
        // until it has one, and Windows asks no invisible window to paint.
        let mut outcome = self.frame();
        if matches!(outcome, Outcome::Shown) && self.live.as_ref().is_some_and(|l| !l.shown) {
            // The interface wanted another size for its window: draw at that.
            outcome = self.frame();
        }
        if matches!(outcome, Outcome::Lost) {
            // A device that is lost before it has shown anything will not do.
            self.live = None;
            self.failed(anyhow!("the graphics device stopped working"), event_loop);
            return;
        }
        if !self.opened {
            self.opened = true;
            if let Some((failing, after, without_card)) = debug_loss() {
                self.debug_lost_at = Some(Instant::now() + after);
                self.debug_failing = failing;
                self.debug_without_card = without_card;
            }
        } else if waited {
            crate::note!("the window is back");
        }
        self.placement = None;
        self.front = true;
        self.settle(outcome, event_loop);
    }

    /// The window could not be made: the end of it at the very start, where
    /// whoever started the launcher is told why (see `main`). Later on it is
    /// tried again after a while, and everything else goes on meanwhile.
    fn failed(&mut self, e: anyhow::Error, event_loop: &ActiveEventLoop) {
        self.failures = self.failures.saturating_add(1);
        let pause = next_try(self.failures, self.reachable).filter(|_| self.opened);
        let Some(pause) = pause else {
            self.error = Some(e);
            event_loop.exit();
            return;
        };
        self.try_after(pause, &format!("the window could not be made again: {:#}", e));
    }

    /// Have the window made again after `pause`. `why` is for the log, which
    /// is not filled with the same line all night: the first of the longest
    /// pauses is the last one it tells of.
    fn try_after(&mut self, pause: Duration, why: &str) {
        if next_try(self.failures.saturating_sub(1), true) != Some(MOST_APART) {
            let from_now_on = if pause == MOST_APART { ", and so on from here" } else { "" };
            crate::note!("{}; it is tried again in {} s{}", why, pause.as_secs(), from_now_on);
        }
        let now = Instant::now();
        self.retry_at = Some(now + pause);
        // Without a window the launcher weighs next to nothing: as when it
        // goes behind its tray icon.
        self.trim_at = Some(now + Duration::from_secs(3).min(pause / 2));
    }

    fn try_open(&mut self, event_loop: &ActiveEventLoop) -> Result<()> {
        let o = &self.options;
        let mut attributes = Window::default_attributes()
            .with_title(o.title)
            .with_inner_size(LogicalSize::new(o.size[0], o.size[1]))
            .with_decorations(o.decorations)
            .with_resizable(o.resizable)
            // Told when it is shown, which is later: see `front`.
            .with_active(self.front)
            .with_visible(false);
        if let Some(min) = o.min_size {
            attributes = attributes.with_min_inner_size(LogicalSize::new(min[0], min[1]));
        }
        if !o.resizable {
            attributes = attributes.with_enabled_buttons(WindowButtons::CLOSE | WindowButtons::MINIMIZE);
        }
        #[cfg(windows)]
        {
            use winit::platform::windows::{IconExtWindows, WindowAttributesExtWindows};
            use winit::window::Icon;
            // Resource 1 is the application icon embedded by build.rs.
            if let (Ok(small), Ok(large)) = (Icon::from_resource(1, None), Icon::from_resource(1, None)) {
                attributes = attributes.with_window_icon(Some(small)).with_taskbar_icon(Some(large));
            }
        }
        if let Some(placement) = self.placement {
            // Back to where it was.
            if let Some(position) = placement.position {
                attributes = attributes.with_position(position);
            }
            attributes = match placement.size {
                Some(size) => attributes.with_inner_size(size),
                None => attributes.with_maximized(true),
            };
        } else if o.centered {
            if let Some(monitor) = event_loop.primary_monitor() {
                let scale = monitor.scale_factor();
                let (w, h) = (o.size[0] as f64 * scale, o.size[1] as f64 * scale);
                let (area, origin) = (monitor.size(), monitor.position());
                attributes = attributes.with_position(PhysicalPosition::new(
                    origin.x + ((area.width as f64 - w) / 2.0) as i32,
                    origin.y + ((area.height as f64 - h) / 2.0) as i32,
                ));
            }
        }
        let window = event_loop.create_window(attributes)?;
        // Windows may have put it partly off the screen, and where it was
        // before a stay in the tray may be a monitor that has since gone.
        keep_on_monitor(&window, window.outer_size());
        let hwnd = match window.window_handle().map_err(|e| anyhow!("{}", e))?.as_raw() {
            RawWindowHandle::Win32(h) => h.hwnd.get(),
            _ => return Err(anyhow!("not a Windows window")),
        };
        let size = window.inner_size();
        if self.opened && self.debug_failing > 0 {
            self.debug_failing -= 1;
            return Err(anyhow!("HOYOMI_DEBUG_DEVICE_LOST says so"));
        }
        let card = !self.opened || self.debug_without_card == 0;
        if !card {
            self.debug_without_card -= 1;
        }
        let gfx = Gfx::new(hwnd, [size.width, size.height], card)?;
        self.look_at = None;
        if !gfx.software() {
            self.had_card = true;
            self.looks = 0;
        } else if self.had_card {
            if self.looks == 0 {
                crate::note!("the graphics card is gone: the window is drawn without it until it is back");
            }
            self.look_at = next_look(self.looks).map(|pause| Instant::now() + pause);
            self.looks += 1;
        }

        let ctx = egui::Context::default();
        let waker = self.waker.clone();
        ctx.set_request_repaint_callback(move |info| {
            if let Some(at) = Instant::now().checked_add(wake_after(info.delay)) {
                let _ = waker.0.lock().send_event(Wake::Repaint {
                    at,
                    pass: info.current_cumulative_pass_nr,
                });
            }
        });
        let state = egui_winit::State::new(
            ctx.clone(),
            egui::ViewportId::ROOT,
            &window,
            Some(window.scale_factor() as f32),
            window.theme(),
            Some(gfx::MAX_TEXTURE_SIDE),
        );
        let app = (self.create)(&Creation { ctx: &ctx, hwnd })?;
        self.live = Some(Live {
            app,
            state,
            ctx,
            info: egui::ViewportInfo::default(),
            actions: Default::default(),
            gfx,
            window,
            hwnd,
            repaint_at: None,
            animate_at: None,
            shown: false,
            resized_unseen: false,
            since: Instant::now(),
        });
        Ok(())
    }

    /// Lay the interface out and draw it.
    fn frame(&mut self) -> Outcome {
        let Some(live) = self.live.as_mut() else { return Outcome::Shown };
        live.repaint_at = None;
        let size = live.window.inner_size();
        if live.window.is_minimized() == Some(true) || size.width == 0 || size.height == 0 {
            // Nothing to see; whatever brings the window back asks again.
            return Outcome::Shown;
        }
        if live.gfx.resize([size.width, size.height]).is_err() {
            return Outcome::Lost;
        }
        egui_winit::update_viewport_info(&mut live.info, &live.ctx, &live.window, !live.shown);
        let mut input = live.state.take_egui_input(&live.window);
        input.viewports = std::iter::once((egui::ViewportId::ROOT, live.info.clone())).collect();
        input.predicted_dt = HEAD_START;
        let closing = live.info.close_requested();
        let scale = live.window.scale_factor() as f32;
        let work = work_area(&live.window);
        let mut frame = Frame {
            gfx: &mut live.gfx,
            work_area: work.map(|(_, size)| [size.width as f32 / scale, size.height as f32 / scale]),
            moving: being_moved(),
            hide: false,
        };
        let app = &mut live.app;
        let mut output = live.ctx.run(input, |ctx| app.update(ctx, &mut frame));
        let hide = frame.hide;
        live.info.events.clear();
        live.state.handle_platform_output(&live.window, output.platform_output);
        if hide {
            return Outcome::Hide;
        }

        for (id, delta) in &output.textures_delta.set {
            live.gfx.set_texture(*id, delta);
        }
        // What egui does not do for itself: see `thai`.
        crate::thai::place_marks(&mut output.shapes, output.pixels_per_point, crate::ui::thai_font);
        let primitives = live.ctx.tessellate(output.shapes, output.pixels_per_point);
        let mut ok = live.gfx.prepare(&primitives, output.pixels_per_point).is_ok();
        drop(primitives);
        live.animate_at = live.app.animate(&mut live.gfx, Instant::now()).next;
        ok = ok && live.gfx.draw(self.options.clear);
        for id in &output.textures_delta.free {
            live.gfx.free_texture(*id);
        }
        if !ok {
            // One that is being closed is not made again for it.
            let kept = output.viewport_output.get(&egui::ViewportId::ROOT).is_some_and(|v| v.commands.contains(&egui::ViewportCommand::CancelClose));
            return if closing && !kept { Outcome::Close } else { Outcome::Lost };
        }
        // What the interface asked of its window: move, resize, minimize, close.
        let mut cancelled = false;
        let mut resized_now = false;
        if let Some(viewport) = output.viewport_output.remove(&egui::ViewportId::ROOT) {
            cancelled = viewport.commands.contains(&egui::ViewportCommand::CancelClose);
            let resized = viewport.commands.iter().rev().find_map(|c| match c {
                egui::ViewportCommand::InnerSize(size) => Some(*size * output.pixels_per_point),
                _ => None,
            });
            let resized = resized.map(|size| PhysicalSize::new(size.x.round() as u32, size.y.round() as u32));
            let maximized = live.window.is_maximized();
            if let Some(size) = resized {
                // Inside the monitor the interface chose the size for, and
                // put there before it is given the size. Asked afterwards
                // which monitor it is on, a window that straddles two may
                // answer with the other one, the smaller size having left
                // the larger part of it there: it would be taken back to
                // the monitor it was dragged away from.
                keep_inside(&live.window, size, work);
                resized_now = true;
            }
            egui_winit::process_viewport_commands(&live.ctx, &mut live.info, viewport.commands, &live.window, &mut live.actions);
            live.actions.clear();
            if let (Some(size), true) = (resized, maximized) {
                // A maximized window has no place of its own to be put
                // right in: it is only now, the commands having taken it
                // out of that, back where it was before it was maximized,
                // and at a size that may reach past the screen from there.
                keep_inside(&live.window, size, work);
            }
        }
        if !live.shown {
            if resized_now && !live.resized_unseen {
                // Not shown at a size it is about to leave: see `open`.
                live.resized_unseen = true;
            } else {
                live.shown = true;
                live.window.set_visible(true);
                if self.front {
                    to_front(live.hwnd);
                }
            }
        }
        if closing && !cancelled {
            Outcome::Close
        } else {
            Outcome::Shown
        }
    }

    /// Let go of the window, for it to be made again where it is. Returns
    /// when it had been made.
    fn take_down(&mut self) -> Option<Instant> {
        let live = self.live.take()?;
        self.placement = live.placement();
        self.front = live.window.has_focus();
        Some(live.since)
    }

    fn settle(&mut self, outcome: Outcome, event_loop: &ActiveEventLoop) {
        match outcome {
            Outcome::Shown => {}
            Outcome::Hide => {
                if let Some(live) = self.live.take() {
                    self.placement = live.placement();
                }
                self.hidden = true;
                trim_memory();
                // The graphics driver lets go of some of its memory a little later.
                self.trim_at = Some(Instant::now() + Duration::from_secs(3));
            }
            Outcome::Close => {
                // Said first: whoever asks for the window from here on (a
                // launcher started while this one goes) is not to be told
                // that it is coming.
                self.waker.1.store(true, Ordering::Relaxed);
                // Out of sight at once. The window itself only goes when a
                // message is read that nobody reads once the loop has ended,
                // and whoever called `run` may take seconds to wind down:
                // a closed window stood there for as long, answering nothing.
                if let Some(live) = self.live.as_ref() {
                    live.window.set_visible(false);
                }
                self.live = None;
                event_loop.exit();
            }
            Outcome::Lost => {
                if let Some(since) = self.take_down() {
                    self.failures = match since.elapsed() >= LASTED {
                        true => 0,
                        // Hardly made and gone again, with a frame or two in
                        // between: were it made again at once, that could go
                        // on without a pause.
                        false => self.failures.saturating_add(1),
                    };
                }
                match next_try(self.failures, self.reachable) {
                    Some(Duration::ZERO) => {
                        crate::note!("the graphics device is gone: the window is made again");
                        self.open(event_loop);
                    }
                    Some(pause) => self.try_after(pause, "the graphics device is gone"),
                    None => {
                        self.error = Some(anyhow!("the graphics device stopped working"));
                        event_loop.exit();
                    }
                }
            }
        }
    }
}

impl ApplicationHandler<Wake> for Runner {
    fn resumed(&mut self, event_loop: &ActiveEventLoop) {
        if self.live.is_none() && !self.hidden && self.error.is_none() {
            self.open(event_loop);
        }
    }

    fn window_event(&mut self, event_loop: &ActiveEventLoop, id: WindowId, event: WindowEvent) {
        // Not what is still to come of a window that this one has replaced.
        let Some(live) = self.live.as_mut().filter(|live| live.window.id() == id) else { return };
        let mut repaint = false;
        match &event {
            WindowEvent::RedrawRequested => {
                let outcome = self.frame();
                self.settle(outcome, event_loop);
                return;
            }
            WindowEvent::Resized(size) => {
                if size.width == 0 || size.height == 0 || live.window.is_minimized() == Some(true) {
                    // Minimized (as after starting a game): nothing is drawn
                    // until it comes back, so let the memory go meanwhile.
                    live.app.rest(&mut live.gfx);
                    live.animate_at = None;
                    trim_memory();
                }
                repaint = true;
            }
            WindowEvent::CloseRequested => {
                // The interface decides: close, or stay behind the tray icon.
                if live.window.is_minimized() == Some(true) {
                    // Nothing is laid out while minimized (closed from the
                    // taskbar, say), so it is asked directly.
                    let outcome = match live.app.closing() {
                        Closing::Close => Outcome::Close,
                        Closing::Hide => Outcome::Hide,
                    };
                    self.settle(outcome, event_loop);
                    return;
                }
                live.info.events.push(egui::ViewportEvent::Close);
                repaint = true;
            }
            _ => {}
        }
        if live.state.on_window_event(&live.window, &event).repaint || repaint {
            live.window.request_redraw();
        }
    }

    fn user_event(&mut self, event_loop: &ActiveEventLoop, event: Wake) {
        match event {
            Wake::Repaint { at, pass } => {
                if let Some(live) = self.live.as_mut() {
                    // A request from before the last layout has been answered by it.
                    let now = live.ctx.cumulative_pass_nr();
                    if now == pass || now == pass + 1 {
                        live.repaint_at = Some(live.repaint_at.map_or(at, |t| t.min(at)));
                    }
                }
            }
            Wake::Show => match self.live.as_ref() {
                Some(live) => {
                    if live.window.is_minimized() == Some(true) {
                        live.window.set_minimized(false);
                    }
                    to_front(live.hwnd);
                }
                // Asked for a moment before it closed for good: no more.
                None if self.waker.1.load(Ordering::Relaxed) => {}
                // Also while it is waited to be made again: somebody is
                // there to see it now, so at once, and soon again if that
                // fails.
                None => {
                    self.hidden = false;
                    self.trim_at = None;
                    self.front = true;
                    self.failures = 0;
                    self.open(event_loop);
                }
            },
            Wake::Attention => {
                if let Some(live) = self.live.as_ref() {
                    live.window.request_user_attention(Some(winit::window::UserAttentionType::Informational));
                }
            }
        }
    }

    fn about_to_wait(&mut self, event_loop: &ActiveEventLoop) {
        if self.retry_at.is_some_and(|at| at <= Instant::now()) {
            self.trim_at = None;
            self.open(event_loop);
        }
        let now = Instant::now();
        let mut lost = false;
        let mut card_back = false;
        let mut next: Option<Instant> = None;
        let mut sooner = |at: Option<Instant>| {
            if let Some(at) = at {
                next = Some(next.map_or(at, |n: Instant| n.min(at)));
            }
        };
        if let Some(live) = self.live.as_mut() {
            let due = |at: Option<Instant>| at.is_some_and(|t| t <= now);
            if due(live.animate_at) {
                live.animate_at = None;
                if live.shown && live.window.is_minimized() != Some(true) {
                    let animation = live.app.animate(&mut live.gfx, now);
                    live.animate_at = animation.next;
                    // A layout that is due as well draws the change itself.
                    if animation.changed && !due(live.repaint_at) {
                        lost = !live.gfx.draw(self.options.clear);
                    }
                }
            }
            if due(live.repaint_at) {
                live.repaint_at = None;
                live.window.request_redraw();
            }
            if let Some(at) = live.gfx.settle_due() {
                if at <= now {
                    live.gfx.settle();
                    if live.window.is_minimized() == Some(true) {
                        trim_memory();
                    }
                }
            }
            sooner(live.gfx.settle_due());
            sooner(live.repaint_at);
            sooner(live.animate_at);
            if let Some(at) = self.look_at {
                if at > now {
                    sooner(Some(at));
                } else if live.shown && live.window.is_minimized() != Some(true) && !being_moved() && !in_hand(&live.ctx) && live.app.can_be_remade() {
                    if self.debug_without_card > 0 {
                        self.debug_without_card -= 1;
                    } else {
                        card_back = gfx::card_there();
                    }
                    self.look_at = next_look(self.looks).filter(|_| !card_back).map(|pause| Instant::now() + pause);
                    self.looks += 1;
                    sooner(self.look_at);
                }
                // Otherwise with the next thing that happens in the window
                // or to it, and nothing wakes for it until then.
            }
            if let Some(at) = self.debug_lost_at {
                if at <= now {
                    self.debug_lost_at = None;
                    lost = true;
                } else {
                    sooner(Some(at));
                }
            }
        }
        sooner(self.retry_at);
        if let Some(at) = self.trim_at {
            if at <= now {
                self.trim_at = None;
                trim_memory();
            } else {
                sooner(Some(at));
            }
        }
        event_loop.set_control_flow(match next {
            Some(at) => ControlFlow::WaitUntil(at),
            None => ControlFlow::Wait,
        });
        if lost {
            self.settle(Outcome::Lost, event_loop);
            // What to wait for was worked out above for a window that is
            // gone: it is worked out once more.
            event_loop.set_control_flow(ControlFlow::WaitUntil(now));
        } else if card_back {
            crate::note!("the graphics card is back: the window is made again to be drawn by it");
            self.take_down();
            self.open(event_loop);
            event_loop.set_control_flow(ControlFlow::WaitUntil(now));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_layout_asked_for_after_a_while_comes_when_it_was_asked_for() {
        // What egui makes of a wait: a sixtieth of a second less.
        let asked = |wait: Duration| wait.saturating_sub(Duration::from_secs_f32(HEAD_START));
        for wait in [Duration::from_millis(250), Duration::from_secs(6), Duration::from_millis(17)] {
            let after = wake_after(asked(wait));
            assert!(after >= wait && after - wait < Duration::from_micros(10), "{:?} for {:?}", after, wait);
        }
        // Wanted now.
        assert_eq!(wake_after(Duration::ZERO), Duration::ZERO);
    }

    #[test]
    fn a_device_that_is_lost_is_made_again_at_once_and_then_after_growing_pauses() {
        let secs = |failures, reachable| next_try(failures, reachable).map(|pause| pause.as_secs());
        // Lost after it had lasted: made again right away.
        assert_eq!(secs(0, true), Some(0));
        assert_eq!((1..=7).map(|n| secs(n, true).unwrap()).collect::<Vec<_>>(), [1, 2, 5, 10, 30, 30, 30]);
        // For as long as it takes, and never without a pause.
        assert_eq!(secs(u32::MAX, true), Some(30));
        // A process nobody could reach does not wait for ever.
        assert_eq!((0..=4).map(|n| secs(n, false)).collect::<Vec<_>>(), (0..=4).map(|n| secs(n, true)).collect::<Vec<_>>());
        assert_eq!(secs(5, false), None);
    }

    #[test]
    fn a_graphics_card_that_went_is_looked_for_for_some_minutes_and_no_longer() {
        let looks: Vec<u64> = (0..).map_while(next_look).map(|pause| pause.as_secs()).collect();
        assert!(looks.is_sorted() && looks[0] == 5, "{:?}", looks);
        assert!((300..=900).contains(&looks.iter().sum::<u64>()), "{:?}", looks);
        assert_eq!(next_look(usize::MAX), None);
    }

    #[test]
    fn a_window_with_a_list_dropped_down_or_a_click_half_done_is_not_made_anew() {
        let ctx = egui::Context::default();
        let button = |pressed| egui::Event::PointerButton { pos: egui::pos2(5.0, 5.0), button: egui::PointerButton::Primary, pressed, modifiers: Default::default() };
        let lay_out = |events| drop(ctx.run(egui::RawInput { events, ..Default::default() }, |_| {}));
        lay_out(Vec::new());
        assert!(!in_hand(&ctx));
        lay_out(vec![button(true)]);
        assert!(in_hand(&ctx));
        lay_out(vec![button(false)]);
        assert!(!in_hand(&ctx));
        ctx.memory_mut(|m| m.open_popup(egui::Id::new("servers")));
        assert!(in_hand(&ctx));
        ctx.memory_mut(|m| m.close_popup());
        assert!(!in_hand(&ctx));
    }

    #[test]
    fn a_loss_for_testing_is_so_many_tries_after_so_many_seconds() {
        assert_eq!(loss_named("3"), Some((3, Duration::from_secs(5), 0)));
        assert_eq!(loss_named("0:12"), Some((0, Duration::from_secs(12), 0)));
        assert_eq!(loss_named("0:12:2"), Some((0, Duration::from_secs(12), 2)));
        for no in ["", "x", "1:", ":4", "-1", "1:2:", "1:2:3:4"] {
            assert_eq!(loss_named(no), None, "{:?}", no);
        }
    }

    #[test]
    fn a_window_is_brought_back_inside_the_work_area() {
        let p = PhysicalPosition::new;
        let s = PhysicalSize::new;
        // A second monitor to the left of the first, taskbar at its bottom.
        let (origin, area) = (p(-1920, 0), s(1920, 1032));
        assert_eq!(inside(p(-1800, 100), s(1280, 720), origin, area), p(-1800, 100), "already inside");
        assert_eq!(inside(p(-600, 500), s(1280, 720), origin, area), p(-1280, 312), "over the right and bottom edge");
        assert_eq!(inside(p(-2500, -50), s(1280, 720), origin, area), p(-1920, 0), "over the left and top edge");
        assert_eq!(inside(p(5000, 5000), s(1280, 720), origin, area), p(-1280, 312), "on a monitor that is gone");
        assert_eq!(inside(p(-1000, 400), s(1920, 1080), origin, area), p(-1920, 0), "too large: from the corner");
    }
}
