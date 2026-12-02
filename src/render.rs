use std::{collections::HashMap, sync::LazyLock};

use image::{Rgba, RgbaImage};
use num_traits::ToPrimitive;
use starlex_api::wire::WordId;
use swash::{
    scale::{Render, ScaleContext, Source, image::Image},
    zeno::{Format, Placement, Vector},
};

use crate::typeset::{Fonts, Geometry, Glyph, Images, Item, Page, pixels};

const PAPER: Rgba<u8> = Rgba([250, 247, 240, 255]);
const INK: [u8; 3] = [31, 28, 24];
const ACCENT: [u8; 3] = [140, 62, 36];
const MUTED: [u8; 3] = [117, 106, 91];
const GAMMA: f32 = 1.55;

static LINEAR: LazyLock<[f32; 256]> = LazyLock::new(|| {
    std::array::from_fn(|value| (value.to_f32().unwrap_or_default() / 255.0).powf(GAMMA))
});
static SRGB: LazyLock<[u8; 4096]> = LazyLock::new(|| {
    std::array::from_fn(|value| {
        ((value.to_f32().unwrap_or_default() / 4095.0).powf(GAMMA.recip()) * 255.0)
            .round()
            .to_u8()
            .unwrap_or_default()
    })
});

#[derive(Clone, Copy)]
struct Bounds {
    left: u32,
    top: u32,
    right: u32,
    bottom: u32,
}

impl Bounds {
    fn union(self, other: Self) -> Self {
        Self {
            left: self.left.min(other.left),
            top: self.top.min(other.top),
            right: self.right.max(other.right),
            bottom: self.bottom.max(other.bottom),
        }
    }

    fn distance(self, x: f32, y: f32) -> f32 {
        let dx = (pixels(self.left) - x).max(x - pixels(self.right)).max(0.0);
        let dy = (pixels(self.top) - y).max(y - pixels(self.bottom)).max(0.0);
        dx.mul_add(dx, 4.0 * dy.powi(2))
    }
}

struct RenderedWord {
    id: WordId,
    text: String,
    bounds: Bounds,
    starts_word: bool,
    baseline: i32,
    size: f32,
}

pub(crate) struct RenderedPage {
    base: RgbaImage,
    words: Vec<RenderedWord>,
    padding: u32,
}

pub(crate) const fn anchor(id: WordId) -> (i64, i64, i64) {
    (id.chapter, id.block, id.word)
}

pub(crate) type WordRange = (WordId, WordId);

impl RenderedPage {
    pub(crate) fn size(&self) -> (u32, u32) {
        self.base.dimensions()
    }

    pub(crate) fn rgba(&self) -> &[u8] {
        self.base.as_raw()
    }

    pub(crate) fn hit(&self, x: f32, y: f32, radius: f32) -> Option<WordId> {
        let (word, distance) = self
            .words
            .iter()
            .map(|word| (word, word.bounds.distance(x, y)))
            .min_by(|a, b| a.1.total_cmp(&b.1))?;
        (distance <= radius.powi(2)).then_some(word.id)
    }

    pub(crate) fn text(&self, range: Option<WordRange>) -> String {
        let mut result = String::new();
        let mut previous: Option<WordId> = None;
        for word in &self.words {
            if range.is_some_and(|(start, end)| {
                !(anchor(start)..=anchor(end)).contains(&anchor(word.id))
            }) {
                continue;
            }
            if let Some(id) = previous {
                if id.block != word.id.block {
                    result.push_str("\n\n");
                } else if word.starts_word || id != word.id {
                    result.push(' ');
                }
            }
            result.push_str(&word.text);
            previous = Some(word.id);
        }
        result
    }

    pub(crate) fn tinted(
        &self,
        saved: &[WordRange],
        active: Option<WordRange>,
    ) -> Option<RgbaImage> {
        let mut bands: Vec<(i32, [u8; 3], Bounds)> = Vec::new();
        let mut adjacent = false;
        for word in &self.words {
            let contains = |(start, end)| (anchor(start)..=anchor(end)).contains(&anchor(word.id));
            let color = if active.is_some_and(contains) {
                [255, 226, 204]
            } else if saved.iter().copied().any(contains) {
                [255, 232, 158]
            } else {
                adjacent = false;
                continue;
            };
            let baseline = word.baseline.to_f32().unwrap_or_default();
            let mut band = Bounds {
                left: word.bounds.left.saturating_sub(self.padding),
                top: word
                    .size
                    .mul_add(-0.86, baseline)
                    .floor()
                    .max(0.0)
                    .to_u32()
                    .unwrap_or_default(),
                right: word
                    .bounds
                    .right
                    .saturating_add(self.padding)
                    .min(self.base.width()),
                bottom: word
                    .size
                    .mul_add(0.26, baseline)
                    .ceil()
                    .to_u32()
                    .unwrap_or_default()
                    .min(self.base.height()),
            };
            if adjacent
                && let Some(&mut (y, ref mut tint, ref mut bounds)) = bands.last_mut()
                && y == word.baseline
            {
                if *tint == color {
                    *bounds = bounds.union(band);
                    continue;
                }
                if bounds.right > band.left {
                    let split = band
                        .left
                        .midpoint(bounds.right)
                        .max(bounds.left)
                        .min(band.right);
                    bounds.right = split;
                    band.left = split;
                }
            }
            bands.push((word.baseline, color, band));
            adjacent = true;
        }
        if bands.is_empty() {
            return None;
        }
        let mut canvas = self.base.clone();
        for (_, color, bounds) in bands {
            for y in bounds.top..bounds.bottom {
                for x in bounds.left..bounds.right {
                    if let Some(pixel) = canvas.get_pixel_mut_checked(x, y) {
                        for (value, tint) in pixel.0.iter_mut().zip(color) {
                            let product = u16::from(*value).saturating_mul(u16::from(tint));
                            *value =
                                u8::try_from(product.saturating_add(127) / 255).unwrap_or_default();
                        }
                    }
                }
            }
        }
        Some(canvas)
    }
}

#[derive(Hash, PartialEq, Eq)]
struct GlyphKey {
    face: usize,
    id: u16,
    size: u32,
    phase: u8,
}

#[derive(Default)]
pub(crate) struct Rasterizer {
    context: ScaleContext,
    masks: HashMap<GlyphKey, Option<Image>>,
}

fn subpixel(value: f32) -> (i32, u8) {
    let eighth = (value * 8.0).round().to_i32().unwrap_or_default();
    (
        eighth.div_euclid(8),
        u8::try_from(eighth.rem_euclid(8)).unwrap_or_default(),
    )
}

impl Rasterizer {
    pub(crate) fn page(
        &mut self,
        page: &Page,
        geometry: Geometry,
        fonts: &Fonts,
        images: &Images,
    ) -> RenderedPage {
        let mut base = RgbaImage::from_pixel(geometry.width, geometry.height, PAPER);
        let mut words = Vec::new();
        for item in &page.items {
            match *item {
                Item::Word(ref word) => {
                    let color = if word.accent { ACCENT } else { INK };
                    if let Some(bounds) = self.glyphs(&mut base, fonts, &word.glyphs, color) {
                        words.push(RenderedWord {
                            id: word.id,
                            text: word.text.clone(),
                            bounds,
                            starts_word: word.starts_word,
                            baseline: word.baseline.round().to_i32().unwrap_or_default(),
                            size: word.font_size,
                        });
                    }
                }
                Item::Label(ref glyphs) => {
                    self.glyphs(&mut base, fonts, glyphs, MUTED);
                }
                Item::Rule { x, y, width } => {
                    let left = x.to_u32().unwrap_or_default();
                    let top = y.to_u32().unwrap_or_default();
                    let right = (x + width).to_u32().unwrap_or_default();
                    let bottom = (y + geometry.scale).to_u32().unwrap_or_default();
                    for row in top..bottom {
                        for col in left..right {
                            if let Some(pixel) = base.get_pixel_mut_checked(col, row) {
                                over(pixel, ACCENT, 185);
                            }
                        }
                    }
                }
                Item::Image {
                    ref path,
                    x,
                    y,
                    width,
                    height,
                } => {
                    if let Some(image) = images.get(path) {
                        let scaled = image::imageops::resize(
                            image,
                            width,
                            height,
                            image::imageops::FilterType::Lanczos3,
                        );
                        let left = x.round().to_u32().unwrap_or_default();
                        let top = y.round().to_u32().unwrap_or_default();
                        for (col, row, &Rgba([red, green, blue, alpha])) in
                            scaled.enumerate_pixels()
                        {
                            if let Some(pixel) = base.get_pixel_mut_checked(
                                left.saturating_add(col),
                                top.saturating_add(row),
                            ) {
                                over(pixel, [red, green, blue], alpha);
                            }
                        }
                    }
                }
            }
        }
        RenderedPage {
            base,
            words,
            padding: (2.0 * geometry.scale).round().to_u32().unwrap_or_default(),
        }
    }

    fn glyphs(
        &mut self,
        canvas: &mut RgbaImage,
        fonts: &Fonts,
        glyphs: &[Glyph],
        color: [u8; 3],
    ) -> Option<Bounds> {
        let mut bounds: Option<Bounds> = None;
        for glyph in glyphs {
            let (x, phase) = subpixel(glyph.x);
            let y = glyph.y.round().to_i32().unwrap_or_default();
            if self.masks.len() >= 8192 {
                self.masks.clear();
            }
            let key = GlyphKey {
                face: glyph.face,
                id: glyph.id,
                size: glyph.size.to_bits(),
                phase,
            };
            let mask = self.masks.entry(key).or_insert_with(|| {
                let (font, coords) = fonts.raster(glyph.face)?;
                let mut scaler = self
                    .context
                    .builder(font)
                    .size(glyph.size)
                    .hint(false)
                    .normalized_coords(coords)
                    .build();
                Render::new(&[Source::Outline])
                    .format(Format::Alpha)
                    .offset(Vector::new(f32::from(phase) / 8.0, 0.0))
                    .render(&mut scaler, glyph.id)
                    .or_else(|| fallback(fonts, glyph))
            });
            if let Some(image) = mask.as_ref() {
                paint_mask(canvas, image, (x, y), color, &mut bounds);
            }
        }
        bounds
    }
}

fn fallback(fonts: &Fonts, glyph: &Glyph) -> Option<Image> {
    let font = fonts.fallback(glyph.face)?;
    if glyph.id >= font.glyph_count() {
        return None;
    }
    let (metrics, data) = font.rasterize_indexed(glyph.id, glyph.size);
    if data.is_empty() {
        return None;
    }
    Some(Image {
        placement: Placement {
            left: metrics.xmin,
            top: metrics
                .ymin
                .saturating_add(i32::try_from(metrics.height).ok()?),
            width: u32::try_from(metrics.width).ok()?,
            height: u32::try_from(metrics.height).ok()?,
        },
        data,
        ..Image::default()
    })
}

fn paint_mask(
    canvas: &mut RgbaImage,
    image: &Image,
    (x, y): (i32, i32),
    color: [u8; 3],
    bounds: &mut Option<Bounds>,
) {
    let placement = image.placement;
    let left = x.saturating_add(placement.left);
    let top = y.saturating_sub(placement.top);
    let Ok(stride) = usize::try_from(placement.width) else {
        return;
    };
    if stride == 0 {
        return;
    }
    for (row, mask) in image.data.chunks(stride).enumerate() {
        let Ok(py) = u32::try_from(top.saturating_add(i32::try_from(row).unwrap_or(i32::MAX)))
        else {
            continue;
        };
        for (col, alpha) in mask
            .iter()
            .copied()
            .enumerate()
            .filter(|&(_, alpha)| alpha != 0)
        {
            let Ok(px) = u32::try_from(left.saturating_add(i32::try_from(col).unwrap_or(i32::MAX)))
            else {
                continue;
            };
            if let Some(pixel) = canvas.get_pixel_mut_checked(px, py) {
                over(pixel, color, alpha);
                let area = Bounds {
                    left: px,
                    top: py,
                    right: px.saturating_add(1),
                    bottom: py.saturating_add(1),
                };
                *bounds = Some(bounds.map_or(area, |region| region.union(area)));
            }
        }
    }
}

fn over(pixel: &mut Rgba<u8>, color: [u8; 3], alpha: u8) {
    let coverage = f32::from(alpha) / 255.0;
    for (background, foreground) in pixel.0.iter_mut().zip(color) {
        let paper = LINEAR
            .get(usize::from(*background))
            .copied()
            .unwrap_or_default();
        let ink = LINEAR
            .get(usize::from(foreground))
            .copied()
            .unwrap_or_default();
        let linear = (ink - paper).mul_add(coverage, paper);
        if let Some(value) = (linear * 4095.0)
            .round()
            .to_usize()
            .and_then(|index| SRGB.get(index))
        {
            *background = *value;
        }
    }
}
