//! Launcher self-update from GitHub releases.
//!
//! Releases are tagged `v<version>` on the `main` branch and carry the exe as
//! an asset. A pre-release build (such as a beta) also follows pre-releases; a
//! stable build only follows stable releases.
//!
//! GitHub does not answer from every network. What the latest version is,
//! is therefore read from a small signed list (see `manifest`) that is asked
//! for at GitHub first, through the proxy set in Windows if there is one,
//! and then at public mirrors of GitHub; the exe is downloaded the same
//! way. What a mirror hands out is used only if it is what the list says,
//! and the list only if the project signed it. GitHub's own listing of the
//! releases is still asked where it can be reached, so that a list that
//! has fallen behind does not hide a release.
//!
//! Where the launcher is installed in a folder that takes administrator
//! rights to write in, the downloaded exe is put in place by a run of the
//! installed launcher with those rights (a UAC prompt per update). That run
//! takes nothing on trust: it checks the signed list and the exe against it
//! itself (or, for a release not on any list, asks GitHub), since what it
//! was handed has been lying where any program could change it.

use crate::access::{self, Elevated};
use crate::manifest::{self, Manifest};
use crate::{api, setup, util, version};
use anyhow::{anyhow, bail, Context, Result};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::cmp::Ordering;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

/// `owner/name` of the GitHub repository releases are published in.
pub const REPO: &str = "chenxuxin188/hoyomi-launcher";
const ASSET: &str = "hoyomi.exe";
/// The branch and file the signed list is published as.
const LIST_BRANCH: &str = "update";
const LIST_FILE: &str = "manifest";
/// jsDelivr serves the files of public repositories as well: more places
/// to ask for the list (not for the exe, which is not in the repository).
const JSDELIVR: [&str; 3] = ["fastly.jsdelivr.net", "gcore.jsdelivr.net", "cdn.jsdelivr.net"];

/// Subcommand the launcher runs itself with, with administrator rights:
/// `apply-update <downloaded file> <version> <user> <signed list, or -> [protect]`.
pub const APPLY_CMD: &str = "apply-update";
/// Exit codes of that run that say more than "failed".
const NOT_THE_RELEASE: u32 = 2;
const NO_ANSWER: u32 = 3;

#[derive(Clone, Debug)]
pub struct Release {
    pub version: String,
    /// The release page, for the "what's new" link.
    pub page: String,
    /// Where the exe is on GitHub.
    url: String,
    size: u64,
    sha256: Option<String>,
    /// The signed list this is from, as it came. `None`: from GitHub's own listing.
    signed: Option<Arc<Vec<u8>>>,
    /// The mirror the list came through, asked first for the exe as well.
    via: Option<String>,
}

impl Release {
    /// A release that is nowhere to be had, for looking at what the
    /// interface makes of one (HOYOMI_DEBUG_ACTION=newer=<version>).
    pub fn pretend(version: &str) -> Self {
        Self {
            version: version.to_string(),
            page: format!("https://github.com/{}/releases", REPO),
            url: String::new(),
            size: 0,
            sha256: None,
            signed: None,
            via: None,
        }
    }
}

#[derive(Clone, Default)]
pub enum State {
    #[default]
    Idle,
    Checking,
    UpToDate,
    Available(Release),
    /// Fraction downloaded, 0 to 1.
    Downloading(Release, f32),
    Failed(String),
}

#[derive(Deserialize)]
struct GhRelease {
    tag_name: String,
    #[serde(default)]
    draft: bool,
    #[serde(default)]
    prerelease: bool,
    #[serde(default)]
    html_url: String,
    #[serde(default)]
    assets: Vec<GhAsset>,
}

#[derive(Deserialize)]
struct GhAsset {
    name: String,
    browser_download_url: String,
    #[serde(default)]
    size: u64,
    /// `sha256:<hex>`, filled in by GitHub.
    #[serde(default)]
    digest: Option<String>,
}

/// A stand-in server on this machine (and nowhere else) named by the
/// environment variable `var`, for testing. Never in a run with
/// administrator rights, which has its environment from whoever started it.
fn local(var: &str) -> Option<String> {
    let url = std::env::var(var).ok()?;
    let here = url.starts_with("http://localhost:") || url.starts_with("http://127.0.0.1:");
    (here && !access::elevated()).then_some(url)
}

/// `HOYOMI_UPDATE_URL`: stands in for GitHub's listing of the releases.
fn test_listing() -> Option<String> {
    local("HOYOMI_UPDATE_URL")
}

/// `HOYOMI_UPDATE_MIRROR`: stands in for every way to the signed list and the exe.
fn test_mirror() -> Option<String> {
    local("HOYOMI_UPDATE_MIRROR")
}

/// One way to ask for something on GitHub.
#[derive(Clone, Debug, PartialEq)]
struct Route {
    /// The proxy set in Windows, to go through.
    proxy: Option<String>,
    /// A mirror of GitHub, to ask in its place.
    mirror: Option<String>,
}

impl Route {
    /// Where on this way the file at `github` (an address on GitHub) is.
    fn url(&self, github: &str) -> String {
        match &self.mirror {
            Some(prefix) => format!("{}{}", prefix, github),
            None => github.to_string(),
        }
    }

    fn name(&self) -> String {
        match (&self.mirror, &self.proxy) {
            (Some(mirror), _) => mirror.trim_start_matches("https://").trim_end_matches('/').to_string(),
            (None, Some(_)) => "GitHub, through the system proxy".into(),
            (None, None) => "GitHub".into(),
        }
    }

    fn client(&self) -> Result<reqwest::Client> {
        let mut builder = reqwest::Client::builder()
            .user_agent(api::USER_AGENT)
            .connect_timeout(Duration::from_secs(6))
            // The stand-in servers of a test are the one thing not on HTTPS.
            .https_only(test_listing().is_none() && test_mirror().is_none());
        if let Some(proxy) = &self.proxy {
            builder = builder.proxy(reqwest::Proxy::all(proxy)?);
        }
        Ok(builder.build()?)
    }
}

/// The proxy set in Windows (Settings, Network, Proxy), which is what a
/// browser goes through: the one way to GitHub a user in a network that
/// blocks it has set up already. Only the update goes through it; games
/// are downloaded directly.
fn system_proxy() -> Option<String> {
    if access::elevated() {
        return None;
    }
    let key = crate::reg::Key::open("Software\\Microsoft\\Windows\\CurrentVersion\\Internet Settings", false)?;
    if key.get_dword("ProxyEnable")? != 1 {
        return None;
    }
    // REG_SZ: UTF-16, with a zero at the end.
    let (_, raw) = key.get("ProxyServer")?;
    let wide: Vec<u16> = raw.as_chunks::<2>().0.iter().map(|b| u16::from_le_bytes(*b)).take_while(|c| *c != 0).collect();
    proxy_from_setting(&String::from_utf16_lossy(&wide))
}

/// The proxy for HTTPS in what Windows keeps as `ProxyServer`: either one
/// `host:port` for everything or `http=...;https=...;socks=...`.
fn proxy_from_setting(setting: &str) -> Option<String> {
    let setting = setting.trim();
    let server = if setting.contains('=') {
        let of = |kind: &str| setting.split(';').find_map(|part| part.trim().strip_prefix(kind));
        of("https=").or_else(|| of("http="))?
    } else {
        setting.split(';').next()?
    };
    let server = server.trim();
    let server = server.strip_prefix("http://").unwrap_or(server);
    let plain = !server.is_empty()
        && !server.contains("://")
        && server.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b':' | b'[' | b']'));
    plain.then(|| format!("http://{}", server))
}

/// Where the last signed list that checked is kept: it names the mirrors
/// the project knew of when it was made.
fn kept_list() -> PathBuf {
    util::cache_dir().join("update").join("manifest")
}

/// The mirrors to ask: those of the newest list seen, then those built in.
fn mirrors() -> Vec<String> {
    let kept = std::fs::read(kept_list()).ok().and_then(|file| manifest::verify(&file).ok());
    let mut all = kept.map(|list| list.mirrors).unwrap_or_default();
    for mirror in manifest::built_in_mirrors() {
        if !all.contains(&mirror) {
            all.push(mirror);
        }
    }
    all.truncate(8);
    all
}

/// The ways to GitHub, in the order to try them: GitHub itself (through
/// the system proxy first, if there is one), then the mirrors, `first`
/// before the others.
fn routes(proxy: Option<String>, mirrors: Vec<String>, first: Option<&str>) -> Vec<Route> {
    let mut all = Vec::new();
    if proxy.is_some() {
        all.push(Route { proxy, mirror: None });
    }
    all.push(Route { proxy: None, mirror: None });
    all.extend(mirrors.into_iter().map(|m| Route { proxy: None, mirror: Some(m) }));
    if let Some(at) = first.and_then(|first| all.iter().position(|r| r.mirror.as_deref() == Some(first))) {
        let route = all.remove(at);
        all.insert(0, route);
    }
    all
}

fn all_routes(first: Option<&str>) -> Vec<Route> {
    match test_mirror() {
        Some(stand_in) => vec![Route { proxy: None, mirror: Some(stand_in) }],
        None => {
            let mut all = routes(system_proxy(), mirrors(), first);
            // For testing the mirrors from a network GitHub answers in: as
            // if its files (not its listing of the releases) did not.
            if std::env::var_os("HOYOMI_DEBUG_NO_GITHUB_FILES").is_some() {
                all.retain(|route| route.mirror.is_some());
            }
            all
        }
    }
}

fn exe_url(version: &str) -> String {
    format!("https://github.com/{}/releases/download/v{}/{}", REPO, version, ASSET)
}

/// Whether `url` is a file of one of this project's releases on GitHub.
/// The exe that will replace this one is taken from nowhere else.
fn is_release_file(url: &str) -> bool {
    url.starts_with(&format!("https://github.com/{}/releases/download/", REPO))
}

/// The newest release that is newer than this build, if there is one.
pub async fn check() -> Result<Option<Release>> {
    // With no stand-in for it, a test of the mirrors leaves GitHub alone.
    let listing = test_mirror().is_none() || test_listing().is_some();
    let mut failed = None;
    if manifest::public_key().is_some() {
        match signed_list().await {
            Ok((list, file, via)) => {
                if let Some(entry) = list.newer_than(version::CURRENT) {
                    return Ok(Some(Release {
                        version: entry.version.clone(),
                        page: format!("https://github.com/{}/releases/tag/v{}", REPO, entry.version),
                        url: exe_url(&entry.version),
                        size: entry.size,
                        sha256: Some(entry.sha256.to_ascii_lowercase()),
                        signed: Some(file),
                        via,
                    }));
                }
                // Nothing newer on the list. GitHub's own listing is asked
                // as well where it answers: a release whose list did not get
                // published is found there.
                return Ok(match listing {
                    true => newest(Duration::from_secs(8)).await.unwrap_or(None),
                    false => None,
                });
            }
            Err(e) => failed = Some(e),
        }
    }
    if !listing {
        return Err(failed.unwrap_or_else(|| anyhow!("this build has no key to check update lists against")));
    }
    match (newest(Duration::from_secs(20)).await, failed) {
        (Ok(found), _) => Ok(found),
        (Err(e), None) => Err(e),
        (Err(e), Some(list)) => Err(anyhow!("{:#}; {:#}", e, list)),
    }
}

/// The signed list, from the first place that has one that checks: the
/// list, the file as it came, and the mirror it came through.
async fn signed_list() -> Result<(Manifest, Arc<Vec<u8>>, Option<String>)> {
    let raw = format!("https://raw.githubusercontent.com/{}/{}/{}", REPO, LIST_BRANCH, LIST_FILE);
    let mut places: Vec<(Route, String)> = all_routes(None).into_iter().map(|r| (r.clone(), r.url(&raw))).collect();
    if test_mirror().is_none() {
        let direct = Route { proxy: None, mirror: None };
        places.extend(JSDELIVR.iter().map(|host| (direct.clone(), format!("https://{}/gh/{}@{}/{}", host, REPO, LIST_BRANCH, LIST_FILE))));
    }
    let mut last = anyhow!("nowhere to ask");
    let tried = places.len();
    for (route, url) in places {
        match list_at(&route, &url).await {
            Ok((list, file)) => {
                let kept = kept_list();
                if std::fs::read(&kept).ok().as_deref() != Some(&file[..]) {
                    if let Some(dir) = kept.parent() {
                        let _ = std::fs::create_dir_all(dir);
                    }
                    let _ = util::write_atomic(&kept, &file);
                }
                return Ok((list, Arc::new(file), route.mirror));
            }
            // GitHub answers, and has no list: no mirror of it has one
            // either, and none needs to be asked.
            Err(e) if e.is::<NotThere>() && route.mirror.is_none() && url == raw => {
                return Err(anyhow!("no update list has been published yet"));
            }
            Err(e) => last = e.context(route.name()),
        }
    }
    Err(last.context(format!("the update list could not be had from any of {} places; the last", tried)))
}

/// The answer "404 Not Found".
#[derive(Debug)]
struct NotThere;

impl std::fmt::Display for NotThere {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("answered 404 Not Found")
    }
}

impl std::error::Error for NotThere {}

async fn list_at(route: &Route, url: &str) -> Result<(Manifest, Vec<u8>)> {
    let resp = route.client()?.get(url).timeout(Duration::from_secs(8)).send().await?;
    if resp.status() == reqwest::StatusCode::NOT_FOUND {
        return Err(NotThere.into());
    }
    if !resp.status().is_success() {
        bail!("answered {}", resp.status());
    }
    let file = api::body(resp, manifest::LARGEST).await?;
    Ok((manifest::verify(&file)?, file))
}

/// The newest release GitHub's own listing has for this build.
async fn newest(patience: Duration) -> Result<Option<Release>> {
    let mut best: Option<Release> = None;
    for r in newer(patience).await? {
        if best.as_ref().is_none_or(|b| version::compare(&r.version, &b.version) == Ordering::Greater) {
            best = Some(r);
        }
    }
    Ok(best)
}

/// The releases newer than this build that it may update to, as GitHub lists them.
async fn newer(patience: Duration) -> Result<Vec<Release>> {
    let stand_in = test_listing();
    let url = stand_in.clone().unwrap_or_else(|| format!("https://api.github.com/repos/{}/releases?per_page=20", REPO));
    // Through the system proxy if one is set, and directly if that fails.
    let mut ways = routes(system_proxy(), Vec::new(), None).into_iter();
    let resp = loop {
        let route = ways.next().ok_or_else(|| anyhow!("cannot reach the update server"))?;
        let asked = route.client()?.get(&url).header("Accept", "application/vnd.github+json").timeout(patience).send().await;
        match asked {
            Ok(resp) => break resp,
            Err(e) if ways.len() == 0 => return Err(e).context("cannot reach the update server"),
            Err(_) => {}
        }
    };
    if !resp.status().is_success() {
        bail!("the update server answered {}", resp.status());
    }
    let listing = api::body(resp, 8 << 20).await.context("unexpected answer from the update server")?;
    let releases: Vec<GhRelease> = serde_json::from_slice(&listing).context("unexpected answer from the update server")?;
    let follow_pre = version::is_prerelease(version::CURRENT);
    let mut newer = Vec::new();
    for r in releases {
        if r.draft || (r.prerelease && !follow_pre) {
            continue;
        }
        let v = r.tag_name.trim_start_matches(['v', 'V']).to_string();
        if !util::plain_name(&v, 64) || version::compare(&v, version::CURRENT) != Ordering::Greater {
            continue;
        }
        let from_here = |a: &GhAsset| stand_in.is_some() || is_release_file(&a.browser_download_url);
        let Some(asset) = r.assets.into_iter().find(|a| a.name.eq_ignore_ascii_case(ASSET) && from_here(a)) else {
            continue;
        };
        newer.push(Release {
            version: v,
            page: r.html_url,
            url: asset.browser_download_url,
            size: asset.size,
            sha256: asset.digest.and_then(|d| d.strip_prefix("sha256:").map(|h| h.to_ascii_lowercase())),
            signed: None,
            via: None,
        });
    }
    Ok(newer)
}

/// Download `rel` and put it in place of the running exe. The caller
/// restarts. Returns where the exe was downloaded from.
pub async fn install(rel: &Release, progress: impl Fn(f32)) -> Result<String> {
    let me = std::env::current_exe().context("cannot locate the launcher executable")?;
    let dir = me.parent().ok_or_else(|| anyhow!("no folder"))?.to_path_buf();
    let (writable, opened) = {
        let dir = dir.clone();
        tokio::task::spawn_blocking(move || (access::writable(&dir), access::opened_up(&dir))).await?
    };
    let from = if writable && !opened && !access::rehearsal() {
        // A folder of the user's own: straight into it.
        let tmp = setup::sibling(&me, ".new");
        let done = match download(rel, &tmp, &progress).await {
            Ok(from) => setup::replace_exe(&me, &tmp).map(|()| from),
            Err(e) => Err(e),
        };
        let _ = std::fs::remove_file(&tmp);
        done?
    } else {
        // One that takes administrator rights (or should, and will again
        // after this): downloaded to the side, and put in place by a run of
        // the installed launcher that has them.
        let aside = util::cache_dir().join("update");
        std::fs::create_dir_all(&aside)?;
        let staged = aside.join(format!("hoyomi-{}.exe", std::process::id()));
        // The signed list goes with it: that run checks both for itself.
        let list = aside.join(format!("list-{}", std::process::id()));
        let handed = match &rel.signed {
            Some(file) => {
                std::fs::write(&list, &file[..])?;
                list.to_string_lossy().into_owned()
            }
            None => "-".to_string(),
        };
        let mut args = vec![APPLY_CMD.to_string(), staged.to_string_lossy().into_owned(), rel.version.clone(), access::user()?, handed];
        if writable {
            args.push("protect".into());
        }
        let done = match download(rel, &staged, &progress).await {
            Ok(from) => tokio::task::spawn_blocking(move || access::run_elevated(&args)).await?.map(|ended| (ended, from)),
            Err(e) => Err(e),
        };
        let _ = std::fs::remove_file(&staged);
        let _ = std::fs::remove_file(&list);
        match done? {
            (Elevated::Exit(0), from) => from,
            (Elevated::Exit(NOT_THE_RELEASE), _) => bail!("the downloaded file is not the one published for {}", rel.version),
            (Elevated::Exit(NO_ANSWER), _) => bail!("the update server could not be asked about {}", rel.version),
            (Elevated::Exit(code), _) => bail!("putting the update in place failed (exit code {})", code),
            (Elevated::Declined, _) => bail!("the update needs administrator permission and the prompt was declined"),
        }
    };
    setup::note_version(&rel.version);
    Ok(from)
}

/// Download the exe of `rel` to `to`, from the first place that has it as
/// it should be. Returns which that was.
async fn download(rel: &Release, to: &Path, progress: &impl Fn(f32)) -> Result<String> {
    let ways = if rel.url.starts_with("http://") {
        // From the stand-in for GitHub's listing, in a test.
        vec![Route { proxy: None, mirror: None }]
    } else {
        // A mirror is asked only when there is a checksum to hold what it
        // hands out against.
        all_routes(rel.via.as_deref()).into_iter().filter(|r| r.mirror.is_none() || rel.sha256.is_some()).collect()
    };
    let mut last = anyhow!("nowhere to download the update from");
    let tried = ways.len();
    for route in ways {
        match download_from(&route, rel, to, progress).await {
            Ok(()) => return Ok(route.name()),
            Err(e) => last = e.context(route.name()),
        }
    }
    let _ = std::fs::remove_file(to);
    if tried > 1 {
        last = last.context(format!("the update could not be downloaded from any of {} places; the last", tried));
    }
    Err(last)
}

async fn download_from(route: &Route, rel: &Release, to: &Path, progress: &impl Fn(f32)) -> Result<()> {
    // No limit on the whole download, which may be slow, but on every wait
    // for the next part of it: a connection gone quiet must not leave the
    // progress bar standing for ever, nor keep the next place from its turn.
    const QUIET: Duration = Duration::from_secs(20);
    progress(0.0);
    let mut resp = tokio::time::timeout(QUIET, route.client()?.get(route.url(&rel.url)).send())
        .await
        .map_err(|_| anyhow!("the download server does not answer"))?
        .context("cannot download the update")?;
    if !resp.status().is_success() {
        bail!("the download server answered {}", resp.status());
    }
    let total = resp.content_length().filter(|n| *n > 0).unwrap_or(rel.size).max(1);
    let mut file = std::fs::File::create(to).with_context(|| format!("cannot write {}", to.display()))?;
    let mut hasher = Sha256::new();
    let mut got = 0u64;
    while let Some(chunk) = tokio::time::timeout(QUIET, resp.chunk())
        .await
        .map_err(|_| anyhow!("the download stopped: nothing received for {} seconds", QUIET.as_secs()))?
        .context("the download was interrupted")?
    {
        hasher.update(&chunk);
        file.write_all(&chunk)?;
        got += chunk.len() as u64;
        if got > if rel.size > 0 { rel.size } else { LARGEST } {
            bail!("the download is larger than the update is");
        }
        progress((got as f32 / total as f32).min(1.0));
    }
    file.flush()?;
    if rel.size > 0 && got != rel.size {
        bail!("the download is incomplete ({} of {} bytes)", got, rel.size);
    }
    if let Some(want) = &rel.sha256 {
        if &hex(&hasher.finalize()) != want {
            bail!("the downloaded file does not match its published checksum");
        }
    }
    Ok(())
}

/// The launcher is under ten megabytes; nothing near this is an update of it.
const LARGEST: u64 = 256 << 20;

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{:02x}", b)).collect()
}

fn sha256_of(file: &Path) -> Result<String> {
    let mut hasher = Sha256::new();
    std::io::copy(&mut std::fs::File::open(file)?, &mut hasher)?;
    Ok(hex(&hasher.finalize()))
}

/// Body of the `apply-update <downloaded file> <version> <user> <signed
/// list, or -> [protect]` run, which has administrator rights and is the
/// installed launcher: put the downloaded exe in place of this one.
/// Returns the exit code.
pub fn apply_elevated(args: &[String]) -> u32 {
    let (Some(staged), Some(wanted), Some(user), Some(list)) = (args.first(), args.get(1), args.get(2), args.get(3)) else { return 1 };
    let (Some(dir), Ok(target)) = (setup::own_dir(), std::env::current_exe()) else { return 1 };
    // Into the launcher's folder first: from here on it is out of reach of
    // anything without administrator rights, and it is this copy that is
    // checked and used.
    let new = setup::sibling(&target, ".new");
    let _ = std::fs::remove_file(&new);
    let fits = std::fs::metadata(staged).is_ok_and(|m| m.is_file() && m.len() <= LARGEST);
    if !fits || std::fs::copy(staged, &new).is_err() {
        let _ = std::fs::remove_file(&new);
        return 1;
    }
    let want = if list == "-" { published(wanted).map_err(|_| NO_ANSWER) } else { Ok(listed(Path::new(list), wanted)) };
    let code = match want {
        Err(code) => code,
        Ok(want) => match sha256_of(&new) {
            Ok(have) if is_the_release(&have, want.as_deref()) => match setup::swap_in(&target, &new) {
                Ok(()) => 0,
                Err(_) => 1,
            },
            _ => NOT_THE_RELEASE,
        },
    };
    let _ = std::fs::remove_file(&new);
    if code == 0 && args.get(4).is_some_and(|a| a == "protect") {
        // The update is in either way; a folder still open is offered to be
        // closed again in the settings.
        let _ = access::protect(&dir, user);
    }
    code
}

/// The SHA-256 the signed list in `file` gives for version `wanted`, if the
/// list is the project's and that version one this build may update to.
/// Needs no connection.
fn listed(file: &Path, wanted: &str) -> Option<String> {
    let fits = std::fs::metadata(file).is_ok_and(|m| m.is_file() && m.len() <= manifest::LARGEST as u64);
    let list = manifest::verify(&std::fs::read(file).ok().filter(|_| fits)?).ok()?;
    list.offers(version::CURRENT, wanted).map(|entry| entry.sha256.clone())
}

/// What GitHub gives as the SHA-256 of the exe of release `wanted`, which
/// has to be one this build may update to.
fn published(wanted: &str) -> Result<Option<String>> {
    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build()?;
    let releases = rt.block_on(newer(Duration::from_secs(20)))?;
    Ok(releases.into_iter().find(|r| r.version == wanted).and_then(|r| r.sha256))
}

/// Whether a file with the checksum `have` is the release's: only if
/// one was published for it, and it is that.
fn is_the_release(have: &str, published: Option<&str>) -> bool {
    published.is_some_and(|want| want.len() == 64 && want.eq_ignore_ascii_case(have))
}

/// `hoyomi self-update [--check]`: update without the window.
pub fn cli(args: &[String]) -> Result<()> {
    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build()?;
    rt.block_on(async {
        match check().await? {
            None => println!("{} is the latest version", version::CURRENT),
            Some(release) => {
                let from = match (&release.signed, &release.via) {
                    (Some(_), Some(mirror)) => format!("the signed list, by way of {}", mirror),
                    (Some(_), None) => "the signed list, from GitHub".to_string(),
                    (None, _) => "GitHub's listing".to_string(),
                };
                println!("{} is available (this is {}), according to {}", release.version, version::CURRENT, from);
                if !args.iter().any(|a| a == "--check") {
                    let from = install(&release, |_| {}).await?;
                    println!("updated to {}, downloaded from {}", release.version, from);
                }
            }
        }
        Ok(())
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_published_file_is_put_in_place() {
        let sum = "9f86d081884c7d659a2feaa0c55ad015a3bf4f1b2b0b822cd15d6c15b0f00a08";
        assert!(is_the_release(sum, Some(sum)));
        assert!(is_the_release(sum, Some(&sum.to_uppercase())));
        assert!(!is_the_release(sum, Some(&sum.replace('9', "8"))));
        // No release of that version, or none with a checksum: nothing to go by.
        assert!(!is_the_release(sum, None));
        assert!(!is_the_release("", Some("")));

        let file = std::env::temp_dir().join(format!("hoyomi-sum-{}", std::process::id()));
        std::fs::write(&file, b"test").unwrap();
        assert_eq!(sha256_of(&file).unwrap(), sum);
        // A file that is no signed list gives nothing to hold an exe against.
        assert_eq!(listed(&file, "9.9.9"), None);
        assert_eq!(listed(Path::new("Z:\\no\\such\\file"), "9.9.9"), None);
        let _ = std::fs::remove_file(&file);
    }

    #[test]
    fn the_update_comes_from_this_project_only() {
        assert!(is_release_file("https://github.com/chenxuxin188/hoyomi-launcher/releases/download/v0.1.0/hoyomi.exe"));
        assert!(is_release_file(&exe_url("0.1.0-beta.6")));
        for other in [
            "http://github.com/chenxuxin188/hoyomi-launcher/releases/download/v0.1.0/hoyomi.exe",
            "https://github.com/somebody-else/hoyomi-launcher/releases/download/v9/hoyomi.exe",
            "https://github.com.example.org/chenxuxin188/hoyomi-launcher/releases/download/v9/hoyomi.exe",
            "https://example.org/hoyomi.exe",
            "file:///C:/hoyomi.exe",
        ] {
            assert!(!is_release_file(other), "{}", other);
        }
    }

    #[test]
    fn github_first_then_the_mirrors() {
        let mirrors = || vec!["https://a.example/".to_string(), "https://b.example/".to_string()];
        let names = |routes: Vec<Route>| routes.iter().map(Route::name).collect::<Vec<_>>();
        assert_eq!(names(routes(None, mirrors(), None)), ["GitHub", "a.example", "b.example"]);
        // The proxy set in Windows before a direct try, and never for a mirror.
        let through = routes(Some("http://127.0.0.1:7890".into()), mirrors(), None);
        assert_eq!(names(through.clone()), ["GitHub, through the system proxy", "GitHub", "a.example", "b.example"]);
        assert!(through[1..].iter().all(|r| r.proxy.is_none()));
        // The mirror that had the list is the first asked for the exe.
        assert_eq!(names(routes(None, mirrors(), Some("https://b.example/"))), ["b.example", "GitHub", "a.example"]);
        assert_eq!(names(routes(None, mirrors(), Some("https://gone.example/"))), ["GitHub", "a.example", "b.example"]);

        let exe = exe_url("1.2.3");
        assert_eq!(through[0].url(&exe), exe);
        assert_eq!(
            through[2].url(&exe),
            "https://a.example/https://github.com/chenxuxin188/hoyomi-launcher/releases/download/v1.2.3/hoyomi.exe"
        );
    }

    #[test]
    fn the_proxy_windows_is_set_to() {
        let of = |s: &str| proxy_from_setting(s);
        assert_eq!(of("127.0.0.1:7890").as_deref(), Some("http://127.0.0.1:7890"));
        assert_eq!(of("http://127.0.0.1:7890").as_deref(), Some("http://127.0.0.1:7890"));
        assert_eq!(of("http=127.0.0.1:7890;https=127.0.0.1:7891;ftp=x:1").as_deref(), Some("http://127.0.0.1:7891"));
        assert_eq!(of("http=proxy.corp:8080").as_deref(), Some("http://proxy.corp:8080"));
        assert_eq!(of("[::1]:7890").as_deref(), Some("http://[::1]:7890"));
        // Nothing a request for HTTPS could go through, or nothing at all.
        assert_eq!(of("socks=127.0.0.1:1080"), None);
        assert_eq!(of("socks5://127.0.0.1:1080"), None);
        assert_eq!(of(""), None);
        assert_eq!(of("not a proxy"), None);
    }
}
