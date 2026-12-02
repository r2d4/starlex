use std::{collections::HashMap, sync::Arc};

use crossterm::event::{
    Event, EventStream, KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MouseButton, MouseEventKind,
};
use futures_util::StreamExt;
use starlex_api::wire::{ApiSession, BookSummary, SessionStatus, WebSocketServerFrame};

use crate::{
    Result,
    client::{self, Client},
    covers::{Covers, Subject},
    kitty::{Placement, Screen, Terminal},
    overlay::{Cursor, fit},
    typeset::Fonts,
};

pub(crate) enum Destination {
    Book(String),
    Session(Box<ApiSession>),
    Return,
    Home,
    Quit,
}

#[derive(Clone, Copy)]
enum Row {
    Sessions,
    Session(usize),
    Library,
    Book(usize),
}

struct Home {
    books: Vec<BookSummary>,
    sessions: Vec<ApiSession>,
    rows: Vec<Row>,
    cursor: Cursor,
    query: String,
    editing: bool,
    notice: String,
}

impl Home {
    fn new(books: Vec<BookSummary>, sessions: Vec<ApiSession>) -> Self {
        let mut state = Self {
            books,
            sessions,
            rows: Vec::new(),
            cursor: Cursor::default(),
            query: String::new(),
            editing: false,
            notice: String::new(),
        };
        state.rebuild(None);
        state
    }

    fn rebuild(&mut self, selected: Option<(bool, String)>) {
        self.sessions.sort_by(|a, b| {
            b.updated_at
                .cmp(&a.updated_at)
                .then_with(|| b.id.cmp(&a.id))
        });
        let search = self.query.to_lowercase();
        let filenames: HashMap<_, _> = self
            .books
            .iter()
            .map(|book| (book.id.as_str(), book.filename.as_str()))
            .collect();
        let mut related: HashMap<_, Vec<_>> = HashMap::new();
        if !search.trim().is_empty() {
            for session in &self.sessions {
                related
                    .entry(session.book_id.as_str())
                    .or_default()
                    .push(session);
            }
        }
        self.rows.clear();
        self.rows.push(Row::Sessions);
        self.rows.extend(
            self.sessions
                .iter()
                .enumerate()
                .filter_map(|(index, session)| {
                    let filename = filenames
                        .get(session.book_id.as_str())
                        .copied()
                        .unwrap_or_default();
                    matches_query(
                        &search,
                        [
                            &session.title,
                            &session.author,
                            filename,
                            session.chapter_title.as_deref().unwrap_or_default(),
                            session.device.as_deref().unwrap_or_default(),
                        ],
                    )
                    .then_some(Row::Session(index))
                }),
        );
        self.rows.push(Row::Library);
        self.rows
            .extend(self.books.iter().enumerate().filter_map(|(index, book)| {
                let sessions = related
                    .get(book.id.as_str())
                    .map_or_else(|| <&[&ApiSession]>::default(), Vec::as_slice);
                book_matches(&search, book, sessions).then_some(Row::Book(index))
            }));
        let index = selected
            .and_then(|key| {
                self.rows.iter().position(|&row| {
                    self.key(row)
                        .is_some_and(|(session, id)| key.0 == session && key.1 == id)
                })
            })
            .unwrap_or_else(|| self.cursor.index());
        self.cursor
            .select(index.min(self.rows.len().saturating_sub(1)));
        if self.selected().is_none() {
            self.navigate(true, 1);
        }
        if self.selected().is_none() {
            self.navigate(false, 1);
        }
    }

    fn key(&self, row: Row) -> Option<(bool, &str)> {
        match row {
            Row::Session(index) => self
                .sessions
                .get(index)
                .map(|session| (true, session.id.as_str())),
            Row::Book(index) => self.books.get(index).map(|book| (false, book.id.as_str())),
            Row::Sessions | Row::Library => None,
        }
    }

    fn selected(&self) -> Option<(bool, &str)> {
        self.rows
            .get(self.cursor.index())
            .and_then(|&row| self.key(row))
    }

    fn selection_key(&self) -> Option<(bool, String)> {
        self.selected()
            .map(|(session, id)| (session, id.to_owned()))
    }

    fn navigate(&mut self, down: bool, count: usize) {
        let mut remaining = count;
        let mut index = self.cursor.index();
        loop {
            let next = if down {
                index.saturating_add(1)
            } else {
                index.saturating_sub(1)
            };
            if next == index || next >= self.rows.len() {
                break;
            }
            index = next;
            if self
                .rows
                .get(index)
                .is_some_and(|&row| self.key(row).is_some())
            {
                self.cursor.select(index);
                remaining = remaining.saturating_sub(1);
                if remaining == 0 {
                    break;
                }
            }
        }
    }

    fn destination(&self) -> Option<Destination> {
        match *self.rows.get(self.cursor.index())? {
            Row::Session(index) => self
                .sessions
                .get(index)
                .cloned()
                .map(Box::new)
                .map(Destination::Session),
            Row::Book(index) => self
                .books
                .get(index)
                .map(|book| Destination::Book(book.id.clone())),
            Row::Sessions | Row::Library => None,
        }
    }

    fn live(&mut self, frame: WebSocketServerFrame) {
        let key = self.selection_key();
        let book_id = match frame {
            WebSocketServerFrame::SessionUpdated { session, .. } => {
                let book_id = session.book_id.clone();
                if let Some(existing) = self.sessions.iter_mut().find(|item| item.id == session.id)
                {
                    if existing.updated_at > session.updated_at {
                        return;
                    }
                    *existing = session;
                } else {
                    self.sessions.push(session);
                }
                book_id
            }
            WebSocketServerFrame::SessionDeleted { id } => {
                let Some(index) = self.sessions.iter().position(|item| item.id == id) else {
                    return;
                };
                self.sessions.remove(index).book_id
            }
            WebSocketServerFrame::Pong
            | WebSocketServerFrame::Subscribed { .. }
            | WebSocketServerFrame::MetaUpdated { .. }
            | WebSocketServerFrame::MetaDeleted { .. } => return,
        };
        self.rebuild(key);
        if let Some(book) = self.books.iter_mut().find(|book| book.id == book_id) {
            book.progress = self
                .sessions
                .iter()
                .find(|session| session.book_id == book_id)
                .map_or(0.0, |session| session.progress);
        }
    }

    async fn refresh(&mut self, client: &Client) -> Result<()> {
        let key = self.selection_key();
        (self.books, self.sessions) =
            tokio::try_join!(client.books(None), client.sessions(None, false))?;
        self.rebuild(key);
        Ok(())
    }

    fn filter(&mut self) {
        let key = self.selection_key();
        self.cursor.reset();
        self.rebuild(key);
    }

    fn type_key(&mut self, key: KeyEvent) {
        if key.code == KeyCode::Backspace {
            self.query.pop();
        } else if let KeyCode::Char(character) = key.code
            && !key
                .modifiers
                .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT)
        {
            self.query.push(character);
        } else {
            return;
        }
        self.filter();
    }

    async fn key_event(
        &mut self,
        client: &Client,
        key: KeyEvent,
        view: View,
    ) -> Result<Option<Destination>> {
        let code = key.code;
        if code == KeyCode::Char('c') && key.modifiers.contains(KeyModifiers::CONTROL)
            || !self.editing && code == KeyCode::Char('q')
        {
            return Ok(Some(Destination::Quit));
        }
        if code == KeyCode::Esc {
            if !self.editing {
                return Ok(Some(if view.can_return {
                    Destination::Return
                } else {
                    Destination::Quit
                }));
            }
            self.editing = false;
            self.query.clear();
            self.filter();
        } else if code == KeyCode::Enter {
            return Ok(self.destination());
        } else if code == KeyCode::Char('k') && key.modifiers.contains(KeyModifiers::CONTROL) {
            self.editing = true;
        } else if matches!(
            code,
            KeyCode::Up | KeyCode::PageUp | KeyCode::Down | KeyCode::PageDown
        ) {
            self.navigate(
                matches!(code, KeyCode::Down | KeyCode::PageDown),
                if matches!(code, KeyCode::PageUp | KeyCode::PageDown) {
                    view.count()
                } else {
                    1
                },
            );
        } else if self.editing {
            self.type_key(key);
        } else if code == KeyCode::Char('/') {
            self.editing = true;
        } else if matches!(code, KeyCode::Char('j' | 'k')) {
            self.navigate(code == KeyCode::Char('j'), 1);
        } else if matches!(code, KeyCode::Home | KeyCode::End) {
            self.navigate(code == KeyCode::End, self.rows.len());
        } else if code == KeyCode::Char('r') {
            self.refresh(client).await?;
        } else if matches!(code, KeyCode::Char('x') | KeyCode::Delete)
            && let Some((true, id)) = self.selected()
        {
            client.delete(&["sessions", id]).await?;
            self.refresh(client).await?;
        }
        Ok(None)
    }

    async fn event(
        &mut self,
        client: &Client,
        event: Event,
        view: View,
    ) -> Result<Option<Destination>> {
        match event {
            Event::Key(key) if key.kind != KeyEventKind::Release => {
                self.key_event(client, key, view).await
            }
            Event::Mouse(mouse) => {
                if mouse.kind == MouseEventKind::ScrollUp {
                    self.navigate(false, 1);
                } else if mouse.kind == MouseEventKind::ScrollDown {
                    self.navigate(true, 1);
                } else if mouse.kind == MouseEventKind::Up(MouseButton::Left)
                    && mouse.column < view.left()
                {
                    if mouse.row == 1 {
                        self.editing = true;
                    } else if (2..view.footer()).contains(&mouse.row) {
                        let index = self
                            .cursor
                            .start()
                            .saturating_add(usize::from(mouse.row.saturating_sub(2)));
                        if self
                            .rows
                            .get(index)
                            .is_some_and(|&row| self.key(row).is_some())
                        {
                            self.cursor.select(index);
                            return Ok(self.destination());
                        }
                    }
                }
                Ok(None)
            }
            Event::Paste(text) if self.editing => {
                self.query
                    .extend(text.chars().filter(|character| !character.is_control()));
                self.filter();
                Ok(None)
            }
            Event::FocusGained
            | Event::FocusLost
            | Event::Resize(_, _)
            | Event::Key(_)
            | Event::Paste(_) => Ok(None),
        }
    }
}

fn book_matches(query: &str, book: &BookSummary, sessions: &[&ApiSession]) -> bool {
    let fields = [book.title.as_str(), &book.author, &book.filename];
    matches_query(query, fields)
        || sessions.iter().any(|session| {
            matches_query(
                query,
                [
                    &book.title,
                    &book.author,
                    &book.filename,
                    session.chapter_title.as_deref().unwrap_or_default(),
                    session.device.as_deref().unwrap_or_default(),
                ],
            )
        })
}

fn matches_query<const N: usize>(query: &str, fields: [&str; N]) -> bool {
    if query.trim().is_empty() {
        return true;
    }
    let lower = fields.map(str::to_lowercase);
    query
        .split_whitespace()
        .all(|token| lower.iter().any(|field| field.contains(token)))
}

#[derive(Clone, Copy)]
struct View {
    screen: Screen,
    can_return: bool,
}

impl View {
    fn left(self) -> u16 {
        let width = self.screen.columns();
        if width < 72 {
            width
        } else {
            width.saturating_mul(62).checked_div(100).unwrap_or(width)
        }
    }

    fn placement(self) -> Option<Placement> {
        let right = self.screen.columns().saturating_sub(self.left());
        if right == 0 || self.screen.rows() < 14 {
            return None;
        }
        let (columns, rows) = self.screen.cover_cells(
            right.saturating_sub(2),
            self.screen.rows().saturating_sub(9),
        );
        Some(Placement {
            column: self.left().saturating_add(
                right
                    .saturating_sub(columns)
                    .checked_div(2)
                    .unwrap_or_default(),
            ),
            row: 2,
            columns,
            rows,
        })
    }

    const fn footer(self) -> u16 {
        self.screen.rows().saturating_sub(1)
    }

    fn count(self) -> usize {
        usize::from(self.footer().saturating_sub(2)).max(1)
    }
}

struct Detail<'a> {
    id: &'a str,
    title: &'a str,
    author: &'a str,
    progress: f64,
    session: Option<&'a ApiSession>,
}

impl Home {
    fn detail(&self) -> Option<Detail<'_>> {
        match *self.rows.get(self.cursor.index())? {
            Row::Session(index) => self.sessions.get(index).map(|session| Detail {
                id: &session.book_id,
                title: &session.title,
                author: &session.author,
                progress: session.progress,
                session: Some(session),
            }),
            Row::Book(index) => self.books.get(index).map(|book| Detail {
                id: &book.id,
                title: &book.title,
                author: &book.author,
                progress: book.progress,
                session: None,
            }),
            Row::Sessions | Row::Library => None,
        }
    }

    fn label(&self, row: Row) -> String {
        match row {
            Row::Sessions => "  SESSIONS".to_owned(),
            Row::Library => "  LIBRARY".to_owned(),
            Row::Session(index) => self
                .sessions
                .get(index)
                .map_or_else(String::new, |session| {
                    let (mark, _) = status(session.status);
                    let chapter = session.chapter_title.as_deref().unwrap_or("—");
                    let device = session.device.as_deref().unwrap_or("—");
                    format!(
                        "{mark} {}  {}  ·  {chapter}  ·  {device}",
                        session.title,
                        percent(session.progress)
                    )
                }),
            Row::Book(index) => self.books.get(index).map_or_else(String::new, |book| {
                let progress = if book.progress > 0.0 {
                    format!("{}  ", percent(book.progress))
                } else {
                    String::new()
                };
                format!("{progress}{}  ·  {}", book.title, book.author)
            }),
        }
    }

    fn draw(&mut self, terminal: &mut Terminal, view: View, covers: &Covers) -> Result<()> {
        self.cursor.reveal(view.count());
        let mut lines = Vec::from([
            "  Starlex".to_owned(),
            if self.editing {
                format!("  Search  {}▏", self.query)
            } else {
                "  Search  / or Ctrl+K".to_owned()
            },
        ]);
        lines.extend(
            self.rows
                .iter()
                .enumerate()
                .skip(self.cursor.start())
                .take(view.count())
                .map(|(index, &row)| {
                    let label = self.label(row);
                    if matches!(row, Row::Sessions | Row::Library) {
                        label
                    } else {
                        let prefix = if index == self.cursor.index() {
                            "› "
                        } else {
                            "  "
                        };
                        format!("{prefix}{label}")
                    }
                }),
        );
        if self.selected().is_none() {
            let empty = if self.query.is_empty() {
                "  No sessions or books"
            } else {
                "  No matches"
            };
            lines.push(empty.to_owned());
        }
        lines.resize(usize::from(view.screen.rows()), String::new());
        if let Some(footer) = lines.last_mut() {
            let back = if view.can_return {
                "Esc book"
            } else {
                "Esc quit"
            };
            *footer = if self.notice.is_empty() {
                format!("  ↑↓ select · Enter open · x delete session · r refresh · {back} · q quit")
            } else {
                self.notice.clone()
            };
        }
        let detail = self.detail();
        let placement = view.placement();
        if view.left() < view.screen.columns() {
            let visible = lines.iter_mut().take(usize::from(view.footer()));
            for line in visible {
                fit(line, view.left()).trim_end().clone_into(line);
            }
            if let Some(book) = detail.as_ref() {
                let first =
                    placement.map_or(2, |position| position.row.saturating_add(position.rows));
                let right = detail_lines(book);
                for (line, label) in lines
                    .iter_mut()
                    .take(usize::from(view.footer()))
                    .skip(usize::from(first))
                    .zip(right)
                {
                    let left = fit(line, view.left());
                    *line = format!("{left}  {label}");
                }
            }
        }
        let cover = detail.zip(placement).and_then(|(book, position)| {
            covers
                .bitmap(book.id)
                .map(|(bitmap, serial)| (bitmap, position, serial))
        });
        Ok(terminal.home_view(view.screen, &lines, cover)?)
    }
}

fn percent(progress: f64) -> String {
    format!("{:.0}%", progress.clamp(0.0, 1.0) * 100.0)
}

const fn status(status: SessionStatus) -> (&'static str, &'static str) {
    match status {
        SessionStatus::Active => ("●", "Active"),
        SessionStatus::Paused => ("○", "Paused"),
    }
}

fn detail_lines(book: &Detail<'_>) -> [String; 5] {
    let bar: String = (1..=10)
        .map(|step| {
            if f64::from(step) <= book.progress * 10.0 {
                '━'
            } else {
                '─'
            }
        })
        .collect();
    let (state, chapter) = book.session.map_or_else(
        || (String::new(), String::new()),
        |session| {
            let (mark, state) = status(session.status);
            let device = session.device.as_deref().unwrap_or("—");
            (
                format!("{mark} {state} · {device}"),
                session.chapter_title.clone().unwrap_or_default(),
            )
        },
    );
    [
        book.title.to_owned(),
        book.author.to_owned(),
        format!("{bar} {}", percent(book.progress)),
        state,
        chapter,
    ]
}

pub(crate) async fn run(
    client: &Client,
    terminal: &mut Terminal,
    input: &mut EventStream,
    fonts: &Arc<Fonts>,
    covers: &mut Covers,
    can_return: bool,
) -> Result<Destination> {
    let mut socket = client.subscribe(None).await.ok();
    let (books, sessions) = tokio::try_join!(client.books(None), client.sessions(None, false))?;
    let mut state = Home::new(books, sessions);
    if socket.is_none() {
        "  Live sessions disconnected · r reconnect".clone_into(&mut state.notice);
    }
    let mut view = View {
        screen: Screen::measure()?,
        can_return,
    };
    loop {
        let subject = view
            .placement()
            .and_then(|_| state.detail())
            .map(|book| Subject {
                id: book.id.to_owned(),
                title: book.title.to_owned(),
                author: book.author.to_owned(),
            });
        covers.select(subject);
        state.draw(terminal, view, covers)?;
        tokio::select! {
            received = input.next() => {
                let Some(event) = received.transpose()? else { return Ok(Destination::Quit) };
                if matches!(event, Event::Resize(_, _)) {
                    view.screen = Screen::measure()?;
                }
                if matches!(event, Event::Key(KeyEvent { code: KeyCode::Char('r'), .. })) && !state.editing && socket.is_none() {
                    socket = client.subscribe(None).await.ok();
                    if socket.is_some() {
                        state.notice.clear();
                    }
                }
                match state.event(client, event, view).await {
                    Ok(Some(destination)) => return Ok(destination),
                    Ok(None) => {}
                    Err(error) => state.notice = format!("  {error}"),
                }
            }
            frame = client::receive(&mut socket) => {
                if let Ok(Some(update)) = frame {
                    state.live(update);
                } else if frame.is_err() || socket.is_none() {
                    socket = None;
                    "  Live sessions disconnected · r reconnect".clone_into(&mut state.notice);
                }
            }
            result = covers.ready(client, fonts) => result?,
        }
    }
}
