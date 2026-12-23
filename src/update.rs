//! Launcher self-update from GitHub releases.
//!
//! Releases are tagged `v<version>` on the `main` branch and carry the exe as
//! an asset. A pre-release build (such as a beta) also follows pre-releases; a
//! stable build only follows stable releases.

use crate::{access, api, setup, version};
use anyhow::{anyhow, bail, Context, Result};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::cmp::Ordering;
use std::io::Write;
use std::time::Duration;

/// `owner/name` of the GitHub repository releases are published in.
pub const REPO: &str = "chenxuxin188/hoyomi-launcher";
const ASSET: &str = "hoyomi.exe";

#[derive(Clone, Debug)]
pub struct Release {
    pub version: String,
    /// The release page, for the "what's new" link.
    pub page: String,
    url: String,
    size: u64,
    sha256: Option<String>,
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

fn client() -> Result<reqwest::Client> {
    Ok(reqwest::Client::builder()
        .user_agent(api::USER_AGENT)
        .connect_timeout(Duration::from_secs(15))
        .build()?)
}

/// The releases listing. For testing, `HOYOMI_UPDATE_URL` points it at a
/// stand-in server on this machine (and nowhere else).
fn releases_url() -> String {
    match std::env::var("HOYOMI_UPDATE_URL") {
        Ok(url) if url.starts_with("http://localhost:") || url.starts_with("http://127.0.0.1:") => url,
        _ => format!("https://api.github.com/repos/{}/releases?per_page=20", REPO),
    }
}

/// The newest release that is newer than this build, if there is one.
pub async fn check() -> Result<Option<Release>> {
    let resp = client()?
        .get(releases_url())
        .header("Accept", "application/vnd.github+json")
        .timeout(Duration::from_secs(20))
        .send()
        .await
        .context("cannot reach the update server")?;
    if !resp.status().is_success() {
        bail!("the update server answered {}", resp.status());
    }
    let releases: Vec<GhRelease> = resp.json().await.context("unexpected answer from the update server")?;
    let follow_pre = version::is_prerelease(version::CURRENT);
    let mut best: Option<Release> = None;
    for r in releases {
        if r.draft || (r.prerelease && !follow_pre) {
            continue;
        }
        let v = r.tag_name.trim_start_matches(['v', 'V']).to_string();
        if version::compare(&v, version::CURRENT) != Ordering::Greater {
            continue;
        }
        if best.as_ref().is_some_and(|b| version::compare(&v, &b.version) != Ordering::Greater) {
            continue;
        }
        let Some(asset) = r.assets.into_iter().find(|a| a.name.eq_ignore_ascii_case(ASSET)) else {
            continue;
        };
        best = Some(Release {
            version: v,
            page: r.html_url,
            url: asset.browser_download_url,
            size: asset.size,
            sha256: asset.digest.and_then(|d| d.strip_prefix("sha256:").map(|h| h.to_ascii_lowercase())),
        });
    }
    Ok(best)
}

/// Download `rel` and put it in place of the running exe. The caller restarts.
pub async fn install(rel: &Release, progress: impl Fn(f32)) -> Result<()> {
    let me = std::env::current_exe().context("cannot locate the launcher executable")?;
    let dir = me.parent().ok_or_else(|| anyhow!("no folder"))?.to_path_buf();
    {
        // May show a UAC prompt if the launcher sits in a protected folder.
        let dir = dir.clone();
        tokio::task::spawn_blocking(move || access::ensure_writable(&dir, &dir)).await??;
    }
    let mut name = me.file_name().unwrap_or_default().to_os_string();
    name.push(".new");
    let tmp = me.with_file_name(name);

    let mut resp = client()?.get(&rel.url).send().await.context("cannot download the update")?;
    if !resp.status().is_success() {
        bail!("the download server answered {}", resp.status());
    }
    let total = resp.content_length().filter(|n| *n > 0).unwrap_or(rel.size).max(1);
    let mut file = std::fs::File::create(&tmp).with_context(|| format!("cannot write {}", tmp.display()))?;
    let mut hasher = Sha256::new();
    let mut got = 0u64;
    let result: Result<()> = async {
        while let Some(chunk) = resp.chunk().await.context("the download was interrupted")? {
            hasher.update(&chunk);
            file.write_all(&chunk)?;
            got += chunk.len() as u64;
            progress((got as f32 / total as f32).min(1.0));
        }
        file.flush()?;
        if rel.size > 0 && got != rel.size {
            bail!("the download is incomplete ({} of {} bytes)", got, rel.size);
        }
        if let Some(want) = &rel.sha256 {
            let have: String = hasher.finalize().iter().map(|b| format!("{:02x}", b)).collect();
            if &have != want {
                bail!("the downloaded file does not match its published checksum");
            }
        }
        Ok(())
    }
    .await;
    drop(file);
    if let Err(e) = result.and_then(|()| setup::replace_exe(&me, &tmp)) {
        let _ = std::fs::remove_file(&tmp);
        return Err(e);
    }
    let _ = std::fs::remove_file(&tmp);
    setup::note_version(&rel.version);
    Ok(())
}

/// `hoyomi self-update [--check]`: update without the window.
pub fn cli(args: &[String]) -> Result<()> {
    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build()?;
    rt.block_on(async {
        match check().await? {
            None => println!("{} is the latest version", version::CURRENT),
            Some(release) => {
                println!("{} is available (this is {})", release.version, version::CURRENT);
                if !args.iter().any(|a| a == "--check") {
                    install(&release, |_| {}).await?;
                    println!("updated to {}", release.version);
                }
            }
        }
        Ok(())
    })
}
