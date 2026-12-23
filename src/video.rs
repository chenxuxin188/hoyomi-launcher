//! Looping video wallpaper, decoded by Windows itself (Media Foundation), so
//! no decoder is shipped and no browser engine is involved. The official
//! videos are VP9 in WebM; Windows plays those through its "VP9 Video
//! Extensions" and "Web Media Extensions", which Windows 10 and 11 come with.
//! Where they are missing the player reports failure and the launcher keeps
//! the still wallpaper.
//!
//! A decoder thread hands frames to the UI through a two-frame queue: it
//! decodes just ahead of what is shown, and stops by itself whenever the UI
//! stops asking (window hidden, another page, a game running).

use crate::app::Shared;
use crate::util::cache_dir;
use anyhow::{anyhow, Context, Result};
use crossbeam_channel::{Receiver, Sender, TryRecvError};
use eframe::egui;
use md5::{Digest, Md5};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime};

/// Cached videos not shown for this long are deleted.
const KEEP: Duration = Duration::from_secs(30 * 24 * 3600);

pub struct Frame {
    /// Presentation time in 100 ns units, from the start of the video.
    pub pts: i64,
    pub image: egui::ColorImage,
}

pub struct Player {
    pub url: String,
    /// Frames are scaled down to this width while decoding.
    pub max_w: u32,
    rx: Receiver<Frame>,
    tex: Option<egui::TextureHandle>,
    next: Option<Frame>,
    /// A moment and the video time shown at it; later frames are timed from it.
    clock: Option<(Instant, i64)>,
    /// The video could not be downloaded or decoded: the still picture stays.
    failed: bool,
}

impl Player {
    /// Start playing `url`: downloaded once to the cache, then decoded in a loop.
    pub fn start(shared: &Arc<Shared>, url: &str, max_w: u32) -> Self {
        let (tx, rx) = crossbeam_channel::bounded(2);
        let http = shared.api.http().clone();
        let ctx = shared.ctx.clone();
        let address = url.to_string();
        shared.rt.spawn(async move {
            if let Ok(path) = fetch(&http, &address).await {
                let _ = std::thread::Builder::new().name("video".into()).spawn(move || {
                    let software = std::env::var_os("HOYOMI_VIDEO_SOFTWARE").is_some();
                    // An error ends the thread and drops `tx`, which the UI
                    // sees as "no video".
                    let _ = decode(&path, max_w, software, &tx);
                });
            }
            ctx.request_repaint();
        });
        Self {
            url: url.to_string(),
            max_w,
            rx,
            tex: None,
            next: None,
            clock: None,
            failed: false,
        }
    }

    /// The frame to show now, uploading a new one when its time has come.
    /// `None` until the first frame is ready. Call once per UI frame while
    /// the video is on screen.
    pub fn texture(&mut self, ctx: &egui::Context) -> Option<&egui::TextureHandle> {
        // egui wakes up one frame time early for a delayed repaint; ask for
        // that much more, or the UI would redraw at the monitor's rate while
        // it waits for a frame that comes 30 times a second.
        let early = Duration::try_from_secs_f32(ctx.input(|i| i.predicted_dt)).unwrap_or_default();
        let mut uploaded = false;
        while !self.failed {
            if self.next.is_none() {
                match self.rx.try_recv() {
                    Ok(f) => self.next = Some(f),
                    Err(TryRecvError::Empty) => {
                        // Still downloading, or the decoder is behind.
                        ctx.request_repaint_after(early + Duration::from_millis(10));
                        break;
                    }
                    Err(TryRecvError::Disconnected) => {
                        self.failed = true;
                        break;
                    }
                }
            }
            let Some(frame) = self.next.take() else { break };
            let now = Instant::now();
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
                ctx.request_repaint_after(early + (due - now));
                self.next = Some(frame);
                break;
            }
            if uploaded {
                // Two frames due at once: show the second on the next repaint.
                self.next = Some(frame);
                ctx.request_repaint();
                break;
            }
            if due.is_none() {
                self.clock = Some((now, frame.pts));
            }
            match &mut self.tex {
                Some(t) => t.set(frame.image, egui::TextureOptions::LINEAR),
                None => self.tex = Some(ctx.load_texture("video", frame.image, egui::TextureOptions::LINEAR)),
            }
            uploaded = true;
        }
        self.tex.as_ref()
    }
}
fn cache_path(url: &str) -> PathBuf {
    let d = Md5::digest(url.as_bytes());
    let name: String = d.iter().map(|b| format!("{:02x}", b)).collect();
    cache_dir().join("video").join(name + ".webm")
}

/// Download `url` to the cache unless it is there already.
async fn fetch(http: &reqwest::Client, url: &str) -> Result<PathBuf> {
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
    let part = path.with_extension("part");
    let mut resp = http.get(url).send().await?.error_for_status()?;
    {
        use tokio::io::AsyncWriteExt;
        let mut file = tokio::fs::File::create(&part).await?;
        while let Some(chunk) = resp.chunk().await? {
            file.write_all(&chunk).await?;
        }
        file.flush().await?;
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
fn decode(path: &Path, max_w: u32, software: bool, tx: &Sender<Frame>) -> Result<()> {
    use windows::Win32::Media::MediaFoundation::{MFShutdown, MFStartup, MFSTARTUP_LITE, MF_VERSION};
    use windows::Win32::System::Com::{CoInitializeEx, CoUninitialize, COINIT_MULTITHREADED};
    unsafe {
        let com = CoInitializeEx(None, COINIT_MULTITHREADED).is_ok();
        let res = match MFStartup(MF_VERSION, MFSTARTUP_LITE) {
            Ok(()) => {
                // Everything Media Foundation made is released inside `mf::run`,
                // before the shutdown.
                let res = mf::run(path, max_w, software, tx);
                let _ = MFShutdown();
                res
            }
            Err(e) => Err(anyhow!("Media Foundation is not available: {}", e)),
        };
        if com {
            CoUninitialize();
        }
        res
    }
}

#[cfg(not(windows))]
fn decode(_path: &Path, _max_w: u32, _software: bool, _tx: &Sender<Frame>) -> Result<()> {
    Err(anyhow!("video wallpapers need Windows"))
}

#[cfg(windows)]
mod mf {
    use super::Frame;
    use anyhow::{anyhow, bail, Context, Result};
    use crossbeam_channel::Sender;
    use eframe::egui::{Color32, ColorImage};
    use std::path::Path;
    use windows::core::{Interface, GUID, HSTRING};
    use windows::Win32::Foundation::HMODULE;
    use windows::Win32::Graphics::Direct3D::D3D_DRIVER_TYPE_HARDWARE;
    use windows::Win32::Graphics::Direct3D11::{
        D3D11CreateDevice, ID3D11Device, ID3D11Multithread, D3D11_CREATE_DEVICE_BGRA_SUPPORT,
        D3D11_CREATE_DEVICE_VIDEO_SUPPORT, D3D11_SDK_VERSION,
    };
    use windows::Win32::Media::MediaFoundation::*;
    use windows::Win32::System::Com::StructuredStorage::PROPVARIANT;
    use windows::Win32::System::Variant::VT_I8;

    const VIDEO: u32 = MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32;

    /// A device for the graphics card to decode and scale on. Without one
    /// (`None`) the processor does the work, which costs far more.
    unsafe fn gpu() -> Option<IMFDXGIDeviceManager> {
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
        let device = device?;
        // The decoder uses the device from its own threads.
        let _ = device.cast::<ID3D11Multithread>().ok()?.SetMultithreadProtected(true);
        let mut token = 0u32;
        let mut manager: Option<IMFDXGIDeviceManager> = None;
        MFCreateDXGIDeviceManager(&mut token, &mut manager).ok()?;
        let manager = manager?;
        manager.ResetDevice(&device, token).ok()?;
        Some(manager)
    }

    struct Reader {
        reader: IMFSourceReader,
        width: usize,
        height: usize,
        /// Row stride of a buffer that cannot say its own; negative when the
        /// rows are stored bottom-up.
        stride: isize,
    }

    impl Reader {
        unsafe fn open(path: &Path, max_w: u32, software: bool) -> Result<Self> {
            let mut attrs: Option<IMFAttributes> = None;
            MFCreateAttributes(&mut attrs, 4)?;
            let attrs = attrs.ok_or_else(|| anyhow!("no attribute store"))?;
            // Lets the reader convert to RGB and scale by itself.
            attrs.SetUINT32(&MF_SOURCE_READER_ENABLE_ADVANCED_VIDEO_PROCESSING, 1)?;
            if !software {
                if let Some(manager) = gpu() {
                    attrs.SetUnknown(&MF_SOURCE_READER_D3D_MANAGER, &manager)?;
                    attrs.SetUINT32(&MF_READWRITE_ENABLE_HARDWARE_TRANSFORMS, 1)?;
                }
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
                    return Ok(Some(Frame {
                        pts,
                        image: self.image(&sample)?,
                    }));
                }
                if flags & MF_SOURCE_READERF_ENDOFSTREAM.0 as u32 != 0 {
                    return Ok(None);
                }
                // A gap in the stream: nothing to show for it.
            }
        }

        unsafe fn image(&self, sample: &IMFSample) -> Result<ColorImage> {
            let (w, h) = (self.width, self.height);
            let buffer = sample.ConvertToContiguousBuffer()?;
            let mut pixels: Vec<Color32> = Vec::with_capacity(w * h);
            // Rows are B, G, R and an unused byte per pixel.
            let mut copy = |top: *const u8, pitch: isize| {
                for y in 0..h as isize {
                    let row = std::slice::from_raw_parts(top.offset(y * pitch), w * 4);
                    pixels.extend(row.chunks_exact(4).map(|p| Color32::from_rgb(p[2], p[1], p[0])));
                }
            };
            if let Ok(planar) = buffer.cast::<IMF2DBuffer>() {
                // Knows where the top row is and how far apart the rows are.
                let mut top = std::ptr::null_mut();
                let mut pitch = 0i32;
                planar.Lock2D(&mut top, &mut pitch)?;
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

    pub unsafe fn run(path: &Path, max_w: u32, software: bool, tx: &Sender<Frame>) -> Result<()> {
        let mut reader = Reader::open(path, max_w, software)?;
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
                        reader = Reader::open(path, max_w, software)?;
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
    let worker = std::thread::spawn(move || decode(&path, max_w, software, &tx));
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
    println!(
        "{} frames of {}x{} in {:.2} s ({:.0} per second), {} loop(s), last at {:.2} s, {}",
        frames,
        last.image.size[0],
        last.image.size[1],
        elapsed.as_secs_f64(),
        frames as f64 / elapsed.as_secs_f64(),
        loops,
        last.pts as f64 / 1e7,
        if software { "processor" } else { "graphics card if available" },
    );
    if let Some(png) = args.get(3) {
        let raw: Vec<u8> = last.image.pixels.iter().flat_map(|p| [p.r(), p.g(), p.b(), 255]).collect();
        image::save_buffer(png, &raw, last.image.size[0] as u32, last.image.size[1] as u32, image::ColorType::Rgba8)?;
    }
    Ok(())
}
