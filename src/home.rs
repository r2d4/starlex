use std::{collections::HashMap, future::poll_fn, task::Poll, time::Duration};

use crossterm::event::{
    Event, EventStream, KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MouseButton, MouseEventKind,
};
use futures_util::StreamExt;
use starlex_api::wire::{ApiSession, BookSummary, WebSocketServerFrame};
use tokio::time::{Instant, sleep_until};

use crate::{
    Result,
    client::{self, Client},
    covers::Covers,
    footer::{self, Shortcuts},
    kitty::{Screen, Terminal},
    shelf::{Focus, Frame, Layout, Shelf, quantity},
    typeset::Fonts,
};

pub(crate) enum Destination {
    Book(String),
    Session(Box<ApiSession>),
    Return,
    Home,
    Quit,
}

struct Home {
    books: Vec<BookSummary>,
    sessions: Vec<ApiSession>,
    filtered_books: Vec<usize>,
    filtered_sessions: Vec<usize>,
    focus: Option<Focus>,
    session_start: usize,
    book_start: usize,
    query: String,
    editing: bool,
    notice: String,
}

impl Home {
    fn new(books: Vec<BookSummary>, sessions: Vec<ApiSession>) -> Self {
        let mut state = Self {
            books,
            sessions,
            filtered_books: Vec::new(),
            filtered_sessions: Vec::new(),
            focus: None,
            session_start: 0,
            book_start: 0,
            query: String::new(),
            editing: false,
            notice: String::new(),
        };
        state.rebuild(None);
        state
    }

    fn rebuild(&mut self, selected: Option<&(bool, String)>) {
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
        self.filtered_sessions = self
            .sessions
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
                .then_some(index)
            })
            .collect();
        self.filtered_books = self
            .books
            .iter()
            .enumerate()
            .filter_map(|(index, book)| {
                let sessions = related
                    .get(book.id.as_str())
                    .map_or_else(|| <&[&ApiSession]>::default(), Vec::as_slice);
                book_matches(&search, book, sessions).then_some(index)
            })
            .collect();
        self.choose(selected);
    }

    fn choose(&mut self, selected: Option<&(bool, String)>) {
        self.focus = selected
            .and_then(|&(session, ref id)| {
                if session {
                    self.filtered_sessions
                        .iter()
                        .position(|index| {
                            self.sessions.get(*index).is_some_and(|item| item.id == *id)
                        })
                        .map(Focus::Session)
                } else {
                    self.filtered_books
                        .iter()
                        .position(|index| self.books.get(*index).is_some_and(|item| item.id == *id))
                        .map(Focus::Book)
                }
            })
            .or_else(|| {
                if self.filtered_sessions.is_empty() {
                    (!self.filtered_books.is_empty()).then_some(Focus::Book(0))
                } else {
                    Some(Focus::Session(0))
                }
            });
    }

    fn session(&self, index: usize) -> Option<&ApiSession> {
        self.sessions.get(*self.filtered_sessions.get(index)?)
    }

    fn book(&self, index: usize) -> Option<&BookSummary> {
        self.books.get(*self.filtered_books.get(index)?)
    }

    fn selection_key(&self) -> Option<(bool, String)> {
        match self.focus? {
            Focus::Session(index) => self
                .session(index)
                .map(|session| (true, session.id.clone())),
            Focus::Book(index) => self.book(index).map(|book| (false, book.id.clone())),
        }
    }

    fn destination(&self) -> Option<Destination> {
        match self.focus? {
            Focus::Session(index) => self
                .session(index)
                .cloned()
                .map(Box::new)
                .map(Destination::Session),
            Focus::Book(index) => self
                .book(index)
                .map(|book| Destination::Book(book.id.clone())),
        }
    }

    fn live(&mut self, frame: WebSocketServerFrame) -> bool {
        let key = self.selection_key();
        let book_id = match frame {
            WebSocketServerFrame::SessionUpdated { session, .. } => {
                let book_id = session.book_id.clone();
                if let Some(existing) = self.sessions.iter_mut().find(|item| item.id == session.id)
                {
                    if existing.updated_at > session.updated_at {
                        return false;
                    }
                    *existing = session;
                } else {
                    self.sessions.push(session);
                }
                book_id
            }
            WebSocketServerFrame::SessionDeleted { id } => {
                let Some(index) = self.sessions.iter().position(|item| item.id == id) else {
                    return false;
                };
                self.sessions.remove(index).book_id
            }
            WebSocketServerFrame::Pong
            | WebSocketServerFrame::Subscribed { .. }
            | WebSocketServerFrame::MetaUpdated { .. }
            | WebSocketServerFrame::MetaDeleted { .. } => return false,
        };
        self.rebuild(key.as_ref());
        if let Some(book) = self.books.iter_mut().find(|book| book.id == book_id) {
            book.progress = self
                .sessions
                .iter()
                .find(|session| session.book_id == book_id)
                .map_or(0.0, |session| session.progress);
        }
        true
    }

    async fn refresh(&mut self, client: &Client) -> Result<()> {
        let key = self.selection_key();
        (self.books, self.sessions) =
            tokio::try_join!(client.books(None), client.sessions(None, false))?;
        self.rebuild(key.as_ref());
        Ok(())
    }

    fn filter(&mut self) {
        let key = self.selection_key();
        self.session_start = 0;
        self.book_start = 0;
        self.rebuild(key.as_ref());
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

#[derive(Clone, Copy, PartialEq, Eq)]
enum Motion {
    Left,
    Right,
    Up,
    Down,
    PageUp,
    PageDown,
    First,
    Last,
}

impl Motion {
    fn key(code: KeyCode, normal: bool) -> Option<Self> {
        [
            (KeyCode::Left, 'h', Self::Left),
            (KeyCode::Right, 'l', Self::Right),
            (KeyCode::Up, 'k', Self::Up),
            (KeyCode::Down, 'j', Self::Down),
        ]
        .into_iter()
        .find_map(|(arrow, letter, motion)| {
            (code == arrow || normal && code == KeyCode::Char(letter)).then_some(motion)
        })
        .or_else(|| {
            [
                (KeyCode::Home, Self::First),
                (KeyCode::End, Self::Last),
                (KeyCode::PageUp, Self::PageUp),
                (KeyCode::PageDown, Self::PageDown),
            ]
            .into_iter()
            .find_map(|(key, motion)| (code == key).then_some(motion))
        })
    }
}

impl Home {
    fn navigate(&mut self, layout: Layout, motion: Motion) {
        let books = self.filtered_books.len();
        let sessions = self.filtered_sessions.len();
        self.focus = match self.focus {
            Some(Focus::Session(index)) => {
                let next = match motion {
                    Motion::Left => Focus::Session(index.saturating_sub(1)),
                    Motion::Right => {
                        Focus::Session(index.saturating_add(1).min(sessions.saturating_sub(1)))
                    }
                    Motion::First => Focus::Session(0),
                    Motion::Last if books > 0 => Focus::Book(books.saturating_sub(1)),
                    Motion::Last => Focus::Session(sessions.saturating_sub(1)),
                    Motion::Down | Motion::PageDown if books > 0 => {
                        let slot = index.saturating_sub(self.session_start);
                        let column = slot
                            .saturating_mul(2)
                            .saturating_add(1)
                            .saturating_mul(layout.columns)
                            .checked_div(layout.cards.saturating_mul(2))
                            .unwrap_or_default();
                        Focus::Book(
                            self.book_start
                                .saturating_add(column)
                                .min(books.saturating_sub(1)),
                        )
                    }
                    Motion::Up | Motion::Down | Motion::PageUp | Motion::PageDown => {
                        Focus::Session(index)
                    }
                };
                Some(next)
            }
            Some(Focus::Book(index)) => Some(self.grid_motion(index, motion, layout)),
            None => None,
        };
    }

    fn grid_motion(&self, index: usize, motion: Motion, layout: Layout) -> Focus {
        let end = self.filtered_books.len().saturating_sub(1);
        let column = index.checked_rem(layout.columns).unwrap_or_default();
        let row = index.saturating_sub(column);
        let sessions = self.filtered_sessions.len();
        let next = match motion {
            Motion::Left => index.saturating_sub(1),
            Motion::Right => index.saturating_add(1),
            Motion::Up if row == 0 && sessions > 0 => {
                let slot = column
                    .saturating_mul(2)
                    .saturating_add(1)
                    .saturating_mul(layout.cards)
                    .checked_div(layout.columns.saturating_mul(2))
                    .unwrap_or_default();
                return Focus::Session(
                    self.session_start
                        .saturating_add(slot)
                        .min(sessions.saturating_sub(1)),
                );
            }
            Motion::Up if row > 0 => index.saturating_sub(layout.columns),
            Motion::Down if row.saturating_add(layout.columns) <= end => {
                index.saturating_add(layout.columns)
            }
            Motion::Up | Motion::Down => index,
            Motion::PageUp => index.saturating_sub(layout.page()),
            Motion::PageDown => index.saturating_add(layout.page()),
            Motion::First => 0,
            Motion::Last => end,
        };
        Focus::Book(next.min(end))
    }

    fn reveal(&mut self, layout: Layout) {
        let last_sessions = self.filtered_sessions.len().saturating_sub(layout.cards);
        let last_row = self
            .filtered_books
            .len()
            .saturating_sub(1)
            .checked_div(layout.columns)
            .unwrap_or_default();
        let last_start = last_row.saturating_add(1).saturating_sub(layout.rows);
        self.session_start = self.session_start.min(last_sessions);
        let start = self
            .book_start
            .checked_div(layout.columns)
            .unwrap_or_default()
            .min(last_start);
        self.book_start = start.saturating_mul(layout.columns);
        match self.focus {
            Some(Focus::Session(index)) => {
                self.session_start = reveal(self.session_start, index, layout.cards);
            }
            Some(Focus::Book(index)) => {
                let row = index.checked_div(layout.columns).unwrap_or_default();
                self.book_start = reveal(start, row, layout.rows).saturating_mul(layout.columns);
            }
            None => {}
        }
    }

    fn wheel(&mut self, layout: Layout, over_sessions: bool, forward: bool) {
        if over_sessions && !self.filtered_sessions.is_empty() {
            let maximum = self.filtered_sessions.len().saturating_sub(layout.cards);
            let slot = match self.focus {
                Some(Focus::Session(index)) => index.saturating_sub(self.session_start),
                Some(Focus::Book(_)) | None => 0,
            };
            self.session_start = step(self.session_start, forward).min(maximum);
            self.focus = Some(Focus::Session(self.session_start.saturating_add(slot)));
        } else if !self.filtered_books.is_empty() {
            let end = self.filtered_books.len().saturating_sub(1);
            let start = self
                .book_start
                .checked_div(layout.columns)
                .unwrap_or_default();
            let last = end.checked_div(layout.columns).unwrap_or_default();
            let maximum = last.saturating_add(1).saturating_sub(layout.rows);
            let slot = match self.focus {
                Some(Focus::Book(index)) => index.saturating_sub(self.book_start),
                Some(Focus::Session(_)) | None => 0,
            };
            self.book_start = step(start, forward)
                .min(maximum)
                .saturating_mul(layout.columns);
            self.focus = Some(Focus::Book(self.book_start.saturating_add(slot).min(end)));
        }
    }

    fn motion_or_type(&mut self, view: View, key: KeyEvent) -> bool {
        if let Some(motion) = Motion::key(key.code, !self.editing) {
            self.navigate(view.layout, motion);
        } else if self.editing {
            self.type_key(key);
        } else {
            return false;
        }
        true
    }

    async fn key_event(
        &mut self,
        client: &Client,
        key: KeyEvent,
        view: View,
    ) -> Result<Option<Destination>> {
        let code = key.code;
        let control = key.modifiers.contains(KeyModifiers::CONTROL);
        if code == KeyCode::Char('c') && control || !self.editing && code == KeyCode::Char('q') {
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
        } else if code == KeyCode::Char('k') && control
            || !self.editing && code == KeyCode::Char('/')
        {
            self.editing = true;
        } else if !self.motion_or_type(view, key) {
            self.normal_action(client, code).await?;
        }
        Ok(None)
    }

    async fn normal_action(&mut self, client: &Client, code: KeyCode) -> Result<()> {
        if code == KeyCode::Char('r') {
            self.refresh(client).await?;
        } else if matches!(code, KeyCode::Char('x') | KeyCode::Delete)
            && let Some(Focus::Session(index)) = self.focus
            && let Some(session) = self.session(index)
        {
            client.delete(&["sessions", &session.id]).await?;
            self.refresh(client).await?;
        }
        Ok(())
    }

    async fn event(
        &mut self,
        client: &Client,
        event: &Event,
        view: View,
        frame: &Frame,
    ) -> Result<Option<Destination>> {
        match *event {
            Event::Key(key) if key.kind != KeyEventKind::Release => {
                self.key_event(client, key, view).await
            }
            Event::Mouse(mouse) => {
                let point = view.screen.pointer(mouse.column, mouse.row);
                match mouse.kind {
                    MouseEventKind::ScrollUp | MouseEventKind::ScrollDown => {
                        self.wheel(
                            view.layout,
                            view.layout.over_sessions(point),
                            mouse.kind == MouseEventKind::ScrollDown,
                        );
                    }
                    MouseEventKind::ScrollLeft | MouseEventKind::ScrollRight => {
                        if view.layout.over_sessions(point) {
                            self.wheel(
                                view.layout,
                                true,
                                mouse.kind == MouseEventKind::ScrollRight,
                            );
                        }
                    }
                    MouseEventKind::Up(MouseButton::Left) => {
                        if let Some(focus) = frame.hit(point) {
                            self.focus = Some(focus);
                            return Ok(self.destination());
                        }
                    }
                    MouseEventKind::Down(_)
                    | MouseEventKind::Up(MouseButton::Right | MouseButton::Middle)
                    | MouseEventKind::Drag(_)
                    | MouseEventKind::Moved => {}
                }
                Ok(None)
            }
            Event::Paste(ref text) if self.editing => {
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

    fn with_shelf<T>(&self, action: impl FnOnce(Shelf<'_>) -> T) -> T {
        let sessions: Vec<_> = self
            .filtered_sessions
            .iter()
            .filter_map(|&index| self.sessions.get(index))
            .collect();
        let books: Vec<_> = self
            .filtered_books
            .iter()
            .filter_map(|&index| self.books.get(index))
            .collect();
        action(Shelf {
            sessions: &sessions,
            books: &books,
            session_start: self.session_start,
            book_start: self.book_start,
            focus: self.focus,
            query: self.query.trim(),
        })
    }

    fn shortcuts(&self, view: View) -> Shortcuts {
        let mut bar = Shortcuts::default();
        if self.editing {
            bar.add("[enter] Open", &[KeyCode::Enter]);
        }
        bar.add(
            "[↑↓←→] Move",
            &[KeyCode::Up, KeyCode::Down, KeyCode::Left, KeyCode::Right],
        );
        if self.editing {
            bar.add(
                if self.query.is_empty() {
                    "[esc] Close"
                } else {
                    "[esc] Clear"
                },
                &[KeyCode::Esc],
            );
        } else {
            bar.add("[enter] Open", &[KeyCode::Enter]);
            bar.add("[/] Search", &[KeyCode::Char('/')]);
            bar.add("[x] Remove", &[KeyCode::Char('x')]);
            bar.add("[r] Refresh", &[KeyCode::Char('r')]);
            bar.add(
                if view.can_return {
                    "[esc] Back"
                } else {
                    "[esc] Quit"
                },
                &[KeyCode::Esc],
            );
            bar.add("[q] Quit", &[KeyCode::Char('q')]);
        }
        bar
    }

    fn shortcut_event(&self, view: View, event: Event) -> Event {
        if let Event::Mouse(mouse) = event
            && let Some(code) = self.shortcuts(view).hit(view.screen, mouse)
        {
            Event::Key(KeyEvent::new(code, KeyModifiers::NONE))
        } else {
            event
        }
    }

    fn status(&self, screen: Screen) -> String {
        let sessions = self.filtered_sessions.len();
        let books = self.filtered_books.len();
        let session_count = quantity(sessions, "session");
        let book_count = quantity(books, "book");
        let counts = format!("{session_count} · {book_count}");
        if self.editing {
            let matches = match (sessions, books) {
                (0, 0) => "No matches",
                (0, _) => &book_count,
                (_, 0) => &session_count,
                (_, _) => &counts,
            };
            return footer::status(screen, &format!("/ {}█", self.query), matches, true);
        }
        let title = if self.notice.is_empty() {
            "Starlex"
        } else {
            self.notice.trim()
        };
        footer::status(screen, title, &counts, false)
    }

    fn draw(
        &mut self,
        client: &Client,
        terminal: &mut Terminal,
        fonts: &Fonts,
        covers: &mut Covers,
        view: View,
    ) -> Result<Frame> {
        self.reveal(view.layout);
        let frame = self.with_shelf(|shelf| {
            covers.prioritize(client, &shelf.cover_ids(view.layout));
            shelf.paint(view.layout, fonts, covers)
        });
        let status = self.status(view.screen);
        let bar = self.shortcuts(view);
        terminal.page(
            view.screen,
            frame.canvas.as_raw(),
            frame.canvas.dimensions(),
            [&status, &bar.text(view.screen)],
        )?;
        Ok(frame)
    }
}

const fn step(index: usize, forward: bool) -> usize {
    if forward {
        index.saturating_add(1)
    } else {
        index.saturating_sub(1)
    }
}

fn reveal(start: usize, selected: usize, capacity: usize) -> usize {
    start.clamp(
        selected.saturating_add(1).saturating_sub(capacity),
        selected,
    )
}

#[derive(Clone, Copy)]
struct View {
    screen: Screen,
    layout: Layout,
    can_return: bool,
}

struct Input<'a> {
    stream: &'a mut EventStream,
    queued: Option<std::io::Result<Event>>,
}

impl Input<'_> {
    async fn next(&mut self) -> Option<std::io::Result<Event>> {
        match self.queued.take() {
            Some(event) => Some(event),
            None => self.stream.next().await,
        }
    }

    async fn batch(&mut self, state: &mut Home, view: &mut View, first: &Event) {
        if !batchable(first) {
            return;
        }
        for _ in 0..127 {
            let Poll::Ready(Some(event)) =
                poll_fn(|context| Poll::Ready(self.stream.poll_next_unpin(context))).await
            else {
                break;
            };
            let Ok(Event::Key(key)) = event else {
                self.queued = Some(event);
                break;
            };
            if !batchable(&Event::Key(key)) {
                self.queued = Some(Ok(Event::Key(key)));
                break;
            }
            if key.kind != KeyEventKind::Release {
                view.layout = Layout::new(view.screen, !state.filtered_sessions.is_empty());
                state.reveal(view.layout);
                state.motion_or_type(*view, key);
            }
        }
    }
}

fn batchable(event: &Event) -> bool {
    let &Event::Key(key) = event else {
        return false;
    };
    Motion::key(key.code, false).is_some()
        || key.code == KeyCode::Backspace
        || matches!(key.code, KeyCode::Char(character) if !matches!(character, 'q' | 'r' | 'x' | '/'))
            && !key
                .modifiers
                .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT)
}

fn handles_input(event: &Event) -> bool {
    match *event {
        Event::Key(key) => key.kind != KeyEventKind::Release,
        Event::Mouse(mouse) => matches!(
            mouse.kind,
            MouseEventKind::Up(MouseButton::Left)
                | MouseEventKind::ScrollUp
                | MouseEventKind::ScrollDown
                | MouseEventKind::ScrollLeft
                | MouseEventKind::ScrollRight
        ),
        Event::Resize(_, _) | Event::Paste(_) => true,
        Event::FocusGained | Event::FocusLost => false,
    }
}

async fn cover_frame(deadline: Option<Instant>) {
    if let Some(when) = deadline {
        sleep_until(when).await;
    } else {
        std::future::pending::<()>().await;
    }
}

pub(crate) async fn run(
    client: &Client,
    terminal: &mut Terminal,
    input: &mut EventStream,
    fonts: &Fonts,
    covers: &mut Covers,
    can_return: bool,
) -> Result<Destination> {
    let mut socket = client.subscribe(None).await.ok();
    let (books, sessions) = tokio::try_join!(client.books(None), client.sessions(None, false))?;
    let mut state = Home::new(books, sessions);
    if socket.is_none() {
        "  Live sessions disconnected · r reconnect".clone_into(&mut state.notice);
    }
    let screen = Screen::measure()?;
    let mut view = View {
        screen,
        layout: Layout::new(screen, !state.filtered_sessions.is_empty()),
        can_return,
    };
    let mut frame = state.draw(client, terminal, fonts, covers, view)?;
    let mut keys = Input {
        stream: input,
        queued: None,
    };
    let mut cover_deadline = None;
    loop {
        let repaint = tokio::select! {
            received = keys.next() => {
                let Some(raw) = received.transpose()? else { return Ok(Destination::Quit) };
                let event = state.shortcut_event(view, raw);
                if !handles_input(&event) {
                    continue;
                }
                if matches!(event, Event::Resize(_, _)) {
                    view.screen = Screen::measure()?;
                }
                if matches!(event, Event::Key(KeyEvent { code: KeyCode::Char('r'), .. })) && !state.editing && socket.is_none() {
                    socket = client.subscribe(None).await.ok();
                    if socket.is_some() {
                        state.notice.clear();
                    }
                }
                match state.event(client, &event, view, &frame).await {
                    Ok(Some(destination)) => {
                        covers.prioritize(client, &[]);
                        return Ok(destination);
                    }
                    Ok(None) => keys.batch(&mut state, &mut view, &event).await,
                    Err(error) => state.notice = format!("  {error}"),
                }
                true
            }
            received = client::receive(&mut socket) => {
                if let Ok(Some(update)) = received {
                    state.live(update)
                } else if received.is_err() || socket.is_none() {
                    socket = None;
                    "  Live sessions disconnected · r reconnect".clone_into(&mut state.notice);
                    true
                } else {
                    false
                }
            }
            changed = covers.ready() => {
                if changed && cover_deadline.is_none() {
                    cover_deadline = Instant::now().checked_add(Duration::from_millis(12));
                }
                false
            }
            () = cover_frame(cover_deadline) => true,
        };
        let loaded = covers.drain();
        if repaint {
            cover_deadline = None;
            view.layout = Layout::new(view.screen, !state.filtered_sessions.is_empty());
            frame = state.draw(client, terminal, fonts, covers, view)?;
        } else {
            if loaded && cover_deadline.is_none() {
                cover_deadline = Instant::now().checked_add(Duration::from_millis(12));
            }
            state.with_shelf(|shelf| covers.prioritize(client, &shelf.cover_ids(view.layout)));
        }
    }
}
