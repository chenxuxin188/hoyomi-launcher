//! The fonts of the interface: Windows' own, for the scripts of the
//! language in use.

use super::*;

/// Where Windows keeps its fonts.
pub(super) fn fonts_dir() -> PathBuf {
    PathBuf::from(std::env::var_os("SystemRoot").unwrap_or_else(|| "C:\\Windows".into())).join("Fonts")
}

/// Whether `bytes` begin as a font file or a collection of fonts does: egui
/// stops the launcher over a file it cannot read as one.
pub(super) fn looks_like_font(bytes: &[u8]) -> bool {
    matches!(bytes.get(..4), Some([0, 1, 0, 0] | b"OTTO" | b"true" | b"ttcf"))
}

/// A system font file, mapped into memory once for as long as the launcher
/// runs (the interface is set up anew each time its window comes back).
pub(super) fn font_file(name: &'static str) -> Option<&'static [u8]> {
    static FILES: Mutex<Vec<(&'static str, &'static memmap2::Mmap)>> = Mutex::new(Vec::new());
    // HOYOMI_DEBUG_NO_FONTS: as on a PC where not one of the files can be
    // opened (testing what the launcher says then).
    if std::env::var_os("HOYOMI_DEBUG_NO_FONTS").is_some() {
        return None;
    }
    let mut files = FILES.lock();
    if let Some((_, map)) = files.iter().find(|(n, _)| *n == name) {
        return Some(&map[..]);
    }
    let file = std::fs::File::open(fonts_dir().join(name)).ok()?;
    let map = unsafe { memmap2::Mmap::map(&file) }.ok()?;
    if !looks_like_font(&map) {
        return None;
    }
    let map: &'static memmap2::Mmap = Box::leak(Box::new(map));
    files.push((name, map));
    Some(&map[..])
}

/// Candidate files for one kind of text, and how far to lower its glyphs
/// (as a fraction of the font size) to sit on the same baseline as the rest.
pub(super) type Script = (&'static [&'static str], f32);
pub(super) const CHINESE: Script = (
    &[
        "msyh.ttc",
        "msyh.ttf",
        "Deng.ttf",
        "simhei.ttf",
        "simsun.ttc",
        // Not on Windows: a whole path stands for itself.
        "/System/Library/Fonts/PingFang.ttc",
        "/usr/share/fonts/opentype/noto/NotoSansCJK-Regular.ttc",
    ],
    0.0,
);
/// The font Windows writes Traditional Chinese with: the characters both
/// ways of writing share have another shape in it.
pub(super) const TRADITIONAL: Script = (&["msjh.ttc", "msjh.ttf", "mingliu.ttc"], 0.0);
// Yu Gothic keeps its baseline well above where the others have theirs.
pub(super) const JAPANESE: Script = (&["YuGothM.ttc", "meiryo.ttc"], 0.29);
pub(super) const KOREAN: Script = (&["malgun.ttf", "gulim.ttc"], 0.0);
/// Also the letters of Russian, Vietnamese and Turkish.
pub(super) const LATIN: Script = (&["segoeui.ttf", "arial.ttf", "tahoma.ttf"], 0.0);
pub(super) const THAI: Script = (&["LeelawUI.ttf", "leelawad.ttf", "cordia.ttc"], 0.0);
/// Folder paths and the download speed in the top bar.
pub(super) const FIXED_WIDTH: Script = (&["consola.ttf", "cour.ttf", "lucon.ttf"], 0.0);
/// Signs and pictographs that the titles of news can hold and the text
/// fonts lack. Segoe UI Emoji draws as outlines here, in the text's colour.
pub(super) const SYMBOLS: Script = (&["seguisym.ttf"], 0.0);
pub(super) const EMOJI: Script = (&["seguiemj.ttf"], 0.0);

/// The file Thai is drawn with: the first of its candidates that is there,
/// as `font_definitions` takes it.
pub(crate) fn thai_font() -> Option<&'static [u8]> {
    THAI.0.iter().find_map(|name| font_file(name))
}

/// What text is drawn with, in the order a character is looked for. One
/// font per script, the interface language's own first: Chinese, Japanese
/// and Korean share many characters and each draws them its own way.
pub(super) fn text_scripts(lang: Lang) -> Vec<Script> {
    // Japanese and Korean fonts draw the backslash of a path as a yen or
    // won sign, so Latin text gets a font of its own ahead of them. The
    // Chinese font has Latin letters and kana as well; there the Latin font
    // only stands in when no Chinese font is to be had. Korean and Thai
    // letters are always wanted: the language list shows each language's
    // own name. The languages written in Latin or Russian letters have the
    // Latin font first: it has all their letters, where the Chinese one has
    // some, and a word would be drawn half in one and half in the other.
    let mut scripts = match lang {
        Lang::Ja => vec![LATIN, JAPANESE, CHINESE, KOREAN],
        Lang::Ko => vec![LATIN, KOREAN, CHINESE],
        Lang::Zh | Lang::En => vec![CHINESE, KOREAN, LATIN],
        Lang::ZhTw => vec![TRADITIONAL, CHINESE, KOREAN, LATIN],
        Lang::Fr | Lang::De | Lang::Es | Lang::Pt | Lang::Ru | Lang::Th | Lang::Vi | Lang::Id | Lang::Tr | Lang::It => vec![LATIN, CHINESE, KOREAN],
    };
    scripts.extend([THAI, SYMBOLS, EMOJI]);
    scripts
}

/// The fonts for `lang`: every one a system font file, memory-mapped so that
/// only the pages actually used count against the launcher's memory, and
/// none carried in the exe. `None` when not one file for text could be opened;
/// egui cannot lay out a single frame without a font.
pub(super) fn font_definitions(lang: Lang) -> Option<egui::FontDefinitions> {
    let mut fonts = egui::FontDefinitions::empty();
    let mut add = |script: &Script, families: &[FontFamily]| {
        let (candidates, lower) = script;
        let Some((name, bytes)) = candidates.iter().find_map(|name| Some((*name, font_file(name)?))) else {
            return;
        };
        let data = egui::FontData::from_static(bytes).tweak(egui::FontTweak {
            y_offset_factor: *lower,
            ..Default::default()
        });
        fonts.font_data.insert(name.to_string(), Arc::new(data));
        for family in families {
            fonts.families.entry(family.clone()).or_default().push(name.to_string());
        }
    };
    // Fixed-width text falls back on the text fonts for what its own font
    // lacks: a folder can have a Chinese name.
    add(&FIXED_WIDTH, &[FontFamily::Monospace]);
    for script in text_scripts(lang) {
        add(&script, &[FontFamily::Proportional, FontFamily::Monospace]);
    }
    (!fonts.families[&FontFamily::Proportional].is_empty()).then_some(fonts)
}

/// Give the interface its fonts for `lang`. An error when Windows has none
/// of them: the fonts set before, if any, are then left as they were.
pub(crate) fn setup_fonts(ctx: &egui::Context, lang: Lang) -> anyhow::Result<()> {
    let Some(fonts) = font_definitions(lang) else {
        anyhow::bail!(i18n::tr1(
            lang,
            Text::NoUsableFontFileFound,
            &fonts_dir().to_string_lossy(),
        ));
    };
    ctx.set_fonts(fonts);
    Ok(())
}
