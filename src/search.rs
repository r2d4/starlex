use std::time::Duration;

use crossterm::event::{
    Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MouseButton, MouseEventKind,
};
use starlex_api::{
    epub::{BookDocument, SearchHit, search_book},
    wire::WordId,
};
use tokio::{task::JoinHandle, time::Instant};

use crate::{
    client::Client,
    footer::Shortcuts,
    kitty::Screen,
    reader::page_for,
    render::{WordRange, anchor},
    shelf::{ACCENT, BORDER, CARD, INK, Lettering, MUTED, PAPER, Painter, Rect},
    typeset::{Page, pixels},
};

#[derive(Default)]
pub(crate) struct Search {
    query: String,
    hits: Vec<SearchHit>,
    index: usize,
    start: usize,
    rows: Vec<(Rect, usize)>,
    request: Option<JoinHandle<crate::Result<Vec<SearchHit>>>>,
    local_deadline: Option<Instant>,
    failed: bool,
}

#[derive(Clone, Copy)]
pub(crate) enum Input {
    None,
    Edit,
    Step(bool),
    Jump(usize),
    Close,
}

impl Search {
    fn cancel(&mut self) {
        if let Some(job) = self.request.take() {
            job.abort();
        }
        self.local_deadline = None;
    }

    pub(crate) fn edit(&mut self, book: &BookDocument, client: Option<&Client>) {
        self.cancel();
        self.index = 0;
        self.start = 0;
        self.hits.clear();
        self.rows.clear();
        self.failed = false;
        let query = self.query.trim();
        if query.is_empty() {
            return;
        }
        let Some(deadline) = Instant::now().checked_add(Duration::from_millis(125)) else {
            return;
        };
        if let Some(api) = client {
            let connection = api.clone();
            let id = book.id.clone();
            let needle = query.to_owned();
            self.request = Some(tokio::spawn(async move {
                tokio::time::sleep_until(deadline).await;
                connection
                    .get(&["books", &id], &[("q", needle.as_str()), ("limit", "50")])
                    .await
            }));
        } else {
            self.local_deadline = Some(deadline);
        }
    }

    pub(crate) async fn ready(search: &mut Option<Self>, book: &BookDocument) {
        let Some(state) = search.as_mut() else {
            return std::future::pending::<()>().await;
        };
        if let Some(job) = state.request.as_mut() {
            let result = job.await;
            state.request = None;
            if let Ok(Ok(hits)) = result {
                state.hits = hits;
            } else {
                state.failed = true;
            }
        } else if let Some(deadline) = state.local_deadline {
            tokio::time::sleep_until(deadline).await;
            state.local_deadline = None;
            state.hits = search_book(book, &state.query, 50);
        } else {
            std::future::pending::<()>().await;
        }
    }

    pub(crate) fn first(&mut self, position: WordId) {
        self.index = self
            .hits
            .iter()
            .position(|hit| anchor(hit.start) >= anchor(position))
            .unwrap_or_default();
    }

    pub(crate) fn step(&mut self, forward: bool) {
        let count = self.hits.len();
        self.index = if forward {
            self.index
                .saturating_add(1)
                .checked_rem(count)
                .unwrap_or_default()
        } else if self.index == 0 {
            count.saturating_sub(1)
        } else {
            self.index.saturating_sub(1)
        };
    }

    pub(crate) fn range(&self, index: usize) -> Option<WordRange> {
        let start = self.hits.get(index)?.start;
        let words = self
            .query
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

    fn message(&self) -> &str {
        if self.request.is_some() || self.local_deadline.is_some() {
            "Searching…"
        } else if self.failed {
            "Search unavailable"
        } else {
            "No matches"
        }
    }

    pub(crate) fn status(&self) -> (String, String) {
        let count = if self.hits.is_empty() {
            String::new()
        } else {
            format!("{}/{}", self.index.saturating_add(1), self.hits.len())
        };
        (format!("/ {}█", self.query), count)
    }

    pub(crate) fn has_popup(&self) -> bool {
        !self.query.trim().is_empty()
    }

    pub(crate) fn paint(&mut self, painter: &mut Painter<'_>, screen: Screen, pages: &[Page]) {
        self.rows.clear();
        let geometry = screen.geometry();
        let margin = geometry.width.checked_div(24).unwrap_or_default().min(40);
        let pad = 8_u32;
        let width = geometry
            .width
            .saturating_sub(margin.saturating_mul(2))
            .min(1120);
        let stride = geometry
            .height
            .checked_div(9)
            .unwrap_or_default()
            .clamp(1, 44);
        let capacity = geometry
            .height
            .checked_div(2)
            .unwrap_or_default()
            .saturating_sub(24)
            .checked_div(stride)
            .unwrap_or_default()
            .clamp(1, 6);
        let count = usize::try_from(capacity).unwrap_or(6).min(self.hits.len());
        let height = stride
            .saturating_mul(u32::try_from(count.max(1)).unwrap_or(6))
            .saturating_add(pad.saturating_mul(2));
        let card = Rect::new(
            geometry
                .width
                .saturating_sub(width)
                .checked_div(2)
                .unwrap_or_default(),
            geometry.height.saturating_sub(height.saturating_add(12)),
            width,
            height,
        );
        painter.shadow(card, 14);
        painter.panel(card, 14, 1, BORDER, PAPER);
        self.start = self
            .start
            .clamp(
                self.index.saturating_add(1).saturating_sub(count.max(1)),
                self.index,
            )
            .min(self.hits.len().saturating_sub(count));
        let inner = card.inset(pad);
        if count == 0 {
            painter.text(inner.inset(6), self.message(), 22.0, MUTED, Lettering::Body);
        }
        for (slot, (index, hit)) in self
            .hits
            .iter()
            .enumerate()
            .skip(self.start)
            .take(count)
            .enumerate()
        {
            let row = Rect::new(
                inner.x,
                inner
                    .y
                    .saturating_add(stride.saturating_mul(u32::try_from(slot).unwrap_or_default())),
                inner.w,
                stride.saturating_sub(4),
            );
            let label = format!(
                "Ch {} · {}",
                hit.start.chapter.saturating_add(1),
                excerpt(&hit.text, &self.query),
            );
            let page = page_for(pages, hit.start).saturating_add(1);
            paint_row(painter, row, &label, page, index == self.index);
            self.rows.push((row, index));
        }
    }

    pub(crate) fn shortcuts() -> Shortcuts {
        let mut bar = Shortcuts::default();
        bar.add("[↑↓] Select", &[KeyCode::Up, KeyCode::Down]);
        bar.add("[enter] Jump", &[KeyCode::Enter]);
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
            | KeyCode::PageUp
            | KeyCode::PageDown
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

impl Drop for Search {
    fn drop(&mut self) {
        self.cancel();
    }
}

fn paint_row(painter: &mut Painter<'_>, row: Rect, label: &str, page: usize, selected: bool) {
    if selected {
        painter.panel(row, 8, 2, ACCENT, CARD);
    }
    let text = row.inset(8);
    let size = pixels(text.h).clamp(8.0, 22.0);
    let right = text.w.checked_div(3).unwrap_or_default().min(106);
    painter.text(
        Rect {
            w: text.w.saturating_sub(right.saturating_add(8)),
            ..text
        },
        label,
        size,
        INK,
        Lettering::Body,
    );
    painter.text(
        Rect::new(
            text.x.saturating_add(text.w.saturating_sub(right)),
            text.y,
            right,
            text.h,
        ),
        &format!("p. {page}"),
        size,
        if selected { ACCENT } else { MUTED },
        Lettering::Right,
    );
}

fn excerpt(text: &str, query: &str) -> String {
    let clean = text.split_whitespace().collect::<Vec<_>>().join(" ");
    let needle = query.trim().to_lowercase();
    let lower = clean.to_lowercase();
    let Some(prefix) = lower.find(&needle).and_then(|index| lower.get(..index)) else {
        return clean;
    };
    let skip = prefix.chars().count().saturating_sub(12);
    if skip == 0 {
        return clean;
    }
    let mut snippet = String::from("…");
    snippet.extend(clean.chars().skip(skip));
    snippet
}
