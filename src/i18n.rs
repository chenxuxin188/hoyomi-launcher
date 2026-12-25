//! The text of the interface, in every language it has.
//!
//! A text is written where it is used by its name: `t(Text::Cancel)`. The
//! names are listed in `i18n/text.rs`, and each language has a file in
//! `i18n/` with a row for every one of them, in the order of that list, so
//! that the files are read beside each other. No language stands apart:
//! Simplified Chinese and English have their files like the rest.
//!
//! A `{}` in a sentence is where a name or number goes (see [`tr1`]): the
//! word order differs between these languages, so such sentences are
//! translated whole instead of being glued together from pieces. Two names
//! or numbers go where it says `{1}` and `{2}` (see [`tr2`]): numbered,
//! because their order is not the same in every language either.
//!
//! A new text needs a name in `i18n/text.rs` and a row in every file of
//! `i18n/`, at the same place. A name is put into a sentence as it is: a
//! translation must not need it declined, nor a number to agree with what
//! follows it.

use crate::settings::Lang;

mod de;
mod en;
mod es;
mod fr;
mod id;
mod it;
mod ja;
mod ko;
mod pt;
mod ru;
mod text;
mod th;
mod tr;
mod vi;
mod zh;
mod zh_tw;

pub use text::Text;

/// A row of a language's file: a text, and what it is in that language.
type Row = (Text, &'static str);

/// How many texts there are, and so how many rows each file has.
const COUNT: usize = Text::ALL.len();

/// `text` in `lang`.
pub fn tr(lang: Lang, text: Text) -> &'static str {
    // The rows are in the order of the names: the tests see to that.
    rows_of(lang)[text as usize].1
}

/// [`tr`] for a sentence with one `{}`, filled in with `value`.
pub fn tr1(lang: Lang, text: Text, value: &str) -> String {
    tr(lang, text).replacen("{}", value, 1)
}

/// [`tr`] for a sentence with two values: `first` goes where it says `{1}`
/// and `second` where it says `{2}`, in whichever order the language has them.
pub fn tr2(lang: Lang, text: Text, first: &str, second: &str) -> String {
    let mut rest = tr(lang, text);
    let mut out = String::with_capacity(rest.len() + first.len() + second.len());
    // In one pass: a value that itself reads `{2}` is not filled in again.
    while let Some(at) = rest.find('{') {
        out.push_str(&rest[..at]);
        let (value, taken) = match &rest[at..] {
            s if s.starts_with("{1}") => (first, 3),
            s if s.starts_with("{2}") => (second, 3),
            _ => ("{", 1),
        };
        out.push_str(value);
        rest = &rest[at + taken..];
    }
    out + rest
}

/// The rows of a language.
fn rows_of(lang: Lang) -> &'static [Row; COUNT] {
    match lang {
        Lang::Zh => &zh::ROWS,
        Lang::En => &en::ROWS,
        Lang::Ja => &ja::ROWS,
        Lang::Ko => &ko::ROWS,
        Lang::ZhTw => &zh_tw::ROWS,
        Lang::Fr => &fr::ROWS,
        Lang::De => &de::ROWS,
        Lang::Es => &es::ROWS,
        Lang::Pt => &pt::ROWS,
        Lang::Ru => &ru::ROWS,
        Lang::Th => &th::ROWS,
        Lang::Vi => &vi::ROWS,
        Lang::Id => &id::ROWS,
        Lang::Tr => &tr::ROWS,
        Lang::It => &it::ROWS,
    }
}

#[cfg(test)]
mod tests;
