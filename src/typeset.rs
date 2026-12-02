use std::{
    collections::{BTreeMap, HashMap},
    path::Path,
    sync::{Arc, OnceLock},
};

use harfrust::{Feature, FontRef, ShaperData, ShaperInstance, Tag, UnicodeBuffer, Variation};
use unicode_segmentation::UnicodeSegmentation;

use num_traits::ToPrimitive;
use starlex_api::{
    epub::{Block, BookDocument, Run, Style},
    wire::WordId,
};

use crate::Result;

pub(crate) fn pixels(value: u32) -> f32 {
    value.to_f32().unwrap_or(f32::MAX)
}

pub(crate) type Images = BTreeMap<String, image::RgbaImage>;

const GEORGIA: &[&str] = &[
    "Georgia.ttf",
    "Georgia Italic.ttf",
    "Georgia Bold.ttf",
    "Georgia Bold Italic.ttf",
];
const LIBERATION: &[&str] = &[
    "LiberationSerif-Regular.ttf",
    "LiberationSerif-Italic.ttf",
    "LiberationSerif-Bold.ttf",
    "LiberationSerif-BoldItalic.ttf",
];
const DEJAVU: &[&str] = &[
    "DejaVuSerif.ttf",
    "DejaVuSerif-Italic.ttf",
    "DejaVuSerif-Bold.ttf",
    "DejaVuSerif-BoldItalic.ttf",
];

const LITERATA: &[&str] = &[
    "Literata.ttc",
    "Literata.ttf",
    "Literata-Regular.ttf",
    "Literata-Italic.ttf",
    "Literata-Bold.ttf",
    "Literata-BoldItalic.ttf",
    "Literata-VariableFont_opsz,wght.ttf",
    "Literata-Italic-VariableFont_opsz,wght.ttf",
];

struct Face {
    bytes: Arc<[u8]>,
    index: usize,
    shaper: ShaperData,
    instance: ShaperInstance,
    raster_key: swash::CacheKey,
    small_caps: bool,
    fallback: OnceLock<Option<fontdue::Font>>,
}

impl Face {
    fn new(bytes: Arc<[u8]>, index: usize, weight: Option<f32>) -> Option<Self> {
        let font = FontRef::from_index(&bytes, u32::try_from(index).ok()?).ok()?;
        let raster = swash::FontRef::from_index(&bytes, index)?;
        let small_caps = raster
            .features()
            .any(|feature| feature.tag() == swash::tag_from_bytes(b"smcp"));
        Some(Self {
            shaper: ShaperData::new(&font),
            instance: ShaperInstance::from_variations(
                &font,
                weight.map(|value| Variation {
                    tag: Tag::new(b"wght"),
                    value,
                }),
            ),
            raster_key: raster.key,
            bytes,
            index,
            small_caps,
            fallback: OnceLock::new(),
        })
    }
}

pub(crate) struct Fonts {
    faces: [Face; 4],
}

impl Fonts {
    pub(crate) fn discover(preferred: Option<&str>, home: &Path) -> Result<Self> {
        let supplemental = "/System/Library/Fonts/Supplemental";
        let user = home.join("Library/Fonts");
        let local = home.join(".local/share/fonts");
        let families: [(&str, &str, &[&str]); 16] = [
            ("Charter", supplemental, &["Charter.ttc"]),
            ("Iowan Old Style", supplemental, &["Iowan Old Style.ttc"]),
            ("Georgia", supplemental, GEORGIA),
            ("Literata", "/usr/share/fonts/truetype/literata", LITERATA),
            ("Literata", user.to_str().unwrap_or_default(), LITERATA),
            ("Literata", local.to_str().unwrap_or_default(), LITERATA),
            ("Palatino", supplemental, &["Palatino.ttc"]),
            ("Baskerville", supplemental, &["Baskerville.ttc"]),
            ("Athelas", supplemental, &["Athelas.ttc"]),
            (
                "New York",
                "/System/Library/Fonts",
                &["NewYork.ttf", "NewYorkItalic.ttf"],
            ),
            (
                "Liberation Serif",
                "/usr/share/fonts/truetype/liberation2",
                LIBERATION,
            ),
            (
                "Liberation Serif",
                "/usr/share/fonts/truetype/liberation",
                LIBERATION,
            ),
            (
                "Liberation Serif",
                "/usr/share/fonts/liberation-serif",
                LIBERATION,
            ),
            ("DejaVu Serif", "/usr/share/fonts/truetype/dejavu", DEJAVU),
            ("DejaVu Serif", "/usr/share/fonts/TTF", DEJAVU),
            (
                "DejaVu Serif",
                "/usr/share/fonts/dejavu-serif-fonts",
                DEJAVU,
            ),
        ];
        let mut fallback = None;
        for (name, dir, files) in families {
            if (fallback.is_none() || preferred.is_some_and(|font| font.eq_ignore_ascii_case(name)))
                && let Some(faces) = Self::load_faces(dir, files)
            {
                let family = Self { faces };
                if preferred.is_none_or(|font| font.eq_ignore_ascii_case(name)) {
                    return Ok(family);
                }
                fallback.get_or_insert(family);
            }
        }
        fallback.ok_or_else(|| {
            "No supported serif font found. Install Georgia, Liberation Serif, or DejaVu Serif."
                .into()
        })
    }

    fn load_faces(dir: &str, files: &[&str]) -> Option<[Face; 4]> {
        struct Candidate {
            score: (bool, u16, bool),
            bytes: Arc<[u8]>,
            index: usize,
            weight: Option<f32>,
        }

        let mut candidates: [Option<Candidate>; 4] = Default::default();
        let weight_tag = swash::tag_from_bytes(b"wght");
        for file in files {
            let Ok(contents) = fs_err::read(Path::new(dir).join(file)) else {
                continue;
            };
            let bytes: Arc<[u8]> = contents.into();
            let Some(data) = swash::FontDataRef::new(&bytes) else {
                continue;
            };
            for index in 0..data.len() {
                let Some(raster) = data.get(index) else {
                    continue;
                };
                let attributes = raster.attributes();
                let style = attributes.style();
                let italic = style != swash::Style::Normal;
                let variable_weight = raster.variations().find(|axis| axis.tag() == weight_tag);
                for (slot, target) in [
                    (usize::from(italic), 400_u16),
                    (2_usize.saturating_add(usize::from(italic)), 700),
                ] {
                    let weight = variable_weight.as_ref().and_then(|axis| {
                        let weight_value = f32::from(target);
                        (axis.min_value()..=axis.max_value())
                            .contains(&weight_value)
                            .then_some(weight_value)
                    });
                    let actual = if weight.is_some() {
                        target
                    } else {
                        attributes.weight().0
                    };
                    if (actual >= 600) != (target >= 600) {
                        continue;
                    }
                    let score = (
                        !attributes.stretch().is_normal(),
                        actual.abs_diff(target),
                        italic && style != swash::Style::Italic,
                    );
                    if let Some(candidate) = candidates.get_mut(slot)
                        && candidate.as_ref().is_none_or(|best| score < best.score)
                    {
                        *candidate = Some(Candidate {
                            score,
                            bytes: Arc::clone(&bytes),
                            index,
                            weight,
                        });
                    }
                }
            }
        }
        let [regular, italic, bold, bold_italic] = candidates;
        let build = |entry: Option<Candidate>| {
            let candidate = entry?;
            Face::new(candidate.bytes, candidate.index, candidate.weight)
        };
        Some([
            build(regular)?,
            build(italic)?,
            build(bold)?,
            build(bold_italic)?,
        ])
    }

    pub(crate) fn raster(
        &self,
        slot: usize,
    ) -> Option<(swash::FontRef<'_>, impl Iterator<Item = i16> + '_)> {
        let face = self.faces.get(slot)?;
        let mut font = swash::FontRef::from_index(&face.bytes, face.index)?;
        font.key = face.raster_key;
        Some((
            font,
            face.instance.coords().iter().map(|coord| coord.to_bits()),
        ))
    }

    pub(crate) fn fallback(&self, slot: usize) -> Option<&fontdue::Font> {
        let face = self.faces.get(slot)?;
        face.fallback
            .get_or_init(|| {
                fontdue::Font::from_bytes(
                    face.bytes.as_ref(),
                    fontdue::FontSettings {
                        collection_index: u32::try_from(face.index).ok()?,
                        ..fontdue::FontSettings::default()
                    },
                )
                .ok()
            })
            .as_ref()
    }

    fn shape(&self, text: &str, size: f32, style: Style) -> Shape {
        self.shape_tracked(text, size, style, 0.0)
    }

    fn shape_tracked(&self, text: &str, size: f32, style: Style, tracking: f32) -> Shape {
        let face =
            usize::from(style.italic).saturating_add(usize::from(style.bold).saturating_mul(2));
        let Some(data) = self.faces.get(face) else {
            return Shape::default();
        };
        if style.small_caps && !data.small_caps {
            let mut shape = Shape::default();
            for (lower, group) in case_groups(text) {
                let regular = Style {
                    small_caps: false,
                    ..style
                };
                let part = if lower {
                    self.shape(&group.to_uppercase(), size * 0.79, regular)
                } else {
                    self.shape(group, size, regular)
                };
                shape.append(part);
            }
            return shape;
        }
        let Ok(font) =
            FontRef::from_index(&data.bytes, u32::try_from(data.index).unwrap_or(u32::MAX))
        else {
            return Shape::default();
        };
        let shaper = data
            .shaper
            .shaper(&font)
            .instance(Some(&data.instance))
            .build();
        let factor = size / shaper.units_per_em().to_f32().unwrap_or(1.0).max(1.0);
        let mut buffer = UnicodeBuffer::new();
        buffer.push_str(text);
        buffer.guess_segment_properties();
        let features = [
            Feature::new(Tag::new(b"kern"), 1, ..),
            Feature::new(Tag::new(b"liga"), 1, ..),
            Feature::new(Tag::new(b"onum"), 1, ..),
            Feature::new(Tag::new(b"smcp"), u32::from(style.small_caps), ..),
        ];
        let result = shaper.shape(buffer, &features);
        let mut shape = Shape::default();
        let mut previous_cluster = None;
        for (info, position) in result.glyph_infos().iter().zip(result.glyph_positions()) {
            if previous_cluster.is_some_and(|cluster| cluster != info.cluster) {
                shape.width = tracking.mul_add(size, shape.width);
            }
            previous_cluster = Some(info.cluster);
            shape.glyphs.push(Glyph {
                id: u16::try_from(info.glyph_id).unwrap_or_default(),
                face,
                size,
                x: position
                    .x_offset
                    .to_f32()
                    .unwrap_or_default()
                    .mul_add(factor, shape.width),
                y: -(position.y_offset.to_f32().unwrap_or_default() * factor),
            });
            shape.width = position
                .x_advance
                .to_f32()
                .unwrap_or_default()
                .mul_add(factor, shape.width);
        }
        shape
    }
}

fn case_groups(text: &str) -> impl Iterator<Item = (bool, &str)> {
    let mut chars = text.char_indices().peekable();
    std::iter::from_fn(move || {
        let (start, first) = chars.next()?;
        let lower = first.is_lowercase();
        while chars
            .peek()
            .is_some_and(|&(_, ch)| ch.is_lowercase() == lower)
        {
            chars.next();
        }
        let end = chars.peek().map_or(text.len(), |&(i, _)| i);
        Some((lower, text.get(start..end)?))
    })
}

#[derive(Clone)]
pub(crate) struct Glyph {
    pub(crate) id: u16,
    pub(crate) face: usize,
    pub(crate) size: f32,
    pub(crate) x: f32,
    pub(crate) y: f32,
}

#[derive(Default)]
struct Shape {
    glyphs: Vec<Glyph>,
    width: f32,
}

impl Shape {
    fn append(&mut self, other: Self) {
        self.glyphs
            .extend(other.glyphs.into_iter().map(|mut glyph| {
                glyph.x += self.width;
                glyph
            }));
        self.width += other.width;
    }
}

pub(crate) struct PlacedWord {
    pub(crate) id: WordId,
    pub(crate) text: String,
    pub(crate) glyphs: Vec<Glyph>,
    pub(crate) accent: bool,
    pub(crate) starts_word: bool,
    pub(crate) baseline: f32,
    pub(crate) font_size: f32,
}

pub(crate) enum Item {
    Word(PlacedWord),
    Label(Vec<Glyph>),
    Image {
        path: String,
        x: f32,
        y: f32,
        width: u32,
        height: u32,
    },
    Rule {
        x: f32,
        y: f32,
        width: f32,
    },
}

pub(crate) struct Page {
    pub(crate) chapter: usize,
    pub(crate) block: usize,
    pub(crate) items: Vec<Item>,
}

#[derive(Clone, Copy)]
pub(crate) struct Geometry {
    pub(crate) width: u32,
    pub(crate) height: u32,
    pub(crate) scale: f32,
}

#[derive(Default)]
struct Word {
    text: String,
    styles: Vec<(usize, Style)>,
    soft_breaks: Vec<usize>,
}

fn words(runs: &[Run]) -> Vec<Word> {
    let mut words = Vec::new();
    let mut word = Word::default();
    for run in runs {
        for ch in run.text.chars() {
            if ch.is_whitespace() && !matches!(ch, '\u{a0}' | '\u{202f}') {
                if !word.text.is_empty() {
                    words.push(std::mem::take(&mut word));
                }
            } else if ch == '\u{ad}' {
                if !word.text.is_empty() {
                    word.soft_breaks.push(word.text.len());
                }
            } else {
                if word
                    .styles
                    .last()
                    .is_none_or(|&(_, style)| style != run.style)
                {
                    word.styles.push((word.text.len(), run.style));
                }
                word.text.push(ch);
            }
        }
    }
    if !word.text.is_empty() {
        words.push(word);
    }
    words
}

impl Word {
    fn fragment(&self, fonts: &Fonts, size: f32, start: usize, end: usize, hyphen: bool) -> Shape {
        let mut shape = Shape::default();
        for (i, &(offset, style)) in self.styles.iter().enumerate() {
            let limit = self
                .styles
                .get(i.saturating_add(1))
                .map_or(self.text.len(), |&(next, _)| next);
            let from = start.max(offset);
            let to = end.min(limit);
            if from < to
                && let Some(part) = self.text.get(from..to)
            {
                if to == end && hyphen {
                    shape.append(fonts.shape(&format!("{part}-"), size, style));
                } else {
                    shape.append(fonts.shape(part, size, style));
                }
            }
        }
        shape
    }
}

#[derive(Clone, Copy)]
struct Break {
    word: usize,
    offset: usize,
    penalty: f64,
    kind: BreakKind,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum BreakKind {
    Unflagged,
    ExistingHyphen,
    InsertHyphen,
}

impl Break {
    const fn boundary(word: usize) -> Self {
        Self {
            word,
            offset: 0,
            penalty: 0.0,
            kind: BreakKind::Unflagged,
        }
    }
}

#[derive(Clone, Copy)]
struct Line {
    from: Break,
    to: Break,
    space: f32,
    hang: f32,
}

#[derive(Clone, Copy)]
struct Solution {
    cost: f64,
    previous: usize,
    fitness: usize,
    line: Line,
}

fn protrusion(ch: Option<char>, size: f32) -> f32 {
    match ch {
        Some('“' | '”' | '‘' | '’' | '"' | '\'') => size * 0.23,
        Some('.' | ',' | '-' | '‐') => size * 0.15,
        _ => 0.0,
    }
}

type Fragment = (usize, usize, usize, bool);

struct Paragraph<'a> {
    words: Vec<Word>,
    fonts: &'a Fonts,
    size: f32,
    space: f32,
    width: f32,
    fragments: HashMap<Fragment, Shape>,
    prefix: Vec<f32>,
}

impl<'a> Paragraph<'a> {
    fn new(runs: &[Run], fonts: &'a Fonts, size: f32, width: f32) -> Self {
        let words = words(runs);
        let space = fonts.shape(" ", size, Style::default()).width;
        let mut fragments = HashMap::new();
        let mut prefix = vec![0.0];
        for (i, word) in words.iter().enumerate() {
            let shape = word.fragment(fonts, size, 0, word.text.len(), false);
            prefix.push(prefix.last().copied().unwrap_or_default() + shape.width + space);
            fragments.insert((i, 0, word.text.len(), false), shape);
        }
        Self {
            words,
            fonts,
            size,
            space,
            width,
            fragments,
            prefix,
        }
    }

    fn fragment(&mut self, key: Fragment) -> &Shape {
        self.fragments.entry(key).or_insert_with(|| {
            let (word, start, end, hyphen) = key;
            self.words.get(word).map_or_else(Shape::default, |item| {
                item.fragment(self.fonts, self.size, start, end, hyphen)
            })
        })
    }

    fn breaks(&self, indent: f32) -> Vec<Break> {
        let mut breaks = vec![Break::boundary(0)];
        for (i, word) in self.words.iter().enumerate() {
            let body = word.text.trim_matches(|ch: char| !ch.is_alphabetic());
            let start = word.text.len().saturating_sub(
                word.text
                    .trim_start_matches(|ch: char| !ch.is_alphabetic())
                    .len(),
            );
            let mut offsets: Vec<_> = word
                .soft_breaks
                .iter()
                .copied()
                .filter(|&offset| offset < word.text.len())
                .map(|offset| (offset, 30.0, BreakKind::InsertHyphen))
                .collect();
            if !body.is_empty() && body.bytes().all(|ch| ch.is_ascii_alphabetic()) {
                let mut offset = start;
                for syllable in hypher::hyphenate(body, hypher::Lang::English) {
                    offset = offset.saturating_add(syllable.len());
                    if offset < start.saturating_add(body.len()) {
                        offsets.push((offset, 48.0, BreakKind::InsertHyphen));
                    }
                }
            }
            for (offset, ch) in word.text.char_indices() {
                if matches!(ch, '-' | '‐') && offset.saturating_add(ch.len_utf8()) < word.text.len()
                {
                    offsets.push((
                        offset.saturating_add(ch.len_utf8()),
                        26.0,
                        BreakKind::ExistingHyphen,
                    ));
                }
            }
            if self.advance(i.saturating_add(1)) - self.advance(i) - self.space
                > self.width - if i == 0 { indent } else { 0.0 }
            {
                offsets.extend(
                    word.text
                        .grapheme_indices(true)
                        .skip(1)
                        .map(|(offset, _)| (offset, 500.0, BreakKind::Unflagged)),
                );
            }
            offsets.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| f64::total_cmp(&a.1, &b.1)));
            offsets.dedup_by_key(|point| point.0);
            breaks.extend(offsets.into_iter().map(|(offset, penalty, kind)| Break {
                word: i,
                offset,
                penalty,
                kind,
            }));
            breaks.push(Break::boundary(i.saturating_add(1)));
        }
        breaks
    }

    fn last_word(to: Break) -> usize {
        to.word.saturating_sub(usize::from(to.offset == 0))
    }

    fn measure(&mut self, from: Break, to: Break) -> (f32, usize, f32) {
        let last = Self::last_word(to);
        let first_end = self.text(from.word).len();
        let last_end = if to.offset == 0 {
            self.text(last).len()
        } else {
            to.offset
        };
        let gaps = last.saturating_sub(from.word);
        let mut width = if gaps == 0 {
            self.fragment((
                last,
                from.offset,
                last_end,
                to.kind == BreakKind::InsertHyphen,
            ))
            .width
        } else {
            self.fragment((from.word, from.offset, first_end, false))
                .width
                + (self.advance(last) - self.advance(from.word.saturating_add(1)))
                + self
                    .fragment((last, 0, last_end, to.kind == BreakKind::InsertHyphen))
                    .width
                + self.space
        };
        let first_char = self
            .text(from.word)
            .get(from.offset..)
            .unwrap_or_default()
            .chars()
            .next();
        let last_char = if to.kind == BreakKind::InsertHyphen {
            Some('-')
        } else {
            self.text(last)
                .get(..last_end)
                .unwrap_or_default()
                .chars()
                .next_back()
        };
        let hang = protrusion(first_char, self.size);
        width -= hang + protrusion(last_char, self.size);
        (width, gaps, hang)
    }

    fn text(&self, word: usize) -> &str {
        self.words.get(word).map_or("", |value| value.text.as_str())
    }

    fn advance(&self, word: usize) -> f32 {
        self.prefix.get(word).copied().unwrap_or_default()
    }

    fn lines(&mut self, justify: bool, indent: f32) -> Vec<Line> {
        if self.words.is_empty() {
            return Vec::new();
        }
        let breaks = self.breaks(indent);
        let mut best = vec![[None::<Solution>; 4]; breaks.len()];
        let start = Break::boundary(0);
        if let Some(&mut [_, ref mut slot, _, _]) = best.first_mut() {
            *slot = Some(Solution {
                cost: 0.0,
                previous: 0,
                fitness: 1,
                line: Line {
                    from: start,
                    to: start,
                    space: self.space,
                    hang: 0.0,
                },
            });
        }
        for (i, from) in breaks
            .iter()
            .copied()
            .enumerate()
            .take(breaks.len().saturating_sub(1))
        {
            let Some(prior) = best.get(i).copied() else {
                continue;
            };
            if prior.iter().all(Option::is_none) {
                continue;
            }
            let measure = self.width - if i == 0 { indent } else { 0.0 };
            for (j, to) in breaks.iter().copied().enumerate().skip(i.saturating_add(1)) {
                let (width, gaps, hang) = self.measure(from, to);
                let delta = measure - width;
                let last = j == breaks.len().saturating_sub(1);
                let capacity = if justify {
                    gaps.to_f32().unwrap_or(f32::MAX)
                        * self.space
                        * if delta >= 0.0 { 0.64 } else { 0.32 }
                } else {
                    0.0
                };
                if delta < -capacity && j > i.saturating_add(1) {
                    if width > measure + capacity + self.size {
                        break;
                    }
                    continue;
                }
                let (line, fitness, penalty) = self.line_cost(
                    (from, to),
                    (measure, delta, capacity),
                    (gaps, hang),
                    last,
                    justify,
                );
                for (class, previous) in prior
                    .iter()
                    .enumerate()
                    .filter_map(|(class, value)| Some((class, value.as_ref()?)))
                {
                    let transition = if class.abs_diff(fitness) > 1 {
                        3000.0
                    } else {
                        0.0
                    };
                    let cost = previous.cost + penalty + transition;
                    if let Some(slot) = best.get_mut(j).and_then(|states| states.get_mut(fitness))
                        && slot.is_none_or(|old| cost < old.cost)
                    {
                        *slot = Some(Solution {
                            cost,
                            previous: i,
                            fitness: class,
                            line,
                        });
                    }
                }
            }
        }
        Self::backtrack(&best)
    }

    fn backtrack(best: &[[Option<Solution>; 4]]) -> Vec<Line> {
        let mut lines = Vec::new();
        let mut solution = best.last().and_then(|states| {
            states
                .iter()
                .flatten()
                .min_by(|a, b| a.cost.total_cmp(&b.cost))
        });
        while let Some(step) = solution {
            if step.previous == 0 && step.line.to.word == 0 && step.line.to.offset == 0 {
                break;
            }
            lines.push(step.line);
            solution = best
                .get(step.previous)
                .and_then(|states| states.get(step.fitness))
                .and_then(Option::as_ref);
        }
        lines.reverse();
        lines
    }

    fn line_cost(
        &self,
        (from, to): (Break, Break),
        (measure, delta, capacity): (f32, f32, f32),
        (gaps, hang): (usize, f32),
        last: bool,
        justify: bool,
    ) -> (Line, usize, f64) {
        let ratio = if last && delta >= 0.0 {
            0.0
        } else if justify && capacity > 0.0 {
            delta / capacity
        } else {
            delta / (measure * 0.24).max(1.0)
        };
        let fitness: usize = if ratio < -0.5 {
            0
        } else if ratio <= 0.5 {
            1
        } else if ratio <= 1.0 {
            2
        } else {
            3
        };
        let badness = (100.0 * f64::from(ratio.abs()).powi(3)).min(10_000.0);
        let overflow = if delta < -capacity {
            {
                let excess = f64::from(-delta - capacity);
                excess.mul_add(excess, 1e8)
            }
        } else {
            0.0
        };
        let space = if justify && gaps > 0 && (!last || delta < 0.0) {
            self.space + (delta / gaps.to_f32().unwrap_or(f32::MAX)).max(-self.space * 0.32)
        } else {
            self.space
        };
        let line = Line {
            from,
            to,
            space,
            hang,
        };
        let consecutive = if from.kind != BreakKind::Unflagged && to.kind != BreakKind::Unflagged {
            3500.0
        } else {
            0.0
        };
        (line, fitness, {
            let demerit = 10.0 + badness;
            demerit.mul_add(demerit, to.penalty.powi(2)) + consecutive + overflow
        })
    }

    fn place(&mut self, line: Line, mut x: f32, y: f32, mut id: WordId, accent: bool) -> Vec<Item> {
        let font_size = self.size;
        let first = line.from.word;
        let last = Self::last_word(line.to);
        x -= line.hang;
        let mut items = Vec::with_capacity(last.saturating_sub(first).saturating_add(1));
        for i in first..=last {
            let start = if i == first { line.from.offset } else { 0 };
            let end = if i == last && line.to.offset > 0 {
                line.to.offset
            } else {
                self.text(i).len()
            };
            let text = self.text(i).get(start..end).unwrap_or_default().to_owned();
            let shape = self.fragment((
                i,
                start,
                end,
                i == last && line.to.kind == BreakKind::InsertHyphen,
            ));
            id.word = i64::try_from(i).unwrap_or(i64::MAX);
            items.push(Item::Word(PlacedWord {
                id,
                text,
                accent,
                starts_word: start == 0,
                baseline: y,
                font_size,
                glyphs: translate(&shape.glyphs, x, y),
            }));
            x += shape.width + line.space;
        }
        items
    }
}

fn translate(glyphs: &[Glyph], x: f32, y: f32) -> Vec<Glyph> {
    glyphs
        .iter()
        .cloned()
        .map(|mut glyph| {
            glyph.x += x;
            glyph.y += y;
            glyph
        })
        .collect()
}

struct Paginator {
    pages: Vec<Page>,
    width: f32,
    top: f32,
    bottom: f32,
    y: f32,
}

impl Paginator {
    fn start(&mut self, chapter: usize, block: usize) {
        self.pages.push(Page {
            chapter,
            block,
            items: Vec::new(),
        });
        self.y = self.top;
    }

    fn room(&mut self, height: f32, chapter: usize, block: usize) {
        if self.y > self.top && self.y + height > self.bottom {
            self.start(chapter, block);
        }
    }

    fn push(&mut self, item: Item) {
        if let Some(page) = self.pages.last_mut() {
            page.items.push(item);
        }
    }
}

struct Layout<'a> {
    fonts: &'a Fonts,
    images: &'a Images,
    size: f32,
    margin: f32,
}

pub(crate) fn paginate(
    book: &BookDocument,
    fonts: &Fonts,
    images: &Images,
    geometry: Geometry,
    points: f32,
) -> Vec<Page> {
    let width = pixels(geometry.width);
    let height = pixels(geometry.height);
    let size = points * (96.0 / 72.0) * geometry.scale;
    let (margin, band) = if width / geometry.scale < 520.0 {
        (
            (width * 0.065).max(12.0 * geometry.scale),
            (height * 0.075).max(size * 1.35),
        )
    } else {
        (
            (width * 0.11).max((size.mul_add(-33.0, width)) / 2.0),
            (height * 0.105).max(size * 1.75),
        )
    };
    let top = band.min(height * 0.22);
    let mut pages = Paginator {
        pages: Vec::new(),
        width,
        top,
        bottom: height - top,
        y: top,
    };
    let layout = Layout {
        fonts,
        images,
        size,
        margin,
    };
    for (chapter, content) in book.chapters.iter().enumerate() {
        pages.start(chapter, 0);
        let mut gap = 0.0;
        for (index, block) in content.blocks.iter().enumerate() {
            let consecutive = index > 0
                && matches!(block, Block::Paragraph { .. })
                && matches!(
                    content.blocks.get(index.saturating_sub(1)),
                    Some(Block::Paragraph { .. })
                );
            if pages.y > top {
                pages.y += if consecutive { size * 0.22 } else { gap };
            }
            gap = layout.block(&mut pages, block, (chapter, index), consecutive);
        }
    }
    layout.labels(&mut pages, book, height);
    pages.pages
}

impl Layout<'_> {
    fn block(
        &self,
        pages: &mut Paginator,
        block: &Block,
        (chapter, index): (usize, usize),
        consecutive: bool,
    ) -> f32 {
        let (runs, font_size, inset, accent) = match *block {
            Block::Heading { level, ref runs } => (
                runs,
                self.size * if level == 1 { 1.85 } else { 1.36 },
                0.0,
                true,
            ),
            Block::Paragraph { ref runs } => (runs, self.size, 0.0, false),
            Block::Blockquote { ref runs } => (runs, self.size * 0.95, self.size, false),
            Block::Image { ref path, .. } => {
                self.image(pages, path, chapter, index);
                return self.size * 0.70;
            }
            Block::Rule => {
                pages.room(self.size, chapter, index);

                pages.push(Item::Rule {
                    x: pages.width * 0.42,
                    y: self.size.mul_add(0.5, pages.y),
                    width: pages.width * 0.16,
                });
                pages.y += self.size;
                return self.size * 0.55;
            }
        };
        let margin = self.margin + inset;
        let width = (2.0_f32.mul_add(-margin, pages.width)).max(font_size);
        let mut paragraph = Paragraph::new(runs, self.fonts, font_size, width);
        let indent = if consecutive {
            (self.size * 1.25).min(width * 0.25)
        } else {
            0.0
        };
        let lines = paragraph.lines(!accent && width >= self.size * 18.0, indent);
        let leading = font_size * 1.43;
        if accent {
            pages.room(
                lines
                    .len()
                    .to_f32()
                    .unwrap_or_default()
                    .mul_add(leading, self.size * 3.5),
                chapter,
                index,
            );
        }
        let mut first = 0;
        while first < lines.len() {
            let left = lines.len().saturating_sub(first);
            let mut capacity = pages.capacity(leading);
            if capacity < left
                && (capacity < 2 || (capacity == 2 && left == 3))
                && pages.y > pages.top
            {
                pages.start(chapter, index);
                capacity = pages.capacity(leading);
            }
            let mut count = capacity.max(1).min(left);
            if left == count.saturating_add(1) && count > 2 {
                count = count.saturating_sub(1);
            }

            for (offset, line) in lines.iter().skip(first).take(count).copied().enumerate() {
                let id = WordId {
                    chapter: i64::try_from(chapter).unwrap_or(i64::MAX),
                    block: i64::try_from(index).unwrap_or(i64::MAX),
                    word: 0,
                };
                let x = margin
                    + if first == 0 && offset == 0 {
                        indent
                    } else {
                        0.0
                    };
                let items = paragraph.place(line, x, pages.y + font_size, id, accent);
                if let Some(page) = pages.pages.last_mut() {
                    page.items.extend(items);
                }
                pages.y += leading;
            }
            first = first.saturating_add(count);
            if first < lines.len() {
                pages.start(chapter, index);
            }
        }
        self.size * if accent { 0.8 } else { 0.58 }
    }

    fn image(&self, pages: &mut Paginator, path: &str, chapter: usize, block: usize) {
        if let Some(image) = self
            .images
            .get(path)
            .filter(|image| image.width() > 0 && image.height() > 0)
        {
            let width = pixels(image.width());
            let height = pixels(image.height());
            let scale = ((2.0_f32.mul_add(-self.margin, pages.width)).max(1.0) / width)
                .min((pages.bottom - pages.top) / height);
            let w = (scale * width).round().max(1.0);
            let h = (scale * height).round().max(1.0);
            pages.room(h, chapter, block);

            pages.push(Item::Image {
                path: path.to_owned(),
                x: (pages.width - w) / 2.0,
                y: pages.y,
                width: w.to_u32().unwrap_or(1),
                height: h.to_u32().unwrap_or(1),
            });
            pages.y += h;
        }
    }

    fn labels(&self, pages: &mut Paginator, book: &BookDocument, height: f32) {
        let size = (self.size * 0.68).min(pages.top * 0.42);
        for (index, page) in pages.pages.iter_mut().enumerate() {
            let title = book
                .chapters
                .get(page.chapter)
                .map_or("", |chapter| chapter.title.as_str());
            let number = index.saturating_add(1).to_string();
            for (label, baseline, tracking) in [
                (title, pages.top * 0.57, 0.045),
                (&number, pages.top.mul_add(-0.42, height), 0.0),
            ] {
                let available = (pages.width - self.margin).max(1.0);
                let shape = self
                    .fonts
                    .shape_tracked(label, size, Style::default(), tracking);
                let fitting = if shape.width > available {
                    self.fonts.shape_tracked(
                        label,
                        size * available / shape.width,
                        Style::default(),
                        tracking,
                    )
                } else {
                    shape
                };
                page.items.push(Item::Label(translate(
                    &fitting.glyphs,
                    (pages.width - fitting.width) / 2.0,
                    baseline,
                )));
            }
        }
    }
}

impl Paginator {
    fn capacity(&self, leading: f32) -> usize {
        ((self.bottom - self.y) / leading)
            .floor()
            .max(0.0)
            .to_usize()
            .unwrap_or_default()
    }
}
