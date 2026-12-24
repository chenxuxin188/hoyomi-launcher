//! Titles for the news banners, and the language of the pages news and
//! banners link to. The launcher API gives a banner only a
//! picture and a link, so the title is that of the page the link leads to:
//! the article's subject on Miyoushe / HoYoLAB, the video's name on YouTube,
//! or the page title of an event page. Looked up once in the background and
//! kept in a small file; a banner whose title cannot be found shows none.

use crate::app::Shared;
use crate::util::cache_dir;
use reqwest::header::{ACCEPT_LANGUAGE, REFERER};
use reqwest::Url;
use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

/// More than a title needs; a page is read no further than this.
const PAGE_LIMIT: usize = 256 * 1024;
/// The file is started afresh beyond this many titles.
const KEEP: usize = 400;

pub struct Titles {
    /// `None`: looked up, nothing found. Keyed by language and link.
    known: HashMap<String, Option<String>>,
    loading: Vec<String>,
    tx: crossbeam_channel::Sender<(String, Option<String>)>,
    rx: crossbeam_channel::Receiver<(String, Option<String>)>,
}

fn store() -> std::path::PathBuf {
    cache_dir().join("titles.json")
}

impl Titles {
    pub fn new() -> Self {
        let (tx, rx) = crossbeam_channel::unbounded();
        let saved: HashMap<String, String> = std::fs::read(store())
            .ok()
            .and_then(|d| serde_json::from_slice(&d).ok())
            .unwrap_or_default();
        Self {
            known: saved.into_iter().map(|(k, v)| (k, Some(v))).collect(),
            loading: Vec::new(),
            tx,
            rx,
        }
    }

    /// The title of the page `link` leads to, in `lang` (`zh-cn`, `en-us`, ...).
    /// `None` while it is being looked up, and when there is none.
    pub fn get(&mut self, shared: &Arc<Shared>, link: &str, lang: &str) -> Option<&str> {
        let key = format!("{}|{}", lang, link);
        if !self.known.contains_key(&key) && !self.loading.contains(&key) {
            self.loading.push(key.clone());
            let tx = self.tx.clone();
            let http = shared.api.http().clone();
            let ctx = shared.ctx.clone();
            let (link, lang, key) = (link.to_string(), lang.to_string(), key.clone());
            shared.rt.spawn(async move {
                let title = tokio::time::timeout(Duration::from_secs(20), resolve(&http, &link, &lang))
                    .await
                    .ok()
                    .flatten()
                    .map(|t| clean(&t))
                    .filter(|t| !t.is_empty());
                let _ = tx.send((key, title));
                ctx.request_repaint();
            });
        }
        self.known.get(&key)?.as_deref()
    }

    /// Take in finished lookups. Call once per frame.
    pub fn poll(&mut self) {
        let mut found = false;
        while let Ok((key, title)) = self.rx.try_recv() {
            self.loading.retain(|k| *k != key);
            found |= title.is_some();
            self.known.insert(key, title);
        }
        if found {
            if self.known.len() > KEEP {
                // Old banners never come back; keep the file from growing for ever.
                self.known.clear();
                return;
            }
            let titles: HashMap<&String, &String> =
                self.known.iter().filter_map(|(k, v)| Some((k, v.as_ref()?))).collect();
            if let Ok(data) = serde_json::to_vec(&titles) {
                let _ = std::fs::create_dir_all(cache_dir());
                let _ = std::fs::write(store(), data);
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

/// Where `link` leads, in `lang` where the site has languages. A short
/// link is followed (the page itself is not downloaded), since only its
/// destination shows what site it is.
pub async fn destination(http: &reqwest::Client, link: &str, lang: &str) -> Option<Url> {
    let mut url = Url::parse(link).ok()?;
    if !matches!(url.scheme(), "http" | "https") {
        return None;
    }
    // A site by its name. Not a bare address or this computer: those are
    // looked up without anybody asking (for a banner's title), and a link
    // must not be a way to have the launcher fetch what is on the home network.
    let host = url.host_str()?;
    let by_name = host.contains('.') && !host.starts_with('[') && host.parse::<std::net::IpAddr>().is_err();
    if !by_name || host == "localhost" || host.ends_with(".localhost") {
        return None;
    }
    if host_is(&url, "hoyo.link") {
        url = http.get(url).send().await.ok()?.url().clone();
    }
    Some(localized(url, lang))
}

async fn resolve(http: &reqwest::Client, link: &str, lang: &str) -> Option<String> {
    let url = destination(http, link, lang).await?;
    if host_is(&url, "miyoushe.com") {
        let id = id_after(&url, "article")?;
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
                let pre = id_after(&url, "article_pre")?;
                let v = json(http, &format!("{}/getPostID?id={}", API, pre), SITE, lang).await?;
                v["data"]["post_id"].as_str()?.to_string()
            }
        };
        return subject(http, &format!("{}/getPostFull?post_id={}", API, id), SITE, lang).await;
    }
    if host_is(&url, "youtube.com") || host_is(&url, "youtu.be") {
        let mut api = Url::parse("https://www.youtube.com/oembed?format=json").ok()?;
        api.query_pairs_mut().append_pair("url", url.as_str());
        let v: serde_json::Value = http.get(api).send().await.ok()?.error_for_status().ok()?.json().await.ok()?;
        // Video names often end in a row of hashtags.
        let title = v["title"].as_str()?;
        let name = title.split('#').next().unwrap_or(title).trim();
        return Some(if name.chars().count() >= 4 { name } else { title }.to_string());
    }
    page_title(http, url, lang).await
}

async fn json(http: &reqwest::Client, api: &str, referer: &str, lang: &str) -> Option<serde_json::Value> {
    let v: serde_json::Value = http
        .get(api)
        .header(REFERER, referer)
        .header("x-rpc-language", lang)
        .send()
        .await
        .ok()?
        .error_for_status()
        .ok()?
        .json()
        .await
        .ok()?;
    (v["retcode"].as_i64() == Some(0)).then_some(v)
}

/// The subject of a community article.
async fn subject(http: &reqwest::Client, api: &str, referer: &str, lang: &str) -> Option<String> {
    let v = json(http, api, referer, lang).await?;
    v["data"]["post"]["post"]["subject"].as_str().map(str::to_string)
}

/// The title an ordinary web page gives itself.
async fn page_title(http: &reqwest::Client, url: Url, lang: &str) -> Option<String> {
    let mut resp = http
        .get(url)
        .header(ACCEPT_LANGUAGE, lang)
        .send()
        .await
        .ok()?
        .error_for_status()
        .ok()?;
    let mut page = Vec::new();
    while let Some(chunk) = resp.chunk().await.ok()? {
        page.extend_from_slice(&chunk);
        if page.len() >= PAGE_LIMIT || page.windows(8).any(|w| w.eq_ignore_ascii_case(b"</title>")) {
            break;
        }
    }
    let html = String::from_utf8_lossy(&page);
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
}
