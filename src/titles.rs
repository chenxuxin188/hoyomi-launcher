//! Titles for the news banners, and the language of the pages news and
//! banners link to. The launcher API gives a banner only a
//! picture and a link, so the title is that of the page the link leads to:
//! the article's subject on Miyoushe / HoYoLAB, the video's name on YouTube,
//! or the page title of an event page. Looked up once in the background and
//! kept in a small file; a banner whose page has no title shows none, and
//! one whose page could not be asked is asked again a little later. A "no
//! title" is asked about once more after some hours: a service that refuses
//! for the moment says so in the words of one that has nothing.

use crate::app::Shared;
use crate::util::cache_dir;
use anyhow::{anyhow, Result};
use parking_lot::Mutex;
use reqwest::header::{ACCEPT_LANGUAGE, REFERER};
use reqwest::Url;
use std::collections::{BTreeMap, HashMap};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

/// More than a title needs; a page is read no further than this.
const PAGE_LIMIT: usize = 256 * 1024;
/// The file is started afresh beyond this many titles.
const KEEP: usize = 400;
/// How soon a title that could not be asked for is asked for again, the
/// first time. Only when its banner is laid out at that time: nothing wakes
/// up for it.
const AGAIN: Duration = Duration::from_secs(60);
/// The longest wait between two tries: see `wait_after`. Short enough for
/// the titles to be there soon after a network that was away for a while.
const AGAIN_AT_MOST: Duration = Duration::from_secs(8 * 60);
/// How long a "no title" holds. The community's services answer a post that
/// is gone, a visitor they take for a risk and a moment in which they are
/// busy alike, and a page may refuse one request of many: after this long
/// the link is asked about once more, when its banner is next laid out. The
/// launcher runs behind its tray icon for days, so "until it is restarted"
/// would be for good.
const NOTHING_HOLDS: Duration = Duration::from_secs(3 * 3600);

/// The links found to have no title, and when that was, for as long as the
/// launcher runs: the window that is made anew each time the launcher comes
/// back from behind its tray icon does not ask for them again while that
/// holds (see `NOTHING_HOLDS`). Not kept in the file: a "no title" on the
/// disk would stand for good, and one look-up for such a banner in each run
/// is little.
static NOTHING: Mutex<BTreeMap<String, Instant>> = Mutex::new(BTreeMap::new());

/// A title that could not be asked for.
struct Failed {
    /// When that last turned out.
    at: Instant,
    /// How many tries in a row have ended so, since a look-up last got an
    /// answer.
    tries: u32,
}

/// How long to wait before asking again for a title that could not be asked
/// for `tries` times in a row: a minute, then twice as long each time, up
/// to `AGAIN_AT_MOST`. A site that cannot be reached from here at all (a
/// banner of the servers abroad leads to YouTube) is not to be tried every
/// minute for as long as the banners go round. No wait with no try counted:
/// see `Titles::answered`.
fn wait_after(tries: u32) -> Duration {
    match tries {
        0 => Duration::ZERO,
        n => AGAIN.saturating_mul(1u32.checked_shl(n - 1).unwrap_or(u32::MAX)).min(AGAIN_AT_MOST),
    }
}

/// How a look-up ended.
#[derive(Debug, PartialEq)]
enum Outcome {
    Found(String),
    /// Asked, and there is none.
    Nothing,
    /// It could not be asked: no network, a server in trouble, an answer
    /// that broke off or took too long. Nothing is known of the title;
    /// what went wrong is for the log.
    Unknown(String),
}

impl Outcome {
    fn of(answer: Result<Option<String>>) -> Outcome {
        match answer.map(|title| title.map(|t| clean(&t)).filter(|t| !t.is_empty())) {
            Ok(Some(title)) => Outcome::Found(title),
            Ok(None) => Outcome::Nothing,
            Err(e) => Outcome::Unknown(format!("{:#}", e)),
        }
    }
}

pub struct Titles {
    /// Keyed by language and link, as all of these.
    known: HashMap<String, String>,
    /// Those found to have none, and when that was.
    nothing: HashMap<String, Instant>,
    loading: Vec<String>,
    /// Those that could not be asked for.
    failed: HashMap<String, Failed>,
    /// The file the titles found are kept in, if they are kept.
    store: Option<PathBuf>,
    tx: crossbeam_channel::Sender<(String, Outcome)>,
    rx: crossbeam_channel::Receiver<(String, Outcome)>,
}

fn store() -> PathBuf {
    cache_dir().join("titles.json")
}

impl Titles {
    pub fn new() -> Self {
        let saved: HashMap<String, String> = std::fs::read(store())
            .ok()
            .and_then(|d| serde_json::from_slice(&d).ok())
            .unwrap_or_default();
        Self::with(saved, Some(store()))
    }

    /// With the titles `saved` from before, and what this run has found to
    /// have none. Those found from here on are kept in the file `store`.
    fn with(saved: HashMap<String, String>, store: Option<PathBuf>) -> Self {
        let (tx, rx) = crossbeam_channel::unbounded();
        let nothing = NOTHING.lock().iter().filter(|(key, _)| !saved.contains_key(*key)).map(|(key, at)| (key.clone(), *at)).collect();
        Self { known: saved, nothing, loading: Vec::new(), failed: HashMap::new(), store, tx, rx }
    }

    /// Whether the title kept under `key` is to be asked for at `now`: not
    /// one that is known, nor one found to have none while that holds, nor
    /// one being asked for, nor one that could not be asked for a while ago.
    fn due(&self, key: &str, now: Instant) -> bool {
        let past = |at: Instant, wait: Duration| now.saturating_duration_since(at) >= wait;
        !self.known.contains_key(key)
            && !self.loading.iter().any(|k| k == key)
            && self.nothing.get(key).is_none_or(|at| past(*at, NOTHING_HOLDS))
            && self.failed.get(key).is_none_or(|failed| past(failed.at, wait_after(failed.tries)))
    }

    /// The title of the page `link` leads to, in `lang` (`zh-cn`, `en-us`, ...).
    /// `None` while it is being looked up, and when there is none.
    pub fn get(&mut self, shared: &Arc<Shared>, link: &str, lang: &str) -> Option<&str> {
        let key = format!("{}|{}", lang, link);
        if self.due(&key, Instant::now()) {
            self.loading.push(key.clone());
            let tx = self.tx.clone();
            let http = shared.api.http().clone();
            let ctx = shared.ctx.clone();
            let (link, lang, key) = (link.to_string(), lang.to_string(), key.clone());
            shared.rt.spawn(async move {
                let outcome = match tokio::time::timeout(Duration::from_secs(20), resolve(&http, &link, &lang)).await {
                    Ok(answer) => Outcome::of(answer),
                    Err(_) => Outcome::Unknown("no answer in 20 seconds".into()),
                };
                let _ = tx.send((key, outcome));
                ctx.request_repaint();
            });
        }
        self.known.get(&key).map(String::as_str)
    }

    /// Take in finished lookups. Call once per frame.
    pub fn poll(&mut self) {
        self.take_in(Instant::now());
    }

    /// The look-up for `key` got an answer, a title or none. The network
    /// is there, then: the titles that could not be asked for are asked
    /// for when their banners are next laid out, without waiting out what
    /// their failed tries have added up to, and their waits begin anew.
    /// Each title ends so once (a "no title" once in some hours), so this
    /// does not bring back a try a minute for a site that is out of reach.
    fn answered(&mut self, key: &str) {
        self.failed.remove(key);
        for failed in self.failed.values_mut() {
            failed.tries = 0;
        }
    }

    /// `poll` at the moment `now`.
    fn take_in(&mut self, now: Instant) {
        let mut found = false;
        while let Ok((key, outcome)) = self.rx.try_recv() {
            self.loading.retain(|k| *k != key);
            match outcome {
                Outcome::Found(title) => {
                    found = true;
                    self.answered(&key);
                    // It had none the last time it was asked about.
                    if self.nothing.remove(&key).is_some() {
                        NOTHING.lock().remove(&key);
                    }
                    self.known.insert(key, title);
                }
                Outcome::Nothing => {
                    let mut nothing = NOTHING.lock();
                    // As the file: old banners never come back.
                    if nothing.len() >= KEEP {
                        nothing.clear();
                    }
                    nothing.insert(key.clone(), now);
                    drop(nothing);
                    self.answered(&key);
                    self.nothing.insert(key, now);
                }
                // Not known, then: asked for again when it is next wanted
                // and a while has passed, longer with each try. In the log
                // the first time, not with every try of a day without a
                // network.
                Outcome::Unknown(why) => {
                    let failed = self.failed.entry(key).or_insert_with_key(|key| {
                        crate::note!("the title of a banner could not be asked for ({}), and is asked for again later: {}", key, why);
                        Failed { at: now, tries: 0 }
                    });
                    (failed.at, failed.tries) = (now, failed.tries.saturating_add(1));
                }
            }
        }
        if found {
            if self.known.len() > KEEP {
                // Old banners never come back; keep the file from growing for ever.
                self.known.clear();
                return;
            }
            if let (Some(store), Ok(data)) = (&self.store, serde_json::to_vec(&self.known)) {
                if let Some(dir) = store.parent() {
                    let _ = std::fs::create_dir_all(dir);
                }
                let _ = std::fs::write(store, data);
            }
        }
    }
}

/// Collapse whitespace and undo the few HTML escapes titles come with.
fn clean(title: &str) -> String {
    let t = title
        .replace("&amp;", "&")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&#x27;", "'")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&nbsp;", " ");
    t.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// The number after `/<marker>/` in a path such as `/sr/article/80409124`.
fn id_after(url: &Url, marker: &str) -> Option<String> {
    let mut parts = url.path_segments()?;
    parts.find(|p| *p == marker)?;
    let id = parts.next()?;
    (!id.is_empty() && id.bytes().all(|b| b.is_ascii_digit())).then(|| id.to_string())
}

fn host_is(url: &Url, domain: &str) -> bool {
    url.host_str()
        .is_some_and(|h| h == domain || h.ends_with(&format!(".{}", domain)))
}

/// `url` asking for the page in `lang` (`ja-jp`, ...). HoYoLAB and the
/// HoYoverse event pages take the language as a `lang` parameter; without
/// it they follow the browser, whatever the launcher is set to. Other
/// sites are left alone.
fn localized(url: Url, lang: &str) -> Url {
    if !(host_is(&url, "hoyolab.com") || host_is(&url, "hoyoverse.com")) {
        return url;
    }
    let kept: Vec<(String, String)> = url
        .query_pairs()
        .filter(|(k, _)| k != "lang")
        .map(|(k, v)| (k.into_owned(), v.into_owned()))
        .collect();
    let mut url = url;
    url.query_pairs_mut().clear().extend_pairs(kept).append_pair("lang", lang);
    url
}

/// What a server's answer is worth, by its status. `Ok(true)`: there is
/// something to read. `Ok(false)`: it has said no, and will say so the next
/// time (the page is gone, the address was never one of its). An error: it
/// could not say (in trouble, too busy, too slow), and is to be asked again.
fn settled(status: u16) -> Result<bool> {
    match status {
        200..=299 => Ok(true),
        408 | 429 | 500..=599 => Err(anyhow!("the server answered {}", status)),
        _ => Ok(false),
    }
}

/// Whether a request that could not be made at all will fare the same the
/// next time: its address is one that is not asked (not https), or leads
/// round in a circle. Everything else is the network's doing.
fn for_good(e: &reqwest::Error) -> bool {
    e.is_builder() || e.is_redirect()
}

/// Send `request`. `None`: the answer is no, for good (see `settled`).
async fn ask(request: reqwest::RequestBuilder) -> Result<Option<reqwest::Response>> {
    match request.send().await {
        Ok(resp) => Ok(settled(resp.status().as_u16())?.then_some(resp)),
        Err(e) if for_good(&e) => Ok(None),
        Err(e) => Err(e.into()),
    }
}

/// Where `link` leads, in `lang` where the site has languages. A short
/// link is followed (the page itself is not downloaded), since only its
/// destination shows what site it is.
pub async fn destination(http: &reqwest::Client, link: &str, lang: &str) -> Option<Url> {
    destination_of(http, link, lang).await.ok().flatten()
}

/// `destination`, telling a link that leads nowhere the launcher goes
/// (`None`) from one that could not be followed just now (an error).
async fn destination_of(http: &reqwest::Client, link: &str, lang: &str) -> Result<Option<Url>> {
    let Ok(mut url) = Url::parse(link) else { return Ok(None) };
    if !matches!(url.scheme(), "http" | "https") {
        return Ok(None);
    }
    // A site by its name. Not a bare address or this computer: those are
    // looked up without anybody asking (for a banner's title), and a link
    // must not be a way to have the launcher fetch what is on the home network.
    let Some(host) = url.host_str() else { return Ok(None) };
    let by_name = host.contains('.') && !host.starts_with('[') && host.parse::<std::net::IpAddr>().is_err();
    if !by_name || host == "localhost" || host.ends_with(".localhost") {
        return Ok(None);
    }
    if host_is(&url, "hoyo.link") {
        // Where it leads is the answer, whatever is said there.
        url = match http.get(url).send().await {
            Ok(resp) => resp.url().clone(),
            Err(e) if for_good(&e) => return Ok(None),
            Err(e) => return Err(e.into()),
        };
    }
    Ok(Some(localized(url, lang)))
}

/// The title of the page `link` leads to. `None`: it has none that can be
/// had. An error: it could not be asked.
async fn resolve(http: &reqwest::Client, link: &str, lang: &str) -> Result<Option<String>> {
    let Some(url) = destination_of(http, link, lang).await? else { return Ok(None) };
    if host_is(&url, "miyoushe.com") {
        let Some(id) = id_after(&url, "article") else { return Ok(None) };
        let api = format!("https://bbs-api.miyoushe.com/post/wapi/getPostFull?post_id={}", id);
        return subject(http, &api, "https://www.miyoushe.com/", lang).await;
    }
    if host_is(&url, "hoyolab.com") && url.host_str() != Some("act.hoyolab.com") {
        const API: &str = "https://bbs-api-os.hoyolab.com/community/post/wapi";
        const SITE: &str = "https://www.hoyolab.com/";
        let id = match id_after(&url, "article") {
            Some(id) => id,
            None => {
                // A scheduled article: its number is exchanged for the real one.
                let Some(pre) = id_after(&url, "article_pre") else { return Ok(None) };
                let Some(v) = json(http, &format!("{}/getPostID?id={}", API, pre), SITE, lang).await? else { return Ok(None) };
                let Some(id) = v["data"]["post_id"].as_str() else { return Ok(None) };
                id.to_string()
            }
        };
        return subject(http, &format!("{}/getPostFull?post_id={}", API, id), SITE, lang).await;
    }
    if host_is(&url, "youtube.com") || host_is(&url, "youtu.be") {
        let Ok(mut api) = Url::parse("https://www.youtube.com/oembed?format=json") else { return Ok(None) };
        api.query_pairs_mut().append_pair("url", url.as_str());
        let Some(v) = answer(http.get(api)).await? else { return Ok(None) };
        // Video names often end in a row of hashtags.
        let Some(title) = v["title"].as_str() else { return Ok(None) };
        let name = title.split('#').next().unwrap_or(title).trim();
        return Ok(Some(if name.chars().count() >= 4 { name } else { title }.to_string()));
    }
    page_title(http, url, lang).await
}

/// What `request` is answered with, read as JSON. `None`: the answer is
/// no, or is not JSON. One that breaks off on the way is an error.
async fn answer(request: reqwest::RequestBuilder) -> Result<Option<serde_json::Value>> {
    let Some(resp) = ask(request).await? else { return Ok(None) };
    let body = resp.bytes().await?;
    Ok(serde_json::from_slice(&body).ok())
}

/// What one of the community's own services says, where it says it worked.
async fn json(http: &reqwest::Client, api: &str, referer: &str, lang: &str) -> Result<Option<serde_json::Value>> {
    let said = answer(http.get(api).header(REFERER, referer).header("x-rpc-language", lang)).await?;
    Ok(said.filter(|v| v["retcode"].as_i64() == Some(0)))
}

/// The subject of a community article.
async fn subject(http: &reqwest::Client, api: &str, referer: &str, lang: &str) -> Result<Option<String>> {
    let said = json(http, api, referer, lang).await?;
    Ok(said.and_then(|v| v["data"]["post"]["post"]["subject"].as_str().map(str::to_string)))
}

/// The title an ordinary web page gives itself.
async fn page_title(http: &reqwest::Client, url: Url, lang: &str) -> Result<Option<String>> {
    let Some(mut resp) = ask(http.get(url).header(ACCEPT_LANGUAGE, lang)).await? else { return Ok(None) };
    let mut page = Vec::new();
    while let Some(chunk) = resp.chunk().await? {
        page.extend_from_slice(&chunk);
        if page.len() >= PAGE_LIMIT || page.windows(8).any(|w| w.eq_ignore_ascii_case(b"</title>")) {
            break;
        }
    }
    Ok(title_in(&page))
}

/// What stands between `<title>` and `</title>` in the beginning of a page.
fn title_in(page: &[u8]) -> Option<String> {
    let html = String::from_utf8_lossy(page);
    let lower = html.to_ascii_lowercase();
    let start = lower.find("<title")?;
    let open = start + lower[start..].find('>')? + 1;
    let end = open + lower[open..].find("</title")?;
    Some(html[open..end].to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_sites_are_looked_up() {
        let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        let http = reqwest::Client::new();
        let go = |link: &str| rt.block_on(destination(&http, link, "en-us")).map(|u| u.to_string());
        assert_eq!(go("https://www.hoyolab.com/article/1").as_deref(), Some("https://www.hoyolab.com/article/1?lang=en-us"));
        for no in [
            "http://192.168.1.1/",
            "https://127.0.0.1:8080/admin",
            "http://[::1]/",
            "http://localhost/x",
            "http://printer/",
            "file:///C:/Windows/System32/calc.exe",
            "ms-settings:display",
            "C:\\Windows\\System32\\calc.exe",
            "\\\\host\\share\\a.exe",
        ] {
            assert_eq!(go(no), None, "{}", no);
            // And known to lead nowhere: not something to try again.
            assert!(matches!(rt.block_on(resolve(&http, no, "en-us")), Ok(None)), "{}", no);
        }
    }

    #[test]
    fn language_parameter() {
        let go = |link: &str| localized(Url::parse(link).unwrap(), "ja-jp").to_string();
        assert_eq!(go("https://www.hoyolab.com/article/1"), "https://www.hoyolab.com/article/1?lang=ja-jp");
        assert_eq!(
            go("https://www.hoyolab.com/article_pre/2?utm_source=launcher&lang=en-us&utm_id=2"),
            "https://www.hoyolab.com/article_pre/2?utm_source=launcher&utm_id=2&lang=ja-jp"
        );
        assert_eq!(
            go("https://act.hoyoverse.com/ys/event/x/index.html?a=1#/home"),
            "https://act.hoyoverse.com/ys/event/x/index.html?a=1&lang=ja-jp#/home"
        );
        // Not theirs: untouched, also when the name only looks alike.
        assert_eq!(go("https://youtu.be/abc"), "https://youtu.be/abc");
        assert_eq!(go("https://www.miyoushe.com/sr/article/3"), "https://www.miyoushe.com/sr/article/3");
        assert_eq!(go("https://nothoyolab.com/a"), "https://nothoyolab.com/a");
    }

    #[test]
    fn a_server_in_trouble_has_not_said_that_there_is_no_title() {
        for there in [200, 204, 206] {
            assert!(matches!(settled(there), Ok(true)), "{}", there);
        }
        // Gone, never there, not for the launcher: so it will be the next time.
        for no in [400, 401, 403, 404, 410, 451, 304] {
            assert!(matches!(settled(no), Ok(false)), "{}", no);
        }
        // In trouble, too busy, too slow: nothing has been said about the page.
        for later in [408, 429, 500, 502, 503, 504, 520] {
            assert!(settled(later).is_err(), "{}", later);
        }
    }

    #[test]
    fn a_look_up_ends_in_a_title_in_none_or_in_not_knowing() {
        assert_eq!(Outcome::of(Ok(Some("  Version 4.8 &amp;\n more ".into()))), Outcome::Found("Version 4.8 & more".into()));
        // A title of nothing but blanks is none.
        assert_eq!(Outcome::of(Ok(Some(" &nbsp; ".into()))), Outcome::Nothing);
        assert_eq!(Outcome::of(Ok(None)), Outcome::Nothing);
        assert_eq!(Outcome::of(Err(anyhow!("timed out"))), Outcome::Unknown("timed out".into()));
        // What a page calls itself.
        assert_eq!(title_in(b"<html><head><TITLE lang=\"en\">An event</Title><body>").as_deref(), Some("An event"));
        assert_eq!(title_in(b"<html><head><meta charset=utf-8></head><body>no title"), None);
        assert_eq!(title_in(b"<title>cut off before its e"), None);
    }

    #[test]
    fn a_title_that_could_not_be_asked_for_is_asked_for_again() {
        let mut titles = Titles::with(HashMap::new(), None);
        let began = Instant::now();
        let key = "en-us|https://test.invalid/asked-again";
        assert!(titles.due(key, began));
        // Being asked for: not twice at once.
        titles.loading.push(key.to_string());
        assert!(!titles.due(key, began));
        // The network was not up yet. Nothing is known of the title...
        titles.tx.send((key.to_string(), Outcome::Unknown("no route".into()))).unwrap();
        titles.take_in(began);
        assert!(!titles.known.contains_key(key) && titles.loading.is_empty());
        // ... and it is asked for again: not with every frame, but in a while.
        assert!(!titles.due(key, began + Duration::from_secs(1)));
        assert!(!titles.due(key, began + AGAIN - Duration::from_secs(1)));
        assert!(titles.due(key, began + AGAIN));
        // This time it is there, and that is that.
        titles.loading.push(key.to_string());
        titles.tx.send((key.to_string(), Outcome::Found("A title".into()))).unwrap();
        titles.take_in(began + AGAIN + Duration::from_secs(2));
        assert_eq!(titles.known[key], "A title");
        assert!(!titles.due(key, began + AGAIN * 10));
        // A window made later has not heard of the failure, and asks.
        assert!(Titles::with(HashMap::new(), None).due(key, began));
    }

    #[test]
    fn a_site_that_cannot_be_reached_is_tried_less_and_less_often() {
        let minutes = |n: u64| Duration::from_secs(60 * n);
        assert_eq!(wait_after(0), Duration::ZERO);
        assert_eq!([1, 2, 3, 4, 5, 6].map(wait_after), [1, 2, 4, 8, 8, 8].map(minutes));
        assert_eq!((wait_after(33), wait_after(u32::MAX)), (AGAIN_AT_MOST, AGAIN_AT_MOST), "however long it goes on");

        let mut titles = Titles::with(HashMap::new(), None);
        let (blocked, other) = ("en-us|https://test.invalid/out-of-reach", "en-us|https://test.invalid/within-reach");
        // One try fails after another, each as soon as it is due.
        let fails = |titles: &mut Titles, key: &str, at: Instant| {
            assert!(titles.due(key, at));
            titles.loading.push(key.to_string());
            titles.tx.send((key.to_string(), Outcome::Unknown("no route".into()))).unwrap();
            titles.take_in(at);
        };
        let mut now = Instant::now();
        for wait in [1, 2, 4, 8, 8, 8] {
            fails(&mut titles, blocked, now);
            assert!(!titles.due(blocked, now + minutes(wait) - Duration::from_secs(1)), "{} min", wait);
            now += minutes(wait);
        }
        // Another title could not be asked for just now either: its wait is
        // its own.
        fails(&mut titles, other, now);
        fails(&mut titles, blocked, now);
        assert!(titles.due(other, now + minutes(1)) && !titles.due(blocked, now + minutes(1)));
        // The other is answered: the network is there. What could not be
        // asked for is asked for at once, and waits from a minute again.
        titles.loading.push(other.to_string());
        titles.tx.send((other.to_string(), Outcome::Nothing)).unwrap();
        titles.take_in(now + minutes(1));
        assert!(titles.due(blocked, now + minutes(1)));
        now += minutes(1);
        for wait in [1, 2, 4] {
            fails(&mut titles, blocked, now);
            assert!(!titles.due(blocked, now + minutes(wait) - Duration::from_secs(1)) && titles.due(blocked, now + minutes(wait)), "{} min", wait);
            now += minutes(wait);
        }
        // A failure that comes in after the answer counts from there.
        titles.loading.extend([other.to_string(), blocked.to_string()]);
        titles.tx.send((other.to_string(), Outcome::Found("A title".into()))).unwrap();
        titles.tx.send((blocked.to_string(), Outcome::Unknown("no route".into()))).unwrap();
        titles.take_in(now);
        assert!(!titles.due(blocked, now + minutes(1) - Duration::from_secs(1)) && titles.due(blocked, now + minutes(1)));
    }

    #[test]
    fn a_page_without_a_title_is_not_asked_again_by_the_next_window() {
        let dir = std::env::temp_dir().join(format!("hoyomi-test-titles-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let file = dir.join("cache").join("titles.json");
        let (none, some) = ("ja-jp|https://test.invalid/no-title", "ja-jp|https://test.invalid/with-title");
        let now = Instant::now();
        let mut titles = Titles::with(HashMap::new(), Some(file.clone()));
        titles.tx.send((none.to_string(), Outcome::Nothing)).unwrap();
        titles.tx.send((some.to_string(), Outcome::Found("A title".into()))).unwrap();
        titles.take_in(now);
        assert_eq!((titles.known.get(none), titles.nothing.get(none), titles.known[some].as_str()), (None, Some(&now), "A title"));
        assert!(!titles.due(none, now + AGAIN * 100) && !titles.due(some, now + AGAIN * 100));
        // Only what was found is in the file: a "no title" is not kept for good.
        let saved: HashMap<String, String> = serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
        assert_eq!(saved, HashMap::from([(some.to_string(), "A title".to_string())]));
        std::fs::remove_dir_all(&dir).unwrap();
        // The launcher comes back from behind its tray icon: a new window,
        // which knows both, and asks for neither.
        let back = Titles::with(saved, None);
        assert!(!back.due(none, now) && !back.due(some, now));
        assert_eq!((back.known.get(none), back.nothing.get(none), back.known[some].as_str()), (None, Some(&now), "A title"));
        // Another link is asked for like any other.
        assert!(back.due("ja-jp|https://test.invalid/another", now));
    }

    #[test]
    fn a_no_title_is_asked_about_once_more_after_some_hours() {
        let key = "zh-cn|https://test.invalid/refused-for-a-moment";
        let said = |titles: &mut Titles, outcome: Outcome, at: Instant| {
            titles.loading.push(key.to_string());
            titles.tx.send((key.to_string(), outcome)).unwrap();
            titles.take_in(at);
        };
        // The service was busy, and said so as it says that a post is gone.
        let began = Instant::now();
        let mut titles = Titles::with(HashMap::new(), None);
        said(&mut titles, Outcome::Nothing, began);
        let last = began + NOTHING_HOLDS - Duration::from_secs(1);
        assert!(!titles.due(key, last) && !Titles::with(HashMap::new(), None).due(key, last));
        // Hours later it is asked about again: by the window that is still
        // open, and by one made since, days into the launcher's run.
        let later = began + NOTHING_HOLDS;
        assert!(titles.due(key, later));
        let mut back = Titles::with(HashMap::new(), None);
        assert!(back.due(key, later));
        // Still none: that holds for as long again, in every window.
        said(&mut back, Outcome::Nothing, later);
        assert!(!back.due(key, later + NOTHING_HOLDS - Duration::from_secs(1)) && back.due(key, later + NOTHING_HOLDS));
        assert!(!Titles::with(HashMap::new(), None).due(key, later + AGAIN));
        // It could not be asked this time: tried again as any such.
        let third = later + NOTHING_HOLDS;
        said(&mut back, Outcome::Unknown("no route".into()), third);
        assert!(!back.due(key, third + AGAIN - Duration::from_secs(1)) && back.due(key, third + AGAIN));
        // And now it has a title, which is what every window shows from here on.
        said(&mut back, Outcome::Found("A title".into()), third + AGAIN);
        assert_eq!((back.known[key].as_str(), back.nothing.get(key)), ("A title", None));
        assert!(!back.due(key, third + NOTHING_HOLDS * 3));
        assert!(!NOTHING.lock().contains_key(key));
    }
}
