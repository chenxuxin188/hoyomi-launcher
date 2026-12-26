//! What Bilibili's editions of the games need on top of the game itself: a
//! component to sign in with a Bilibili account, which the launcher service
//! names as an archive to unpack into the game's folder. The game's files
//! are the official edition's; this, and three lines of `config.ini`, are
//! what makes it Bilibili's.

use crate::api::{self, Api, Source};
use crate::sophon::engine::Tuning;
use crate::sophon::plan::ScanProgress;
use crate::task::{unless_stopped, GameFolder, META_DIR};
use crate::util;
use anyhow::{anyhow, bail, Context, Result};
use md5::{Digest, Md5};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;
use tokio_util::sync::CancellationToken;

/// No such archive is anywhere near these (85 MB, and 195 MB unpacked, in
/// 72 files): what a server names beyond them is not unpacked.
const LARGEST_ARCHIVE: u64 = 512 << 20;
const LARGEST_UNPACKED: u64 = 2 << 30;
const MOST_FILES: usize = 4096;
/// The download of the archive is given up after this many attempts in a
/// row that brought nothing, and after this many in all.
const IDLE_ATTEMPTS: u64 = 5;
const MOST_ATTEMPTS: u32 = 60;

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
        serde_json::from_slice(&std::fs::read(GameFolder(game_dir).component()).ok()?).ok()
    }

    /// `load` for an uninstall, which deletes by the record: one another
    /// program holds for a moment is waited for, and one that would not be
    /// read is an error, not a folder without the component.
    pub fn read(game_dir: &Path) -> std::io::Result<Option<Record>> {
        let path = GameFolder(game_dir).component();
        match crate::fsx::patiently("reading", &path, || std::fs::read(&path)) {
            Ok(data) => Ok(serde_json::from_slice(&data).ok()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e),
        }
    }

    fn save(&self, game_dir: &Path) -> Result<()> {
        Ok(util::write_atomic(&GameFolder(game_dir).component(), &serde_json::to_vec(self)?)?)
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

/// Takes the component out of `game_dir`: the game there has been made
/// into an edition that signs in without it (see `convert`). A file that
/// is `listed` among that edition's own stays.
pub fn remove(game_dir: &Path, listed: impl Fn(&str) -> bool) {
    let Some(record) = Record::load(game_dir) else { return };
    for file in record.files.iter().filter(|f| !listed(f)) {
        if let Some(path) = util::safe_join(game_dir, file) {
            let _ = std::fs::remove_file(path);
        }
    }
    let _ = std::fs::remove_file(GameFolder(game_dir).component());
}

/// What the task a component is fetched for gives the download of its
/// archive to go by.
pub struct Download<'a> {
    /// Stops it.
    pub cancel: &'a CancellationToken,
    /// Where it says how much of the archive there is and has arrived.
    pub progress: &'a ScanProgress,
    /// The speed limit it keeps to, with all the other downloads there
    /// are: the one of the settings, or the one for while a game is
    /// played. It is not held back altogether while a game is played,
    /// where the settings ask for that of the downloads: it comes when the
    /// task is finishing, which has no pause to lift and shows no button
    /// to go on by.
    pub tuning: &'a Tuning,
}

/// Bring the component in `game_dir` to what the launcher service names for
/// the game `game_id` of the launcher `source`, if that is one of
/// Bilibili's. With `fresh`, unpacked again even where the record says it
/// is there (a repair). `Ok(false)`: stopped by `cancel`. While the archive
/// is being downloaded, and only then, `progress` says how much of it there
/// is and how much has arrived: that is the part that takes time and can
/// be stopped.
pub async fn ensure(api: &Api, source: Source, game_id: &str, game_dir: &Path, fresh: bool, download: Download<'_>) -> Result<bool> {
    let Download { cancel, progress, tuning } = download;
    if !source.bilibili() {
        return Ok(true);
    }
    let Some(named) = unless_stopped(cancel, api.channel_sdk(source, game_id)).await? else { return Ok(false) };
    let Some(sdk) = named else {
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
    let archive = GameFolder(game_dir).component_archive();
    let http = crate::trust::with_windows(reqwest::Client::builder())
        .user_agent(api::USER_AGENT)
        .connect_timeout(Duration::from_secs(10))
        // Between two pieces, not for the whole of it: a slow line is fine.
        .read_timeout(Duration::from_secs(30))
        .https_only(true)
        .build()?;
    progress.done.store(0, Ordering::Relaxed);
    progress.total.store(size, Ordering::Relaxed);
    let fetched = tokio::select! {
        r = fetch(&http, &package.url, &archive, size, &md5, &progress.done, tuning) => Some(r),
        _ = cancel.cancelled() => None,
    };
    progress.total.store(0, Ordering::Relaxed);
    progress.done.store(0, Ordering::Relaxed);
    let Some(fetched) = fetched else {
        let _ = std::fs::remove_file(&archive);
        return Ok(false);
    };
    fetched?;
    let (dir, from, version) = (game_dir.to_path_buf(), archive.clone(), sdk.version.clone());
    let unpacked = tokio::task::spawn_blocking(move || put_in(&dir, &from, version, md5, last, &crate::sophon::engine::sync_files)).await;
    let _ = std::fs::remove_file(&archive);
    unpacked??;
    Ok(true)
}

/// Unpacks the archive `from` into the game folder `dir`, in the place of
/// the component `last`, and puts it on record. `see_to` puts the files it
/// is given on the disk, and says what went wrong where that puts the disk
/// in doubt: a record that names the archive is all that is asked for from
/// then on, so it is not written before they are there.
fn put_in(dir: &Path, from: &Path, version: String, md5: String, last: Option<Record>, see_to: &dyn Fn(&[&Path]) -> Option<String>) -> Result<()> {
    let mut zip = zip::ZipArchive::new(std::fs::File::open(from)?)?;
    let files = contents(&mut zip)?;
    let names: Vec<String> = files.iter().map(|f| f.1.clone()).collect();
    // On record before the first of them is written, the ones of the
    // version before included: whatever becomes of this, an uninstall
    // knows what to remove.
    let mut all = names.clone();
    all.extend(last.iter().flat_map(|r| r.files.iter().cloned()).filter(|f| !names.contains(f)));
    Record { version: version.clone(), md5: String::new(), files: all.clone() }.save(dir)?;
    unpack(&mut zip, &files, dir)?;
    let unpacked: Vec<PathBuf> = names.iter().filter_map(|name| util::safe_join(dir, name)).collect();
    if let Some(why) = see_to(&unpacked.iter().map(PathBuf::as_path).collect::<Vec<_>>()) {
        return Err(crate::failure::lost_write(why));
    }
    remove_listed(dir, &names);
    for gone in all.iter().filter(|f| !names.contains(f)) {
        if let Some(path) = util::safe_join(dir, gone) {
            let _ = std::fs::remove_file(path);
        }
    }
    Record { version, md5, files: names }.save(dir)
}

/// Download the archive at `url` to `to`: `size` bytes with the checksum
/// `md5`. `got` is kept at how many of them are there. No faster than the
/// speed limit of `tuning` allows, where there is one.
///
/// A connection that drops is not the end of it: the next attempt asks for
/// the rest, and goes on for as long as each attempt brings something (see
/// `brought`). What is in `to` when this begins is taken for the first part
/// of the archive, as an attempt would have left it; whether it was is
/// found out at the end, where the checksum is the one judge of what gets
/// unpacked.
async fn fetch(http: &reqwest::Client, url: &str, to: &Path, size: u64, md5: &str, got: &AtomicU64, tuning: &Tuning) -> Result<()> {
    let there = || std::fs::metadata(to).map(|m| m.len()).unwrap_or(0);
    let (mut last, mut idle) = (None, 0);
    // The most of it an attempt has left so far.
    let mut most = there();
    for _ in 0..MOST_ATTEMPTS {
        let before = there();
        let mut went_on = false;
        match fetch_once(http.get(url), to, size, md5, got, &mut went_on, tuning).await {
            Ok(()) => return Ok(()),
            Err(e) => last = Some(e),
        }
        let now = there();
        idle = if brought(before, now, most, went_on) { 0 } else { idle + 1 };
        most = most.max(now);
        if idle >= IDLE_ATTEMPTS {
            break;
        }
        tokio::time::sleep(Duration::from_secs(idle.max(1))).await;
    }
    let _ = std::fs::remove_file(to);
    Err(last.unwrap_or_else(|| anyhow!("not tried"))).context("the component could not be downloaded")
}

/// Whether an attempt brought the archive nearer: it found `before` bytes
/// and left `now`, the most any attempt had left was `most`, and `went_on`
/// says that it put what arrived after what was there.
///
/// Only what is added counts. An attempt that began anew over a part that
/// was there has thrown that part away, however far it then got: a server
/// that knows nothing of parts makes every attempt one of those, and is
/// given up on after a few of them, not downloaded from over and over for
/// as long as one of them happens to get further than the one before. One
/// that began with nothing counts where it got further than any before it.
fn brought(before: u64, now: u64, most: u64, went_on: bool) -> bool {
    match went_on {
        true => now > before,
        false => before == 0 && now > most,
    }
}

/// One attempt of `fetch`, by the `request` for the archive. It leaves in
/// `to` what has arrived when the connection drops, for the next attempt
/// to go on from, and nothing when what arrived is not the archive.
/// `went_on` is set where it put what arrived after what was there, and
/// did not begin anew.
async fn fetch_once(mut request: reqwest::RequestBuilder, to: &Path, size: u64, md5: &str, got: &AtomicU64, went_on: &mut bool, tuning: &Tuning) -> Result<()> {
    use reqwest::header::{CONTENT_RANGE, RANGE};
    use reqwest::StatusCode;
    use tokio::io::AsyncWriteExt;
    let have = std::fs::metadata(to).map(|m| m.len()).ok().filter(|len| *len < size).unwrap_or(0);
    if have > 0 {
        request = request.header(RANGE, format!("bytes={}-", have));
    }
    let resp = request.send().await?;
    let status = resp.status();
    // The rest, from where what is there ends, and said to be that.
    let range = resp.headers().get(CONTENT_RANGE).and_then(|v| v.to_str().ok());
    let rest = have > 0 && status == StatusCode::PARTIAL_CONTENT && range.is_some_and(|r| r.starts_with(&format!("bytes {}-", have)));
    if status == StatusCode::RANGE_NOT_SATISFIABLE || (status == StatusCode::PARTIAL_CONTENT && !rest) {
        // What is there is no part of what the server has.
        let _ = std::fs::remove_file(to);
        bail!("the server answered {} when asked for the rest from byte {}", status, have);
    }
    let mut resp = resp.error_for_status()?;
    *went_on = rest;
    let (mut hash, mut len) = (Md5::new(), 0u64);
    let mut file = if rest {
        let part = to.to_path_buf();
        (hash, len) = tokio::task::spawn_blocking(move || -> std::io::Result<(Md5, u64)> {
            let mut hash = Md5::new();
            let len = std::io::copy(&mut std::fs::File::open(&part)?, &mut hash)?;
            Ok((hash, len))
        })
        .await??;
        tokio::fs::OpenOptions::new().append(true).open(to).await?
    } else {
        // The whole of it (a server that knows nothing of parts answers
        // with that whatever it was asked): begun anew.
        tokio::fs::File::create(to).await?
    };
    got.store(len, Ordering::Relaxed);
    let arrived: Result<()> = async {
        while let Some(piece) = resp.chunk().await? {
            len += piece.len() as u64;
            if len > size {
                // More than there should be: found out below.
                break;
            }
            hash.update(&piece);
            file.write_all(&piece).await?;
            got.store(len, Ordering::Relaxed);
            // The wait is between two pieces, where the timeout for the
            // next is not running.
            tuning.take(piece.len()).await;
        }
        Ok(())
    }
    .await;
    // What has arrived is in the file before anything else is decided:
    // after a dropped connection it is what the next attempt goes on from.
    let flushed = file.flush().await;
    drop(file);
    arrived?;
    flushed?;
    let sum: String = hash.finalize().iter().map(|b| format!("{:02x}", b)).collect();
    if len != size || sum != md5 {
        let _ = std::fs::remove_file(to);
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
    let usage = crate::cli::usage("channel-sdk");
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
        // No task, and no speed limit of the settings: nothing to keep to.
        let download = Download { cancel: &CancellationToken::new(), progress: &ScanProgress::default(), tuning: &Tuning::new(1, false, 0) };
        ensure(&api, source, &game.id, &dir, fresh, download).await?;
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
    const ARCHIVE: &str = "channel-sdk.zip";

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

    /// What a server answers a request for the archive with.
    #[derive(Clone, Copy)]
    enum Reply {
        /// The whole of it, cut off after so many bytes.
        Whole(usize),
        /// The rest of it from where the request says, cut off likewise.
        Rest(usize),
        Status(u16),
    }
    const ALL: usize = usize::MAX;

    /// A server on this computer that has `body` and answers one
    /// connection after another as `script` says. Returns its address and,
    /// once the script is through, the byte each request asked to go on from.
    fn server(body: Vec<u8>, script: Vec<Reply>) -> (String, std::thread::JoinHandle<Vec<Option<usize>>>) {
        use std::io::Read;
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/channel-sdk.zip", listener.local_addr().unwrap());
        let serving = std::thread::spawn(move || {
            let mut asked = Vec::new();
            for reply in script {
                let (mut conn, _) = listener.accept().unwrap();
                let mut head = Vec::new();
                while !head.ends_with(b"\r\n\r\n") {
                    let mut byte = [0u8];
                    conn.read_exact(&mut byte).unwrap();
                    head.push(byte[0]);
                }
                let head = String::from_utf8_lossy(&head).to_ascii_lowercase();
                let from = head.lines().find_map(|l| l.strip_prefix("range: bytes=")?.strip_suffix('-')?.parse::<usize>().ok());
                asked.push(from);
                let (status, range, data) = match reply {
                    Reply::Whole(cut) => ("200 OK", String::new(), &body[..cut.min(body.len())]),
                    Reply::Rest(cut) => {
                        let from = from.expect("asked for the rest");
                        let range = format!("Content-Range: bytes {}-{}/{}\r\n", from, body.len() - 1, body.len());
                        ("206 Partial Content", range, &body[from..][..cut.min(body.len() - from)])
                    }
                    Reply::Status(416) => ("416 Range Not Satisfiable", String::new(), &body[..0]),
                    Reply::Status(_) => ("503 Service Unavailable", String::new(), &body[..0]),
                };
                // The length is that of all there should be: a connection
                // cut before it is a connection that dropped.
                let length = match reply {
                    Reply::Whole(_) => body.len(),
                    Reply::Rest(_) => body.len() - from.unwrap(),
                    Reply::Status(_) => 0,
                };
                let head = format!("HTTP/1.1 {}\r\n{}Content-Length: {}\r\nConnection: close\r\n\r\n", status, range, length);
                conn.write_all(head.as_bytes()).unwrap();
                conn.write_all(data).unwrap();
            }
            asked
        });
        (url, serving)
    }

    /// `fetch` as it is without a speed limit.
    async fn fetch(http: &reqwest::Client, url: &str, to: &Path, size: u64, md5: &str, got: &AtomicU64) -> Result<()> {
        super::fetch(http, url, to, size, md5, got, &Tuning::new(1, false, 0)).await
    }

    #[test]
    fn the_archive_arrives_no_faster_than_the_speed_limit_allows() {
        let (body, md5, dir, _) = to_fetch("limited");
        let to = dir.join(ARCHIVE);
        // By the clock on the wall: the limit is reckoned by it.
        let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        let (url, serving) = server(body.clone(), vec![Reply::Whole(ALL)]);
        // 300 KB at 400 KB a second, of which the limit lets a quarter of a
        // second's worth through at once: half a second at the least.
        let tuning = Tuning::new(1, false, 400_000);
        let got = AtomicU64::new(0);
        let began = std::time::Instant::now();
        rt.block_on(super::fetch(&reqwest::Client::new(), &url, &to, body.len() as u64, &md5, &got, &tuning)).unwrap();
        let took = began.elapsed();
        assert_eq!(serving.join().unwrap(), [None]);
        assert!(std::fs::read(&to).unwrap() == body);
        assert!(took >= Duration::from_millis(450), "300 KB under a limit of 400 KB/s took {:?}", took);
        // The limit is taken away, as when the game that was played exits:
        // the same archive is not kept waiting.
        tuning.speed_limit.store(0, Ordering::Relaxed);
        let (url, serving) = server(body.clone(), vec![Reply::Whole(ALL)]);
        let began = std::time::Instant::now();
        rt.block_on(super::fetch(&reqwest::Client::new(), &url, &to, body.len() as u64, &md5, &got, &tuning)).unwrap();
        assert_eq!(serving.join().unwrap(), [None]);
        assert!(began.elapsed() < took, "{:?} without the limit, {:?} with it", began.elapsed(), took);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// An archive of 300 KB to download into a folder of its own, with its
    /// checksum, and a clock that does not wait between the attempts.
    fn to_fetch(name: &str) -> (Vec<u8>, String, PathBuf, tokio::runtime::Runtime) {
        let body: Vec<u8> = (0..300_000u32).map(|i| (i * 7 + i / 251) as u8).collect();
        let md5: String = Md5::digest(&body).iter().map(|b| format!("{:02x}", b)).collect();
        let dir = std::env::temp_dir().join(format!("hoyomi-sdk-{}-{}", name, std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let rt = tokio::runtime::Builder::new_current_thread().enable_all().start_paused(true).build().unwrap();
        (body, md5, dir, rt)
    }

    #[test]
    fn a_download_that_is_cut_off_goes_on_from_where_it_was() {
        let (body, md5, dir, rt) = to_fetch("resume");
        let to = dir.join(ARCHIVE);
        let (url, serving) = server(body.clone(), vec![Reply::Whole(100_000), Reply::Rest(50_000), Reply::Rest(ALL)]);
        let got = AtomicU64::new(0);
        rt.block_on(fetch(&reqwest::Client::new(), &url, &to, body.len() as u64, &md5, &got)).unwrap();
        assert_eq!(serving.join().unwrap(), [None, Some(100_000), Some(150_000)], "each attempt asks for what is missing");
        assert!(std::fs::read(&to).unwrap() == body);
        assert_eq!(got.load(Ordering::Relaxed), body.len() as u64);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_server_that_knows_nothing_of_parts_is_downloaded_from_anew() {
        let (body, md5, dir, rt) = to_fetch("whole");
        let to = dir.join(ARCHIVE);
        let (url, serving) = server(body.clone(), vec![Reply::Whole(100_000), Reply::Whole(ALL)]);
        let got = AtomicU64::new(0);
        rt.block_on(fetch(&reqwest::Client::new(), &url, &to, body.len() as u64, &md5, &got)).unwrap();
        assert_eq!(serving.join().unwrap(), [None, Some(100_000)]);
        assert!(std::fs::read(&to).unwrap() == body, "the whole of it, once, not after what was there");
        assert_eq!(got.load(Ordering::Relaxed), body.len() as u64);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_part_that_is_not_of_the_archive_is_not_built_on_twice() {
        let (body, md5, dir, rt) = to_fetch("wrong-part");
        let to = dir.join(ARCHIVE);
        let got = AtomicU64::new(0);
        // Left by who knows what: the rest is put after it, the checksum
        // says no, and the next attempt begins with nothing.
        std::fs::write(&to, vec![1u8; 1000]).unwrap();
        let (url, serving) = server(body.clone(), vec![Reply::Rest(ALL), Reply::Whole(ALL)]);
        rt.block_on(fetch(&reqwest::Client::new(), &url, &to, body.len() as u64, &md5, &got)).unwrap();
        assert_eq!(serving.join().unwrap(), [Some(1000), None]);
        assert!(std::fs::read(&to).unwrap() == body);
        // Likewise where the server says there is no such rest.
        std::fs::write(&to, vec![1u8; 1000]).unwrap();
        let (url, serving) = server(body.clone(), vec![Reply::Status(416), Reply::Whole(ALL)]);
        rt.block_on(fetch(&reqwest::Client::new(), &url, &to, body.len() as u64, &md5, &got)).unwrap();
        assert_eq!(serving.join().unwrap(), [Some(1000), None]);
        assert!(std::fs::read(&to).unwrap() == body);
        // And an archive that is not the one named is not kept at all.
        let (url, serving) = server(body.clone(), vec![Reply::Whole(ALL); IDLE_ATTEMPTS as usize]);
        std::fs::remove_file(&to).unwrap();
        let other = "0".repeat(32);
        assert!(rt.block_on(fetch(&reqwest::Client::new(), &url, &to, body.len() as u64, &other, &got)).is_err());
        assert_eq!(serving.join().unwrap(), [None; IDLE_ATTEMPTS as usize]);
        assert!(!to.exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn attempts_that_bring_nothing_are_given_up_after_a_few() {
        let (body, md5, dir, rt) = to_fetch("given-up");
        let to = dir.join(ARCHIVE);
        let got = AtomicU64::new(0);
        // Two that get somewhere, then a server that has had enough: the
        // count of those that brought nothing begins after the last that did.
        let mut script = vec![Reply::Whole(100_000), Reply::Status(503), Reply::Rest(50_000)];
        script.extend([Reply::Status(503); IDLE_ATTEMPTS as usize]);
        let (url, serving) = server(body.clone(), script);
        let failed = rt.block_on(fetch(&reqwest::Client::new(), &url, &to, body.len() as u64, &md5, &got)).unwrap_err();
        assert!(format!("{:#}", failed).starts_with("the component could not be downloaded: "), "{:#}", failed);
        let asked = serving.join().unwrap();
        assert_eq!(asked[..3], [None, Some(100_000), Some(100_000)]);
        assert!(asked[3..].iter().all(|from| *from == Some(150_000)), "what had arrived was kept to the last: {:?}", asked);
        assert!(!to.exists(), "and goes when it is given up");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn only_what_an_attempt_adds_counts_as_brought() {
        // Put after what was there: brought, where there is more of it now.
        assert!(brought(100, 150, 100, true) && !brought(100, 100, 100, true));
        // Also below what there once was (that was thrown away since).
        assert!(brought(50, 100, 200, true));
        // Begun anew over what was there: thrown away, however far it got.
        assert!(!brought(100, 150, 100, false) && !brought(100, 50, 100, false));
        // Begun with nothing: brought where no attempt had got as far.
        assert!(brought(0, 100, 0, false) && !brought(0, 100, 150, false) && !brought(0, 0, 0, false));
    }

    #[test]
    fn a_server_that_knows_nothing_of_parts_is_not_downloaded_from_over_and_over() {
        let (body, md5, dir, rt) = to_fetch("whole-again");
        let to = dir.join(ARCHIVE);
        let got = AtomicU64::new(0);
        // The line drops each time, a little later than the time before:
        // every attempt but the first throws away what the last one left.
        let mut script = vec![Reply::Whole(100_000)];
        script.extend((0..IDLE_ATTEMPTS as usize).map(|i| Reply::Whole(150_000 + i * 10_000)));
        // One answer more than is to be asked for, and that one in full.
        script.push(Reply::Whole(ALL));
        let (url, serving) = server(body.clone(), script);
        let http = reqwest::Client::new();
        assert!(rt.block_on(fetch(&http, &url, &to, body.len() as u64, &md5, &got)).is_err(), "given up before the answer in full");
        assert!(!to.exists());
        // That answer is fetched here, for the server to come to its end.
        assert!(rt.block_on(async { http.get(&url).send().await?.bytes().await }).unwrap() == body);
        let asked = serving.join().unwrap();
        assert_eq!(asked.len(), 2 + IDLE_ATTEMPTS as usize);
        assert_eq!(asked[..3], [None, Some(100_000), Some(150_000)]);
        assert_eq!(asked.last(), Some(&None), "the last one was asked for here, not by an attempt");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn going_on_counts_below_what_there_once_was() {
        let (body, md5, dir, rt) = to_fetch("below");
        let to = dir.join(ARCHIVE);
        let got = AtomicU64::new(0);
        // Two thirds of something else lie there. The rest is put after
        // them and the checksum says no; the next attempt begins with
        // nothing and is cut off below where that was; the one after it
        // goes on from there, and that is not an attempt that brought
        // nothing: the server may fail four times more before the rest.
        std::fs::write(&to, vec![1u8; 200_000]).unwrap();
        let mut script = vec![Reply::Rest(ALL), Reply::Whole(50_000), Reply::Rest(50_000)];
        script.extend([Reply::Status(503); IDLE_ATTEMPTS as usize - 1]);
        script.push(Reply::Rest(ALL));
        let (url, serving) = server(body.clone(), script);
        rt.block_on(fetch(&reqwest::Client::new(), &url, &to, body.len() as u64, &md5, &got)).unwrap();
        let asked = serving.join().unwrap();
        assert_eq!(asked[..3], [Some(200_000), None, Some(50_000)]);
        assert!(asked[3..].iter().all(|from| *from == Some(100_000)), "{:?}", asked);
        assert!(std::fs::read(&to).unwrap() == body);
        let _ = std::fs::remove_dir_all(&dir);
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

    #[test]
    fn the_component_is_on_record_only_once_it_is_on_the_disk() {
        let dir = std::env::temp_dir().join(format!("hoyomi-sdk-sync-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join(META_DIR)).unwrap();
        let from = dir.join(META_DIR).join(ARCHIVE);
        std::fs::write(&from, archive(&[("sdk/a.dll", b"one"), ("b.dll", b"two")])).unwrap();
        std::fs::write(dir.join("old.dll"), b"of the version before").unwrap();
        let last = Record { version: "1".into(), md5: "before".into(), files: vec!["old.dll".into()] };
        let put = |see_to: &dyn Fn(&[&Path]) -> Option<String>| put_in(&dir, &from, "2".into(), "now".into(), Some(last.clone()), see_to);

        // The disk will not have it: ended as a download is that a drive
        // went from under, with a record that names no archive.
        let lost = put(&|_| Some("cannot put it on the disk: gone".into())).unwrap_err();
        assert!(crate::failure::is_lost_write(&lost), "{:#}", lost);
        assert!(!present(&dir) && dir.join("old.dll").exists());
        assert_eq!(Record::load(&dir).unwrap().files, ["sdk/a.dll", "b.dll", "old.dll"], "an uninstall knows of all of them");

        let seen = std::cell::RefCell::new(Vec::new());
        put(&|paths| {
            assert!(!present(&dir), "not on record yet");
            seen.borrow_mut().extend(paths.iter().map(|path| std::fs::read(path).unwrap()));
            crate::sophon::engine::sync_files(paths)
        })
        .unwrap();
        assert_eq!(seen.into_inner(), [b"one", b"two"]);
        assert!(present(&dir) && !dir.join("old.dll").exists());
        assert_eq!(Record::load(&dir).unwrap().md5, "now");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
