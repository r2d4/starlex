use std::time::Duration;

use crossterm::event::{
    Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MouseButton, MouseEventKind,
};
use starlex_api::{
    epub::{BookDocument, SearchHit, search_book},
    wire::WordId,
};
use tokio::task::JoinHandle;
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

use crate::{client::Client, kitty::Screen, render::anchor};

#[derive(Default)]
pub(crate) struct Cursor {
    index: usize,
    start: usize,
}

impl Cursor {
    pub(crate) const fn index(&self) -> usize {
        self.index
    }

    pub(crate) const fn start(&self) -> usize {
        self.start
    }

    pub(crate) const fn select(&mut self, index: usize) {
        self.index = index;
    }

    pub(crate) const fn reset(&mut self) {
        self.index = 0;
        self.start = 0;
    }

    pub(crate) const fn reveal(&mut self, count: usize) {
        if self.index < self.start {
            self.start = self.index;
        } else if self.index >= self.start.saturating_add(count) {
            self.start = self.index.saturating_add(1).saturating_sub(count);
        }
    }

    fn step(&mut self, down: bool, len: usize) {
        self.index = if down {
            self.index.saturating_add(1).min(len.saturating_sub(1))
        } else {
            self.index.saturating_sub(1)
        };
    }
}

pub(crate) fn fit(text: &str, columns: u16) -> String {
    let mut result = String::new();
    let mut room = usize::from(columns);
    for cluster in text
        .graphemes(true)
        .filter(|cluster| !cluster.chars().any(char::is_control))
    {
        let width = cluster.width();
        if width > room {
            break;
        }
        result.push_str(cluster);
        room = room.saturating_sub(width);
    }
    result.push_str(&" ".repeat(room));
    result
}

#[derive(Clone, Copy)]
pub(crate) enum Action {
    None,
    Paint,
    Close,
    Home,
    Toc,
    Search,
    Quit,
    Jump(WordId),
}

pub(crate) enum Overlay {
    Menu,
    Toc(Cursor),
    Search(Search),
}

type SearchJob = JoinHandle<crate::Result<Vec<SearchHit>>>;

#[derive(Default)]
pub(crate) struct Search {
    query: String,
    hits: Vec<SearchHit>,
    cursor: Cursor,
    request: Option<SearchJob>,
    failed: bool,
}

impl Search {
    fn cancel(&mut self) {
        if let Some(job) = self.request.take() {
            job.abort();
        }
    }

    fn edit(&mut self, book: &BookDocument, client: Option<&Client>) {
        self.cancel();
        self.cursor.reset();
        self.hits.clear();
        self.failed = false;
        let query = self.query.trim();
        if query.is_empty() {
            return;
        }
        if let Some(api) = client {
            let connection = api.clone();
            let id = book.id.clone();
            let needle = query.to_owned();
            self.request = Some(tokio::spawn(async move {
                tokio::time::sleep(Duration::from_millis(125)).await;
                connection
                    .get(&["books", &id], &[("q", needle.as_str()), ("limit", "30")])
                    .await
            }));
        } else {
            self.hits = search_book(book, query, 30);
        }
    }

    async fn ready(&mut self) {
        let Some(job) = self.request.as_mut() else {
            return std::future::pending::<()>().await;
        };
        let result = job.await;
        self.request = None;
        if let Ok(Ok(hits)) = result {
            self.hits = hits;
        } else {
            self.failed = true;
        }
    }
}

impl Drop for Search {
    fn drop(&mut self) {
        self.cancel();
    }
}

impl Overlay {
    pub(crate) fn toc(book: &BookDocument, position: WordId) -> Self {
        let mut cursor = Cursor::default();
        if let Some(index) = active_entry(book, position) {
            cursor.select(index);
        }
        Self::Toc(cursor)
    }

    pub(crate) async fn ready(overlay: &mut Option<Self>) {
        if let Some(Self::Search(ref mut state)) = *overlay {
            state.ready().await;
        } else {
            std::future::pending::<()>().await;
        }
    }

    pub(crate) fn lines(
        &mut self,
        book: &BookDocument,
        position: WordId,
        screen: Screen,
    ) -> Vec<String> {
        let count = usize::from(screen.rows().saturating_sub(3)).max(1);
        match *self {
            Self::Menu => vec![
                book.title.clone(),
                "[Home]  [TOC]  [Search]  [Close]".to_owned(),
                "l home · t toc · / search · h highlight · +/- zoom · q quit".to_owned(),
            ],
            Self::Toc(ref mut cursor) => {
                let active = active_entry(book, position);
                let entries = book.toc.iter().enumerate().map(|(index, entry)| {
                    let indent = " ".repeat(entry.depth.min(12).saturating_mul(2));
                    let current = if active == Some(index) { "●" } else { " " };
                    format!("{current} {indent}{}", entry.title)
                });
                list(
                    "Table of Contents",
                    "↑↓ select · Enter jump · Esc close",
                    cursor,
                    count,
                    entries,
                )
            }
            Self::Search(ref mut state) => {
                let label = if state.request.is_some() {
                    "Searching…"
                } else if state.failed {
                    "Search unavailable"
                } else if !state.query.trim().is_empty() && state.hits.is_empty() {
                    "No passages found"
                } else {
                    "↑↓ select · Enter jump · Esc close"
                };
                let hits = state.hits.iter().map(|hit| {
                    let WordId {
                        chapter,
                        block,
                        word,
                    } = hit.start;
                    format!(
                        "{chapter}:{block}:{word}  {}",
                        hit.text.split_whitespace().collect::<Vec<_>>().join(" ")
                    )
                });
                list(
                    &format!("Search passages  {}▏", state.query),
                    label,
                    &mut state.cursor,
                    count,
                    hits,
                )
            }
        }
    }

    pub(crate) fn input(
        &mut self,
        event: &Event,
        book: &BookDocument,
        client: Option<&Client>,
        screen: Screen,
    ) -> Action {
        match *event {
            Event::Key(key) if key.kind != KeyEventKind::Release => self.key(key, book, client),
            Event::Mouse(mouse) => {
                if mouse.kind == MouseEventKind::ScrollUp {
                    self.step(false, book);
                    return Action::Paint;
                } else if mouse.kind == MouseEventKind::ScrollDown {
                    self.step(true, book);
                    return Action::Paint;
                } else if mouse.kind == MouseEventKind::Up(MouseButton::Left) {
                    if matches!(self, Self::Menu) {
                        return menu_click(mouse.column, mouse.row);
                    }
                    if (2..screen.rows().saturating_sub(1)).contains(&mouse.row) {
                        return self.jump(book, Some(usize::from(mouse.row.saturating_sub(2))));
                    }
                }
                Action::None
            }
            Event::Paste(ref text) => {
                if let Self::Search(ref mut state) = *self {
                    state
                        .query
                        .extend(text.chars().filter(|character| !character.is_control()));
                    state.edit(book, client);
                    Action::Paint
                } else {
                    Action::None
                }
            }
            Event::Key(_) | Event::Resize(_, _) | Event::FocusGained | Event::FocusLost => {
                Action::None
            }
        }
    }

    fn key(&mut self, key: KeyEvent, book: &BookDocument, client: Option<&Client>) -> Action {
        let code = key.code;
        if code == KeyCode::Esc {
            return Action::Close;
        }
        if code == KeyCode::Char('c') && key.modifiers.contains(KeyModifiers::CONTROL) {
            return Action::Quit;
        }
        if code == KeyCode::Enter {
            return self.jump(book, None);
        }
        if matches!(code, KeyCode::Up | KeyCode::Down) {
            self.step(code == KeyCode::Down, book);
        } else if let Self::Search(ref mut state) = *self {
            if code == KeyCode::Backspace {
                state.query.pop();
            } else if let KeyCode::Char(character) = code
                && !key
                    .modifiers
                    .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT)
            {
                state.query.push(character);
            } else {
                return Action::None;
            }
            state.edit(book, client);
        } else if code == KeyCode::Char('q') {
            return Action::Quit;
        } else if matches!(self, Self::Toc(_)) && matches!(code, KeyCode::Char('j' | 'k')) {
            self.step(code == KeyCode::Char('j'), book);
        } else if matches!(self, Self::Menu) {
            return menu_key(code);
        } else {
            return Action::None;
        }
        Action::Paint
    }

    fn step(&mut self, down: bool, book: &BookDocument) {
        match *self {
            Self::Menu => {}
            Self::Toc(ref mut cursor) => cursor.step(down, book.toc.len()),
            Self::Search(ref mut state) => state.cursor.step(down, state.hits.len()),
        }
    }

    fn jump(&self, book: &BookDocument, row: Option<usize>) -> Action {
        let position = match *self {
            Self::Menu => None,
            Self::Toc(ref cursor) => book.toc.get(item(cursor, row)).map(|entry| WordId {
                chapter: i64::try_from(entry.chapter).unwrap_or(i64::MAX),
                block: i64::try_from(entry.block).unwrap_or(i64::MAX),
                word: 0,
            }),
            Self::Search(ref state) => state
                .hits
                .get(item(&state.cursor, row))
                .map(|hit| hit.start),
        };
        position.map_or(Action::None, Action::Jump)
    }
}

fn list(
    title: &str,
    hint: &str,
    cursor: &mut Cursor,
    count: usize,
    entries: impl Iterator<Item = String>,
) -> Vec<String> {
    cursor.reveal(count);
    let mut rows = vec![title.to_owned(), hint.to_owned()];
    rows.extend(
        entries
            .enumerate()
            .skip(cursor.start())
            .take(count)
            .map(|(index, label)| {
                let mark = if index == cursor.index() { "›" } else { " " };
                format!("{mark} {label}")
            }),
    );
    rows
}

fn active_entry(book: &BookDocument, position: WordId) -> Option<usize> {
    book.toc
        .iter()
        .enumerate()
        .filter_map(|(index, entry)| {
            let start = (
                i64::try_from(entry.chapter).ok()?,
                i64::try_from(entry.block).ok()?,
                0,
            );
            (start <= anchor(position)).then_some((start, index))
        })
        .max()
        .map(|(_, index)| index)
}

fn item(cursor: &Cursor, row: Option<usize>) -> usize {
    row.map_or_else(
        || cursor.index(),
        |offset| cursor.start().saturating_add(offset),
    )
}

const fn menu_click(column: u16, row: u16) -> Action {
    if row != 1 {
        return Action::None;
    }
    match column {
        0..=5 => Action::Home,
        8..=12 => Action::Toc,
        15..=22 => Action::Search,
        25..=31 => Action::Close,
        _ => Action::None,
    }
}

fn menu_key(code: KeyCode) -> Action {
    if code == KeyCode::Char('l') {
        Action::Home
    } else if code == KeyCode::Char('t') {
        Action::Toc
    } else if code == KeyCode::Char('/') {
        Action::Search
    } else if code == KeyCode::Char('m') {
        Action::Close
    } else {
        Action::None
    }
}
