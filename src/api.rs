//! HoYoPlay launcher API + Sophon build API client.

use anyhow::{anyhow, bail, Context, Result};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::Value;
use std::time::Duration;

pub const USER_AGENT: &str = concat!("hoyoMILauncher/", env!("CARGO_PKG_VERSION"));

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug, Serialize, Deserialize, Default)]
pub enum Region {
    #[default]
    Global,
    China,
}

impl Region {
    fn api_base(self) -> &'static str {
        match self {
            Region::Global => "https://sg-hyp-api.hoyoverse.com/hyp/hyp-connect/api",
            Region::China => "https://hyp-api.mihoyo.com/hyp/hyp-connect/api",
        }
    }

    fn sophon_base(self) -> &'static str {
        match self {
            Region::Global => "https://sg-public-api.hoyoverse.com/downloader/sophon_chunk/api",
            Region::China => "https://api-takumi.mihoyo.com/downloader/sophon_chunk/api",
        }
    }

    pub fn key(self) -> &'static str {
        match self {
            Region::Global => "global",
            Region::China => "cn",
        }
    }
}

/// One of miHoYo's own launchers, whose games this one offers: HoYoPlay
/// outside and inside mainland China, and the launchers that come with
/// Bilibili's editions of three of the games. A game's servers come from
/// several of them, and a game has another id on each.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum Source {
    Global,
    China,
    BiliGenshin,
    BiliStarRail,
    BiliZenless,
}

impl Source {
    pub const ALL: [Source; 5] =
        [Source::Global, Source::China, Source::BiliGenshin, Source::BiliStarRail, Source::BiliZenless];

    /// Whose servers answer for it, and which side of the games it has.
    pub fn region(self) -> Region {
        match self {
            Source::Global => Region::Global,
            _ => Region::China,
        }
    }

    pub fn bilibili(self) -> bool {
        !matches!(self, Source::Global | Source::China)
    }

    pub fn launcher_id(self) -> &'static str {
        match self {
            Source::Global => "VYTpXlbWo8",
            Source::China => "jGHBHlcOq1",
            Source::BiliGenshin => "umfgRO5gh5",
            Source::BiliStarRail => "6P5gHMNyK3",
            Source::BiliZenless => "xV0f4r1GT0",
        }
    }

    /// Its name in the names of kept files.
    pub fn key(self) -> &'static str {
        match self {
            Source::Global => "global",
            Source::China => "cn",
            Source::BiliGenshin => "bili-hk4e",
            Source::BiliStarRail => "bili-hkrpg",
            Source::BiliZenless => "bili-nap",
        }
    }

    /// The source called `global`, `cn` or `bilibili` on the command line,
    /// for the game `biz` (`hk4e_cn`): Bilibili has one launcher per game.
    pub fn named(name: &str, biz: &str) -> Option<Source> {
        match (name, biz.split('_').next().unwrap_or(biz)) {
            ("global", _) => Some(Source::Global),
            ("cn", _) => Some(Source::China),
            ("bilibili", "hk4e") => Some(Source::BiliGenshin),
            ("bilibili", "hkrpg") => Some(Source::BiliStarRail),
            ("bilibili", "nap") => Some(Source::BiliZenless),
            _ => None,
        }
    }
}

/// Treat JSON `null` the same as a missing field.
fn nd<'de, D, T>(d: D) -> std::result::Result<T, D::Error>
where
    D: Deserializer<'de>,
    T: Default + Deserialize<'de>,
{
    Ok(Option::<T>::deserialize(d)?.unwrap_or_default())
}

#[derive(Deserialize)]
struct Envelope<T> {
    retcode: i64,
    #[serde(default)]
    message: String,
    data: Option<T>,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
pub struct ImageRef {
    #[serde(deserialize_with = "nd")]
    pub url: String,
    #[serde(deserialize_with = "nd")]
    pub link: String,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
pub struct GameId {
    pub id: String,
    pub biz: String,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
pub struct GameDisplay {
    #[serde(deserialize_with = "nd")]
    pub name: String,
    #[serde(deserialize_with = "nd")]
    pub icon: ImageRef,
    #[serde(deserialize_with = "nd")]
    pub background: ImageRef,
    #[serde(deserialize_with = "nd")]
    pub introduction: String,
}

/// One of the servers a launcher has of a single game (Honkai Impact 3rd
/// outside China has five). Each is a game of its own, with its own id,
/// version and files.
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
pub struct GameServer {
    #[serde(deserialize_with = "nd")]
    pub game_id: String,
    /// What the launcher calls it, in the language asked for: "JP Server".
    #[serde(deserialize_with = "nd")]
    pub i18n_description: String,
    /// `jp_official` and the like.
    #[serde(deserialize_with = "nd")]
    pub package_name: String,
    /// The name the game goes by there, which is the one it keeps its
    /// settings under.
    #[serde(deserialize_with = "nd")]
    pub auto_scan_registry_key: String,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
pub struct Game {
    pub id: String,
    pub biz: String,
    #[serde(deserialize_with = "nd")]
    pub display: GameDisplay,
    /// Empty for a game with one server.
    #[serde(deserialize_with = "nd")]
    pub game_server_configs: Vec<GameServer>,
}

impl Game {
    /// What the game is called on both servers alike: `hkrpg` for
    /// `hkrpg_cn` and `hkrpg_global`, whose ids have nothing in common.
    pub fn key(&self) -> &str {
        self.biz.split('_').next().unwrap_or(&self.biz)
    }
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
pub struct Category {
    #[serde(deserialize_with = "nd")]
    pub category_id: String,
    #[serde(deserialize_with = "nd")]
    pub matching_field: String,
    #[serde(rename = "type", deserialize_with = "nd")]
    pub kind: String,
    #[serde(deserialize_with = "nd")]
    pub scenarios: Vec<String>,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
pub struct Branch {
    pub package_id: String,
    pub branch: String,
    pub password: String,
    pub tag: String,
    #[serde(deserialize_with = "nd")]
    pub diff_tags: Vec<String>,
    #[serde(deserialize_with = "nd")]
    pub categories: Vec<Category>,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
pub struct GameBranch {
    pub game: GameId,
    pub main: Option<Branch>,
    pub pre_download: Option<Branch>,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
pub struct LaunchConfig {
    pub game: GameId,
    #[serde(deserialize_with = "nd")]
    pub exe_file_name: String,
    #[serde(deserialize_with = "nd")]
    pub installation_dir: String,
    #[serde(deserialize_with = "nd")]
    pub game_screenshot_dir: String,
    #[serde(deserialize_with = "nd")]
    pub game_log_gen_dir: String,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
pub struct Background {
    #[serde(deserialize_with = "nd")]
    pub background: ImageRef,
    /// A looping video to show in place of `background`, if any.
    #[serde(deserialize_with = "nd")]
    pub video: ImageRef,
    /// Logo and slogan, transparent elsewhere, drawn over the wallpaper.
    #[serde(deserialize_with = "nd")]
    pub theme: ImageRef,
    #[serde(deserialize_with = "nd")]
    pub icon: ImageRef,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
pub struct BasicInfo {
    pub game: GameId,
    #[serde(deserialize_with = "nd")]
    pub backgrounds: Vec<Background>,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
pub struct Banner {
    #[serde(deserialize_with = "nd")]
    pub image: ImageRef,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
pub struct Post {
    #[serde(rename = "type", deserialize_with = "nd")]
    pub kind: String,
    #[serde(deserialize_with = "nd")]
    pub title: String,
    #[serde(deserialize_with = "nd")]
    pub link: String,
    #[serde(deserialize_with = "nd")]
    pub date: String,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
pub struct SocialLink {
    #[serde(deserialize_with = "nd")]
    pub title: String,
    #[serde(deserialize_with = "nd")]
    pub link: String,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
pub struct SocialMedia {
    #[serde(deserialize_with = "nd")]
    pub icon: ImageRef,
    #[serde(deserialize_with = "nd")]
    pub links: Vec<SocialLink>,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
pub struct Content {
    #[serde(deserialize_with = "nd")]
    pub banners: Vec<Banner>,
    #[serde(deserialize_with = "nd")]
    pub posts: Vec<Post>,
    #[serde(deserialize_with = "nd")]
    pub social_media_list: Vec<SocialMedia>,
}

// ---------------------------------------------------------------- Sophon

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
pub struct ManifestFile {
    pub id: String,
    pub checksum: String,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
pub struct DownloadInfo {
    pub compression: i32,
    #[serde(deserialize_with = "nd")]
    pub url_prefix: String,
    #[serde(deserialize_with = "nd")]
    pub url_suffix: String,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
pub struct ManifestStats {
    #[serde(deserialize_with = "nd")]
    pub compressed_size: String,
    #[serde(deserialize_with = "nd")]
    pub uncompressed_size: String,
    #[serde(deserialize_with = "nd")]
    pub file_count: String,
    #[serde(deserialize_with = "nd")]
    pub chunk_count: String,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
pub struct SophonManifestInfo {
    #[serde(deserialize_with = "nd")]
    pub category_id: String,
    #[serde(deserialize_with = "nd")]
    pub category_name: String,
    pub manifest: ManifestFile,
    pub chunk_download: DownloadInfo,
    pub manifest_download: DownloadInfo,
    #[serde(deserialize_with = "nd")]
    pub matching_field: String,
    #[serde(deserialize_with = "nd")]
    pub stats: ManifestStats,
}

impl SophonManifestInfo {
    pub fn uncompressed_size(&self) -> u64 {
        self.stats.uncompressed_size.parse().unwrap_or(0)
    }
    pub fn compressed_size(&self) -> u64 {
        self.stats.compressed_size.parse().unwrap_or(0)
    }
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
pub struct SophonBuild {
    pub build_id: String,
    pub tag: String,
    #[serde(deserialize_with = "nd")]
    pub manifests: Vec<SophonManifestInfo>,
}

#[derive(Deserialize, Default)]
struct GamesData {
    #[serde(default, deserialize_with = "nd")]
    games: Vec<Game>,
}
#[derive(Deserialize, Default)]
struct BasicData {
    #[serde(default, deserialize_with = "nd")]
    game_info_list: Vec<BasicInfo>,
}
#[derive(Deserialize, Default)]
struct BranchData {
    #[serde(default, deserialize_with = "nd")]
    game_branches: Vec<GameBranch>,
}
#[derive(Deserialize, Default)]
struct ConfigData {
    #[serde(default, deserialize_with = "nd")]
    launch_configs: Vec<LaunchConfig>,
}
/// What a game needs on top of its own files to sign in through another
/// company's accounts (Bilibili's): an archive to unpack into its folder.
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
pub struct ChannelSdk {
    pub version: String,
    #[serde(deserialize_with = "nd")]
    pub channel_sdk_pkg: SdkPackage,
    /// The file in the archive that lists the others.
    #[serde(deserialize_with = "nd")]
    pub pkg_version_file_name: String,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
pub struct SdkPackage {
    #[serde(deserialize_with = "nd")]
    pub url: String,
    #[serde(deserialize_with = "nd")]
    pub md5: String,
    #[serde(deserialize_with = "nd")]
    pub size: String,
    #[serde(deserialize_with = "nd")]
    pub decompressed_size: String,
}

#[derive(Deserialize, Default)]
struct SdkData {
    #[serde(default, deserialize_with = "nd")]
    game_channel_sdks: Vec<ChannelSdk>,
}
#[derive(Deserialize, Default)]
struct ContentData {
    #[serde(default, deserialize_with = "nd")]
    content: Content,
}

/// What the launcher API said about the games of one launcher, as it said
/// it: kept on disk, so that the launcher has its games before the server
/// has answered, and when it cannot be reached at all.
#[derive(Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct RawCatalog {
    pub games: Value,
    pub basic: Value,
    pub branches: Value,
    pub configs: Value,
    /// When the server said so, in seconds since 1970: all of it, or what
    /// is oldest of it where a part was taken from an answer before.
    pub fetched: i64,
}

pub struct CatalogParts {
    pub games: Vec<Game>,
    pub basic: Vec<BasicInfo>,
    pub branches: Vec<GameBranch>,
    pub configs: Vec<LaunchConfig>,
}

impl RawCatalog {
    /// Put together what four requests brought. The list of games has to be
    /// new. Of the rest, a part that could not be had is taken from `last`,
    /// what was had before: a game must not look as if it had no version or
    /// no executable because one request went wrong. Also says what went
    /// wrong with the first part that is not new, if any is not: `None`
    /// when everything is.
    pub fn merge(
        games: Result<Value>,
        basic: Result<Value>,
        branches: Result<Value>,
        configs: Result<Value>,
        last: Option<&RawCatalog>,
        now: i64,
    ) -> Result<(RawCatalog, Option<anyhow::Error>)> {
        let mut missed = None;
        // Whether a part is what was had before.
        let mut old_in_it = false;
        let mut part = |new: Result<Value>, old: Option<&Value>, needed: bool| match (new, old) {
            (Ok(new), _) => Ok(new),
            (Err(e), Some(old)) if !old.is_null() => {
                missed.get_or_insert(e);
                old_in_it = true;
                Ok(old.clone())
            }
            (Err(e), _) if needed => Err(e),
            (Err(e), _) => {
                missed.get_or_insert(e);
                Ok(Value::Null)
            }
        };
        let mut raw = RawCatalog {
            games: games?,
            basic: part(basic, last.map(|l| &l.basic), false)?,
            branches: part(branches, last.map(|l| &l.branches), true).context("the versions of the games could not be loaded")?,
            configs: part(configs, last.map(|l| &l.configs), true).context("the launch settings of the games could not be loaded")?,
            fetched: now,
        };
        // (One kept before answers had their time put down has none.)
        if let (true, Some(last)) = (old_in_it, last.filter(|last| last.fetched > 0)) {
            raw.fetched = last.fetched;
        }
        // Not to be kept if it cannot be read.
        raw.parse()?;
        Ok((raw, missed))
    }

    pub fn parse(&self) -> Result<CatalogParts> {
        fn of<T: DeserializeOwned + Default>(value: &Value) -> Result<T> {
            if value.is_null() {
                return Ok(T::default());
            }
            Ok(T::deserialize(value)?)
        }
        // A game's id and kind go into file names, folder names and web
        // addresses as they are: one that is more than a name is left out.
        let plain = |name: &str| crate::util::plain_name(name, 64);
        let mut games = of::<GamesData>(&self.games)?.games;
        games.retain(|g| plain(&g.id) && plain(&g.biz));
        for g in &mut games {
            g.game_server_configs.retain(|s| plain(&s.game_id));
        }
        Ok(CatalogParts {
            games,
            basic: of::<BasicData>(&self.basic)?.game_info_list,
            branches: of::<BranchData>(&self.branches)?.game_branches,
            configs: of::<ConfigData>(&self.configs)?.launch_configs,
        })
    }
}

/// News, banners and links of one game, from what `Api::content_raw` gave.
pub fn parse_content(raw: &Value) -> Result<Content> {
    Ok(ContentData::deserialize(raw)?.content)
}

/// The body of `resp`, given up on once it is longer than `most` bytes:
/// how much a server sends is the server's choice, and all of it is held
/// in memory.
pub async fn body(resp: reqwest::Response, most: usize) -> Result<Vec<u8>> {
    body_unless_silent(resp, most, None).await
}

/// `body`, given up on as well once the server has sent nothing for as
/// long as `silence`, where that is given.
async fn body_unless_silent(mut resp: reqwest::Response, most: usize, silence: Option<Duration>) -> Result<Vec<u8>> {
    if resp.content_length().is_some_and(|n| n > most as u64) {
        bail!("the server's answer is too large ({} bytes)", resp.content_length().unwrap_or(0));
    }
    let mut out = Vec::new();
    loop {
        let piece = match silence {
            Some(silence) => tokio::time::timeout(silence, resp.chunk()).await.map_err(|_| silent(silence))??,
            None => resp.chunk().await?,
        };
        let Some(piece) = piece else { break };
        if out.len() + piece.len() > most {
            bail!("the server's answer is too large (more than {} bytes)", most);
        }
        out.extend_from_slice(&piece);
    }
    Ok(out)
}

/// What a request fails with once nothing has come of it for `silence`:
/// known for a line that carries nothing, as reqwest's own errors are.
fn silent(silence: Duration) -> anyhow::Error {
    crate::failure::marked(crate::failure::Cause::Offline, format!("nothing arrived for {:.0} seconds", silence.as_secs_f64()))
}

/// How long something large is waited for.
#[derive(Clone, Copy)]
pub(crate) struct Patience {
    /// With nothing arriving at all.
    pub silence: Duration,
    /// For the whole of it, however steadily it trickles in.
    pub whole: Duration,
}

/// For a manifest: those of the largest games are close to ten megabytes,
/// which a slow line takes minutes over. What ends the wait is a line that
/// has gone silent. The bound on the whole, all attempts together, is for
/// a server that sends a byte now and then for ever: no line a game could
/// be downloaded over ever reaches it.
const MANIFEST_PATIENCE: Patience = Patience { silence: Duration::from_secs(30), whole: Duration::from_secs(30 * 60) };

/// Fetch what is at `url`, `most` bytes of it at the most, for as long as
/// it keeps coming (see `Patience`). The limit `http` has for a request as
/// a whole, which is one for small answers, does not apply.
pub(crate) async fn large(http: &reqwest::Client, url: &str, most: usize, patience: Patience) -> Result<Vec<u8>> {
    let asked = http.get(url).timeout(patience.whole).send();
    let resp = tokio::time::timeout(patience.silence, asked).await.map_err(|_| silent(patience.silence))??;
    body_unless_silent(resp.error_for_status()?, most, Some(patience.silence)).await
}

/// Unpack a manifest, which is not to be larger than `most` bytes unpacked
/// (a few bytes of zstd can stand for any amount of zeros).
fn unpack(raw: &[u8], most: u64) -> Result<Vec<u8>> {
    use std::io::Read;
    let mut out = Vec::new();
    zstd::stream::Decoder::new(raw)?.take(most + 1).read_to_end(&mut out)?;
    if out.len() as u64 > most {
        bail!("the manifest is too large");
    }
    Ok(out)
}

/// What a request fails with while HOYOMI_DEBUG_OFFLINE is set: as it
/// does without a network, and known for that (see `failure`).
pub fn offline() -> anyhow::Error {
    crate::failure::marked(crate::failure::Cause::Offline, "no connection (simulated)")
}

/// Whether the request for `url` is to fail as without a network, with
/// HOYOMI_DEBUG_OFFLINE set to `how`, `since` the first request of the run:
/// see `Api::get_once`.
fn offline_now(how: &str, url: &str, since: Duration) -> bool {
    match how.strip_prefix("for=") {
        Some(secs) => secs.parse().is_ok_and(|secs: f32| since.as_secs_f32() < secs),
        None => how != "builds" || url.contains("/getBuild?"),
    }
}

#[derive(Clone)]
pub struct Api {
    http: reqwest::Client,
}

impl Api {
    pub fn new() -> Result<Self> {
        let http = crate::trust::with_windows(reqwest::Client::builder())
            .user_agent(USER_AGENT)
            .connect_timeout(Duration::from_secs(10))
            // For small answers. What may be large is given a limit of its
            // own in place of this one (see `large`).
            .timeout(Duration::from_secs(60))
            // What is asked at the start is asked all at once, each
            // question over a connection of its own, and not again for
            // half an hour: none of them is worth keeping open till then.
            .pool_idle_timeout(Duration::from_secs(15))
            .pool_max_idle_per_host(2)
            // Everything here decides what gets installed and run, and
            // pictures and pages named by it are fetched unasked: none of
            // it over a connection anybody on the way could rewrite.
            .https_only(true)
            .build()?;
        Ok(Self { http })
    }

    pub fn http(&self) -> &reqwest::Client {
        &self.http
    }

    async fn get<T: DeserializeOwned>(&self, url: &str) -> Result<T> {
        let mut last = None;
        for attempt in 0..3 {
            if attempt > 0 {
                tokio::time::sleep(Duration::from_millis(400 * attempt)).await;
            }
            match self.get_once::<T>(url).await {
                Ok(v) => return Ok(v),
                Err(e) => last = Some(e),
            }
        }
        Err(last.unwrap())
    }

    async fn get_once<T: DeserializeOwned>(&self, url: &str) -> Result<T> {
        // HOYOMI_DEBUG_OFFLINE=1: as without a network (UI testing). With
        // =builds, only for the first thing every task asks, which build
        // it is to fetch: the games are heard of as ever, and whatever is
        // started fails before it has downloaded anything. With
        // =for=<seconds>, only for that long after the first request of
        // the run: a network that comes up a moment after the launcher.
        if let Some(how) = std::env::var_os("HOYOMI_DEBUG_OFFLINE") {
            static BEGAN: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();
            let since = BEGAN.get_or_init(std::time::Instant::now).elapsed();
            if offline_now(&how.to_string_lossy(), url, since) {
                return Err(offline());
            }
        }
        let resp = self.http.get(url).send().await?.error_for_status()?;
        let body = body(resp, 32 << 20).await?;
        let env: Envelope<T> = serde_json::from_slice(&body)
            .with_context(|| format!("unexpected response from {}", url))?;
        if env.retcode != 0 {
            bail!("API error {}: {}", env.retcode, env.message);
        }
        env.data.ok_or_else(|| anyhow!("API returned no data"))
    }

    pub async fn branches(&self, s: Source) -> Result<Vec<GameBranch>> {
        let url = format!(
            "{}/getGameBranches?launcher_id={}",
            s.region().api_base(),
            s.launcher_id()
        );
        Ok(self.get::<BranchData>(&url).await?.game_branches)
    }

    pub async fn launch_configs(&self, s: Source) -> Result<Vec<LaunchConfig>> {
        let url = format!(
            "{}/getGameConfigs?launcher_id={}",
            s.region().api_base(),
            s.launcher_id()
        );
        Ok(self.get::<ConfigData>(&url).await?.launch_configs)
    }

    /// Everything about the games of a launcher, in four requests at once.
    /// See `RawCatalog::merge` for what `last` is for.
    pub async fn catalog(&self, s: Source, lang: &str, last: Option<&RawCatalog>) -> Result<(RawCatalog, Option<anyhow::Error>)> {
        let base = s.region().api_base();
        let id = s.launcher_id();
        let games = format!("{}/getGames?launcher_id={}&language={}", base, id, lang);
        let basic = format!("{}/getAllGameBasicInfo?launcher_id={}&language={}", base, id, lang);
        let branches = format!("{}/getGameBranches?launcher_id={}", base, id);
        let configs = format!("{}/getGameConfigs?launcher_id={}", base, id);
        let (games, basic, branches, configs) = tokio::join!(
            self.get::<Value>(&games),
            self.get::<Value>(&basic),
            self.get::<Value>(&branches),
            self.get::<Value>(&configs),
        );
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_secs() as i64);
        RawCatalog::merge(games, basic, branches, configs, last, now)
    }

    /// A game's news as the server gave it; `parse_content` reads it.
    pub async fn content_raw(&self, s: Source, game_id: &str, lang: &str) -> Result<Value> {
        let url = format!(
            "{}/getGameContent?launcher_id={}&game_id={}&language={}",
            s.region().api_base(),
            s.launcher_id(),
            game_id,
            lang
        );
        let raw = self.get::<Value>(&url).await?;
        parse_content(&raw)?;
        Ok(raw)
    }

    /// What the game with this id needs to sign in through Bilibili, if
    /// the launcher `s` is one of Bilibili's editions.
    pub async fn channel_sdk(&self, s: Source, game_id: &str) -> Result<Option<ChannelSdk>> {
        if !s.bilibili() {
            return Ok(None);
        }
        // 14 is Bilibili among the channels a game is published through.
        let url = format!(
            "{}/getGameChannelSDKs?channel=14&game_ids[]={}&launcher_id={}&sub_channel=0",
            s.region().api_base(),
            game_id,
            s.launcher_id()
        );
        Ok(self.get::<SdkData>(&url).await?.game_channel_sdks.into_iter().next())
    }

    pub async fn sophon_build(&self, r: Region, b: &Branch) -> Result<SophonBuild> {
        let base = format!(
            "{}/getBuild?branch={}&package_id={}&password={}",
            r.sophon_base(),
            b.branch,
            b.package_id,
            b.password
        );
        // Pinning the tag works for `main`; the pre-download branch answers
        // "not found" when a tag is passed, so fall back to the branch head.
        if !b.tag.is_empty() {
            if let Ok(build) = self
                .get_once::<SophonBuild>(&format!("{}&tag={}", base, b.tag))
                .await
            {
                return Ok(build);
            }
        }
        let build = self.get::<SophonBuild>(&base).await?;
        if !b.tag.is_empty() && !build.tag.is_empty() && build.tag != b.tag {
            bail!(
                "the server offers version {} but {} was requested",
                build.tag,
                b.tag
            );
        }
        Ok(build)
    }

    /// Download one manifest and return the decoded (decompressed) protobuf bytes.
    pub async fn manifest_bytes(&self, info: &SophonManifestInfo) -> Result<Vec<u8>> {
        let url = format!(
            "{}/{}{}",
            info.manifest_download.url_prefix.trim_end_matches('/'),
            info.manifest.id,
            info.manifest_download.url_suffix
        );
        let began = std::time::Instant::now();
        let mut last = None;
        for attempt in 0..4u64 {
            if attempt > 0 {
                tokio::time::sleep(Duration::from_millis(500 * attempt)).await;
            }
            let left = MANIFEST_PATIENCE.whole.saturating_sub(began.elapsed());
            if left.is_zero() {
                break;
            }
            let res: Result<Vec<u8>> = async {
                let raw = large(&self.http, &url, 256 << 20, Patience { whole: left, ..MANIFEST_PATIENCE }).await?;
                if info.manifest_download.compression == 1 {
                    unpack(&raw, 1 << 30)
                } else {
                    Ok(raw)
                }
            }
            .await;
            match res {
                Ok(v) => return Ok(v),
                Err(e) => last = Some(e),
            }
        }
        Err(last.unwrap()).with_context(|| format!("failed to download manifest {}", info.manifest.id))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn games() -> Value {
        json!({"games": [{"id": "g1", "biz": "hk4e_cn", "display": {"name": "One"}}]})
    }
    fn branches(tag: &str) -> Value {
        json!({"game_branches": [{"game": {"id": "g1", "biz": "hk4e_cn"}, "main": {"tag": tag}}]})
    }
    fn configs() -> Value {
        json!({"launch_configs": [{"game": {"id": "g1", "biz": "hk4e_cn"}, "exe_file_name": "One.exe"}]})
    }
    fn failed() -> Result<Value> {
        Err(anyhow!("timed out"))
    }

    #[test]
    fn a_part_that_fails_is_taken_from_last_time() {
        let (first, missed) = RawCatalog::merge(Ok(games()), Ok(Value::Null), Ok(branches("1.0")), Ok(configs()), None, 100).unwrap();
        assert!(missed.is_none());
        let parts = first.parse().unwrap();
        assert_eq!(parts.games[0].display.name, "One");
        assert_eq!(parts.branches[0].main.as_ref().unwrap().tag, "1.0");
        assert_eq!(parts.configs[0].exe_file_name, "One.exe");
        assert!(parts.basic.is_empty());

        // The versions cannot be had: those of last time stand, and it is
        // known that not everything is new, why, and since when it stands.
        let (second, missed) = RawCatalog::merge(Ok(games()), failed(), failed(), Ok(configs()), Some(&first), 200).unwrap();
        assert_eq!(missed.unwrap().to_string(), "timed out");
        assert_eq!(second.parse().unwrap().branches[0].main.as_ref().unwrap().tag, "1.0");
        assert_eq!(second.fetched, 100, "as old as the oldest of it");

        // A newer answer replaces them. Nothing in it is from before: what
        // is missing was never had.
        let (third, missed) = RawCatalog::merge(Ok(games()), failed(), Ok(branches("1.1")), Ok(configs()), Some(&second), 300).unwrap();
        assert!(missed.is_some(), "the pictures are still missing");
        assert_eq!(third.parse().unwrap().branches[0].main.as_ref().unwrap().tag, "1.1");
        assert_eq!(third.fetched, 300);
    }

    #[test]
    fn the_test_switch_for_no_network_can_end_by_itself() {
        let (games, build) = ("https://x/api/getGames?launcher_id=a", "https://x/api/getBuild?branch=main");
        let (soon, later) = (Duration::from_secs(5), Duration::from_secs(31));
        // =1, or anything else: everything, for as long as the run lasts.
        assert!(offline_now("1", games, soon) && offline_now("1", build, later));
        // =builds: only what a task begins with.
        assert!(!offline_now("builds", games, soon) && offline_now("builds", build, later));
        // =for=30: everything, for the first half minute.
        assert!(offline_now("for=30", games, soon) && offline_now("for=30", build, soon));
        assert!(!offline_now("for=30", games, later) && !offline_now("for=30", build, later));
        // Not a number of seconds: not offline at all, which a test notices at once.
        assert!(!offline_now("for=ever", games, soon));
    }

    #[test]
    fn games_without_versions_are_not_a_catalog() {
        // Nothing from before to fall back on: a failure, not games that
        // look as if they could not be installed.
        assert!(RawCatalog::merge(Ok(games()), Ok(Value::Null), failed(), Ok(configs()), None, 1).is_err());
        assert!(RawCatalog::merge(Ok(games()), Ok(Value::Null), Ok(branches("1.0")), failed(), None, 1).is_err());
        // No list of games: nothing new at all, whatever else arrived.
        let (last, _) = RawCatalog::merge(Ok(games()), Ok(Value::Null), Ok(branches("1.0")), Ok(configs()), None, 1).unwrap();
        assert!(RawCatalog::merge(failed(), Ok(Value::Null), Ok(branches("1.1")), Ok(configs()), Some(&last), 2).is_err());
        // An answer that is not what it should be is not kept either.
        assert!(RawCatalog::merge(Ok(json!({"games": "none"})), Ok(Value::Null), Ok(branches("1.0")), Ok(configs()), None, 1).is_err());
    }

    #[test]
    fn a_game_whose_id_is_not_a_name_is_left_out() {
        let games = json!({"games": [
            {"id": "g1", "biz": "hk4e_cn"},
            {"id": "x/../../../settings", "biz": "hk4e_cn"},
            {"id": "g3", "biz": "..\\..\\x"},
            {"id": "", "biz": "nap_cn"},
        ]});
        let (raw, _) = RawCatalog::merge(Ok(games), Ok(Value::Null), Ok(branches("1.0")), Ok(configs()), None, 1).unwrap();
        let ids: Vec<String> = raw.parse().unwrap().games.into_iter().map(|g| g.id).collect();
        assert_eq!(ids, ["g1"]);
    }

    #[test]
    fn a_manifest_does_not_unpack_without_end() {
        let zeros = zstd::stream::encode_all(&vec![0u8; 4 << 20][..], 3).unwrap();
        assert!(zeros.len() < 4096, "four megabytes of nothing pack into very little");
        assert_eq!(unpack(&zeros, 4 << 20).unwrap().len(), 4 << 20);
        assert!(unpack(&zeros, (4 << 20) - 1).is_err());
        assert!(unpack(b"not zstd", 1 << 20).is_err());
    }

    /// A server on this PC that answers one request with `pieces` pieces of
    /// a kilobyte, one every `every`, having said that there are `said`.
    fn slow_server(pieces: usize, said: usize, every: Duration) -> (String, std::thread::JoinHandle<()>) {
        use std::io::{Read, Write};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://127.0.0.1:{}/list", listener.local_addr().unwrap().port());
        let serving = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let _ = stream.read(&mut [0u8; 2048]);
            let _ = write!(stream, "HTTP/1.1 200 OK\r\ncontent-length: {}\r\nconnection: close\r\n\r\n", said * 1024);
            for i in 0..pieces {
                std::thread::sleep(every);
                if stream.write_all(&[i as u8; 1024]).is_err() {
                    return; // Given up on.
                }
            }
            // Held open until the other side closes it.
            let _ = stream.set_read_timeout(Some(Duration::from_secs(20)));
            let _ = stream.read(&mut [0u8; 16]);
        });
        (url, serving)
    }

    /// A client as that of `Api`, but with a limit on small answers that a
    /// test can wait for, and without the insistence on HTTPS.
    fn impatient() -> reqwest::Client {
        reqwest::Client::builder().timeout(Duration::from_millis(400)).no_proxy().build().unwrap()
    }

    /// A runtime that goes on by itself, as the launcher's does: it closes
    /// a connection that has been given up on.
    fn at_work() -> tokio::runtime::Runtime {
        tokio::runtime::Builder::new_multi_thread().worker_threads(1).enable_all().build().unwrap()
    }

    #[test]
    fn a_slow_line_is_waited_for_as_long_as_it_brings_something() {
        let rt = at_work();
        let patience = Patience { silence: Duration::from_secs(10), whole: Duration::from_secs(60) };
        // A second and a half in all, over a client that gives a small
        // answer less than half a second.
        let every = Duration::from_millis(100);
        let http = impatient();
        let (url, serving) = slow_server(15, 15, every);
        let got = rt.block_on(large(&http, &url, 1 << 20, patience)).unwrap();
        assert_eq!(got.len(), 15 * 1024);
        assert!(got.chunks(1024).enumerate().all(|(i, piece)| piece.iter().all(|b| *b == i as u8)));
        serving.join().unwrap();
        // Asked for as a small answer, which the lists used to be, it is
        // cut off on the way however steadily it comes.
        let (url, serving) = slow_server(15, 15, every);
        let cut_off = rt.block_on(async { body(http.get(&url).send().await?, 1 << 20).await });
        assert!(cut_off.unwrap_err().downcast_ref::<reqwest::Error>().unwrap().is_timeout());
        serving.join().unwrap();
    }

    #[test]
    fn a_server_that_falls_silent_or_trickles_for_ever_is_given_up_on() {
        let rt = at_work();
        let offline = |e: &anyhow::Error| assert_eq!(crate::failure::classify(e), Some(crate::failure::Cause::Offline), "{:#}", e);
        let ms = Duration::from_millis;
        let http = impatient();
        // Three pieces of fifteen, and then nothing.
        let (url, serving) = slow_server(3, 15, ms(10));
        let began = std::time::Instant::now();
        let e = rt.block_on(large(&http, &url, 1 << 20, Patience { silence: ms(700), whole: ms(60_000) })).unwrap_err();
        assert!(e.to_string().starts_with("nothing arrived for "), "{:#}", e);
        assert!(began.elapsed() >= ms(700) && began.elapsed() < ms(15_000), "{:?}", began.elapsed());
        offline(&e);
        serving.join().unwrap();
        // One that takes the connection and never answers at all.
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://127.0.0.1:{}/list", listener.local_addr().unwrap().port());
        let e = rt.block_on(large(&http, &url, 1 << 20, Patience { silence: ms(300), whole: ms(60_000) })).unwrap_err();
        assert!(e.to_string().starts_with("nothing arrived for "), "{:#}", e);
        offline(&e);
        // A piece now and then, without end: never silent, and over all the same.
        let (url, serving) = slow_server(400, 100_000, ms(50));
        let began = std::time::Instant::now();
        let e = rt.block_on(large(&http, &url, 1 << 30, Patience { silence: ms(10_000), whole: ms(600) })).unwrap_err();
        assert!(began.elapsed() >= ms(500) && began.elapsed() < ms(9_000), "{:?}", began.elapsed());
        offline(&e);
        serving.join().unwrap();
        // More than there may be is still not taken.
        let (url, serving) = slow_server(15, 15, ms(1));
        assert!(rt.block_on(large(&http, &url, 4096, Patience { silence: ms(10_000), whole: ms(60_000) })).is_err());
        serving.join().unwrap();
    }

    #[test]
    fn what_was_kept_reads_back() {
        let (raw, _) = RawCatalog::merge(Ok(games()), Ok(Value::Null), Ok(branches("1.0")), Ok(configs()), None, 42).unwrap();
        let text = serde_json::to_vec(&raw).unwrap();
        let back: RawCatalog = serde_json::from_slice(&text).unwrap();
        assert_eq!(back.fetched, 42);
        assert_eq!(back.parse().unwrap().games[0].id, "g1");
    }
}
