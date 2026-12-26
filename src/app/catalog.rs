//! The games the launchers offer: what is asked of each launcher's service,
//! kept from one run to the next, and put together into one list.

use super::*;

/// A game on one of its servers: something to install and play. The same
/// game on another server is another one of these, with another id.
#[derive(Clone)]
pub struct GameEntry {
    pub game: Game,
    pub branch: Option<GameBranch>,
    pub config: Option<LaunchConfig>,
    pub background: String,
    /// Looping video for the wallpaper; empty when the game has none.
    pub video: String,
    /// Logo and slogan drawn over the wallpaper; may be empty.
    pub theme: String,
    /// The launcher of miHoYo's that has it.
    pub source: Source,
    /// What tells it from the game's other servers under that launcher
    /// (`jp_official`); empty where the launcher has one.
    pub package: String,
    /// What that launcher calls the server ("JP Server"), likewise.
    pub server: String,
    /// The name the game goes by on this server, likewise.
    pub product: String,
    /// Whose news to show, as launcher and game id: its own, except for
    /// Bilibili's editions, whose launchers have none.
    pub news: (Source, String),
}

impl GameEntry {
    /// What the game is called on all its servers alike (`hkrpg`).
    pub fn key(&self) -> &str {
        self.game.key()
    }

    pub fn region(&self) -> Region {
        self.source.region()
    }

    /// Where it goes below the install root.
    pub fn folder(&self) -> PathBuf {
        install_subdir(&self.game.biz, self.source, &self.package)
    }

    /// What this server is called among the servers of its game.
    pub fn server_name(&self, lang: Lang) -> String {
        let t = |text: Text| i18n::tr(lang, text);
        if self.source.bilibili() {
            t(Text::Bilibili).to_string()
        } else if self.region() == Region::China {
            t(Text::MainlandChina).to_string()
        } else if !self.server.is_empty() {
            // One of several a launcher has: as the launcher calls it.
            self.server.clone()
        } else {
            t(Text::Global).to_string()
        }
    }

    /// Where the game keeps its own settings.
    pub fn settings(&self) -> gamecfg::Target {
        gamecfg::Target {
            biz: self.game.biz.clone(),
            region: self.region(),
            product: self.product.clone(),
            server: self.package.clone(),
        }
    }
}

/// A game, and the servers it can be played on. Never without one.
pub struct GameGroup {
    pub key: String,
    pub servers: Vec<Arc<GameEntry>>,
}

pub struct Catalog {
    pub games: Vec<GameGroup>,
    /// The launchers that had answered in whole, afresh, when these games
    /// were put together: the versions of their games are today's. Kept
    /// with the games so that the two are never read from different moments.
    pub answered: HashSet<Source>,
}

impl Catalog {
    /// What the game with the id `id` is called where it has to be told
    /// from the same game on another server: by its name, and by the
    /// server's as well if the game has more than one.
    pub fn title_of(&self, id: &str, lang: Lang) -> Option<String> {
        let game = self.games.iter().find(|g| g.servers.iter().any(|e| e.game.id == id))?;
        let entry = game.servers.iter().find(|e| e.game.id == id)?;
        Some(match game.servers.len() {
            1 => entry.game.display.name.clone(),
            _ => format!("{} · {}", entry.game.display.name, entry.server_name(lang)),
        })
    }
}

/// What one of miHoYo's launchers said its games are, if it has.
pub(super) enum SourceState {
    Loading,
    Ready(Vec<GameEntry>),
    Failed(String),
}

/// How long what the server said is taken to hold. Asked again after that,
/// the next time the window is looked at.
pub(super) const FRESH: Duration = Duration::from_secs(30 * 60);
/// How soon to ask again after the server could not be reached.
pub(super) const RETRY: Duration = Duration::from_secs(60);
/// How long the games are held back for a launcher that has not answered
/// yet and of which nothing is kept from last time, where its answer could
/// change what is shown first (see `Awaited`): a game is not to be shown on
/// one server first and on the one chosen for it a moment later. A
/// launcher that takes longer (one that cannot be reached takes half a
/// minute to give up) is done without until it answers, and one whose
/// answer could only add servers to the list is not waited for at all.
pub(super) const PATIENCE: Duration = Duration::from_millis(2500);
/// How often to look for a new version of the launcher itself.
pub(super) const UPDATE_EVERY: Duration = Duration::from_secs(6 * 3600);
/// How often the launcher looks around by itself, laid out or not: see
/// `Shared::watch`. As often as what the servers said is taken to hold.
pub(super) const WATCH_EVERY: Duration = FRESH;

/// HOYOMI_DEBUG_WATCH=<seconds>: the launcher looks around that often
/// instead of every half hour, and for a newer launcher that often instead
/// of every six hours (testing what it does while its window is away).
pub(super) fn debug_watch() -> Option<Duration> {
    let secs: f32 = std::env::var("HOYOMI_DEBUG_WATCH").ok()?.parse().ok()?;
    Some(Duration::from_secs_f32(secs.max(1.0)))
}

/// When something was last asked for, and whether it was had.
#[derive(Clone, Copy)]
pub(super) struct Asked {
    pub(super) at: Instant,
    pub(super) ok: bool,
}

impl Asked {
    pub(super) fn now(ok: bool) -> Self {
        Self { at: Instant::now(), ok }
    }

    /// How long it is until this is to be asked for again.
    pub(super) fn due_in(&self) -> Duration {
        (if self.ok { FRESH } else { RETRY }).saturating_sub(self.at.elapsed())
    }

    pub(super) fn due(asked: Option<&Asked>) -> bool {
        asked.is_none_or(|a| a.due_in().is_zero())
    }
}

/// Where answers of the launcher API are kept between runs.
pub(super) fn kept(name: &str) -> PathBuf {
    // Part of the name is what a server called a game: nothing in it may
    // lead out of the folder, whatever it is.
    let name: String = name.chars().map(|c| if c.is_ascii_alphanumeric() || c == '-' || c == '_' { c } else { '_' }).collect();
    util::cache_dir().join("api").join(format!("{}.json", name))
}

pub(super) fn read_kept<T: serde::de::DeserializeOwned>(name: &str) -> Option<T> {
    serde_json::from_slice(&std::fs::read(kept(name)).ok()?).ok()
}

/// When a launcher said what is kept of its games under `name`, in seconds
/// since 1970: as the answer says itself, or, for one kept by a version
/// that did not put that down, when its file was written.
pub(super) fn kept_at(name: &str, raw: &RawCatalog) -> Option<i64> {
    if raw.fetched > 0 {
        return Some(raw.fetched);
    }
    let written = std::fs::metadata(kept(name)).ok()?.modified().ok()?;
    Some(written.duration_since(std::time::UNIX_EPOCH).ok()?.as_secs() as i64)
}

/// Keep an answer of the launcher API for the next run. It writes to the
/// disk: for threads that may wait for that, not the async workers.
pub(super) fn keep<T: serde::Serialize>(name: &str, value: &T) {
    keep_at(&kept(name), value);
}

/// `keep`, in the file at `path`. What is lost of it is asked for again,
/// so it is not waited for to be on the disk; and two answers to the same
/// question may be kept at the same moment (a retry while the first try is
/// still out), each through a file of its own.
pub(super) fn keep_at<T: serde::Serialize>(path: &Path, value: &T) {
    if let (Some(dir), Ok(data)) = (path.parent(), serde_json::to_vec(value)) {
        let _ = std::fs::create_dir_all(dir);
        let _ = util::write_temp_then_rename(path, &data);
    }
}

#[derive(Clone)]
pub enum CatalogState {
    Loading,
    Ready(Arc<Catalog>),
    Failed(String),
}

/// What is known of the games the launchers offer, and what has been asked
/// of the launchers so far.
#[derive(Default)]
pub struct Catalogs {
    /// The games, each with its servers: what `sources` say, put together.
    /// `None` until they have been asked.
    shown: Mutex<Option<CatalogState>>,
    sources: Mutex<HashMap<Source, SourceState>>,
    /// Per game id; `None` while loading.
    contents: Mutex<HashMap<String, Option<Arc<Content>>>>,
    asked: Mutex<HashMap<Source, Asked>>,
    /// When the launchers were first asked, or asked again after none of
    /// them could be reached: see `PATIENCE`.
    since: Mutex<Option<Instant>>,
    /// The launchers that did not answer the last time they were asked, or
    /// answered in part, each with what went wrong: what is on show of
    /// their games is older than it looks (see `behind`). Put down when an
    /// ask has ended, never when one begins, and said in the log when it
    /// changes: not once a minute through a day without a network.
    unheard: Mutex<HashMap<Source, String>>,
    /// When each launcher said what is on show of its games, in seconds
    /// since 1970.
    as_of: Mutex<HashMap<Source, i64>>,
    /// The launchers that have said in full what they have since they were
    /// first asked in this run: until then the games are as they were kept
    /// from the last run, and their versions may be older than what the
    /// launcher before this one knew (see `handover::verdict`).
    answered: Mutex<HashSet<Source>>,
    contents_asked: Mutex<HashMap<String, Asked>>,
    /// The games whose news could not be had the last time they were asked
    /// for, by the id they are asked for by: for the log, as `unheard`.
    unheard_news: Mutex<HashSet<String>>,
    /// Counts the times everything loaded was dropped (the language
    /// changed): an answer to a question from before is not put on show.
    generation: AtomicU64,
    /// Whether the launchers did not answer the last time they were asked
    /// with the window away: see `Shared::ask_versions`.
    deaf: AtomicBool,
}

impl Catalogs {
    /// What there is to show of the games; `None` until they are asked for.
    pub fn state(&self) -> Option<CatalogState> {
        self.shown.lock().clone()
    }

    /// The games, once there are any to show.
    pub fn ready(&self) -> Option<Arc<Catalog>> {
        match &*self.shown.lock() {
            Some(CatalogState::Ready(catalog)) => Some(catalog.clone()),
            _ => None,
        }
    }

    /// News, banners and links of the game with the id `id`, as far as
    /// they have been had: see `Shared::load_content`.
    pub fn content(&self, id: &str) -> Option<Arc<Content>> {
        self.contents.lock().get(id).cloned().flatten()
    }

    /// `Catalog::title_of`, of the games on show.
    pub(super) fn title_of(&self, id: &str, lang: Lang) -> Option<String> {
        self.ready()?.title_of(id, lang)
    }

    /// The game that has the id `id`, on the server where it has it.
    pub(super) fn entry_of(&self, id: &str) -> Option<Arc<GameEntry>> {
        self.entry_heard(id).map(|(entry, _)| entry)
    }

    /// The game with the id `id`, and whether its launcher had answered
    /// afresh when the games it is among were put together.
    pub(super) fn entry_heard(&self, id: &str) -> Option<(Arc<GameEntry>, bool)> {
        let catalog = self.ready()?;
        let entry = catalog.games.iter().flat_map(|g| g.servers.iter()).find(|e| e.game.id == id)?;
        Some((entry.clone(), catalog.answered.contains(&entry.source)))
    }
}

impl Shared {
    /// Drop everything loaded from the server (the language has changed).
    pub fn forget_catalogs(&self) {
        self.catalogs.generation.fetch_add(1, Ordering::Relaxed);
        self.catalogs.sources.lock().clear();
        self.catalogs.answered.lock().clear();
        *self.catalogs.shown.lock() = None;
        self.catalogs.contents.lock().clear();
        self.catalogs.asked.lock().clear();
        self.catalogs.contents_asked.lock().clear();
        self.catalogs.unheard.lock().clear();
        self.catalogs.as_of.lock().clear();
        self.catalogs.unheard_news.lock().clear();
    }

    /// The games of one launcher, each on each server it has there.
    pub(super) fn games_from(&self, source: Source, raw: &RawCatalog, lang: Lang) -> anyhow::Result<Vec<GameEntry>> {
        let entries = entries_of(source, raw, lang)?;
        for e in &entries {
            self.refresh_install(&e.game.id, e.config.as_ref());
        }
        Ok(entries)
    }

    /// Put what the launchers have said together.
    pub(super) fn merge(&self, lang: Lang) {
        // Whom to wait for, while anybody is waited for at all: read from
        // the settings before the launchers' answers are taken, so that
        // the two are never held together.
        let patient = self.catalogs.since.lock().is_some_and(|since| since.elapsed() < PATIENCE);
        let awaited = patient.then(|| Awaited::of(&self.settings.lock()));
        let state = {
            let sources = self.catalogs.sources.lock();
            if sources.is_empty() {
                return;
            }
            let mut state = put_together(&sources, lang, awaited.as_ref());
            // Under the same hold as the games were read: see `Catalog`.
            if let CatalogState::Ready(catalog) = &mut state {
                if let Some(catalog) = Arc::get_mut(catalog) {
                    catalog.answered = self.catalogs.answered.lock().clone();
                }
            }
            state
        };
        let mut shown = self.catalogs.shown.lock();
        if takes_the_place(shown.as_ref(), &state) {
            *shown = Some(state);
        }
    }

    /// `merge`, and what follows from the games being known anew: the
    /// interface shows them, and tasks that waited for them are started.
    pub(super) fn merged(self: &Arc<Self>, lang: Lang) {
        self.merge(lang);
        self.resume_handed();
        self.ctx.request_repaint();
    }
}

/// The games of one launcher, each on each server it has there.
pub(super) fn entries_of(source: Source, raw: &RawCatalog, lang: Lang) -> anyhow::Result<Vec<GameEntry>> {
    let api::CatalogParts { games, basic, branches, configs } = raw.parse()?;
    let mut entries = Vec::new();
    for mut g in games {
        if lang == Lang::Zh && g.display.name.is_ascii() {
            if let Some(name) = zh_name(&g.biz) {
                g.display.name = name.to_string();
            }
        }
        // A game the launcher has several servers of is listed once,
        // with the servers beside it: each of those has an id of its
        // own, under which its version and its pictures are found.
        let mut servers = std::mem::take(&mut g.game_server_configs);
        if servers.is_empty() {
            servers.push(api::GameServer { game_id: g.id.clone(), ..Default::default() });
        }
        for s in servers {
            let mut game = g.clone();
            game.id = s.game_id;
            let wallpaper = basic
                .iter()
                .find(|b| b.game.id == game.id)
                .and_then(|b| b.backgrounds.first())
                .filter(|b| !b.background.url.is_empty());
            let background = wallpaper
                .map(|b| b.background.url.clone())
                .unwrap_or_else(|| game.display.background.url.clone());
            entries.push(GameEntry {
                branch: branches.iter().find(|b| b.game.id == game.id).cloned(),
                config: configs.iter().find(|c| c.game.id == game.id).cloned(),
                background,
                video: wallpaper.map(|b| b.video.url.clone()).unwrap_or_default(),
                theme: wallpaper.map(|b| b.theme.url.clone()).unwrap_or_default(),
                source,
                package: s.package_name,
                server: s.i18n_description.trim().to_string(),
                product: s.auto_scan_registry_key,
                news: (source, game.id.clone()),
                game,
            });
        }
    }
    Ok(entries)
}

/// Every game with its servers, asked for now and waited for: for the
/// command line. A launcher that cannot be reached is left out.
pub async fn catalog_now(api: &Api, lang: Lang) -> Catalog {
    let mut sources = HashMap::new();
    for source in Source::ALL {
        let state = match api.catalog(source, lang.api_code(source.region()), None).await {
            Ok((raw, _)) => entries_of(source, &raw, lang).map_or_else(|e| SourceState::Failed(format!("{:#}", e)), SourceState::Ready),
            Err(e) => SourceState::Failed(format!("{:#}", e)),
        };
        if let SourceState::Failed(why) = &state {
            eprintln!("{}: {}", source.key(), why);
            crate::note!("the games of {} could not be read: {}", source.key(), why);
        }
        sources.insert(source, state);
    }
    match put_together(&sources, lang, None) {
        CatalogState::Ready(catalog) => Arc::try_unwrap(catalog).unwrap_or_else(|_| Catalog { games: Vec::new(), answered: HashSet::new() }),
        _ => Catalog { games: Vec::new(), answered: HashSet::new() },
    }
}

/// Whether `new`, what the launchers' answers come to now, is to be put on
/// show in the place of `shown`. Not a wait in the place of what went wrong:
/// while the launchers that could not be reached are asked again (see
/// `Shared::ask_failed_again`), the page that says so stays as it is until
/// there are games to show, or something else has gone wrong.
pub(super) fn takes_the_place(shown: Option<&CatalogState>, new: &CatalogState) -> bool {
    !matches!((shown, new), (Some(CatalogState::Failed(_)), CatalogState::Loading))
}

/// What the settings have that decides which game is shown first, and on
/// which of its servers (see `Settings::pick_game` and `pick_server`). A
/// launcher that has not answered yet is worth a moment's wait at the start
/// (see `PATIENCE`) only where its answer could change that: one that could
/// but add servers to the list is not, and without it the games kept from
/// last time are on show in the first frame.
pub(super) struct Awaited {
    /// The side shown of a game no server was chosen for.
    pub(super) region: Region,
    /// The ids the games have on the servers chosen for them, and on those
    /// they are on record in a folder on.
    pub(super) ids: Vec<String>,
    /// The game being shown, by its key.
    pub(super) game: Option<String>,
    /// The games taken off the rail, by key.
    pub(super) hidden: BTreeSet<String>,
    /// The game being shown is still kept as versions up to 0.1.0-beta.6
    /// kept it, by the id it has on this side: which game that is comes
    /// out only when a launcher names the id (see `Settings::adopt_ids`).
    pub(super) old: bool,
}

impl Awaited {
    pub(super) fn of(settings: &Settings) -> Self {
        let chosen = settings.servers.values().cloned();
        let on_record = settings.games.iter().filter(|(_, game)| game.install_path.is_some()).map(|(id, _)| id.clone());
        Self {
            region: settings.region,
            ids: chosen.chain(on_record).collect(),
            game: settings.selected_game.clone(),
            hidden: settings.hidden_games.clone(),
            old: settings.selected_game.is_none() && settings.selected.contains_key(settings.region.key()),
        }
    }

    /// Whether the game shown first, and the server it is shown on, are
    /// the same whatever this side's own launcher says, given the games
    /// `known` by now.
    ///
    /// The game: the one chosen, else Genshin Impact where it is known
    /// (see `Settings::pick_game`), and on the rail. With neither it is
    /// the first on the rail, which this side's launcher may be the one to
    /// name. The server: one of those known that was chosen for the game,
    /// or that the game is on record on. Such a one comes before the side's
    /// own (see `Settings::pick_server`), and a server of the side's own
    /// that came before it in turn would be chosen or on record itself, and
    /// waited for as one nobody has named.
    pub(super) fn settled<'a>(&self, known: impl Iterator<Item = &'a GameEntry> + Clone) -> bool {
        let goes_by = |name: &str| known.clone().any(|e| e.key() == name);
        // A name among the hidden that no game known goes by may be the id
        // one has on a server, as those versions kept that too: the game
        // may be the one shown, and off the rail once the id is read.
        if self.old || !self.hidden.iter().all(|name| goes_by(name)) {
            return false;
        }
        let shown = match self.game.as_deref() {
            Some(key) => key,
            None if goes_by("hk4e") => "hk4e",
            None => return false,
        };
        !self.hidden.contains(shown) && known.clone().any(|e| e.key() == shown && self.ids.contains(&e.game.id))
    }

    /// Whether a launcher that has not answered yet may still change which
    /// game is shown first, or on which server, given what is known by now.
    pub(super) fn waits_for(&self, sources: &HashMap<Source, SourceState>) -> bool {
        let out = |source: Source| matches!(sources.get(&source), None | Some(SourceState::Loading));
        if !Source::ALL.into_iter().any(out) {
            return false;
        }
        let known = || sources.values().filter_map(|state| if let SourceState::Ready(entries) = state { Some(entries) } else { None }).flatten();
        // The games begin on this side's own servers, but for one that is
        // shown elsewhere whatever this side's launcher says.
        let own = match self.region {
            Region::Global => Source::Global,
            Region::China => Source::China,
        };
        (out(own) && !self.settled(known()))
            // A server that was chosen, or that the game is installed on,
            // and that nobody has named: it may be one of theirs.
            || self.ids.iter().any(|id| !known().any(|e| e.game.id == *id))
            // Nor is another game shown first in place of the one chosen.
            || self.game.as_ref().is_some_and(|key| !known().any(|e| e.key() == key))
    }
}

/// What the launchers have said, put together: the games, each with its
/// servers, in the order the launchers list them. `patient`: whom to wait
/// a moment for; nobody if `None`.
pub(super) fn put_together(sources: &HashMap<Source, SourceState>, lang: Lang, patient: Option<&Awaited>) -> CatalogState {
    if patient.is_some_and(|awaited| awaited.waits_for(sources)) {
        return CatalogState::Loading;
    }
    let (mut loading, mut failed) = (false, None);
    let mut games: Vec<GameGroup> = Vec::new();
    for source in sources_in_order(lang) {
        let entries = match sources.get(&source) {
            Some(SourceState::Ready(entries)) => entries,
            Some(SourceState::Failed(why)) => {
                failed.get_or_insert_with(|| why.clone());
                continue;
            }
            // Of the two HoYoPlay ones, one is enough to begin with;
            // the others only add servers to games.
            _ => {
                loading |= !source.bilibili();
                continue;
            }
        };
        for e in entries {
            let mut e = e.clone();
            let at = match games.iter().position(|g| g.key == e.key()) {
                Some(at) => at,
                None => {
                    games.push(GameGroup { key: e.key().to_string(), servers: Vec::new() });
                    games.len() - 1
                }
            };
            if source.bilibili() {
                // Bilibili's launchers have the game and little else:
                // news and pictures are those of the game in China.
                if let Some(own) = games[at].servers.iter().find(|s| s.source == Source::China) {
                    e.news = own.news.clone();
                    if e.background.is_empty() {
                        (e.background, e.video, e.theme) = (own.background.clone(), own.video.clone(), own.theme.clone());
                    }
                }
            }
            games[at].servers.push(Arc::new(e));
        }
    }
    let official = |g: &GameGroup| g.servers.iter().any(|s| !s.source.bilibili());
    if games.iter().any(official) || (!games.is_empty() && !loading) {
        CatalogState::Ready(Arc::new(Catalog { games, answered: HashSet::new() }))
    } else if loading {
        CatalogState::Loading
    } else {
        CatalogState::Failed(failed.unwrap_or_default())
    }
}

/// How long it is until the first of the launchers that could not be
/// reached is to be asked again. `None`: none of them is waiting for that
/// (one being asked right now has the page laid out when it is done).
pub(super) fn next_retry(asked: &HashMap<Source, Asked>) -> Option<Duration> {
    asked.values().filter(|a| !a.ok).map(Asked::due_in).min()
}

impl Shared {
    pub(super) fn kept_catalog(source: Source, lang: Lang) -> String {
        format!("catalog-{}-{}", source.key(), lang.api_code(source.region()))
    }

    /// The games: at once those the launchers named the last time they were
    /// asked, as far as that is known, and then those they name now.
    ///
    /// Nothing is read here: what was kept is on the disk, and so is each
    /// game's folder, which may be on a drive that takes seconds to wake.
    /// The interface calls this in its first frame, before which there is
    /// no window, so the reading is done behind it and the games stay
    /// "loading" until it is: which server of a game is shown depends on
    /// where it is installed, and none is shown before that is known.
    pub fn load_catalogs(self: &Arc<Self>, lang: Lang) {
        // So that nobody begins this a second time meanwhile.
        *self.catalogs.shown.lock() = Some(CatalogState::Loading);
        let (me, generation) = (self.clone(), self.catalogs.generation.load(Ordering::Relaxed));
        self.rt.spawn_blocking(move || {
            let mut asked = Vec::new();
            let mut states = Vec::new();
            let mut said_at = Vec::new();
            for source in Source::ALL {
                let name = Self::kept_catalog(source, lang);
                let last: Option<RawCatalog> = read_kept(&name);
                let state = match last.as_ref().and_then(|raw| me.games_from(source, raw, lang).ok()) {
                    Some(games) => {
                        said_at.extend(last.as_ref().and_then(|raw| kept_at(&name, raw)).map(|at| (source, at)));
                        SourceState::Ready(games)
                    }
                    None => SourceState::Loading,
                };
                states.push((source, state));
                asked.push((source, name, last));
            }
            {
                // Looked at under the lock `forget_catalogs` empties this
                // with: what it has dropped meanwhile is not put back.
                let mut sources = me.catalogs.sources.lock();
                if me.catalogs.generation.load(Ordering::Relaxed) != generation {
                    return;
                }
                sources.extend(states);
                me.catalogs.as_of.lock().extend(said_at);
            }
            *me.catalogs.since.lock() = Some(Instant::now());
            // Asked before the games are put on show: the interface asks
            // again itself for whatever is on show and has not been.
            for (source, name, last) in asked {
                me.fetch_catalog(source, lang, name, last);
            }
            me.merged(lang);
            me.merged_after_the_wait(lang, generation);
        });
    }

    /// Put the games on show without the launchers still missing once the
    /// wait for them is over: see `PATIENCE`.
    pub(super) fn merged_after_the_wait(self: &Arc<Self>, lang: Lang, generation: u64) {
        let me = self.clone();
        self.rt.spawn(async move {
            tokio::time::sleep(PATIENCE + Duration::from_millis(50)).await;
            if me.catalogs.generation.load(Ordering::Relaxed) == generation {
                me.merged(lang);
            }
        });
    }

    /// Ask the launchers again whose answer has aged. Costs nothing
    /// otherwise; the interface calls it whenever it lays itself out, which
    /// it does not do while nobody looks.
    ///
    /// Returns how long it is until the next of the launchers that did not
    /// answer, or not in full, is to be asked again (see `RETRY`), if any
    /// is waiting for that: the interface has itself laid out again by
    /// then. A window that is only looked at is not laid out otherwise,
    /// and what is on show would stay behind long after the network is
    /// back. Whatever was due has just been asked and counts as had until
    /// it has ended, so this is never "now" over and over.
    pub fn refresh_catalogs(self: &Arc<Self>, lang: Lang) -> Option<Duration> {
        for source in Source::ALL {
            if !Asked::due(self.catalogs.asked.lock().get(&source)) {
                continue;
            }
            let name = Self::kept_catalog(source, lang);
            let last = read_kept(&name);
            self.fetch_catalog(source, lang, name, last);
        }
        next_retry(&self.catalogs.asked.lock())
    }

    /// Ask the launchers again that could not be reached, where none could
    /// and nothing is kept from last time: each a minute after it failed
    /// (see `RETRY`), without waiting for a click. What went wrong stays on
    /// show meanwhile (see `takes_the_place`), and their answers are waited
    /// for as at the start (see `PATIENCE`): a game is not to come up on
    /// the server of whichever answers first and move to its own a moment
    /// later. Returns how long it is until the next of them is to be asked;
    /// the interface, which calls this whenever it lays that page out, has
    /// itself laid out again by then.
    pub fn ask_failed_again(self: &Arc<Self>, lang: Lang) -> Option<Duration> {
        let due: Vec<Source> = {
            let asked = self.catalogs.asked.lock();
            Source::ALL.into_iter().filter(|source| Asked::due(asked.get(source))).collect()
        };
        if !due.is_empty() {
            {
                let mut sources = self.catalogs.sources.lock();
                for source in &due {
                    if !matches!(sources.get(source), Some(SourceState::Ready(_))) {
                        sources.insert(*source, SourceState::Loading);
                    }
                }
            }
            *self.catalogs.since.lock() = Some(Instant::now());
            for source in due {
                let name = Self::kept_catalog(source, lang);
                let last = read_kept(&name);
                self.fetch_catalog(source, lang, name, last);
            }
            self.merged_after_the_wait(lang, self.catalogs.generation.load(Ordering::Relaxed));
        }
        next_retry(&self.catalogs.asked.lock())
    }

    /// Begin again after no launcher could be reached.
    pub fn retry_catalogs(&self) {
        self.catalogs.sources.lock().clear();
        self.catalogs.answered.lock().clear();
        self.catalogs.asked.lock().clear();
        self.catalogs.unheard.lock().clear();
        self.catalogs.as_of.lock().clear();
        *self.catalogs.since.lock() = None;
        *self.catalogs.shown.lock() = None;
    }

    /// Whether what is on show of the games of `source` is not what its
    /// launcher has now, because it did not answer when last asked, or not
    /// in full: since when it stands (seconds since 1970), and what went
    /// wrong. `None` while an answer is still awaited for the first time:
    /// only an ask that has ended says so.
    pub fn behind(&self, source: Source) -> Option<(i64, String)> {
        let why = self.catalogs.unheard.lock().get(&source)?.clone();
        let at = *self.catalogs.as_of.lock().get(&source)?;
        Some((at, why))
    }

    /// Put down how the ask of `source` that has just ended went: `missed`
    /// is what went wrong, if anything did, and whether part of the answer
    /// was had all the same. In the log when it begins and when it is over.
    pub(super) fn heard(&self, source: Source, missed: Option<(String, bool)>) {
        let mut unheard = self.catalogs.unheard.lock();
        match missed {
            None => {
                if unheard.remove(&source).is_some() {
                    crate::note!("{} answers again", source.key());
                }
            }
            Some((why, in_part)) => {
                if unheard.insert(source, why.clone()).is_none() {
                    match in_part {
                        true => crate::note!("the games of {} were had in part, the rest is as it was kept: {}", source.key(), why),
                        false => crate::note!("the games of {} could not be asked for: {}", source.key(), why),
                    }
                }
            }
        }
    }

    pub(super) fn fetch_catalog(self: &Arc<Self>, source: Source, lang: Lang, name: String, last: Option<RawCatalog>) {
        // Marked as had until it is known not to be: nobody asks twice.
        self.catalogs.asked.lock().insert(source, Asked::now(true));
        let generation = self.catalogs.generation.load(Ordering::Relaxed);
        let me = self.clone();
        self.rt.spawn(async move {
            let answer = me.api.catalog(source, lang.api_code(source.region()), last.as_ref()).await;
            let answer = match answer {
                // The folders of the games are looked at again, and the
                // answer is kept for the next run: not on a thread the
                // downloads and the other answers share. Kept whatever has
                // been dropped meanwhile: the file is named for the launcher
                // and the language, and this is what that launcher said.
                Ok((raw, missed)) => {
                    let me = me.clone();
                    let read = move || {
                        let games = me.games_from(source, &raw, lang)?;
                        keep(&name, &raw);
                        Ok((games, raw.fetched, missed))
                    };
                    tokio::task::spawn_blocking(read).await.unwrap_or_else(|e| Err(anyhow::anyhow!(e)))
                }
                Err(e) => Err(e),
            };
            if me.catalogs.generation.load(Ordering::Relaxed) != generation {
                return;
            }
            match answer {
                Ok((games, said_at, missed)) => {
                    let whole = missed.is_none();
                    me.catalogs.asked.lock().insert(source, Asked::now(whole));
                    let mut sources = me.catalogs.sources.lock();
                    sources.insert(source, SourceState::Ready(games));
                    // In part from what was kept, its versions may be the
                    // old ones still: that is no answer to wait for. With
                    // the games in one hold, so that nobody puts together
                    // the old games and reads them as answered afresh.
                    if whole {
                        me.catalogs.answered.lock().insert(source);
                    }
                    me.catalogs.as_of.lock().insert(source, said_at);
                    drop(sources);
                    me.heard(source, missed.map(|e| (format!("{:#}", e), true)));
                }
                Err(e) => {
                    me.catalogs.asked.lock().insert(source, Asked::now(false));
                    let why = format!("{:#}", e);
                    // What is on show stays: older, but there.
                    let mut sources = me.catalogs.sources.lock();
                    if !matches!(sources.get(&source), Some(SourceState::Ready(_))) {
                        sources.insert(source, SourceState::Failed(why.clone()));
                    }
                    drop(sources);
                    me.heard(source, Some((why, false)));
                }
            }
            me.merged(lang);
        });
    }

    /// News, banners and links of a game: those of last time at once, then
    /// those of now; asked for again when they have aged, and sooner when
    /// the server could not be reached.
    pub fn load_content(self: &Arc<Self>, entry: &GameEntry, lang: Lang) {
        let (source, game_id) = (entry.news.0, entry.news.1.as_str());
        let code = lang.api_code(source.region());
        {
            let mut asked = self.catalogs.contents_asked.lock();
            if !Asked::due(asked.get(game_id)) {
                return;
            }
            asked.insert(game_id.to_string(), Asked::now(true));
        }
        let name = format!("content-{}-{}-{}", source.key(), code, game_id);
        {
            let mut contents = self.catalogs.contents.lock();
            if !contents.contains_key(game_id) {
                let last = read_kept::<serde_json::Value>(&name).and_then(|raw| api::parse_content(&raw).ok());
                contents.insert(game_id.to_string(), last.map(Arc::new));
            }
        }
        let generation = self.catalogs.generation.load(Ordering::Relaxed);
        let me = self.clone();
        let id = game_id.to_string();
        self.rt.spawn(async move {
            let answer = me.api.content_raw(source, &id, code).await;
            let answer = answer.and_then(|raw| Ok((api::parse_content(&raw)?, raw)));
            if me.catalogs.generation.load(Ordering::Relaxed) != generation {
                return;
            }
            me.catalogs.contents_asked.lock().insert(id.clone(), Asked::now(answer.is_ok()));
            match answer {
                Ok((content, raw)) => {
                    if me.catalogs.unheard_news.lock().remove(&id) {
                        crate::note!("the news of {} ({}) can be had again", id, source.key());
                    }
                    // Kept behind this thread, which the downloads share,
                    // and not waited for.
                    tokio::task::spawn_blocking(move || keep(&name, &raw));
                    me.catalogs.contents.lock().insert(id, Some(Arc::new(content)));
                }
                Err(e) => {
                    // In the log when it begins, not with every try of a
                    // day without a network.
                    if me.catalogs.unheard_news.lock().insert(id.clone()) {
                        crate::note!("the news of {} ({}) could not be asked for: {:#}", id, source.key(), e);
                    }
                    // Nothing to show rather than a spinner that never ends;
                    // what was shown before stays.
                    me.catalogs.contents.lock().entry(id).or_insert(None).get_or_insert_with(Default::default);
                }
            }
            me.ctx.request_repaint();
        });
    }

    /// Ask each launcher that has a game installed which versions it has
    /// now: one small request each, where asking for everything about its
    /// games takes four. The game folders are not read again for it: a disk
    /// that has gone to sleep is left asleep.
    pub(super) async fn ask_versions(self: &Arc<Self>) {
        let Some(catalog) = self.catalogs.ready() else { return };
        let installed: Vec<String> = self.installs.found.lock().iter().filter(|(_, i)| i.complete()).map(|(id, _)| id.clone()).collect();
        let generation = self.catalogs.generation.load(Ordering::Relaxed);
        let mut heard = false;
        let mut failed = None;
        for source in Source::ALL {
            let has = |e: &Arc<GameEntry>| e.source == source && installed.contains(&e.game.id);
            if !catalog.games.iter().flat_map(|g| g.servers.iter()).any(has) {
                continue;
            }
            match self.api.branches(source).await {
                Ok(branches) => heard |= self.heard_versions(generation, |e| branches.iter().find(|b| b.game.id == e.game.id).cloned()),
                Err(e) => failed = Some(e),
            }
        }
        // In the log when it changes, not every half hour of a day offline.
        if self.catalogs.deaf.swap(failed.is_some(), Ordering::Relaxed) != failed.is_some() {
            match &failed {
                None => crate::note!("the versions of the games can be asked for again"),
                Some(e) => crate::note!("the versions of the games could not be asked for while the window is away: {:#}", e),
            }
        }
        // HOYOMI_DEBUG_VERSIONS=<game id>=<version>[+<pre-download>],...:
        // as if the server had said so of these games (testing what is
        // announced, whatever the servers have at the moment).
        if let Ok(pretended) = std::env::var("HOYOMI_DEBUG_VERSIONS") {
            let said: Vec<(&str, &str, Option<&str>)> = pretended
                .split(',')
                .filter_map(|one| one.split_once('='))
                .map(|(id, versions)| match versions.split_once('+') {
                    Some((main, pre)) => (id, main, Some(pre)),
                    None => (id, versions, None),
                })
                .collect();
            heard |= self.heard_versions(generation, |e| {
                let (_, main, pre) = said.iter().find(|(id, ..)| *id == e.game.id)?;
                let mut branch = e.branch.clone().unwrap_or_default();
                let named = |tag: &str| api::Branch { tag: tag.to_string(), ..branch.main.clone().unwrap_or_default() };
                branch.pre_download = pre.map(named);
                branch.main = Some(named(main));
                Some(branch)
            });
        }
        if heard {
            // The window finds the games as they are now when it comes back.
            let lang = self.settings.lock().language;
            self.merge(lang);
        }
    }

    /// Put the versions `said` has for the games where the games are kept.
    /// Returns whether that was done: not if everything loaded was dropped
    /// since the question was asked (`generation`).
    fn heard_versions(&self, generation: u64, said: impl Fn(&GameEntry) -> Option<GameBranch>) -> bool {
        let mut sources = self.catalogs.sources.lock();
        if self.catalogs.generation.load(Ordering::Relaxed) != generation {
            return false;
        }
        for state in sources.values_mut() {
            let SourceState::Ready(entries) = state else { continue };
            for e in entries.iter_mut() {
                if let Some(branch) = said(e) {
                    e.branch = Some(branch);
                }
            }
        }
        true
    }
}
