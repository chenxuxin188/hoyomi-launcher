//! Remote images: downloaded once to a disk cache, decoded off the UI thread,
//! uploaded as GPU textures on demand and dropped when no longer shown.

use crate::app::Shared;
use crate::util::cache_dir;
use anyhow::Result;
use md5::{Digest, Md5};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime};

/// An image nobody has looked at for this long is deleted from the cache.
const KEEP: Duration = Duration::from_secs(30 * 24 * 3600);
/// How soon an image that could not be loaded is tried again.
const RETRY: Duration = Duration::from_secs(30);
/// Images up to this size are the small ones every page shows (the games'
/// icons); they are kept when the larger ones of one game are dropped.
const SMALL: u32 = 256;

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
    /// A load is on its way.
    loading: bool,
    failed: Option<Instant>,
}

/// A decoded image, and whether it is all of the picture (not scaled down).
type Loaded = (egui::ColorImage, bool);

pub struct Textures {
    map: HashMap<String, Slot>,
    tx: crossbeam_channel::Sender<(String, u32, Option<Loaded>)>,
    rx: crossbeam_channel::Receiver<(String, u32, Option<Loaded>)>,
}

impl Textures {
    pub fn new() -> Self {
        let (tx, rx) = crossbeam_channel::unbounded();
        Self {
            map: HashMap::new(),
            tx,
            rx,
        }
    }

    /// Get the texture for `url`, starting a background load on first use.
    /// Images larger than `max_dim` are downscaled to save memory; one that
    /// was loaded for a smaller size is loaded again for this one (the window
    /// has grown), and shown as it is until that is done.
    pub fn get(&mut self, shared: &Arc<Shared>, url: &str, max_dim: u32) -> Option<egui::TextureHandle> {
        if url.is_empty() {
            return None;
        }
        let slot = self.map.entry(url.to_string()).or_insert(Slot {
            texture: None,
            max_dim,
            have: 0,
            whole: false,
            loading: false,
            failed: None,
        });
        // A larger one that could not be had is tried for again like a
        // first one; what there is stays on show meanwhile.
        let lacking = match &slot.texture {
            Some(_) => max_dim > slot.have && !slot.whole,
            None => true,
        };
        let wanted = lacking && slot.failed.is_none_or(|at| at.elapsed() >= RETRY);
        if wanted && !slot.loading {
            slot.loading = true;
            slot.failed = None;
            slot.max_dim = slot.max_dim.max(max_dim);
            let max_dim = slot.max_dim;
            let tx = self.tx.clone();
            let http = shared.api.http().clone();
            let ctx = shared.ctx.clone();
            let url = url.to_string();
            shared.rt.spawn(async move {
                // HOYOMI_DEBUG_SLOW_IMAGES=<milliseconds>: the large
                // pictures take that much longer to arrive, as over a slow
                // line (for looking at what is shown meanwhile).
                if let Some(wait) = slow().filter(|_| max_dim > SMALL) {
                    tokio::time::sleep(wait).await;
                }
                let img = load_image(&http, &url, max_dim).await.ok();
                let _ = tx.send((url, max_dim, img));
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
        while let Ok((url, max_dim, img)) = self.rx.try_recv() {
            // Ignore results for images that were evicted while loading.
            let Some(slot) = self.map.get_mut(&url) else { continue };
            slot.loading = false;
            match img {
                Some((image, whole)) => {
                    slot.texture = Some(ctx.load_texture(&url, image, egui::TextureOptions::LINEAR));
                    slot.have = max_dim;
                    slot.whole = whole;
                }
                // What was shown before, if anything, stays.
                None => slot.failed = Some(Instant::now()),
            }
        }
    }

    /// Drop every texture.
    pub fn clear(&mut self) {
        self.map.clear();
    }

    /// Drop the large textures (used when switching game, to keep memory
    /// low). The icons stay: every page shows them, and loading them anew
    /// would have them blink.
    pub fn clear_large(&mut self) {
        self.map.retain(|_, slot| slot.max_dim <= SMALL);
    }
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

fn decode(bytes: &[u8], max_dim: u32) -> Result<Loaded> {
    let (w, h) = image::ImageReader::new(std::io::Cursor::new(bytes)).with_guessed_format()?.into_dimensions()?;
    if w > LARGEST_SIDE || h > LARGEST_SIDE {
        anyhow::bail!("a picture of {}x{} is too large", w, h);
    }
    let mut img = image::load_from_memory(bytes)?;
    let whole = img.width() <= max_dim && img.height() <= max_dim;
    if !whole {
        img = img.resize(max_dim, max_dim, image::imageops::FilterType::Triangle);
    }
    let rgba = img.to_rgba8();
    let size = [rgba.width() as usize, rgba.height() as usize];
    Ok((egui::ColorImage::from_rgba_unmultiplied(size, rgba.as_raw()), whole))
}

async fn load_image(http: &reqwest::Client, url: &str, max_dim: u32) -> Result<Loaded> {
    let path = cache_path(url);
    if let Ok(bytes) = tokio::fs::read(&path).await {
        let cached = path.clone();
        let loaded = tokio::task::spawn_blocking(move || {
            let loaded = decode(&bytes, max_dim);
            match &loaded {
                Ok(_) => touch(&cached),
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
        let loaded = decode(&bytes, max_dim)?;
        // Kept only now that it is known to be a picture, and put in place
        // whole: another load of the same image must not read half of it.
        if let Some(dir) = path.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        let _ = crate::util::write_temp_then_rename(&path, &bytes);
        Ok(loaded)
    })
    .await?
}

#[cfg(test)]
mod tests {
    use super::*;

    fn png(w: u32, h: u32) -> Vec<u8> {
        let mut out = std::io::Cursor::new(Vec::new());
        image::RgbaImage::from_pixel(w, h, image::Rgba([10, 20, 30, 255]))
            .write_to(&mut out, image::ImageFormat::Png)
            .unwrap();
        out.into_inner()
    }

    #[test]
    fn a_picture_is_scaled_down_only_when_it_has_to_be() {
        let (small, whole) = decode(&png(64, 32), 128).unwrap();
        assert_eq!((small.size, whole), ([64, 32], true));
        let (scaled, whole) = decode(&png(400, 200), 128).unwrap();
        assert_eq!((scaled.size, whole), ([128, 64], false));
        // Asked for larger later, it comes larger.
        let (larger, whole) = decode(&png(400, 200), 1024).unwrap();
        assert_eq!((larger.size, whole), ([400, 200], true));
        assert!(decode(b"not a picture", 128).is_err());
        // Too large to be a picture for a launcher: refused by its header,
        // before any of it is unpacked.
        let err = decode(&png(LARGEST_SIDE + 1, 1), 128).unwrap_err().to_string();
        assert!(err.contains("too large"), "{}", err);
        assert!(decode(&png(LARGEST_SIDE, 1), 128).is_ok());
        assert!(decode(&png(64, 32)[..40], 128).is_err(), "cut short");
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
