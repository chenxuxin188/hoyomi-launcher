//! Thai vowels and tone marks, put where they belong.
//!
//! egui draws a text one character after the other, each where its font
//! draws it by itself. Thai is not written so: a vowel sign or tone mark
//! stands over or under the consonant before it, a tone mark over a vowel
//! sign stands higher than one over a bare consonant, and over a consonant
//! with a tall stroke both stand further left. The font says where, in a
//! table of its own (GPOS: an anchor on each consonant and on each mark, and
//! the two are laid one on the other); a program that does not read it
//! draws the tone mark into the vowel sign under it. That is half of all
//! Thai words: "ที่", "ตั้งค่า", "ติดตั้ง".
//!
//! So that table is read here, and the marks of a text egui has laid out
//! are moved to where it says, between the layout and the drawing: in the
//! one place every text on screen goes through, whoever wrote it (the
//! launcher, a game's news, the name of a folder).

use egui::epaint::text::Galley;
use egui::epaint::{ClippedShape, Shape};
use parking_lot::Mutex;
use std::collections::HashMap;
use std::sync::{Arc, OnceLock};
use ttf_parser::gpos::PositioningSubtable;

/// The ring of SARA AM written by itself: what a tone mark stands on when
/// the vowel that follows it is SARA AM.
const NIKHAHIT: char = '\u{e4d}';
/// A vowel drawn as that ring over the consonant and a stroke after it.
const SARA_AM: char = '\u{e33}';

/// A sign that stands over or under the consonant before it.
fn is_mark(c: char) -> bool {
    matches!(c, '\u{e31}' | '\u{e34}'..='\u{e3a}' | '\u{e47}'..='\u{e4e}')
}

/// A consonant: what such signs stand on.
fn is_consonant(c: char) -> bool {
    matches!(c, '\u{e01}'..='\u{e2e}')
}

/// How far the origin of a mark goes from the origin of what it stands on,
/// in the font's units: to the right, and upward.
type Offset = (f32, f32);

/// What a font says of where its marks go.
struct Anchors {
    face: ttf_parser::Face<'static>,
    /// The height egui sizes a font by, in the font's units.
    height: f32,
    /// What was looked up before: (what it stands on, the mark, on a mark?).
    known: Mutex<HashMap<(char, char, bool), Option<Offset>>>,
}

impl Anchors {
    fn of(font: &'static [u8]) -> Option<Anchors> {
        let face = ttf_parser::Face::parse(font, 0).ok()?;
        face.tables().gpos?;
        let height = f32::from(face.ascender()) - f32::from(face.descender());
        (height > 0.0).then(|| Anchors { face, height, known: Mutex::new(HashMap::new()) })
    }

    /// How far from the origin of `under` the origin of `mark` goes, in the
    /// font's units, x to the right and y upward. `under` is the consonant,
    /// or (`on_mark`) a mark already on it that this one stands on.
    fn offset(&self, under: char, mark: char, on_mark: bool) -> Option<Offset> {
        *self.known.lock().entry((under, mark, on_mark)).or_insert_with(|| self.look_up(under, mark, on_mark))
    }

    fn look_up(&self, under: char, mark: char, on_mark: bool) -> Option<Offset> {
        let (under, mark) = (self.face.glyph_index(under)?, self.face.glyph_index(mark)?);
        let between = |ours: ttf_parser::gpos::Anchor, theirs: ttf_parser::gpos::Anchor| (f32::from(theirs.x) - f32::from(ours.x), f32::from(theirs.y) - f32::from(ours.y));
        for lookup in self.face.tables().gpos?.lookups {
            for i in 0..lookup.subtables.len() {
                let found = match lookup.subtables.get::<PositioningSubtable>(i) {
                    Some(PositioningSubtable::MarkToBase(table)) if !on_mark => (|| {
                        let (class, ours) = table.marks.get(table.mark_coverage.get(mark)?)?;
                        Some(between(ours, table.anchors.get(table.base_coverage.get(under)?, class)?))
                    })(),
                    Some(PositioningSubtable::MarkToMark(table)) if on_mark => (|| {
                        let (class, ours) = table.marks.get(table.mark1_coverage.get(mark)?)?;
                        Some(between(ours, table.mark2_matrix.get(table.mark2_coverage.get(under)?, class)?))
                    })(),
                    _ => None,
                };
                if found.is_some() {
                    return found;
                }
            }
        }
        None
    }
}

/// `galley` with its marks moved to where `anchors` has them, on a screen
/// of `pixels_per_point`. `None`: none of them is to be moved.
fn placed(galley: &Galley, anchors: &Anchors, pixels_per_point: f32) -> Option<Galley> {
    let to_pixel = |v: f32| (v * pixels_per_point).round() / pixels_per_point;
    let mut out: Option<Galley> = None;
    for (r, row) in galley.rows.iter().enumerate() {
        let glyphs = &row.glyphs;
        if !glyphs.iter().any(|g| is_mark(g.chr)) {
            continue;
        }
        // Four corners for each glyph that is drawn, in the order of the
        // glyphs: a row that is not made so is left alone.
        let corners = row.visuals.glyph_vertex_range.clone();
        if corners.len() != 4 * glyphs.iter().filter(|g| !g.uv_rect.is_nothing()).count() || corners.end > row.visuals.mesh.vertices.len() {
            continue;
        }
        // Where each mark was put: the x of its origin, and how far under
        // the line the font draws it on.
        let mut put: Vec<Option<(f32, f32)>> = vec![None; glyphs.len()];
        let mut drawn = 0;
        for (i, glyph) in glyphs.iter().enumerate() {
            let first_corner = corners.start + 4 * drawn;
            let is_drawn = !glyph.uv_rect.is_nothing();
            drawn += usize::from(is_drawn);
            if !is_mark(glyph.chr) {
                continue;
            }
            // The consonant it stands on: the nearest before it, written
            // in the same size.
            let Some(base) = (0..i).rev().map(|j| &glyphs[j]).find(|g| !is_mark(g.chr)) else { continue };
            let first_mark = i - (0..i).rev().take_while(|j| is_mark(glyphs[*j].chr)).count();
            if !is_consonant(base.chr) || base.section_index != glyph.section_index {
                continue;
            }
            let Some(section) = galley.job.sections.get(glyph.section_index as usize) else { continue };
            // Points to a unit of the font, as egui sizes it: to whole pixels.
            let unit = (section.format.font_id.size * pixels_per_point).round() / pixels_per_point / anchors.height;
            let on_the_mark_before = || {
                (first_mark..i).rev().find_map(|j| {
                    let (x, down) = put[j]?;
                    let (right, up) = anchors.offset(glyphs[j].chr, glyph.chr, true)?;
                    Some((x + right * unit, down - up * unit))
                })
            };
            // The ring of SARA AM comes after the tone mark in writing and
            // under it in drawing.
            let on_the_ring_that_follows = || {
                (glyphs.get(i + 1)?.chr == SARA_AM).then_some(())?;
                let ring = anchors.offset(base.chr, NIKHAHIT, false)?;
                let (right, up) = anchors.offset(NIKHAHIT, glyph.chr, true)?;
                Some((base.pos.x + (ring.0 + right) * unit, -(ring.1 + up) * unit))
            };
            let on_the_consonant = || {
                let (right, up) = anchors.offset(base.chr, glyph.chr, false)?;
                Some((base.pos.x + right * unit, -up * unit))
            };
            let Some((x, down)) = on_the_mark_before().or_else(on_the_ring_that_follows).or_else(on_the_consonant) else { continue };
            put[i] = Some((x, down));
            let moved = egui::vec2(to_pixel(x - glyph.pos.x), to_pixel(down));
            if !is_drawn || moved == egui::Vec2::ZERO {
                continue;
            }
            let visuals = &mut out.get_or_insert_with(|| galley.clone()).rows[r].visuals;
            for corner in &mut visuals.mesh.vertices[first_corner..first_corner + 4] {
                corner.pos += moved;
                visuals.mesh_bounds.extend_with(corner.pos);
            }
        }
    }
    out
}

/// A text that was laid out, and what was made of it: egui hands out the
/// same layout for the same text frame after frame, so the marks of a text
/// are placed once and not at every frame.
struct Kept {
    /// Held so that no other layout comes to stand where this one did.
    _of: Arc<Galley>,
    placed: Option<Arc<Galley>>,
    pixels_per_point: f32,
    frame: u64,
}

#[derive(Default)]
struct Texts {
    kept: HashMap<usize, Kept>,
    frame: u64,
}

fn place_in(shape: &mut Shape, anchors: &Anchors, pixels_per_point: f32, texts: &mut Texts) {
    match shape {
        Shape::Vec(shapes) => shapes.iter_mut().for_each(|s| place_in(s, anchors, pixels_per_point, texts)),
        Shape::Text(text) if text.galley.job.text.chars().any(is_mark) => {
            let frame = texts.frame;
            let kept = texts.kept.entry(Arc::as_ptr(&text.galley) as usize).or_insert_with(|| Kept {
                _of: text.galley.clone(),
                placed: placed(&text.galley, anchors, pixels_per_point).map(Arc::new),
                pixels_per_point,
                frame,
            });
            if kept.pixels_per_point != pixels_per_point {
                kept.placed = placed(&kept._of, anchors, pixels_per_point).map(Arc::new);
                kept.pixels_per_point = pixels_per_point;
            }
            kept.frame = frame;
            if let Some(placed) = &kept.placed {
                text.galley = placed.clone();
            }
        }
        _ => {}
    }
}

/// Move the Thai marks of every text among `shapes`, the shapes of one
/// frame, to where the font has them. `font`: the file Thai is drawn with.
pub fn place_marks(shapes: &mut [ClippedShape], pixels_per_point: f32, font: impl FnOnce() -> Option<&'static [u8]>) {
    static ANCHORS: OnceLock<Option<Anchors>> = OnceLock::new();
    static TEXTS: OnceLock<Mutex<Texts>> = OnceLock::new();
    // Most frames have no such text, and then no font is looked at.
    fn has_marks(shape: &Shape) -> bool {
        match shape {
            Shape::Vec(shapes) => shapes.iter().any(has_marks),
            Shape::Text(text) => text.galley.job.text.chars().any(is_mark),
            _ => false,
        }
    }
    let texts = TEXTS.get_or_init(Default::default);
    if !shapes.iter().any(|s| has_marks(&s.shape)) {
        if let Some(mut texts) = texts.try_lock().filter(|t| !t.kept.is_empty()) {
            texts.kept.clear();
        }
        return;
    }
    let Some(anchors) = ANCHORS.get_or_init(|| font().and_then(Anchors::of)) else { return };
    let mut texts = texts.lock();
    texts.frame += 1;
    for shape in shapes.iter_mut() {
        place_in(&mut shape.shape, anchors, pixels_per_point, &mut texts);
    }
    // What the frame before this one was the last to show is let go.
    let frame = texts.frame;
    texts.kept.retain(|_, kept| kept.frame + 1 >= frame);
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;
    use crate::settings::Lang;

    /// `text` laid out with the fonts of the Thai interface, and its marks
    /// placed: how far each character was moved, right and down, in points.
    fn moved(text: &str) -> Vec<(char, f32, f32)> {
        let font = crate::ui::thai_font().expect("Windows has a Thai font");
        let anchors = Anchors::of(font).expect("with a table of anchors");
        let ctx = egui::Context::default();
        crate::ui::setup_fonts(&ctx, Lang::Th).unwrap();
        let mut laid_out = None;
        let _ = ctx.run(egui::RawInput::default(), |ctx| {
            laid_out = Some(ctx.fonts(|f| f.layout_no_wrap(text.to_string(), egui::FontId::proportional(15.0), egui::Color32::WHITE)));
        });
        let before = laid_out.unwrap();
        let after = placed(&before, &anchors, 1.0);
        let after = after.as_ref().unwrap_or(&before);
        assert_eq!(before.rows.len(), 1);
        let (row, now) = (&before.rows[0], &after.rows[0]);
        let mut corner = row.visuals.glyph_vertex_range.start;
        row.glyphs
            .iter()
            .map(|g| {
                if g.uv_rect.is_nothing() {
                    return (g.chr, 0.0, 0.0);
                }
                let by = now.visuals.mesh.vertices[corner].pos - row.visuals.mesh.vertices[corner].pos;
                corner += 4;
                (g.chr, by.x, by.y)
            })
            .collect()
    }

    #[test]
    fn a_tone_mark_over_a_vowel_sign_stands_higher() {
        // THO THAHAN, SARA II, MAI EK: the tone mark goes up, over the vowel.
        let word = moved("ที่");
        assert_eq!(word[0], ('ท', 0.0, 0.0));
        assert_eq!((word[1].0, word[1].2), ('\u{e35}', 0.0), "{:?}", word);
        assert!(word[2].0 == '\u{e48}' && word[2].2 <= -2.0, "{:?}", word);
        // Over a bare consonant it stays down, and so does the vowel by itself.
        let bare = moved("ท่ ที");
        assert!(bare.iter().all(|m| m.2.abs() < 1.0), "{:?}", bare);
        // MAI HAN-AKAT and MAI THO, as in the word for settings.
        let settings = moved("ตั้งค่า");
        assert!(settings[2].0 == '\u{e49}' && settings[2].2 <= -2.0, "{:?}", settings);
        assert!(settings[5].0 == '\u{e48}' && settings[5].2.abs() < 1.0, "{:?}", settings);
    }

    #[test]
    fn a_tone_mark_before_sara_am_stands_over_its_ring() {
        // NO NU, MAI THO, SARA AM: water.
        let water = moved("น้ำ");
        assert!(water[1].0 == '\u{e49}' && water[1].2 <= -2.0, "{:?}", water);
        assert_eq!(water[2], ('\u{e33}', 0.0, 0.0));
    }

    #[test]
    fn what_is_not_thai_is_left_alone() {
        for text in ["Start Game", "Tiếng Việt", "ภาษาไทย", "\u{e48}", "a\u{e48}", "开始游戏"] {
            assert!(moved(text).iter().all(|m| (m.1, m.2) == (0.0, 0.0)), "{}", text);
        }
    }

    #[test]
    fn the_shapes_of_a_frame_get_their_marks_placed_once() {
        let ctx = egui::Context::default();
        crate::ui::setup_fonts(&ctx, Lang::Th).unwrap();
        let frame = || {
            let out = ctx.run(egui::RawInput::default(), |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| {
                    ui.label("ที่");
                    ui.label("Start Game");
                });
            });
            let mut shapes = out.shapes;
            let galleys = |shapes: &[ClippedShape]| -> Vec<Arc<Galley>> {
                shapes.iter().filter_map(|s| if let Shape::Text(t) = &s.shape { Some(t.galley.clone()) } else { None }).collect()
            };
            let before = galleys(&shapes);
            place_marks(&mut shapes, out.pixels_per_point, crate::ui::thai_font);
            (before, galleys(&shapes))
        };
        let (before, after) = frame();
        assert_eq!(before.len(), 2);
        assert!(!Arc::ptr_eq(&before[0], &after[0]), "the Thai text is another");
        assert!(Arc::ptr_eq(&before[1], &after[1]), "the other is the one it was");
        // The next frame shows the same texts: what was made is used again.
        let (_, again) = frame();
        assert!(Arc::ptr_eq(&after[0], &again[0]));
    }
}
