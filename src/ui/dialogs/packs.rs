//! Which voice packs are in the folder of a game that something else than
//! this launcher installed.

use std::path::Path;

/// The names a language goes by in the games' folders: the folder its
/// voices are in, and what the official launchers write down. Which of a
/// language's names a game uses differs (`Chinese` or `Chinese(PRC)`,
/// `English` or `English(US)`, and two letters in Zenless Zone Zero); no
/// name stands for two languages, so all of them are known for every game.
const NAMES: [(&str, &[&str]); 4] = [
    ("zh-cn", &["Chinese", "Chinese(PRC)", "Cn"]),
    ("en-us", &["English", "English(US)", "En"]),
    ("ja-jp", &["Japanese", "Jp"]),
    ("ko-kr", &["Korean", "Kr"]),
];

/// Where a pack's voices are, each language in a folder of its own, below
/// the game's data folder: as the manifests of the packs have it for
/// Genshin Impact, Honkai: Star Rail (which had them beside the rest of
/// its sound before), Zenless Zone Zero and Petit Planet. What the game
/// itself comes with has nothing in the folder of a language.
const PLACES: [&str; 5] = [
    "StreamingAssets/AudioAssets",
    "Persistent/Audio/AudioPackage/Windows",
    "StreamingAssets/Audio/AudioPackage/Windows",
    "StreamingAssets/Audio/Windows/Full",
    "Persistent/AudioAssets/Windows",
];

/// Where the official launchers write down which packs the user chose, one
/// name to a line, below the same folder: Genshin Impact, Honkai: Star
/// Rail (the name is spelt so), Zenless Zone Zero.
const RECORDS: [&str; 3] = ["Persistent/audio_lang_14", "Persistent/AudioLaucherRecord.txt", "Persistent/audio_lang_launcher"];

/// From how much on the files in a language's folder are its pack. The
/// smallest pack there is takes 800 MB; a file or two that a game has put
/// there for itself, or that was left behind, are none, and taking them for
/// one would have gigabytes fetched that nobody asked for.
const PACK_BYTES: u64 = 16 * 1024 * 1024;

fn code_of(name: &str) -> Option<&'static str> {
    NAMES.iter().find(|(_, names)| names.iter().any(|n| n.eq_ignore_ascii_case(name.trim()))).map(|(code, _)| *code)
}

/// Whether the folder `dir` holds the voices of a language. Looks no
/// further than it has to.
fn holds_voices(dir: &Path) -> bool {
    let Ok(files) = std::fs::read_dir(dir) else { return false };
    let mut bytes = 0;
    files.flatten().filter_map(|f| f.metadata().ok()).filter(|m| m.is_file()).any(|m| {
        bytes += m.len();
        bytes >= PACK_BYTES
    })
}

/// The voice packs found in the game folder `dir`, of those the game
/// `offered` has. `exe` is the game's program: its data folder has its
/// name. Empty where nothing is recognised, which says nothing of what is
/// there: a game that lays its files out in some new way, or none at all.
///
/// The files themselves are gone by first: they are what an import would
/// not have to fetch. Only where no folder of voices is found (an older
/// version of a game had them elsewhere) do the lists count that come with
/// each pack, and then what the official launcher has written down, which
/// can still name a pack that was since removed.
pub(super) fn packs_in(dir: &Path, exe: &str, offered: &[String]) -> Vec<String> {
    let Some(program) = Path::new(exe).file_stem() else { return Vec::new() };
    let data = dir.join(format!("{}_Data", program.to_string_lossy()));
    let names = || NAMES.iter().flat_map(|(code, names)| names.iter().map(move |name| (*code, *name)));
    let by_files = || -> Vec<&str> {
        let places: Vec<_> = PLACES.iter().map(|place| data.join(place)).filter(|place| place.is_dir()).collect();
        names().filter(|(_, name)| places.iter().any(|place| holds_voices(&place.join(name)))).map(|(code, _)| code).collect()
    };
    let by_lists = || -> Vec<&str> { names().filter(|(_, name)| dir.join(format!("Audio_{}_pkg_version", name)).is_file()).map(|(code, _)| code).collect() };
    let by_records = || -> Vec<&str> {
        let read = |record: &&str| std::fs::read_to_string(data.join(record)).unwrap_or_default();
        RECORDS.iter().map(read).flat_map(|text| text.lines().filter_map(code_of).collect::<Vec<_>>()).collect()
    };
    let looks: [&dyn Fn() -> Vec<&'static str>; 3] = [&by_files, &by_lists, &by_records];
    let found = looks.iter().map(|look| look()).find(|found| !found.is_empty()).unwrap_or_default();
    // In the order the game offers them, each once.
    offered.iter().filter(|code| found.contains(&code.as_str())).cloned().collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    /// A made-up game folder, gone at the end of its test.
    struct Folder(PathBuf);

    impl Folder {
        fn new(name: &str) -> Self {
            let dir = std::env::temp_dir().join(format!("hoyomi-packs-{}-{}", name, std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }

        /// A file of this many bytes, none of them written.
        fn file(&self, path: &str, bytes: u64) {
            let path = self.0.join(path);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::File::create(path).unwrap().set_len(bytes).unwrap();
        }

        fn text(&self, path: &str, text: &str) {
            self.file(path, 0);
            std::fs::write(self.0.join(path), text).unwrap();
        }

        fn packs(&self, exe: &str) -> Vec<String> {
            packs_in(&self.0, exe, &["zh-cn", "en-us", "ja-jp", "ko-kr"].map(String::from))
        }
    }

    impl Drop for Folder {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    const NONE: [&str; 0] = [];

    #[test]
    fn the_packs_of_each_game_are_known_by_the_folders_of_their_voices() {
        // As the manifests of the packs have them: (program, folder, packs).
        let games: [(&str, &str, &[&str]); 7] = [
            ("GenshinImpact.exe", "GenshinImpact_Data/StreamingAssets/AudioAssets/Japanese", &["ja-jp"]),
            ("YuanShen.exe", "YuanShen_Data/StreamingAssets/AudioAssets/English(US)", &["en-us"]),
            ("StarRail.exe", "StarRail_Data/Persistent/Audio/AudioPackage/Windows/Chinese(PRC)", &["zh-cn"]),
            ("StarRail.exe", "StarRail_Data/StreamingAssets/Audio/AudioPackage/Windows/Korean", &["ko-kr"]),
            ("ZenlessZoneZero.exe", "ZenlessZoneZero_Data/StreamingAssets/Audio/Windows/Full/Jp", &["ja-jp"]),
            ("PetitPlanet.exe", "PetitPlanet_Data/Persistent/AudioAssets/Windows/Chinese", &["zh-cn"]),
            // Of another program than the game's: not looked at.
            ("StarRail.exe", "Other_Data/StreamingAssets/AudioAssets/Japanese", &NONE),
        ];
        for (nr, (exe, folder, packs)) in games.into_iter().enumerate() {
            let game = Folder::new(&format!("game{}", nr));
            assert_eq!(game.packs(exe), NONE, "nothing there yet");
            // In several files, none of them enough by itself.
            for n in 0..3 {
                game.file(&format!("{}/{}.pck", folder, n), PACK_BYTES / 2);
            }
            assert_eq!(game.packs(exe), packs, "{}", folder);
        }
    }

    #[test]
    fn the_voices_that_are_there_count_before_what_was_written_down() {
        let game = Folder::new("files");
        let voices = "ZenlessZoneZero_Data/StreamingAssets/Audio/Windows/Full";
        // What the game itself comes with lies beside the languages.
        game.file(&format!("{}/Music.pck", voices), PACK_BYTES);
        // Left behind, or put there by the game: no pack.
        game.file(&format!("{}/En/left.pck", voices), 4096);
        std::fs::create_dir_all(game.0.join(voices).join("Cn")).unwrap();
        assert_eq!(game.packs("ZenlessZoneZero.exe"), NONE);
        game.text("ZenlessZoneZero_Data/Persistent/audio_lang_launcher", "Chinese\nEnglish\n");
        assert_eq!(game.packs("ZenlessZoneZero.exe"), ["zh-cn", "en-us"], "nothing better to go by");
        game.file(&format!("{}/Kr/a.pck", voices), PACK_BYTES);
        game.file(&format!("{}/Jp/a.pck", voices), PACK_BYTES);
        assert_eq!(game.packs("ZenlessZoneZero.exe"), ["ja-jp", "ko-kr"]);
    }

    #[test]
    fn without_a_folder_known_the_lists_and_then_the_records_are_gone_by() {
        let game = Folder::new("records");
        game.text("GenshinImpact_Data/Persistent/audio_lang_14", "English(US)\r\nKlingon\r\n\r\nJapanese");
        assert_eq!(game.packs("GenshinImpact.exe"), ["en-us", "ja-jp"]);
        game.text("Audio_Korean_pkg_version", "{}");
        assert_eq!(game.packs("GenshinImpact.exe"), ["ko-kr"]);
        let game = Folder::new("rail");
        game.text("StarRail_Data/Persistent/AudioLaucherRecord.txt", "Chinese(PRC)");
        assert_eq!(game.packs("StarRail.exe"), ["zh-cn"]);
        // Only what the game has a pack for on this server.
        assert_eq!(packs_in(&game.0, "StarRail.exe", &["en-us".to_string()]), NONE);
        assert_eq!(packs_in(&game.0, "StarRail.exe", &[]), NONE);
        // Not words at all.
        std::fs::write(game.0.join("StarRail_Data/Persistent/AudioLaucherRecord.txt"), [0xff, 0xfe, 0x00]).unwrap();
        assert_eq!(game.packs("StarRail.exe"), NONE);
        assert_eq!(packs_in(&game.0.join("not there"), "StarRail.exe", &["en-us".to_string()]), NONE);
    }
}
