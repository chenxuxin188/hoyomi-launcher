//! The window and its event loop.
//!
//! The interface is redrawn only when something asks for it, so an idle
//! window costs nothing. The window can also go away altogether while the
//! process stays (the launcher behind its tray icon): then the window, the
//! graphics device and everything the interface had loaded are given back to
//! the system, and made again when the window is asked for.

use crate::gfx::{self, Gfx};
use anyhow::{anyhow, Result};
use parking_lot::Mutex;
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
    hide: bool,
}

impl Frame<'_> {
    /// Take the window away and keep the process: see the module's text.
    pub fn hide(&mut self) {
        self.hide = true;
    }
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
}

/// A handle with which other threads reach the event loop.
#[derive(Clone)]
pub struct Waker(Arc<Mutex<EventLoopProxy<Wake>>>);

impl Waker {
    /// Show the window: made again if it was taken away, brought to the
    /// front if it is there.
    pub fn show(&self) {
        let _ = self.0.lock().send_event(Wake::Show);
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
}

/// Where the window was when it was taken away.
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
    placement: Option<Placement>,
    /// A second, later pass at giving memory back after the window has gone.
    trim_at: Option<Instant>,
    error: Option<anyhow::Error>,
}

pub struct Shell {
    event_loop: EventLoop<Wake>,
    waker: Waker,
}

impl Shell {
    pub fn new() -> Result<Self> {
        let event_loop = EventLoop::<Wake>::with_user_event().build()?;
        let waker = Waker(Arc::new(Mutex::new(event_loop.create_proxy())));
        Ok(Self { event_loop, waker })
    }

    pub fn waker(&self) -> Waker {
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
/// where all of it can be seen and reached.
fn keep_on_monitor(window: &Window, size: PhysicalSize<u32>) {
    let (Some((origin, area)), Ok(at)) = (work_area(window), window.outer_position()) else { return };
    if window.is_maximized() || window.is_minimized() == Some(true) {
        return;
    }
    let to = inside(at, size, origin, area);
    if to != at {
        window.set_outer_position(to);
    }
}

impl Runner {
    fn open(&mut self, event_loop: &ActiveEventLoop) {
        if let Err(e) = self.try_open(event_loop) {
            self.error = Some(e);
            event_loop.exit();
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
            self.error = Some(anyhow!("the graphics device stopped working"));
            event_loop.exit();
            return;
        }
        self.settle(outcome, event_loop);
    }

    fn try_open(&mut self, event_loop: &ActiveEventLoop) -> Result<()> {
        let o = &self.options;
        let mut attributes = Window::default_attributes()
            .with_title(o.title)
            .with_inner_size(LogicalSize::new(o.size[0], o.size[1]))
            .with_decorations(o.decorations)
            .with_resizable(o.resizable)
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
        if let Some(placement) = self.placement.take() {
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
        let gfx = Gfx::new(hwnd, [size.width, size.height])?;

        let ctx = egui::Context::default();
        let waker = self.waker.clone();
        ctx.set_request_repaint_callback(move |info| {
            if let Some(at) = Instant::now().checked_add(info.delay) {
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
        let closing = live.info.close_requested();
        let scale = live.window.scale_factor() as f32;
        let mut frame = Frame {
            gfx: &mut live.gfx,
            work_area: work_area(&live.window).map(|(_, size)| [size.width as f32 / scale, size.height as f32 / scale]),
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
        let primitives = live.ctx.tessellate(output.shapes, output.pixels_per_point);
        let mut ok = live.gfx.prepare(&primitives, output.pixels_per_point).is_ok();
        drop(primitives);
        live.animate_at = live.app.animate(&mut live.gfx, Instant::now()).next;
        ok = ok && live.gfx.draw(self.options.clear);
        for id in &output.textures_delta.free {
            live.gfx.free_texture(*id);
        }
        if !ok {
            return Outcome::Lost;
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
            egui_winit::process_viewport_commands(&live.ctx, &mut live.info, viewport.commands, &live.window, &mut live.actions);
            live.actions.clear();
            if let Some(size) = resized {
                keep_on_monitor(&live.window, PhysicalSize::new(size.x.round() as u32, size.y.round() as u32));
                resized_now = true;
            }
        }
        if !live.shown {
            if resized_now && !live.resized_unseen {
                // Not shown at a size it is about to leave: see `open`.
                live.resized_unseen = true;
            } else {
                live.shown = true;
                live.window.set_visible(true);
                to_front(live.hwnd);
            }
        }
        if closing && !cancelled {
            Outcome::Close
        } else {
            Outcome::Shown
        }
    }

    fn settle(&mut self, outcome: Outcome, event_loop: &ActiveEventLoop) {
        match outcome {
            Outcome::Shown => {}
            Outcome::Hide => {
                if let Some(live) = self.live.take() {
                    let maximized = live.window.is_maximized();
                    // A minimized window is nowhere that could be gone back to.
                    self.placement = (live.window.is_minimized() != Some(true)).then(|| Placement {
                        position: live.window.outer_position().ok().filter(|_| !maximized),
                        size: (!maximized).then(|| live.window.inner_size()),
                    });
                }
                self.hidden = true;
                trim_memory();
                // The graphics driver lets go of some of its memory a little later.
                self.trim_at = Some(Instant::now() + Duration::from_secs(3));
            }
            Outcome::Close => {
                self.live = None;
                event_loop.exit();
            }
            Outcome::Lost => {
                self.live = None;
                self.open(event_loop);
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

    fn window_event(&mut self, event_loop: &ActiveEventLoop, _id: WindowId, event: WindowEvent) {
        let Some(live) = self.live.as_mut() else { return };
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
                None => {
                    self.hidden = false;
                    self.trim_at = None;
                    self.open(event_loop);
                }
            },
        }
    }

    fn about_to_wait(&mut self, event_loop: &ActiveEventLoop) {
        let now = Instant::now();
        let mut lost = false;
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
        }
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
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
