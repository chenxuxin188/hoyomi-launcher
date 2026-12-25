use super::*;
use std::collections::HashSet;

fn has_han(s: &str) -> bool {
    s.chars().any(|c| ('\u{4e00}'..='\u{9fff}').contains(&c))
}

/// The name of a text, as it is written in the sources.
fn name(text: Text) -> String {
    format!("{:?}", text)
}

#[test]
fn each_file_has_a_row_for_every_name_in_their_order() {
    // That there are as many rows as names is seen to when the program is
    // built; that each is the row of the name at its place, here. `tr`
    // finds a text by its place.
    for lang in Lang::ALL {
        for (row, text) in rows_of(lang).iter().zip(Text::ALL) {
            assert_eq!(row.0, *text, "{:?} has the row of {:?} where that of {:?} belongs", lang, row.0, text);
        }
        assert_eq!(tr(lang, Text::ALL[COUNT - 1]), rows_of(lang)[COUNT - 1].1);
    }
    let mut seen = HashSet::new();
    for text in Text::ALL {
        assert!(seen.insert(name(*text)), "listed twice: {:?}", text);
    }
}

#[test]
fn every_name_is_used() {
    // The sources, but for the files of the languages: those name every text.
    let mut dirs = vec![std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src")];
    let mut used = HashSet::new();
    let mut files = 0;
    while let Some(dir) = dirs.pop() {
        for entry in std::fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                if path.file_name().is_some_and(|n| n != "i18n") {
                    dirs.push(path);
                }
            } else if path.extension().is_some_and(|e| e == "rs") {
                files += 1;
                let source = std::fs::read_to_string(&path).unwrap();
                for (at, _) in source.match_indices("Text::") {
                    let rest = &source[at + "Text::".len()..];
                    let end = rest.find(|c: char| !c.is_ascii_alphanumeric()).unwrap_or(rest.len());
                    used.insert(rest[..end].to_string());
                }
            }
        }
    }
    assert!(files > 30, "the sources were not found");
    let stale: Vec<_> = Text::ALL.iter().filter(|t| !used.contains(&name(**t))).collect();
    assert!(stale.is_empty(), "texts nothing uses any more: {:#?}", stale);
}

#[test]
fn the_rows_of_the_files_are_whole() {
    let within = |s: &str, from: char, to: char| s.chars().any(|c| (from..=to).contains(&c));
    let kana = |s: &str| within(s, '\u{3040}', '\u{30ff}');
    let hangul = |s: &str| within(s, '\u{ac00}', '\u{d7a3}');
    for lang in Lang::ALL {
        for (r, english) in rows_of(lang).iter().zip(&en::ROWS) {
            let (en, said) = (english.1, r.1);
            assert!(!said.is_empty() && said.trim() == said, "{:?}, empty or with space around it: {:?}", lang, r);
            // Placeholders survive translation, each as often as it was there.
            for hole in ["{}", "{1}", "{2}"] {
                assert_eq!(said.matches(hole).count(), en.matches(hole).count(), "{:?}, {} in {:?}", lang, hole, r);
            }
            // What the program puts after a text follows a colon in
            // every language, and what goes on is three dots in one sign.
            // Japanese and Korean, written before this was asked of a
            // language, say "for example:" where English has no colon.
            let example = matches!(lang, Lang::Ja | Lang::Ko) && en.ends_with("for example");
            assert!(example || said.ends_with([':', '：']) == en.ends_with(':'), "{:?}, the colon at the end of {:?}", lang, r);
            assert_eq!(said.ends_with('…'), en.ends_with('…'), "{:?}, the dots at the end of {:?}", lang, r);
            assert!(!said.contains("..."), "{:?}, three full stops in {:?}", lang, r);
            // Each character is drawn by itself: an accent written as
            // a sign of its own would stand beside its letter, and a
            // sign that is not drawn at all would show as a box.
            assert!(!within(said, '\u{300}', '\u{36f}'), "{:?}, a combining accent in {:?}", lang, r);
            assert!(!said.chars().any(|c| matches!(c, '\u{200b}'..='\u{200f}' | '\u{2028}'..='\u{202e}' | '\u{2060}' | '\u{feff}' | '\u{ad}' | '\t' | '\n')), "{:?}, a sign that is not drawn in {:?}", lang, r);
            // The language's own letters, and no other language's.
            assert!(lang == Lang::Ja || !kana(said), "{:?}, Japanese in {:?}", lang, r);
            assert!(lang == Lang::Ko || !hangul(said), "{:?}, Korean in {:?}", lang, r);
            let own = match lang {
                Lang::Zh | Lang::ZhTw => has_han(said),
                // Kana, or a word written in kanji alone.
                Lang::Ja => kana(said) || has_han(said),
                Lang::Ko => hangul(said),
                Lang::Ru => within(said, '\u{400}', '\u{4ff}'),
                Lang::Th => within(said, '\u{e00}', '\u{e7f}'),
                _ => !has_han(said),
            };
            // A name that stays as it is has no letters of the language.
            assert!(own || (said == en && !has_han(said)), "{:?}, not in its letters: {:?}", lang, r);
            assert!(matches!(lang, Lang::Zh | Lang::ZhTw | Lang::Ja) || !has_han(said), "{:?}, Chinese in {:?}", lang, r);
        }
    }
}


#[test]
fn traditional_chinese_is_not_written_in_simplified_characters() {
    // Characters of the Simplified texts that Traditional Chinese
    // writes otherwise: a row copied over without being rewritten.
    const SIMPLIFIED: &str = "设载启择显戏运务进这个时会还没请关闭开网络连检验复语画质帧击页图标盘录储丢认为从应当发现确须仅无该态续传输级获试误错导项资讯暂础创删办换满写读杀拦权绝区废弃处边样装问题动视频静观简体电脑码环们让说实际计数库尝软远约终结缓冲亚阴优场细节锯齿积雾队层声乐";
    for r in rows_of(Lang::ZhTw).iter() {
        let found: String = r.1.chars().filter(|c| SIMPLIFIED.contains(*c)).collect();
        assert!(found.is_empty(), "Simplified {:?} in {:?}", found, r);
    }
}


#[test]
fn two_values_go_where_their_numbers_are() {
    let filled = |lang| {
        tr2(
            lang,
            Text::NotEnoughDiskSpaceNeeded,
            "5 GB",
            "{1} GB",
        )
    };
    // A value that itself reads like a placeholder is left as it is.
    assert!(filled(Lang::En).starts_with("Not enough disk space: 5 GB needed, {1} GB free. Free up"), "{}", filled(Lang::En));
    assert!(filled(Lang::Zh).starts_with("磁盘空间不足：需要 5 GB，目前可用 {1} GB。请清理"), "{}", filled(Lang::Zh));
    assert!(filled(Lang::Ja).contains("必要な容量は 5 GB、現在の空き容量は {1} GB です"), "{}", filled(Lang::Ja));
    assert!(filled(Lang::Ko).contains("필요한 공간은 5 GB, 현재 사용 가능한 공간은 {1} GB입니다"), "{}", filled(Lang::Ko));
    // Whichever comes first in a language, each is there once.
    for lang in Lang::ALL {
        let said = filled(lang);
        assert_eq!((said.matches("5 GB").count(), said.matches("{1} GB").count()), (1, 1), "{:?}: {}", lang, said);
        assert!(!said.contains("{2}"), "{:?}: {}", lang, said);
    }
}


#[test]
fn the_placeholders_are_of_one_kind() {
    // What every other language is held against: see
    // `the_rows_of_the_files_are_whole`.
    for r in &en::ROWS {
        let en = r.1;
        let holes = en.matches("{}").count();
        assert!(holes <= 1, "more than one placeholder: {:?}", r);
        // Numbered ones (see `tr2`): both or neither, once each, and
        // not mixed with the plain one.
        let numbered = (en.matches("{1}").count(), en.matches("{2}").count());
        assert!(matches!(numbered, (0, 0) | (1, 1)), "numbered placeholders: {:?}", r);
        assert!(numbered == (0, 0) || holes == 0, "two kinds of placeholder: {:?}", r);
    }
}
