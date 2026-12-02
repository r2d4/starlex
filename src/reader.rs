use std::{
    collections::BTreeSet,
    path::Path,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use crossterm::event::{
    Event, EventStream, KeyCode, KeyEventKind, KeyModifiers, MouseButton, MouseEvent,
    MouseEventKind,
};
use futures_util::{SinkExt, StreamExt, future};
use num_traits::ToPrimitive;
use reqwest::Method;
use serde_json::json;
use starlex_api::{
    epub::{self, Block, BookDocument},
    wire::{
        ApiMeta, ApiSession, BookSummary, CreateMetaInput, SessionStatus, UpdateSessionInput,
        WebSocketClientFrame, WebSocketServerFrame, WordId,
    },
};
use tokio_tungstenite::tungstenite::Message;

use crate::{
    Result,
    client::{Client, Socket},
    kitty::{Screen, Terminal},
    render::{Rasterizer, RenderedPage, WordRange, anchor},
    runtime::{Config, home},
    typeset::{self, Fonts, Images, Item, Page},
};

struct Sync<'a> {
    client: &'a Client,
    session: ApiSession,
    identity: String,
    socket: Option<Socket>,
}

impl<'a> Sync<'a> {
    async fn new(client: &'a Client, book: &str) -> Result<Self> {
        let mut socket = client.socket().await?;
        let subscription = WebSocketClientFrame::Subscribe {
            book_id: Some(book.to_owned()),
        };
        socket
            .send(Message::Text(serde_json::to_string(&subscription)?.into()))
            .await?;
        let session = client.open_session(book).await?;
        let time = SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos();
        Ok(Self {
            client,
            session,
            identity: format!("terminal-{}-{time}", std::process::id()),
            socket: Some(socket),
        })
    }

    async fn next(&mut self) -> Result<Option<WebSocketServerFrame>> {
        let Some(socket) = self.socket.as_mut() else {
            return future::pending().await;
        };
        match socket.next().await.transpose()? {
            Some(Message::Text(text)) => Ok(Some(serde_json::from_str(&text)?)),
            None | Some(Message::Close(_)) => {
                self.socket = None;
                Err("Live connection to Starlex closed".into())
            }
            Some(Message::Ping(_)) => {
                socket.flush().await?;
                Ok(None)
            }
            Some(Message::Pong(_) | Message::Binary(_) | Message::Frame(_)) => Ok(None),
        }
    }
}

pub(crate) async fn open(client: &Client, target: Option<&str>, config: &Config) -> Result<()> {
    let mut terminal = Terminal::enter()?;
    let mut input = EventStream::new();
    let id = if let Some(query) = target {
        client.find_book(query).await?
    } else if let Some(session) = client.sessions(None, true).await?.into_iter().next() {
        session.book_id
    } else {
        let books = client.books(None).await?;
        let Some(id) = pick(&mut terminal, &mut input, &books).await? else {
            return Ok(());
        };
        id
    };
    let book = client.book(&id).await?;
    let mut images = Images::new();
    for member in image_paths(&book) {
        if let Ok(bytes) = client.image(&id, member).await
            && let Ok(image) = image::load_from_memory(&bytes)
        {
            images.insert(member.to_owned(), image.into_rgba8());
        }
    }
    let sync = Sync::new(client, &id).await?;
    let highlights = client.meta(Some(&id), Some("highlight")).await?;
    let mut reader = Reader::new(book, images, config, highlights, Some(sync))?;
    reader.run(&mut terminal, &mut input).await
}

pub(crate) async fn local(input_path: &Path, config: &Config) -> Result<()> {
    let path = fs_err::canonicalize(input_path)?;
    let (id, _) = starlex_api::library::identity(&path, &config.server.books_dir)?;
    let book = epub::parse_epub(&id, &path)?;
    let mut images = Images::new();
    for member in image_paths(&book) {
        if let Ok((bytes, _)) = epub::extract_image(&path, member)
            && let Ok(image) = image::load_from_memory(&bytes)
        {
            images.insert(member.to_owned(), image.into_rgba8());
        }
    }
    let mut reader = Reader::new(book, images, config, Vec::new(), None)?;
    let mut terminal = Terminal::enter()?;
    reader.run(&mut terminal, &mut EventStream::new()).await
}

fn image_paths(book: &BookDocument) -> BTreeSet<&str> {
    book.chapters
        .iter()
        .flat_map(|chapter| &chapter.blocks)
        .filter_map(|block| match *block {
            Block::Image { ref path, .. } => Some(path.as_str()),
            Block::Heading { .. }
            | Block::Paragraph { .. }
            | Block::Blockquote { .. }
            | Block::Rule => None,
        })
        .collect()
}

fn quit(key: KeyCode, modifiers: KeyModifiers) -> bool {
    key == KeyCode::Char('q')
        || (key == KeyCode::Char('c') && modifiers.contains(KeyModifiers::CONTROL))
}

async fn pick(
    terminal: &mut Terminal,
    input: &mut EventStream,
    books: &[BookSummary],
) -> Result<Option<String>> {
    if books.is_empty() {
        return Err(
            "No EPUBs in the Starlex library. Set --books-dir or open an EPUB file.".into(),
        );
    }
    let mut index = 0_usize;
    loop {
        let screen = Screen::measure()?;
        let count = usize::from(screen.rows().saturating_sub(2).max(1));
        let start = index.saturating_sub(index.checked_rem(count).unwrap_or_default());
        let mut labels =
            vec!["Starlex library  •  ↑/↓ select  •  Enter open  •  Q quit".to_owned()];
        labels.extend(
            books
                .iter()
                .enumerate()
                .skip(start)
                .take(count)
                .map(|(item, book)| {
                    let cursor = if item == index { "›" } else { " " };
                    format!("{cursor} {} — {}", book.title, book.author)
                }),
        );
        terminal.menu(screen, &labels)?;
        match input.next().await.transpose()? {
            Some(Event::Key(key)) if key.kind != KeyEventKind::Release => match key.code {
                code if quit(code, key.modifiers) || code == KeyCode::Esc => return Ok(None),
                KeyCode::Up => index = index.saturating_sub(1),
                KeyCode::Down => index = index.saturating_add(1).min(books.len().saturating_sub(1)),
                KeyCode::Enter => return Ok(books.get(index).map(|book| book.id.clone())),
                KeyCode::Backspace
                | KeyCode::Home
                | KeyCode::End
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
                | KeyCode::Modifier(_)
                | KeyCode::Esc
                | KeyCode::Left
                | KeyCode::Right
                | KeyCode::PageUp
                | KeyCode::PageDown => {}
            },
            Some(Event::Mouse(mouse)) => match mouse.kind {
                MouseEventKind::Up(MouseButton::Left)
                    if mouse.row > 0 && usize::from(mouse.row) <= count =>
                {
                    let item = start.saturating_add(usize::from(mouse.row.saturating_sub(1)));
                    if let Some(book) = books.get(item) {
                        return Ok(Some(book.id.clone()));
                    }
                }
                MouseEventKind::ScrollUp => index = index.saturating_sub(1),
                MouseEventKind::ScrollDown => {
                    index = index.saturating_add(1).min(books.len().saturating_sub(1));
                }
                MouseEventKind::Down(_)
                | MouseEventKind::Up(_)
                | MouseEventKind::Drag(_)
                | MouseEventKind::Moved
                | MouseEventKind::ScrollLeft
                | MouseEventKind::ScrollRight => {}
            },
            None => return Ok(None),
            Some(
                Event::FocusGained
                | Event::FocusLost
                | Event::Paste(_)
                | Event::Resize(_, _)
                | Event::Key(_),
            ) => {}
        }
    }
}

pub(crate) fn progress(index: usize, total: usize) -> f64 {
    index.to_f64().unwrap_or_default() / total.max(1).to_f64().unwrap_or(f64::MAX)
}

fn page_position(page: &Page) -> WordId {
    let block = i64::try_from(page.block).unwrap_or(i64::MAX);
    page.items
        .iter()
        .find_map(|item| match *item {
            Item::Word(ref word) => (word.id.block == block).then_some(word.id),
            Item::Image { .. } | Item::Label(_) | Item::Rule { .. } => None,
        })
        .unwrap_or_else(|| WordId {
            chapter: i64::try_from(page.chapter).unwrap_or(i64::MAX),
            block,
            word: 0,
        })
}

fn page_for(pages: &[Page], position: WordId) -> usize {
    pages
        .iter()
        .enumerate()
        .take_while(|&(_, page)| anchor(page_position(page)) <= anchor(position))
        .last()
        .map_or(0, |(index, _)| index)
}

fn ordered(from: WordId, to: WordId) -> WordRange {
    if anchor(from) <= anchor(to) {
        (from, to)
    } else {
        (to, from)
    }
}

struct Reader<'a> {
    book: BookDocument,
    images: Images,
    fonts: Fonts,
    screen: Screen,
    pages: Vec<Page>,
    rasterizer: Rasterizer,
    rendered: Option<RenderedPage>,
    highlights: Vec<ApiMeta>,
    selection: Option<WordRange>,
    press: Option<(u16, u16, Option<WordId>)>,
    sync: Option<Sync<'a>>,
    index: usize,
    position: WordId,
    last_scroll: Option<Instant>,
    points: f32,
    menu: bool,
}

#[derive(PartialEq, Eq)]
enum Change {
    None,
    Paint,
    Page,
    Quit,
}

impl<'a> Reader<'a> {
    fn new(
        book: BookDocument,
        images: Images,
        config: &Config,
        highlights: Vec<ApiMeta>,
        sync: Option<Sync<'a>>,
    ) -> Result<Self> {
        let screen = Screen::measure()?;
        let fonts = Fonts::discover(config.font.as_deref(), &home()?)?;
        let points = 16.0;
        let pages = typeset::paginate(&book, &fonts, &images, screen.geometry(), points);
        if pages.is_empty() {
            return Err("The book contains no chapters".into());
        }
        let position = sync.as_ref().map_or_else(
            || {
                pages.first().map_or(
                    WordId {
                        chapter: 0,
                        block: 0,
                        word: 0,
                    },
                    page_position,
                )
            },
            |remote| remote.session.current,
        );
        let index = page_for(&pages, position);
        Ok(Self {
            book,
            images,
            fonts,
            screen,
            pages,
            rasterizer: Rasterizer::default(),
            rendered: None,
            highlights,
            selection: None,
            press: None,
            sync,
            index,
            position,
            last_scroll: None,
            points,
            menu: false,
        })
    }

    async fn run(&mut self, terminal: &mut Terminal, input: &mut EventStream) -> Result<()> {
        self.draw(terminal)?;
        self.publish().await?;
        loop {
            let change = tokio::select! {
                frame = receive(&mut self.sync) => self.incoming(frame?),
                received = input.next() => {
                    let Some(event) = received.transpose()? else { break };
                    self.event(event).await?
                }
            };
            match change {
                Change::Quit => break,
                Change::None => {}
                Change::Paint => self.draw(terminal)?,
                Change::Page => {
                    self.draw(terminal)?;
                    self.publish().await?;
                }
            }
        }
        if let Some(sync) = self.sync.as_mut()
            && let Some(socket) = sync.socket.as_mut()
        {
            socket.close(None).await?;
        }
        Ok(())
    }

    fn draw(&mut self, terminal: &mut Terminal) -> Result<()> {
        if self.menu {
            return Ok(terminal.menu(
                self.screen,
                &[
                    self.book.title.clone(),
                    "←/→, space or swipe · Turn page".to_owned(),
                    "+/− or pinch/ctrl-scroll · Zoom".to_owned(),
                    "Drag to select · H or tap second footer line to save".to_owned(),
                    "Tap margins · Turn page".to_owned(),
                    "Esc · Resume reading    Q · Quit".to_owned(),
                ],
            )?);
        }
        let page = self.pages.get(self.index).ok_or("Page is out of range")?;
        let image = self.rendered.get_or_insert_with(|| {
            self.rasterizer
                .page(page, self.screen.geometry(), &self.fonts, &self.images)
        });
        let saved: Vec<_> = self
            .highlights
            .iter()
            .filter_map(|meta| {
                meta.start
                    .zip(meta.end)
                    .map(|(start, end)| ordered(start, end))
            })
            .collect();
        let tint = image.tinted(&saved, self.selection);
        let pixels = tint
            .as_ref()
            .map_or_else(|| image.rgba(), |canvas| canvas.as_raw().as_slice());
        let footer = format!(
            "{}  •  {} / {}",
            self.book.title,
            self.index.saturating_add(1),
            self.pages.len()
        );
        let actions = if self.selection.is_some() {
            "H · Save highlight     Esc · Clear selection"
        } else {
            "←/→ · Page     +/− · Zoom     M · Controls     Q · Quit"
        };
        Ok(terminal.page(self.screen, pixels, image.size(), [&footer, actions])?)
    }

    async fn publish(&mut self) -> Result<()> {
        let (Some(sync), Some(page), Some(rendered)) = (
            self.sync.as_mut(),
            self.pages.get(self.index),
            self.rendered.as_ref(),
        ) else {
            return Ok(());
        };
        let position = self.position;
        let title = self
            .book
            .chapters
            .get(page.chapter)
            .map(|chapter| chapter.title.clone());
        let update = UpdateSessionInput {
            client_id: Some(sync.identity.clone()),
            status: Some(SessionStatus::Active),
            chapter: Some(position.chapter),
            block: Some(position.block),
            word: Some(position.word),
            chapter_title: title,
            progress: Some(progress(self.index, self.pages.len().saturating_sub(1))),
            visible_text: Some(rendered.text(None)),
            selected_text: Some(
                self.selection
                    .map_or_else(String::new, |range| rendered.text(Some(range))),
            ),
            ..UpdateSessionInput::default()
        };
        sync.session = sync.client.update(&sync.session.id, &update).await?;
        Ok(())
    }

    fn reflow(&mut self) {
        self.pages = typeset::paginate(
            &self.book,
            &self.fonts,
            &self.images,
            self.screen.geometry(),
            self.points,
        );
        self.index = page_for(&self.pages, self.position);
        self.rendered = None;
        self.press = None;
    }

    fn turn(&mut self, forward: bool) -> Change {
        let index = if forward {
            self.index
                .saturating_add(1)
                .min(self.pages.len().saturating_sub(1))
        } else {
            self.index.saturating_sub(1)
        };
        if index == self.index {
            return Change::None;
        }
        self.index = index;
        if let Some(page) = self.pages.get(index) {
            self.position = page_position(page);
        }
        self.rendered = None;
        self.selection = None;
        self.press = None;
        Change::Page
    }

    fn zoom(&mut self, forward: bool) -> Change {
        self.points = (self.points + if forward { 1.0 } else { -1.0 }).clamp(8.0, 48.0);
        self.reflow();
        Change::Page
    }

    async fn save(&mut self) -> Result<Change> {
        let Some((start, end)) = self.selection.take() else {
            return Ok(Change::None);
        };
        let text = self
            .rendered
            .as_ref()
            .map_or_else(String::new, |image| image.text(Some((start, end))));
        if let Some(sync) = self.sync.as_ref() {
            let row = sync
                .client
                .write(
                    Method::POST,
                    &["meta"],
                    &CreateMetaInput {
                        book_id: self.book.id.clone(),
                        kind: "highlight".to_owned(),
                        start: Some(start),
                        end: Some(end),
                        data: json!({ "text": text }),
                    },
                )
                .await?;
            self.add_highlight(row);
        } else {
            self.highlights.push(ApiMeta {
                id: String::new(),
                book_id: self.book.id.clone(),
                kind: "highlight".to_owned(),
                start: Some(start),
                end: Some(end),
                data: json!({ "text": text }),
                created_at: String::new(),
                updated_at: String::new(),
            });
        }
        Ok(Change::Page)
    }

    fn add_highlight(&mut self, meta: ApiMeta) {
        self.highlights.retain(|previous| previous.id != meta.id);
        if meta.kind == "highlight" {
            self.highlights.push(meta);
        }
    }

    fn incoming(&mut self, frame: Option<WebSocketServerFrame>) -> Change {
        match frame {
            Some(WebSocketServerFrame::SessionUpdated { session, client_id }) => {
                let Some(sync) = self.sync.as_mut() else {
                    return Change::None;
                };
                if sync.session.id != session.id
                    || client_id.as_ref() == Some(&sync.identity)
                    || session.updated_at < sync.session.updated_at
                {
                    return Change::None;
                }
                self.position = session.current;
                let index = page_for(&self.pages, session.current);
                sync.session = session;
                if self.index != index {
                    self.index = index;
                    self.selection = None;
                    self.rendered = None;
                    return Change::Paint;
                }
                Change::None
            }
            Some(WebSocketServerFrame::SessionDeleted { id })
                if self.sync.as_ref().is_some_and(|sync| sync.session.id == id) =>
            {
                Change::Quit
            }
            Some(WebSocketServerFrame::MetaUpdated { meta }) if meta.book_id == self.book.id => {
                self.add_highlight(meta);
                Change::Paint
            }
            Some(WebSocketServerFrame::MetaDeleted { id }) => {
                self.highlights.retain(|meta| meta.id != id);
                Change::Paint
            }
            None
            | Some(
                WebSocketServerFrame::SessionDeleted { .. }
                | WebSocketServerFrame::MetaUpdated { .. }
                | WebSocketServerFrame::Pong
                | WebSocketServerFrame::Subscribed { .. },
            ) => Change::None,
        }
    }

    async fn event(&mut self, event: Event) -> Result<Change> {
        Ok(match event {
            Event::Key(key) if key.kind != KeyEventKind::Release => {
                if quit(key.code, key.modifiers) {
                    return Ok(Change::Quit);
                }
                match key.code {
                    KeyCode::Esc | KeyCode::Char('m') => {
                        if self.selection.take().is_some() {
                            Change::Page
                        } else {
                            self.menu = !self.menu;
                            Change::Paint
                        }
                    }
                    _ if self.menu => Change::None,
                    KeyCode::Left | KeyCode::Up | KeyCode::PageUp => self.turn(false),
                    KeyCode::Right | KeyCode::Down | KeyCode::PageDown | KeyCode::Char(' ') => {
                        self.turn(true)
                    }
                    KeyCode::Char('+' | '=') => self.zoom(true),
                    KeyCode::Char('-') => self.zoom(false),
                    KeyCode::Char('h') => self.save().await?,
                    KeyCode::Backspace
                    | KeyCode::Home
                    | KeyCode::End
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
                    | KeyCode::Modifier(_)
                    | KeyCode::Enter => Change::None,
                }
            }
            Event::Mouse(mouse) => return self.mouse(mouse).await,
            Event::Resize(_, _) => {
                let screen = Screen::measure()?;
                if self.screen == screen {
                    Change::None
                } else {
                    self.screen = screen;
                    self.reflow();
                    Change::Page
                }
            }
            Event::Key(_) | Event::FocusGained | Event::FocusLost | Event::Paste(_) => Change::None,
        })
    }

    fn hit(&self, mouse: MouseEvent, radius: f32) -> Option<WordId> {
        if mouse.row >= self.screen.page_rows() {
            return None;
        }
        let (x, y) = self.screen.pointer(mouse.column, mouse.row);
        self.rendered
            .as_ref()?
            .hit(x, y, radius * self.screen.geometry().scale)
    }

    async fn mouse(&mut self, mouse: MouseEvent) -> Result<Change> {
        if self.menu {
            if mouse.kind == MouseEventKind::Up(MouseButton::Left) {
                self.menu = false;
                return Ok(Change::Paint);
            }
            return Ok(Change::None);
        }
        Ok(match mouse.kind {
            MouseEventKind::ScrollUp
            | MouseEventKind::ScrollDown
            | MouseEventKind::ScrollLeft
            | MouseEventKind::ScrollRight => {
                let down = matches!(
                    mouse.kind,
                    MouseEventKind::ScrollDown | MouseEventKind::ScrollRight
                );
                self.scroll(down, mouse.modifiers.contains(KeyModifiers::CONTROL))
            }
            MouseEventKind::Down(MouseButton::Left) => {
                self.press = Some((mouse.column, mouse.row, self.hit(mouse, 8.0)));
                Change::None
            }
            MouseEventKind::Drag(MouseButton::Left) => {
                if let Some((_, _, Some(start))) = self.press
                    && let Some(end) = self.hit(mouse, 32.0)
                {
                    let range = Some(ordered(start, end));
                    if range == self.selection {
                        Change::None
                    } else {
                        self.selection = range;
                        Change::Paint
                    }
                } else {
                    Change::None
                }
            }
            MouseEventKind::Up(MouseButton::Left) => return self.release(mouse).await,
            MouseEventKind::Down(_)
            | MouseEventKind::Up(_)
            | MouseEventKind::Drag(_)
            | MouseEventKind::Moved => Change::None,
        })
    }

    fn scroll(&mut self, down: bool, zoom: bool) -> Change {
        self.press = None;
        if zoom {
            return self.zoom(!down);
        }
        let now = Instant::now();
        if self
            .last_scroll
            .replace(now)
            .is_some_and(|then| now.duration_since(then) < Duration::from_millis(180))
        {
            Change::None
        } else {
            self.turn(down)
        }
    }

    async fn release(&mut self, mouse: MouseEvent) -> Result<Change> {
        let Some((col, row, word)) = self.press.take() else {
            return Ok(Change::None);
        };
        if row >= self.screen.page_rows() && mouse.row == row {
            if self.selection.is_some() {
                return self.save().await;
            }
            self.menu = true;
            return Ok(Change::Paint);
        }
        if col != mouse.column || row != mouse.row {
            if let Some(start) = word
                && let Some(end) = self.hit(mouse, 32.0)
            {
                self.selection = Some(ordered(start, end));
                return Ok(Change::Page);
            }
            return Ok(if col.abs_diff(mouse.column) >= 4 {
                self.turn(col > mouse.column)
            } else {
                Change::None
            });
        }
        if self.selection.take().is_some() {
            return Ok(Change::Page);
        }
        let x = u32::from(col);
        let columns = u32::from(self.screen.columns());
        Ok(if word.is_none() && x.saturating_mul(4) < columns {
            self.turn(false)
        } else if word.is_none() && x.saturating_mul(4) >= columns.saturating_mul(3) {
            self.turn(true)
        } else if let Some(start) = word {
            self.selection = Some((start, start));
            Change::Page
        } else {
            Change::None
        })
    }
}

async fn receive(sync: &mut Option<Sync<'_>>) -> Result<Option<WebSocketServerFrame>> {
    match sync.as_mut() {
        Some(connection) => connection.next().await,
        None => future::pending().await,
    }
}
