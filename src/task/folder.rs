//! Where things are in a game's folder: what the launcher keeps there for
//! itself, below `.hoyomi`, and the one file beside the game it shares with
//! others. Every name is as it is on the disks of everybody who has a game
//! installed: a name changed here is a record, a download or a pre-download
//! that is no longer found.

use super::*;

pub const META_DIR: &str = ".hoyomi";
const STATE: &str = "state.json";
const VERIFIED: &str = "verified";
const JOURNAL: &str = "journal-";

/// The folder a game is in, or an empty path for what is said relative to it.
#[derive(Clone, Copy)]
pub struct GameFolder<'a>(pub &'a Path);

impl GameFolder<'_> {
    /// What holds all the launcher keeps about the game.
    pub fn meta(self) -> PathBuf {
        self.0.join(META_DIR)
    }

    /// The record of what is installed: see `InstallState`.
    pub fn state(self) -> PathBuf {
        self.meta().join(STATE)
    }

    /// The lists of the files of the installed version.
    pub fn manifests(self) -> PathBuf {
        self.meta().join("manifests")
    }

    /// The one of the category `field`.
    pub fn manifest(self, field: &str) -> PathBuf {
        self.manifests().join(manifest_file(field))
    }

    /// The folder a download's manifests wait in until it is finished; they
    /// name the files it has put there, which an uninstall has to know.
    pub fn pending(self) -> PathBuf {
        self.meta().join("manifests-pending")
    }

    /// The journal of the download towards the version `tag`: every chunk
    /// that is in place, for a download that is gone on with.
    pub fn journal(self, tag: &str) -> PathBuf {
        self.meta().join(format!("{}{}.bin", JOURNAL, tag))
    }

    /// The notes of the files a scan found whole: see `plan::Verified`.
    pub fn verified(self) -> PathBuf {
        self.meta().join(VERIFIED)
    }

    /// Where versions are fetched ahead, each in a folder of its own.
    pub fn stagings(self) -> PathBuf {
        self.meta().join("staging")
    }

    /// The one of the version `tag`.
    pub fn staging(self, tag: &str) -> PathBuf {
        self.stagings().join(tag)
    }

    /// What is kept for other servers of the game: see `convert`.
    pub fn swap(self) -> PathBuf {
        self.meta().join("swap")
    }

    /// Where copies are made before they are known to be right.
    pub fn copying(self) -> PathBuf {
        self.meta().join("copying")
    }

    /// What a Bilibili edition was given to sign in with: the record of it,
    /// and the archive it is unpacked from (see `channel`).
    pub fn component(self) -> PathBuf {
        self.meta().join("channel-sdk.json")
    }

    pub fn component_archive(self) -> PathBuf {
        self.meta().join("channel-sdk.zip")
    }

    /// The version and the channel of the game, as the official launcher
    /// writes them beside it: see `write_config_ini`.
    pub fn config(self) -> PathBuf {
        self.0.join("config.ini")
    }

    /// Where one that was no text is kept.
    pub fn config_aside(self) -> PathBuf {
        self.meta().join("config.ini.old")
    }

    /// Take an exclusive lock on the folder. It is released when the
    /// returned handle is dropped (or the process dies).
    pub(super) fn lock(self) -> Result<std::fs::File> {
        let mut opts = std::fs::OpenOptions::new();
        opts.write(true).create(true).truncate(false);
        #[cfg(windows)]
        {
            use std::os::windows::fs::OpenOptionsExt;
            opts.share_mode(0);
        }
        let lock = self.meta().join("lock");
        opts.open(&lock).map_err(|e| match failure::of_io(&e) {
            // Nobody else opens this file, and whoever has it shares it with nobody.
            Some(Cause::InUse) => busy(),
            _ => anyhow::Error::new(e).context(format!("cannot open {}", lock.display())),
        })
    }

    /// Delete what a download that has ended was to be gone on with by:
    /// its journal, and the notes of the scan before it.
    pub(super) fn forget_download(self) {
        for e in std::fs::read_dir(self.meta()).into_iter().flatten().flatten() {
            let name = e.file_name().to_string_lossy().to_string();
            if name.starts_with(JOURNAL) || name == VERIFIED {
                let _ = std::fs::remove_file(e.path());
            }
        }
    }
}

pub(super) fn manifest_file(field: &str) -> String {
    let safe: String = field
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() || c == '-' || c == '_' { c } else { '_' })
        .collect();
    format!("{}.pb.zst", safe)
}

/// The error for a game folder another launcher process is at work in.
pub(super) fn busy() -> anyhow::Error {
    failure::marked(Cause::Busy, "another launcher instance is already working on this game folder")
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What is on the disks of everybody who has a game installed.
    #[test]
    fn everything_is_where_it_always_was() {
        let of = GameFolder(Path::new("game"));
        let there = [
            (of.state(), ".hoyomi/state.json"),
            (of.manifest("zh-cn"), ".hoyomi/manifests/zh-cn.pb.zst"),
            (of.pending(), ".hoyomi/manifests-pending"),
            (of.journal("5.1.0"), ".hoyomi/journal-5.1.0.bin"),
            (of.verified(), ".hoyomi/verified"),
            (of.staging("5.1.0"), ".hoyomi/staging/5.1.0"),
            (of.swap(), ".hoyomi/swap"),
            (of.copying(), ".hoyomi/copying"),
            (of.component(), ".hoyomi/channel-sdk.json"),
            (of.component_archive(), ".hoyomi/channel-sdk.zip"),
            (of.config(), "config.ini"),
        ];
        for (path, name) in there {
            assert_eq!(path, Path::new("game").join(name));
        }
        assert_eq!(GameFolder(Path::new("")).state(), Path::new(".hoyomi").join("state.json"));
    }
}
