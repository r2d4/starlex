use std::time::Duration;

use crossterm::event::{Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use starlex_api::{
    epub::{BookDocument, SearchHit, search_book},
    wire::WordId,
};
use tokio::{task::JoinHandle, time::Instant};

use crate::{
    client::Client,
    footer::{self, Shortcuts},
    render::{WordRange, anchor},
};

#[derive(Default)]
pub(crate) struct Search {
    query: String,
    hits: Vec<SearchHit>,
    index: usize,
    request: Option<JoinHandle<crate::Result<Vec<SearchHit>>>>,
    local_deadline: Option<Instant>,
    failed: bool,
}

#[derive(Clone, Copy)]
pub(crate) enum Input {
    None,
    Edit,
    Step(bool),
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
        self.hits.clear();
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

    pub(crate) fn first(&mut self, position: WordId) -> Option<WordRange> {
        self.index = self
            .hits
            .iter()
            .position(|hit| anchor(hit.start) >= anchor(position))
            .unwrap_or_default();
        self.range()
    }

    pub(crate) fn step(&mut self, forward: bool) -> Option<WordRange> {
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
        self.range()
    }

    fn range(&self) -> Option<WordRange> {
        let start = self.hits.get(self.index)?.start;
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

    pub(crate) fn status(&self) -> (String, String) {
        let status = if self.request.is_some() || self.local_deadline.is_some() {
            "Searching…".to_owned()
        } else if self.failed {
            "Search unavailable".to_owned()
        } else if let Some(hit) = self.hits.get(self.index) {
            let text = excerpt(&hit.text, &self.query);
            format!(
                "{}/{} · Ch {} · “{}”",
                self.index.saturating_add(1),
                self.hits.len(),
                hit.start.chapter.saturating_add(1),
                text
            )
        } else if self.query.trim().is_empty() {
            String::new()
        } else {
            "No matches".to_owned()
        };
        (format!("/ {}█", self.query), status)
    }

    pub(crate) fn shortcuts() -> Shortcuts {
        let mut bar = footer::shortcuts(&[("[enter] Next", KeyCode::Enter)]);
        bar.add("[↑/↓] Prev/Next", &[KeyCode::Up, KeyCode::Down]);
        bar.add("[esc] Close", &[KeyCode::Esc]);
        bar
    }

    pub(crate) fn input(&mut self, event: &Event) -> Input {
        match *event {
            Event::Key(key) if key.kind != KeyEventKind::Release => self.key(key),
            Event::Paste(ref text) => {
                self.query
                    .extend(text.chars().filter(|character| !character.is_control()));
                Input::Edit
            }
            Event::Key(_)
            | Event::Mouse(_)
            | Event::Resize(_, _)
            | Event::FocusGained
            | Event::FocusLost => Input::None,
        }
    }

    fn key(&mut self, key: KeyEvent) -> Input {
        match key.code {
            KeyCode::Esc => Input::Close,
            KeyCode::Enter | KeyCode::Down => Input::Step(true),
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
