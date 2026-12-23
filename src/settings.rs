//! Persistent launcher settings (`settings.json` in the data folder).

use crate::api::Region;
use crate::util::data_dir;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::PathBuf;

#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize, Default)]
pub enum Lang {
    #[default]
    Zh,
    En,
    Ja,
    Ko,
}

impl Lang {
    pub const ALL: [Lang; 4] = [Lang::Zh, Lang::En, Lang::Ja, Lang::Ko];

    /// The code the games and their servers know this language by.
    pub fn code(self) -> &'static str {
        match self {
            Lang::Zh => "zh-cn",
            Lang::En => "en-us",
            Lang::Ja => "ja-jp",
            Lang::Ko => "ko-kr",
        }
    }

    /// Language code for the HoYoPlay content API: news, banners, links and
    /// logos come in this language. The mainland servers have Chinese only.
    pub fn api_code(self, region: Region) -> &'static str {
        match region {
            Region::China => "zh-cn",
            Region::Global => self.code(),
        }
    }

    /// What the language calls itself.
    pub fn name(self) -> &'static str {
        match self {
            Lang::Zh => "简体中文",
            Lang::En => "English",
            Lang::Ja => "日本語",
            Lang::Ko => "한국어",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct GameSettings {
    pub install_path: Option<PathBuf>,
    pub audio_langs: Vec<String>,
    pub launch_args: String,
    pub custom_resolution: bool,
    pub width: u32,
    pub height: u32,
    pub fullscreen: bool,
    pub borderless: bool,
    pub playtime_secs: u64,
    pub last_played: Option<i64>,
    /// Game language chosen when installing, as a code such as `zh-cn`, until
    /// it has been written to the game's own settings. Those only exist once
    /// the game has run, so this may wait for the first start.
    pub pending_text_lang: Option<String>,
    pub pending_voice_lang: Option<String>,
}

impl Default for GameSettings {
    fn default() -> Self {
        Self {
            install_path: None,
            audio_langs: Vec::new(),
            launch_args: String::new(),
            custom_resolution: false,
            width: 1920,
            height: 1080,
            fullscreen: true,
            borderless: false,
            playtime_secs: 0,
            last_played: None,
            pending_text_lang: None,
            pending_voice_lang: None,
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub language: Lang,
    pub region: Region,
    /// Selected game per region (`biz`).
    pub selected: HashMap<String, String>,
    pub max_conns: usize,
    pub adaptive: bool,
    /// MB/s, 0 = unlimited.
    pub speed_limit_mb: f32,
    /// Memory the download pipeline may hold, in MB.
    pub mem_budget_mb: usize,
    pub minimize_on_launch: bool,
    /// Play the game's looping video as the wallpaper where it has one.
    pub video_background: bool,
    /// Closing the window keeps the launcher running behind its tray icon.
    pub close_to_tray: bool,
    /// Look for a newer launcher version at startup.
    pub check_updates: bool,
    /// Custom install root; `None` means [`default_install_root`].
    pub install_root: Option<PathBuf>,
    /// Keyed by HoYoPlay game id.
    pub games: HashMap<String, GameSettings>,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            language: Lang::Zh,
            region: Region::Global,
            selected: HashMap::new(),
            max_conns: 64,
            adaptive: true,
            speed_limit_mb: 0.0,
            mem_budget_mb: 256,
            minimize_on_launch: true,
            video_background: true,
            close_to_tray: true,
            check_updates: true,
            install_root: None,
            games: HashMap::new(),
        }
    }
}

/// Where games are installed unless another folder is chosen in the settings:
/// `Games` inside the launcher's own install folder, which by default is
/// `C:\Program Files\hoyoMI Launcher\Games`.
pub fn default_install_root() -> PathBuf {
    crate::setup::installed_dir()
        .unwrap_or_else(crate::setup::default_dir)
        .join("Games")
}

impl Settings {
    /// The folder new installs go under (each game in `<game>\<region>` below it).
    pub fn install_root(&self) -> PathBuf {
        self.install_root.clone().unwrap_or_else(default_install_root)
    }

    fn path() -> PathBuf {
        data_dir().join("settings.json")
    }

    pub fn load() -> Self {
        // Settings saved under the launcher's former name are picked up on first run.
        let legacy = || {
            if std::env::var_os("HOYOMI_DATA_DIR").is_some() {
                return None;
            }
            std::fs::read(dirs::config_dir()?.join("CometLauncher").join("settings.json")).ok()
        };
        std::fs::read(Self::path())
            .ok()
            .or_else(legacy)
            .and_then(|d| serde_json::from_slice(&d).ok())
            .unwrap_or_default()
    }

    pub fn save(&self) {
        let path = Self::path();
        if let Some(dir) = path.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        if let Ok(data) = serde_json::to_vec_pretty(self) {
            let tmp = path.with_extension("json.tmp");
            if std::fs::write(&tmp, data).is_ok() {
                let _ = std::fs::rename(tmp, path);
            }
        }
    }

    pub fn game(&mut self, id: &str) -> &mut GameSettings {
        self.games.entry(id.to_string()).or_default()
    }

    pub fn speed_limit_bytes(&self) -> u64 {
        if self.speed_limit_mb <= 0.0 {
            0
        } else {
            (self.speed_limit_mb as f64 * 1024.0 * 1024.0) as u64
        }
    }
}
