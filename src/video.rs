//! Looping video wallpaper, decoded by Windows itself (Media Foundation), so
//! no decoder is shipped and no browser engine is involved. The official
//! videos are VP9 in WebM; Windows plays those through its "VP9 Video
//! Extensions" and "Web Media Extensions", which Windows 10 and 11 come with.
//! Where they are missing the player reports failure and the launcher keeps
//! the still wallpaper.
//!
//! The N and KN editions of Windows come without Media Foundation itself
//! until its "Media Feature Pack" is added. The launcher starts there all
//! the same: the two DLLs are loaded at the first call into them rather
//! than when the launcher starts (see `build.rs`), and no call is made
//! before `media_foundation` has said that they are there.
//!
//! The graphics card decodes, on the device the interface is drawn with, and
//! a frame stays on the card all the way to the screen: it is copied there
//! into the texture the wallpaper is drawn from. Without a card that can,
//! the still wallpaper stays: decoding on the processor costs too much for
//! a background. Windows would do just that without being asked, so the
//! card is asked first whether it decodes VP9 (see `obstacle`), and a frame
//! that comes back in memory instead of on the card ends the video. A card
//! that lists the decoder can still do that; it is then known for it until
//! the launcher exits, no further video is started, and the settings say
//! why nothing moves. (`HOYOMI_VIDEO_SOFTWARE` asks for the processor all
//! the same, for testing.)
//!
//! A decoder thread hands frames over through a two-frame queue: it decodes
//! just ahead of what is shown, and stops by itself whenever nobody asks any
//! more (window gone, another page, a game running).

use crate::app::{Shared, UiHandle};
use crate::cache;
use crate::gfx::Gfx;
use crate::shell::Animation;
use anyhow::{anyhow, Context, Result};
use crossbeam_channel::{Receiver, Sender, TryRecvError};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio_util::sync::CancellationToken;

/// How a WebM file begins (the wallpaper videos are all WebM).
const WEBM: &[u8] = &[0x1A, 0x45, 0xDF, 0xA3];
/// Wallpaper videos are 10 to 40 MB; nothing longer than this is kept.
const LARGEST: u64 = 512 << 20;

pub enum Picture {
    /// On the graphics card: a texture of the decoder's, and which part of it.
    /// The sample is kept so that the decoder does not reuse the texture.
    #[cfg(windows)]
    Gpu {
        texture: windows::Win32::Graphics::Direct3D11::ID3D11Texture2D,
        subresource: u32,
        _sample: windows::Win32::Media::MediaFoundation::IMFSample,
    },
    /// In memory.
    Cpu(egui::ColorImage),
}

pub struct Frame {
    /// Presentation time in 100 ns units, from the start of the video.
    pub pts: i64,
    pub picture: Picture,
}

// Media Foundation's samples and Direct3D's textures may be used from any
// thread (the device is switched to multithread protection).
unsafe impl Send for Frame {}

/// Where the decoding is done.
pub enum Decoder {
    /// On the device the interface is drawn with; frames stay on the card.
    #[cfg(windows)]
    Shared(crate::gfx::SharedDevice),
    /// On a graphics device of its own, frames read back into memory.
    Own,
    /// By the processor.
    Software,
}

/// Where the decoder thread puts its frames, to be taken by the interface
/// from the `Frames` made with it (see `feed`).
struct Feed<T> {
    /// `None` only while it goes.
    tx: Option<Sender<T>>,
    /// The other end found nothing and has gone to sleep: it is to be told
    /// of the next frame, or that there will be none.
    waiting: Arc<AtomicBool>,
    wake: Box<dyn Fn() + Send + Sync>,
}

impl<T> Feed<T> {
    /// Hands over `frame`, once there is room for it. `false`: nobody takes
    /// them any more.
    fn send(&self, frame: T) -> bool {
        let taken = self.tx.as_ref().is_some_and(|tx| tx.send(frame).is_ok());
        self.tell();
        taken
    }

    fn tell(&self) {
        if self.waiting.swap(false, Ordering::SeqCst) {
            (self.wake)();
        }
    }
}

impl<T> Drop for Feed<T> {
    fn drop(&mut self) {
        // In this order: whoever is woken finds that it is over.
        self.tx = None;
        self.tell();
    }
}

/// The end the interface takes the frames from.
struct Frames<T> {
    rx: Receiver<T>,
    waiting: Arc<AtomicBool>,
    /// Since when there has been no frame, while there is none.
    behind: Option<Instant>,
}

/// What `Frames::next` finds.
#[derive(Debug, PartialEq)]
enum Next<T> {
    Frame(T),
    /// None yet; to be looked for again then.
    Soon(Instant),
    /// None yet, and nothing to be done until the interface is woken.
    Asleep,
    /// None any more.
    Over,
}

/// Two frames ahead of what is shown is enough. `wake` wakes the interface
/// when it sleeps until there is a frame.
fn feed<T>(wake: impl Fn() + Send + Sync + 'static) -> (Feed<T>, Frames<T>) {
    let (tx, rx) = crossbeam_channel::bounded(2);
    let waiting = Arc::new(AtomicBool::new(false));
    (Feed { tx: Some(tx), waiting: waiting.clone(), wake: Box::new(wake) }, Frames { rx, waiting, behind: None })
}

impl<T> Frames<T> {
    /// The next frame, if it is there. `playing`: one has been shown, and
    /// the next is as a rule a few milliseconds away.
    fn next(&mut self, now: Instant, playing: bool) -> Next<T> {
        /// How long a decoder that is behind is looked in on. Being woken
        /// costs a layout of the whole interface, many times what a few
        /// looks do; but one that does not come back (its file is being
        /// fetched again, the card is busy with something else) is not
        /// looked for a hundred times a second for ever.
        const PATIENCE: Duration = Duration::from_millis(250);
        loop {
            match self.rx.try_recv() {
                Ok(frame) => {
                    self.behind = None;
                    return Next::Frame(frame);
                }
                Err(TryRecvError::Disconnected) => return Next::Over,
                Err(TryRecvError::Empty) => {}
            }
            let since = *self.behind.get_or_insert(now);
            if playing && now.saturating_duration_since(since) < PATIENCE {
                return Next::Soon(now + Duration::from_millis(8));
            }
            // Looked once more after having said so: the frame may have
            // come just before, and nobody would tell of it.
            if self.waiting.swap(true, Ordering::SeqCst) {
                return Next::Asleep;
            }
        }
    }
}

impl<T> Drop for Frames<T> {
    fn drop(&mut self) {
        // Nobody is left to be woken when the other end goes in turn.
        self.waiting.store(false, Ordering::SeqCst);
    }
}

pub struct Player {
    pub url: String,
    /// Frames are scaled down to this width while decoding (see `scaled`).
    pub max_w: u32,
    frames: Frames<Frame>,
    ui: UiHandle,
    /// The texture the frames are copied into, and its size.
    texture: Option<(egui::TextureId, [usize; 2])>,
    next: Option<Frame>,
    /// A moment and the video time shown at it; later frames are timed from it.
    clock: Option<(Instant, i64)>,
    /// The video could not be downloaded or decoded: the still picture stays.
    failed: bool,
    /// Set when the player goes: a download still under way for it stops.
    gone: CancellationToken,
}

impl Drop for Player {
    fn drop(&mut self) {
        self.gone.cancel();
    }
}

/// HOYOMI_VIDEO_SOFTWARE: decode on the processor (testing).
fn software_asked() -> bool {
    std::env::var_os("HOYOMI_VIDEO_SOFTWARE").is_some()
}

/// What keeps video wallpapers from being played on a PC.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Obstacle {
    /// The graphics card does not decode the videos (VP9).
    NoDecoder,
    /// Windows is without Media Foundation: an N or KN edition to which
    /// the Media Feature Pack has not been added.
    NoMediaFoundation,
    /// The graphics card lists the decoder, and a video that was tried
    /// came back from it in memory instead of staying on the card.
    FramesLeaveCard,
}

/// Whether a video in this run has ended because its frames did not stay
/// on the graphics card: see `OffCard`. For the run: the card and its
/// driver do not change under a launcher that is running, and each further
/// try would download and open a video to fail at its first frame.
static FRAMES_LEFT_CARD: AtomicBool = AtomicBool::new(false);

/// A frame came back in memory though it was to stay on the graphics card:
/// the processor decoded it, or the frame would have to be read back and
/// sent up again, each one of them.
#[derive(Debug)]
struct OffCard;

impl std::fmt::Display for OffCard {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("the frame did not stay on the graphics card")
    }
}

impl std::error::Error for OffCard {}

/// HOYOMI_DEBUG_OFF_CARD: as on a PC whose card hands every frame back in
/// memory (testing).
fn off_card_pretended() -> bool {
    std::env::var_os("HOYOMI_DEBUG_OFF_CARD").is_some()
}

/// Whether a video wallpaper can be played on the device `gfx` draws with,
/// and what is in the way if not: only where the card decodes it and keeps
/// the frames, and where Windows has what plays it. Where something is in
/// the way, no player is started and the still wallpaper stays.
pub fn obstacle(gfx: &Gfx) -> Option<Obstacle> {
    let left_card = FRAMES_LEFT_CARD.load(Ordering::Relaxed);
    obstacle_of(software_asked() || gfx.decodes_vp9(), media_foundation, left_card)
}

/// The card comes first: where it cannot decode, adding Media Foundation
/// to Windows would not help, and Windows is not asked whether it has it.
/// `left_card`: a video has been tried, and its frames did not stay on the
/// card.
fn obstacle_of(decodes: bool, media_foundation: impl FnOnce() -> bool, left_card: bool) -> Option<Obstacle> {
    if !decodes {
        Some(Obstacle::NoDecoder)
    } else if !media_foundation() {
        Some(Obstacle::NoMediaFoundation)
    } else if left_card {
        Some(Obstacle::FramesLeaveCard)
    } else {
        None
    }
}

/// The DLLs of Media Foundation the launcher calls into.
const MEDIA_FOUNDATION: [&str; 2] = ["mfplat.dll", "mfreadwrite.dll"];

/// Whether Media Foundation is on this PC: asked of Windows once, before
/// the first call into it. A call into a DLL that is not there would end
/// the launcher. (`HOYOMI_DEBUG_NO_MF` says no, as on an N edition: testing.)
pub fn media_foundation() -> bool {
    static THERE: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *THERE.get_or_init(|| {
        let missing = if std::env::var_os("HOYOMI_DEBUG_NO_MF").is_some() {
            Some("HOYOMI_DEBUG_NO_MF says so".to_string())
        } else {
            MEDIA_FOUNDATION.iter().find_map(|dll| load(dll).err().map(|e| format!("{}: {}", dll, e)))
        };
        if let Some(why) = &missing {
            crate::note!("Media Foundation is not on this PC ({}): video wallpapers stay still pictures", why);
        }
        missing.is_none()
    })
}

/// Load one of Windows' own DLLs, from where Windows keeps them. It stays
/// loaded: it is about to be called, and the call then finds this one.
#[cfg(windows)]
fn load(dll: &str) -> std::io::Result<()> {
    use windows_sys::Win32::System::LibraryLoader::{LoadLibraryExW, LOAD_LIBRARY_SEARCH_SYSTEM32};
    let name = windows::core::HSTRING::from(dll);
    let module = unsafe { LoadLibraryExW(name.as_ptr(), std::ptr::null_mut(), LOAD_LIBRARY_SEARCH_SYSTEM32) };
    if module.is_null() {
        return Err(std::io::Error::last_os_error());
    }
    Ok(())
}

#[cfg(not(windows))]
fn load(_dll: &str) -> std::io::Result<()> {
    Err(std::io::ErrorKind::Unsupported.into())
}

impl Player {
    /// Start playing `url`: downloaded once to the cache, then decoded in a
    /// loop. Only where `obstacle` finds nothing in the way.
    pub fn start(shared: &Arc<Shared>, gfx: &Gfx, url: &str, max_w: u32) -> Self {
        let ui = shared.ctx.clone();
        let window = ui.clone();
        // Asleep until the first frame is there, which with a download
        // before it may take minutes.
        let (tx, frames) = feed(move || window.request_repaint());
        let decoder = if software_asked() {
            Decoder::Software
        } else {
            Decoder::Shared(gfx.device())
        };
        let gone = CancellationToken::new();
        shared.rt.spawn(play(shared.api.http().clone(), url.to_string(), max_w, decoder, tx, gone.clone(), ui.clone()));
        Self {
            url: url.to_string(),
            max_w,
            frames,
            ui,
            texture: None,
            next: None,
            clock: None,
            failed: false,
            gone,
        }
    }

    /// What to draw as the wallpaper: `None` until the first frame is there.
    pub fn texture(&self) -> Option<(egui::TextureId, egui::Vec2)> {
        self.texture.map(|(id, size)| (id, egui::vec2(size[0] as f32, size[1] as f32)))
    }

    /// End the player and hand over the texture with the frame last shown,
    /// if one was: for whoever goes on drawing it for a moment, and then
    /// has to give it back with `Gfx::free_texture`.
    pub fn into_frame(mut self) -> Option<(egui::TextureId, egui::Vec2)> {
        let frame = self.texture();
        self.texture = None;
        frame
    }

    /// Give the texture back. The player is of no use afterwards.
    pub fn stop(&mut self, gfx: &mut Gfx) {
        if let Some((id, _)) = self.texture.take() {
            gfx.free_texture(id);
        }
        // Stopped before its first frame, it has no texture to give back,
        // and a decoder with its frames on the card all the same.
        gfx.settle_soon();
        self.failed = true;
        self.gone.cancel();
    }

    /// Put the frame whose time has come into the texture. Called by the
    /// window's event loop at the time this asks for; the interface itself
    /// is not laid out again for a new frame.
    pub fn advance(&mut self, gfx: &mut Gfx, now: Instant) -> Animation {
        let mut changed = false;
        loop {
            if self.failed {
                return Animation { changed, next: None };
            }
            if self.next.is_none() {
                match self.frames.next(now, self.clock.is_some()) {
                    Next::Frame(frame) => self.next = Some(frame),
                    // The decoder is behind.
                    Next::Soon(at) => return Animation { changed, next: Some(at) },
                    // Still downloading, as a rule. The interface is laid
                    // out when there is a frame, and this asked again.
                    Next::Asleep => return Animation { changed, next: None },
                    Next::Over => {
                        self.failed = true;
                        continue;
                    }
                }
            }
            let Some(frame) = self.next.take() else { continue };
            // The first frame, the first of a new loop, or the first after a
            // pause (nobody asked for a while) starts the clock afresh.
            let due = match self.clock {
                Some((at, pts)) if frame.pts >= pts => {
                    let due = at + Duration::from_nanos((frame.pts - pts) as u64 * 100);
                    (now < due + Duration::from_millis(250)).then_some(due)
                }
                _ => None,
            };
            if let Some(due) = due.filter(|due| *due > now) {
                self.next = Some(frame);
                return Animation { changed, next: Some(due) };
            }
            if changed {
                // Two frames due at once: the second waits for the next turn.
                self.next = Some(frame);
                return Animation { changed, next: Some(now) };
            }
            if due.is_none() {
                self.clock = Some((now, frame.pts));
            }
            self.show(gfx, frame.picture);
            changed = true;
        }
    }

    fn show(&mut self, gfx: &mut Gfx, picture: Picture) {
        // A texture to match the frame: made for the first one, and again
        // should the decoder change its size.
        let fits = match (&self.texture, &picture) {
            (None, _) => false,
            #[cfg(windows)]
            (Some((id, _)), Picture::Gpu { texture, .. }) => gfx.matches(*id, texture),
            (Some((_, size)), Picture::Cpu(image)) => *size == image.size,
        };
        if !fits {
            if let Some((old, _)) = self.texture.take() {
                gfx.free_texture(old);
            }
            let made = match &picture {
                #[cfg(windows)]
                Picture::Gpu { texture, .. } => gfx.video_texture(Some(texture), [0, 0]),
                Picture::Cpu(image) => gfx.video_texture(None, image.size),
            };
            match made {
                Ok(id) => self.texture = gfx.texture_size(id).map(|size| (id, size)),
                Err(_) => self.failed = true,
            }
            // The wallpaper changes from the still picture to the video (or
            // back): that takes a new layout.
            self.ui.request_repaint();
        }
        if let Some((id, _)) = self.texture {
            match &picture {
                #[cfg(windows)]
                Picture::Gpu { texture, subresource, .. } => gfx.copy_frame(id, texture, *subresource),
                Picture::Cpu(image) => gfx.upload(id, &image.pixels),
            }
        }
    }
}

/// Whether the file at `path` begins as a video does; `None` where there is
/// none that could be read.
fn begins_as_video(path: &Path) -> Option<bool> {
    let mut begins = Vec::new();
    std::fs::File::open(path).ok()?.take(WEBM.len() as u64).read_to_end(&mut begins).ok()?;
    Some(begins == WEBM)
}

/// Download `url` to the cache unless it is there already. Given up when
/// `gone` says that nobody is waiting for it any more: a game has started,
/// or the window is in the tray, and the network is not to be used for a
/// wallpaper then. What has come by that time is kept, and gone on from by
/// whoever wants the video next (see `cache::download`).
async fn fetch(http: &reqwest::Client, url: &str, gone: &CancellationToken) -> Result<PathBuf> {
    // One at a time: a second player for the same video (the window has
    // been resized) goes on with what the first one, which ends then, has
    // fetched, and no two of them write to the same file. Going through the
    // games does not start a download for each at once either.
    static ONE: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
    let _one = tokio::select! {
        () = gone.cancelled() => return Err(anyhow!("no longer wanted")),
        one = ONE.lock() => one,
    };
    let path = cache::path_of(cache::VIDEOS, url, ".webm");
    match begins_as_video(&path) {
        Some(true) => {
            cache::touch(&path);
            return Ok(path);
        }
        // An empty file, or an error page, from a launcher that kept such.
        Some(false) => drop(std::fs::remove_file(&path)),
        // There, and not to be read this moment (a virus scanner has it).
        None if path.is_file() => return Ok(path),
        None => {}
    }
    cache::download(http, url, &path, WEBM, LARGEST, gone).await?;
    // A new video usually replaces an old one: drop those no longer shown.
    if let Some(dir) = path.parent() {
        cache::prune_dir(dir);
    }
    Ok(path)
}

/// Whether a video that ended with `error` did so because of what is in its
/// file, fetched from `url`, and would play if that were as it should be.
/// Not so where the PC cannot play it: there is no decoder for it, or the
/// graphics card has gone. Fetching it again would change nothing there.
#[cfg(windows)]
fn damaged(error: &anyhow::Error, path: &Path, url: &str) -> bool {
    use windows::Win32::Media::MediaFoundation::{
        MF_E_CANNOT_PARSE_BYTESTREAM, MF_E_END_OF_STREAM, MF_E_INVALID_FILE_FORMAT, MF_E_INVALID_FORMAT, MF_E_INVALID_STREAM_DATA,
        MF_E_UNSUPPORTED_BYTESTREAM_TYPE,
    };
    let Some(code) = error.downcast_ref::<windows::core::Error>().map(|e| e.code()) else { return false };
    // What Windows says of files cut short or written over.
    let content = [MF_E_CANNOT_PARSE_BYTESTREAM, MF_E_END_OF_STREAM, MF_E_INVALID_FILE_FORMAT, MF_E_INVALID_FORMAT, MF_E_INVALID_STREAM_DATA];
    // And of one it does not know for a video: because the file is none, or
    // because Windows is without its extension for WebM.
    if !content.contains(&code) && code != MF_E_UNSUPPORTED_BYTESTREAM_TYPE {
        return false;
    }
    match begins_as_video(path) {
        None => false,
        Some(false) => true,
        // The file is held against what its address says of it, which
        // settles it; where that says nothing, Windows' word is taken for
        // it if it can only mean the file.
        Some(true) => match cache::as_named(url, path) {
            Some(as_it_should_be) => !as_it_should_be,
            None => content.contains(&code),
        },
    }
}

#[cfg(not(windows))]
fn damaged(_error: &anyhow::Error, _path: &Path, _url: &str) -> bool {
    false
}

/// Whether the video at `url`, damaged in the cache, may be fetched anew:
/// once in a run of the launcher. A server that has it damaged itself is
/// not asked for it at every return to the home page.
fn once_more(url: &str) -> bool {
    static ASKED: parking_lot::Mutex<Vec<String>> = parking_lot::Mutex::new(Vec::new());
    let mut asked = ASKED.lock();
    let first = !asked.iter().any(|u| u == url);
    if first {
        asked.push(url.to_string());
    }
    first
}

/// Plays the video at `url` into `tx` until nobody takes the frames any
/// more, or it cannot be gone on with. `tx` goes with it, which the player
/// sees as "no video". The decoding is done on a thread of its own.
async fn play(http: reqwest::Client, url: String, max_w: u32, mut decoder: Decoder, mut tx: Feed<Frame>, gone: CancellationToken, ui: UiHandle) {
    loop {
        let path = match fetch(&http, &url, &gone).await {
            Ok(path) => path,
            Err(_) if gone.is_cancelled() => return,
            Err(e) => {
                crate::note!("the video wallpaper could not be fetched: {:#}", e);
                return;
            }
        };
        let (ended, end) = tokio::sync::oneshot::channel();
        let (file, address) = (path.clone(), url.clone());
        let thread = std::thread::Builder::new().name("video".into()).spawn(move || {
            let result = decode(&file, max_w, &decoder, &tx);
            // Looked into here, where there is time to read the file.
            let anew = result.as_ref().is_err_and(|e| damaged(e, &file, &address) && once_more(&address));
            if anew {
                // The decoder lets go of the file a moment after it has ended.
                let _ = crate::fsx::patiently("deleting", &file, || std::fs::remove_file(&file));
            }
            let _ = ended.send((result, anew, decoder, tx));
        });
        // Neither comes if there could be no thread, or it did not end well.
        let (Ok(_), Ok((result, anew, d, t))) = (thread, end.await) else { return };
        let Err(e) = result else { return };
        crate::note!("the video wallpaper stopped: {:#}", e);
        // Known from here on (see `obstacle`), and the interface is laid
        // out again to say so.
        if e.is::<OffCard>() && !FRAMES_LEFT_CARD.swap(true, Ordering::Relaxed) {
            crate::note!("the graphics card lists the VP9 decoder and hands the frames back in memory: video wallpapers stay still pictures until the launcher is started again");
            ui.request_repaint();
        }
        if !anew || gone.is_cancelled() {
            return;
        }
        crate::note!("its file is damaged: it is fetched once more");
        (decoder, tx) = (d, t);
    }
}

/// Whether a player of `playing`, a video and the width it is decoded for,
/// goes on where `wanted` is to be on show. Not at another width as a rule:
/// that takes a decoder begun anew, with the still picture on show until it
/// has a frame. While the window is made another size by hand (`sizing`) it
/// does all the same, and the size it is let go at is seen to then: dragged
/// to and fro where one width gives way to the next, it would have a new
/// decoder begun with every pixel.
pub fn goes_on(playing: (&str, u32), wanted: (&str, u32), sizing: bool) -> bool {
    playing.0 == wanted.0 && (sizing || playing.1 == wanted.1)
}

/// The size a video of `size` is decoded at for a window that a video in
/// 16:9 covers at a width of `max_w`: no larger than it takes to cover the
/// same, and never larger than it is.
fn scaled([w, h]: [u32; 2], max_w: u32) -> [u32; 2] {
    let max_h = (max_w as u64 * 9 / 16) as u32;
    if w <= max_w || h <= max_h {
        return [w, h];
    }
    // Halves of the picture's chroma have no odd sides.
    let even = |side: u64| (side as u32 & !1).max(2);
    let (width, height) = (w as u64, h as u64);
    if max_w as u64 * height >= max_h as u64 * width {
        [even(max_w as u64), even(height * max_w as u64 / width)]
    } else {
        // Wider than 16:9: it is the height that has to do.
        [even(width * max_h as u64 / height), even(max_h as u64)]
    }
}

/// Decode `path` over and over, sending frames until the receiver is gone.
#[cfg(windows)]
fn decode(path: &Path, max_w: u32, decoder: &Decoder, tx: &Feed<Frame>) -> Result<()> {
    use windows::Win32::Media::MediaFoundation::{MFStartup, MFSTARTUP_LITE, MF_VERSION};
    use windows::Win32::System::Com::{CoInitializeEx, CoUninitialize, COINIT_MULTITHREADED};
    // Media Foundation is started with the first video and then left
    // running: each start and shutdown of it leaves some twenty handles
    // behind, and a video starts anew with every return to the home page.
    static STARTED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    // Before anything of it is called: see `media_foundation`.
    if !media_foundation() {
        return Err(anyhow!("Media Foundation is not on this PC"));
    }
    unsafe {
        let com = CoInitializeEx(None, COINIT_MULTITHREADED).is_ok();
        let res = if *STARTED.get_or_init(|| MFStartup(MF_VERSION, MFSTARTUP_LITE).is_ok()) {
            // Everything of Media Foundation's is released inside `mf::run`.
            mf::run(path, max_w, decoder, tx)
        } else {
            Err(anyhow!("Media Foundation is not available"))
        };
        if com {
            CoUninitialize();
        }
        res
    }
}
#[cfg(not(windows))]
fn decode(_path: &Path, _max_w: u32, _decoder: &Decoder, _tx: &Feed<Frame>) -> Result<()> {
    Err(anyhow!("video wallpapers need Windows"))
}

#[cfg(windows)]
mod mf {
    use super::{Decoder, Feed, Frame, OffCard, Picture};
    use anyhow::{anyhow, bail, Context, Result};
    use egui::{Color32, ColorImage};
    use std::path::Path;
    use windows::core::{Interface, GUID, HSTRING};
    use windows::Win32::Foundation::HMODULE;
    use windows::Win32::Graphics::Direct3D::D3D_DRIVER_TYPE_HARDWARE;
    use windows::Win32::Graphics::Direct3D11::{
        D3D11CreateDevice, ID3D11Device, ID3D11Multithread, ID3D11Texture2D, D3D11_CREATE_DEVICE_BGRA_SUPPORT,
        D3D11_CREATE_DEVICE_VIDEO_SUPPORT, D3D11_SDK_VERSION,
    };
    use windows::Win32::Media::MediaFoundation::*;
    use windows::Win32::System::Com::StructuredStorage::PROPVARIANT;
    use windows::Win32::System::Com::{STGM_READ, STGM_SHARE_DENY_WRITE};
    use windows::Win32::System::Variant::VT_I8;
    use windows::Win32::UI::Shell::SHCreateStreamOnFileEx;

    const VIDEO: u32 = MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32;

    /// Hand `device` to Media Foundation, for the graphics card to decode
    /// and scale on.
    unsafe fn manager(device: &ID3D11Device) -> Option<IMFDXGIDeviceManager> {
        // The decoder uses the device from its own threads.
        let _ = device.cast::<ID3D11Multithread>().ok()?.SetMultithreadProtected(true);
        let mut token = 0u32;
        let mut manager: Option<IMFDXGIDeviceManager> = None;
        MFCreateDXGIDeviceManager(&mut token, &mut manager).ok()?;
        let manager = manager?;
        manager.ResetDevice(device, token).ok()?;
        Some(manager)
    }

    /// A device of the decoder's own.
    unsafe fn own_device() -> Option<ID3D11Device> {
        let mut device: Option<ID3D11Device> = None;
        D3D11CreateDevice(
            None,
            D3D_DRIVER_TYPE_HARDWARE,
            HMODULE::default(),
            D3D11_CREATE_DEVICE_VIDEO_SUPPORT | D3D11_CREATE_DEVICE_BGRA_SUPPORT,
            None,
            D3D11_SDK_VERSION,
            Some(&mut device),
            None,
            None,
        )
        .ok()?;
        device
    }

    struct Reader {
        reader: IMFSourceReader,
        width: usize,
        height: usize,
        /// Row stride of a buffer that cannot say its own; negative when the
        /// rows are stored bottom-up.
        stride: isize,
        /// Frames are handed over as textures where the decoder gives them.
        on_card: bool,
        /// As if it gave none: see `off_card_pretended`.
        none_on_card: bool,
    }

    impl Reader {
        unsafe fn open(path: &Path, max_w: u32, decoder: &Decoder) -> Result<Self> {
            let mut attrs: Option<IMFAttributes> = None;
            MFCreateAttributes(&mut attrs, 4)?;
            let attrs = attrs.ok_or_else(|| anyhow!("no attribute store"))?;
            // Lets the reader convert to RGB and scale by itself.
            attrs.SetUINT32(&MF_SOURCE_READER_ENABLE_ADVANCED_VIDEO_PROCESSING, 1)?;
            let device = match decoder {
                Decoder::Shared(device) => Some(device.0.clone()),
                Decoder::Own => own_device(),
                Decoder::Software => None,
            };
            if let Some(manager) = device.as_ref().and_then(|d| manager(d)) {
                attrs.SetUnknown(&MF_SOURCE_READER_D3D_MANAGER, &manager)?;
                attrs.SetUINT32(&MF_READWRITE_ENABLE_HARDWARE_TRANSFORMS, 1)?;
            }
            // Through a plain file stream, whose reads Windows answers from
            // memory once it has the file there. Media Foundation's own way
            // of opening a file goes past that cache, even when asked not
            // to: the whole video was read from the drive again with every
            // loop, 17 MB every five seconds.
            let reader = SHCreateStreamOnFileEx(&HSTRING::from(path.as_os_str()), (STGM_READ | STGM_SHARE_DENY_WRITE).0, 0, false, None)
                .and_then(|file| MFCreateMFByteStreamOnStream(&file))
                .and_then(|bytes| MFCreateSourceReaderFromByteStream(&bytes, &attrs))
                .context("Windows cannot open this video")?;
            // Picture only: the sound track is never decoded.
            reader.SetStreamSelection(MF_SOURCE_READER_ALL_STREAMS.0 as u32, false)?;
            reader.SetStreamSelection(VIDEO, true)?;

            let native = reader.GetNativeMediaType(VIDEO, 0)?;
            let size = native.GetUINT64(&MF_MT_FRAME_SIZE)?;
            let (w, h) = ((size >> 32) as u32, size as u32);
            if w == 0 || h == 0 {
                bail!("the video has no picture size");
            }
            let scaled = super::scaled([w, h], max_w);
            let request = |w: u32, h: u32| -> Result<()> {
                let ty = MFCreateMediaType()?;
                ty.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
                ty.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_RGB32)?;
                ty.SetUINT64(&MF_MT_FRAME_SIZE, (w as u64) << 32 | h as u64)?;
                reader.SetCurrentMediaType(VIDEO, None, &ty)?;
                Ok(())
            };
            // Scaled if the system can; full size otherwise.
            if request(scaled[0], scaled[1]).is_err() {
                request(w, h).context("Windows has no decoder for this video")?;
            }
            let mut me = Self {
                reader,
                width: 0,
                height: 0,
                stride: 0,
                on_card: matches!(decoder, Decoder::Shared(_)),
                none_on_card: super::off_card_pretended(),
            };
            me.read_format()?;
            Ok(me)
        }

        unsafe fn read_format(&mut self) -> Result<()> {
            let ty = self.reader.GetCurrentMediaType(VIDEO)?;
            let size = ty.GetUINT64(&MF_MT_FRAME_SIZE)?;
            self.width = (size >> 32) as usize;
            self.height = (size as u32) as usize;
            self.stride = match ty.GetUINT32(&MF_MT_DEFAULT_STRIDE) {
                Ok(s) => s as i32 as isize,
                Err(_) => MFGetStrideForBitmapInfoHeader(MFVideoFormat_RGB32.data1, self.width as u32)
                    .map(|s| s as isize)
                    .unwrap_or(self.width as isize * 4),
            };
            if self.width == 0 || self.height == 0 {
                bail!("the decoder gave no picture size");
            }
            Ok(())
        }

        /// The next frame, or `None` at the end of the video.
        unsafe fn next(&mut self) -> Result<Option<Frame>> {
            loop {
                let mut flags = 0u32;
                let mut pts = 0i64;
                let mut sample: Option<IMFSample> = None;
                self.reader
                    .ReadSample(VIDEO, 0, None, Some(&mut flags), Some(&mut pts), Some(&mut sample))?;
                if flags & MF_SOURCE_READERF_ERROR.0 as u32 != 0 {
                    bail!("the video cannot be decoded");
                }
                if flags & (MF_SOURCE_READERF_CURRENTMEDIATYPECHANGED.0 | MF_SOURCE_READERF_NATIVEMEDIATYPECHANGED.0) as u32 != 0 {
                    self.read_format()?;
                }
                if let Some(sample) = sample {
                    let picture = match self.texture(&sample).filter(|_| !self.none_on_card) {
                        Some((texture, subresource)) => Picture::Gpu {
                            texture,
                            subresource,
                            _sample: sample,
                        },
                        // Asked to stay on the card and did not.
                        None if self.on_card => return Err(OffCard.into()),
                        None => Picture::Cpu(self.image(&sample)?),
                    };
                    return Ok(Some(Frame { pts, picture }));
                }
                if flags & MF_SOURCE_READERF_ENDOFSTREAM.0 as u32 != 0 {
                    return Ok(None);
                }
                // A gap in the stream: nothing to show for it.
            }
        }

        /// The texture a frame is in, when it is in one and may stay there.
        unsafe fn texture(&self, sample: &IMFSample) -> Option<(ID3D11Texture2D, u32)> {
            if !self.on_card || sample.GetBufferCount().ok()? != 1 {
                return None;
            }
            let buffer = sample.GetBufferByIndex(0).ok()?.cast::<IMFDXGIBuffer>().ok()?;
            let mut raw = std::ptr::null_mut();
            buffer.GetResource(&ID3D11Texture2D::IID, &mut raw).ok()?;
            if raw.is_null() {
                return None;
            }
            Some((ID3D11Texture2D::from_raw(raw), buffer.GetSubresourceIndex().ok()?))
        }

        /// A frame's pixels, copied into memory.
        unsafe fn image(&self, sample: &IMFSample) -> Result<ColorImage> {
            let (w, h) = (self.width, self.height);
            let buffer = sample.ConvertToContiguousBuffer()?;
            let mut pixels: Vec<Color32> = Vec::with_capacity(w * h);
            // Rows are B, G, R and an unused byte per pixel.
            let mut copy = |top: *const u8, pitch: isize| {
                for y in 0..h as isize {
                    let row = std::slice::from_raw_parts(top.offset(y * pitch), w * 4);
                    pixels.extend(row.as_chunks::<4>().0.iter().map(|p| Color32::from_rgb(p[2], p[1], p[0])));
                }
            };
            if let Ok(planar) = buffer.cast::<IMF2DBuffer>() {
                // Knows where the top row is and how far apart the rows are.
                let mut top = std::ptr::null_mut();
                let mut pitch = 0i32;
                planar.Lock2D(&mut top, &mut pitch)?;
                // As much as is about to be read has to be there.
                let rows = pitch.unsigned_abs() as usize;
                let held = buffer.GetCurrentLength().unwrap_or(0) as usize;
                if rows < w * 4 || held < w * 4 * h {
                    let _ = planar.Unlock2D();
                    bail!("the decoder returned a short frame");
                }
                copy(top, pitch as isize);
                let _ = planar.Unlock2D();
            } else {
                let mut data = std::ptr::null_mut();
                let mut len = 0u32;
                buffer.Lock(&mut data, None, Some(&mut len))?;
                let pitch = self.stride;
                if (len as usize) < pitch.unsigned_abs() * h || pitch.unsigned_abs() < w * 4 {
                    let _ = buffer.Unlock();
                    bail!("the decoder returned a short frame");
                }
                // Stored bottom-up: the top row is the last one in memory.
                let top = if pitch < 0 { data.offset(-pitch * (h as isize - 1)) } else { data };
                copy(top, pitch);
                let _ = buffer.Unlock();
            }
            Ok(ColorImage {
                size: [w, h],
                pixels,
            })
        }

        unsafe fn rewind(&mut self) -> Result<()> {
            // Position zero, as a 64-bit count of 100 ns units.
            let mut start = PROPVARIANT::default();
            (*start.Anonymous.Anonymous).vt = VT_I8;
            (*start.Anonymous.Anonymous).Anonymous.hVal = 0;
            self.reader.SetCurrentPosition(&GUID::zeroed(), &start)?;
            Ok(())
        }
    }

    pub unsafe fn run(path: &Path, max_w: u32, decoder: &Decoder, tx: &Feed<Frame>) -> Result<()> {
        // Where the graphics card cannot do this, there is no video: having
        // the processor decode it instead would keep half a core busy for a
        // wallpaper.
        let mut reader = Reader::open(path, max_w, decoder)?;
        let mut shown = 0u64;
        loop {
            match reader.next()? {
                Some(frame) => {
                    shown += 1;
                    if !tx.send(frame) {
                        // Nobody is watching any more.
                        return Ok(());
                    }
                }
                // Said in Windows' own terms, for `damaged`.
                None if shown == 0 => return Err(windows::core::Error::from(MF_E_END_OF_STREAM)).context("the video has no frames"),
                None => {
                    shown = 0;
                    // Back to the start; a file that cannot seek is opened again.
                    if reader.rewind().is_err() {
                        reader = Reader::open(path, max_w, decoder)?;
                    }
                }
            }
        }
    }
}

/// `hoyomi video-test <file> [max width] [frames] [png]`: decode a video the
/// way the wallpaper does and report size, speed and processor time; with a
/// png path, save the last frame decoded.
pub fn cli(args: &[String]) -> Result<()> {
    let path = PathBuf::from(args.first().ok_or_else(|| anyhow!("usage: hoyomi video-test <file> [max width] [frames] [png]"))?);
    let max_w: u32 = args.get(1).and_then(|v| v.parse().ok()).unwrap_or(1920);
    let count: usize = args.get(2).and_then(|v| v.parse().ok()).unwrap_or(120);
    let software = std::env::var_os("HOYOMI_VIDEO_SOFTWARE").is_some();
    let (tx, source) = feed(|| {});
    // Frames are read back into memory here, to be counted and saved.
    let decoder = if software { Decoder::Software } else { Decoder::Own };
    let worker = std::thread::spawn(move || decode(&path, max_w, &decoder, &tx));
    let started = Instant::now();
    let mut last: Option<Frame> = None;
    let mut loops = 0;
    let mut frames = 0;
    for frame in source.rx.iter().take(count) {
        if last.as_ref().is_some_and(|l| frame.pts < l.pts) {
            loops += 1;
            println!("loop after {:.2} s of video", last.as_ref().map_or(0.0, |l| l.pts as f64 / 1e7));
        }
        frames += 1;
        last = Some(frame);
    }
    drop(source);
    let elapsed = started.elapsed();
    match worker.join() {
        Ok(Ok(())) => {}
        Ok(Err(e)) => return Err(e),
        Err(_) => return Err(anyhow!("the decoder thread panicked")),
    }
    let last = last.context("no frame was decoded")?;
    let Picture::Cpu(image) = &last.picture else {
        return Err(anyhow!("the frame was left on the graphics card"));
    };
    println!(
        "{} frames of {}x{} in {:.2} s ({:.0} per second), {} loop(s), last at {:.2} s, {}",
        frames,
        image.size[0],
        image.size[1],
        elapsed.as_secs_f64(),
        frames as f64 / elapsed.as_secs_f64(),
        loops,
        last.pts as f64 / 1e7,
        if software { "processor" } else { "graphics card if available" },
    );
    if let Some(png) = args.get(3) {
        let raw: Vec<u8> = image.pixels.iter().flat_map(|p| [p.r(), p.g(), p.b(), 255]).collect();
        image::save_buffer(png, &raw, image.size[0] as u32, image.size[1] as u32, image::ColorType::Rgba8)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_is_in_the_way_of_a_video_wallpaper() {
        // A card that cannot decode: Windows is not even asked what it has.
        let not_asked = || -> bool { panic!("asked whether Media Foundation is there") };
        assert_eq!(obstacle_of(false, not_asked, false), Some(Obstacle::NoDecoder));
        // A card that can, on a Windows without Media Foundation.
        assert_eq!(obstacle_of(true, || false, false), Some(Obstacle::NoMediaFoundation));
        assert_eq!(obstacle_of(true, || true, false), None);
        // A card that says it can, and whose frames came back in memory
        // when a video was tried: from then on that is in the way.
        assert_eq!(obstacle_of(true, || true, true), Some(Obstacle::FramesLeaveCard));
        // What was in the way before a video could be tried stays the reason given.
        assert_eq!(obstacle_of(false, not_asked, true), Some(Obstacle::NoDecoder));
        assert_eq!(obstacle_of(true, || false, true), Some(Obstacle::NoMediaFoundation));
    }

    #[test]
    fn a_frame_that_left_the_card_is_told_from_any_other_failure() {
        // As the decoder thread tells it, through whatever was said on the way up.
        let left = anyhow::Error::new(OffCard).context("the video wallpaper of a game");
        assert!(left.is::<OffCard>());
        assert_eq!(format!("{:#}", left), "the video wallpaper of a game: the frame did not stay on the graphics card");
        assert!(!anyhow!("the video cannot be decoded").is::<OffCard>());
    }

    #[cfg(windows)]
    #[test]
    fn a_dll_windows_does_not_have_is_told_from_one_it_has() {
        const MOD_NOT_FOUND: i32 = 126;
        assert!(load("kernel32.dll").is_ok());
        assert_eq!(load("hoyomi-no-such-library.dll").unwrap_err().raw_os_error(), Some(MOD_NOT_FOUND));
    }

    #[cfg(windows)]
    #[test]
    fn a_damaged_file_is_told_from_a_pc_that_cannot_play_it() {
        use windows::Win32::Graphics::Dxgi::DXGI_ERROR_DEVICE_REMOVED;
        use windows::Win32::Media::MediaFoundation::{
            MF_E_END_OF_STREAM, MF_E_INVALID_FORMAT, MF_E_INVALID_STREAM_DATA, MF_E_TOPO_CODEC_NOT_FOUND, MF_E_UNSUPPORTED_BYTESTREAM_TYPE,
        };
        let dir = std::env::temp_dir().join(format!("hoyomi-video-damaged-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = |name: &str, bytes: &[u8]| {
            std::fs::write(dir.join(name), bytes).unwrap();
            dir.join(name)
        };
        let failed = |code: windows::core::HRESULT| anyhow::Error::from(windows::core::Error::from(code)).context("Windows cannot open this video");
        let content = [WEBM, b" the rest of it"].concat();
        let good = file("good.webm", &content);
        // An address that says nothing of the file, and one that names it
        // by its MD5, as the real ones do.
        let plain = "https://example.com/video.webm";
        let md5: String = <md5::Md5 as md5::Digest>::digest(&content).iter().map(|b| format!("{:02x}", b)).collect();
        let named = format!("https://example.com/2026/{}_4711.webm", md5);

        for code in [MF_E_INVALID_STREAM_DATA, MF_E_INVALID_FORMAT, MF_E_END_OF_STREAM] {
            assert!(damaged(&failed(code), &good, plain), "{:?}", code);
            // As the server has it: it is not the file.
            assert!(!damaged(&failed(code), &good, &named), "{:?}", code);
        }
        let bad = file("bad.webm", &[WEBM, b" something else"].concat());
        // Windows without its extension for WebM says what it says of a
        // file that is none.
        assert!(!damaged(&failed(MF_E_UNSUPPORTED_BYTESTREAM_TYPE), &good, &named));
        assert!(!damaged(&failed(MF_E_UNSUPPORTED_BYTESTREAM_TYPE), &good, plain));
        assert!(damaged(&failed(MF_E_UNSUPPORTED_BYTESTREAM_TYPE), &bad, &named));
        assert!(damaged(&failed(MF_E_UNSUPPORTED_BYTESTREAM_TYPE), &file("page.webm", b"<html>"), plain));
        // No decoder, a graphics card that has gone, frames that do not
        // stay on it: whatever the file is.
        for error in [failed(MF_E_TOPO_CODEC_NOT_FOUND), failed(DXGI_ERROR_DEVICE_REMOVED), OffCard.into(), anyhow!("Media Foundation is not on this PC")] {
            assert!(!damaged(&error, &bad, &named), "{:#}", error);
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_damaged_video_is_fetched_once_more_and_no_oftener() {
        assert!(once_more("https://example.com/once"));
        assert!(!once_more("https://example.com/once"));
        assert!(once_more("https://example.com/another"));
    }

    #[test]
    fn a_cached_file_that_is_no_video_is_not_taken_for_one() {
        let path = std::env::temp_dir().join(format!("hoyomi-video-begins-{}", std::process::id()));
        for (bytes, is) in [(&b""[..], false), (&WEBM[..3], false), (b"<html>", false), (&[WEBM, b"..."].concat(), true)] {
            std::fs::write(&path, bytes).unwrap();
            assert_eq!(begins_as_video(&path), Some(is));
        }
        std::fs::remove_file(&path).unwrap();
        assert_eq!(begins_as_video(&path), None);
    }

    #[test]
    fn the_interface_sleeps_until_it_is_told_of_a_frame() {
        use std::sync::atomic::AtomicUsize;
        let woken = Arc::new(AtomicUsize::new(0));
        let count = woken.clone();
        let (feed, mut frames) = feed::<u32>(move || {
            count.fetch_add(1, Ordering::SeqCst);
        });
        let woken = || woken.load(Ordering::SeqCst);
        let now = Instant::now();
        // The video is being downloaded: no time to look again at.
        assert_eq!(frames.next(now, false), Next::Asleep);
        assert_eq!(frames.next(now, false), Next::Asleep, "nor when something else has it laid out");
        assert_eq!(woken(), 0);
        // The first frame wakes it, the ones after that do not: they are
        // taken as their time comes.
        assert!(feed.send(1) && feed.send(2));
        assert_eq!(woken(), 1);
        assert_eq!((frames.next(now, false), frames.next(now, true)), (Next::Frame(1), Next::Frame(2)));
        // The decoder is a little behind: looked for soon, nobody woken.
        let later = |ms: u64| now + Duration::from_millis(ms);
        assert_eq!(frames.next(later(100), true), Next::Soon(later(108)));
        assert_eq!(frames.next(later(108), true), Next::Soon(later(116)));
        assert!(feed.send(3));
        assert_eq!((frames.next(later(116), true), woken()), (Next::Frame(3), 1));
        // It does not come back: no longer looked for, until told.
        assert_eq!(frames.next(later(200), true), Next::Soon(later(208)));
        assert_eq!(frames.next(later(450), true), Next::Asleep);
        assert!(feed.send(4));
        assert_eq!((frames.next(later(900), true), woken()), (Next::Frame(4), 2));
        // The end of it is told as well.
        assert_eq!(frames.next(later(950), false), Next::Asleep);
        drop(feed);
        assert_eq!((woken(), frames.next(later(951), false)), (3, Next::Over));
    }

    #[test]
    fn nobody_is_woken_for_a_video_that_was_stopped() {
        let (feed, mut frames) = feed::<u32>(|| panic!("woken for nothing"));
        assert_eq!(frames.next(Instant::now(), false), Next::Asleep);
        drop(frames);
        assert!(!feed.send(1));
        drop(feed);
    }

    #[test]
    fn no_frame_is_slept_through() {
        // A decoder and an interface that sleeps whenever it finds nothing,
        // as fast as they can: were one wake missed, this would stand still.
        let (wake, woken) = crossbeam_channel::unbounded();
        let (feed, mut frames) = feed::<u32>(move || wake.send(()).unwrap());
        let decoder = std::thread::spawn(move || (0..100_000).all(|n| feed.send(n)));
        let mut expected = 0;
        loop {
            match frames.next(Instant::now(), false) {
                Next::Frame(n) => {
                    assert_eq!(n, expected);
                    expected += 1;
                }
                Next::Asleep => woken.recv_timeout(Duration::from_secs(20)).expect("slept through a frame"),
                Next::Over => break,
                Next::Soon(_) => panic!("looked for before there was one"),
            }
        }
        assert!(decoder.join().unwrap());
        assert_eq!(expected, 100_000);
    }

    #[test]
    fn a_window_dragged_larger_has_its_video_begun_anew_once_it_is_let_go() {
        let playing = ("a", 1280);
        assert!(goes_on(playing, ("a", 1280), false) && goes_on(playing, ("a", 1280), true));
        assert!(goes_on(playing, ("a", 1920), true), "in the middle of it");
        assert!(!goes_on(playing, ("a", 1920), false), "let go at that size");
        assert!(!goes_on(playing, ("b", 1280), false) && !goes_on(playing, ("b", 1280), true), "another video");
    }

    #[test]
    fn a_video_is_decoded_no_larger_than_it_is_drawn() {
        // The real ones, in the window as it comes and in larger ones.
        assert_eq!(scaled([1920, 1080], 1280), [1280, 720]);
        assert_eq!(scaled([1920, 1080], 1920), [1920, 1080]);
        assert_eq!(scaled([1920, 1080], 3840), [1920, 1080]);
        assert_eq!(scaled([3840, 2160], 2560), [2560, 1440]);
        // Wider than that: its height covers the 720 rows.
        assert_eq!(scaled([2560, 1080], 1280), [1706, 720]);
        assert_eq!(scaled([2560, 720], 1280), [2560, 720]);
        // Less wide: its width does.
        assert_eq!(scaled([1920, 1440], 1280), [1280, 960]);
        assert_eq!(scaled([1080, 1920], 1280), [1080, 1920]);
    }
}
