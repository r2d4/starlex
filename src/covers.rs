use std::{
    collections::{HashMap, HashSet, VecDeque},
    sync::Arc,
    time::Duration,
};

use fontdue::layout::{
    CoordinateSystem, GlyphPosition, HorizontalAlign, Layout, LayoutSettings, TextStyle,
    VerticalAlign,
};
use image::{
    Pixel, Rgba, RgbaImage,
    imageops::{self, FilterType},
};
use num_traits::ToPrimitive;
use tokio::{
    task::JoinSet,
    time::{Instant, sleep_until},
};

use crate::{Result, client::Client, kitty::Bitmap, typeset::Fonts};

const WIDTH: u32 = 360;
const HEIGHT: u32 = 540;
const BOOK_WIDTH: u32 = 312;
const BOOK_HEIGHT: u32 = 468;
const LEFT: u32 = 22;
const TOP: u32 = 28;
const CREAM: Rgba<u8> = Rgba([244, 226, 185, 255]);

pub(crate) struct Subject {
    pub(crate) id: String,
    pub(crate) title: String,
    pub(crate) author: String,
}

struct Preview {
    bytes: Option<Vec<u8>>,
    bitmap: Bitmap,
    serial: u64,
}

#[derive(Default)]
pub(crate) struct Covers {
    cache: HashMap<String, Preview>,
    order: VecDeque<String>,
    pending: Option<(Subject, Instant)>,
    loading: HashSet<String>,
    jobs: JoinSet<Result<(String, Preview)>>,
    serial: u64,
}

impl Covers {
    pub(crate) fn select(&mut self, subject: Option<Subject>) {
        let Some(book) = subject else {
            self.pending = None;
            return;
        };
        if self.cache.contains_key(&book.id) {
            self.touch(&book.id);
            self.pending = None;
        } else if self.loading.contains(&book.id) {
            self.pending = None;
        } else if self
            .pending
            .as_ref()
            .is_none_or(|request| request.0.id != book.id)
        {
            let start = Instant::now()
                .checked_add(Duration::from_millis(85))
                .unwrap_or_else(Instant::now);
            self.pending = Some((book, start));
        }
    }

    fn fetch(&mut self, client: &Client, fonts: &Arc<Fonts>, book: Subject) {
        let api = client.clone();
        let face = Arc::clone(fonts);
        self.serial = self.serial.saturating_add(1);
        let serial = self.serial;
        self.loading.insert(book.id.clone());
        self.jobs.spawn(async move {
            let bytes = api.cover(&book.id).await.ok().flatten();
            tokio::task::spawn_blocking(move || {
                let canvas = paint(&book, &face, bytes.as_deref());
                let bitmap = Bitmap::encode(canvas.as_raw(), canvas.dimensions())?;
                Ok((
                    book.id,
                    Preview {
                        bytes,
                        bitmap,
                        serial,
                    },
                ))
            })
            .await?
        });
    }

    fn touch(&mut self, id: &str) {
        self.order.retain(|entry| entry != id);
        self.order.push_back(id.to_owned());
    }

    pub(crate) fn bitmap(&self, id: &str) -> Option<(&Bitmap, u64)> {
        self.cache
            .get(id)
            .map(|entry| (&entry.bitmap, entry.serial))
    }

    pub(crate) async fn ready(&mut self, client: &Client, fonts: &Arc<Fonts>) -> Result<()> {
        let deadline = self.pending.as_ref().map(|request| request.1);
        let result = tokio::select! {
            result = self.jobs.join_next(), if !self.jobs.is_empty() => result,
            () = wait(deadline), if self.loading.len() < 4 => {
                if let Some((book, _)) = self.pending.take() {
                    self.fetch(client, fonts, book);
                }
                return Ok(());
            }
            () = std::future::pending::<()>() => return Ok(()),
        };
        let Some(completed) = result else {
            return Ok(());
        };
        let (id, mut preview) = completed??;
        self.loading.remove(&id);
        if preview
            .bytes
            .as_ref()
            .is_some_and(|bytes| bytes.len() > 2_000_000)
        {
            preview.bytes = None;
        }
        self.touch(&id);
        self.cache.insert(id, preview);
        if self.order.len() > 48
            && let Some(oldest) = self.order.pop_front()
        {
            self.cache.remove(&oldest);
        }
        Ok(())
    }
}

async fn wait(deadline: Option<Instant>) {
    if let Some(start) = deadline {
        sleep_until(start).await;
    } else {
        std::future::pending::<()>().await;
    }
}

fn paint(book: &Subject, fonts: &Fonts, bytes: Option<&[u8]>) -> RgbaImage {
    let mut card = RgbaImage::from_pixel(WIDTH, HEIGHT, Rgba([250, 247, 240, 255]));
    frame(&mut card, Rgba([221, 211, 192, 255]));
    for spread in (1..=10_u32).rev() {
        let shade =
            224_u8.saturating_add(u8::try_from(spread).unwrap_or_default().saturating_mul(2));
        let shadow = RgbaImage::from_pixel(
            BOOK_WIDTH.saturating_add(spread.saturating_mul(2)),
            BOOK_HEIGHT.saturating_add(spread.saturating_mul(2)),
            Rgba([
                shade,
                shade.saturating_sub(5),
                shade.saturating_sub(12),
                255,
            ]),
        );
        imageops::replace(
            &mut card,
            &shadow,
            i64::from(LEFT.saturating_add(3).saturating_sub(spread)),
            i64::from(TOP.saturating_add(6).saturating_sub(spread)),
        );
    }
    let cover = bytes.and_then(|data| image::load_from_memory(data).ok());
    let mut panel = cover.map_or_else(
        || cloth(book, fonts),
        |image| {
            image
                .resize_to_fill(BOOK_WIDTH, BOOK_HEIGHT, FilterType::Lanczos3)
                .into_rgba8()
        },
    );
    for (x, _, pixel) in panel.enumerate_pixels_mut().filter(|&(x, _, _)| x < 10) {
        let [r, g, b, a] = pixel.0;
        let shade = u8::try_from(x.abs_diff(4).saturating_mul(4)).unwrap_or_default();
        *pixel = Rgba([
            r.saturating_sub(shade),
            g.saturating_sub(shade),
            b.saturating_sub(shade),
            a,
        ]);
    }
    imageops::overlay(&mut card, &panel, i64::from(LEFT), i64::from(TOP));
    card
}

fn frame(image: &mut RgbaImage, ink: Rgba<u8>) {
    let right = image.width().saturating_sub(1);
    let bottom = image.height().saturating_sub(1);
    for (x, y, pixel) in image.enumerate_pixels_mut() {
        if x == 0 || y == 0 || x == right || y == bottom {
            *pixel = ink;
        }
    }
}

fn cloth(book: &Subject, fonts: &Fonts) -> RgbaImage {
    let colors = [
        [38, 66, 54, 255],
        [104, 47, 53, 255],
        [48, 62, 84, 255],
        [130, 88, 46, 255],
        [70, 51, 42, 255],
        [82, 55, 77, 255],
    ];
    let hash = book.id.bytes().fold(0_usize, |sum, byte| {
        sum.wrapping_mul(31).wrapping_add(usize::from(byte))
    });
    let color = colors
        .get(hash.checked_rem(colors.len()).unwrap_or_default())
        .copied()
        .unwrap_or([38, 66, 54, 255]);
    let mut panel = RgbaImage::from_pixel(BOOK_WIDTH, BOOK_HEIGHT, Rgba(color));
    for (x, y, pixel) in panel.enumerate_pixels_mut() {
        if ((19..=292).contains(&x) && matches!(y, 19 | 448))
            || ((19..=448).contains(&y) && matches!(x, 19 | 292))
            || ((115..=197).contains(&x) && y == 294)
        {
            *pixel = Rgba([193, 168, 126, 255]);
        } else if (x ^ y).is_multiple_of(3) {
            let [r, g, b, a] = color;
            *pixel = Rgba([
                r.saturating_add(3),
                g.saturating_add(3),
                b.saturating_add(3),
                a,
            ]);
        }
    }
    if let Some(font) = fonts.fallback(0) {
        lettering(&mut panel, font, &book.title, 34.0, (68, 274));
        lettering(&mut panel, font, &book.author, 23.0, (326, 425));
    }
    panel
}

fn lettering(
    panel: &mut RgbaImage,
    font: &fontdue::Font,
    text: &str,
    size: f32,
    (top, bottom): (u32, u32),
) {
    let clean = text.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut layout = Layout::new(CoordinateSystem::PositiveYDown);
    layout.reset(&LayoutSettings {
        x: 39.0,
        y: crate::typeset::pixels(top),
        max_width: Some(234.0),
        max_height: Some(crate::typeset::pixels(bottom.saturating_sub(top))),
        horizontal_align: HorizontalAlign::Center,
        vertical_align: VerticalAlign::Middle,
        ..LayoutSettings::default()
    });
    layout.append(&[font], &TextStyle::new(&clean, size, 0));
    for glyph in layout.glyphs() {
        if let (Some(x), Some(y)) = (glyph.x.to_u32(), glyph.y.to_u32())
            && y.saturating_add(u32::try_from(glyph.height).unwrap_or(u32::MAX)) <= bottom
        {
            paint_glyph(panel, font, glyph, (x, y));
        }
    }
}

fn paint_glyph(
    panel: &mut RgbaImage,
    font: &fontdue::Font,
    glyph: &GlyphPosition,
    (x, y): (u32, u32),
) {
    let (metrics, coverage) = font.rasterize_config(glyph.key);
    if metrics.width == 0 {
        return;
    }
    let [red, green, blue, _] = CREAM.0;
    for (row, samples) in coverage.chunks(metrics.width).enumerate() {
        let vertical = y.saturating_add(u32::try_from(row).unwrap_or(u32::MAX));
        for (col, &alpha) in samples.iter().enumerate().filter(|&(_, &alpha)| alpha > 0) {
            let horizontal = x.saturating_add(u32::try_from(col).unwrap_or(u32::MAX));
            if let Some(pixel) = panel.get_pixel_mut_checked(horizontal, vertical) {
                pixel.blend(&Rgba([red, green, blue, alpha]));
            }
        }
    }
}
