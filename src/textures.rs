//! Remote images: downloaded once to a disk cache, decoded off the UI thread,
//! uploaded as GPU textures on demand and dropped when no longer shown.

use crate::app::Shared;
use crate::util::cache_dir;
use anyhow::Result;
use eframe::egui;
use md5::{Digest, Md5};
use std::collections::HashMap;
use std::sync::Arc;

enum Slot {
    Loading,
    Ready(egui::TextureHandle),
    Failed,
}

pub struct Textures {
    map: HashMap<String, Slot>,
    tx: crossbeam_channel::Sender<(String, Option<egui::ColorImage>)>,
    rx: crossbeam_channel::Receiver<(String, Option<egui::ColorImage>)>,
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
    /// Images larger than `max_dim` are downscaled to save memory.
    pub fn get(&mut self, shared: &Arc<Shared>, url: &str, max_dim: u32) -> Option<egui::TextureHandle> {
        if url.is_empty() {
            return None;
        }
        match self.map.get(url) {
            Some(Slot::Ready(t)) => return Some(t.clone()),
            Some(_) => return None,
            None => {}
        }
        self.map.insert(url.to_string(), Slot::Loading);
        let tx = self.tx.clone();
        let http = shared.api.http().clone();
        let ctx = shared.ctx.clone();
        let url = url.to_string();
        shared.rt.spawn(async move {
            let img = load_image(&http, &url, max_dim).await.ok();
            let _ = tx.send((url, img));
            ctx.request_repaint();
        });
        None
    }

    /// Upload finished images. Call once per frame.
    pub fn poll(&mut self, ctx: &egui::Context) {
        while let Ok((url, img)) = self.rx.try_recv() {
            // Ignore results for images that were evicted while loading.
            if !self.map.contains_key(&url) {
                continue;
            }
            let slot = match img {
                Some(i) => Slot::Ready(ctx.load_texture(&url, i, egui::TextureOptions::LINEAR)),
                None => Slot::Failed,
            };
            self.map.insert(url, slot);
        }
    }

    /// Drop every texture (used when switching game, to keep memory low).
    pub fn clear(&mut self) {
        self.map.clear();
    }
}

fn cache_path(url: &str) -> std::path::PathBuf {
    let d = Md5::digest(url.as_bytes());
    let name: String = d.iter().map(|b| format!("{:02x}", b)).collect();
    cache_dir().join("img").join(name)
}

async fn load_image(http: &reqwest::Client, url: &str, max_dim: u32) -> Result<egui::ColorImage> {
    let path = cache_path(url);
    let bytes = match tokio::fs::read(&path).await {
        Ok(b) => b,
        Err(_) => {
            let b = http
                .get(url)
                .send()
                .await?
                .error_for_status()?
                .bytes()
                .await?
                .to_vec();
            if let Some(dir) = path.parent() {
                let _ = tokio::fs::create_dir_all(dir).await;
            }
            let _ = tokio::fs::write(&path, &b).await;
            b
        }
    };
    tokio::task::spawn_blocking(move || -> Result<egui::ColorImage> {
        let mut img = image::load_from_memory(&bytes)?;
        if img.width() > max_dim || img.height() > max_dim {
            img = img.resize(max_dim, max_dim, image::imageops::FilterType::Triangle);
        }
        let rgba = img.to_rgba8();
        let size = [rgba.width() as usize, rgba.height() as usize];
        Ok(egui::ColorImage::from_rgba_unmultiplied(size, rgba.as_raw()))
    })
    .await?
}
