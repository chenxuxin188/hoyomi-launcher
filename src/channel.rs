//! What Bilibili's editions of the games need on top of the game itself: a
//! component to sign in with a Bilibili account, which the launcher service
//! names as an archive to unpack into the game's folder. The game's files
//! are the official edition's; this, and three lines of `config.ini`, are
//! what makes it Bilibili's.

use crate::api::{self, Api, Source};
use crate::task::META_DIR;
use crate::util;
use anyhow::{anyhow, bail, Context, Result};
use md5::{Digest, Md5};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::time::Duration;
use tokio_util::sync::CancellationToken;

const RECORD: &str = "channel-sdk.json";
const ARCHIVE: &str = "channel-sdk.zip";
/// No such archive is anywhere near these (85 MB, and 195 MB unpacked, in
/// 72 files): what a server names beyond them is not unpacked.
const LARGEST_ARCHIVE: u64 = 512 << 20;
const LARGEST_UNPACKED: u64 = 2 << 30;
const MOST_FILES: usize = 4096;

/// What was unpacked into a game's folder; kept in `.hoyomi` there.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Record {
    pub version: String,
    /// Of the archive the files are from; empty while they are being
    /// unpacked, and after that was cut short.
    pub md5: String,
    /// Below the game's folder, `/` between the parts.
    pub files: Vec<String>,
}

impl Record {
    pub fn load(game_dir: &Path) -> Option<Record> {
        serde_json::from_slice(&std::fs::read(game_dir.join(META_DIR).join(RECORD)).ok()?).ok()
    }

    fn save(&self, game_dir: &Path) -> Result<()> {
        Ok(util::write_atomic(&game_dir.join(META_DIR).join(RECORD), &serde_json::to_vec(self)?)?)
    }

    /// Whether the files of the archive `md5` are all where they were put.
    fn in_place(&self, game_dir: &Path, md5: &str) -> bool {
        self.md5 == md5 && self.files.iter().all(|f| util::safe_join(game_dir, f).is_some_and(|p| p.is_file()))
    }
}

/// Whether the game in `game_dir` has the whole of the component it was
/// given. A Bilibili edition without it starts, and then cannot sign in.
pub fn present(game_dir: &Path) -> bool {
    Record::load(game_dir).is_some_and(|r| !r.md5.is_empty() && r.in_place(game_dir, &r.md5))
}

/// Bring the component in `game_dir` to what the launcher service names for
/// the game `game_id` of the launcher `source`, if that is one of
/// Bilibili's. With `fresh`, unpacked again even where the record says it
/// is there (a repair). `Ok(false)`: stopped by `cancel`.
pub async fn ensure(
    api: &Api,
    source: Source,
    game_id: &str,
    game_dir: &Path,
    fresh: bool,
    cancel: &CancellationToken,
) -> Result<bool> {
    if !source.bilibili() {
        return Ok(true);
    }
    let Some(sdk) = api.channel_sdk(source, game_id).await? else {
        // The service names none: the game is taken to need none, and
        // that it was asked is put on record.
        if !present(game_dir) {
            Record { md5: "none".into(), ..Default::default() }.save(game_dir)?;
        }
        return Ok(true);
    };
    let package = &sdk.channel_sdk_pkg;
    let md5 = package.md5.to_ascii_lowercase();
    let size: u64 = package.size.parse().unwrap_or(0);
    if !package.url.starts_with("https://") || md5.len() != 32 || !md5.bytes().all(|b| b.is_ascii_hexdigit()) {
        bail!("the service does not say where the component is or what it must be");
    }
    if size == 0 || size > LARGEST_ARCHIVE {
        bail!("the component is said to be {} bytes, which it cannot be", size);
    }
    let last = Record::load(game_dir);
    if !fresh && last.as_ref().is_some_and(|r| r.in_place(game_dir, &md5)) {
        return Ok(true);
    }
    let archive = game_dir.join(META_DIR).join(ARCHIVE);
    let fetched = tokio::select! {
        r = fetch(&package.url, &archive, size, &md5) => r,
        _ = cancel.cancelled() => {
            let _ = std::fs::remove_file(&archive);
            return Ok(false);
        }
    };
    fetched?;
    let (dir, from, version) = (game_dir.to_path_buf(), archive.clone(), sdk.version.clone());
    let unpacked = tokio::task::spawn_blocking(move || -> Result<()> {
        let mut zip = zip::ZipArchive::new(std::fs::File::open(&from)?)?;
        let files = contents(&mut zip)?;
        let names: Vec<String> = files.iter().map(|f| f.1.clone()).collect();
        // On record before the first of them is written, the ones of the
        // version before included: whatever becomes of this, an uninstall
        // knows what to remove.
        let mut all = names.clone();
        all.extend(last.iter().flat_map(|r| r.files.iter().cloned()).filter(|f| !names.contains(f)));
        Record { version: version.clone(), md5: String::new(), files: all.clone() }.save(&dir)?;
        unpack(&mut zip, &files, &dir)?;
        remove_listed(&dir, &names);
        for gone in all.iter().filter(|f| !names.contains(f)) {
            if let Some(path) = util::safe_join(&dir, gone) {
                let _ = std::fs::remove_file(path);
            }
        }
        Record { version, md5, files: names }.save(&dir)
    })
    .await;
    let _ = std::fs::remove_file(&archive);
    unpacked??;
    Ok(true)
}

/// Download the archive at `url` to `to`: `size` bytes with the checksum `md5`.
async fn fetch(url: &str, to: &Path, size: u64, md5: &str) -> Result<()> {
    let http = reqwest::Client::builder()
        .user_agent(api::USER_AGENT)
        .connect_timeout(Duration::from_secs(10))
        // Between two pieces, not for the whole of it: a slow line is fine.
        .read_timeout(Duration::from_secs(30))
        .https_only(true)
        .build()?;
    let mut last = None;
    for attempt in 0..3u64 {
        if attempt > 0 {
            tokio::time::sleep(Duration::from_secs(attempt)).await;
        }
        match fetch_once(&http, url, to, size, md5).await {
            Ok(()) => return Ok(()),
            Err(e) => last = Some(e),
        }
    }
    let _ = std::fs::remove_file(to);
    Err(last.unwrap_or_else(|| anyhow!("not tried"))).context("the component could not be downloaded")
}

async fn fetch_once(http: &reqwest::Client, url: &str, to: &Path, size: u64, md5: &str) -> Result<()> {
    use tokio::io::AsyncWriteExt;
    let mut resp = http.get(url).send().await?.error_for_status()?;
    let mut file = tokio::fs::File::create(to).await?;
    let (mut hash, mut got) = (Md5::new(), 0u64);
    while let Some(piece) = resp.chunk().await? {
        got += piece.len() as u64;
        if got > size {
            bail!("the server sends more than the {} bytes it named", size);
        }
        hash.update(&piece);
        file.write_all(&piece).await?;
    }
    file.flush().await?;
    let sum: String = hash.finalize().iter().map(|b| format!("{:02x}", b)).collect();
    if got != size || sum != md5 {
        bail!("what was downloaded is not the file the service named");
    }
    Ok(())
}

/// The files in an archive, as (index, name), after seeing that none of
/// them would go anywhere but below a game's folder, or fill the disk.
fn contents<R: std::io::Read + std::io::Seek>(zip: &mut zip::ZipArchive<R>) -> Result<Vec<(usize, String)>> {
    if zip.len() > MOST_FILES {
        bail!("the archive holds {} entries", zip.len());
    }
    let (mut files, mut total) = (Vec::new(), 0u64);
    for i in 0..zip.len() {
        let entry = zip.by_index(i)?;
        if entry.is_dir() {
            continue;
        }
        let name = entry.name().replace('\\', "/");
        // A link would let a later entry be written through it to anywhere.
        if entry.is_symlink() {
            bail!("the archive holds a link: {}", name);
        }
        let first = name.split('/').find(|part| !part.is_empty() && *part != ".").unwrap_or("");
        // Nowhere but below the folder, and not among what the launcher
        // itself keeps there.
        if util::safe_join(Path::new("x"), &name).is_none() || first.eq_ignore_ascii_case(META_DIR) {
            bail!("the archive holds a file that does not belong in a game's folder: {}", name);
        }
        total += entry.size();
        if total > LARGEST_UNPACKED {
            bail!("the archive unpacks to more than {} bytes", LARGEST_UNPACKED);
        }
        files.push((i, name));
    }
    if files.is_empty() {
        bail!("the archive is empty");
    }
    Ok(files)
}

fn unpack<R: std::io::Read + std::io::Seek>(zip: &mut zip::ZipArchive<R>, files: &[(usize, String)], dir: &Path) -> Result<()> {
    use std::io::Read;
    for (i, name) in files {
        let entry = zip.by_index(*i)?;
        let size = entry.size();
        let path: PathBuf = util::safe_join(dir, name).ok_or_else(|| anyhow!("not a place in the folder: {}", name))?;
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let mut out = std::fs::File::create(&path).with_context(|| format!("cannot write {}", path.display()))?;
        // No more than the entry says it holds, however much its data
        // unpacks to; reading to its end is what checks its checksum.
        let written = std::io::copy(&mut entry.take(size + 1), &mut out)?;
        if written != size {
            bail!("{} is not the {} bytes the archive says it is", name, size);
        }
    }
    Ok(())
}

/// An archive may bring `deletefiles.txt`: files of an earlier component
/// that are in the way of this one (the same library, since moved to
/// another folder), one to a line. Those go, where they are files below
/// the folder and nothing the archive itself has just put there.
fn remove_listed(dir: &Path, unpacked: &[String]) {
    const LIST: &str = "deletefiles.txt";
    if !unpacked.iter().any(|f| f == LIST) {
        return;
    }
    let Ok(list) = std::fs::read(dir.join(LIST)) else { return };
    if list.len() > 64 << 10 {
        return;
    }
    for line in String::from_utf8_lossy(&list).lines().map(str::trim).filter(|l| !l.is_empty()) {
        let name = line.replace('\\', "/");
        let first = name.split('/').find(|part| !part.is_empty() && *part != ".").unwrap_or("");
        if first.eq_ignore_ascii_case(META_DIR) || unpacked.iter().any(|f| f.eq_ignore_ascii_case(&name)) {
            continue;
        }
        if let Some(path) = util::safe_join(dir, &name) {
            let _ = std::fs::remove_file(path);
        }
    }
}

/// `hoyomi channel-sdk <biz> --dir <game folder> [--fresh]`: bring the
/// sign-in component of a Bilibili edition in a folder up to date, without
/// the window and without touching the game.
pub fn cli(args: &[String]) -> Result<()> {
    let usage = "usage: hoyomi channel-sdk <biz, e.g. hk4e_cn> --dir <game folder> [--fresh]";
    let (mut biz, mut dir, mut fresh) = (None, None, false);
    let mut it = args.iter();
    while let Some(a) = it.next() {
        match a.as_str() {
            "--dir" => dir = it.next().map(PathBuf::from),
            "--fresh" => fresh = true,
            other if !other.starts_with("--") => biz = Some(other.to_string()),
            other => bail!("unknown option {}\n{}", other, usage),
        }
    }
    let (Some(biz), Some(dir)) = (biz, dir) else { bail!("{}", usage) };
    let source = Source::named("bilibili", &biz).ok_or_else(|| anyhow!("{} has no Bilibili edition", biz))?;
    tokio::runtime::Builder::new_multi_thread().enable_all().build()?.block_on(async move {
        let api = Api::new()?;
        let branches = api.branches(source).await?;
        let game = &branches.first().ok_or_else(|| anyhow!("the launcher lists no game"))?.game;
        std::fs::create_dir_all(dir.join(META_DIR))?;
        let before = Record::load(&dir).map(|r| r.version);
        ensure(&api, source, &game.id, &dir, fresh, &CancellationToken::new()).await?;
        let record = Record::load(&dir).ok_or_else(|| anyhow!("nothing was put on record"))?;
        println!(
            "{} {}: component {} ({} files, archive {}), was {}; in place: {}",
            game.biz,
            game.id,
            record.version,
            record.files.len(),
            record.md5,
            before.as_deref().unwrap_or("not there"),
            present(&dir)
        );
        Ok(())
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Cursor, Write};

    /// A zip with one stored entry per (name, data), put together by hand:
    /// the names a real tool would refuse to write are the ones to test.
    fn archive(entries: &[(&str, &[u8])]) -> Vec<u8> {
        let (mut out, mut central) = (Vec::new(), Vec::new());
        for (name, data) in entries {
            let crc = crc(data);
            let offset = out.len() as u32;
            let (len, name_len) = (data.len() as u32, name.len() as u16);
            out.write_all(b"PK\x03\x04\x14\0\0\0\0\0\0\0\0\0").unwrap();
            for part in [crc, len, len] {
                out.write_all(&part.to_le_bytes()).unwrap();
            }
            out.write_all(&name_len.to_le_bytes()).unwrap();
            out.write_all(&[0, 0]).unwrap();
            out.write_all(name.as_bytes()).unwrap();
            out.write_all(data).unwrap();
            central.write_all(b"PK\x01\x02\x14\0\x14\0\0\0\0\0\0\0\0\0").unwrap();
            for part in [crc, len, len] {
                central.write_all(&part.to_le_bytes()).unwrap();
            }
            central.write_all(&name_len.to_le_bytes()).unwrap();
            central.write_all(&[0; 12]).unwrap();
            central.write_all(&offset.to_le_bytes()).unwrap();
            central.write_all(name.as_bytes()).unwrap();
        }
        let (at, len, count) = (out.len() as u32, central.len() as u32, entries.len() as u16);
        out.extend_from_slice(&central);
        out.write_all(b"PK\x05\x06\0\0\0\0").unwrap();
        out.write_all(&count.to_le_bytes()).unwrap();
        out.write_all(&count.to_le_bytes()).unwrap();
        out.write_all(&len.to_le_bytes()).unwrap();
        out.write_all(&at.to_le_bytes()).unwrap();
        out.write_all(&[0, 0]).unwrap();
        out
    }

    fn crc(data: &[u8]) -> u32 {
        let mut crc = !0u32;
        for byte in data {
            crc ^= *byte as u32;
            for _ in 0..8 {
                crc = (crc >> 1) ^ (0xEDB8_8320 & (!(crc & 1)).wrapping_add(1));
            }
        }
        !crc
    }

    fn open(bytes: Vec<u8>) -> zip::ZipArchive<Cursor<Vec<u8>>> {
        zip::ZipArchive::new(Cursor::new(bytes)).unwrap()
    }

    #[test]
    fn an_archive_goes_into_the_folder() {
        let dir = std::env::temp_dir().join(format!("hoyomi-sdk-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join(META_DIR)).unwrap();
        let mut zip = open(archive(&[("Game_Data/Plugins/sdk.dll", b"one"), ("sdk_pkg_version", b"two!"), ("Game_Data/", b"")]));
        let files = contents(&mut zip).unwrap();
        assert_eq!(files.iter().map(|f| f.1.as_str()).collect::<Vec<_>>(), ["Game_Data/Plugins/sdk.dll", "sdk_pkg_version"]);
        unpack(&mut zip, &files, &dir).unwrap();
        assert_eq!(std::fs::read(dir.join("Game_Data").join("Plugins").join("sdk.dll")).unwrap(), b"one");
        assert_eq!(std::fs::read(dir.join("sdk_pkg_version")).unwrap(), b"two!");
        // On record: there while every file is, and of that archive only.
        let record = Record { version: "1".into(), md5: "aa".into(), files: files.into_iter().map(|f| f.1).collect() };
        record.save(&dir).unwrap();
        assert!(present(&dir) && Record::load(&dir).unwrap().in_place(&dir, "aa"));
        assert!(!record.in_place(&dir, "bb"));
        std::fs::remove_file(dir.join("sdk_pkg_version")).unwrap();
        assert!(!present(&dir));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn what_the_archive_says_is_in_its_way_goes() {
        let root = std::env::temp_dir().join(format!("hoyomi-sdk-del-{}", std::process::id()));
        let dir = root.join("game");
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(dir.join(META_DIR)).unwrap();
        std::fs::create_dir_all(dir.join("Data")).unwrap();
        for kept in [root.join("outside.dll"), dir.join(META_DIR).join("state.json"), dir.join("Data").join("old.dll"), dir.join("Data").join("other.dll")] {
            std::fs::write(kept, b"x").unwrap();
        }
        let list = b"Data/old.dll\r\n\r\n../outside.dll\n.hoyomi/state.json\nData\\new.dll\nnot/there.dll\n";
        let mut zip = open(archive(&[("deletefiles.txt", list), ("Data/new.dll", b"new")]));
        let files = contents(&mut zip).unwrap();
        unpack(&mut zip, &files, &dir).unwrap();
        let names: Vec<String> = files.into_iter().map(|f| f.1).collect();
        remove_listed(&dir, &names);
        assert!(!dir.join("Data").join("old.dll").exists(), "the one it names");
        for kept in [root.join("outside.dll"), dir.join(META_DIR).join("state.json"), dir.join("Data").join("new.dll"), dir.join("Data").join("other.dll")] {
            assert!(kept.exists(), "{}", kept.display());
        }
        // No list in the archive: one that lies about is not followed.
        std::fs::write(dir.join("deletefiles.txt"), b"Data/other.dll").unwrap();
        remove_listed(&dir, &["Data/new.dll".to_string()]);
        assert!(dir.join("Data").join("other.dll").exists());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn nothing_is_unpacked_outside_the_folder() {
        for name in ["../evil.dll", "a/../../evil.dll", "C:/Windows/evil.dll", "..\\evil.dll", "/../evil.dll"] {
            let mut zip = open(archive(&[("fine.dll", b"ok"), (name, b"no")]));
            assert!(contents(&mut zip).is_err(), "{}", name);
        }
        // Nor over what the launcher keeps in the folder.
        for name in [".hoyomi/state.json", ".HOYOMI/lock", "./.hoyomi/state.json"] {
            assert!(contents(&mut open(archive(&[(name, b"no")]))).is_err(), "{}", name);
        }
        assert!(contents(&mut open(archive(&[("only/a/folder/", b"")]))).is_err());
    }

    #[test]
    fn an_entry_that_is_not_what_it_says_is_refused() {
        let dir = std::env::temp_dir().join(format!("hoyomi-sdk-bad-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let mut bytes = archive(&[("a.dll", b"good data")]);
        // The data changed after the checksum was taken.
        let at = bytes.windows(9).position(|w| w == b"good data").unwrap();
        bytes[at] = b'b';
        let mut zip = open(bytes);
        let files = contents(&mut zip).unwrap();
        assert!(unpack(&mut zip, &files, &dir).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
