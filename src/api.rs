//! HoYoPlay launcher API + Sophon build API client.

use anyhow::{anyhow, bail, Context, Result};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Deserializer, Serialize};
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

#[derive(Deserialize)]
struct GamesData {
    #[serde(default, deserialize_with = "nd")]
    games: Vec<Game>,
}
#[derive(Deserialize)]
struct BasicData {
    #[serde(default, deserialize_with = "nd")]
    game_info_list: Vec<BasicInfo>,
}
#[derive(Deserialize)]
struct BranchData {
    #[serde(default, deserialize_with = "nd")]
    game_branches: Vec<GameBranch>,
}
#[derive(Deserialize)]
struct ConfigData {
    #[serde(default, deserialize_with = "nd")]
    launch_configs: Vec<LaunchConfig>,
}
#[derive(Deserialize)]
struct ContentData {
    #[serde(default, deserialize_with = "nd")]
    content: Content,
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
        let resp = self.http.get(url).send().await?.error_for_status()?;
        let body = resp.bytes().await?;
        let env: Envelope<T> = serde_json::from_slice(&body)
            .with_context(|| format!("unexpected response from {}", url))?;
        if env.retcode != 0 {
            bail!("API error {}: {}", env.retcode, env.message);
        }
        env.data.ok_or_else(|| anyhow!("API returned no data"))
    }

    pub async fn games(&self, r: Region, lang: &str) -> Result<Vec<Game>> {
        let url = format!(
            "{}/getGames?launcher_id={}&language={}",
            r.api_base(),
            r.launcher_id(),
            lang
        );
        Ok(self.get::<GamesData>(&url).await?.games)
    }

    pub async fn basic_info(&self, r: Region, lang: &str) -> Result<Vec<BasicInfo>> {
        let url = format!(
            "{}/getAllGameBasicInfo?launcher_id={}&language={}",
            r.api_base(),
            r.launcher_id(),
            lang
        );
        Ok(self.get::<BasicData>(&url).await?.game_info_list)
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

    pub async fn content(&self, r: Region, game_id: &str, lang: &str) -> Result<Content> {
        let url = format!(
            "{}/getGameContent?launcher_id={}&game_id={}&language={}",
            r.api_base(),
            r.launcher_id(),
            game_id,
            lang
        );
        Ok(self.get::<ContentData>(&url).await?.content)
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
                let raw = resp.bytes().await?;
                if info.manifest_download.compression == 1 {
                    Ok(zstd::stream::decode_all(&raw[..])?)
                } else {
                    Ok(raw.to_vec())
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
