use fontdue::{
    Font,
    layout::{CoordinateSystem, GlyphPosition, Layout as TextLayout, LayoutSettings, TextStyle},
};
use image::{Pixel, Rgba, RgbaImage, imageops};
use num_traits::ToPrimitive;
use starlex_api::wire::{ApiSession, BookSummary, SessionStatus};
use unicode_segmentation::UnicodeSegmentation;

use crate::{
    covers::Covers,
    kitty::Screen,
    typeset::{Fonts, Geometry, pixels},
};

pub(crate) const PAPER: Rgba<u8> = Rgba([250, 247, 240, 255]);
pub(crate) const CARD: Rgba<u8> = Rgba([243, 238, 227, 255]);
pub(crate) const BORDER: Rgba<u8> = Rgba([227, 218, 204, 255]);
pub(crate) const INK: Rgba<u8> = Rgba([31, 28, 24, 255]);
pub(crate) const MUTED: Rgba<u8> = Rgba([117, 106, 91, 255]);
pub(crate) const ACCENT: Rgba<u8> = Rgba([140, 62, 36, 255]);
const TRACK: Rgba<u8> = Rgba([229, 221, 208, 255]);
const GOLD: Rgba<u8> = Rgba([231, 207, 160, 255]);
const MAX_COVER: u32 = 168;
const GRID_HEADING: u32 = 46;
const BOTTOM_PAD: u32 = 12;
const MIN_GRID_HEIGHT: u32 = 240;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Focus {
    Session(usize),
    Book(usize),
}

#[derive(Clone, Copy)]
struct HitRect {
    rect: Rect,
    target: Focus,
}

#[derive(Clone, Copy)]
pub(crate) struct Rect {
    pub(crate) x: u32,
    pub(crate) y: u32,
    pub(crate) w: u32,
    pub(crate) h: u32,
}

impl Rect {
    pub(crate) const fn new(x: u32, y: u32, w: u32, h: u32) -> Self {
        Self { x, y, w, h }
    }

    pub(crate) const fn inset(self, amount: u32) -> Self {
        Self::new(
            self.x.saturating_add(amount),
            self.y.saturating_add(amount),
            self.w.saturating_sub(amount.saturating_mul(2)),
            self.h.saturating_sub(amount.saturating_mul(2)),
        )
    }

    pub(crate) fn contains(self, (x, y): (f32, f32)) -> bool {
        x >= pixels(self.x)
            && x < pixels(self.x.saturating_add(self.w))
            && y >= pixels(self.y)
            && y < pixels(self.y.saturating_add(self.h))
    }
}

#[derive(Clone, Copy)]
pub(crate) struct Layout {
    pub(crate) columns: usize,
    pub(crate) rows: usize,
    pub(crate) cards: usize,
    bounds: Bounds,
}

#[derive(Clone, Copy)]
struct Bounds {
    geometry: Geometry,
    margin: u32,
    gap: u32,
    stacked: bool,
    session_y: u32,
    card_height: u32,
    grid_label: u32,
    grid_top: u32,
    tile_width: u32,
    tile_height: u32,
    cover_width: u32,
}

impl Layout {
    pub(crate) fn new(screen: Screen, sessions: bool) -> Self {
        let geometry = screen.geometry();
        let margin = geometry
            .width
            .checked_div(28)
            .unwrap_or_default()
            .clamp(12, 64);
        let gap = margin.clamp(16, 36);
        let width = geometry.width.saturating_sub(margin.saturating_mul(2));
        let stacked = width < 760;
        let header = if stacked { 114_u32 } else { 86_u32 };
        let session_y = header.saturating_add(42);
        let shelf_gap = if geometry.height < 800 { 22 } else { 34 };
        let card_height = geometry
            .height
            .saturating_sub(session_y)
            .saturating_sub(shelf_gap)
            .saturating_sub(GRID_HEADING)
            .saturating_sub(BOTTOM_PAD)
            .saturating_sub(MIN_GRID_HEIGHT)
            .clamp(120, 284);
        let grid_label = if sessions {
            session_y
                .saturating_add(card_height)
                .saturating_add(shelf_gap)
        } else {
            header
        };
        let grid_top = grid_label.saturating_add(GRID_HEADING);
        let available = geometry
            .height
            .saturating_sub(grid_top)
            .saturating_sub(BOTTOM_PAD);
        let columns = width.checked_div(215).unwrap_or_default().clamp(2, 10);
        let tile_width = width.checked_div(columns).unwrap_or_default();
        let cover_width = grid_cover_width(tile_width, gap, available);
        let tile_height = cover_height(cover_width).saturating_add(112);
        let rows = available
            .saturating_add(12)
            .checked_div(tile_height)
            .unwrap_or_default()
            .max(1);
        let cards = width
            .saturating_add(gap)
            .checked_div(560)
            .unwrap_or_default()
            .clamp(1, 4);
        Self {
            columns: count(columns),
            rows: count(rows),
            cards: count(cards),
            bounds: Bounds {
                geometry,
                margin,
                gap,
                stacked,
                session_y,
                card_height,
                grid_label,
                grid_top,
                tile_width,
                tile_height,
                cover_width,
            },
        }
    }

    fn card(self, slot: usize) -> Rect {
        let b = self.bounds;
        let width = b.geometry.width.saturating_sub(b.margin.saturating_mul(2));
        let pitch = width
            .saturating_add(b.gap)
            .checked_div(number(self.cards))
            .unwrap_or_default();
        Rect::new(
            b.margin.saturating_add(number(slot).saturating_mul(pitch)),
            b.session_y,
            pitch.saturating_sub(b.gap),
            b.card_height,
        )
    }

    fn tile(self, slot: usize) -> Rect {
        let b = self.bounds;
        let column = number(slot.checked_rem(self.columns).unwrap_or_default());
        let row = number(slot.checked_div(self.columns).unwrap_or_default());
        Rect::new(
            b.margin.saturating_add(column.saturating_mul(b.tile_width)),
            b.grid_top.saturating_add(row.saturating_mul(b.tile_height)),
            b.tile_width,
            b.tile_height.saturating_sub(12),
        )
    }

    pub(crate) fn over_sessions(self, point: (f32, f32)) -> bool {
        let b = self.bounds;
        b.grid_label > b.session_y
            && Rect::new(
                0,
                b.session_y.saturating_sub(42),
                b.geometry.width,
                b.card_height.saturating_add(42),
            )
            .contains(point)
    }

    pub(crate) const fn page(self) -> usize {
        self.columns.saturating_mul(self.rows)
    }
}

fn number(value: usize) -> u32 {
    u32::try_from(value).unwrap_or(u32::MAX)
}

fn count(value: u32) -> usize {
    usize::try_from(value).unwrap_or(1)
}

fn grid_cover_width(tile: u32, gap: u32, height: u32) -> u32 {
    let preferred = tile.saturating_sub(gap).clamp(20, 140);
    let comfortable = cover_height(preferred.min(116)).saturating_add(112);
    let rows = height
        .saturating_add(12)
        .checked_div(comfortable)
        .unwrap_or_default()
        .max(1);
    let room = height
        .saturating_add(12)
        .checked_div(rows)
        .unwrap_or_default();
    let vertical = room
        .saturating_sub(112)
        .checked_div(3)
        .unwrap_or_default()
        .saturating_mul(2);
    preferred.min(vertical.max(20))
}

fn cover_height(width: u32) -> u32 {
    width.saturating_mul(3).checked_div(2).unwrap_or_default()
}

pub(crate) struct Frame {
    pub(crate) canvas: RgbaImage,
    hits: Vec<HitRect>,
}

impl Frame {
    pub(crate) fn hit(&self, point: (f32, f32)) -> Option<Focus> {
        if !Rect::new(0, 0, self.canvas.width(), self.canvas.height()).contains(point) {
            return None;
        }
        self.hits
            .iter()
            .find(|hit| hit.rect.contains(point))
            .map(|hit| hit.target)
    }

    fn register(&mut self, rect: Rect, target: Focus) {
        self.hits.push(HitRect { rect, target });
    }
}

pub(crate) struct Shelf<'a> {
    pub(crate) sessions: &'a [&'a ApiSession],
    pub(crate) books: &'a [&'a BookSummary],
    pub(crate) session_start: usize,
    pub(crate) book_start: usize,
    pub(crate) focus: Option<Focus>,
    pub(crate) query: &'a str,
}

pub(crate) struct Painter<'a> {
    fonts: &'a Fonts,
    covers: &'a Covers,
    frame: Frame,
}

impl Shelf<'_> {
    pub(crate) fn paint(&self, layout: Layout, fonts: &Fonts, covers: &Covers) -> Frame {
        let b = layout.bounds;
        let mut painter = Painter::new(b.geometry, fonts, covers);
        painter.header(b, self);
        if !self.query.is_empty() && self.sessions.is_empty() && self.books.is_empty() {
            painter.empty_search(b, self.query);
        } else {
            if !self.sessions.is_empty() {
                painter.sessions(layout, self);
            }
            painter.library(layout, self);
        }
        painter.frame
    }

    pub(crate) fn cover_ids(&self, layout: Layout) -> Vec<(&str, bool)> {
        self.sessions
            .iter()
            .skip(self.session_start)
            .take(layout.cards)
            .map(|session| (session.book_id.as_str(), true))
            .chain(
                self.books
                    .iter()
                    .skip(self.book_start)
                    .take(layout.page().saturating_add(layout.columns))
                    .enumerate()
                    .map(|(slot, book)| (book.id.as_str(), slot < layout.page())),
            )
            .collect()
    }
}

impl<'a> Painter<'a> {
    pub(crate) fn new(geometry: Geometry, fonts: &'a Fonts, covers: &'a Covers) -> Self {
        Self::over(
            RgbaImage::from_pixel(geometry.width, geometry.height, PAPER),
            fonts,
            covers,
        )
    }

    pub(crate) const fn over(canvas: RgbaImage, fonts: &'a Fonts, covers: &'a Covers) -> Self {
        Self {
            fonts,
            covers,
            frame: Frame {
                canvas,
                hits: Vec::new(),
            },
        }
    }

    pub(crate) fn finish(self) -> RgbaImage {
        self.frame.canvas
    }
}

impl Painter<'_> {
    fn header(&mut self, b: Bounds, content: &Shelf<'_>) {
        let x = b.margin;
        let width = b.geometry.width.saturating_sub(x.saturating_mul(2));
        self.text(
            Rect::new(x, 16, width.min(224), 54),
            "Starlex",
            52.0,
            INK,
            Lettering::Bold,
        );
        let count = format!(
            "{} · {}",
            quantity(content.sessions.len(), "session"),
            quantity(content.books.len(), "book")
        );
        if !content.query.is_empty() {
            let matches = content.sessions.len().saturating_add(content.books.len());
            if matches > 0 {
                self.filter_badge(b, width, content.query, matches);
            }
            return;
        }
        let (rect, style) = if b.stacked {
            (Rect::new(x, 71, width, 30), Lettering::Body)
        } else {
            (
                Rect::new(x.saturating_add(244), 32, width.saturating_sub(244), 30),
                Lettering::Right,
            )
        };
        self.text(rect, &count, 24.0, MUTED, style);
    }

    fn filter_badge(&mut self, b: Bounds, width: u32, query: &str, matches: usize) {
        let (x, y, available) = if b.stacked {
            (b.margin, 66, width)
        } else {
            (b.margin.saturating_add(244), 25, width.saturating_sub(244))
        };
        let badge = Rect::new(x, y, available.min(680), 39);
        let tint = Rgba([246, 226, 214, 255]);
        self.panel(badge, 13, 1, Rgba([225, 192, 173, 255]), tint);
        let text = Rect::new(
            badge.x.saturating_add(12),
            badge.y.saturating_add(6),
            badge.w.saturating_sub(24),
            28,
        );
        self.text(
            text,
            &format!(
                "Filter: \"{query}\" · {} {}",
                grouped(matches),
                if matches == 1 { "match" } else { "matches" }
            ),
            23.0,
            ACCENT,
            Lettering::Body,
        );
    }

    fn empty_search(&mut self, b: Bounds, query: &str) {
        let width = b.geometry.width.saturating_sub(b.margin.saturating_mul(2));
        let y = b.geometry.height.div_euclid(3).max(125);
        self.text(
            Rect::new(b.margin, y, width, 42),
            &format!("No books or sessions match \"{query}\""),
            34.0,
            INK,
            Lettering::Centered,
        );
        self.text(
            Rect::new(b.margin, y.saturating_add(53), width, 32),
            "Press Esc to clear search",
            25.0,
            MUTED,
            Lettering::Centered,
        );
    }

    fn sessions(&mut self, layout: Layout, content: &Shelf<'_>) {
        let b = layout.bounds;
        let label = if content.sessions.len() > layout.cards {
            format!(
                "CONTINUE READING    {}–{} of {}",
                content.session_start.saturating_add(1),
                content
                    .session_start
                    .saturating_add(layout.cards)
                    .min(content.sessions.len()),
                content.sessions.len()
            )
        } else {
            "CONTINUE READING".to_owned()
        };
        self.section(b, b.session_y.saturating_sub(42), &label);
        for (slot, session) in content
            .sessions
            .iter()
            .skip(content.session_start)
            .take(layout.cards)
            .enumerate()
        {
            let focus = Focus::Session(content.session_start.saturating_add(slot));
            let rect = layout.card(slot);
            self.session(rect, session, content.focus == Some(focus));
            self.frame.register(rect, focus);
        }
    }

    fn library(&mut self, layout: Layout, content: &Shelf<'_>) {
        let b = layout.bounds;
        self.section(
            b,
            b.grid_label,
            &format!("LIBRARY    {}", grouped(content.books.len())),
        );
        if content.books.is_empty() {
            let label = if content.query.trim().is_empty() {
                "No books"
            } else {
                "No matching books"
            };
            self.text(
                Rect::new(
                    b.margin,
                    b.grid_top,
                    b.geometry.width.saturating_sub(b.margin),
                    32,
                ),
                label,
                28.0,
                MUTED,
                Lettering::Body,
            );
        }
        for (slot, book) in content
            .books
            .iter()
            .skip(content.book_start)
            .take(layout.page())
            .enumerate()
        {
            let focus = Focus::Book(content.book_start.saturating_add(slot));
            let rect = layout.tile(slot);
            let hit = self.book(rect, b.cover_width, book, content.focus == Some(focus));
            self.frame.register(hit, focus);
        }
    }

    fn section(&mut self, b: Bounds, y: u32, label: &str) {
        let rect = Rect::new(
            b.margin,
            y,
            b.geometry.width.saturating_sub(b.margin.saturating_mul(2)),
            30,
        );
        self.text(rect, label, 22.0, ACCENT, Lettering::Tracked);
    }

    fn session(&mut self, rect: Rect, session: &ApiSession, selected: bool) {
        self.panel(
            rect,
            20,
            if selected { 6 } else { 2 },
            if selected { ACCENT } else { BORDER },
            CARD,
        );
        let pad = if rect.h < 200 { 14 } else { 16 };
        let inner = rect.inset(pad);
        let width = inner
            .h
            .checked_div(3)
            .unwrap_or_default()
            .saturating_mul(2)
            .min(MAX_COVER)
            .min(inner.w.checked_div(3).unwrap_or_default());
        let cover = Rect::new(inner.x, inner.y, width, cover_height(width));
        self.cover(
            cover,
            &session.book_id,
            &session.title,
            &session.author,
            false,
        );
        let offset = width.saturating_add(pad);
        let details = Rect::new(
            inner.x.saturating_add(offset),
            inner.y,
            inner.w.saturating_sub(offset),
            inner.h,
        );
        self.session_details(details, session);
    }

    fn session_details(&mut self, rect: Rect, session: &ApiSession) {
        let compact = rect.h < 180;
        let size = if compact { 20.0 } else { 32.0 };
        let title_h = if compact { 26 } else { 76 };
        let line = if rect.h < 118 {
            16_u32
        } else if compact {
            22
        } else {
            34
        };
        let at = |offset, height| Rect::new(rect.x, rect.y.saturating_add(offset), rect.w, height);
        let title_lines = self.text(
            at(0, title_h),
            &session.title,
            size,
            INK,
            if compact {
                Lettering::Bold
            } else {
                Lettering::Title
            },
        );
        let small = if rect.h < 118 {
            15.0
        } else if compact {
            17.0
        } else {
            23.0
        };
        let body_y = title_lines
            .saturating_mul(if compact { 22 } else { 37 })
            .saturating_add(6);
        self.text(
            at(body_y, line),
            &session.author,
            small,
            MUTED,
            Lettering::Body,
        );
        let chapter = session.chapter_title.as_deref().unwrap_or("—");
        self.text(
            at(body_y.saturating_add(line), line),
            chapter,
            small,
            MUTED,
            Lettering::Body,
        );
        let progress_y = body_y.saturating_add(line.saturating_mul(2));
        let label_width = if compact { 44 } else { 66 };
        let progress = at(progress_y, line);
        let track = progress.w.saturating_sub(label_width);
        self.progress(
            Rect::new(
                progress.x,
                progress
                    .y
                    .saturating_add(line.checked_div(2).unwrap_or_default()),
                track,
                5,
            ),
            session.progress,
        );
        self.text(
            Rect::new(
                progress.x.saturating_add(track).saturating_add(6),
                progress.y,
                label_width.saturating_sub(6),
                line,
            ),
            &format!("{:.0}%", session.progress.clamp(0.0, 1.0) * 100.0),
            small,
            MUTED,
            Lettering::Body,
        );
        let (status, color) = match session.status {
            SessionStatus::Active => ("● Active", ACCENT),
            SessionStatus::Paused => ("○ Paused", MUTED),
        };
        let device = session.device.as_deref().unwrap_or("—");
        self.text(
            at(progress_y.saturating_add(line), line),
            &format!("{status} · {device}"),
            small,
            color,
            Lettering::Body,
        );
    }

    fn book(&mut self, rect: Rect, width: u32, book: &BookSummary, selected: bool) -> Rect {
        let offset = rect
            .w
            .saturating_sub(width)
            .checked_div(2)
            .unwrap_or_default();
        let lift = u32::from(selected).saturating_mul(3);
        let cover = Rect::new(
            rect.x.saturating_add(offset),
            rect.y.saturating_sub(lift),
            width,
            cover_height(width),
        );
        self.cover(cover, &book.id, &book.title, &book.author, selected);
        if book.progress > 0.0 {
            self.progress(
                Rect::new(
                    cover.x.saturating_add(4),
                    cover.y.saturating_add(cover.h).saturating_sub(9),
                    cover.w.saturating_sub(8),
                    5,
                ),
                book.progress,
            );
        }
        let x = cover.x;
        let y = rect.y.saturating_add(cover.h).saturating_add(12);
        let w = rect.w.saturating_sub(offset).saturating_sub(6);
        let lines = self.text(
            Rect::new(x, y, w, 54),
            &book.title,
            23.0,
            INK,
            Lettering::Title,
        );
        let author_y = y.saturating_add(lines.saturating_mul(29));
        self.text(
            Rect::new(x, author_y, w, 24),
            &book.author,
            20.0,
            MUTED,
            Lettering::Body,
        );
        Rect::new(
            x.saturating_sub(5),
            cover.y.saturating_sub(5),
            w.saturating_add(5),
            author_y.saturating_sub(cover.y).saturating_add(29),
        )
    }

    fn progress(&mut self, rect: Rect, progress: f64) {
        rounded(&mut self.frame.canvas, rect, 2, TRACK);
        let w = (f64::from(rect.w) * progress.clamp(0.0, 1.0))
            .round()
            .to_u32()
            .unwrap_or_default();
        rounded(&mut self.frame.canvas, Rect { w, ..rect }, 2, ACCENT);
    }

    pub(crate) fn shadow(&mut self, rect: Rect, radius: u32) {
        for spread in (1..=6_u32).rev() {
            let shadow = Rect::new(
                rect.x.saturating_sub(spread),
                rect.y.saturating_add(4).saturating_sub(spread),
                rect.w.saturating_add(spread.saturating_mul(2)),
                rect.h.saturating_add(spread.saturating_mul(2)),
            );
            rounded(
                &mut self.frame.canvas,
                shadow,
                radius.saturating_add(spread),
                Rgba([31, 28, 24, 12]),
            );
        }
    }

    pub(crate) fn panel(
        &mut self,
        rect: Rect,
        radius: u32,
        stroke: u32,
        border: Rgba<u8>,
        fill: Rgba<u8>,
    ) {
        rounded(&mut self.frame.canvas, rect, radius, border);
        rounded(
            &mut self.frame.canvas,
            rect.inset(stroke),
            radius.saturating_sub(stroke),
            fill,
        );
    }
}

impl Painter<'_> {
    pub(crate) fn cover(
        &mut self,
        rect: Rect,
        id: &str,
        title: &str,
        author: &str,
        selected: bool,
    ) {
        for spread in (1..=5_u32).rev() {
            let alpha =
                240_u8.saturating_sub(u8::try_from(spread.saturating_mul(4)).unwrap_or_default());
            let shadow = Rect::new(
                rect.x.saturating_sub(spread),
                rect.y.saturating_add(6).saturating_sub(spread),
                rect.w.saturating_add(spread.saturating_mul(2)),
                rect.h.saturating_add(spread.saturating_mul(2)),
            );
            rounded(
                &mut self.frame.canvas,
                shadow,
                8,
                Rgba([
                    alpha,
                    alpha.saturating_sub(5),
                    alpha.saturating_sub(12),
                    255,
                ]),
            );
        }
        if selected {
            let ring = Rect::new(
                rect.x.saturating_sub(5),
                rect.y.saturating_sub(5),
                rect.w.saturating_add(10),
                rect.h.saturating_add(10),
            );
            rounded(&mut self.frame.canvas, ring, 10, ACCENT);
        }
        rounded(&mut self.frame.canvas, rect, 5, Rgba([84, 67, 55, 255]));
        let panel = rect.inset(2);
        if let Some(art) = self.covers.image(id) {
            let bitmap = imageops::thumbnail(art, panel.w.max(1), panel.h.max(1));
            place_cover(&mut self.frame.canvas, panel, &bitmap);
        } else {
            self.cloth(panel, id, title, author);
        }
        spine(&mut self.frame.canvas, panel);
    }

    fn cloth(&mut self, rect: Rect, id: &str, title: &str, author: &str) {
        let palette = [
            [42, 77, 63, 255],
            [115, 58, 62, 255],
            [52, 69, 97, 255],
            [123, 81, 47, 255],
            [78, 57, 54, 255],
            [86, 62, 86, 255],
        ];
        let hash = id.bytes().fold(0_usize, |sum, byte| {
            sum.wrapping_mul(31).wrapping_add(usize::from(byte))
        });
        let color = Rgba(
            palette
                .get(hash.checked_rem(palette.len()).unwrap_or_default())
                .copied()
                .unwrap_or([42, 77, 63, 255]),
        );
        rounded(&mut self.frame.canvas, rect, 4, color);
        let frame = rect.inset(rect.w.checked_div(11).unwrap_or_default());
        self.panel(frame, 2, 1, GOLD, color);
        let content = frame.inset(5);
        let size = (pixels(rect.w) * 0.136).clamp(6.0, 25.0);
        let y = content
            .y
            .saturating_add(content.h.checked_div(7).unwrap_or_default());
        let title_rect = Rect::new(
            content.x,
            y,
            content.w,
            content.h.checked_div(2).unwrap_or_default(),
        );
        self.text(title_rect, title, size, GOLD, Lettering::Cloth);
        let lower = content.y.saturating_add(
            content
                .h
                .saturating_mul(3)
                .checked_div(4)
                .unwrap_or_default(),
        );
        let author_rect = Rect::new(
            content.x,
            lower,
            content.w,
            content.h.checked_div(4).unwrap_or_default(),
        );
        self.text(author_rect, author, size * 0.72, GOLD, Lettering::Centered);
    }

    pub(crate) fn wrapped_match_text(
        &mut self,
        rect: Rect,
        (before, matched, after): (&str, &str, &str),
        size: f32,
        max_lines: u32,
    ) {
        let Some(font) = self.fonts.fallback(0) else {
            return;
        };
        let line_height = (size * 1.26).floor().to_u32().unwrap_or(1);
        let glyph_height = size.ceil().to_u32().unwrap_or(1);
        if rect.h < glyph_height {
            return;
        }
        let lines = max_lines.min(
            rect.h
                .saturating_sub(glyph_height)
                .div_euclid(line_height.max(1))
                .saturating_add(1),
        );
        let width = pixels(rect.w);
        let prefix_budget = width * pixels(lines.saturating_sub(2));
        let prefix = fit_match_prefix(font, before, size, prefix_budget);
        let passage = format!("{prefix}{matched}{after}");
        let highlight = prefix.len()..prefix.len().saturating_add(matched.len());
        let mut start = 0_usize;
        for line in 0..lines {
            let tail = passage.get(start..).unwrap_or_default();
            let remaining = tail.trim_start();
            if remaining.is_empty() {
                break;
            }
            start = start.saturating_add(tail.len().saturating_sub(remaining.len()));
            let (text, overflow) = passage_line(
                font,
                remaining,
                size,
                width,
                line.saturating_add(1) == lines,
            );
            if text.is_empty() && !overflow {
                break;
            }
            let end = start.saturating_add(text.len());
            let span = highlight.start.clamp(start, end).saturating_sub(start)
                ..highlight.end.clamp(start, end).saturating_sub(start);
            let origin = (
                rect.x,
                rect.y.saturating_add(line.saturating_mul(line_height)),
            );
            let x = paint_match_line(&mut self.frame.canvas, font, text, span, size, origin);
            if overflow {
                letter(
                    &mut self.frame.canvas,
                    font,
                    "…",
                    size,
                    (x, pixels(origin.1)),
                    (0.0, INK),
                );
                break;
            }
            start = end;
        }
    }

    pub(crate) fn text(
        &mut self,
        rect: Rect,
        text: &str,
        size: f32,
        ink: Rgba<u8>,
        style: Lettering,
    ) -> u32 {
        let Some(font) = self
            .fonts
            .fallback(2_usize.saturating_mul(usize::from(matches!(
                style,
                Lettering::Bold | Lettering::Title | Lettering::Cloth
            ))))
        else {
            return 0;
        };
        let clean = text.split_whitespace().collect::<Vec<_>>().join(" ");
        let lines = text_lines(font, &clean, size, pixels(rect.w), style);
        let line_height = (size * 1.16).ceil().to_u32().unwrap_or(1);
        let mut drawn = 0_u32;
        for (line, width) in lines {
            let offset = drawn.saturating_mul(line_height);
            if offset.saturating_add(size.ceil().to_u32().unwrap_or_default()) > rect.h {
                break;
            }
            let slack = (pixels(rect.w) - width).max(0.0);
            let align = match style {
                Lettering::Cloth | Lettering::Centered => slack * 0.5,
                Lettering::Right => slack,
                Lettering::Body | Lettering::Bold | Lettering::Title | Lettering::Tracked => 0.0,
            };
            let origin = (
                pixels(rect.x) + align,
                pixels(rect.y.saturating_add(offset)),
            );
            letter(
                &mut self.frame.canvas,
                font,
                &line,
                size,
                origin,
                (style.tracking(), ink),
            );
            drawn = drawn.saturating_add(1);
        }
        drawn
    }
}

#[derive(Clone, Copy)]
pub(crate) enum Lettering {
    Body,
    Bold,
    Title,
    Tracked,
    Cloth,
    Centered,
    Right,
}

impl Lettering {
    const fn tracking(self) -> f32 {
        match self {
            Self::Tracked => 2.5,
            Self::Body | Self::Bold | Self::Title | Self::Cloth | Self::Centered | Self::Right => {
                0.0
            }
        }
    }

    const fn lines(self) -> usize {
        match self {
            Self::Cloth => 3,
            Self::Title => 2,
            Self::Body | Self::Bold | Self::Tracked | Self::Centered | Self::Right => 1,
        }
    }
}

fn advance(font: &Font, text: &str, size: f32, tracking: f32) -> f32 {
    text.chars()
        .map(|ch| font.metrics(ch, size).advance_width.ceil() + tracking)
        .sum()
}

fn fit_match_prefix(font: &Font, before: &str, size: f32, width: f32) -> String {
    if advance(font, before, size, 0.0) <= width {
        return before.to_owned();
    }
    let mut used = advance(font, "…", size, 0.0);
    let mut start = before.len();
    for (index, cluster) in before.grapheme_indices(true).rev() {
        used += advance(font, cluster, size, 0.0);
        if used > width {
            break;
        }
        start = index;
    }
    let tail = before.get(start..).unwrap_or_default();
    let boundary = before.get(..start).is_some_and(|head| head.ends_with(' '));
    let context = if boundary {
        tail
    } else {
        tail.split_once(' ').map_or("", |(_, rest)| rest)
    };
    format!("…{context}")
}

fn passage_line<'a>(
    font: &Font,
    text: &'a str,
    size: f32,
    width: f32,
    final_line: bool,
) -> (&'a str, bool) {
    let measure = |part| advance(font, part, size, 0.0);
    if measure(text) <= width {
        return (text, false);
    }
    let ellipsis = measure("…");
    if final_line && ellipsis > width {
        return ("", false);
    }
    let budget = if final_line { width - ellipsis } else { width };
    let mut used = 0.0;
    let mut end = 0_usize;
    let mut boundary = None;
    for (index, cluster) in text.grapheme_indices(true) {
        if cluster == " " && index > 0 {
            boundary = Some(index);
        }
        let next = used + measure(cluster);
        if next > budget {
            break;
        }
        used = next;
        end = index.saturating_add(cluster.len());
    }
    let cut = boundary.unwrap_or(end);
    (text.get(..cut).unwrap_or_default().trim_end(), final_line)
}

fn paint_match_line(
    canvas: &mut RgbaImage,
    font: &Font,
    text: &str,
    span: std::ops::Range<usize>,
    size: f32,
    (left, top): (u32, u32),
) -> f32 {
    let before = text.get(..span.start).unwrap_or_default();
    let matched = text.get(span.clone()).unwrap_or_default();
    let after = text.get(span.end..).unwrap_or_default();
    let x = pixels(left);
    let y = pixels(top);
    let start = x + advance(font, before, size, 0.0);
    let width = advance(font, matched, size, 0.0);
    if !matched.is_empty() {
        let pill = Rect::new(
            start.to_u32().unwrap_or(left).saturating_sub(2),
            top,
            width.ceil().to_u32().unwrap_or_default().saturating_add(4),
            (size * 1.15).ceil().to_u32().unwrap_or_default(),
        );
        rounded(canvas, pill, 7, Rgba([247, 220, 156, 255]));
    }
    let following = start + width;
    for (part, offset, color) in [
        (before, x, INK),
        (matched, start, ACCENT),
        (after, following, INK),
    ] {
        if !part.is_empty() {
            letter(canvas, font, part, size, (offset, y), (0.0, color));
        }
    }
    following + advance(font, after, size, 0.0)
}

fn text_lines(
    font: &Font,
    text: &str,
    size: f32,
    width: f32,
    style: Lettering,
) -> Vec<(String, f32)> {
    let mut fitting = Vec::new();
    let mut remaining = text;
    let measure = |part: &str| advance(font, part, size, style.tracking());
    let ellipsis = measure("…");
    for line in 1..=style.lines() {
        if remaining.is_empty() {
            break;
        }
        let final_line = line == style.lines();
        let total = measure(remaining);
        if total <= width {
            fitting.push((remaining.to_owned(), total));
            break;
        }
        let budget = if final_line { width - ellipsis } else { width };
        let mut used = 0.0;
        let mut end = 0_usize;
        let mut word = None;
        for (index, cluster) in remaining.grapheme_indices(true) {
            let advance = measure(cluster);
            if used + advance > budget {
                break;
            }
            if cluster == " " {
                word = Some((index, used));
            }
            used += advance;
            end = index.saturating_add(cluster.len());
        }
        if !final_line && let Some((boundary, preceding)) = word {
            end = boundary;
            used = preceding;
        }
        let part = remaining.get(..end).unwrap_or_default().trim_end();
        if final_line && ellipsis <= width {
            fitting.push((format!("{part}…"), used + ellipsis));
        } else if end > 0 {
            fitting.push((part.to_owned(), used));
        }
        remaining = remaining.get(end..).unwrap_or_default().trim_start();
    }
    fitting
}

fn letter(
    canvas: &mut RgbaImage,
    font: &Font,
    text: &str,
    size: f32,
    (x, y): (f32, f32),
    (tracking, color): (f32, Rgba<u8>),
) {
    let mut layout = TextLayout::new(CoordinateSystem::PositiveYDown);
    layout.reset(&LayoutSettings {
        x,
        y,
        ..LayoutSettings::default()
    });
    layout.append(&[font], &TextStyle::new(text, size, 0));
    let mut tracked = 0.0;
    for glyph in layout.glyphs() {
        glyph_mask(canvas, font, glyph, tracked, color);
        tracked += tracking;
    }
}

fn glyph_mask(
    canvas: &mut RgbaImage,
    font: &Font,
    glyph: &GlyphPosition,
    tracking: f32,
    color: Rgba<u8>,
) {
    let (metrics, coverage) = font.rasterize_config(glyph.key);
    if metrics.width == 0 {
        return;
    }
    let [red, green, blue, _] = color.0;
    let x = (glyph.x + tracking).to_i64().unwrap_or_default();
    let y = glyph.y.to_i64().unwrap_or_default();
    for (row, samples) in coverage.chunks(metrics.width).enumerate() {
        let vertical = y.saturating_add(i64::try_from(row).unwrap_or_default());
        let Ok(py) = u32::try_from(vertical) else {
            continue;
        };
        for (col, &alpha) in samples.iter().enumerate().filter(|&(_, &alpha)| alpha > 0) {
            let horizontal = x.saturating_add(i64::try_from(col).unwrap_or_default());
            if let Ok(px) = u32::try_from(horizontal)
                && let Some(pixel) = canvas.get_pixel_mut_checked(px, py)
            {
                pixel.blend(&Rgba([red, green, blue, alpha]));
            }
        }
    }
}

fn rounded(canvas: &mut RgbaImage, rect: Rect, radius: u32, color: Rgba<u8>) {
    let clipped_radius = radius
        .min(rect.w.checked_div(2).unwrap_or_default())
        .min(rect.h.checked_div(2).unwrap_or_default());
    for (y, row) in canvas
        .rows_mut()
        .skip(count(rect.y))
        .take(count(rect.h))
        .enumerate()
    {
        let inset = corner_inset(number(y), rect.h, clipped_radius);
        for pixel in row
            .skip(count(rect.x.saturating_add(inset)))
            .take(count(rect.w.saturating_sub(inset.saturating_mul(2))))
        {
            pixel.blend(&color);
        }
    }
}

fn corner_inset(y: u32, height: u32, radius: u32) -> u32 {
    let edge = y.min(height.saturating_sub(1).saturating_sub(y));
    if edge >= radius {
        return 0;
    }
    let r = pixels(radius);
    let dy = pixels(radius.saturating_sub(edge)) - 0.5;
    (r - r.mul_add(r, -(dy * dy)).sqrt())
        .round()
        .to_u32()
        .unwrap_or_default()
}

fn place_cover(canvas: &mut RgbaImage, rect: Rect, art: &RgbaImage) {
    for (y, row) in canvas
        .rows_mut()
        .skip(count(rect.y))
        .take(count(rect.h))
        .enumerate()
    {
        let inset = corner_inset(number(y), rect.h, 3);
        let Some(source) = art.rows().nth(y) else {
            break;
        };
        let target = row
            .skip(count(rect.x.saturating_add(inset)))
            .take(count(rect.w.saturating_sub(inset.saturating_mul(2))));
        for (pixel, sample) in target.zip(source.skip(count(inset))) {
            if sample.0.last() == Some(&255) {
                *pixel = *sample;
            } else {
                pixel.blend(sample);
            }
        }
    }
}

fn spine(canvas: &mut RgbaImage, rect: Rect) {
    for row in canvas
        .rows_mut()
        .skip(count(rect.y.saturating_add(3)))
        .take(count(rect.h.saturating_sub(6)))
    {
        let strip = row.skip(count(rect.x)).take(count(rect.w.min(12)));
        for (pixel, (shade, alpha)) in strip.zip([
            (0, 50),
            (0, 35),
            (0, 28),
            (255, 22),
            (255, 39),
            (255, 22),
            (0, 31),
            (0, 24),
            (0, 16),
            (0, 10),
            (0, 5),
            (0, 2),
        ]) {
            pixel.blend(&Rgba([shade, shade, shade, alpha]));
        }
    }
}

pub(crate) fn quantity(value: usize, noun: &str) -> String {
    let plural = if value == 1 { "" } else { "s" };
    format!("{} {noun}{plural}", grouped(value))
}

fn grouped(value: usize) -> String {
    let digits = value.to_string();
    let mut result = String::new();
    for (index, digit) in digits.chars().enumerate() {
        if index > 0 && digits.len().saturating_sub(index).is_multiple_of(3) {
            result.push(',');
        }
        result.push(digit);
    }
    result
}
