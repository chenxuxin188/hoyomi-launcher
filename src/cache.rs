//! What is fetched only to be shown, kept on the disk so that it is fetched
//! once: the pictures and the wallpaper videos, each in a folder of its own
//! under the name its address gives it. All of it can be had again, so
//! nothing here is waited for to be on the disk, and what fails is left
//! undone.

use crate::util::cache_dir;
use anyhow::{anyhow, bail, Result};
use md5::{Digest, Md5};
use reqwest::{header, StatusCode};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};
use tokio::io::{AsyncSeekExt, AsyncWriteExt};
use tokio_util::sync::CancellationToken;

/// The folder of the pictures.
pub const PICTURES: &str = "img";
/// The folder of the wallpaper videos.
pub const VIDEOS: &str = "video";
/// The folder of what the servers answered (see `app::catalog`).
const ANSWERS: &str = "api";

/// What nobody has looked at for this long is deleted.
const KEEP: Duration = Duration::from_secs(30 * 24 * 3600);
/// And what is no file yet, but a part of one that nobody has come back for
/// (see `download`), after this long.
const KEEP_PART: Duration = Duration::from_secs(7 * 24 * 3600);

/// Where what is at `url` is kept in `folder`. `extension` with its dot,
/// where the file has to have one.
pub fn path_of(folder: &str, url: &str, extension: &str) -> PathBuf {
    let d = Md5::digest(url.as_bytes());
    let name: String = d.iter().map(|b| format!("{:02x}", b)).collect();
    cache_dir().join(folder).join(name + extension)
}

/// Mark a cached file as used, for `prune`. At most once a day: this is
/// a write to the disk for something that was only read.
pub fn touch(path: &Path) {
    let age = std::fs::metadata(path).and_then(|m| m.modified()).ok().and_then(|t| t.elapsed().ok());
    if age.is_some_and(|age| age > Duration::from_secs(24 * 3600)) {
        if let Ok(f) = std::fs::File::options().write(true).open(path) {
            let _ = f.set_modified(SystemTime::now());
        }
    }
}

/// Puts `bytes` in the cache at `path`, whole: whoever reads it at the same
/// moment must not find half of it.
pub fn store(path: &Path, bytes: &[u8]) {
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let _ = crate::util::write_temp_then_rename(path, bytes);
}

/// Delete what has been in the cache unused for long. Images come and go
/// with every version of every game, and nothing else ever removes them.
pub fn prune() {
    for folder in [PICTURES, ANSWERS, VIDEOS] {
        prune_dir(&cache_dir().join(folder));
    }
}

/// `prune` for one folder. Returns how many files went.
pub fn prune_dir(dir: &Path) -> usize {
    let mut removed = 0;
    for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let unfinished = entry.path().extension().is_some_and(|e| e == PART || e == ORIGIN || e == "tmp");
        let keep = if unfinished { KEEP_PART } else { KEEP };
        let unused = entry
            .metadata()
            .ok()
            .filter(|m| m.is_file())
            .and_then(|m| m.modified().ok())
            .and_then(|t| t.elapsed().ok())
            .is_some_and(|age| age > keep);
        if unused && std::fs::remove_file(entry.path()).is_ok() {
            removed += 1;
        }
    }
    removed
}

/// Delete the pictures and the videos, as the button in the settings does.
/// A video that is playing is in use and stays.
pub fn clear() {
    clear_in(&cache_dir());
}

fn clear_in(cache: &Path) {
    for folder in [PICTURES, VIDEOS] {
        for file in std::fs::read_dir(cache.join(folder)).into_iter().flatten().flatten() {
            let _ = std::fs::remove_file(file.path());
        }
    }
}

/// Whether `got` bytes are all of a body that was to have `all`, where the
/// server said how many. Nothing at all is never the whole of anything.
fn whole(got: u64, all: Option<u64>) -> Result<()> {
    match all {
        _ if got == 0 => bail!("the server sent an empty file"),
        Some(all) if all != got => bail!("{} bytes came of {}", got, all),
        _ => Ok(()),
    }
}

/// What is at `url`, for what is small enough to be held in memory (`most`
/// bytes): the pictures. A wallpaper is a few megabytes, and a slow line,
/// or one that a game is downloaded over at the same time, takes minutes
/// over that: it is waited for as long as it keeps coming, not only as long
/// as a small answer is.
///
/// `wanted` says whether somebody still waits for it. One nobody does is
/// fetched to its end all the same if that is soon, for the next time it is
/// asked for; those of all the games that were clicked through are not to
/// share a slow line for minutes with the one that is on show.
pub async fn held(http: &reqwest::Client, url: &str, most: usize, wanted: impl Fn() -> bool) -> Result<Vec<u8>> {
    held_for(http, url, most, wanted, Duration::from_secs(60)).await
}

/// `held`, where what nobody waits for has `soon` to arrive.
async fn held_for(http: &reqwest::Client, url: &str, most: usize, wanted: impl Fn() -> bool, soon: Duration) -> Result<Vec<u8>> {
    let given_up = async {
        tokio::time::sleep(soon).await;
        while wanted() {
            tokio::time::sleep(Duration::from_secs(1)).await;
        }
    };
    let patience = crate::api::Patience { silence: QUIET, whole: Duration::from_secs(15 * 60) };
    let bytes = tokio::select! {
        bytes = crate::api::large(http, url, most, patience) => bytes?,
        () = given_up => bail!("no longer wanted"),
    };
    // Cut short of the length the server gave, it did not get here.
    whole(bytes.len() as u64, None)?;
    Ok(bytes)
}

/// Whether the file at `path` is what the server has at `url`, where the
/// address says what that is: HoYoverse names what it puts up by the MD5 of
/// it, `<32 digits>_<a number>.webm`. `None` where the address says nothing
/// of the kind, or the file cannot be read. Reads the whole file.
pub fn as_named(url: &str, path: &Path) -> Option<bool> {
    let name = url.split(['?', '#']).next()?.rsplit('/').next()?;
    let named = crate::util::hex_to_md5(name.split(['_', '.']).next()?)?;
    let mut file = std::fs::File::open(path).ok()?;
    let (mut md5, mut block) = (Md5::new(), vec![0u8; 1 << 16]);
    loop {
        match file.read(&mut block).ok()? {
            0 => return Some(md5.finalize()[..] == named),
            n => md5.update(&block[..n]),
        }
    }
}

/// What there is of a file that is being fetched has this for its
/// extension, in place of the one it gets once it is whole.
const PART: &str = "part";
/// And this one what is known of the file it is a part of: see `Origin`.
const ORIGIN: &str = "from";

/// Which file of the server's a part is of. The part is only gone on with
/// if the server still has that one.
#[derive(Debug, Default, PartialEq)]
struct Origin {
    /// How long all of it is, if the server said so.
    all: Option<u64>,
    /// The mark the server tells one state of the file from another by (its
    /// ETag, else the date it was changed); empty if it gave none.
    mark: String,
}

impl Origin {
    fn of(resp: &reqwest::Response) -> Self {
        let header = |name| resp.headers().get(name).and_then(|v| v.to_str().ok()).filter(|v| !v.contains('\n'));
        Self {
            all: resp.content_length(),
            mark: header(header::ETAG).or(header(header::LAST_MODIFIED)).unwrap_or_default().to_string(),
        }
    }

    /// As `text` wrote it. `None` too for one that says nothing the file
    /// could be known by again.
    fn read(text: &str) -> Option<Self> {
        let (all, mark) = text.split_once('\n')?;
        let origin = Self { all: all.parse().ok(), mark: mark.to_string() };
        (origin != Self::default()).then_some(origin)
    }

    fn text(&self) -> String {
        format!("{}\n{}", self.all.map(|n| n.to_string()).unwrap_or_default(), self.mark)
    }

    /// Whether `resp` is the rest of this same file from byte `have` on.
    fn goes_on(&self, resp: &reqwest::Response, have: u64) -> bool {
        // "bytes 1000-4999/5000", or an asterisk for a length not known.
        let range = resp.headers().get(header::CONTENT_RANGE).and_then(|v| v.to_str().ok());
        let Some((from, all)) = range.and_then(|r| r.strip_prefix("bytes ")).and_then(|r| r.split_once('/')) else { return false };
        let from = from.split('-').next().and_then(|from| from.parse().ok());
        let all: Option<u64> = all.parse().ok();
        let mark = Self::of(resp).mark;
        from == Some(have)
            && self.all.is_none_or(|was| all.is_none_or(|all| all == was))
            && (mark.is_empty() || self.mark.is_empty() || mark == self.mark)
            // One of the two has to have told them apart.
            && (!mark.is_empty() && !self.mark.is_empty() || self.all.is_some() && all.is_some())
    }
}

/// How a download ended that left something behind.
enum End {
    /// All of it is there; `continued` if some of it was from before.
    Whole { continued: bool },
    /// It stopped on the way: nobody waits for it any more, or the network
    /// or the server did not go on. What came is good, and gone on from the
    /// next time.
    Short(anyhow::Error),
}

/// Fetches `url` into the file `to`, for what is too large to be held in
/// memory. It is there once it is whole, and never before.
///
/// Until then it is a part beside it, and that is kept when the download
/// stops, be it that `gone` says that nobody waits for it any more or that
/// the connection dropped: the next one, of this run or a later one, asks
/// for the rest. What the server has by then may be another file, so the
/// rest is only taken if it is that of the same one, and everything is
/// fetched anew otherwise. A part nobody comes back for goes with `prune`.
///
/// `begins` is how such a file begins: the error page of a server that
/// sends it with "200 OK" is not kept as the file. Nor is anything longer
/// than `most`.
pub async fn download(http: &reqwest::Client, url: &str, to: &Path, begins: &[u8], most: u64, gone: &CancellationToken) -> Result<()> {
    let (part, note) = (to.with_extension(PART), to.with_extension(ORIGIN));
    let discard = || [&part, &note].map(|path| drop(std::fs::remove_file(path)));
    // At most twice: what was fetched anew is not doubted.
    let mut anew = false;
    loop {
        let (file, origin, have) = {
            let (part, note) = (part.clone(), note.clone());
            tokio::task::spawn_blocking(move || open_part(&part, &note, most)).await??
        };
        let mut file = tokio::fs::File::from_std(file);
        let have = if anew { 0 } else { have };
        let ended = fill(http, url, &mut file, &note, origin, have, begins, most, gone).await;
        // The last of it may still be on its way to the disk, and the next
        // download of the same file is to find it closed.
        let flushed = file.flush().await;
        drop(file.into_std().await);
        let continued = match ended.and_then(|end| flushed.map(|()| end).map_err(Into::into)) {
            Ok(End::Whole { continued }) => continued,
            Ok(End::Short(e)) => {
                if std::fs::metadata(&part).is_ok_and(|m| m.len() == 0) {
                    discard();
                }
                return Err(e);
            }
            Err(e) => {
                discard();
                return Err(e);
            }
        };
        let (url, from, to) = (url.to_string(), part.clone(), to.to_path_buf());
        let placed = tokio::task::spawn_blocking(move || -> std::io::Result<bool> {
            // Put together out of pieces, the first of which may have been
            // written just before the PC lost power.
            if continued && as_named(&url, &from) == Some(false) {
                return Ok(false);
            }
            crate::fsx::patiently("putting in place", &to, || std::fs::rename(&from, &to)).map(|()| true)
        })
        .await??;
        discard();
        if placed {
            return Ok(());
        }
        crate::note!("what was left of a download before was damaged: it is fetched anew");
        anew = true;
    }
}

/// The part at `part`, made if there is none, with what is known of the
/// file it is a part of and how much of it is there. It is open for nobody
/// else to write meanwhile: another launcher that fetches the same is told
/// that it is in use, and does without.
fn open_part(part: &Path, note: &Path, most: u64) -> std::io::Result<(std::fs::File, Origin, u64)> {
    if let Some(dir) = part.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let mut options = std::fs::File::options();
    options.write(true).create(true).truncate(false);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        const FILE_SHARE_READ: u32 = 1;
        options.share_mode(FILE_SHARE_READ);
    }
    let file = crate::fsx::patiently("opening", part, || options.open(part))?;
    let origin = std::fs::read_to_string(note).ok().and_then(|text| Origin::read(&text));
    let (Some(origin), have) = (origin, file.metadata()?.len()) else { return Ok((file, Origin::default(), 0)) };
    // Longer than it was ever to be: not what the note is about.
    let have = if have > origin.all.unwrap_or(most) { 0 } else { have };
    if have > 0 {
        // Come back for. It is only written when a download begins, and
        // would go with `prune` days before the part it is about.
        if let Ok(note) = std::fs::File::options().write(true).open(note) {
            let _ = note.set_modified(SystemTime::now());
        }
    }
    Ok((file, origin, have))
}

/// Asks for `url`, from byte `have` of the file `origin` on where that is
/// not nought. A server that has another file by now, or does not give
/// parts of one, answers with all of it.
async fn ask(http: &reqwest::Client, url: &str, origin: &Origin, have: u64, gone: &CancellationToken) -> Result<reqwest::Response> {
    // As long as it takes on a slow line, as long as it keeps coming.
    let mut request = http.get(url).timeout(Duration::from_secs(3600));
    if have > 0 {
        request = request.header(header::RANGE, format!("bytes={}-", have));
        // A weak mark is not one to ask by; it is still compared after.
        if !origin.mark.is_empty() && !origin.mark.starts_with("W/") {
            request = request.header(header::IF_RANGE, &origin.mark);
        }
    }
    tokio::select! {
        () = gone.cancelled() => bail!("no longer wanted"),
        resp = tokio::time::timeout(QUIET, request.send()) => Ok(resp??),
    }
}

/// How long a server may say nothing.
const QUIET: Duration = Duration::from_secs(20);

/// Writes to `file`, which has the first `have` bytes of `origin`, what it
/// takes to have all of it: see `download`. An error is for what is of no
/// use to a later download either.
#[allow(clippy::too_many_arguments)]
async fn fill(http: &reqwest::Client, url: &str, file: &mut tokio::fs::File, note: &Path, mut origin: Origin, mut have: u64, begins: &[u8], most: u64, gone: &CancellationToken) -> Result<End> {
    if have > 0 && origin.all == Some(have) {
        // All there but for its name.
        return Ok(End::Whole { continued: true });
    }
    let mut resp = match ask(http, url, &origin, have, gone).await {
        Ok(resp) => resp,
        Err(e) => return Ok(End::Short(e)),
    };
    let rest = resp.status() == StatusCode::PARTIAL_CONTENT;
    let past_the_end = resp.status() == StatusCode::RANGE_NOT_SATISFIABLE;
    if have > 0 && (past_the_end || rest && !origin.goes_on(&resp, have)) {
        // The rest of something else.
        have = 0;
        resp = match ask(http, url, &origin, have, gone).await {
            Ok(resp) => resp,
            Err(e) => return Ok(End::Short(e)),
        };
    } else if !rest {
        have = 0;
    }
    if resp.status() != StatusCode::OK && have == 0 {
        // Nothing has been written over: what there is, is there for the
        // day the server is well again.
        return Ok(End::Short(anyhow!("the server answered {}", resp.status())));
    }
    let continued = have > 0;
    if !continued {
        origin = Origin::of(&resp);
        if origin.all.is_some_and(|all| all > most) {
            bail!("the file is too large");
        }
        // In this order: there is never a note about another file than the
        // one the part is of.
        file.set_len(0).await?;
        tokio::fs::write(note, origin.text()).await?;
    }
    file.seek(std::io::SeekFrom::Start(have)).await?;
    let mut got = have;
    loop {
        let piece = tokio::select! {
            () = gone.cancelled() => return Ok(End::Short(anyhow!("no longer wanted"))),
            piece = tokio::time::timeout(QUIET, resp.chunk()) => piece,
        };
        let piece = match piece {
            Ok(Ok(Some(piece))) => piece,
            Ok(Ok(None)) => break,
            Ok(Err(e)) => return Ok(End::Short(e.into())),
            Err(quiet) => return Ok(End::Short(quiet.into())),
        };
        let first = piece.len().min(begins.len());
        if got == 0 && piece[..first] != begins[..first] {
            bail!("not a file of the kind that was asked for");
        }
        got += piece.len() as u64;
        if got > origin.all.unwrap_or(most) {
            bail!("more came than there was to be");
        }
        file.write_all(&piece).await?;
    }
    match whole(got, origin.all) {
        Ok(()) => Ok(End::Whole { continued }),
        // Less than the server said: there is more to ask for.
        Err(e) if got > 0 => Ok(End::Short(e)),
        Err(e) => Err(e),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A folder of a test's own, gone when the test is over.
    struct Scratch(PathBuf);

    impl Scratch {
        fn new(name: &str) -> Self {
            let dir = std::env::temp_dir().join(format!("hoyomi-cache-{}-{}", name, std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }

        fn names(&self) -> Vec<String> {
            let mut names: Vec<String> = std::fs::read_dir(&self.0).unwrap().flatten().map(|e| e.file_name().to_string_lossy().into_owned()).collect();
            names.sort();
            names
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    /// The names on the disk stay what they were: under any other, all that
    /// is in the caches of the launchers out there would be fetched again.
    #[test]
    fn a_file_is_kept_under_the_name_it_has_always_had() {
        let picture = path_of(PICTURES, "https://example.com/a.png", "");
        assert!(picture.ends_with(Path::new("cache").join("img").join("8c11d92f07c76baf29e49afd2301deb2")), "{}", picture.display());
        let video = path_of(VIDEOS, "https://example.com/a.webm", ".webm");
        assert!(video.ends_with(Path::new("cache").join("video").join("56e78546db4841bfe0b4b3cd28871f98.webm")), "{}", video.display());
    }

    #[test]
    fn only_what_is_long_unused_is_pruned() {
        let dir = Scratch::new("prune");
        std::fs::create_dir_all(dir.0.join("sub")).unwrap();
        let age = |name: &str, days: u64| {
            let path = dir.0.join(name);
            std::fs::write(&path, b"x").unwrap();
            let f = std::fs::File::options().write(true).open(&path).unwrap();
            f.set_modified(SystemTime::now() - Duration::from_secs(days * 24 * 3600)).unwrap();
        };
        age("new", 0);
        age("recent", 29);
        age("old", 31);
        age("ancient", 400);
        assert_eq!(prune_dir(&dir.0), 2);
        assert_eq!(dir.names(), ["new", "recent", "sub"]);
        // Marked as used, what was about to go stays.
        touch(&dir.0.join("recent"));
        assert!(std::fs::metadata(dir.0.join("recent")).unwrap().modified().unwrap().elapsed().unwrap_or_default() < Duration::from_secs(3600));
        // A folder that is not there is nothing to prune.
        assert_eq!(prune_dir(&dir.0.join("none")), 0);
    }

    #[test]
    fn clearing_takes_the_pictures_and_the_videos_and_nothing_else() {
        let cache = Scratch::new("clear");
        for file in ["img/one", "video/two.webm", "video/three.part", "api/games.json", "titles.json"] {
            let path = cache.0.join(file);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, b"x").unwrap();
        }
        clear_in(&cache.0);
        let there = |file: &str| cache.0.join(file).exists();
        assert!(!there("img/one") && !there("video/two.webm") && !there("video/three.part"));
        assert!(there("api/games.json") && there("titles.json"));
    }

    #[test]
    fn a_part_nobody_came_back_for_goes_sooner_than_a_file_that_was_in_use() {
        let dir = Scratch::new("prune-parts");
        for (name, days) in [("a.webm", 8), ("b.part", 8), ("b.from", 8), ("c.4711.part", 8), ("d.4711-0.tmp", 8), ("e.part", 6), ("e.from", 6)] {
            std::fs::write(dir.0.join(name), b"x").unwrap();
            let f = std::fs::File::options().write(true).open(dir.0.join(name)).unwrap();
            f.set_modified(SystemTime::now() - Duration::from_secs(days * 24 * 3600)).unwrap();
        }
        assert_eq!(prune_dir(&dir.0), 4);
        assert_eq!(dir.names(), ["a.webm", "e.from", "e.part"]);
    }

    #[test]
    fn nothing_and_less_than_there_is_are_not_the_whole_of_a_file() {
        assert!(whole(5, Some(5)).is_ok() && whole(5, None).is_ok());
        for (got, all) in [(0, None), (0, Some(0)), (0, Some(5)), (4, Some(5)), (6, Some(5))] {
            assert!(whole(got, all).is_err(), "{} of {:?}", got, all);
        }
    }

    /// A server on this computer that sends `body` in ten pieces, one every
    /// 100 ms, to one request.
    fn slow_server(body: &[u8]) -> (String, std::thread::JoinHandle<()>) {
        use std::io::Write;
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/picture.webp", listener.local_addr().unwrap());
        let body = body.to_vec();
        let serving = std::thread::spawn(move || {
            let (mut conn, _) = listener.accept().unwrap();
            request(&mut conn);
            let _ = conn.write_all(format!("HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Length: {}\r\n\r\n", body.len()).as_bytes());
            for piece in body.chunks(body.len().div_ceil(10).max(1)) {
                std::thread::sleep(Duration::from_millis(100));
                // The client hangs up on what it does not want.
                if conn.write_all(piece).is_err() {
                    return;
                }
            }
        });
        (url, serving)
    }

    #[test]
    fn a_picture_is_waited_for_as_long_as_it_keeps_coming() {
        let body = video(1);
        // A client as the launcher's is, that gives a small answer less
        // time than this one takes.
        let http = reqwest::Client::builder().timeout(Duration::from_millis(300)).no_proxy().build().unwrap();
        let soon = Duration::from_millis(200);
        let (url, serving) = slow_server(&body);
        assert!(run(held_for(&http, &url, MOST as usize, || true, soon)).unwrap() == body);
        serving.join().unwrap();
        // One nobody waits for any more is not, but for a little.
        let (url, serving) = slow_server(&body);
        let gone = run(held_for(&http, &url, MOST as usize, || false, soon)).unwrap_err();
        assert_eq!(gone.to_string(), "no longer wanted");
        serving.join().unwrap();
        let (url, serving) = slow_server(&body);
        assert!(run(held(&http, &url, MOST as usize, || false)).unwrap() == body);
        serving.join().unwrap();
        // Nothing at all is no picture.
        let (url, serving) = slow_server(b"");
        assert!(run(held(&http, &url, MOST as usize, || true)).is_err());
        serving.join().unwrap();
    }

    // ------------------------------------------------- a download gone on with

    /// How the files of these tests begin.
    const BEGINS: &[u8] = b"VID!";
    const MOST: u64 = 1 << 20;

    /// 300 KB that begin that way and repeat nowhere a mistake could hide.
    fn video(seed: u32) -> Vec<u8> {
        let mut x = seed;
        let noise = (0..75_000).flat_map(|_| {
            x = x.wrapping_mul(1664525).wrapping_add(1013904223);
            x.to_le_bytes()
        });
        BEGINS.iter().copied().chain(noise).collect()
    }

    /// One answer of the server: its head, without the empty line, and what
    /// it sends of the body before it closes the connection.
    struct Reply(String, Vec<u8>);

    /// All of `body`, cut off after `cut` bytes.
    fn all(body: &[u8], mark: &str, cut: usize) -> Reply {
        let head = format!("200 OK\r\n{}Content-Length: {}", etag(mark), body.len());
        Reply(head, body[..cut.min(body.len())].to_vec())
    }

    /// `body` from byte `from` on, cut off after `cut` bytes.
    fn rest(body: &[u8], mark: &str, from: usize, cut: usize) -> Reply {
        let left = &body[from..];
        let head = format!(
            "206 Partial Content\r\n{}Content-Range: bytes {}-{}/{}\r\nContent-Length: {}",
            etag(mark),
            from,
            body.len() - 1,
            body.len(),
            left.len()
        );
        Reply(head, left[..cut.min(left.len())].to_vec())
    }

    fn etag(mark: &str) -> String {
        if mark.is_empty() { String::new() } else { format!("ETag: {}\r\n", mark) }
    }

    fn refusal(status: &str) -> Reply {
        Reply(format!("{}\r\nContent-Length: 0", status), Vec::new())
    }

    /// The head of the request that comes over `conn`.
    fn request(conn: &mut std::net::TcpStream) -> String {
        let mut head = Vec::new();
        while !head.ends_with(b"\r\n\r\n") {
            let mut byte = [0u8];
            conn.read_exact(&mut byte).unwrap();
            head.push(byte[0]);
        }
        String::from_utf8_lossy(&head).to_ascii_lowercase()
    }

    type Asked = (Option<usize>, Option<String>);

    /// A server on this computer that gives `replies` to one request after
    /// the other. Its address, and in the end what each request asked for:
    /// from which byte on, and only if the file is still which.
    fn server(replies: Vec<Reply>) -> (String, std::thread::JoinHandle<Vec<Asked>>) {
        use std::io::Write;
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/wallpaper.webm", listener.local_addr().unwrap());
        let serving = std::thread::spawn(move || {
            let mut asked = Vec::new();
            for Reply(head, body) in replies {
                let (mut conn, _) = listener.accept().unwrap();
                let request = request(&mut conn);
                let of = |name: &str| request.lines().find_map(|l| Some(l.strip_prefix(name)?.to_string()));
                asked.push((of("range: bytes=").and_then(|r| r.strip_suffix('-')?.parse().ok()), of("if-range: ")));
                // The client hangs up on what it does not want.
                let _ = conn.write_all(format!("HTTP/1.1 {}\r\nConnection: close\r\n\r\n", head).as_bytes());
                let _ = conn.write_all(&body);
            }
            asked
        });
        (url, serving)
    }

    fn run<T>(work: impl std::future::Future<Output = T>) -> T {
        tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap().block_on(work)
    }

    /// Downloads as often as there are to be `tries`, from a server that
    /// answers with `replies`. What became of each, and what was asked for.
    fn downloads(dir: &Scratch, tries: usize, replies: Vec<Reply>) -> (Vec<Result<()>>, Vec<Asked>) {
        let (url, serving) = server(replies);
        let to = dir.0.join("one.webm");
        let ended = (0..tries).map(|_| run(download(&reqwest::Client::new(), &url, &to, BEGINS, MOST, &CancellationToken::new()))).collect();
        (ended, serving.join().unwrap())
    }

    const ONE: &str = "\"one\"";
    const TWO: &str = "\"two\"";
    const ALL: usize = usize::MAX;

    #[test]
    fn a_download_that_was_cut_off_goes_on_where_it_stopped() {
        let dir = Scratch::new("go-on");
        let body = video(1);
        // Twice cut off, the second time in the rest.
        let (ended, asked) = downloads(&dir, 3, vec![all(&body, ONE, 100_000), rest(&body, ONE, 100_000, 50_000), rest(&body, ONE, 150_000, ALL)]);
        assert!(ended[0].is_err() && ended[1].is_err() && ended[2].is_ok(), "{:?}", ended);
        assert_eq!(asked, [(None, None), (Some(100_000), Some(ONE.into())), (Some(150_000), Some(ONE.into()))]);
        assert!(std::fs::read(dir.0.join("one.webm")).unwrap() == body);
        assert_eq!(dir.names(), ["one.webm"], "and nothing beside it");
    }

    #[test]
    fn what_is_known_of_a_part_is_kept_as_long_as_the_part() {
        // Begun eight days ago, gone on with now, and cut off again.
        let dir = Scratch::new("note-kept");
        let body = video(1);
        let (ended, _) = downloads(&dir, 1, vec![all(&body, ONE, 100_000)]);
        assert!(ended[0].is_err());
        let note = std::fs::File::options().write(true).open(dir.0.join("one.from")).unwrap();
        note.set_modified(SystemTime::now() - Duration::from_secs(8 * 24 * 3600)).unwrap();
        drop(note);
        let (ended, _) = downloads(&dir, 1, vec![rest(&body, ONE, 100_000, 50_000)]);
        assert!(ended[0].is_err());
        assert_eq!(prune_dir(&dir.0), 0);
        let (ended, asked) = downloads(&dir, 1, vec![rest(&body, ONE, 150_000, ALL)]);
        assert!(ended[0].is_ok(), "{:?}", ended);
        assert_eq!(asked[0].0, Some(150_000));
    }

    #[test]
    fn a_download_nobody_waits_for_stops_and_is_kept() {
        use std::io::Write;
        let dir = Scratch::new("gone");
        let body = video(1);
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/wallpaper.webm", listener.local_addr().unwrap());
        let (to, part) = (dir.0.join("one.webm"), dir.0.join("one.part"));
        let gone = CancellationToken::new();
        // A server that says nothing more after the first half, on a
        // connection that stays open.
        let (over, wait) = std::sync::mpsc::channel::<()>();
        let (half, cancel, fetched) = (body[..150_000].to_vec(), gone.clone(), part.clone());
        let serving = std::thread::spawn(move || {
            let (mut conn, _) = listener.accept().unwrap();
            request(&mut conn);
            conn.write_all(b"HTTP/1.1 200 OK\r\nETag: \"one\"\r\nContent-Length: 300004\r\n\r\n").unwrap();
            conn.write_all(&half).unwrap();
            let began = std::time::Instant::now();
            while std::fs::metadata(&fetched).map_or(0, |m| m.len()) < 150_000 && began.elapsed() < QUIET {
                std::thread::sleep(Duration::from_millis(5));
            }
            cancel.cancel();
            let _ = wait.recv();
        });
        let began = std::time::Instant::now();
        assert!(run(download(&reqwest::Client::new(), &url, &to, BEGINS, MOST, &gone)).is_err());
        assert!(began.elapsed() < QUIET / 2, "it stops at once, not when the server next says something");
        over.send(()).unwrap();
        serving.join().unwrap();
        assert_eq!(dir.names(), ["one.from", "one.part"]);
        assert!(std::fs::read(&part).unwrap() == body[..150_000]);
        // Closed: the next to come can go on at once.
        let (ended, asked) = downloads(&dir, 1, vec![rest(&body, ONE, 150_000, ALL)]);
        assert!(ended[0].is_ok(), "{:?}", ended);
        assert_eq!(asked[0].0, Some(150_000));
        assert!(std::fs::read(&to).unwrap() == body);
    }

    #[test]
    fn another_file_on_the_server_is_fetched_from_its_beginning() {
        let (old, new) = (video(1), video(2));
        // It answers with all of the new one, as it should when asked for
        // the rest of the old; as does one that knows no parts.
        let dir = Scratch::new("other-200");
        let (ended, asked) = downloads(&dir, 2, vec![all(&old, ONE, 100_000), all(&new, TWO, ALL)]);
        assert!(ended[1].is_ok(), "{:?}", ended);
        assert_eq!(asked[1], (Some(100_000), Some(ONE.into())));
        assert!(std::fs::read(dir.0.join("one.webm")).unwrap() == new);

        // It gives the rest of the new one all the same, says that there is
        // no such rest, or gives another part than it was asked for.
        let short = new[..200_000].to_vec();
        for (name, wrong) in [
            ("mark", rest(&new, TWO, 100_000, ALL)),
            ("length", rest(&short, "", 100_000, ALL)),
            ("place", rest(&old, ONE, 50_000, ALL)),
            ("range", refusal("416 Range Not Satisfiable")),
        ] {
            let dir = Scratch::new(name);
            let (ended, asked) = downloads(&dir, 2, vec![all(&old, ONE, 100_000), wrong, all(&new, TWO, ALL)]);
            assert!(ended[1].is_ok(), "{}: {:?}", name, ended);
            assert_eq!(asked[2], (None, None), "{}", name);
            assert!(std::fs::read(dir.0.join("one.webm")).unwrap() == new, "{}", name);
            assert_eq!(dir.names(), ["one.webm"], "{}", name);
        }
    }

    #[test]
    fn a_part_is_told_by_its_length_where_the_server_gives_no_mark() {
        let dir = Scratch::new("no-mark");
        let body = video(1);
        let (ended, asked) = downloads(&dir, 2, vec![all(&body, "", 100_000), rest(&body, "", 100_000, ALL)]);
        assert!(ended[1].is_ok(), "{:?}", ended);
        assert_eq!(asked[1], (Some(100_000), None));
        assert!(std::fs::read(dir.0.join("one.webm")).unwrap() == body);
        // Neither mark nor length: nothing to know it by, all is fetched.
        let dir = Scratch::new("no-mark-no-length");
        std::fs::write(dir.0.join("one.part"), &body[..100_000]).unwrap();
        std::fs::write(dir.0.join("one.from"), Origin::default().text()).unwrap();
        let (ended, asked) = downloads(&dir, 1, vec![Reply("200 OK".into(), body.clone())]);
        assert!(ended[0].is_ok(), "{:?}", ended);
        assert_eq!(asked[0], (None, None));
        assert!(std::fs::read(dir.0.join("one.webm")).unwrap() == body);
    }

    #[test]
    fn a_server_that_is_not_well_costs_nothing_of_what_was_fetched() {
        let dir = Scratch::new("unwell");
        let body = video(1);
        let (ended, asked) = downloads(&dir, 3, vec![all(&body, ONE, 100_000), refusal("503 Service Unavailable"), rest(&body, ONE, 100_000, ALL)]);
        assert!(ended[1].is_err() && ended[2].is_ok(), "{:?}", ended);
        assert_eq!(asked[2].0, Some(100_000));
        assert!(std::fs::read(dir.0.join("one.webm")).unwrap() == body);
        // And leaves nothing where there was nothing.
        let dir = Scratch::new("unwell-at-first");
        let (ended, _) = downloads(&dir, 1, vec![refusal("503 Service Unavailable")]);
        assert!(ended[0].is_err() && dir.names().is_empty(), "{:?}", dir.names());
    }

    #[test]
    fn what_is_empty_longer_than_it_should_be_or_no_video_is_not_kept() {
        let body = video(1);
        let mut longer = body.clone();
        longer.extend_from_slice(b"and more");
        for (name, reply) in [
            ("empty", Reply("200 OK\r\nContent-Length: 0".into(), Vec::new())),
            ("empty-no-length", Reply("200 OK".into(), Vec::new())),
            ("page", all(b"<html>no such file</html>", ONE, ALL)),
            ("too-large", Reply(format!("200 OK\r\nContent-Length: {}", MOST + 1), body.clone())),
            ("too-large-no-length", Reply("200 OK".into(), body.repeat(4))),
        ] {
            let dir = Scratch::new(name);
            let (ended, _) = downloads(&dir, 1, vec![reply]);
            assert!(ended[0].is_err(), "{}", name);
            assert!(dir.names().is_empty(), "{}: {:?}", name, dir.names());
        }
        // The rest is longer than what was missing.
        let dir = Scratch::new("longer");
        let head = format!("206 Partial Content\r\nETag: {}\r\nContent-Range: bytes 100000-300003/300004", ONE);
        let (ended, _) = downloads(&dir, 2, vec![all(&body, ONE, 100_000), Reply(head, longer[100_000..].to_vec())]);
        assert!(ended[1].is_err());
        assert!(dir.names().is_empty(), "{:?}", dir.names());
        // The part itself is longer than the file was to be.
        std::fs::write(dir.0.join("one.part"), &longer).unwrap();
        std::fs::write(dir.0.join("one.from"), Origin { all: Some(300_004), mark: ONE.into() }.text()).unwrap();
        let (ended, asked) = downloads(&dir, 1, vec![all(&body, ONE, ALL)]);
        assert!(ended[0].is_ok() && asked[0].0.is_none(), "{:?}", ended);
        assert!(std::fs::read(dir.0.join("one.webm")).unwrap() == body);
    }

    #[test]
    fn a_damaged_part_is_found_out_by_the_name_in_the_address() {
        let dir = Scratch::new("damaged");
        let body = video(1);
        let md5: String = Md5::digest(&body).iter().map(|b| format!("{:02x}", b)).collect();
        let at = |url: &str| url.replace("wallpaper.webm", &format!("{}_4711.webm", md5));
        // Zeros where the disk was not reached before the power went.
        let mut part = body[..100_000].to_vec();
        part[60_000..].fill(0);
        std::fs::write(dir.0.join("one.part"), &part).unwrap();
        std::fs::write(dir.0.join("one.from"), Origin { all: Some(300_004), mark: ONE.into() }.text()).unwrap();
        let (url, serving) = server(vec![rest(&body, ONE, 100_000, ALL), all(&body, ONE, ALL)]);
        let (url, to) = (at(&url), dir.0.join("one.webm"));
        run(download(&reqwest::Client::new(), &url, &to, BEGINS, MOST, &CancellationToken::new())).unwrap();
        assert_eq!(serving.join().unwrap().iter().map(|a| a.0).collect::<Vec<_>>(), [Some(100_000), None]);
        assert!(std::fs::read(&to).unwrap() == body);
        assert_eq!(as_named(&url, &to), Some(true));

        // A whole file is taken as the server gives it, whatever its name.
        std::fs::remove_file(&to).unwrap();
        let other = video(2);
        let (url, serving) = server(vec![all(&other, TWO, ALL)]);
        let url = at(&url);
        run(download(&reqwest::Client::new(), &url, &to, BEGINS, MOST, &CancellationToken::new())).unwrap();
        serving.join().unwrap();
        assert!(std::fs::read(&to).unwrap() == other);
        assert_eq!(as_named(&url, &to), Some(false));
        // An address that names nothing.
        assert_eq!(as_named("https://example.com/video.webm?a=0123456789abcdef0123456789abcdef", &to), None);
    }

    #[cfg(windows)]
    #[test]
    fn a_part_another_launcher_writes_to_is_left_to_it() {
        use std::os::windows::fs::OpenOptionsExt;
        let dir = Scratch::new("two");
        let _theirs = std::fs::File::options().write(true).create(true).truncate(true).share_mode(1).open(dir.0.join("one.part")).unwrap();
        let ended = run(download(&reqwest::Client::new(), "http://127.0.0.1:1/", &dir.0.join("one.webm"), BEGINS, MOST, &CancellationToken::new()));
        assert_eq!(ended.unwrap_err().downcast_ref::<std::io::Error>().and_then(|e| e.raw_os_error()), Some(32));
        assert_eq!(dir.names(), ["one.part"]);
    }
}
