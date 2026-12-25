//! Remote images: downloaded once to a disk cache, decoded off the UI thread,
//! uploaded as GPU textures on demand and dropped when no longer shown.
//!
//! A wallpaper takes tens of megabytes while it is unpacked and made to
//! fit the window. The large pictures are therefore unpacked one at a
//! time, one that nobody waits for any more is not unpacked at all, and
//! one that is too large is made smaller with nothing beside it but the
//! result (see `decode`). A picture that lies on another one is fetched
//! beside it and unpacked after it (see `Textures::get_in_turn`).

use crate::app::Shared;
use crate::util::cache_dir;
use anyhow::Result;
use md5::{Digest, Md5};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime};

/// An image nobody has looked at for this long is deleted from the cache.
const KEEP: Duration = Duration::from_secs(30 * 24 * 3600);
/// How soon an image that could not be loaded is tried again.
const RETRY: Duration = Duration::from_secs(30);
/// Images up to this size are the small ones every page shows (the games'
/// icons); they are kept when the larger ones of one game are dropped.
pub const SMALL: u32 = 256;

struct Slot {
    /// What there is to draw, if anything yet.
    texture: Option<egui::TextureHandle>,
    /// The largest size it has been asked for at.
    max_dim: u32,
    /// The size what there is to draw was decoded for.
    have: u32,
    /// The picture is no larger than that anyway: asking for more would
    /// bring the same again.
    whole: bool,
    /// A load is on its way, or the fetching that goes before one.
    loading: bool,
    /// Its file is in the cache, as far as is known: there is nothing to
    /// fetch ahead of its turn to be unpacked.
    fetched: bool,
    failed: Option<Instant>,
}

/// What is to begin for a picture that has been asked for.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Begin {
    Nothing,
    /// Its file is fetched into the cache, and nothing of it unpacked.
    Fetch,
    /// It is loaded: fetched if it has to be, and unpacked.
    Load,
}

impl Slot {
    /// What is to begin now that the picture is asked for at `max_dim`.
    /// `unpack`: it may be unpacked; where it may not yet, there is only
    /// its file to see to, once.
    fn begin(&self, max_dim: u32, unpack: bool) -> Begin {
        // A larger one that could not be had is tried for again like a
        // first one; what there is stays on show meanwhile.
        let lacking = match &self.texture {
            Some(_) => max_dim > self.have && !self.whole,
            None => true,
        };
        let wanted = lacking && !self.loading && self.failed.is_none_or(|at| at.elapsed() >= RETRY);
        match (wanted, unpack) {
            (false, _) => Begin::Nothing,
            (true, true) => Begin::Load,
            (true, false) if self.fetched => Begin::Nothing,
            (true, false) => Begin::Fetch,
        }
    }
}

/// A decoded image, and whether it is all of the picture (not scaled down).
type Loaded = (egui::ColorImage, bool);

/// What became of what was begun for a picture.
enum Outcome {
    Loaded(Loaded),
    /// Its file is in the cache.
    Fetched,
    Failed,
}

pub struct Textures {
    map: HashMap<String, Slot>,
    tx: crossbeam_channel::Sender<(String, u32, Outcome)>,
    rx: crossbeam_channel::Receiver<(String, u32, Outcome)>,
    /// How often the large pictures have been dropped. A load of one that
    /// was begun before the last time is for a picture nobody waits for
    /// any more: see `waited_for`.
    drops: Arc<AtomicU64>,
}

impl Textures {
    pub fn new() -> Self {
        let (tx, rx) = crossbeam_channel::unbounded();
        Self {
            map: HashMap::new(),
            tx,
            rx,
            drops: Arc::new(AtomicU64::new(0)),
        }
    }

    /// Get the texture for `url`, starting a background load on first use.
    /// Images larger than `max_dim` are downscaled to save memory; one that
    /// was loaded for a smaller size is loaded again for this one (the window
    /// has grown), and shown as it is until that is done.
    pub fn get(&mut self, shared: &Arc<Shared>, url: &str, max_dim: u32) -> Option<egui::TextureHandle> {
        self.ask(shared, url, max_dim, true)
    }

    /// As `get`, for a picture that lies on another one (the overlay on a
    /// wallpaper). Until it is its `turn`, which is when the one under it
    /// is there or will not come, nothing of it is unpacked: the large
    /// pictures are unpacked one at a time, and the one under it is not
    /// the one to wait. Its file is fetched meanwhile where the cache has
    /// none: over a slow line the two arrive side by side, and the wait
    /// for this one does not begin when that one's is over.
    pub fn get_in_turn(&mut self, shared: &Arc<Shared>, url: &str, max_dim: u32, turn: bool) -> Option<egui::TextureHandle> {
        self.ask(shared, url, max_dim, turn)
    }

    fn ask(&mut self, shared: &Arc<Shared>, url: &str, max_dim: u32, unpack: bool) -> Option<egui::TextureHandle> {
        if url.is_empty() {
            return None;
        }
        let slot = self.map.entry(url.to_string()).or_insert(Slot {
            texture: None,
            max_dim,
            have: 0,
            whole: false,
            loading: false,
            fetched: false,
            failed: None,
        });
        let begin = slot.begin(max_dim, unpack);
        if begin != Begin::Nothing {
            slot.loading = true;
            slot.failed = None;
            slot.max_dim = slot.max_dim.max(max_dim);
            let max_dim = slot.max_dim;
            // HOYOMI_DEBUG_SLOW_IMAGES=<milliseconds>: the large pictures
            // take that much longer to arrive, as over a slow line (for
            // looking at what is shown meanwhile). Not a second time for
            // one whose file was fetched ahead.
            let wait = slow().filter(|_| max_dim > SMALL && !slot.fetched);
            let waited_for = waited_for(&self.drops, max_dim);
            let tx = self.tx.clone();
            let http = shared.api.http().clone();
            let ctx = shared.ctx.clone();
            let url = url.to_string();
            shared.rt.spawn(async move {
                if let Some(wait) = wait {
                    tokio::time::sleep(wait).await;
                }
                let outcome = match begin {
                    Begin::Load => match load_image(&http, &url, max_dim, waited_for.clone()).await {
                        Ok(Some(loaded)) => Outcome::Loaded(loaded),
                        // Left unpacked: nobody waits for it.
                        Ok(None) => return,
                        Err(_) => Outcome::Failed,
                    },
                    _ => match fetch(&http, &url).await {
                        Ok(()) => Outcome::Fetched,
                        Err(_) => Outcome::Failed,
                    },
                };
                // What has been dropped meanwhile has no use for the
                // answer. And where the same picture has been asked for
                // anew, that is a load of its own: word that this one
                // failed would be taken for word of that one.
                if !waited_for() {
                    return;
                }
                let _ = tx.send((url, max_dim, outcome));
                ctx.request_repaint();
            });
        }
        slot.texture.clone()
    }

    /// Whether there is nothing to draw for `url` and, for now, nothing
    /// on its way: it has no address, or could not be loaded when last
    /// tried. Something shown in its place meanwhile need not be kept.
    pub fn failed(&self, url: &str) -> bool {
        url.is_empty() || self.map.get(url).is_some_and(|slot| slot.texture.is_none() && slot.failed.is_some())
    }

    /// Upload finished images. Call once per frame.
    pub fn poll(&mut self, ctx: &egui::Context) {
        while let Ok((url, max_dim, outcome)) = self.rx.try_recv() {
            // Ignore results for images that were evicted while loading.
            let Some(slot) = self.map.get_mut(&url) else { continue };
            slot.loading = false;
            match outcome {
                Outcome::Loaded((image, whole)) => {
                    slot.texture = Some(ctx.load_texture(&url, image, egui::TextureOptions::LINEAR));
                    slot.have = max_dim;
                    slot.whole = whole;
                    slot.fetched = true;
                }
                // It waits in the cache for its turn to be unpacked.
                Outcome::Fetched => slot.fetched = true,
                // What was shown before, if anything, stays.
                Outcome::Failed => slot.failed = Some(Instant::now()),
            }
        }
    }

    /// Drop every texture.
    pub fn clear(&mut self) {
        self.map.clear();
        self.drops.fetch_add(1, Ordering::Relaxed);
    }

    /// Drop the large textures (used when switching game, to keep memory
    /// low). The icons stay: every page shows them, and loading them anew
    /// would have them blink.
    pub fn clear_large(&mut self) {
        self.map.retain(|_, slot| slot.max_dim <= SMALL);
        self.drops.fetch_add(1, Ordering::Relaxed);
    }
}

impl Drop for Textures {
    /// The window is gone (closed to the tray): what was on its way for it
    /// is waited for by nobody.
    fn drop(&mut self) {
        self.drops.fetch_add(1, Ordering::Relaxed);
    }
}

/// For a load of a picture at `max_dim` that begins now: whether it is
/// still waited for, to be asked as the load goes on. `drops` counts how
/// often the large pictures have been dropped: a large one is not waited
/// for once they have been again (the user has gone on to another game,
/// or closed the window); the games' icons always are.
fn waited_for(drops: &Arc<AtomicU64>, max_dim: u32) -> impl Fn() -> bool + Clone + Send + 'static {
    let drops = drops.clone();
    let begun = drops.load(Ordering::Relaxed);
    move || max_dim <= SMALL || drops.load(Ordering::Relaxed) == begun
}

fn cache_path(url: &str) -> PathBuf {
    let d = Md5::digest(url.as_bytes());
    let name: String = d.iter().map(|b| format!("{:02x}", b)).collect();
    cache_dir().join("img").join(name)
}

/// See HOYOMI_DEBUG_SLOW_IMAGES in `Textures::get`.
fn slow() -> Option<Duration> {
    static SLOW: std::sync::OnceLock<Option<Duration>> = std::sync::OnceLock::new();
    *SLOW.get_or_init(|| Some(Duration::from_millis(std::env::var("HOYOMI_DEBUG_SLOW_IMAGES").ok()?.parse().ok()?)))
}

/// Mark a cached file as used, for `prune`. At most once a day: this is
/// a write to the disk for something that was only read.
fn touch(path: &Path) {
    let age = std::fs::metadata(path).and_then(|m| m.modified()).ok().and_then(|t| t.elapsed().ok());
    if age.is_some_and(|age| age > Duration::from_secs(24 * 3600)) {
        if let Ok(f) = std::fs::File::options().write(true).open(path) {
            let _ = f.set_modified(SystemTime::now());
        }
    }
}

/// Delete what has been in the cache unused for long. Images come and go
/// with every version of every game, and nothing else ever removes them.
pub fn prune() {
    for (folder, keep) in [("img", KEEP), ("api", KEEP), ("video", KEEP)] {
        prune_dir(&cache_dir().join(folder), keep);
    }
}

fn prune_dir(dir: &Path, keep: Duration) -> usize {
    let mut removed = 0;
    for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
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

/// Pictures wider or taller than this are not decoded: a few kilobytes of
/// PNG can unpack to hundreds of megabytes, several at a time.
const LARGEST_SIDE: u32 = 8192;
/// And files longer than this are not downloaded (wallpapers are 1-3 MB).
const LARGEST_FILE: usize = 32 << 20;

/// Pictures of more pixels than this (the wallpapers and the overlays on
/// them: 2560x1440) are unpacked one at a time.
const LARGE_PIXELS: u64 = 1 << 20;

/// Does `work`, the unpacking of a picture of `pixels` pixels. A large one
/// takes tens of megabytes until it has been made to fit the window, and
/// waits here for the one before it: side by side, a wallpaper and its
/// overlay took the launcher past a hundred megabytes for a moment at
/// every start and every change of game. Banners and icons wait for
/// nobody. Only for threads that may wait (the pool for blocking work).
fn in_turn<T>(pixels: u64, work: impl FnOnce() -> T) -> T {
    static LARGE: parking_lot::Mutex<()> = parking_lot::Mutex::new(());
    let _one = (pixels > LARGE_PIXELS).then(|| LARGE.lock());
    work()
}

/// How wide and high the picture in `bytes` says it is where it begins,
/// if it is a picture and not too large to be one for a launcher. Nothing
/// of it is unpacked for this.
fn dimensions(bytes: &[u8]) -> Result<(u32, u32)> {
    let (w, h) = image::ImageReader::new(std::io::Cursor::new(bytes)).with_guessed_format()?.into_dimensions()?;
    if w > LARGEST_SIDE || h > LARGEST_SIDE {
        anyhow::bail!("a picture of {}x{} is too large", w, h);
    }
    Ok((w, h))
}

/// The picture in `bytes`, no wider or taller than `max_dim`. `None`: when
/// its turn came, `wanted` said that nobody waits for it any more, and it
/// was left as it is.
///
/// Beside the picture as it is unpacked there is only ever the result:
/// made smaller by the `image` crate, a wallpaper went by way of a copy in
/// floating point of sixteen bytes a pixel, 44 MB for a window 1920 wide.
fn decode(bytes: &[u8], max_dim: u32, wanted: impl FnOnce() -> bool) -> Result<Option<Loaded>> {
    let (w, h) = dimensions(bytes)?;
    in_turn(w as u64 * h as u64, || {
        if !wanted() {
            return Ok(None);
        }
        let picture = as_drawn(image::load_from_memory(bytes)?);
        let ([w, h], most) = (picture.size, max_dim.max(1) as usize);
        let whole = w <= most && h <= most;
        // How many times too large it is. Where that is a whole number
        // (2560 wide for a window of 1280, an icon of 96 drawn at 48), the
        // mean of every block of that many pixels each way is the exact
        // answer, and what the graphics card made of such a picture drawn
        // at that size. Every other size is for the filter.
        let times = w.div_ceil(most).max(h.div_ceil(most));
        let evenly = w % times == 0 && h % times == 0 && (w / times == most || h / times == most);
        let size = if whole || evenly { [w / times, h / times] } else { fitted([w, h], most) };
        let pixels = if whole || evenly { block_means(&picture, times) } else { filtered(&picture, size) };
        Ok(Some((egui::ColorImage { size, pixels }, whole)))
    })
}

/// A picture unpacked: rows of `channels` bytes a pixel, `size` pixels
/// wide and high. See `as_drawn`.
struct Unpacked {
    raw: Vec<u8>,
    channels: usize,
    size: [usize; 2],
}

impl Unpacked {
    /// A pixel of the result, of what was worked out for each channel.
    fn colour(&self, of: impl Fn(usize) -> u8) -> egui::Color32 {
        egui::Color32::from_rgba_premultiplied(of(0), of(1), of(2), if self.channels == 4 { of(3) } else { 255 })
    }
}

/// `img` with its colours as they are drawn: three bytes a pixel where
/// nothing in it is transparent (the wallpapers: no copy with a fourth is
/// made of those), else four, the colour with its transparency already in
/// it. A picture is made smaller in this form, so that a transparent
/// pixel, whatever colour it has on paper, does not tint the edge it is
/// next to: it is what the graphics card makes of four pixels drawn as one.
fn as_drawn(img: image::DynamicImage) -> Unpacked {
    let size = [img.width() as usize, img.height() as usize];
    match img {
        image::DynamicImage::ImageRgb8(rgb) => Unpacked { raw: rgb.into_raw(), channels: 3, size },
        other => {
            let mut raw = other.into_rgba8().into_raw();
            for pixel in raw.as_chunks_mut::<4>().0 {
                let [r, g, b, a] = *pixel;
                *pixel = egui::Color32::from_rgba_unmultiplied(r, g, b, a).to_array();
            }
            Unpacked { raw, channels: 4, size }
        }
    }
}

/// The pixels of `picture` made `times` times smaller each way, which its
/// sides are multiples of: each the mean of a block of `times` x `times`.
fn block_means(picture: &Unpacked, times: usize) -> Vec<egui::Color32> {
    let channels = picture.channels;
    if times == 1 {
        return picture.raw.chunks_exact(channels).map(|pixel| picture.colour(|c| pixel[c])).collect();
    }
    let [w, h] = picture.size.map(|side| side / times);
    let row = w * times * channels;
    let count = (times * times) as u64;
    let mut out = Vec::with_capacity(w * h);
    let mut sums = vec![[0u64; 4]; w];
    for rows in picture.raw.chunks_exact(row * times) {
        sums.fill([0; 4]);
        for row in rows.chunks_exact(row) {
            for (sum, block) in sums.iter_mut().zip(row.chunks_exact(times * channels)) {
                for pixel in block.chunks_exact(channels) {
                    for (sum, value) in sum.iter_mut().zip(pixel) {
                        *sum += *value as u64;
                    }
                }
            }
        }
        out.extend(sums.iter().map(|sum| picture.colour(|c| ((sum[c] + count / 2) / count) as u8)));
    }
    out
}

/// The size of a picture of `size` made to fit a square of `most` pixels
/// with its shape kept.
fn fitted([w, h]: [usize; 2], most: usize) -> [usize; 2] {
    let scale = (most as f64 / w as f64).min(most as f64 / h as f64);
    [w, h].map(|side| ((side as f64 * scale).round() as usize).max(1))
}

/// For making a row of `from` pixels one of `to`: for each pixel of the
/// result, the first of the row that goes into it, and how much of that
/// one and of each after it. The nearer, the more: a triangle as wide as
/// the pixels of the result lie apart, to either side (what the `image`
/// crate calls `FilterType::Triangle`, and worked out as it does there).
fn shares(from: usize, to: usize) -> Vec<(usize, Vec<f32>)> {
    let apart = from as f32 / to as f32;
    let reach = apart.max(1.0);
    (0..to)
        .map(|at| {
            let centre = (at as f32 + 0.5) * apart;
            let first = ((centre - reach).floor() as i64).clamp(0, from as i64 - 1);
            let end = ((centre + reach).ceil() as i64).clamp(first + 1, from as i64);
            let mut shares: Vec<f32> = (first..end).map(|i| (1.0 - ((i as f32 - (centre - 0.5)) / reach).abs()).max(0.0)).collect();
            let all: f32 = shares.iter().sum();
            shares.iter_mut().for_each(|share| *share /= all);
            (first as usize, shares)
        })
        .collect()
}

/// The pixels of `picture` made to be of the size `to`, which is smaller
/// by no whole number of times: each a mean of those around the place it
/// takes, weighted by `shares`. Row by row: a row of the picture is made
/// narrower when a row of the result is first made of it, and let go
/// after the last that is. Nothing as large as the picture is made on the
/// way.
fn filtered(picture: &Unpacked, to: [usize; 2]) -> Vec<egui::Color32> {
    let (channels, [w, h]) = (picture.channels, picture.size);
    let (across, down) = (shares(w, to[0]), shares(h, to[1]));
    let narrowed = |y: usize, into: &mut Vec<f32>| {
        let row = &picture.raw[y * w * channels..][..w * channels];
        into.clear();
        for (first, shares) in &across {
            let mut sums = [0f32; 4];
            for (pixel, share) in row[first * channels..].chunks_exact(channels).zip(shares) {
                for (sum, value) in sums.iter_mut().zip(pixel) {
                    *sum += *value as f32 * share;
                }
            }
            into.extend_from_slice(&sums[..channels]);
        }
    };
    let mut out = Vec::with_capacity(to[0] * to[1]);
    // The narrowed rows in use, from row `top` of the picture on.
    let (mut rows, mut top) = (std::collections::VecDeque::<Vec<f32>>::new(), 0);
    let mut spare = Vec::new();
    let mut sums = vec![0f32; to[0] * channels];
    for (first, shares) in &down {
        while top < *first {
            if let Some(done) = rows.pop_front() {
                spare = done;
            }
            top += 1;
        }
        while top + rows.len() < first + shares.len() {
            let mut row = std::mem::take(&mut spare);
            narrowed(top + rows.len(), &mut row);
            rows.push_back(row);
        }
        sums.fill(0.0);
        for (row, share) in rows.iter().zip(shares) {
            for (sum, value) in sums.iter_mut().zip(row) {
                *sum += value * share;
            }
        }
        out.extend(sums.chunks_exact(channels).map(|pixel| picture.colour(|c| pixel[c].round().clamp(0.0, 255.0) as u8)));
    }
    out
}

/// The picture at `url` for `max_dim`, from the cache or the server.
/// `None`: `wanted` said that nobody waits for it any more before it was
/// unpacked.
async fn load_image(http: &reqwest::Client, url: &str, max_dim: u32, wanted: impl FnOnce() -> bool + Send + 'static) -> Result<Option<Loaded>> {
    let path = cache_path(url);
    if let Ok(bytes) = tokio::fs::read(&path).await {
        let cached = path.clone();
        let loaded = tokio::task::spawn_blocking(move || {
            let loaded = decode(&bytes, max_dim, wanted);
            match &loaded {
                Ok(Some(_)) => touch(&cached),
                // Not looked at: as good as it was.
                Ok(None) => {}
                // Cut short or damaged: of no use now or later, and in the
                // way of the download that follows.
                Err(_) => drop(std::fs::remove_file(&cached)),
            }
            loaded
        })
        .await?;
        if let Ok(loaded) = loaded {
            return Ok(loaded);
        }
    }
    let bytes = crate::api::body(http.get(url).send().await?.error_for_status()?, LARGEST_FILE).await?;
    tokio::task::spawn_blocking(move || {
        // Unpacked whether or not somebody still waits for it: it has been
        // fetched, and is kept for the next time only once it is known to
        // be a picture. Put in place whole: another load of the same image
        // must not read half of it.
        let loaded = decode(&bytes, max_dim, || true)?;
        store(&path, &bytes);
        Ok(loaded)
    })
    .await?
}

/// Puts `bytes`, the file of a picture, in the cache at `path`.
fn store(path: &Path, bytes: &[u8]) {
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let _ = crate::util::write_temp_then_rename(path, bytes);
}

/// Sees to it that the file of the picture at `url` is in the cache,
/// unpacking nothing of it: see `Textures::get_in_turn`.
async fn fetch(http: &reqwest::Client, url: &str) -> Result<()> {
    let path = cache_path(url);
    if tokio::fs::try_exists(&path).await.unwrap_or(false) {
        return Ok(());
    }
    let bytes = crate::api::body(http.get(url).send().await?.error_for_status()?, LARGEST_FILE).await?;
    tokio::task::spawn_blocking(move || fetched(&path, &bytes)).await?
}

/// Keeps `bytes`, fetched ahead of its turn, in the cache at `path` if it
/// begins as a picture does. Whether all of it is one shows when it is
/// unpacked: what is not goes from the cache then (see `load_image`).
fn fetched(path: &Path, bytes: &[u8]) -> Result<()> {
    dimensions(bytes)?;
    store(path, bytes);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn png(w: u32, h: u32) -> Vec<u8> {
        file(&image::RgbaImage::from_pixel(w, h, image::Rgba([10, 20, 30, 255])))
    }

    /// `picture` as the PNG file of it.
    fn file<P>(picture: &image::ImageBuffer<P, Vec<u8>>) -> Vec<u8>
    where
        P: image::PixelWithColorType + image::Pixel<Subpixel = u8>,
    {
        let mut out = std::io::Cursor::new(Vec::new());
        picture.write_to(&mut out, image::ImageFormat::Png).unwrap();
        out.into_inner()
    }

    /// A picture somebody waits for.
    fn unpack(bytes: &[u8], max_dim: u32) -> Result<Loaded> {
        Ok(decode(bytes, max_dim, || true)?.expect("it is waited for"))
    }

    #[test]
    fn a_picture_is_scaled_down_only_when_it_has_to_be() {
        let (small, whole) = unpack(&png(64, 32), 128).unwrap();
        assert_eq!((small.size, whole), ([64, 32], true));
        let (scaled, whole) = unpack(&png(400, 200), 128).unwrap();
        assert_eq!((scaled.size, whole), ([128, 64], false));
        // Asked for larger later, it comes larger.
        let (larger, whole) = unpack(&png(400, 200), 1024).unwrap();
        assert_eq!((larger.size, whole), ([400, 200], true));
        assert!(unpack(b"not a picture", 128).is_err());
        // Too large to be a picture for a launcher: refused by its header,
        // before any of it is unpacked.
        let err = unpack(&png(LARGEST_SIDE + 1, 1), 128).unwrap_err().to_string();
        assert!(err.contains("too large"), "{}", err);
        assert!(unpack(&png(LARGEST_SIDE, 1), 128).is_ok());
        assert!(unpack(&png(64, 32)[..40], 128).is_err(), "cut short");
    }

    #[test]
    fn a_wallpaper_comes_out_at_the_size_of_the_window() {
        let colour = egui::Color32::from_rgb(10, 20, 30);
        // Twice too large: the mean of every four pixels, which of one
        // colour is that colour.
        let (half, whole) = unpack(&png(2560, 1440), 1280).unwrap();
        assert_eq!((half.size, whole), ([1280, 720], false));
        assert!(half.pixels.iter().all(|p| *p == colour));
        // Not a whole number of times too large: by the filter, as before.
        let (most, whole) = unpack(&png(2560, 1440), 1920).unwrap();
        assert_eq!((most.size, whole, most.pixels[1920 * 540 + 960]), ([1920, 1080], false, colour));
        // As large as the window, or smaller: as it is.
        let (all, whole) = unpack(&png(2560, 1440), 2560).unwrap();
        assert_eq!((all.size, whole, all.pixels.len()), ([2560, 1440], true, 2560 * 1440));
        // The icons of the games, for the rail at 100 % and at 125 %.
        assert_eq!(unpack(&png(96, 96), 48).unwrap().0.size, [48, 48]);
        assert_eq!(unpack(&png(96, 96), 60).unwrap().0.size, [60, 60]);
        // What would not come out at the size asked for is left to the
        // filter, which makes it that size.
        assert_eq!(unpack(&png(300, 200), 128).unwrap().0.size, [128, 85]);
    }

    #[test]
    fn a_picture_made_smaller_evenly_is_the_mean_of_its_blocks() {
        use egui::Color32;
        use image::{Rgb, Rgba};
        // Four blocks of 2 x 2: mixed colours, red beside transparent
        // green, one colour, and nothing at all.
        let mut picture = image::RgbaImage::from_pixel(4, 4, Rgba([10, 20, 30, 255]));
        for (x, y, pixel) in [(0, 0, [0, 0, 0, 255]), (1, 0, [255, 255, 255, 255]), (0, 1, [10, 20, 30, 255]), (1, 1, [1, 2, 4, 255])] {
            picture.put_pixel(x, y, Rgba(pixel));
        }
        for (x, y, pixel) in [(2, 0, [255, 0, 0, 255]), (3, 0, [0, 255, 0, 0]), (2, 1, [0, 255, 0, 0]), (3, 1, [255, 0, 0, 255])] {
            picture.put_pixel(x, y, Rgba(pixel));
        }
        for (x, y) in [(2, 2), (3, 2), (2, 3), (3, 3)] {
            picture.put_pixel(x, y, Rgba([200, 100, 50, 0]));
        }
        let (half, whole) = unpack(&file(&picture), 2).unwrap();
        assert_eq!((half.size, whole), ([2, 2], false));
        assert_eq!(half.pixels[0], Color32::from_rgb(67, 69, 72), "266, 277 and 289 by four, rounded");
        // Half as much red, half as opaque, and no green from the pixels
        // that are not there.
        assert_eq!(half.pixels[1], Color32::from_rgba_premultiplied(128, 0, 0, 128));
        assert_eq!(half.pixels[2], Color32::from_rgb(10, 20, 30));
        assert_eq!(half.pixels[3], Color32::TRANSPARENT);

        // Without transparency, and three times too large.
        let mut plain = image::RgbImage::from_pixel(6, 3, Rgb([9, 9, 9]));
        for x in 3..6 {
            plain.put_pixel(x, 1, Rgb([90, 0, 255]));
        }
        let (third, _) = unpack(&file(&plain), 2).unwrap();
        assert_eq!(third.size, [2, 1]);
        assert_eq!(third.pixels, [Color32::from_rgb(9, 9, 9), Color32::from_rgb(36, 6, 91)]);
    }

    #[test]
    fn a_picture_made_smaller_unevenly_is_what_the_filter_makes_of_it() {
        use image::imageops::FilterType::Triangle;
        // Held against the `image` crate's own, whose place `filtered`
        // takes: the same but for the last rounding, on pictures of noise,
        // where nothing evens out.
        let mut seed = 7u32;
        let mut noise = move || {
            seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
            (seed >> 24) as u8
        };
        let same = |ours: &egui::ColorImage, theirs: &image::RgbaImage, what: &str| {
            assert_eq!(ours.size, [theirs.width() as usize, theirs.height() as usize], "{}", what);
            for (at, (ours, theirs)) in ours.pixels.iter().zip(theirs.pixels()).enumerate() {
                let apart = ours.to_array().iter().zip(theirs.0).map(|(a, b)| a.abs_diff(b)).max();
                assert!(apart <= Some(1), "{}, pixel {}: {:?} and {:?}", what, at, ours, theirs);
            }
        };
        for (w, h) in [(323, 211), (211, 323)] {
            let plain = image::RgbImage::from_fn(w, h, |_, _| image::Rgb([noise(), noise(), noise()]));
            // With transparency, the filter works on the colours as they
            // are drawn.
            let clear = image::RgbaImage::from_fn(w, h, |_, _| image::Rgba([noise(), noise(), noise(), noise()]));
            let mut drawn = clear.clone();
            for pixel in drawn.pixels_mut() {
                let [r, g, b, a] = pixel.0;
                pixel.0 = egui::Color32::from_rgba_unmultiplied(r, g, b, a).to_array();
            }
            // A little smaller, less than half, and many times smaller.
            for most in [322, 200, 128, 61, 7] {
                let what = format!("{}x{} to {}", w, h, most);
                let (ours, whole) = unpack(&file(&plain), most).unwrap();
                assert!(!whole);
                same(&ours, &image::DynamicImage::ImageRgb8(plain.clone()).resize(most, most, Triangle).to_rgba8(), &what);
                let (ours, _) = unpack(&file(&clear), most).unwrap();
                same(&ours, &image::DynamicImage::ImageRgba8(drawn.clone()).resize(most, most, Triangle).to_rgba8(), &what);
            }
        }
        // Each pixel of the result is made of whole shares of the picture.
        for (from, to) in [(2560, 1920), (1440, 1080), (96, 60), (323, 7), (8192, 1)] {
            let shares = shares(from, to);
            assert_eq!(shares.len(), to);
            for (first, shares) in shares {
                assert!(first + shares.len() <= from && !shares.is_empty());
                assert!((shares.iter().sum::<f32>() - 1.0).abs() < 1e-4);
            }
        }
    }

    #[test]
    fn a_large_picture_nobody_waits_for_is_not_unpacked() {
        let wallpaper = png(2560, 1440);
        assert!(decode(&wallpaper, 1280, || false).unwrap().is_none());
        assert!(decode(&wallpaper, 1280, || true).unwrap().is_some());
        // What is no picture is still told apart: it goes from the cache.
        assert!(decode(b"not a picture", 1280, || false).is_err());

        // The large ones are no longer waited for once they have been
        // dropped, whichever way; the icons always are.
        let mut textures = Textures::new();
        let (wallpaper, icon) = (waited_for(&textures.drops, 1280), waited_for(&textures.drops, SMALL));
        assert!(wallpaper() && icon());
        textures.clear_large();
        assert!(!wallpaper() && icon());
        // One asked for after that is waited for, until the next time.
        let next = waited_for(&textures.drops, 1920);
        assert!(next() && !wallpaper());
        textures.clear();
        assert!(!next() && icon());
        // Nor is one that was for a window since closed.
        let last = waited_for(&textures.drops, 1920);
        drop(textures);
        assert!(!last() && icon());
    }

    #[test]
    fn a_picture_that_lies_on_another_is_fetched_beside_it_and_unpacked_after_it() {
        // As `Textures::ask` makes it for a picture first asked for.
        let slot = || Slot {
            texture: None,
            max_dim: 1280,
            have: 0,
            whole: false,
            loading: false,
            fetched: false,
            failed: None,
        };
        // A picture by itself (the wallpaper) is loaded at once.
        assert_eq!(slot().begin(1280, true), Begin::Load);
        // The overlay, while the wallpaper is not there: its file is seen
        // to, and that once.
        let mut overlay = slot();
        assert_eq!(overlay.begin(1280, false), Begin::Fetch);
        overlay.loading = true;
        assert_eq!(overlay.begin(1280, false), Begin::Nothing);
        // Its turn comes while the file is on its way: no second request
        // beside that one.
        assert_eq!(overlay.begin(1280, true), Begin::Nothing);
        // In the cache, and the wallpaper still not there: it waits, with
        // nothing unpacked and nothing asked of the server again.
        (overlay.loading, overlay.fetched) = (false, true);
        assert_eq!(overlay.begin(1280, false), Begin::Nothing);
        // The wallpaper is there (or will not come): now it is unpacked.
        assert_eq!(overlay.begin(1280, true), Begin::Load);

        // What could not be fetched is not asked for again at once, in
        // its turn or out of it.
        let mut failed = slot();
        failed.failed = Some(Instant::now());
        assert_eq!((failed.begin(1280, false), failed.begin(1280, true)), (Begin::Nothing, Begin::Nothing));
        // Later it is (a time that far back there is, unless the PC has
        // only just been turned on).
        if let Some(long_ago) = Instant::now().checked_sub(RETRY) {
            failed.failed = Some(long_ago);
            assert_eq!((failed.begin(1280, false), failed.begin(1280, true)), (Begin::Fetch, Begin::Load));
        }

        // One on show, asked for larger because the window has grown: in
        // its turn as well, and not at all if it is the whole picture.
        let ctx = egui::Context::default();
        let picture = egui::ColorImage { size: [1, 1], pixels: vec![egui::Color32::BLACK] };
        let mut shown = slot();
        shown.texture = Some(ctx.load_texture("overlay", picture, egui::TextureOptions::LINEAR));
        (shown.have, shown.fetched) = (1280, true);
        assert_eq!((shown.begin(1280, false), shown.begin(1280, true)), (Begin::Nothing, Begin::Nothing));
        assert_eq!((shown.begin(1920, false), shown.begin(1920, true)), (Begin::Nothing, Begin::Load));
        shown.whole = true;
        assert_eq!(shown.begin(1920, true), Begin::Nothing);
    }

    #[test]
    fn what_is_fetched_ahead_is_kept_if_it_begins_as_a_picture_does() {
        let dir = std::env::temp_dir().join(format!("hoyomi-fetched-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        // In a folder that is made on the way, as the cache's is.
        let at = dir.join("img").join("one");
        // The page of a server that has no such file; and what says it
        // is too large to be a picture for a launcher.
        assert!(fetched(&at, b"<html>404 Not Found</html>").is_err());
        assert!(fetched(&at, &png(LARGEST_SIDE + 1, 1)).is_err());
        assert!(!at.exists());
        let picture = png(64, 32);
        fetched(&at, &picture).unwrap();
        // As it came, for the load that follows in its turn.
        let kept = std::fs::read(&at).unwrap();
        assert_eq!(kept, picture);
        assert_eq!(unpack(&kept, 128).unwrap().0.size, [64, 32]);
        // Cut short before its end it is kept as well, and found out
        // when it is unpacked.
        fetched(&at, &picture[..picture.len() - 16]).unwrap();
        assert!(unpack(&std::fs::read(&at).unwrap(), 128).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn large_pictures_are_unpacked_one_at_a_time() {
        use std::sync::atomic::AtomicUsize;
        let (inside, most) = (AtomicUsize::new(0), AtomicUsize::new(0));
        std::thread::scope(|scope| {
            for _ in 0..4 {
                scope.spawn(|| {
                    in_turn(LARGE_PIXELS + 1, || {
                        most.fetch_max(inside.fetch_add(1, Ordering::SeqCst) + 1, Ordering::SeqCst);
                        std::thread::sleep(Duration::from_millis(15));
                        inside.fetch_sub(1, Ordering::SeqCst);
                    })
                });
            }
        });
        assert_eq!(most.load(Ordering::SeqCst), 1);
        // A small one does not wait for a large one that is being unpacked.
        let (done, wait) = crossbeam_channel::bounded(1);
        in_turn(LARGE_PIXELS + 1, || {
            std::thread::spawn(move || in_turn(LARGE_PIXELS, || done.send(()).unwrap()));
            assert!(wait.recv_timeout(Duration::from_secs(20)).is_ok(), "a banner waited for a wallpaper");
        });
    }

    #[test]
    fn only_what_is_long_unused_is_pruned() {
        let dir = std::env::temp_dir().join(format!("hoyomi-prune-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("sub")).unwrap();
        let age = |name: &str, days: u64| {
            let path = dir.join(name);
            std::fs::write(&path, b"x").unwrap();
            let f = std::fs::File::options().write(true).open(&path).unwrap();
            f.set_modified(SystemTime::now() - Duration::from_secs(days * 24 * 3600)).unwrap();
        };
        age("new", 0);
        age("recent", 29);
        age("old", 31);
        age("ancient", 400);
        assert_eq!(prune_dir(&dir, KEEP), 2);
        let mut left: Vec<String> = std::fs::read_dir(&dir).unwrap().flatten().map(|e| e.file_name().to_string_lossy().into_owned()).collect();
        left.sort();
        assert_eq!(left, ["new", "recent", "sub"]);
        // A folder that is not there is nothing to prune.
        assert_eq!(prune_dir(&dir.join("none"), KEEP), 0);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
