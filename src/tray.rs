//! Notification-area (tray) icon.
//!
//! Runs on its own thread with a hidden window and a plain Win32 message loop,
//! so it keeps working while the launcher has no main window: closing that
//! window to the tray takes it away altogether (see `shell`), and the icon
//! is what asks for it back. Its tooltip says what the tasks are doing, its
//! menu starts a game or pauses the downloads without the window, and its
//! notifications say how a task ended while nobody was at the window.

use crate::app::{CatalogState, GameEntry, Shared};
use crate::settings::Lang;
use crate::shell::Waker;
use crate::task::{Phase, TaskKind};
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

/// What the tooltip is headed with, and all it says while no task is under way.
const NAME: &str = "hoyoMI Launcher";
/// The most a tooltip holds, in UTF-16 units.
const TIP_ROOM: usize = 127;
/// How many tasks the tooltip has a line for.
const TIP_TASKS: usize = 3;

fn units(text: &str) -> usize {
    text.encode_utf16().count()
}

/// The icon's tooltip, given a line for each task under way, in the order
/// they are to be read in, and the speed of those that have one.
fn tip_of(tasks: &[(String, Option<String>)]) -> String {
    if tasks.is_empty() {
        return NAME.to_string();
    }
    let lines = |speeds: bool| {
        let mut lines: Vec<String> = tasks
            .iter()
            .take(TIP_TASKS)
            .map(|(line, speed)| match speed {
                Some(speed) if speeds => format!("{} · {}", line, speed),
                _ => line.clone(),
            })
            .collect();
        if tasks.len() > TIP_TASKS {
            lines.push("…".to_string());
        }
        lines.join("\n")
    };
    // As much as there is room for: all of it; without the launcher's
    // name, which the icon is known by anyway; without the speeds too.
    for fits in [format!("{}\n{}", NAME, lines(true)), lines(true), lines(false)] {
        if units(&fits) <= TIP_ROOM {
            return fits;
        }
    }
    // And of what is longer still, the beginning: Windows would cut it
    // wherever the room ends, in the middle of a sign if need be.
    let mut cut = String::new();
    for c in lines(false).chars() {
        if units(&cut) + c.len_utf16() >= TIP_ROOM {
            break;
        }
        cut.push(c);
    }
    cut + "…"
}

/// Whether the menu's "pause all downloads" and "resume all downloads" are
/// about a task of `kind` in `phase`: one that the window has a pause
/// button for, and that downloads. A game being moved is left to its page.
fn pausable(kind: TaskKind, phase: Phase) -> bool {
    kind != TaskKind::Move && phase == Phase::Downloading
}

/// Whether the menu's "pause all downloads" (`pause`) or its "resume all
/// downloads" has something to do to a download that `rests` (paused by
/// the user, or held back by the launcher while a game is played) and that
/// the user has paused or not (`by_user`). Pausing goes by the user's own
/// pause: a download that is only held back rests as well, but starts by
/// itself when the game exits, which is not what "pause all" was chosen
/// for. Resuming goes by whether it rests, whoever made it: as the Resume
/// button of its card does.
fn concerns(pause: bool, rests: bool, by_user: bool) -> bool {
    match pause {
        true => !by_user,
        false => rests,
    }
}

/// What the menu offers for the downloads there are, given the kind and
/// phase of each task, whether it rests and whether the user has paused
/// it: to pause them all, and to resume them all, each where it would do
/// something to one of them (see `concerns`).
fn pause_offers(tasks: impl Iterator<Item = (TaskKind, Phase, bool, bool)>) -> (bool, bool) {
    let mut offers = (false, false);
    for (_, _, rests, by_user) in tasks.filter(|(kind, phase, ..)| pausable(*kind, *phase)) {
        offers.0 |= concerns(true, rests, by_user);
        offers.1 |= concerns(false, rests, by_user);
    }
    offers
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Item {
    Show,
    /// Start the game that is this far down the list of those to start.
    Start(usize),
    PauseAll,
    ResumeAll,
    Quit,
    Separator,
}

/// The menu from top to bottom, with `games` games that can be started
/// and what `pause_offers` said.
fn menu_items(games: usize, (pause, resume): (bool, bool)) -> Vec<Item> {
    let mut items = vec![Item::Show];
    if games > 0 {
        items.push(Item::Separator);
        items.extend((0..games).map(Item::Start));
    }
    if pause || resume {
        items.push(Item::Separator);
        items.extend(pause.then_some(Item::PauseAll));
        items.extend(resume.then_some(Item::ResumeAll));
    }
    items.extend([Item::Separator, Item::Quit]);
    items
}

/// The games the menu offers to start, each with the name it is told from
/// its other servers by: those the window's main button would start (see
/// `ui::ready_to_play`) that are not being played, uninstalled or worked on
/// by a task that is in the way of play. In the order the launchers list
/// them. As the launcher last saw their folders: none is read for a menu.
fn startable(shared: &Shared, lang: Lang) -> Vec<(Arc<GameEntry>, String)> {
    let catalog = match &*shared.catalog.lock() {
        Some(CatalogState::Ready(catalog)) => catalog.clone(),
        _ => return Vec::new(),
    };
    // One lock after the other, never one inside another.
    let mut games: Vec<Arc<GameEntry>> = {
        let installs = shared.installs.lock();
        let servers = catalog.games.iter().flat_map(|g| g.servers.iter());
        servers.filter(|e| e.config.is_some() && crate::ui::ready_to_play(e, installs.get(&e.game.id))).cloned().collect()
    };
    {
        let running = shared.running.lock();
        games.retain(|e| !running.contains_key(&e.game.id));
    }
    {
        let tasks = shared.tasks.lock();
        games.retain(|e| !tasks.get(&e.game.id).is_some_and(|t| t.in_the_way_of_play()));
    }
    games.retain(|e| !shared.uninstalling(&e.game.id));
    games
        .into_iter()
        .map(|e| {
            let title = catalog.title_of(&e.game.id, lang).unwrap_or_else(|| e.game.display.name.clone());
            (e, title)
        })
        .collect()
}

#[cfg(windows)]
mod imp {
    use super::*;
    use crate::i18n::{tr, tr1};
    use crate::task::GameTask;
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
    /// From a test, to a launcher started with HOYOMI_DEBUG_TRAY set: write
    /// the menu as it would be now to the log (first parameter 0), or do
    /// what its item of that number does, counted from 1 with the
    /// separators. The menu itself takes the mouse and the keyboard, which
    /// are the user's.
    const MSG_TRY: u32 = WM_APP + 6;
    const ICON_ID: u32 = 1;
    const TIMER_ID: usize = 1;

    static TRAY: OnceLock<Arc<Tray>> = OnceLock::new();
    static TRAY_HWND: AtomicIsize = AtomicIsize::new(0);
    static TASKBAR_CREATED: OnceLock<u32> = OnceLock::new();
    /// What a click on the notification last shown is to open: see `announce`.
    static OPENS: parking_lot::Mutex<Option<Open>> = parking_lot::Mutex::new(None);
    /// Whether the launcher has begun to end. Its window does not come back
    /// from then on, and a launcher started meanwhile is not told that it
    /// does: see `instance`.
    static LEAVING: AtomicBool = AtomicBool::new(false);

    /// HOYOMI_DEBUG_TRAY: see `MSG_TRY`. The tooltip is written to the log
    /// too whenever it changes, which is every other second of a download.
    fn debugging() -> bool {
        static SET: OnceLock<bool> = OnceLock::new();
        *SET.get_or_init(|| std::env::var_os("HOYOMI_DEBUG_TRAY").is_some())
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
        copy_to(&mut d.szTip, NAME);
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
            let hwnd = TRAY_HWND.load(Ordering::Relaxed);
            if hwnd != 0 {
                unsafe { PostMessageW(hwnd as HWND, MSG_HIDE, 0, 0) };
            }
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

        /// Ask for the main window. Returns whether there is anyone left
        /// to make it: not once the window has closed for good.
        pub fn show_main(&self) -> bool {
            self.hidden.store(false, Ordering::Relaxed);
            self.waker.show()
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
            LEAVING.store(true, Ordering::Relaxed);
            unsafe {
                Shell_NotifyIconW(NIM_DELETE, &base_data());
                // This window goes at once, though the process stays a
                // moment longer, on this very thread, to stop the downloads:
                // a launcher started meanwhile finds nobody to ask for a
                // window, and waits to take this one's place (see `instance`).
                DestroyWindow(TRAY_HWND.swap(0, Ordering::Relaxed) as HWND);
            }
            let timeout = std::time::Duration::from_secs(3);
            match handing_over {
                true => self.shared.shutdown_handing_over(timeout),
                false => self.shared.shutdown(timeout),
            }
            std::process::exit(0)
        }
    }

    /// What the tooltip says of a task under way that is in a state its
    /// card has words of its own for (see `ui::home`), and the speed that
    /// says something then; `None` in every other state, for which the
    /// words of the game's tile do (see `tip_lines`). A download whose
    /// files are being made, one that puts in place what was downloaded
    /// ahead, and one that is over and on its way to the disk are not
    /// downloads at no speed, and a Bilibili edition's sign-in component
    /// on its way is not a task that has yet to begin.
    fn line(l: Lang, t: &GameTask) -> Option<(String, Option<u64>)> {
        let p = &t.progress;
        let on = |flag: &AtomicBool| flag.load(Ordering::Relaxed);
        let finishing = || tr(l, "正在收尾…", "Finishing…").to_owned();
        Some(match t.phase() {
            Phase::Downloading if on(&p.settling) => (finishing(), None),
            Phase::Downloading if p.making_files() => (tr(l, "正在创建文件…", "Creating files…").to_owned(), None),
            // Nothing comes over the network then: the speed that says
            // something is the disk's. Paused, it is a download that
            // stands still, whatever it was at.
            Phase::Downloading if !t.is_paused() && on(&p.applying) => (
                format!("{} {:.0}%", tr(l, "正在应用预下载的内容", "Applying pre-download"), p.fraction() * 100.0),
                Some(p.disk_speed.load(Ordering::Relaxed)),
            ),
            Phase::Finalizing => match t.fraction() {
                Some(fraction) => (
                    format!("{} {:.0}%", tr(l, "正在下载 bilibili 登录组件", "Downloading the Bilibili sign-in component"), fraction * 100.0),
                    None,
                ),
                None => (finishing(), None),
            },
            _ => return None,
        })
    }

    /// A task as `tip_lines` is given it: the id of its game, its kind and
    /// phase, whether it is paused, how far it has got and how fast it
    /// goes, and what `line` has to say of it.
    type Told = (String, TaskKind, Phase, bool, Option<f32>, u64, Option<(String, Option<u64>)>);

    /// The tooltip's line for each task under way and the speed of those
    /// that download: the game, and what its tile on the rail says of the
    /// task, or what its card does where that says more (see `line`). In
    /// the order the launchers list the games, so that two tasks do not
    /// change places from one look to the next.
    fn tip_lines(tray: &Tray, l: Lang, mut tasks: Vec<Told>) -> Vec<(String, Option<String>)> {
        let catalog = match &*tray.shared.catalog.lock() {
            Some(CatalogState::Ready(catalog)) => Some(catalog.clone()),
            _ => None,
        };
        let servers = || catalog.iter().flat_map(|c| c.games.iter()).flat_map(|g| g.servers.iter());
        let place = |id: &str| servers().position(|e| e.game.id == id).unwrap_or(usize::MAX);
        tasks.sort_by_cached_key(|task| (place(&task.0), task.0.clone()));
        tasks
            .into_iter()
            .filter_map(|(id, kind, phase, paused, fraction, speed, said)| {
                let (words, speed) = match said {
                    Some(said) => said,
                    // A speed for what is going, and none of nothing.
                    None => (crate::ui::task_words(l, kind, phase, paused, fraction)?, (phase == Phase::Downloading && !paused).then_some(speed)),
                };
                let title = catalog.as_ref().and_then(|c| c.title_of(&id, l)).unwrap_or(id);
                Some((format!("{} · {}", title, words), speed.filter(|speed| *speed > 0).map(fmt_speed)))
            })
            .collect()
    }

    /// Tooltip text and completion notices, refreshed on a timer for as
    /// long as a task is under way, and Windows kept awake for as long as one
    /// is at work (see `awake`). Returns whether one still is under way.
    fn refresh(tray: &Tray, last: &mut HashMap<String, Phase>, last_tip: &mut String) -> bool {
        let mut active = false;
        let mut working = false;
        let mut under_way = Vec::new();
        let mut finished: Vec<Arc<GameTask>> = Vec::new();
        // Before `tasks` is taken: the settings are never asked for under
        // it (see `Shared::start_task_with`).
        let l = lang(tray);
        {
            let tasks = tray.shared.tasks.lock();
            for (id, t) in tasks.iter() {
                let phase = t.phase();
                active |= !phase.is_final();
                working |= crate::awake::at_work(phase, t.is_paused());
                if let Some(prev) = last.insert(id.clone(), phase) {
                    if !prev.is_final() && matches!(phase, Phase::Done | Phase::Failed) {
                        finished.push(t.clone());
                    }
                }
                if !phase.is_final() {
                    under_way.push((id.clone(), t.kind, phase, t.is_paused(), t.fraction(), t.progress.speed.load(Ordering::Relaxed), line(l, t)));
                }
            }
            last.retain(|id, _| tasks.contains_key(id));
        }
        crate::awake::keep(working);
        // From here on with `tasks` let go of: the games are never asked
        // for under it either.
        let tip = tip_of(&tip_lines(tray, l, under_way));
        if tip != *last_tip {
            set_tip(&tip);
            if debugging() {
                crate::note!("tray tooltip: {}", tip.replace('\n', " | "));
            }
            *last_tip = tip;
        }
        if !finished.is_empty() {
            // A window that is there and not being worked in (minimized,
            // or behind others) says so by its button on the taskbar.
            tray.waker.attention();
            // And with nobody at the window, the icon says how each ended,
            // in one notification: a second would take the place of the
            // first. The window says it again when it is looked at next,
            // as Windows shows no notification over a game in full screen.
            if tray.shared.is_away() {
                // What failed first: that is what a click opens.
                finished.sort_by_key(|t| (t.phase() != Phase::Failed, t.game_id.clone()));
                let notices: Vec<(String, Option<Open>)> = finished.iter().map(|t| tray.shared.ended_notice_by_tray(t)).collect();
                let text = notices.iter().map(|(text, _)| text.as_str()).collect::<Vec<_>>().join("\n");
                crate::note!("told by the tray icon: {}", text.replace('\n', " | "));
                announce(&text, notices.into_iter().next().and_then(|(_, open)| open));
            }
        }
        active
    }

    /// The menu as it is to be now: its items, and the games those among
    /// them that start a game are about.
    fn menu_now(tray: &Tray, l: Lang) -> (Vec<Item>, Vec<(Arc<GameEntry>, String)>) {
        let games = startable(&tray.shared, l);
        let offers = {
            let tasks = tray.shared.tasks.lock();
            pause_offers(tasks.values().map(|t| (t.kind, t.phase(), t.is_paused(), t.paused_by_user())))
        };
        (menu_items(games.len(), offers), games)
    }

    /// What an item of the menu reads; `None` for a line between items.
    fn label(l: Lang, item: Item, games: &[(Arc<GameEntry>, String)]) -> Option<String> {
        Some(match item {
            Item::Show => tr(l, "显示主窗口", "Open hoyoMI Launcher").to_string(),
            Item::Start(i) => tr1(l, "启动 {}", "Start {}", games.get(i).map_or("", |(_, title)| title.as_str())),
            Item::PauseAll => tr(l, "暂停全部下载", "Pause all downloads").to_string(),
            Item::ResumeAll => tr(l, "继续全部下载", "Resume all downloads").to_string(),
            Item::Quit => tr(l, "退出", "Quit").to_string(),
            Item::Separator => return None,
        })
    }

    /// Do what `item` of the menu is for.
    fn carry_out(tray: &Tray, item: Item, games: &[(Arc<GameEntry>, String)]) {
        match item {
            Item::Show => {
                tray.show_main();
            }
            Item::Start(i) => {
                let Some((entry, _)) = games.get(i) else { return };
                crate::note!("{} is started from the tray icon's menu", entry.game.id);
                // Not on this thread: starting a game looks into its folder
                // and the registry, and the icon is not to stand still for
                // a drive that has gone to sleep. What keeps the game from
                // starting is said in a notification (`Shared::launch`).
                let (shared, entry) = (tray.shared.clone(), entry.clone());
                tray.shared.rt.spawn_blocking(move || shared.launch(&entry));
            }
            Item::PauseAll | Item::ResumeAll => {
                let pause = item == Item::PauseAll;
                let tasks: Vec<Arc<GameTask>> = tray.shared.tasks.lock().values().cloned().collect();
                // Also one the launcher holds back while a game is played:
                // paused, it stays so when the game has exited.
                let changed = tasks.iter().filter(|t| pausable(t.kind, t.phase()) && concerns(pause, t.is_paused(), t.paused_by_user())).map(|t| t.set_paused(pause)).count();
                crate::note!("{} {} from the tray icon's menu", if pause { "paused" } else { "resumed" }, changed);
                // The tooltip says so at once, and so does a window that is there.
                task_started();
                tray.shared.ctx.request_repaint();
            }
            Item::Quit => tray.quit(false),
            Item::Separator => {}
        }
    }

    fn menu(hwnd: HWND, tray: &Tray) {
        let l = lang(tray);
        // Made before the menu is shown: while it is open this thread
        // waits in it, and no lock may be held meanwhile.
        let (items, games) = menu_now(tray, l);
        unsafe {
            let menu = CreatePopupMenu();
            if menu.is_null() {
                return;
            }
            for (i, item) in items.iter().enumerate() {
                match label(l, *item, &games) {
                    // An item is known by its place in the list, from 1.
                    // A `&` in a game's name is one, not a key to press.
                    Some(text) => AppendMenuW(menu, MF_STRING, i + 1, wide(&text.replace('&', "&&")).as_ptr()),
                    None => AppendMenuW(menu, MF_SEPARATOR, 0, std::ptr::null()),
                };
            }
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
            if let Some(item) = (cmd as usize).checked_sub(1).and_then(|i| items.get(i)) {
                carry_out(tray, *item, &games);
            }
        }
    }

    /// See `MSG_TRY`.
    fn try_menu(tray: &Tray, which: usize) {
        let l = lang(tray);
        let (items, games) = menu_now(tray, l);
        match which.checked_sub(1) {
            None => {
                let labels: Vec<String> = items.iter().map(|item| label(l, *item, &games).unwrap_or_else(|| "-".to_string())).collect();
                crate::note!("tray menu: {}", labels.join(" | "));
            }
            Some(i) => match items.get(i) {
                Some(item) => carry_out(tray, *item, &games),
                None => crate::note!("the tray menu has no item {}", which),
            },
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
                    WM_LBUTTONUP | WM_LBUTTONDBLCLK => {
                        tray.show_main();
                    }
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
            MSG_TRY if debugging() => {
                try_menu(tray, wparam);
                0
            }
            // Sent by a second launcher process, which waits for the answer:
            // whether the window is on its way. See `instance`.
            crate::instance::MSG_SHOW => {
                if !LEAVING.load(Ordering::Relaxed) && tray.show_main() {
                    crate::instance::SHOWN
                } else {
                    0
                }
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

    /// A task has been started, or the tasks have changed in a way the
    /// icon is to show at once: it reports on them until all have ended.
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
        balloon(NAME, text);
        *OPENS.lock() = open;
    }

    /// The launcher is going: remove the icon. From here on its window is
    /// not brought back for a launcher that is started (see `instance`).
    pub fn remove() {
        LEAVING.store(true, Ordering::Relaxed);
        if TRAY_HWND.load(Ordering::Relaxed) != 0 {
            unsafe { Shell_NotifyIconW(NIM_DELETE, &base_data()) };
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        fn pretend(spec: &str) -> Arc<GameTask> {
            GameTask::pretend(spec, "game".into(), |_| "1.0".into()).unwrap()
        }

        /// What `line` says of a pretended task, as the tooltip puts it
        /// after the game's name.
        fn said(l: Lang, spec: &str) -> Option<String> {
            of(l, &pretend(spec))
        }

        fn of(l: Lang, task: &GameTask) -> Option<String> {
            line(l, task).map(|(words, speed)| match speed {
                Some(speed) => format!("{} · {}", words, fmt_speed(speed)),
                None => words,
            })
        }

        #[test]
        fn the_tooltip_tells_apart_what_the_card_of_a_download_does() {
            let en = |spec| said(Lang::En, spec);
            // A download as any other: the words of the game's tile do.
            assert_eq!(en("install:downloading:40"), None);
            // Put in place from the disk: its speed, not the network's 0.
            assert_eq!(en("update:applying:40"), Some(format!("Applying pre-download 40% · {}", fmt_speed(412_000_000))));
            assert_eq!(en("install:allocating:40").as_deref(), Some("Creating files…"));
            assert_eq!(en("install:settling").as_deref(), Some("Finishing…"));
            // Paused, it is a download that stands still, whatever it was at.
            let paused = pretend("update:applying:40");
            paused.set_paused(true);
            assert_eq!(of(Lang::En, &paused), None);
        }

        #[test]
        fn the_tooltip_says_how_far_the_sign_in_component_has_got() {
            assert_eq!(said(Lang::En, "install:finalizing:40").as_deref(), Some("Downloading the Bilibili sign-in component 40%"));
            assert_eq!(said(Lang::En, "install:finalizing").as_deref(), Some("Finishing…"));
            // What has yet to begin, or is being read: the tile's words.
            for spec in ["install:preparing", "repair:scanning:50"] {
                assert_eq!(said(Lang::En, spec), None, "{}", spec);
            }
        }

        #[test]
        fn the_tooltip_says_these_states_in_every_language() {
            for spec in ["update:applying:40", "install:allocating:40", "install:settling", "install:finalizing:40"] {
                let english = said(Lang::En, spec).unwrap();
                for lang in Lang::ALL {
                    let line = said(lang, spec).unwrap();
                    // In its own words (two languages that are near each
                    // other may have the same for it).
                    assert!(lang == Lang::En || line != english, "{} in {:?}: {}", spec, lang, line);
                    // What the icon can show of it, under the launcher's name.
                    assert!("hoyoMI Launcher\n".len() + line.encode_utf16().count() < 128, "{}", line);
                }
            }
        }
    }
}

#[cfg(windows)]
pub use imp::{announce, remove, start, task_started};

#[cfg(not(windows))]
impl Tray {
    pub fn went_away(&self) {}
    pub fn show_main(&self) -> bool {
        self.waker.show()
    }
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

#[cfg(test)]
mod tests {
    use super::*;

    fn lines(tasks: &[(&str, Option<&str>)]) -> Vec<(String, Option<String>)> {
        tasks.iter().map(|(line, speed)| (line.to_string(), speed.map(str::to_string))).collect()
    }

    #[test]
    fn the_tooltip_has_a_line_for_each_task_and_says_which_is_paused() {
        assert_eq!(tip_of(&[]), "hoyoMI Launcher");
        let two = lines(&[("原神 · 国服 · 更新 · 已暂停", None), ("绝区零 · 国服 · 安装 10%", Some("38.4 MB/s"))]);
        assert_eq!(tip_of(&two), "hoyoMI Launcher\n原神 · 国服 · 更新 · 已暂停\n绝区零 · 国服 · 安装 10% · 38.4 MB/s");
        // The same tasks give the same text, whatever order they were found in before they were put in theirs.
        assert_eq!(tip_of(&two), tip_of(&two.clone()));
        let moving = lines(&[("Honkai: Star Rail · Global · Moving 12%", Some("210.0 MB/s"))]);
        assert_eq!(tip_of(&moving), "hoyoMI Launcher\nHonkai: Star Rail · Global · Moving 12% · 210.0 MB/s");
    }

    #[test]
    fn a_tooltip_too_long_for_windows_loses_what_matters_least_first() {
        let line = "Honkai: Star Rail · Mainland China · Updating 43%";
        // Two such lines and the launcher's name are more than there is room for: the name goes.
        let two = lines(&[(line, Some("38.4 MB/s")), ("Zenless Zone Zero · Mainland China · Installing 7%", Some("9.9 MB/s"))]);
        let tip = tip_of(&two);
        assert!(units(&tip) <= TIP_ROOM && !tip.contains(NAME) && tip.contains("38.4 MB/s") && tip.contains("9.9 MB/s"), "{}", tip);
        // Three: the speeds go as well, and the lines stay whole if they can.
        let three = lines(&[(line, Some("38.4 MB/s")), ("Genshin Impact · Global · Repairing 50%", None), ("Zenless Zone Zero · Bilibili · paused", None)]);
        let tip = tip_of(&three);
        assert!(units(&tip) <= TIP_ROOM && !tip.contains("MB/s") && tip.ends_with("Bilibili · paused"), "{}", tip);
        // More than fit in any way: cut where a sign ends, and marked as cut.
        let long = "崩坏：星穹铁道 · 国服 · 校验修复 · 已暂停，这一行为了测试写得特别长特别长特别长特别长特别长特别长特别长";
        let tip = tip_of(&lines(&[(long, None), (long, None), (long, None)]));
        assert!(units(&tip) <= TIP_ROOM && tip.ends_with('…') && tip.starts_with("崩坏：星穹铁道"), "{}", tip);
        // A fourth task has no line: a sign says that there is more.
        let four = lines(&[("a · Installing 1%", None), ("b · Installing 2%", None), ("c · Installing 3%", None), ("d · Installing 4%", None)]);
        assert_eq!(tip_of(&four), "hoyoMI Launcher\na · Installing 1%\nb · Installing 2%\nc · Installing 3%\n…");
    }

    #[test]
    fn the_menu_offers_to_pause_what_downloads_and_to_resume_what_is_paused() {
        use Phase::*;
        use TaskKind::*;
        // Each task: its kind and phase, whether it rests, and whether the user paused it.
        let offers = |tasks: &[(TaskKind, Phase, bool, bool)]| pause_offers(tasks.iter().copied());
        assert_eq!(offers(&[]), (false, false));
        assert_eq!(offers(&[(Install, Downloading, false, false)]), (true, false));
        assert_eq!(offers(&[(Preload, Downloading, true, true)]), (false, true));
        assert_eq!(offers(&[(Update, Downloading, true, true), (Install, Downloading, false, false)]), (true, true));
        // What a pause does not stop is not offered to be paused, nor
        // what has ended, nor a game being moved.
        assert_eq!(offers(&[(Repair, Scanning, false, false), (Install, Preparing, true, true), (Update, Finalizing, false, false)]), (false, false));
        assert_eq!(offers(&[(Install, Failed, true, true), (Update, Done, false, false), (Move, Downloading, false, false)]), (false, false));
    }

    #[test]
    fn pause_all_also_pauses_a_download_that_is_only_held_back_while_a_game_is_played() {
        use crate::sophon::engine::Control;
        // Held back by the launcher and not paused by the user: it rests,
        // and would start by itself when the game exits. Both are offered,
        // as each would do something to it.
        let offers = pause_offers([(TaskKind::Update, Phase::Downloading, true, false)].into_iter());
        assert_eq!(offers, (true, true));
        // The two downloads of the menu's mixed case: one held back, and
        // one the user has set going from its card all the same.
        let (held, let_go) = (Control::default(), Control::default());
        held.set_held(true);
        let_go.set_held(true);
        let_go.set_paused(false);
        assert!(held.is_paused() && !let_go.is_paused());
        for download in [&held, &let_go] {
            assert!(concerns(true, download.is_paused(), download.paused_by_user()));
            download.set_paused(true);
        }
        // The game exits: neither starts by itself.
        for download in [&held, &let_go] {
            download.set_held(false);
            assert!(download.is_paused() && download.paused_by_user());
            // And nothing is left for "pause all" to do, while "resume all" has.
            assert!(!concerns(true, download.is_paused(), download.paused_by_user()));
            assert!(concerns(false, download.is_paused(), download.paused_by_user()));
        }
        // "Resume all" sets going what the user paused and what is held back alike, and passes over what goes.
        assert!(concerns(false, true, true) && concerns(false, true, false) && !concerns(false, false, false));
    }

    #[test]
    fn the_menu_is_open_then_the_games_then_the_downloads_then_quit() {
        use Item::*;
        assert_eq!(menu_items(0, (false, false)), [Show, Separator, Quit]);
        assert_eq!(menu_items(2, (false, false)), [Show, Separator, Start(0), Start(1), Separator, Quit]);
        assert_eq!(menu_items(0, (true, true)), [Show, Separator, PauseAll, ResumeAll, Separator, Quit]);
        assert_eq!(menu_items(1, (false, true)), [Show, Separator, Start(0), Separator, ResumeAll, Separator, Quit]);
    }
}
