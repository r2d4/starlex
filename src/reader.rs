use std::{
    collections::BTreeSet,
    path::Path,
    sync::Arc,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use crossterm::event::{
    Event, EventStream, KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MouseButton, MouseEvent,
    MouseEventKind,
};
use futures_util::StreamExt;
use image::RgbaImage;
use num_traits::ToPrimitive;
use reqwest::Method;
use serde_json::json;
use starlex_api::{
    epub::{self, Block, BookDocument},
    wire::{
        ApiMeta, ApiSession, CreateMetaInput, SessionStatus, UpdateSessionInput,
        WebSocketServerFrame, WordId,
    },
};

use crate::{
    Result,
    client::{self, Client, Socket},
    covers::Covers,
    footer::{self, Shortcuts},
    home::{self, Destination},
    kitty::{Screen, Terminal},
    render::{Rasterizer, RenderedPage, WordRange, anchor},
    runtime::Config,
    search::{self, Search},
    shelf::Painter,
    toc::{self, Toc},
    typeset::{self, Fonts, Images, Item, Page},
};

struct Sync {
    client: Client,
    session: ApiSession,
    identity: String,
    socket: Option<Socket>,
}

impl Sync {
    fn new(client: &Client, session: ApiSession, socket: Socket) -> Result<Self> {
        let time = SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos();
        Ok(Self {
            client: client.clone(),
            session,
            identity: format!("terminal-{}-{time}", std::process::id()),
            socket: Some(socket),
        })
    }
}

pub(crate) async fn open(
    client: &Client,
    target: Option<&str>,
    start_home: bool,
    config: &Config,
) -> Result<()> {
    let fonts = Arc::new(Fonts::discover(
        config.font.as_deref(),
        &crate::runtime::home()?,
    )?);
    let destination = if start_home {
        Destination::Home
    } else if let Some(query) = target {
        Destination::Book(client.find_book(query).await?)
    } else {
        client
            .sessions(None, true)
            .await?
            .into_iter()
            .next()
            .map_or(Destination::Home, |session| {
                Destination::Session(Box::new(session))
            })
    };
    let mut terminal = Terminal::enter()?;
    let mut input = EventStream::new();
    Box::pin(interact(
        client,
        &fonts,
        &mut terminal,
        &mut input,
        None,
        destination,
    ))
    .await
}

async fn interact(
    client: &Client,
    fonts: &Arc<Fonts>,
    terminal: &mut Terminal,
    input: &mut EventStream,
    mut reader: Option<Reader>,
    mut destination: Destination,
) -> Result<()> {
    let mut covers = Covers::default();
    loop {
        let show_home = matches!(destination, Destination::Home);
        match destination {
            Destination::Quit => return Ok(()),
            Destination::Book(ref id) => {
                let session = client.open_session(id).await?;
                reader = Some(load(client, session, fonts).await?);
            }
            Destination::Session(session) => {
                let active = client.resume(*session).await?;
                reader = Some(load(client, active, fonts).await?);
            }
            Destination::Return | Destination::Home => {}
        }
        if !show_home
            && let Some(book) = reader.as_mut()
            && book.run(terminal, input).await? == Change::Quit
        {
            return Ok(());
        }
        destination = home::run(
            client,
            terminal,
            input,
            fonts,
            &mut covers,
            reader.is_some(),
        )
        .await?;
        if matches!(destination, Destination::Return)
            && let Some(book) = reader.as_mut()
            && !book.restore().await?
        {
            reader = None;
        }
    }
}

async fn load(client: &Client, session: ApiSession, fonts: &Arc<Fonts>) -> Result<Reader> {
    let id = &session.book_id;
    let socket = client.subscribe(Some(id.clone())).await?;
    let (book, highlights) =
        tokio::try_join!(client.book(id), client.meta(Some(id), Some("highlight")),)?;
    let mut images = Images::new();
    for member in image_paths(&book) {
        if let Ok(bytes) = client.image(&book.id, member).await
            && let Ok(image) = image::load_from_memory(&bytes)
        {
            images.insert(member.to_owned(), image.into_rgba8());
        }
    }
    let latest = client.session(Some(id), Some(&session.id)).await?;
    let sync = Sync::new(client, latest, socket)?;
    Reader::new(book, images, Arc::clone(fonts), highlights, Some(sync))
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
    let fonts = Arc::new(Fonts::discover(
        config.font.as_deref(),
        &crate::runtime::home()?,
    )?);
    let mut reader = Reader::new(book, images, Arc::clone(&fonts), Vec::new(), None)?;
    let mut terminal = Terminal::enter()?;
    let mut input = EventStream::new();
    if reader.run(&mut terminal, &mut input).await? == Change::Home {
        let (client, embedded) = Client::connect(config).await?;
        let result = Box::pin(interact(
            &client,
            &fonts,
            &mut terminal,
            &mut input,
            Some(reader),
            Destination::Home,
        ))
        .await;
        drop(embedded);
        return result;
    }
    Ok(())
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

pub(crate) fn page_for(pages: &[Page], position: WordId) -> usize {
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

struct Reader {
    book: BookDocument,
    images: Images,
    fonts: Arc<Fonts>,
    screen: Screen,
    pages: Vec<Page>,
    rasterizer: Rasterizer,
    rendered: Option<RenderedPage>,
    highlights: Vec<ApiMeta>,
    selection: Option<WordRange>,
    press: Option<(u16, u16, Option<WordId>)>,
    sync: Option<Sync>,
    index: usize,
    position: WordId,
    last_scroll: Option<Instant>,
    points: f32,
    toc: Option<Toc>,
    search: Option<Search>,
    search_highlight: Option<WordRange>,
    covers: Covers,
}

#[derive(PartialEq, Eq)]
enum Change {
    None,
    Paint,
    Footer,
    Page,
    Quit,
    Home,
}

impl Reader {
    fn new(
        book: BookDocument,
        images: Images,
        fonts: Arc<Fonts>,
        highlights: Vec<ApiMeta>,
        sync: Option<Sync>,
    ) -> Result<Self> {
        let screen = Screen::measure()?;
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
            toc: None,
            search: None,
            search_highlight: None,
            covers: Covers::default(),
        })
    }

    async fn restore(&mut self) -> Result<bool> {
        if let Some(sync) = self.sync.as_mut() {
            let book = &self.book.id;
            let socket = sync.client.subscribe(Some(book.clone())).await?;
            let (sessions, highlights) = tokio::try_join!(
                sync.client.sessions(Some(book), false),
                sync.client.meta(Some(book), Some("highlight")),
            )?;
            let Some(session) = sessions.into_iter().find(|row| row.id == sync.session.id) else {
                return Ok(false);
            };
            sync.session = session;
            sync.socket = Some(socket);
            self.position = sync.session.current;
            self.highlights = highlights;
        }
        let screen = Screen::measure()?;
        if self.screen == screen {
            self.index = page_for(&self.pages, self.position);
            self.rendered = None;
        } else {
            self.screen = screen;
            self.reflow();
        }
        Ok(true)
    }

    async fn run(&mut self, terminal: &mut Terminal, input: &mut EventStream) -> Result<Change> {
        self.draw(terminal)?;
        self.publish().await?;
        loop {
            let change = tokio::select! {
                frame = receive(&mut self.sync) => self.incoming(frame?),
                () = Search::ready(&mut self.search, &self.book) => self.first_match(),
                changed = self.covers.ready() => {
                    if changed && self.toc.is_some() { Change::Paint } else { Change::None }
                }
                received = input.next() => {
                    let Some(event) = received.transpose()? else { return Ok(Change::Quit) };
                    self.event(event).await?
                }
            };
            match change {
                Change::Quit | Change::Home => return Ok(change),
                Change::None => {}
                Change::Paint => self.draw(terminal)?,
                Change::Footer => self.draw_footer(terminal)?,
                Change::Page => {
                    self.draw(terminal)?;
                    self.publish().await?;
                }
            }
        }
    }

    fn draw(&mut self, terminal: &mut Terminal) -> Result<()> {
        let (status, bar) = self.footer();
        let actions = bar.text(self.screen);
        let lines = [status.as_str(), actions.as_str()];
        if let Some(toc) = self.toc.as_mut() {
            let canvas = toc.paint(
                &self.book,
                self.position,
                &self.pages,
                self.screen,
                &self.fonts,
                &self.covers,
            );
            terminal.page(self.screen, canvas.as_raw(), canvas.dimensions(), lines)?;
            return Ok(());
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
        let tint = image.tinted(&saved, self.selection.or(self.search_highlight));
        let (width, height) = image.size();
        if let Some(search) = self.search.as_mut().filter(|search| search.has_popup()) {
            let canvas = tint
                .or_else(|| RgbaImage::from_raw(width, height, image.rgba().to_vec()))
                .ok_or("Invalid page image dimensions")?;
            let mut painter = Painter::over(canvas, &self.fonts, &self.covers);
            search.paint(&mut painter, self.screen, &self.pages);
            let composite = painter.finish();
            return Ok(terminal.page(self.screen, composite.as_raw(), (width, height), lines)?);
        }
        let pixels = tint
            .as_ref()
            .map_or_else(|| image.rgba(), |canvas| canvas.as_raw().as_slice());
        Ok(terminal.page(self.screen, pixels, image.size(), lines)?)
    }

    fn draw_footer(&self, terminal: &mut Terminal) -> Result<()> {
        let (status, bar) = self.footer();
        Ok(terminal.footer(self.screen, [&status, &bar.text(self.screen)])?)
    }

    fn shortcuts(&self) -> Shortcuts {
        if self.toc.is_some() {
            return Toc::shortcuts();
        }
        if self.search.is_some() {
            return Search::shortcuts();
        }
        if self.selection.is_some() {
            return footer::shortcuts(&[
                ("[h] Save Highlight", KeyCode::Char('h')),
                ("[esc] Clear Selection", KeyCode::Esc),
            ]);
        }
        let mut bar = footer::shortcuts(&[
            ("[t] Table of Contents", KeyCode::Char('t')),
            ("[/] Search", KeyCode::Char('/')),
        ]);
        bar.add("[+/-] Zoom", &[KeyCode::Char('+'), KeyCode::Char('-')]);
        bar.add("[esc] Home", &[KeyCode::Esc]);
        bar.add("[q] Quit", &[KeyCode::Char('q')]);
        bar
    }

    fn footer(&self) -> (String, Shortcuts) {
        let (left, right) = if self.toc.is_some() {
            (
                format!("Table of Contents · {}", self.book.title),
                format!("{} chapters", self.book.chapters.len()),
            )
        } else if let Some(search) = self.search.as_ref() {
            search.status()
        } else {
            let chapter = self
                .pages
                .get(self.index)
                .and_then(|page| self.book.chapters.get(page.chapter))
                .map_or("", |chapter| chapter.title.as_str());
            let percent = progress(self.index, self.pages.len().saturating_sub(1)) * 100.0;
            (
                format!("{} · {chapter}", self.book.title),
                format!(
                    "Page {} / {} · {percent:.0}%",
                    self.index.saturating_add(1),
                    self.pages.len()
                ),
            )
        };
        (
            footer::status(self.screen, &left, &right, self.search.is_some()),
            self.shortcuts(),
        )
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
        self.search_highlight = None;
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
                let position_changed = self.position != session.current;
                self.position = session.current;
                let index = page_for(&self.pages, session.current);
                sync.session = session;
                if self.index != index {
                    self.index = index;
                    self.search_highlight = None;
                    self.selection = None;
                    self.rendered = None;
                    return Change::Paint;
                }
                if position_changed && self.toc.is_some() {
                    Change::Paint
                } else {
                    Change::None
                }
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

    fn home(&mut self) -> Change {
        if let Some(sync) = self.sync.as_mut() {
            sync.socket = None;
        }
        self.toc = None;
        self.search = None;
        self.search_highlight = None;
        self.selection = None;
        self.press = None;
        Change::Home
    }

    fn jump(&mut self, position: WordId) -> Change {
        self.selection = None;
        self.press = None;
        self.position = position;
        self.search_highlight = None;
        let index = page_for(&self.pages, position);
        if self.index != index {
            self.index = index;
            self.rendered = None;
        }
        Change::Page
    }

    fn first_match(&mut self) -> Change {
        if let Some(search) = self.search.as_mut() {
            search.first(self.position);
        }
        Change::Paint
    }

    fn search_input(&mut self, action: search::Input) -> Change {
        let Some(search) = self.search.as_mut() else {
            return Change::None;
        };
        match action {
            search::Input::None => Change::None,
            search::Input::Close => {
                self.search = None;
                Change::Paint
            }
            search::Input::Edit => {
                search.edit(&self.book, self.sync.as_ref().map(|sync| &sync.client));
                Change::Paint
            }
            search::Input::Step(forward) => {
                search.step(forward);
                Change::Paint
            }
            search::Input::Jump(index) => {
                let Some(range) = search.range(index) else {
                    return Change::None;
                };
                self.search = None;
                let change = self.jump(range.0);
                self.search_highlight = Some(range);
                change
            }
        }
    }

    fn toc_input(&mut self, action: toc::Input) -> Change {
        match action {
            toc::Input::None => Change::None,
            toc::Input::Move(index) => {
                if let Some(toc) = self.toc.as_mut() {
                    toc.select(index);
                }
                Change::Paint
            }
            toc::Input::Jump(position) => {
                self.toc = None;
                self.jump(position)
            }
            toc::Input::Close => {
                self.toc = None;
                Change::Paint
            }
            toc::Input::Home => self.home(),
            toc::Input::Quit => Change::Quit,
        }
    }

    async fn event(&mut self, received: Event) -> Result<Change> {
        let event = if let Event::Mouse(mouse) = received
            && let Some(code) = self.shortcuts().hit(self.screen, mouse)
        {
            self.press = None;
            Event::Key(KeyEvent::new(code, KeyModifiers::NONE))
        } else {
            received
        };
        if let Event::Resize(_, _) = event {
            let screen = Screen::measure()?;
            if self.screen == screen {
                return Ok(Change::None);
            }
            self.screen = screen;
            self.reflow();
            return Ok(if self.toc.is_some() || self.search.is_some() {
                Change::Paint
            } else {
                Change::Page
            });
        }
        if let Event::Key(key) = event
            && key.kind != KeyEventKind::Release
            && key.code == KeyCode::Char('c')
            && key.modifiers.contains(KeyModifiers::CONTROL)
        {
            return Ok(Change::Quit);
        }
        if let Some(search) = self.search.as_mut() {
            let action = search.input(&event, self.screen);
            return Ok(self.search_input(action));
        }
        if let Some(toc) = self.toc.as_ref() {
            let action = toc.input(&event, &self.book, self.screen);
            return Ok(self.toc_input(action));
        }
        match event {
            Event::Key(key) if key.kind != KeyEventKind::Release => self.key(key.code).await,
            Event::Mouse(mouse) => Ok(self.mouse(mouse)),
            Event::Resize(_, _)
            | Event::Key(_)
            | Event::FocusGained
            | Event::FocusLost
            | Event::Paste(_) => Ok(Change::None),
        }
    }

    async fn key(&mut self, code: KeyCode) -> Result<Change> {
        Ok(match code {
            KeyCode::Esc if self.selection.take().is_some() => {
                self.press = None;
                Change::Page
            }
            KeyCode::Esc | KeyCode::Char('H' | 'l') => self.home(),
            KeyCode::Char('q') => Change::Quit,
            KeyCode::Char('t') => {
                self.toc = Some(Toc::new(&self.book, self.position));
                self.press = None;
                if let Some(sync) = self.sync.as_ref() {
                    self.covers
                        .prioritize(&sync.client, &[(&self.book.id, true)]);
                }
                Change::Paint
            }
            KeyCode::Char('/') => {
                self.search = Some(Search::default());
                self.press = None;
                Change::Footer
            }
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

    fn mouse(&mut self, mouse: MouseEvent) -> Change {
        match mouse.kind {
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
            MouseEventKind::Up(MouseButton::Left) => self.release(mouse),
            MouseEventKind::Down(_)
            | MouseEventKind::Up(_)
            | MouseEventKind::Drag(_)
            | MouseEventKind::Moved => Change::None,
        }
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

    fn release(&mut self, mouse: MouseEvent) -> Change {
        let Some((col, row, word)) = self.press.take() else {
            return Change::None;
        };
        if row >= self.screen.page_rows() || mouse.row >= self.screen.page_rows() {
            return Change::None;
        }
        if col != mouse.column || row != mouse.row {
            if let Some(start) = word
                && let Some(end) = self.hit(mouse, 32.0)
            {
                self.selection = Some(ordered(start, end));
                return Change::Page;
            }
            return if col.abs_diff(mouse.column) >= 4 {
                self.turn(col > mouse.column)
            } else {
                Change::None
            };
        }
        if self.selection.take().is_some() {
            return Change::Page;
        }
        let x = u32::from(col);
        let columns = u32::from(self.screen.columns());
        if word.is_none() && x.saturating_mul(4) < columns {
            self.turn(false)
        } else if word.is_none() && x.saturating_mul(4) >= columns.saturating_mul(3) {
            self.turn(true)
        } else if let Some(start) = word {
            self.selection = Some((start, start));
            Change::Page
        } else {
            Change::None
        }
    }
}

async fn receive(sync: &mut Option<Sync>) -> Result<Option<WebSocketServerFrame>> {
    match sync.as_mut() {
        Some(connection) => client::receive(&mut connection.socket).await,
        None => std::future::pending().await,
    }
}
