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
    pub fn launcher_id(self) -> &'static str {
        match self {
            Region::Global => "VYTpXlbWo8",
            Region::China => "jGHBHlcOq1",
        }
    }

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

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
pub struct Game {
    pub id: String,
    pub biz: String,
    #[serde(deserialize_with = "nd")]
    pub display: GameDisplay,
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
#[derive(Deserialize, Default)]
struct ContentData {
    #[serde(default, deserialize_with = "nd")]
    content: Content,
}

/// What the launcher API said about the games of one region, as it said
/// it: kept on disk, so that the launcher has its games before the server
/// has answered, and when it cannot be reached at all.
#[derive(Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct RawCatalog {
    pub games: Value,
    pub basic: Value,
    pub branches: Value,
    pub configs: Value,
    /// When the server said so, in seconds since 1970.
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
    /// no executable because one request went wrong. Also says whether
    /// everything is new.
    pub fn merge(
        games: Result<Value>,
        basic: Result<Value>,
        branches: Result<Value>,
        configs: Result<Value>,
        last: Option<&RawCatalog>,
        now: i64,
    ) -> Result<(RawCatalog, bool)> {
        let mut whole = true;
        let mut part = |new: Result<Value>, old: Option<&Value>, needed: bool| match (new, old) {
            (Ok(new), _) => Ok(new),
            (Err(_), Some(old)) if !old.is_null() => {
                whole = false;
                Ok(old.clone())
            }
            (Err(e), _) if needed => Err(e),
            (Err(_), _) => {
                whole = false;
                Ok(Value::Null)
            }
        };
        let raw = RawCatalog {
            games: games?,
            basic: part(basic, last.map(|l| &l.basic), false)?,
            branches: part(branches, last.map(|l| &l.branches), true).context("the versions of the games could not be loaded")?,
            configs: part(configs, last.map(|l| &l.configs), true).context("the launch settings of the games could not be loaded")?,
            fetched: now,
        };
        // Not to be kept if it cannot be read.
        raw.parse()?;
        Ok((raw, whole))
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
        let named = |g: &Game| crate::util::plain_name(&g.id, 64) && crate::util::plain_name(&g.biz, 64);
        Ok(CatalogParts {
            games: of::<GamesData>(&self.games)?.games.into_iter().filter(named).collect(),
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
pub async fn body(mut resp: reqwest::Response, most: usize) -> Result<Vec<u8>> {
    if resp.content_length().is_some_and(|n| n > most as u64) {
        bail!("the server's answer is too large ({} bytes)", resp.content_length().unwrap_or(0));
    }
    let mut out = Vec::new();
    while let Some(piece) = resp.chunk().await? {
        if out.len() + piece.len() > most {
            bail!("the server's answer is too large (more than {} bytes)", most);
        }
        out.extend_from_slice(&piece);
    }
    Ok(out)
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

#[derive(Clone)]
pub struct Api {
    http: reqwest::Client,
}

impl Api {
    pub fn new() -> Result<Self> {
        let http = reqwest::Client::builder()
            .user_agent(USER_AGENT)
            .connect_timeout(Duration::from_secs(10))
            .timeout(Duration::from_secs(60))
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
        // HOYOMI_DEBUG_OFFLINE=1: as without a network (UI testing).
        if std::env::var_os("HOYOMI_DEBUG_OFFLINE").is_some() {
            bail!("no connection (simulated)");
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

    pub async fn branches(&self, r: Region) -> Result<Vec<GameBranch>> {
        let url = format!(
            "{}/getGameBranches?launcher_id={}",
            r.api_base(),
            r.launcher_id()
        );
        Ok(self.get::<BranchData>(&url).await?.game_branches)
    }

    pub async fn launch_configs(&self, r: Region) -> Result<Vec<LaunchConfig>> {
        let url = format!(
            "{}/getGameConfigs?launcher_id={}",
            r.api_base(),
            r.launcher_id()
        );
        Ok(self.get::<ConfigData>(&url).await?.launch_configs)
    }

    /// Everything about the games of a region, in four requests at once.
    /// See `RawCatalog::merge` for what `last` is for.
    pub async fn catalog(&self, r: Region, lang: &str, last: Option<&RawCatalog>) -> Result<(RawCatalog, bool)> {
        let base = r.api_base();
        let id = r.launcher_id();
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
    pub async fn content_raw(&self, r: Region, game_id: &str, lang: &str) -> Result<Value> {
        let url = format!(
            "{}/getGameContent?launcher_id={}&game_id={}&language={}",
            r.api_base(),
            r.launcher_id(),
            game_id,
            lang
        );
        let raw = self.get::<Value>(&url).await?;
        parse_content(&raw)?;
        Ok(raw)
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
        let mut last = None;
        for attempt in 0..4u64 {
            if attempt > 0 {
                tokio::time::sleep(Duration::from_millis(500 * attempt)).await;
            }
            let res: Result<Vec<u8>> = async {
                let resp = self.http.get(&url).send().await?.error_for_status()?;
                let raw = body(resp, 256 << 20).await?;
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
        let (first, whole) = RawCatalog::merge(Ok(games()), Ok(Value::Null), Ok(branches("1.0")), Ok(configs()), None, 100).unwrap();
        assert!(whole);
        let parts = first.parse().unwrap();
        assert_eq!(parts.games[0].display.name, "One");
        assert_eq!(parts.branches[0].main.as_ref().unwrap().tag, "1.0");
        assert_eq!(parts.configs[0].exe_file_name, "One.exe");
        assert!(parts.basic.is_empty());

        // The versions cannot be had: those of last time stand, and it is
        // known that not everything is new.
        let (second, whole) = RawCatalog::merge(Ok(games()), failed(), failed(), Ok(configs()), Some(&first), 200).unwrap();
        assert!(!whole);
        assert_eq!(second.parse().unwrap().branches[0].main.as_ref().unwrap().tag, "1.0");
        assert_eq!(second.fetched, 200);

        // A newer answer replaces them.
        let (third, whole) = RawCatalog::merge(Ok(games()), failed(), Ok(branches("1.1")), Ok(configs()), Some(&second), 300).unwrap();
        assert!(!whole, "the pictures are still missing");
        assert_eq!(third.parse().unwrap().branches[0].main.as_ref().unwrap().tag, "1.1");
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

    #[test]
    fn what_was_kept_reads_back() {
        let (raw, _) = RawCatalog::merge(Ok(games()), Ok(Value::Null), Ok(branches("1.0")), Ok(configs()), None, 42).unwrap();
        let text = serde_json::to_vec(&raw).unwrap();
        let back: RawCatalog = serde_json::from_slice(&text).unwrap();
        assert_eq!(back.fetched, 42);
        assert_eq!(back.parse().unwrap().games[0].id, "g1");
    }
}
