//! Notification-area (tray) icon.
//!
//! Runs on its own thread with a hidden window and a plain Win32 message loop,
//! so it keeps working while the main window is out of sight and the UI is
//! not being painted.
//!
//! "Hiding" the main window moves it off the screen and takes it out of the
//! taskbar and Alt+Tab; it is not hidden in the Win32 sense. A truly hidden
//! window gets no paint messages, and the UI framework (eframe 0.31) then
//! spins a CPU core waiting for the repaint it asked for.

use crate::app::Shared;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

pub struct Tray {
    /// The launcher's main window.
    main: isize,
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

#[cfg(windows)]
mod imp {
    use super::*;
    use crate::settings::Lang;
    use crate::task::Phase;
    use crate::util::fmt_speed;
    use std::collections::HashMap;
    use std::sync::atomic::AtomicIsize;
    use std::sync::OnceLock;
    use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
    use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows_sys::Win32::UI::Shell::{
        Shell_NotifyIconW, NIF_ICON, NIF_INFO, NIF_MESSAGE, NIF_TIP, NIIF_INFO, NIM_ADD, NIM_DELETE,
        NIM_MODIFY, NOTIFYICONDATAW,
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::*;

    const WM_TRAY: u32 = WM_APP + 1;
    /// From the UI thread: take the main window out of sight.
    const MSG_HIDE: u32 = WM_APP + 4;
    /// Far outside any monitor; the same spot Windows parks minimized windows at.
    const AWAY: i32 = -32000;
    const ICON_ID: u32 = 1;
    const TIMER_ID: usize = 1;
    const CMD_SHOW: usize = 1;
    const CMD_QUIT: usize = 2;

    static TRAY: OnceLock<Arc<Tray>> = OnceLock::new();
    static TRAY_HWND: AtomicIsize = AtomicIsize::new(0);
    static TASKBAR_CREATED: OnceLock<u32> = OnceLock::new();
    /// Placement and extended style of the main window while it is parked.
    static PARKED: parking_lot::Mutex<Option<(WINDOWPLACEMENT, isize)>> = parking_lot::Mutex::new(None);

    const NO_MOVE: u32 = SWP_NOZORDER | SWP_NOACTIVATE | SWP_FRAMECHANGED;

    /// Move the main window off the screen and drop its taskbar button.
    fn park(hwnd: HWND) {
        unsafe {
            let mut place: WINDOWPLACEMENT = std::mem::zeroed();
            place.length = std::mem::size_of::<WINDOWPLACEMENT>() as u32;
            if GetWindowPlacement(hwnd, &mut place) == 0 {
                return;
            }
            let mut parked = PARKED.lock();
            if parked.is_some() {
                return;
            }
            let style = GetWindowLongPtrW(hwnd, GWL_EXSTYLE);
            *parked = Some((place, style));
            ShowWindow(hwnd, SW_HIDE);
            // A tool window has no taskbar button and is skipped by Alt+Tab.
            SetWindowLongPtrW(hwnd, GWL_EXSTYLE, (style | WS_EX_TOOLWINDOW as isize) & !(WS_EX_APPWINDOW as isize));
            if IsIconic(hwnd) != 0 {
                // Closed while minimized: bring it back to its normal size first.
                let mut normal = place;
                normal.showCmd = SW_SHOWNOACTIVATE as u32;
                SetWindowPlacement(hwnd, &normal);
            }
            SetWindowPos(hwnd, std::ptr::null_mut(), AWAY, AWAY, 0, 0, NO_MOVE | SWP_NOSIZE | SWP_SHOWWINDOW);
        }
    }

    /// Put the main window back where it was and bring it to the front.
    fn unpark(hwnd: HWND) {
        unsafe {
            if let Some((mut place, style)) = PARKED.lock().take() {
                ShowWindow(hwnd, SW_HIDE);
                SetWindowLongPtrW(hwnd, GWL_EXSTYLE, style);
                if place.showCmd == SW_SHOWMINIMIZED as u32 {
                    let maximized = place.flags & WPF_RESTORETOMAXIMIZED != 0;
                    place.showCmd = if maximized { SW_SHOWMAXIMIZED } else { SW_SHOWNORMAL } as u32;
                }
                let RECT { left, top, right, bottom } = place.rcNormalPosition;
                if place.showCmd == SW_SHOWNORMAL as u32 {
                    SetWindowPos(hwnd, std::ptr::null_mut(), left, top, right - left, bottom - top, NO_MOVE);
                }
                SetWindowPlacement(hwnd, &place);
            } else if IsIconic(hwnd) != 0 {
                ShowWindow(hwnd, SW_RESTORE);
            }
            SetForegroundWindow(hwnd);
        }
    }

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
                1 as *const u16,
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
        let mut d = base_data();
        d.uFlags = NIF_INFO;
        d.dwInfoFlags = NIIF_INFO;
        copy_to(&mut d.szInfoTitle, title);
        copy_to(&mut d.szInfo, text);
        unsafe { Shell_NotifyIconW(NIM_MODIFY, &d) };
    }

    impl Tray {
        /// Hide the main window; the launcher keeps running behind the tray icon.
        /// Called on the UI thread, in the middle of a frame, so the window
        /// work itself is left to the tray thread.
        pub fn hide_main(&self) {
            self.hidden.store(true, Ordering::Relaxed);
            unsafe { PostMessageW(TRAY_HWND.load(Ordering::Relaxed) as HWND, MSG_HIDE, 0, 0) };
        }

        fn park_main(&self) {
            park(self.main as HWND);
            if !self.hinted.swap(true, Ordering::Relaxed) {
                match lang(self) {
                    Lang::Zh => balloon("hoyoMI Launcher 仍在运行", "下载会在后台继续。点击托盘图标可重新打开。"),
                    Lang::En => balloon(
                        "hoyoMI Launcher is still running",
                        "Downloads continue in the background. Click the tray icon to open it again.",
                    ),
                }
            }
        }

        pub fn show_main(&self) {
            self.hidden.store(false, Ordering::Relaxed);
            unpark(self.main as HWND);
            self.shared.ctx.request_repaint();
        }

        /// Stop downloads cleanly (the resume journal is flushed) and exit.
        fn quit(&self) -> ! {
            unsafe { Shell_NotifyIconW(NIM_DELETE, &base_data()) };
            self.shared.shutdown(std::time::Duration::from_secs(3));
            std::process::exit(0)
        }
    }

    /// Tooltip text and completion notices, refreshed on a timer.
    fn refresh(tray: &Tray, last: &mut HashMap<String, Phase>, last_tip: &mut String) {
        let zh = lang(tray) == Lang::Zh;
        let mut tip = String::from("hoyoMI Launcher");
        let mut finished: Vec<Phase> = Vec::new();
        {
            let tasks = tray.shared.tasks.lock();
            for (id, t) in tasks.iter() {
                let phase = t.phase();
                if let Some(prev) = last.insert(id.clone(), phase) {
                    if !prev.is_final() && matches!(phase, Phase::Done | Phase::Failed) {
                        finished.push(phase);
                    }
                }
                if phase == Phase::Downloading {
                    let speed = t.progress.speed.load(Ordering::Relaxed);
                    tip = format!(
                        "hoyoMI Launcher\n{} {:.1}% · {}",
                        if zh { "下载中" } else { "Downloading" },
                        t.progress.fraction() * 100.0,
                        fmt_speed(speed)
                    );
                } else if !phase.is_final() && !tip.contains('\n') {
                    tip = format!("hoyoMI Launcher\n{}", if zh { "正在准备…" } else { "Preparing…" });
                }
            }
            last.retain(|id, _| tasks.contains_key(id));
        }
        if tip != *last_tip {
            set_tip(&tip);
            *last_tip = tip;
        }
        if tray.is_hidden() {
            for phase in finished {
                match (phase, zh) {
                    (Phase::Done, true) => balloon("hoyoMI Launcher", "任务已完成。"),
                    (Phase::Done, false) => balloon("hoyoMI Launcher", "Task finished."),
                    (_, true) => balloon("hoyoMI Launcher", "任务失败，打开启动器查看原因。"),
                    (_, false) => balloon("hoyoMI Launcher", "Task failed. Open the launcher for details."),
                }
            }
        }
    }

    fn menu(hwnd: HWND, tray: &Tray) {
        let zh = lang(tray) == Lang::Zh;
        unsafe {
            let menu = CreatePopupMenu();
            if menu.is_null() {
                return;
            }
            let show = wide(if zh { "显示主窗口" } else { "Open hoyoMI Launcher" });
            let quit = wide(if zh { "退出" } else { "Quit" });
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
                CMD_QUIT => tray.quit(),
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
                    _ => {}
                }
                0
            }
            WM_TIMER => {
                STATE.with(|s| {
                    let mut s = s.borrow_mut();
                    let (last, tip) = &mut *s;
                    refresh(tray, last, tip);
                });
                0
            }
            MSG_HIDE => {
                // The window may have been asked back in the meantime.
                if tray.is_hidden() {
                    tray.park_main();
                }
                0
            }
            // Sent by a second launcher process; see `instance`.
            crate::instance::MSG_SHOW => {
                tray.show_main();
                0
            }
            crate::instance::MSG_QUIT => tray.quit(),
            _ if Some(&msg) == TASKBAR_CREATED.get() => {
                // Explorer restarted: the icon has to be added again.
                add_icon();
                0
            }
            _ => DefWindowProcW(hwnd, msg, wparam, lparam),
        }
    }

    pub fn start(main: isize, shared: Arc<Shared>) -> Arc<Tray> {
        let tray = Arc::new(Tray {
            main,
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
            SetTimer(hwnd, TIMER_ID, 2000, None);
            let mut msg: MSG = std::mem::zeroed();
            while GetMessageW(&mut msg, std::ptr::null_mut(), 0, 0) > 0 {
                TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        });
        tray
    }

    /// Remove the icon; called when the launcher exits normally.
    pub fn remove() {
        if TRAY_HWND.load(Ordering::Relaxed) != 0 {
            unsafe { Shell_NotifyIconW(NIM_DELETE, &base_data()) };
        }
    }
}

#[cfg(windows)]
pub use imp::{remove, start};

#[cfg(not(windows))]
impl Tray {
    pub fn hide_main(&self) {}
    pub fn show_main(&self) {}
}

#[cfg(not(windows))]
pub fn start(main: isize, shared: Arc<Shared>) -> Arc<Tray> {
    Arc::new(Tray {
        main,
        hidden: AtomicBool::new(false),
        hinted: AtomicBool::new(false),
        shared,
    })
}

#[cfg(not(windows))]
pub fn remove() {}
