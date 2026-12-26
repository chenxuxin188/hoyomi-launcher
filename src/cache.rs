//! What is fetched only to be shown, kept on the disk so that it is fetched
//! once: the pictures and the wallpaper videos, each in a folder of its own
//! under the name its address gives it. All of it can be had again, so
//! nothing here is waited for to be on the disk, and what fails is left
//! undone.

use crate::util::cache_dir;
use md5::{Digest, Md5};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

/// The folder of the pictures.
pub const PICTURES: &str = "img";
/// The folder of the wallpaper videos.
pub const VIDEOS: &str = "video";
/// The folder of what the servers answered (see `app::catalog`).
const ANSWERS: &str = "api";

/// What nobody has looked at for this long is deleted.
const KEEP: Duration = Duration::from_secs(30 * 24 * 3600);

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
        let unused = entry
            .metadata()
            .ok()
            .filter(|m| m.is_file())
            .and_then(|m| m.modified().ok())
            .and_then(|t| t.elapsed().ok())
            .is_some_and(|age| age > KEEP);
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
}
