use crossterm::event::{Event, KeyCode, KeyEventKind, MouseButton, MouseEventKind};
use image::RgbaImage;
use starlex_api::{
    epub::{BookDocument, TocEntry},
    wire::WordId,
};

use crate::{
    covers::Covers,
    footer::Shortcuts,
    kitty::Screen,
    reader::page_for,
    render::anchor,
    shelf::{ACCENT, BORDER, CARD, INK, Lettering, MUTED, PAPER, Painter, Rect},
    typeset::{Fonts, Page, pixels},
};

#[derive(Default)]
pub(crate) struct Toc {
    index: usize,
    start: usize,
}

#[derive(Clone, Copy)]
pub(crate) enum Input {
    None,
    Move(usize),
    Jump(WordId),
    Close,
    Home,
    Quit,
}

#[derive(Clone, Copy)]
struct Layout {
    x: u32,
    y: u32,
    width: u32,
    stride: u32,
    capacity: usize,
}

impl Layout {
    fn new(screen: Screen) -> Self {
        let geometry = screen.geometry();
        let x = geometry.width.checked_div(24).unwrap_or_default().min(64);
        let y = geometry.height.checked_div(3).unwrap_or_default().min(170);
        let stride = geometry.height.saturating_sub(y).clamp(1, 54);
        let capacity = geometry
            .height
            .saturating_sub(y)
            .saturating_sub(12)
            .checked_div(stride)
            .unwrap_or_default();
        Self {
            x,
            y,
            width: geometry.width.saturating_sub(x.saturating_mul(2)),
            stride,
            capacity: usize::try_from(capacity).unwrap_or(usize::MAX).max(1),
        }
    }

    fn row(self, row: usize) -> Rect {
        let offset = u32::try_from(row).unwrap_or(u32::MAX);
        Rect::new(
            self.x,
            self.y.saturating_add(offset.saturating_mul(self.stride)),
            self.width,
            self.stride.saturating_sub(4),
        )
    }

    fn header(self, painter: &mut Painter<'_>, book: &BookDocument) {
        let height = self.y.saturating_sub(24).min(132);
        let width = height.saturating_mul(2).checked_div(3).unwrap_or_default();
        if width >= 12 {
            painter.cover(
                Rect::new(self.x, 12, width, height),
                &book.id,
                &book.title,
                &book.author,
                false,
            );
        }
        let offset = width.saturating_add(22);
        let x = self.x.saturating_add(offset);
        let available = self.width.saturating_sub(offset);
        let (size, author_y, caption_y, small) = if self.y >= 124 {
            (42.0, 63, 96, 23.0)
        } else {
            let line = self.y.saturating_sub(12).checked_div(3).unwrap_or_default();
            let compact = pixels(line).clamp(8.0, 22.0);
            (
                pixels(line).clamp(9.0, 27.0),
                12_u32.saturating_add(line),
                12_u32.saturating_add(line.saturating_mul(2)),
                compact,
            )
        };
        painter.text(
            Rect::new(x, 12, available, 50),
            &book.title,
            size,
            INK,
            Lettering::Bold,
        );
        painter.text(
            Rect::new(x, author_y, available, caption_y.saturating_sub(author_y)),
            &book.author,
            small,
            MUTED,
            Lettering::Body,
        );
        painter.text(
            Rect::new(x, caption_y, available, self.y.saturating_sub(caption_y)),
            &format!("Table of Contents · {} chapters", book.chapters.len()),
            small,
            MUTED,
            Lettering::Body,
        );
    }
}

impl Toc {
    pub(crate) fn new(book: &BookDocument, position: WordId) -> Self {
        Self {
            index: active_entry(book, position).unwrap_or_default(),
            start: 0,
        }
    }

    pub(crate) fn shortcuts() -> Shortcuts {
        let mut bar = Shortcuts::default();
        bar.add("[↑↓] Move", &[KeyCode::Up, KeyCode::Down]);
        for (label, code) in [
            ("[enter] Jump", KeyCode::Enter),
            ("[H] Home", KeyCode::Char('H')),
            ("[esc] Back", KeyCode::Esc),
            ("[q] Quit", KeyCode::Char('q')),
        ] {
            bar.add(label, &[code]);
        }
        bar
    }

    pub(crate) fn paint(
        &mut self,
        book: &BookDocument,
        position: WordId,
        pages: &[Page],
        screen: Screen,
        fonts: &Fonts,
        covers: &Covers,
    ) -> RgbaImage {
        let layout = Layout::new(screen);
        self.start = self
            .start
            .clamp(
                self.index.saturating_add(1).saturating_sub(layout.capacity),
                self.index,
            )
            .min(book.toc.len().saturating_sub(layout.capacity));
        let mut painter = Painter::new(screen.geometry(), fonts, covers);
        layout.header(&mut painter, book);
        let active = active_entry(book, position);
        for (index, entry) in book
            .toc
            .iter()
            .enumerate()
            .skip(self.start)
            .take(layout.capacity)
        {
            let rect = layout.row(index.saturating_sub(self.start));
            let page = page_for(pages, entry_position(entry)).saturating_add(1);
            paint_row(
                &mut painter,
                rect,
                entry,
                page,
                index == self.index,
                active == Some(index),
            );
        }
        painter.finish()
    }

    pub(crate) const fn select(&mut self, index: usize) {
        self.index = index;
    }

    pub(crate) fn input(&self, event: &Event, book: &BookDocument, screen: Screen) -> Input {
        match *event {
            Event::Key(key) if key.kind != KeyEventKind::Release => {
                self.key(key.code, book, Layout::new(screen))
            }
            Event::Mouse(mouse) => match mouse.kind {
                MouseEventKind::ScrollUp => self.motion(self.index.saturating_sub(1), book),
                MouseEventKind::ScrollDown => self.motion(self.index.saturating_add(1), book),
                MouseEventKind::Up(MouseButton::Left) if mouse.row < screen.page_rows() => {
                    let layout = Layout::new(screen);
                    let point = screen.pointer(mouse.column, mouse.row);
                    (0..layout.capacity)
                        .find(|&offset| layout.row(offset).contains(point))
                        .map_or(Input::None, |offset| {
                            Self::jump(book, self.start.saturating_add(offset))
                        })
                }
                MouseEventKind::Down(_)
                | MouseEventKind::Up(_)
                | MouseEventKind::Drag(_)
                | MouseEventKind::Moved
                | MouseEventKind::ScrollLeft
                | MouseEventKind::ScrollRight => Input::None,
            },
            Event::Key(_)
            | Event::Paste(_)
            | Event::Resize(_, _)
            | Event::FocusGained
            | Event::FocusLost => Input::None,
        }
    }

    fn key(&self, code: KeyCode, book: &BookDocument, layout: Layout) -> Input {
        match code {
            KeyCode::Up | KeyCode::Char('k') => self.motion(self.index.saturating_sub(1), book),
            KeyCode::Down | KeyCode::Char('j') => self.motion(self.index.saturating_add(1), book),
            KeyCode::PageUp => self.motion(self.index.saturating_sub(layout.capacity), book),
            KeyCode::PageDown => self.motion(self.index.saturating_add(layout.capacity), book),
            KeyCode::Home => self.motion(0, book),
            KeyCode::End => self.motion(book.toc.len().saturating_sub(1), book),
            KeyCode::Enter => Self::jump(book, self.index),
            KeyCode::Esc => Input::Close,
            KeyCode::Char('H' | 'l') => Input::Home,
            KeyCode::Char('q') => Input::Quit,
            KeyCode::Left
            | KeyCode::Right
            | KeyCode::Backspace
            | KeyCode::Tab
            | KeyCode::BackTab
            | KeyCode::Delete
            | KeyCode::Insert
            | KeyCode::F(_)
            | KeyCode::Char(_)
            | KeyCode::Null
            | KeyCode::CapsLock
            | KeyCode::ScrollLock
            | KeyCode::NumLock
            | KeyCode::PrintScreen
            | KeyCode::Pause
            | KeyCode::Menu
            | KeyCode::KeypadBegin
            | KeyCode::Media(_)
            | KeyCode::Modifier(_) => Input::None,
        }
    }

    fn motion(&self, index: usize, book: &BookDocument) -> Input {
        let next = index.min(book.toc.len().saturating_sub(1));
        if next == self.index {
            Input::None
        } else {
            Input::Move(next)
        }
    }

    fn jump(book: &BookDocument, index: usize) -> Input {
        book.toc
            .get(index)
            .map_or(Input::None, |entry| Input::Jump(entry_position(entry)))
    }
}

fn paint_row(
    painter: &mut Painter<'_>,
    rect: Rect,
    entry: &TocEntry,
    page: usize,
    selected: bool,
    active: bool,
) {
    painter.panel(
        rect,
        10,
        if selected { 2 } else { 1 },
        if selected { ACCENT } else { BORDER },
        if selected { CARD } else { PAPER },
    );
    let y = rect.y.saturating_add(10);
    if active {
        painter.text(
            Rect::new(rect.x.saturating_add(10), y, 20, 25),
            "●",
            19.0,
            ACCENT,
            Lettering::Body,
        );
    }
    let inset = 34_u32.saturating_add(
        u32::try_from(entry.depth)
            .unwrap_or(u32::MAX)
            .saturating_mul(24)
            .min(rect.w.checked_div(4).unwrap_or_default()),
    );
    let right = rect.w.checked_div(3).unwrap_or_default().min(105);
    let title_width = rect
        .w
        .saturating_sub(inset)
        .saturating_sub(right)
        .saturating_sub(8);
    painter.text(
        Rect::new(rect.x.saturating_add(inset), y, title_width, 30),
        &entry.title,
        25.0,
        INK,
        if active {
            Lettering::Bold
        } else {
            Lettering::Body
        },
    );
    let end = rect.x.saturating_add(rect.w).saturating_sub(14);
    painter.text(
        Rect::new(end.saturating_sub(right), y, right, 28),
        &format!("p. {page}"),
        21.0,
        MUTED,
        Lettering::Right,
    );
}

fn entry_position(entry: &TocEntry) -> WordId {
    WordId {
        chapter: i64::try_from(entry.chapter).unwrap_or(i64::MAX),
        block: i64::try_from(entry.block).unwrap_or(i64::MAX),
        word: 0,
    }
}

fn active_entry(book: &BookDocument, position: WordId) -> Option<usize> {
    book.toc
        .iter()
        .enumerate()
        .filter_map(|(index, entry)| {
            let start = anchor(entry_position(entry));
            (start <= anchor(position)).then_some((start, index))
        })
        .max()
        .map(|(_, index)| index)
}
