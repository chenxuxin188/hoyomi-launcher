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
//! The place that last had a list is asked first the next time: where
//! GitHub does not answer, every check would otherwise wait for it again
//! before the first mirror is asked. A place that is not GitHub itself is
//! asked first for a few days only, and then GitHub once more before it:
//! a new list is there first, and one moment in which GitHub did not
//! answer must not put a mirror ahead of it for good. And a list older
//! than the one kept from before is not taken: a mirror that hands out a
//! copy it made long ago must not put a release that has been seen out of
//! sight again.
//!
//! Where the launcher is installed in a folder that takes administrator
//! rights to write in, the downloaded exe is put in place by a run of the
//! installed launcher with those rights (a UAC prompt per update). That run
//! takes nothing on trust: it checks the signed list and the exe against it
//! itself (or, for a release not on any list, asks GitHub), since what it
//! was handed has been lying where any program could change it.

use crate::access::{self, Elevated};
use crate::failure::{self, Cause};
use crate::manifest::{self, Manifest};
use crate::settings::Lang;
use crate::{api, i18n, setup, util, version};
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
    Failed(Failure),
}

impl State {
    /// Whether a look for a newer version that has come due may take the
    /// place of this. Only where nothing is being done about an update and
    /// nothing waits for the user: an update on offer waits, and so does
    /// one that could not be put in place, whose failure is to be read and
    /// whose release is to be tried again however long ago it was found.
    /// A look that failed is what the next one is for.
    pub fn gives_way_to_a_check(&self) -> bool {
        matches!(self, State::Idle | State::UpToDate | State::Failed(Failure { retry: None, .. }))
    }
}

/// Why an update was not found out about, or not put in place, where that
/// is one of the things a user can do something about. The error itself
/// stays an English sentence for the log, the console and the detail under
/// the message, as with the tasks (see `failure`).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Trouble {
    /// The launcher's folder takes administrator rights, and the prompt was
    /// answered with No.
    Declined,
    /// None of the places to ask could be reached.
    Unreachable,
    /// What was downloaded is not the file that was published.
    NotTheRelease,
}

/// An update that did not come about, as the interface keeps it.
#[derive(Clone, Debug)]
pub struct Failure {
    pub kind: Option<Trouble>,
    /// The error as it reads.
    pub detail: String,
    /// The release that was not put in place, which can be tried again as
    /// it is. `None`: it was the look for one that failed.
    pub retry: Option<Release>,
}

/// An error that says what was downloaded is not what was published.
#[derive(Debug)]
struct NotPublished(String);

impl std::fmt::Display for NotPublished {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for NotPublished {}

/// Which of the troubles there is a sentence for `error` is, if any: told
/// from what the error is, not from its words.
pub fn trouble_of(error: &anyhow::Error) -> Option<Trouble> {
    if error.chain().any(|e| e.downcast_ref::<NotPublished>().is_some()) {
        return Some(Trouble::NotTheRelease);
    }
    match failure::classify(error) {
        Some(Cause::Declined) => Some(Trouble::Declined),
        // An answer that says no (403, 500) is not of this kind: see `failure`.
        Some(Cause::Offline) => Some(Trouble::Unreachable),
        _ => None,
    }
}

/// What is on show after `release` could not be put in place. The prompt
/// answered with No changed nothing and is no failure of the update: the
/// offer stands as it stood (the caller says why nothing happened). After
/// anything else the release is kept with the failure, to be tried again
/// without being looked for and waited for anew.
pub fn not_installed(release: Release, error: &anyhow::Error) -> State {
    match trouble_of(error) {
        Some(Trouble::Declined) => State::Available(release),
        kind => State::Failed(Failure { kind, detail: format!("{:#}", error), retry: Some(release) }),
    }
}

impl Trouble {
    /// What happened and what to do about it, for the reader of `lang`.
    pub fn advice(self, lang: Lang) -> &'static str {
        match self {
            Trouble::Declined => i18n::tr(
                lang,
                "更新启动器需要管理员权限，但权限请求被拒绝了。启动器没有更新，可以再试一次。",
                "Updating the launcher needs administrator permission, and the prompt was declined. Nothing was changed; try again when ready.",
            ),
            Trouble::Unreachable => i18n::tr(
                lang,
                "连接不上更新服务器。请检查网络连接或代理设置，稍后再试。",
                "The update servers could not be reached. Check the network connection or the proxy, then try again.",
            ),
            Trouble::NotTheRelease => i18n::tr(
                lang,
                "下载到的文件与发布的不一致，没有安装。请稍后再试。",
                "What was downloaded is not the published file, so it was not installed. Try again later.",
            ),
        }
    }
}

impl Failure {
    /// What to say of it in the language of the interface: the sentence
    /// for its kind, or for a kind there is none for, what it was that
    /// failed, which the error as it reads then follows.
    pub fn said(&self, lang: Lang) -> &'static str {
        match (self.kind, &self.retry) {
            (Some(kind), _) => kind.advice(lang),
            (None, Some(_)) => i18n::tr(lang, "更新失败：", "The update failed:"),
            (None, None) => i18n::tr(lang, "检查更新失败：", "Could not check for updates:"),
        }
    }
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
        self.client_of(access::elevated())
    }

    /// The client of a run that has administrator rights (`elevated`), or
    /// of one that has not.
    fn client_of(&self, elevated: bool) -> Result<reqwest::Client> {
        let mut builder = reqwest::Client::builder()
            .user_agent(api::USER_AGENT)
            .connect_timeout(Duration::from_secs(6))
            // The stand-in servers of a test are the one thing not on HTTPS.
            .https_only(test_listing().is_none() && test_mirror().is_none());
        // A run with administrator rights asks GitHub what the exe it is
        // about to put in place must be, and takes the answer on the word
        // of the certificate authorities built in and of those Windows
        // keeps for the PC, which it takes those rights to add to: not of
        // those it keeps for the user alone, to which any program can add
        // one of its own. Such a run is not only the step that puts an
        // update into a protected folder: it is every run of a launcher
        // started as administrator, or on a PC where the prompt is
        // switched off, and behind a company's proxy or a virus scanner
        // that reads HTTPS it would otherwise never find an update while
        // the games load.
        builder = match elevated {
            true => crate::trust::with_machine(builder),
            false => crate::trust::with_windows(builder),
        };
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

/// The list kept from before, if it is one of the project's: the list, and
/// the file as it came.
fn kept() -> Option<(Manifest, Vec<u8>)> {
    let file = std::fs::read(kept_list()).ok()?;
    Some((manifest::verify(&file).ok()?, file))
}

/// Where it is kept which place last had a list: one line, see `mark`.
fn kept_place() -> PathBuf {
    util::cache_dir().join("update").join("route")
}

/// Puts `data` in the file `at`, whose folder may not be there yet.
fn keep(at: &Path, data: &[u8]) {
    if let Some(dir) = at.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let _ = util::write_atomic(at, data);
}

/// How a place to ask for the list is written down: whether it is asked
/// through the system proxy, and its address.
fn mark(route: &Route, url: &str) -> String {
    format!("{} {}", if route.proxy.is_some() { "proxy" } else { "direct" }, url)
}

/// `places` with the one written down as `remembered` at the front. What
/// is written down only ever chooses among the places there are: one that
/// is none of them (a mirror since dropped, a proxy since turned off,
/// anything else the file may hold) changes nothing, and no address is
/// taken from it.
fn remembered_first(mut places: Vec<(Route, String)>, remembered: &str) -> Vec<(Route, String)> {
    let remembered = remembered.trim();
    if let Some(at) = places.iter().position(|(route, url)| mark(route, url) == remembered) {
        let place = places.remove(at);
        places.insert(0, place);
    }
    places
}

/// How long a place that is not GitHub itself is asked first, from when
/// it was written down. A check then asks in the usual order again, and
/// the time begins anew with whatever place has the list at that check:
/// where GitHub does not answer, it is waited for once in this time and
/// not at every check.
const REMEMBERED_FOR: Duration = Duration::from_secs(3 * 24 * 3600);

/// Whether the place written down as `remembered`, `age` ago, is still
/// the one to ask first. GitHub itself (`raw` is the list's address
/// there), directly or through the proxy, always is. A mirror or jsDelivr
/// is for `REMEMBERED_FOR`: written down at a moment when GitHub did not
/// answer, it would else be asked before GitHub for as long as it answers
/// at all, and a copy it is slow to renew would keep a release out of
/// sight that GitHub and the other places have. `age` is `None` where the
/// time cannot be told, which is no reason to keep it.
fn still_first(remembered: &str, raw: &str, age: Option<Duration>) -> bool {
    let github = remembered.trim().split_once(' ').is_some_and(|(_, url)| url == raw);
    github || age.is_some_and(|age| age <= REMEMBERED_FOR)
}

/// How long ago the file `at` was written. `None`: there is none, or its
/// time cannot be had or is yet to come (the clock has been set back).
fn written_ago(at: &Path) -> Option<Duration> {
    std::fs::metadata(at).ok()?.modified().ok()?.elapsed().ok()
}

/// The mirrors to ask: those of the newest list seen, then those built in.
fn mirrors() -> Vec<String> {
    let mut all = kept().map(|(list, _)| list.mirrors).unwrap_or_default();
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
        (Err(e), Some(list)) => {
            let both = format!("{:#}; {:#}", e, list);
            // No connection only where neither got an answer: GitHub saying
            // no while the mirrors are silent is not the user's network.
            Err(match (failure::classify(&e), failure::classify(&list)) {
                (Some(Cause::Offline), Some(Cause::Offline)) => failure::marked(Cause::Offline, both),
                _ => anyhow!(both),
            })
        }
    }
}

/// The signed list, from the first place that has one that checks: the
/// list, the file as it came, and the mirror it came through.
async fn signed_list() -> Result<(Manifest, Arc<Vec<u8>>, Option<String>)> {
    let raw = format!("https://raw.githubusercontent.com/{}/{}/{}", REPO, LIST_BRANCH, LIST_FILE);
    let mut places: Vec<(Route, String)> = all_routes(None).into_iter().map(|r| (r.clone(), r.url(&raw))).collect();
    // The stand-in of a test is one place, and what a test finds is not
    // for the runs after it.
    let remember = test_mirror().is_none();
    // The place written down has been asked first for long enough.
    let mut anew = false;
    if remember {
        let direct = Route { proxy: None, mirror: None };
        places.extend(JSDELIVR.iter().map(|host| (direct.clone(), format!("https://{}/gh/{}@{}/{}", host, REPO, LIST_BRANCH, LIST_FILE))));
        if let Ok(remembered) = std::fs::read_to_string(kept_place()) {
            if still_first(&remembered, &raw, written_ago(&kept_place())) {
                places = remembered_first(places, &remembered);
            } else {
                crate::note!(
                    "the place the update list last came from was written down more than {} days ago (or at no time that can be told): GitHub is asked first again",
                    REMEMBERED_FOR.as_secs() / (24 * 3600)
                );
                anew = true;
            }
        }
    }
    let kept = kept();
    let had = first_list(places, kept.as_ref(), &raw, |route, url| async move { list_at(&route, &url).await }).await?;
    if let Some(url) = &had.url {
        if kept.as_ref().map(|(_, file)| &file[..]) != Some(&had.file[..]) {
            keep(&kept_list(), &had.file);
        }
        let place = mark(&had.route, url);
        // Written only when it is another place, so that the file's time
        // stays that of when this one was first written down; and after a
        // check in the usual order even when it is the same again, from
        // which the days are counted anew.
        if remember && (anew || std::fs::read_to_string(kept_place()).ok().as_deref() != Some(&place)) {
            // The address, not the way's name: jsDelivr has none of its own.
            let through = if had.route.proxy.is_some() { " through the system proxy" } else { "" };
            crate::note!("the update list came from {}{}, which is asked first from now on", url, through);
            keep(&kept_place(), place.as_bytes());
        }
    }
    Ok((had.list, Arc::new(had.file), had.route.mirror))
}

/// A signed list, and where it is from.
struct Had {
    list: Manifest,
    /// The file as it came.
    file: Vec<u8>,
    /// The way it came. For the list kept from before: the way to a place
    /// that answered, with an older one.
    route: Route,
    /// The address it came from. `None`: no place had a list as new as the
    /// one kept from before, and this is that one.
    url: Option<String>,
}

/// Asks `places` in turn (`ask` does the asking, with a way and an
/// address) for the signed list, up to the first that has one no older
/// than `kept`, the list kept from before. Where the only lists to be had
/// are older ones, the answer is the kept list itself: it is signed, and
/// the newest there is word of. `raw` is the list's address on GitHub.
async fn first_list<F, Fut>(places: Vec<(Route, String)>, kept: Option<&(Manifest, Vec<u8>)>, raw: &str, mut ask: F) -> Result<Had>
where
    F: FnMut(Route, String) -> Fut,
    Fut: std::future::Future<Output = Result<(Manifest, Vec<u8>)>>,
{
    let mut last = anyhow!("nowhere to ask");
    let tried = places.len();
    let mut behind = None;
    for (route, url) in places {
        match ask(route.clone(), url.clone()).await {
            // A copy made before the list kept here was published: as good
            // as no answer, or the release that list told of would be
            // forgotten again, and this place asked first from then on.
            Ok((list, _)) if kept.is_some_and(|(kept, _)| list.generated < kept.generated) => {
                last = anyhow!("has an older list than the one kept").context(route.name());
                behind.get_or_insert(route);
            }
            Ok((list, file)) => return Ok(Had { list, file, route, url: Some(url) }),
            // GitHub answers, and has no list: no mirror of it has one
            // either, and none needs to be asked.
            Err(e) if e.is::<NotThere>() && route.mirror.is_none() && url == raw => {
                return Err(anyhow!("no update list has been published yet"));
            }
            Err(e) => last = e.context(route.name()),
        }
    }
    if let (Some(route), Some((list, file))) = (behind, kept) {
        return Ok(Had { list: list.clone(), file: file.clone(), route, url: None });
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
        let route = ways.next().ok_or_else(|| failure::marked(Cause::Offline, "cannot reach the update server"))?;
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
            (Elevated::Exit(NOT_THE_RELEASE), _) => {
                return Err(NotPublished(format!("the downloaded file is not the one published for {}", rel.version)).into());
            }
            (Elevated::Exit(NO_ANSWER), _) => {
                return Err(failure::marked(Cause::Offline, format!("the update server could not be asked about {}", rel.version)));
            }
            (Elevated::Exit(code), _) => bail!("putting the update in place failed (exit code {})", code),
            (Elevated::Declined, _) => {
                return Err(failure::marked(Cause::Declined, "the update needs administrator permission and the prompt was declined"));
            }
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
        .map_err(|_| failure::marked(Cause::Offline, "the download server does not answer"))?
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
        .map_err(|_| failure::marked(Cause::Offline, format!("the download stopped: nothing received for {} seconds", QUIET.as_secs())))?
        .context("the download was interrupted")?
    {
        hasher.update(&chunk);
        file.write_all(&chunk)?;
        got += chunk.len() as u64;
        if got > if rel.size > 0 { rel.size } else { LARGEST } {
            return Err(NotPublished("the download is larger than the update is".into()).into());
        }
        progress((got as f32 / total as f32).min(1.0));
    }
    file.flush()?;
    if rel.size > 0 && got != rel.size {
        bail!("the download is incomplete ({} of {} bytes)", got, rel.size);
    }
    if let Some(want) = &rel.sha256 {
        if &hex(&hasher.finalize()) != want {
            return Err(NotPublished("the downloaded file does not match its published checksum".into()).into());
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

    /// Errors made the way this module makes them: the cause under what
    /// was said about it on the way up.
    #[test]
    fn a_failed_update_is_told_by_what_the_error_is() {
        let wrapped = |e: anyhow::Error| e.context("fastly.jsdelivr.net").context("the update could not be downloaded from any of 9 places; the last");
        let declined = failure::marked(Cause::Declined, "the update needs administrator permission and the prompt was declined");
        assert_eq!(trouble_of(&declined), Some(Trouble::Declined));
        let mismatch: anyhow::Error = NotPublished("the downloaded file does not match its published checksum".into()).into();
        assert_eq!(trouble_of(&wrapped(mismatch)), Some(Trouble::NotTheRelease));
        let quiet = failure::marked(Cause::Offline, "the download server does not answer");
        assert_eq!(trouble_of(&wrapped(quiet)), Some(Trouble::Unreachable));
        // The words stay what they were, for the log and the console.
        let said = format!("{:#}", wrapped(NotPublished("the download is larger than the update is".into()).into()));
        assert_eq!(said, "the update could not be downloaded from any of 9 places; the last: fastly.jsdelivr.net: the download is larger than the update is");
        // Words alone name no trouble, and neither does a full disk.
        assert_eq!(trouble_of(&wrapped(anyhow!("the download server answered 403 Forbidden; the prompt was declined"))), None);
        assert_eq!(trouble_of(&wrapped(std::io::Error::from(std::io::ErrorKind::StorageFull).into())), None);
    }

    /// With a server on this PC that listens and never answers: no request
    /// leaves the PC.
    #[test]
    fn a_place_that_does_not_answer_is_no_connection() {
        let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        let silent = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://127.0.0.1:{}/manifest", silent.local_addr().unwrap().port());
        let http = reqwest::Client::builder().timeout(Duration::from_millis(300)).no_proxy().build().unwrap();
        let timed_out = rt.block_on(async { http.get(&url).send().await }).unwrap_err();
        // As `signed_list` hands on what `list_at` got.
        let error = anyhow::Error::new(timed_out).context("GitHub").context("the update list could not be had from any of 9 places; the last");
        assert_eq!(trouble_of(&error), Some(Trouble::Unreachable));
    }

    #[test]
    fn a_declined_prompt_leaves_the_update_on_offer_and_any_other_failure_keeps_it_to_try_again() {
        let release = Release::pretend("9.9.9");
        let declined = failure::marked(Cause::Declined, "the update needs administrator permission and the prompt was declined");
        assert!(matches!(not_installed(release.clone(), &declined), State::Available(r) if r.version == "9.9.9"));
        let failed = |e: anyhow::Error| match not_installed(release.clone(), &e) {
            State::Failed(failure) => failure,
            _ => panic!("not on show as failed: {:#}", e),
        };
        let broken = failed(anyhow!("putting the update in place failed (exit code 1)").context("cannot update"));
        assert_eq!((broken.kind, broken.detail.as_str()), (None, "cannot update: putting the update in place failed (exit code 1)"));
        assert_eq!(broken.retry.map(|r| r.version).as_deref(), Some("9.9.9"));
        let other = failed(NotPublished("the downloaded file is not the one published for 9.9.9".into()).into());
        assert_eq!(other.kind, Some(Trouble::NotTheRelease));
        assert!(other.retry.is_some());
    }

    #[test]
    fn an_update_that_was_not_put_in_place_stays_on_show_when_the_next_look_is_due() {
        let release = Release::pretend("9.9.9");
        // Found in the morning and failed in the afternoon: the look that
        // is due by then must not put "looking" in the failure's place.
        let failed = not_installed(release.clone(), &anyhow!("putting the update in place failed (exit code 1)"));
        assert!(matches!(&failed, State::Failed(Failure { retry: Some(_), .. })));
        assert!(!failed.gives_way_to_a_check());
        // Nor is anything else replaced that waits for the user, or is at work.
        assert!(!State::Available(release.clone()).gives_way_to_a_check());
        assert!(!State::Downloading(release, 0.5).gives_way_to_a_check());
        assert!(!State::Checking.gives_way_to_a_check());
        // A look that failed is tried again, as before.
        let unanswered = State::Failed(Failure { kind: Some(Trouble::Unreachable), detail: String::new(), retry: None });
        assert!(unanswered.gives_way_to_a_check());
        assert!(State::Idle.gives_way_to_a_check() && State::UpToDate.gives_way_to_a_check());
    }

    #[test]
    fn every_trouble_has_a_sentence_in_every_language() {
        let failure = |kind, retry: bool| Failure { kind, detail: String::new(), retry: retry.then(|| Release::pretend("9.9.9")) };
        let all = [
            failure(Some(Trouble::Declined), true),
            failure(Some(Trouble::Unreachable), false),
            failure(Some(Trouble::NotTheRelease), true),
            failure(None, true),
            failure(None, false),
        ];
        for lang in Lang::ALL {
            let said: std::collections::HashSet<&str> = all.iter().map(|f| f.said(lang)).collect();
            assert_eq!(said.len(), all.len(), "{:?}: {:?}", lang, said);
            assert!(said.iter().all(|s| s.chars().count() > 4 && !s.contains('{')), "{:?}: {:?}", lang, said);
        }
        // The sentence for a kind is the same whatever was being done.
        assert_eq!(failure(Some(Trouble::Unreachable), true).said(Lang::Zh), failure(Some(Trouble::Unreachable), false).said(Lang::Zh));
        // Not left in English where the interface is not.
        for f in &all {
            assert_ne!(f.said(Lang::Ja), f.said(Lang::En));
            assert_ne!(f.said(Lang::Ko), f.said(Lang::En));
        }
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

    /// The places a check asks, as `signed_list` puts them together: GitHub
    /// through a proxy and directly, two mirrors, and jsDelivr.
    const RAW: &str = "https://raw.githubusercontent.com/o/r/update/manifest";
    const VIA_A: &str = "https://a.example/https://raw.githubusercontent.com/o/r/update/manifest";
    const VIA_B: &str = "https://b.example/https://raw.githubusercontent.com/o/r/update/manifest";
    const JSDELIVR_1: &str = "https://cdn.jsdelivr.net/gh/o/r@update/manifest";

    fn places() -> Vec<(Route, String)> {
        let mirrors = vec!["https://a.example/".to_string(), "https://b.example/".to_string()];
        let mut all: Vec<(Route, String)> =
            routes(Some("http://127.0.0.1:7890".into()), mirrors, None).into_iter().map(|r| (r.clone(), r.url(RAW))).collect();
        all.push((Route { proxy: None, mirror: None }, JSDELIVR_1.to_string()));
        all
    }

    #[test]
    fn the_place_that_had_the_list_is_asked_first() {
        let order = |remembered: &str| remembered_first(places(), remembered).iter().map(|(route, url)| mark(route, url)).collect::<Vec<_>>();
        let usual = [
            format!("proxy {}", RAW),
            format!("direct {}", RAW),
            format!("direct {}", VIA_A),
            format!("direct {}", VIA_B),
            format!("direct {}", JSDELIVR_1),
        ];
        assert_eq!(order(""), usual);
        // A mirror, and the others in the order they had.
        assert_eq!(order(&usual[3]), [3, 0, 1, 2, 4].map(|at| usual[at].clone()));
        // As the file holds it, with a line break.
        assert_eq!(order(&format!("{}\r\n", usual[4]))[..2], [usual[4].clone(), usual[0].clone()]);
        // GitHub directly is another place than GitHub through the proxy.
        assert_eq!(order(&usual[1])[..2], [usual[1].clone(), usual[0].clone()]);
        assert_eq!(order(&usual[0]), usual);
        // What is none of the places changes nothing: a mirror no longer
        // listed, a mirror through the proxy (none is asked so), an address
        // alone, and whatever else the file may hold.
        for unknown in [
            "direct https://gone.example/https://raw.githubusercontent.com/o/r/update/manifest".to_string(),
            format!("proxy {}", VIA_A),
            VIA_A.to_string(),
            format!("direct  {}", VIA_A),
            format!("direct {}\ndirect {}", VIA_A, VIA_B),
            "\0\u{feff}garbage".to_string(),
        ] {
            assert_eq!(order(&unknown), usual, "{:?}", unknown);
        }
    }

    #[test]
    fn a_place_that_is_not_github_is_asked_first_for_a_few_days_only() {
        let day = Duration::from_secs(24 * 3600);
        let first = |route: &Route, url: &str, age: Option<Duration>| still_first(&mark(route, url), RAW, age);
        let all = places();
        let (proxy, direct, mirror, jsdelivr) = (&all[0], &all[1], &all[3], &all[4]);
        // A mirror, and jsDelivr: while what was written down is fresh.
        for (route, url) in [mirror, jsdelivr] {
            assert!(first(route, url, Some(Duration::ZERO)), "{}", url);
            assert!(first(route, url, Some(day * 2)), "{}", url);
            assert!(first(route, url, Some(REMEMBERED_FOR)), "{}", url);
            // Then the usual order, GitHub first, for one check.
            assert!(!first(route, url, Some(REMEMBERED_FOR + Duration::from_secs(1))), "{}", url);
            assert!(!first(route, url, Some(day * 400)), "{}", url);
            // A time that cannot be told, or one yet to come.
            assert!(!first(route, url, None), "{}", url);
        }
        // GitHub itself, either way to it, without limit.
        for (route, url) in [proxy, direct] {
            for age in [Some(Duration::ZERO), Some(day * 400), None] {
                assert!(first(route, url, age), "{:?} {:?}", route, age);
            }
        }
        // As the file holds it, with a line break.
        assert!(still_first(&format!("direct {}\r\n", RAW), RAW, None));
        // Whatever else the file may hold is not kept past its time
        // either (and is none of the places anyway).
        assert!(!still_first("\0\u{feff}garbage", RAW, Some(day * 4)));
        assert!(!still_first(RAW, RAW, None), "an address alone is no place");

        // The time is the file's: of now once written, none where the
        // clock has been set back since or there is no file.
        let file = std::env::temp_dir().join(format!("hoyomi-route-{}", std::process::id()));
        let _ = std::fs::remove_file(&file);
        assert_eq!(written_ago(&file), None);
        keep(&file, mark(&mirror.0, &mirror.1).as_bytes());
        assert!(written_ago(&file).is_some_and(|age| age < day));
        let set = |to: std::time::SystemTime| std::fs::File::options().write(true).open(&file).unwrap().set_modified(to).unwrap();
        set(std::time::SystemTime::now() - day * 4);
        assert!(written_ago(&file).is_some_and(|age| age > REMEMBERED_FOR && age < day * 5));
        // Written anew, as after a check in the usual order, the days
        // are counted from now, though it is the same place.
        keep(&file, mark(&mirror.0, &mirror.1).as_bytes());
        assert!(written_ago(&file).is_some_and(|age| age < day));
        set(std::time::SystemTime::now() + day);
        assert_eq!(written_ago(&file), None);
        let _ = std::fs::remove_file(&file);
    }

    /// What a place answers in a test: a list made at that time, or 404.
    /// One that is not named does not answer.
    #[derive(Clone, Copy)]
    enum Answer {
        List(i64),
        NotThere,
    }

    /// `first_list` over `places()` with a list of time `kept` kept from
    /// before: what it came to, and the addresses asked, in order.
    fn ask_all(kept: Option<i64>, answers: &[(&str, Answer)]) -> (Result<Had>, Vec<String>) {
        let list = |made: i64| (Manifest { generated: made, ..Default::default() }, format!("list of {}", made).into_bytes());
        let kept = kept.map(list);
        let asked = std::cell::RefCell::new(Vec::new());
        let ask = |_: Route, url: String| {
            let answer = answers.iter().find(|(at, _)| *at == url).map(|(_, answer)| *answer);
            asked.borrow_mut().push(url);
            async move {
                match answer {
                    Some(Answer::List(made)) => Ok(list(made)),
                    Some(Answer::NotThere) => Err(NotThere.into()),
                    None => Err(anyhow!("does not answer")),
                }
            }
        };
        let rt = tokio::runtime::Builder::new_current_thread().build().unwrap();
        let had = rt.block_on(first_list(places(), kept.as_ref(), RAW, ask));
        (had, asked.into_inner())
    }

    #[test]
    fn the_first_place_that_has_the_list_is_the_last_asked() {
        let (had, asked) = ask_all(None, &[(VIA_A, Answer::List(100)), (VIA_B, Answer::List(200))]);
        let had = had.unwrap();
        assert_eq!((had.list.generated, had.url.as_deref(), had.route.mirror.as_deref()), (100, Some(VIA_A), Some("https://a.example/")));
        assert_eq!(asked, [RAW, RAW, VIA_A]);
        // Nobody answers: that is said, with how many were asked.
        let (had, asked) = ask_all(Some(100), &[]);
        let failed = format!("{:#}", had.err().unwrap());
        assert!(failed.contains("any of 5 places") && failed.contains("does not answer"), "{}", failed);
        assert_eq!(asked.len(), 5);
        // GitHub itself has no list: no mirror is asked for one. A mirror
        // that has none says nothing about the others.
        let (had, asked) = ask_all(None, &[(RAW, Answer::NotThere), (VIA_A, Answer::List(100))]);
        assert!(format!("{:#}", had.err().unwrap()).contains("no update list has been published yet"));
        assert_eq!(asked, [RAW]);
        let (had, asked) = ask_all(None, &[(VIA_A, Answer::NotThere), (VIA_B, Answer::List(100))]);
        assert_eq!(had.unwrap().url.as_deref(), Some(VIA_B));
        assert_eq!(asked, [RAW, RAW, VIA_A, VIA_B]);
    }

    #[test]
    fn a_list_older_than_the_one_kept_is_not_taken() {
        // The first mirror hands out a copy from before: the next is asked.
        let (had, asked) = ask_all(Some(200), &[(VIA_A, Answer::List(100)), (VIA_B, Answer::List(200))]);
        let had = had.unwrap();
        assert_eq!((had.list.generated, had.url.as_deref()), (200, Some(VIA_B)));
        assert_eq!(asked, [RAW, RAW, VIA_A, VIA_B]);
        // A newer one is what a check is for.
        let (had, _) = ask_all(Some(200), &[(VIA_A, Answer::List(300))]);
        let had = had.unwrap();
        assert_eq!((had.list.generated, had.file, had.url.as_deref()), (300, b"list of 300".to_vec(), Some(VIA_A)));
        // Only older ones to be had: the kept one is the answer, no place
        // is remembered for it, and the exe is asked for where an answer
        // came from.
        let (had, asked) = ask_all(Some(200), &[(VIA_B, Answer::List(100)), (JSDELIVR_1, Answer::List(150))]);
        let had = had.unwrap();
        assert_eq!((had.list.generated, had.file, had.url), (200, b"list of 200".to_vec(), None));
        assert_eq!(had.route.mirror.as_deref(), Some("https://b.example/"));
        assert_eq!(asked.len(), 5);
        // With nothing kept there is nothing to be older than.
        let (had, _) = ask_all(None, &[(VIA_A, Answer::List(-5))]);
        assert_eq!(had.unwrap().url.as_deref(), Some(VIA_A));
    }

    /// Not run with the others: it asks a server on the internet, one of
    /// Microsoft's for Windows itself. The certificate authority that
    /// vouches for it is in the store of every Windows, the PC's own, and
    /// not among those built in: a run with administrator rights trusts
    /// it as every other does. `HOYOMI_TEST_HTTPS` names another server to
    /// ask: one with a certificate of a throwaway authority that was put
    /// in the store of the user alone, which is what such a run is not to
    /// go by.
    #[test]
    #[ignore = "asks a server on the internet"]
    fn what_only_windows_vouches_for_is_trusted_and_with_administrator_rights_what_the_pc_vouches_for() {
        let own = std::env::var("HOYOMI_TEST_HTTPS").ok();
        let url = own.clone().unwrap_or_else(|| "https://settings-win.data.microsoft.com/".into());
        let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        // Whatever the server answers: that it is talked to at all is the point.
        let asked = |http: reqwest::Client| rt.block_on(async { http.get(&url).timeout(Duration::from_secs(20)).send().await }).map(|resp| resp.status());
        let games = asked(api::Api::new().unwrap().http().clone());
        assert!(games.is_ok(), "{:?}", games);
        let github = Route { proxy: None, mirror: None };
        let update = asked(github.client_of(false).unwrap());
        assert!(update.is_ok(), "{:?}", update);
        let with_rights = asked(github.client_of(true).unwrap());
        match own {
            // Vouched for by the PC's own store.
            None => assert!(with_rights.is_ok(), "{:?}", with_rights),
            // Vouched for by what the user's store alone holds.
            Some(_) => {
                let refused = format!("{:?}", with_rights.unwrap_err());
                assert!(refused.contains("UnknownIssuer"), "{}", refused);
            }
        }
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
