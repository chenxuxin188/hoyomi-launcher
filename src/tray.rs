//! Notification-area (tray) icon.
//!
//! Runs on its own thread with a hidden window and a plain Win32 message loop,
//! so it keeps working while the launcher has no main window: closing that
//! window to the tray takes it away altogether (see `shell`), and the icon
//! is what asks for it back.

use crate::app::Shared;
use crate::shell::Waker;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

pub struct Tray {
    /// Brings the main window back.
    waker: Waker,
    hidden: AtomicBool,
    /// The "still running in the background" hint is shown once per run.
    hinted: AtomicBool,
    shared: Arc<Shared>,
}

impl Tray {
    pub fn is_hidden(&self) -> bool {
        self.hidden.load(Ordering::Relaxed)
    }
}

/// What a click on a notification opens, besides the window.
pub enum Open {
    /// The game `key`, on the server where it has the id `id`.
    Game { key: String, id: String },
    /// The launcher's own update, in its settings.
    Update,
}

#[cfg(windows)]
mod imp {
    use super::*;
    use crate::i18n::tr;
    use crate::settings::Lang;
    use crate::task::Phase;
    use crate::util::fmt_speed;
    use std::collections::HashMap;
    use std::sync::atomic::AtomicIsize;
    use std::sync::OnceLock;
    use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, WPARAM};
    use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows_sys::Win32::UI::Shell::{
        Shell_NotifyIconW, NIF_ICON, NIF_INFO, NIF_MESSAGE, NIF_TIP, NIIF_INFO, NIM_ADD, NIM_DELETE,
        NIM_MODIFY, NIN_BALLOONUSERCLICK, NOTIFYICONDATAW,
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::*;

    const WM_TRAY: u32 = WM_APP + 1;
    /// From the UI thread: the main window has gone.
    const MSG_HIDE: u32 = WM_APP + 4;
    /// From anywhere: a task has been started.
    const MSG_TASK: u32 = WM_APP + 5;
    const ICON_ID: u32 = 1;
    const TIMER_ID: usize = 1;
    const CMD_SHOW: usize = 1;
    const CMD_QUIT: usize = 2;

    static TRAY: OnceLock<Arc<Tray>> = OnceLock::new();
    static TRAY_HWND: AtomicIsize = AtomicIsize::new(0);
    static TASKBAR_CREATED: OnceLock<u32> = OnceLock::new();
    /// What a click on the notification last shown is to open: see `announce`.
    static OPENS: parking_lot::Mutex<Option<Open>> = parking_lot::Mutex::new(None);

    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(Some(0)).collect()
    }

    fn copy_to(dst: &mut [u16], s: &str) {
        let n = dst.len() - 1;
        let mut i = 0;
        for u in s.encode_utf16().take(n) {
            dst[i] = u;
            i += 1;
        }
        dst[i] = 0;
    }

    fn lang(tray: &Tray) -> Lang {
        tray.shared.settings.lock().language
    }

    fn base_data() -> NOTIFYICONDATAW {
        let mut d: NOTIFYICONDATAW = unsafe { std::mem::zeroed() };
        d.cbSize = std::mem::size_of::<NOTIFYICONDATAW>() as u32;
        d.hWnd = TRAY_HWND.load(Ordering::Relaxed) as HWND;
        d.uID = ICON_ID;
        d
    }

    fn add_icon() {
        let mut d = base_data();
        d.uFlags = NIF_MESSAGE | NIF_ICON | NIF_TIP;
        d.uCallbackMessage = WM_TRAY;
        d.hIcon = unsafe {
            // Resource 1 is the application icon embedded by build.rs.
            let icon = LoadImageW(
                GetModuleHandleW(std::ptr::null()),
                // MAKEINTRESOURCE(1): a number where a name could be.
                std::ptr::without_provenance(1),
                IMAGE_ICON,
                GetSystemMetrics(SM_CXSMICON),
                GetSystemMetrics(SM_CYSMICON),
                0,
            );
            if icon.is_null() {
                LoadIconW(std::ptr::null_mut(), IDI_APPLICATION)
            } else {
                icon
            }
        };
        copy_to(&mut d.szTip, "hoyoMI Launcher");
        unsafe { Shell_NotifyIconW(NIM_ADD, &d) };
    }

    fn set_tip(text: &str) {
        let mut d = base_data();
        d.uFlags = NIF_TIP;
        copy_to(&mut d.szTip, text);
        unsafe { Shell_NotifyIconW(NIM_MODIFY, &d) };
    }

    fn balloon(title: &str, text: &str) {
        // A click on this one opens the window and nothing in particular.
        *OPENS.lock() = None;
        let mut d = base_data();
        d.uFlags = NIF_INFO;
        d.dwInfoFlags = NIIF_INFO;
        copy_to(&mut d.szInfoTitle, title);
        copy_to(&mut d.szInfo, text);
        unsafe { Shell_NotifyIconW(NIM_MODIFY, &d) };
    }

    impl Tray {
        /// The main window is being taken away; the launcher keeps running
        /// behind the tray icon. Called on the UI thread.
        pub fn went_away(&self) {
            self.hidden.store(true, Ordering::Relaxed);
            unsafe { PostMessageW(TRAY_HWND.load(Ordering::Relaxed) as HWND, MSG_HIDE, 0, 0) };
        }

        /// Say, the first time, that the launcher has not exited.
        fn hint(&self) {
            if !self.hinted.swap(true, Ordering::Relaxed) {
                let l = lang(self);
                balloon(
                    tr(l, "hoyoMI Launcher 仍在运行", "hoyoMI Launcher is still running"),
                    tr(
                        l,
                        "下载会在后台继续。点击托盘图标可重新打开。",
                        "Downloads continue in the background. Click the tray icon to open it again.",
                    ),
                );
            }
        }

        pub fn show_main(&self) {
            self.hidden.store(false, Ordering::Relaxed);
            self.waker.show();
        }

        /// A notification was clicked: the window comes back, at what the
        /// notification was about where it said (see `announce`).
        fn open_notice(&self) {
            match OPENS.lock().take() {
                Some(Open::Game { key, id }) => self.shared.show_game(&key, &id),
                Some(Open::Update) => self.shared.show_update(),
                None => {}
            }
            self.show_main();
        }

        /// Stop downloads cleanly (the resume journal is flushed) and exit.
        /// `handing_over`: a launcher that starts in this one's place has
        /// asked, and is left the downloads to go on with.
        fn quit(&self, handing_over: bool) -> ! {
            unsafe { Shell_NotifyIconW(NIM_DELETE, &base_data()) };
            let timeout = std::time::Duration::from_secs(3);
            match handing_over {
                true => self.shared.shutdown_handing_over(timeout),
                false => self.shared.shutdown(timeout),
            }
            std::process::exit(0)
        }
    }

    /// Tooltip text and completion notices, refreshed on a timer for as
    /// long as a task is under way, and Windows kept awake for as long as one
    /// is at work (see `awake`). Returns whether one still is under way.
    fn refresh(tray: &Tray, last: &mut HashMap<String, Phase>, last_tip: &mut String) -> bool {
        let mut active = false;
        let mut working = false;
        let l = lang(tray);
        let mut tip = String::from("hoyoMI Launcher");
        let mut finished: Vec<Phase> = Vec::new();
        {
            let tasks = tray.shared.tasks.lock();
            for (id, t) in tasks.iter() {
                let phase = t.phase();
                active |= !phase.is_final();
                working |= crate::awake::at_work(phase, t.is_paused());
                if let Some(prev) = last.insert(id.clone(), phase) {
                    if !prev.is_final() && matches!(phase, Phase::Done | Phase::Failed) {
                        finished.push(phase);
                    }
                }
                if phase == Phase::Downloading {
                    let speed = t.progress.speed.load(Ordering::Relaxed);
                    tip = format!(
                        "hoyoMI Launcher\n{} {:.1}% · {}",
                        tr(l, "下载中", "Downloading"),
                        t.progress.fraction() * 100.0,
                        fmt_speed(speed)
                    );
                } else if !phase.is_final() && !tip.contains('\n') {
                    tip = format!("hoyoMI Launcher\n{}", tr(l, "正在准备…", "Preparing…"));
                }
            }
            last.retain(|id, _| tasks.contains_key(id));
        }
        crate::awake::keep(working);
        if tip != *last_tip {
            set_tip(&tip);
            *last_tip = tip;
        }
        if tray.is_hidden() {
            for phase in finished {
                let text = match phase {
                    Phase::Done => tr(l, "任务已完成。", "Task finished."),
                    _ => tr(l, "任务失败，打开启动器查看原因。", "Task failed. Open the launcher for details."),
                };
                balloon("hoyoMI Launcher", text);
            }
        }
        active
    }

    fn menu(hwnd: HWND, tray: &Tray) {
        let l = lang(tray);
        unsafe {
            let menu = CreatePopupMenu();
            if menu.is_null() {
                return;
            }
            let show = wide(tr(l, "显示主窗口", "Open hoyoMI Launcher"));
            let quit = wide(tr(l, "退出", "Quit"));
            AppendMenuW(menu, MF_STRING, CMD_SHOW, show.as_ptr());
            AppendMenuW(menu, MF_SEPARATOR, 0, std::ptr::null());
            AppendMenuW(menu, MF_STRING, CMD_QUIT, quit.as_ptr());
            let mut pt = POINT { x: 0, y: 0 };
            GetCursorPos(&mut pt);
            // Required so the menu closes when the user clicks elsewhere.
            SetForegroundWindow(hwnd);
            let cmd = TrackPopupMenu(
                menu,
                TPM_RETURNCMD | TPM_NONOTIFY | TPM_RIGHTBUTTON,
                pt.x,
                pt.y,
                0,
                hwnd,
                std::ptr::null(),
            );
            DestroyMenu(menu);
            match cmd as usize {
                CMD_SHOW => tray.show_main(),
                CMD_QUIT => tray.quit(false),
                _ => {}
            }
        }
    }

    unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
        thread_local! {
            static STATE: std::cell::RefCell<(HashMap<String, Phase>, String)> =
                std::cell::RefCell::new((HashMap::new(), String::new()));
        }
        let Some(tray) = TRAY.get() else {
            return DefWindowProcW(hwnd, msg, wparam, lparam);
        };
        match msg {
            WM_TRAY => {
                match lparam as u32 {
                    WM_LBUTTONUP | WM_LBUTTONDBLCLK => tray.show_main(),
                    WM_RBUTTONUP | WM_CONTEXTMENU => menu(hwnd, tray),
                    NIN_BALLOONUSERCLICK => tray.open_notice(),
                    _ => {}
                }
                0
            }
            WM_TIMER | MSG_TASK => {
                let active = STATE.with(|s| {
                    let mut s = s.borrow_mut();
                    let (last, tip) = &mut *s;
                    refresh(tray, last, tip)
                });
                // Nothing to report on while no task runs: the launcher in
                // the tray then does not wake up at all.
                unsafe {
                    if active {
                        SetTimer(hwnd, TIMER_ID, 2000, None);
                    } else {
                        KillTimer(hwnd, TIMER_ID);
                    }
                }
                0
            }
            MSG_HIDE => {
                // The window may have been asked back in the meantime.
                if tray.is_hidden() {
                    tray.hint();
                }
                0
            }
            // Sent by a second launcher process; see `instance`.
            crate::instance::MSG_SHOW => {
                tray.show_main();
                0
            }
            crate::instance::MSG_QUIT => tray.quit(wparam == crate::instance::HANDING_OVER),
            _ if Some(&msg) == TASKBAR_CREATED.get() => {
                // Explorer restarted: the icon has to be added again.
                add_icon();
                0
            }
            _ => DefWindowProcW(hwnd, msg, wparam, lparam),
        }
    }

    pub fn start(shared: Arc<Shared>, waker: Waker) -> Arc<Tray> {
        let tray = Arc::new(Tray {
            waker,
            hidden: AtomicBool::new(false),
            hinted: AtomicBool::new(false),
            shared,
        });
        let _ = TRAY.set(tray.clone());
        let _ = std::thread::Builder::new().name("hoyomi-tray".into()).spawn(|| unsafe {
            let class = wide(crate::instance::TRAY_CLASS);
            let title = wide(&crate::instance::tray_title());
            let hinst = GetModuleHandleW(std::ptr::null());
            let mut wc: WNDCLASSW = std::mem::zeroed();
            wc.lpfnWndProc = Some(wndproc);
            wc.hInstance = hinst;
            wc.lpszClassName = class.as_ptr();
            RegisterClassW(&wc);
            let _ = TASKBAR_CREATED.set(RegisterWindowMessageW(wide("TaskbarCreated").as_ptr()));
            // A hidden top-level window (not message-only): it has to receive
            // the TaskbarCreated broadcast.
            let hwnd = CreateWindowExW(
                0,
                class.as_ptr(),
                title.as_ptr(),
                0,
                0,
                0,
                0,
                0,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                hinst,
                std::ptr::null(),
            );
            if hwnd.is_null() {
                return;
            }
            TRAY_HWND.store(hwnd as isize, Ordering::Relaxed);
            add_icon();
            let mut msg: MSG = std::mem::zeroed();
            while GetMessageW(&mut msg, std::ptr::null_mut(), 0, 0) > 0 {
                TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        });
        tray
    }

    /// A task has been started: the icon reports on it until it has ended.
    pub fn task_started() {
        let hwnd = TRAY_HWND.load(Ordering::Relaxed);
        if hwnd != 0 {
            unsafe { PostMessageW(hwnd as HWND, MSG_TASK, 0, 0) };
        }
    }

    /// Say `text` in a notification of the icon's, from any thread. A click
    /// on it brings the window back, at `open` if that is given.
    pub fn announce(text: &str, open: Option<Open>) {
        if TRAY_HWND.load(Ordering::Relaxed) == 0 {
            return;
        }
        balloon("hoyoMI Launcher", text);
        *OPENS.lock() = open;
    }

    /// Remove the icon; called when the launcher exits normally.
    pub fn remove() {
        if TRAY_HWND.load(Ordering::Relaxed) != 0 {
            unsafe { Shell_NotifyIconW(NIM_DELETE, &base_data()) };
        }
    }
}

#[cfg(windows)]
pub use imp::{announce, remove, start, task_started};

#[cfg(not(windows))]
impl Tray {
    pub fn went_away(&self) {}
    pub fn show_main(&self) {}
}

#[cfg(not(windows))]
pub fn start(shared: Arc<Shared>, waker: Waker) -> Arc<Tray> {
    Arc::new(Tray {
        waker,
        hidden: AtomicBool::new(false),
        hinted: AtomicBool::new(false),
        shared,
    })
}

#[cfg(not(windows))]
pub fn remove() {}

#[cfg(not(windows))]
pub fn task_started() {}

#[cfg(not(windows))]
pub fn announce(_text: &str, _open: Option<Open>) {}
