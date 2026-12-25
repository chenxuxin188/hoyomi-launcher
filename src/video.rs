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
use crate::gfx::Gfx;
use crate::shell::Animation;
use crate::util::cache_dir;
use anyhow::{anyhow, Context, Result};
use crossbeam_channel::{Receiver, Sender, TryRecvError};
use md5::{Digest, Md5};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime};

/// Cached videos not shown for this long are deleted.
const KEEP: Duration = Duration::from_secs(30 * 24 * 3600);
/// How a WebM file begins (the wallpaper videos are all WebM).
const WEBM: &[u8] = &[0x1A, 0x45, 0xDF, 0xA3];
/// Wallpaper videos are 10 to 40 MB; nothing longer than this is kept.
const LARGEST: usize = 512 << 20;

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

pub struct Player {
    pub url: String,
    /// Frames are scaled down to this width while decoding.
    pub max_w: u32,
    rx: Receiver<Frame>,
    ui: UiHandle,
    /// The texture the frames are copied into, and its size.
    texture: Option<(egui::TextureId, [usize; 2])>,
    next: Option<Frame>,
    /// A moment and the video time shown at it; later frames are timed from it.
    clock: Option<(Instant, i64)>,
    /// The video could not be downloaded or decoded: the still picture stays.
    failed: bool,
    /// Set when the player goes: a download still under way for it stops.
    gone: Arc<std::sync::atomic::AtomicBool>,
}

impl Drop for Player {
    fn drop(&mut self) {
        self.gone.store(true, std::sync::atomic::Ordering::Relaxed);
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
static FRAMES_LEFT_CARD: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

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
    let left_card = FRAMES_LEFT_CARD.load(std::sync::atomic::Ordering::Relaxed);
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
    let name: Vec<u16> = dll.encode_utf16().chain(Some(0)).collect();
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
        let (tx, rx) = crossbeam_channel::bounded(2);
        let http = shared.api.http().clone();
        let ui = shared.ctx.clone();
        let address = url.to_string();
        let decoder = if software_asked() {
            Decoder::Software
        } else {
            Decoder::Shared(gfx.device())
        };
        let gone = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let cancelled = gone.clone();
        let window = ui.clone();
        shared.rt.spawn(async move {
            if let Ok(path) = fetch(&http, &address, &cancelled).await {
                let _ = std::thread::Builder::new().name("video".into()).spawn(move || {
                    // An error ends the thread and drops `tx`, which the
                    // player sees as "no video".
                    if let Err(e) = decode(&path, max_w, decoder, &tx) {
                        crate::note!("the video wallpaper stopped: {:#}", e);
                        // Known from here on (see `obstacle`), and the
                        // interface is laid out again to say so.
                        if e.is::<OffCard>() && !FRAMES_LEFT_CARD.swap(true, std::sync::atomic::Ordering::Relaxed) {
                            crate::note!("the graphics card lists the VP9 decoder and hands the frames back in memory: video wallpapers stay still pictures until the launcher is started again");
                            window.request_repaint();
                        }
                    }
                });
            }
        });
        Self {
            url: url.to_string(),
            max_w,
            rx,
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
        self.gone.store(true, std::sync::atomic::Ordering::Relaxed);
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
                match self.rx.try_recv() {
                    Ok(f) => self.next = Some(f),
                    Err(TryRecvError::Empty) => {
                        // Still downloading, or the decoder is behind.
                        let wait = Duration::from_millis(if self.clock.is_some() { 8 } else { 40 });
                        return Animation { changed, next: Some(now + wait) };
                    }
                    Err(TryRecvError::Disconnected) => {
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
fn cache_path(url: &str) -> PathBuf {
    let d = Md5::digest(url.as_bytes());
    let name: String = d.iter().map(|b| format!("{:02x}", b)).collect();
    cache_dir().join("video").join(name + ".webm")
}

/// Download `url` to the cache unless it is there already. Given up when
/// `gone` says that nobody is waiting for it any more.
async fn fetch(http: &reqwest::Client, url: &str, gone: &std::sync::atomic::AtomicBool) -> Result<PathBuf> {
    // One at a time: a second player for the same video (the window has
    // been resized) waits for the first one's download and then finds the
    // file, and going through the games does not start a download for each.
    static ONE: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
    let _one = ONE.lock().await;
    let is_gone = || gone.load(std::sync::atomic::Ordering::Relaxed);
    if is_gone() {
        return Err(anyhow!("no longer wanted"));
    }
    let path = cache_path(url);
    let dir = path.parent().unwrap_or(&path).to_path_buf();
    if path.is_file() {
        // Mark it as used, so pruning keeps it.
        if let Ok(f) = std::fs::File::options().write(true).open(&path) {
            let _ = f.set_modified(SystemTime::now());
        }
        return Ok(path);
    }
    tokio::fs::create_dir_all(&dir).await?;
    // Another launcher running beside this one has its own.
    let part = path.with_extension(format!("{}.part", std::process::id()));
    // A video is tens of megabytes: as long as it takes on a slow line, as
    // long as it keeps coming.
    const QUIET: Duration = Duration::from_secs(20);
    let request = http.get(url).timeout(Duration::from_secs(3600)).send();
    let mut resp = tokio::time::timeout(QUIET, request).await??.error_for_status()?;
    let written: Result<()> = async {
        use tokio::io::AsyncWriteExt;
        let mut file = tokio::fs::File::create(&part).await?;
        let mut got = 0usize;
        while let Some(chunk) = tokio::time::timeout(QUIET, resp.chunk()).await?? {
            if is_gone() {
                return Err(anyhow!("no longer wanted"));
            }
            // An error page sent with "200 OK" must not be kept as the
            // video: it would be found there, and fail, at every start.
            if got == 0 && !chunk.starts_with(WEBM) {
                return Err(anyhow!("not a video"));
            }
            got += chunk.len();
            if got > LARGEST {
                return Err(anyhow!("the video is too large"));
            }
            file.write_all(&chunk).await?;
        }
        file.flush().await?;
        Ok(())
    }
    .await;
    if let Err(e) = written {
        let _ = tokio::fs::remove_file(&part).await;
        return Err(e);
    }
    tokio::fs::rename(&part, &path).await?;
    // A new video usually replaces an old one: drop those no longer shown.
    if let Ok(entries) = std::fs::read_dir(&dir) {
        for e in entries.flatten() {
            let old = e
                .metadata()
                .and_then(|m| m.modified())
                .ok()
                .and_then(|t| t.elapsed().ok())
                .is_some_and(|age| age > KEEP);
            if old && e.path() != path {
                let _ = std::fs::remove_file(e.path());
            }
        }
    }
    Ok(path)
}

/// Decode `path` over and over, sending frames until the receiver is gone.
#[cfg(windows)]
fn decode(path: &Path, max_w: u32, decoder: Decoder, tx: &Sender<Frame>) -> Result<()> {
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
fn decode(_path: &Path, _max_w: u32, _decoder: Decoder, _tx: &Sender<Frame>) -> Result<()> {
    Err(anyhow!("video wallpapers need Windows"))
}

#[cfg(windows)]
mod mf {
    use super::{Decoder, Frame, OffCard, Picture};
    use anyhow::{anyhow, bail, Context, Result};
    use crossbeam_channel::Sender;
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
    use windows::Win32::System::Variant::VT_I8;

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
            let reader = MFCreateSourceReaderFromURL(&HSTRING::from(path.as_os_str()), &attrs)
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
            let scaled = if w > max_w {
                (max_w & !1, ((h as u64 * max_w as u64 / w as u64) as u32 & !1).max(2))
            } else {
                (w, h)
            };
            let request = |w: u32, h: u32| -> Result<()> {
                let ty = MFCreateMediaType()?;
                ty.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
                ty.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_RGB32)?;
                ty.SetUINT64(&MF_MT_FRAME_SIZE, (w as u64) << 32 | h as u64)?;
                reader.SetCurrentMediaType(VIDEO, None, &ty)?;
                Ok(())
            };
            // Scaled if the system can; full size otherwise.
            if request(scaled.0, scaled.1).is_err() {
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

    pub unsafe fn run(path: &Path, max_w: u32, decoder: Decoder, tx: &Sender<Frame>) -> Result<()> {
        // Where the graphics card cannot do this, there is no video: having
        // the processor decode it instead would keep half a core busy for a
        // wallpaper.
        let mut reader = Reader::open(path, max_w, &decoder)?;
        let mut shown = 0u64;
        loop {
            match reader.next()? {
                Some(frame) => {
                    shown += 1;
                    if tx.send(frame).is_err() {
                        // Nobody is watching any more.
                        return Ok(());
                    }
                }
                None if shown == 0 => bail!("the video has no frames"),
                None => {
                    shown = 0;
                    // Back to the start; a file that cannot seek is opened again.
                    if reader.rewind().is_err() {
                        reader = Reader::open(path, max_w, &decoder)?;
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
    let (tx, rx) = crossbeam_channel::bounded(2);
    // Frames are read back into memory here, to be counted and saved.
    let decoder = if software { Decoder::Software } else { Decoder::Own };
    let worker = std::thread::spawn(move || decode(&path, max_w, decoder, &tx));
    let started = Instant::now();
    let mut last: Option<Frame> = None;
    let mut loops = 0;
    let mut frames = 0;
    for frame in rx.iter().take(count) {
        if last.as_ref().is_some_and(|l| frame.pts < l.pts) {
            loops += 1;
            println!("loop after {:.2} s of video", last.as_ref().map_or(0.0, |l| l.pts as f64 / 1e7));
        }
        frames += 1;
        last = Some(frame);
    }
    drop(rx);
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
}
