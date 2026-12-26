//! What the user is told: a passing notice in the window and, while that is
//! away, by the tray icon what has come up meanwhile.

use super::*;

/// What the user is being told, and has been told of already.
#[derive(Default)]
pub struct Notices {
    /// A passing notice, and when it was first on show: its time runs from
    /// then, so one raised while the window was away is not missed.
    pub toast: Mutex<Option<(String, Option<Instant>)>>,
    /// Whether nobody can be looking at the launcher: its window is away
    /// behind the tray icon, or minimized. What comes up meanwhile is told
    /// by the tray icon: see `Shared::tell_news`.
    away: AtomicBool,
    /// What the user has been told of already (see `news`); read from the
    /// data folder the first time there is something to tell.
    told: Mutex<Option<news::Told>>,
    /// Where the window is to open when it next lays itself out: what a
    /// click on a notification asks for.
    wanted: Mutex<Option<Wanted>>,
}

impl Notices {
    /// Where the window is to open, for the window that does so now: it is
    /// told once.
    pub fn take_wanted(&self) -> Option<Wanted> {
        self.wanted.lock().take()
    }
}

/// A place in the interface to go to.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Wanted {
    /// The home page of the game being shown.
    Home,
    /// The launcher's own update, in its settings.
    Update,
}

impl Shared {
    /// The window has gone behind the tray icon or has been minimized
    /// (`true`), or is there to be looked at again.
    pub fn set_away(&self, away: bool) {
        self.notices.away.store(away, Ordering::Relaxed);
    }

    /// Whether nobody can be looking at the window: see `set_away`.
    pub fn is_away(&self) -> bool {
        self.notices.away.load(Ordering::Relaxed)
    }

    /// Look around every half hour for as long as the launcher runs,
    /// whether or not it has a window: see `look_around`. One timer that
    /// sleeps in between; nothing is drawn or loaded for it.
    pub fn watch(self: &Arc<Self>) {
        let every = debug_watch().unwrap_or(WATCH_EVERY);
        let me = self.clone();
        self.rt.spawn(async move {
            loop {
                tokio::time::sleep(every).await;
                me.look_around().await;
            }
        });
    }

    /// See what is new. A window that is there does that itself whenever
    /// it is laid out, which one that nobody touches is not: it is asked to
    /// lay itself out. With the window away, the launchers that have a game
    /// installed are asked for the versions they have now, and for a newer
    /// launcher when that is due, and what has come up is told by the tray
    /// icon (see `news`): once both have answered, so that one look makes
    /// one notification and not two, of which the second would take the
    /// place of the first.
    async fn look_around(self: &Arc<Self>) {
        if !self.is_away() {
            self.ctx.request_repaint();
            return;
        }
        let launcher = async {
            if self.update_check_due() && self.begin_update_check() {
                self.finish_update_check().await;
            }
        };
        let games = async {
            if self.settings.lock().notify_updates {
                self.ask_versions().await;
            }
        };
        tokio::join!(launcher, games);
        self.tell_news();
        // Behind the tray icon the launcher is to weigh next to nothing:
        // what the asking took is given back.
        crate::shell::trim_memory();
    }

    /// What there is to tell of at the moment (see `news::outstanding`):
    /// of the installed games, in the order the games are shown in, and of
    /// the launcher. `only`: of the game with this id alone, and the launcher.
    fn news_now(&self, only: Option<&str>) -> Vec<News> {
        let entries: Vec<(Arc<GameEntry>, Arc<InstallInfo>)> = {
            let catalog = self.catalogs.ready();
            let installs = self.installs.found.lock();
            let servers = catalog.iter().flat_map(|c| c.games.iter()).flat_map(|g| g.servers.iter());
            servers
                .filter(|e| only.is_none_or(|id| id == e.game.id))
                .filter_map(|e| Some((e.clone(), installs.get(&e.game.id).filter(|i| i.complete())?.clone())))
                .collect()
        };
        let mut games: Vec<news::Installed<'_>> = Vec::new();
        {
            let tasks = self.tasks.on_show.lock();
            for (entry, info) in &entries {
                let Some(state) = info.state.as_ref() else { continue };
                let branch = entry.branch.as_ref();
                games.push(news::Installed {
                    id: &entry.game.id,
                    version: &state.tag,
                    busy: state.in_progress.is_some() || tasks.get(&entry.game.id).is_some_and(|t| !t.phase().is_final()),
                    preloaded: state.preload_tag.as_deref(),
                    main: branch.and_then(|b| b.main.as_ref()).map(|b| b.tag.as_str()),
                    pre: branch.and_then(|b| b.pre_download.as_ref()).map(|b| b.tag.as_str()),
                });
            }
        }
        let launcher = match &*self.update.state.lock() {
            update::State::Available(release) => Some(release.version.clone()),
            _ => None,
        };
        news::outstanding(&games, launcher.as_deref())
    }

    /// Of `news`, what the user has not been told of. It counts as told
    /// from here on, in the runs after this one as well.
    fn untold(&self, news: Vec<News>) -> Vec<News> {
        if news.is_empty() {
            return news;
        }
        let mut told = self.notices.told.lock();
        let told = told.get_or_insert_with(news::Told::load);
        let fresh = told.take_new(news);
        if !fresh.is_empty() {
            told.save();
        }
        fresh
    }

    /// Say by the tray icon what has come up and has not been told of yet,
    /// in one notification. Only while the window is away: one that is
    /// there shows it. What does not fit into the notification is not told
    /// and does not count as told: it is told at the next look.
    pub(super) fn tell_news(&self) {
        if !self.is_away() || !self.settings.lock().notify_updates {
            return;
        }
        let lang = self.settings.lock().language;
        // Each with its game, where it is of one: named in the sentence,
        // and what a click opens.
        let news: Vec<(News, Option<Arc<GameEntry>>)> = self
            .news_now(None)
            .into_iter()
            .map(|n| {
                let entry = n.game().and_then(|id| self.catalogs.entry_of(id));
                (n, entry)
            })
            .collect();
        let (text, first) = {
            let mut told = self.notices.told.lock();
            let told = told.get_or_insert_with(news::Told::load);
            let fresh: Vec<&(News, Option<Arc<GameEntry>>)> = news.iter().filter(|(n, _)| told.is_new(n)).collect();
            let Some(first) = fresh.first() else { return };
            let items: Vec<news::Item<'_>> = fresh
                .iter()
                .map(|(n, entry)| news::Item {
                    news: n,
                    name: entry.as_ref().map_or_else(|| n.game().unwrap_or_default().to_string(), |e| e.game.display.name.clone()),
                    server: entry.as_ref().map(|e| e.server_name(lang)).unwrap_or_default(),
                })
                .collect();
            // Told as far as it fits, and marked as told that far.
            let (text, said) = news::notification(lang, &items);
            for (n, _) in &fresh[..said] {
                told.mark(n);
            }
            told.save();
            if said < fresh.len() {
                crate::note!("{} more to tell of did not fit into the notification: told at the next look", fresh.len() - said);
            }
            (text, *first)
        };
        // A click on it opens the launcher where the first of them is.
        let open = match first {
            (News::Launcher { .. }, _) => Some(crate::tray::Open::Update),
            (_, Some(e)) => Some(crate::tray::Open::Game { key: e.key().to_string(), id: e.game.id.clone() }),
            (_, None) => None,
        };
        crate::note!("told by the tray icon: {}", text.replace('\n', " | "));
        crate::tray::announce(&text, open);
    }

    /// The window is on show, with the home page of the game `home` if
    /// with any: what there is to tell of that game and of the launcher
    /// is there to be read, and is not told of again when the window is away.
    pub fn seen(&self, home: Option<&str>) {
        self.untold(self.news_now(Some(home.unwrap_or_default())));
    }

    /// Have the window open on the game `key`, on the server where it has
    /// the id `id`, the next time it lays itself out.
    pub fn show_game(&self, key: &str, id: &str) {
        self.settings.lock().show_server(key, id);
        // Saved by the window this opens, or as the launcher goes.
        self.settings_changed();
        *self.notices.wanted.lock() = Some(Wanted::Home);
        self.ctx.request_repaint();
    }

    /// Have the window open on the launcher's own update likewise.
    pub fn show_update(&self) {
        *self.notices.wanted.lock() = Some(Wanted::Update);
        self.ctx.request_repaint();
    }

    pub fn toast(&self, msg: impl Into<String>) {
        let msg = msg.into();
        crate::note!("told the user: {}", msg);
        *self.notices.toast.lock() = Some((msg, None));
        self.ctx.request_repaint();
    }

    /// `toast` for what is said of the game `entry` and may come up with
    /// nobody at the window: a game started from the tray icon's menu that
    /// did not start. The tray icon says it as well then, and a click on
    /// that opens the game.
    pub(super) fn toast_of(&self, entry: &GameEntry, msg: impl Into<String>) {
        let msg = msg.into();
        if self.is_away() {
            let open = crate::tray::Open::Game { key: entry.key().to_string(), id: entry.game.id.clone() };
            let text = format!("{}\n{}", self.told_name(&entry.game.id).1, msg);
            crate::note!("told by the tray icon: {}", text.replace('\n', " | "));
            crate::tray::announce(&text, Some(open));
        }
        self.toast(msg);
    }

    /// The interface language, and what the game `id` is called in it where
    /// the tray icon tells of it: with its server, if the game has several.
    pub(super) fn told_name(&self, id: &str) -> (Lang, String) {
        let lang = self.settings.lock().language;
        let title = self.catalogs.title_of(id, lang);
        (lang, title.unwrap_or_else(|| id.to_string()))
    }
}
