//! What the launcher has to tell while nobody is looking at it: a game that
//! is installed has a new version, the pre-download of its next one has
//! opened, a newer launcher is out.
//!
//! A launcher left behind its tray icon for days is there so that the user
//! does not meet "Update" and tens of gigabytes on the evening they wanted
//! to play. So it goes on asking while it is away (see `Shared::watch`) and
//! says what it finds in a notification of the tray icon. Each thing is said
//! once: what has been said is kept in a small file in the data folder, so
//! that it is not said again after a restart either, and what the window
//! itself has shown counts as said.

use crate::settings::Lang;
use crate::util;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

/// Something worth telling.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum News {
    /// The game with this id is installed, and its server now has this
    /// version of it.
    Version { id: String, version: String },
    /// The game with this id is installed and up to date, and this version
    /// of it can be downloaded ahead of its release.
    Preload { id: String, version: String },
    /// This version of the launcher is out.
    Launcher { version: String },
}

impl News {
    /// The id of the game it is about, if it is about one.
    pub fn game(&self) -> Option<&str> {
        match self {
            News::Version { id, .. } | News::Preload { id, .. } => Some(id),
            News::Launcher { .. } => None,
        }
    }
}

/// A game that is on record as installed, as far as news of it goes.
#[derive(Clone, Copy, Debug)]
pub struct Installed<'a> {
    pub id: &'a str,
    /// The version that is there in full.
    pub version: &'a str,
    /// An update of it was begun, or a task is at work on it: whoever
    /// began that knows.
    pub busy: bool,
    /// The version whose pre-download is all there, if one is.
    pub preloaded: Option<&'a str>,
    /// What the server says: the version to play, and the one offered ahead.
    pub main: Option<&'a str>,
    pub pre: Option<&'a str>,
}

/// What there is to tell of right now, given the games that are installed
/// and the newer launcher that was found, if one was. Whether it has been
/// told before is not looked at here: see `Told`.
pub fn outstanding(games: &[Installed<'_>], launcher: Option<&str>) -> Vec<News> {
    let mut news = Vec::new();
    for g in games.iter().filter(|g| !g.busy && !g.version.is_empty()) {
        let id = g.id.to_string();
        match (g.main, g.pre) {
            (Some(main), _) if main != g.version => news.push(News::Version { id, version: main.to_string() }),
            // Only of a game that is up to date: one that is behind has
            // its update to make first, and is told of that.
            (Some(_), Some(pre)) if g.preloaded != Some(pre) => news.push(News::Preload { id, version: pre.to_string() }),
            _ => {}
        }
    }
    if let Some(version) = launcher {
        news.push(News::Launcher { version: version.to_string() });
    }
    news
}

/// What the user has been told already: for each game the last version and
/// the last pre-download told of, and the last launcher version.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Told {
    launcher: Option<String>,
    versions: BTreeMap<String, String>,
    preloads: BTreeMap<String, String>,
}

impl Told {
    /// Whether `news` has not been told before.
    pub fn is_new(&self, news: &News) -> bool {
        match news {
            News::Version { id, version } => self.versions.get(id) != Some(version),
            News::Preload { id, version } => self.preloads.get(id) != Some(version),
            News::Launcher { version } => self.launcher.as_ref() != Some(version),
        }
    }

    /// `news` counts as told from here on.
    pub fn mark(&mut self, news: &News) {
        match news {
            News::Version { id, version } => self.versions.insert(id.clone(), version.clone()),
            News::Preload { id, version } => self.preloads.insert(id.clone(), version.clone()),
            News::Launcher { version } => self.launcher.replace(version.clone()),
        };
    }

    /// Of `news`, what has not been told before. It counts as told from
    /// here on: for what the window has shown. What is said aloud is
    /// marked piece by piece, as far as it was said (see `notification`).
    pub fn take_new(&mut self, news: Vec<News>) -> Vec<News> {
        let fresh: Vec<News> = news.into_iter().filter(|n| self.is_new(n)).collect();
        for n in &fresh {
            self.mark(n);
        }
        fresh
    }

    fn path() -> PathBuf {
        util::data_dir().join("announced.json")
    }

    /// What was told in the runs before this one. Nothing, where the file
    /// is missing or does not read: the worst of that is a thing said twice.
    pub fn load() -> Self {
        Self::read(&Self::path())
    }

    fn read(path: &Path) -> Self {
        std::fs::read(path).ok().and_then(|data| serde_json::from_slice(&data).ok()).unwrap_or_default()
    }

    pub fn save(&self) {
        if let Err(e) = self.write(&Self::path()) {
            crate::note!("what was announced could not be put on record: {}", e);
        }
    }

    fn write(&self, path: &Path) -> std::io::Result<()> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        util::write_atomic(path, &serde_json::to_vec(self)?)
    }
}

/// `news` in a sentence, for the notification. `name`: what the game it is
/// about is called.
pub fn sentence(lang: Lang, news: &News, name: &str) -> String {
    use crate::i18n::{tr1, tr2};
    match news {
        News::Version { version, .. } => tr2(lang, "{1} 已更新到 {2}，可以在启动器里更新了。", "{1} {2} is out: it can be updated in the launcher.", name, version),
        News::Preload { version, .. } => tr2(lang, "{1} {2} 的预下载已开放。", "The pre-download of {1} {2} is open.", name, version),
        News::Launcher { version } => tr1(lang, "hoyoMI Launcher 有新版本 {} 可以更新。", "hoyoMI Launcher {} is available.", version),
    }
}

/// How much text a notification of the tray icon holds, in the units
/// Windows counts it in (UTF-16). What is longer is cut off there.
pub const ROOM: usize = 255;

/// A piece of news as a notification is to tell it.
pub struct Item<'a> {
    pub news: &'a News,
    /// What the game it is about is called, and the server it is on.
    /// Empty for news of the launcher.
    pub name: String,
    pub server: String,
}

/// What one notification says of `items`: a sentence of each on a line of
/// its own, in their order, for as many as fit into it whole (`ROOM`), and
/// how many that is. The rest is for the caller to tell another time: a
/// sentence cut short in the middle, or left out without a word, would
/// count as told. The first is always in it, whatever its length.
///
/// Two games among them that go by one name (the same game on two servers,
/// in a language in which the servers do not name it differently) are told
/// apart by their servers.
pub fn notification(lang: Lang, items: &[Item<'_>]) -> (String, usize) {
    let mut text = String::new();
    let (mut used, mut said) = (0, 0);
    for item in items {
        let twin = |other: &Item<'_>| other.news.game().is_some() && other.news.game() != item.news.game() && other.name == item.name;
        let name = match item.news.game().is_some() && !item.server.is_empty() && items.iter().any(twin) {
            true => format!("{} · {}", item.name, item.server),
            false => item.name.clone(),
        };
        let line = sentence(lang, item.news, &name);
        // With the line break that sets it off from the one before.
        let takes = line.encode_utf16().count() + usize::from(said > 0);
        if said > 0 && used + takes > ROOM {
            break;
        }
        if said > 0 {
            text.push('\n');
        }
        text.push_str(&line);
        used += takes;
        said += 1;
    }
    (text, said)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn game<'a>(id: &'a str, version: &'a str, main: &'a str) -> Installed<'a> {
        Installed { id, version, busy: false, preloaded: None, main: Some(main), pre: None }
    }

    fn version(id: &str, v: &str) -> News {
        News::Version { id: id.into(), version: v.into() }
    }

    fn preload(id: &str, v: &str) -> News {
        News::Preload { id: id.into(), version: v.into() }
    }

    fn launcher(v: &str) -> News {
        News::Launcher { version: v.into() }
    }

    #[test]
    fn a_new_version_of_an_installed_game_is_news() {
        // Up to date: nothing.
        assert!(outstanding(&[game("g1", "4.8.0", "4.8.0")], None).is_empty());
        // The server has moved on.
        assert_eq!(outstanding(&[game("g1", "4.8.0", "4.9.0")], None), [version("g1", "4.9.0")]);
        // Of each game by itself, in the order given.
        let games = [game("g1", "4.8.0", "4.9.0"), game("g2", "2.1.0", "2.1.0"), game("g3", "1.0.0", "1.0.1")];
        assert_eq!(outstanding(&games, None), [version("g1", "4.9.0"), version("g3", "1.0.1")]);
        // Not while it is being updated or worked on: whoever began that knows.
        assert!(outstanding(&[Installed { busy: true, ..game("g1", "4.8.0", "4.9.0") }], None).is_empty());
        // Not of an install that never finished, which has no version to be behind of.
        assert!(outstanding(&[game("g1", "", "4.9.0")], None).is_empty());
        // Nor when the server says nothing of the game.
        assert!(outstanding(&[Installed { main: None, pre: Some("5.0.0"), ..game("g1", "4.8.0", "") }], None).is_empty());
        assert!(outstanding(&[], None).is_empty());
    }

    #[test]
    fn a_pre_download_that_has_opened_is_news_for_a_game_that_is_up_to_date() {
        let open = Installed { pre: Some("4.9.0"), ..game("g1", "4.8.0", "4.8.0") };
        assert_eq!(outstanding(&[open], None), [preload("g1", "4.9.0")]);
        // All here already.
        assert!(outstanding(&[Installed { preloaded: Some("4.9.0"), ..open }], None).is_empty());
        // An older one is here, and another is offered since.
        assert_eq!(outstanding(&[Installed { preloaded: Some("4.8.5"), ..open }], None), [preload("g1", "4.9.0")]);
        // Being fetched right now.
        assert!(outstanding(&[Installed { busy: true, ..open }], None).is_empty());
        // A game that is behind is told of its update, not of what comes after that.
        let behind = Installed { pre: Some("5.0.0"), ..game("g1", "4.8.0", "4.9.0") };
        assert_eq!(outstanding(&[behind], None), [version("g1", "4.9.0")]);
    }

    #[test]
    fn a_newer_launcher_is_news_after_those_of_the_games() {
        assert_eq!(outstanding(&[], Some("0.8.0")), [launcher("0.8.0")]);
        assert_eq!(outstanding(&[game("g1", "4.8.0", "4.9.0")], Some("0.8.0")), [version("g1", "4.9.0"), launcher("0.8.0")]);
    }

    #[test]
    fn nothing_is_told_twice() {
        let mut told = Told::default();
        // Before: the game is up to date. After: the server has 4.9.0.
        assert!(told.take_new(outstanding(&[game("g1", "4.8.0", "4.8.0")], None)).is_empty());
        let after = [game("g1", "4.8.0", "4.9.0")];
        assert_eq!(told.take_new(outstanding(&after, None)), [version("g1", "4.9.0")]);
        // Half an hour later nothing has changed, and nothing is said.
        for _ in 0..3 {
            assert!(told.take_new(outstanding(&after, None)).is_empty());
        }
        // A launcher update turns up beside it: only that is new.
        assert_eq!(told.take_new(outstanding(&after, Some("0.8.0"))), [launcher("0.8.0")]);
        assert!(told.take_new(outstanding(&after, Some("0.8.0"))).is_empty());
        // The server moves on again before the user has updated: that is another version.
        assert_eq!(told.take_new(outstanding(&[game("g1", "4.8.0", "4.9.1")], Some("0.8.0"))), [version("g1", "4.9.1")]);
        // The user updates; later a pre-download opens, and then the version after is released.
        let updated = game("g1", "4.9.1", "4.9.1");
        assert!(told.take_new(outstanding(&[updated], None)).is_empty());
        let opened = Installed { pre: Some("5.0.0"), ..updated };
        assert_eq!(told.take_new(outstanding(&[opened], None)), [preload("g1", "5.0.0")]);
        assert!(told.take_new(outstanding(&[opened], None)).is_empty());
        let released = game("g1", "4.9.1", "5.0.0");
        assert_eq!(told.take_new(outstanding(&[released], None)), [version("g1", "5.0.0")], "told of as a version, though it was told of as a pre-download");
        assert!(told.take_new(outstanding(&[released], None)).is_empty());
        // Another game's news are its own.
        assert_eq!(told.take_new(outstanding(&[released, game("g2", "1.0", "5.0.0")], None)), [version("g2", "5.0.0")]);
        // And the next launcher version is told of in its turn.
        assert_eq!(told.take_new(outstanding(&[], Some("0.9.0"))), [launcher("0.9.0")]);
    }

    #[test]
    fn what_was_told_is_not_told_again_after_a_restart() {
        let dir = std::env::temp_dir().join(format!("hoyomi-test-news-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let file = dir.join("data").join("announced.json");
        // A first run: nothing on record yet, three things to tell.
        let mut told = Told::read(&file);
        assert_eq!(told, Told::default());
        let games = [game("g1", "4.8.0", "4.9.0"), Installed { pre: Some("3.0.0"), ..game("g2", "2.9.0", "2.9.0") }];
        assert_eq!(told.take_new(outstanding(&games, Some("0.8.0"))).len(), 3);
        told.write(&file).unwrap();
        // The launcher is started again and finds the same: nothing to tell.
        let mut again = Told::read(&file);
        assert_eq!(again, told);
        assert!(again.take_new(outstanding(&games, Some("0.8.0"))).is_empty());
        // But what is new since is told.
        assert_eq!(again.take_new(outstanding(&games, Some("0.8.1"))), [launcher("0.8.1")]);
        // A record that does not read is no record: nothing is lost by it but silence.
        std::fs::write(&file, b"{\"versions\":[1,2").unwrap();
        assert_eq!(Told::read(&file), Told::default());
        std::fs::write(&file, b"{\"launcher\":\"0.8.0\",\"of a later version\":true}").unwrap();
        assert_eq!(Told::read(&file).take_new(vec![launcher("0.8.0"), version("g1", "4.9.0")]), [version("g1", "4.9.0")]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn each_piece_of_news_is_a_sentence_in_every_language() {
        for lang in Lang::ALL {
            let said = [
                sentence(lang, &version("g1", "4.9.0"), "Honkai: Star Rail"),
                sentence(lang, &preload("g1", "5.0.0"), "Honkai: Star Rail"),
                sentence(lang, &launcher("0.8.0"), ""),
            ];
            assert!(said[0].contains("Honkai: Star Rail") && said[0].contains("4.9.0"), "{:?}: {}", lang, said[0]);
            assert!(said[1].contains("Honkai: Star Rail") && said[1].contains("5.0.0"), "{:?}: {}", lang, said[1]);
            assert!(said[2].contains("hoyoMI Launcher") && said[2].contains("0.8.0"), "{:?}: {}", lang, said[2]);
            assert!(said.iter().all(|s| !s.contains('{')), "{:?}: {:?}", lang, said);
            // A notification holds 255 characters: three of these fit in one.
            assert!(said.iter().map(|s| s.encode_utf16().count() + 1).sum::<usize>() < ROOM, "{:?}", lang);
        }
    }

    fn item<'a>(news: &'a News, name: &str, server: &str) -> Item<'a> {
        Item { news, name: name.to_string(), server: server.to_string() }
    }

    #[test]
    fn a_notification_tells_as_much_as_fits_and_the_rest_stays_to_be_told() {
        // Five games behind at the first look after the window has gone, and a newer launcher.
        let names = ["Genshin Impact", "Honkai: Star Rail", "Zenless Zone Zero", "Honkai Impact 3rd", "Petit Planet"];
        let mut news: Vec<News> = names.iter().enumerate().map(|(i, _)| version(&format!("g{}", i), "5.1.0")).collect();
        news.push(launcher("0.8.0"));
        let mut told = Told::default();
        let mut notices = Vec::new();
        // Look after look, as `Shared::tell_news` does it.
        for _ in 0..4 {
            let fresh: Vec<&News> = news.iter().filter(|n| told.is_new(n)).collect();
            if fresh.is_empty() {
                break;
            }
            let items: Vec<Item<'_>> = fresh.iter().map(|n| item(n, n.game().map_or("", |id| names[id[1..].parse::<usize>().unwrap()]), "")).collect();
            let (text, said) = notification(Lang::En, &items);
            assert!(said >= 1 && text.encode_utf16().count() <= ROOM, "{}", text);
            assert_eq!(text.lines().count(), said, "whole sentences only: {}", text);
            for n in &fresh[..said] {
                told.mark(n);
            }
            notices.push(text);
        }
        // Everything was told, each thing once, over two looks; nothing was cut or dropped.
        assert_eq!(notices.len(), 2, "{:?}", notices);
        let all = notices.join("\n");
        for name in names {
            assert_eq!(all.matches(name).count(), 1, "{}", all);
        }
        assert!(all.ends_with("hoyoMI Launcher 0.8.0 is available."), "{}", all);
        assert!(news.iter().all(|n| !told.is_new(n)));
        // In Chinese the six fit into one.
        let items: Vec<Item<'_>> = news.iter().map(|n| item(n, n.game().map_or("", |_| "崩坏：星穹铁道"), "")).collect();
        assert_eq!(notification(Lang::Zh, &items).1, 6);
        // A single sentence that is too long by itself is said all the same, not held back for ever.
        let long = "x".repeat(400);
        let (text, said) = notification(Lang::En, &[item(&news[0], &long, ""), item(&news[1], "Honkai: Star Rail", "")]);
        assert_eq!(said, 1);
        assert!(text.contains(&long) && !text.contains('\n'));
        assert_eq!(notification(Lang::En, &[]), (String::new(), 0));
    }

    #[test]
    fn two_servers_of_a_game_that_go_by_one_name_are_told_apart() {
        let (cn, global, rail, newer) = (version("c1", "5.1.0"), preload("g1", "5.2.0"), version("c2", "4.9.0"), launcher("0.8.0"));
        let items = [item(&cn, "原神", "国服"), item(&global, "原神", "国际服"), item(&rail, "崩坏：星穹铁道", "国服"), item(&newer, "", "")];
        let (text, said) = notification(Lang::Zh, &items);
        assert_eq!(said, 4);
        let lines: Vec<&str> = text.lines().collect();
        assert!(lines[0].starts_with("原神 · 国服 ") && lines[1].starts_with("原神 · 国际服 "), "{}", text);
        // A game told of once is named as ever, and the launcher has no server.
        assert!(lines[2].starts_with("崩坏：星穹铁道 已更新") && !lines[3].contains('·'), "{}", text);
        // Where the servers name the game differently themselves, nothing is added.
        let items = [item(&cn, "原神", "国服"), item(&global, "Genshin Impact", "Global")];
        assert!(!notification(Lang::En, &items).0.contains('·'));
        // A server that has no name of its own adds nothing.
        let unnamed = "";
        let items = [item(&cn, "原神", unnamed), item(&global, "原神", "国际服")];
        let text = notification(Lang::Zh, &items).0;
        assert!(text.starts_with("原神 已更新") && text.contains("原神 · 国际服 "), "{}", text);
    }

    #[test]
    fn what_is_marked_is_no_longer_new_and_nothing_else_is() {
        let mut told = Told::default();
        let news = [version("g1", "4.9.0"), preload("g1", "5.0.0"), version("g2", "4.9.0"), launcher("0.8.0")];
        assert!(news.iter().all(|n| told.is_new(n)));
        told.mark(&news[0]);
        assert_eq!(news.iter().map(|n| told.is_new(n)).collect::<Vec<_>>(), [false, true, true, true]);
        // Asking changes nothing.
        assert!(told.is_new(&news[1]) && told.is_new(&news[1]));
        told.mark(&news[3]);
        assert!(!told.is_new(&launcher("0.8.0")) && told.is_new(&launcher("0.8.1")));
        // The same in one go, for what the window has shown.
        assert_eq!(told.take_new(news.to_vec()), [preload("g1", "5.0.0"), version("g2", "4.9.0")]);
        assert!(news.iter().all(|n| !told.is_new(n)));
    }
}
