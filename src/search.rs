use crossterm::event::{
    Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MouseButton, MouseEventKind,
};
use starlex_api::{
    epub::{BookDocument, SearchHit, search_book},
    wire::WordId,
};

use crate::{
    footer::Shortcuts,
    kitty::Screen,
    reader::page_for,
    render::{WordRange, anchor},
    shelf::{ACCENT, BORDER, CARD, INK, Lettering, MUTED, PAPER, Painter, Rect},
    typeset::Page,
};

#[derive(Default)]
pub(crate) struct Search {
    query: String,
    hits: Vec<SearchHit>,
    index: usize,
    start: usize,
    rows: Vec<(Rect, usize)>,
    capacity: usize,
    jumped: Option<usize>,
}

#[derive(Clone, Copy)]
pub(crate) enum Input {
    None,
    Edit,
    Step(bool),
    Scroll(bool),
    Jump(usize),
    Close,
}

impl Search {
    pub(crate) fn edit(&mut self, book: &BookDocument, position: WordId) {
        self.hits = search_book(book, &self.query, 200);
        self.index = self
            .hits
            .iter()
            .position(|hit| anchor(hit.start) >= anchor(position))
            .unwrap_or_default();
        self.start = 0;
        self.jumped = None;
    }

    pub(crate) fn step(&mut self, forward: bool) {
        self.index = step_index(self.index, self.hits.len(), forward);
    }

    pub(crate) fn scroll(&mut self, forward: bool) {
        let offset = self.capacity.max(1);
        let last = self.hits.len().saturating_sub(1);
        self.index = if forward {
            self.index.saturating_add(offset).min(last)
        } else {
            self.index.saturating_sub(offset)
        };
    }

    pub(crate) fn next(&mut self, forward: bool) -> Option<WordRange> {
        let index = step_index(self.jumped.unwrap_or(self.index), self.hits.len(), forward);
        self.jump(index)
    }

    pub(crate) fn jump(&mut self, index: usize) -> Option<WordRange> {
        let range = self.range(index)?;
        self.index = index;
        self.jumped = Some(index);
        Some(range)
    }

    fn range(&self, index: usize) -> Option<WordRange> {
        let start = self.hits.get(index)?.start;
        let words = self
            .query
            .trim()
            .split(|character: char| {
                character.is_whitespace() && !matches!(character, '\u{00a0}' | '\u{202f}')
            })
            .filter(|part| !part.is_empty())
            .count();
        let extra = i64::try_from(words.saturating_sub(1)).unwrap_or(i64::MAX);
        Some((
            start,
            WordId {
                word: start.word.saturating_add(extra),
                ..start
            },
        ))
    }

    fn count(&self) -> String {
        match self.hits.len() {
            0 if self.query.trim().is_empty() => String::new(),
            0 => "No matches".to_owned(),
            1 => "1 / 1 match".to_owned(),
            count => format!("{} / {count} matches", self.index.saturating_add(1)),
        }
    }

    pub(crate) fn status(&self) -> (String, String) {
        (format!("/ {}", self.query), self.count())
    }

    pub(crate) fn paint(
        &mut self,
        painter: &mut Painter<'_>,
        screen: Screen,
        book: &BookDocument,
        pages: &[Page],
    ) {
        self.rows.clear();
        let geometry = screen.geometry();
        let width = geometry.width.saturating_mul(76).div_euclid(100).min(1280);
        let stride = 94_u32;
        self.capacity = usize::try_from(
            geometry
                .height
                .saturating_sub(146)
                .div_euclid(stride)
                .clamp(1, 6),
        )
        .unwrap_or(6);
        let count = self.capacity.min(self.hits.len());
        let height = stride
            .saturating_mul(u32::try_from(count.max(1)).unwrap_or(6))
            .saturating_add(104);
        let card = Rect::new(
            geometry.width.saturating_sub(width).div_euclid(2),
            geometry.height.saturating_sub(height.saturating_add(38)),
            width,
            height,
        );
        painter.shadow(card, 24);
        painter.panel(card, 24, 1, BORDER, PAPER);
        let inner = card.inset(18);
        self.paint_header(painter, Rect { h: 62, ..inner });
        let results = Rect {
            y: inner.y.saturating_add(70),
            ..inner
        };
        self.start = self
            .start
            .clamp(
                self.index.saturating_add(1).saturating_sub(count.max(1)),
                self.index,
            )
            .min(self.hits.len().saturating_sub(count));
        if count == 0 {
            self.paint_message(painter, results);
        }
        let needle = self.query.trim().replace('\u{00ad}', "").to_lowercase();
        for (slot, (index, hit)) in self
            .hits
            .iter()
            .enumerate()
            .skip(self.start)
            .take(count)
            .enumerate()
        {
            let row = Rect {
                y: results
                    .y
                    .saturating_add(stride.saturating_mul(u32::try_from(slot).unwrap_or_default())),
                h: stride.saturating_sub(4),
                ..results
            };
            let page = page_for(pages, hit.start).saturating_add(1);
            paint_row(painter, row, hit, &needle, book, page, index == self.index);
            self.rows.push((row, index));
        }
    }

    fn paint_header(&self, painter: &mut Painter<'_>, rect: Rect) {
        painter.panel(rect, 15, 2, ACCENT, INPUT);
        let text = rect.inset(13);
        let count = self.count();
        let right = text.w.div_euclid(2).min(240);
        let reserved = if count.is_empty() { 0 } else { right };
        let empty = self.query.trim().is_empty();
        let query = if empty {
            "Search in this book…".to_owned()
        } else {
            format!("/ {}█", self.query)
        };
        painter.text(
            Rect {
                w: text.w.saturating_sub(reserved),
                ..text
            },
            &query,
            32.0,
            if empty { MUTED } else { INK },
            Lettering::Body,
        );
        painter.text(
            Rect::new(
                text.x.saturating_add(text.w.saturating_sub(right)),
                text.y.saturating_add(4),
                right,
                text.h,
            ),
            &count,
            24.0,
            ACCENT,
            Lettering::Right,
        );
    }

    fn paint_message(&self, painter: &mut Painter<'_>, rect: Rect) {
        let text = rect.inset(14);
        if self.query.trim().is_empty() {
            painter.text(
                text,
                "Type to search passages in this book",
                28.0,
                MUTED,
                Lettering::Body,
            );
            painter.text(
                Rect {
                    y: text.y.saturating_add(39),
                    ..text
                },
                "↑↓ select · Enter jump · Esc close",
                22.0,
                MUTED,
                Lettering::Body,
            );
        } else {
            painter.text(
                text,
                &format!("No passages match \"{}\"", self.query.trim()),
                28.0,
                INK,
                Lettering::Body,
            );
        }
    }

    pub(crate) fn shortcuts() -> Shortcuts {
        let mut bar = Shortcuts::default();
        bar.add("[↑↓] Select", &[KeyCode::Up, KeyCode::Down]);
        bar.add("[enter] Jump", &[KeyCode::Enter]);
        bar.add("[ctrl+u] Clear", &[KeyCode::Char('u')]);
        bar.add("[esc] Close", &[KeyCode::Esc]);
        bar
    }

    pub(crate) fn input(&mut self, event: &Event, screen: Screen) -> Input {
        match *event {
            Event::Key(key) if key.kind != KeyEventKind::Release => self.key(key),
            Event::Mouse(mouse) => match mouse.kind {
                MouseEventKind::ScrollUp => Input::Step(false),
                MouseEventKind::ScrollDown => Input::Step(true),
                MouseEventKind::Up(MouseButton::Left) if mouse.row < screen.page_rows() => {
                    let point = screen.pointer(mouse.column, mouse.row);
                    self.rows
                        .iter()
                        .find(|&&(rect, _)| rect.contains(point))
                        .map_or(Input::None, |&(_, index)| Input::Jump(index))
                }
                MouseEventKind::Down(_)
                | MouseEventKind::Up(_)
                | MouseEventKind::Drag(_)
                | MouseEventKind::Moved
                | MouseEventKind::ScrollLeft
                | MouseEventKind::ScrollRight => Input::None,
            },
            Event::Paste(ref text) => {
                self.query
                    .extend(text.chars().filter(|character| !character.is_control()));
                Input::Edit
            }
            Event::Key(_) | Event::Resize(_, _) | Event::FocusGained | Event::FocusLost => {
                Input::None
            }
        }
    }

    fn key(&mut self, key: KeyEvent) -> Input {
        match key.code {
            KeyCode::Esc => Input::Close,
            KeyCode::Enter => Input::Jump(self.index),
            KeyCode::Down => Input::Step(true),
            KeyCode::Up | KeyCode::BackTab => Input::Step(false),
            KeyCode::Tab if key.modifiers.contains(KeyModifiers::SHIFT) => Input::Step(false),
            KeyCode::PageUp => Input::Scroll(false),
            KeyCode::PageDown => Input::Scroll(true),
            KeyCode::Char('u') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                self.query.clear();
                Input::Edit
            }
            KeyCode::Backspace => {
                self.query.pop();
                Input::Edit
            }
            KeyCode::Char(character)
                if !key
                    .modifiers
                    .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT) =>
            {
                self.query.push(character);
                Input::Edit
            }
            KeyCode::Left
            | KeyCode::Right
            | KeyCode::Home
            | KeyCode::End
            | KeyCode::Tab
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
}

const INPUT: image::Rgba<u8> = image::Rgba([244, 239, 229, 255]);

fn step_index(index: usize, count: usize, forward: bool) -> usize {
    if forward {
        index
            .saturating_add(1)
            .checked_rem(count)
            .unwrap_or_default()
    } else if index == 0 {
        count.saturating_sub(1)
    } else {
        index.saturating_sub(1)
    }
}

fn chapter_title(book: &BookDocument, id: WordId) -> Option<&str> {
    let chapter = usize::try_from(id.chapter).ok()?;
    let block = usize::try_from(id.block).ok()?;
    book.toc
        .iter()
        .filter(|entry| {
            entry.chapter == chapter && entry.block <= block && !entry.title.trim().is_empty()
        })
        .max_by_key(|entry| (entry.block, entry.depth))
        .map(|entry| entry.title.as_str())
        .or_else(|| {
            book.chapters
                .get(chapter)
                .map(|entry| entry.title.as_str())
                .filter(|title| !title.trim().is_empty())
        })
}

fn paint_row(
    painter: &mut Painter<'_>,
    row: Rect,
    hit: &SearchHit,
    needle: &str,
    book: &BookDocument,
    page: usize,
    selected: bool,
) {
    if selected {
        painter.panel(row, 12, 2, ACCENT, CARD);
    }
    let text = row.inset(13);
    let fallback;
    let title = if let Some(title) = chapter_title(book, hit.start) {
        title
    } else {
        fallback = format!("Chapter {}", hit.start.chapter.saturating_add(1));
        &fallback
    };
    let right = text.w.div_euclid(3).min(124);
    painter.text(
        Rect {
            w: text.w.saturating_sub(right),
            ..text
        },
        title,
        23.0,
        MUTED,
        Lettering::Body,
    );
    painter.text(
        Rect::new(
            text.x.saturating_add(text.w.saturating_sub(right)),
            text.y,
            right,
            28,
        ),
        &format!("p. {page}"),
        23.0,
        ACCENT,
        Lettering::Right,
    );
    let snippet = Rect {
        y: text.y.saturating_add(30),
        h: 36,
        ..text
    };
    if let Some(parts) = excerpt(&hit.text, needle) {
        painter.match_text(snippet, parts);
    } else {
        painter.text(snippet, &hit.text, 30.0, INK, Lettering::Body);
    }
}

fn excerpt<'a>(text: &'a str, needle: &str) -> Option<(&'a str, &'a str, &'a str)> {
    let lower = text.to_lowercase();
    let start = lower.find(needle)?;
    let end = start.saturating_add(needle.len());
    let mut offset = 0_usize;
    let mut left = None;
    for (index, character) in text.char_indices() {
        offset = offset.saturating_add(character.to_lowercase().map(char::len_utf8).sum());
        if offset > start && left.is_none() {
            left = Some(index);
        }
        if offset >= end {
            let from = left?;
            let to = index.saturating_add(character.len_utf8());
            return Some((text.get(..from)?, text.get(from..to)?, text.get(to..)?));
        }
    }
    None
}
