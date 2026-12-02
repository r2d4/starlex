use std::{net::SocketAddr, path::Path};

use clap::{Args, Parser, Subcommand};
use reqwest::Method;
use serde_json::{Value, json};
use starlex_api::{
    epub::{self, Block, Chapter, SearchHit, TocEntry},
    wire::{ApiMeta, CreateMetaInput, SessionStatus, UpdateMetaInput, UpdateSessionInput, WordId},
};

use crate::{
    Result,
    client::{Client, checked},
    json, output, reader,
    runtime::{Config, Overrides},
    skill,
};

#[derive(Parser)]
#[command(
    version,
    about,
    subcommand_precedence_over_arg = true,
    disable_help_subcommand = true
)]
pub(crate) struct Cli {
    #[command(flatten)]
    config: Overrides,
    #[command(subcommand)]
    command: Option<Command>,
    target: Option<String>,
}

#[derive(Subcommand)]
enum Command {
    #[command(about = "Open an EPUB or resume reading")]
    Open {
        #[arg(long, conflicts_with = "target")]
        home: bool,
        target: Option<String>,
    },
    #[command(about = "Run a headless Starlex server")]
    Serve {
        #[arg(long)]
        bind: Option<SocketAddr>,
    },
    #[command(about = "List books and active sessions")]
    Ls {
        query: Option<String>,
        #[arg(long)]
        json: bool,
    },
    #[command(about = "Read a passage, chapter, table of contents, or search results")]
    Read(Read),
    #[command(about = "Move a reading session to a new location")]
    Go(Go),
    #[command(about = "Manage anchored metadata")]
    Meta(Meta),
    #[command(about = "Manage the Starlex agent skill")]
    Skill {
        #[command(subcommand)]
        action: skill::Action,
    },
    #[command(name = "__internal", hide = true)]
    Internal {
        #[command(subcommand)]
        action: Internal,
    },
}

#[derive(Subcommand)]
enum Internal {
    Skill,
}

#[derive(Args)]
struct Read {
    book: Option<String>,
    #[arg(long, conflicts_with_all = ["toc", "query"])]
    chapter: Option<usize>,
    #[arg(long, conflicts_with = "json")]
    md: bool,
    #[arg(long, conflicts_with = "query")]
    toc: bool,
    #[arg(short = 'q', long)]
    query: Option<String>,
    #[arg(long, requires = "query")]
    limit: Option<usize>,
    #[arg(long)]
    json: bool,
}

#[derive(Args)]
struct Go {
    location: String,
    #[arg(long)]
    book: Option<String>,
    #[arg(long)]
    session: Option<String>,
    #[arg(long)]
    json: bool,
}

#[derive(Args)]
struct Meta {
    #[command(subcommand)]
    action: Option<MetaAction>,
    #[arg(long, global = true)]
    json: bool,
}

#[derive(Subcommand)]
enum MetaAction {
    List {
        #[arg(long)]
        book: Option<String>,
        #[arg(long)]
        kind: Option<String>,
    },
    Add {
        #[arg(long)]
        book: Option<String>,
        #[arg(long, default_value = "highlight")]
        kind: String,
        #[command(flatten)]
        payload: MetaPayload,
    },
    Edit {
        id: String,
        #[command(flatten)]
        payload: MetaPayload,
    },
    Rm {
        id: String,
    },
}

#[derive(Args)]
struct MetaPayload {
    #[arg(long, value_parser = parse_word)]
    start: Option<WordId>,
    #[arg(long, value_parser = parse_word)]
    end: Option<WordId>,
    #[arg(long, conflicts_with_all = ["text", "note"])]
    data: Option<String>,
    #[arg(long)]
    text: Option<String>,
    #[arg(long)]
    note: Option<String>,
}

impl Cli {
    pub(crate) async fn run(self) -> Result<()> {
        let command = self.command.unwrap_or(Command::Open {
            target: self.target,
            home: false,
        });
        match command {
            Command::Skill { action } => skill::run(&action),
            Command::Internal {
                action: Internal::Skill,
            } => skill::show(),
            Command::Serve { bind } => {
                let mut config = Config::load(self.config)?.server;
                config.bind = bind.unwrap_or(config.bind);
                serve(config).await
            }
            Command::Open { target, home } => {
                let config = Config::load(self.config)?;
                if let Some(path) = target.as_deref().map(Path::new).filter(|path| {
                    path.extension()
                        .is_some_and(|ext| ext.eq_ignore_ascii_case("epub"))
                        && (path.components().count() > 1
                            || fs_err::metadata(path).is_ok_and(|info| info.is_file()))
                }) {
                    return reader::local(path, &config).await;
                }
                let (client, embedded) = Client::connect(&config).await?;
                let result = reader::open(&client, target.as_deref(), home, &config).await;
                drop(embedded);
                result
            }
            Command::Ls { .. } | Command::Read(_) | Command::Go(_) | Command::Meta(_) => {
                let config = Config::load(self.config)?;
                let (client, embedded) = Client::connect(&config).await?;
                let result = data_command(command, &client).await;
                drop(embedded);
                result
            }
        }
    }
}

async fn serve(config: starlex_api::ServerConfig) -> Result<()> {
    let db_path = config.db_path.clone();
    starlex_api::serve(config).await.map_err(|error| {
        format!("Server startup or operation failed for {}. Prepare the server database with the Starlex data repository's mise run migrate task. {error}", db_path.display()).into()
    })
}

async fn data_command(command: Command, client: &Client) -> Result<()> {
    match command {
        Command::Ls { query, json } => list(client, query.as_deref(), json).await,
        Command::Read(args) => args.run(client).await,
        Command::Go(args) => args.run(client).await,
        Command::Meta(args) => args.run(client).await,
        Command::Open { .. }
        | Command::Serve { .. }
        | Command::Skill { .. }
        | Command::Internal { .. } => Err("Expected a data command".into()),
    }
}

async fn list(client: &Client, query: Option<&str>, structured: bool) -> Result<()> {
    let (books, mut sessions) = tokio::try_join!(client.books(query), client.sessions(None, true))?;
    if query.is_some() {
        sessions.retain(|session| books.iter().any(|book| book.id == session.book_id));
    }
    if structured {
        return json(&json!({ "books": books, "sessions": sessions }));
    }
    for book in books {
        output(&format!("{}\t{} — {}", book.id, book.title, book.author))?;
    }
    for session in sessions {
        output(&format!(
            "{}\t{}\t{}",
            session.id,
            session.book_id,
            location(session.current)
        ))?;
    }
    Ok(())
}

async fn book_id(client: &Client, target: Option<&str>) -> Result<String> {
    match target {
        Some(book) => client.find_book(book).await,
        None => Ok(client.session(None, None).await?.book_id),
    }
}

impl Read {
    async fn run(&self, client: &Client) -> Result<()> {
        if self.book.is_none() && self.chapter.is_none() && self.query.is_none() && !self.toc {
            let session = client.session(None, None).await?;
            if self.json {
                return json(&session);
            }
            let index = usize::try_from(session.current.chapter)?;
            if self.md {
                return self.chapter(client, &session.book_id, index).await;
            }
            if let Some(text) = session.selected_text.or(session.visible_text) {
                return output(&text);
            }
            let chapter: Chapter = client
                .get(&["books", &session.book_id], &[("chapter", index)])
                .await?;
            let block = usize::try_from(session.current.block)?;
            let text = chapter
                .blocks
                .get(block)
                .map_or_else(String::new, block_text);
            return output(&text);
        }
        let id = book_id(client, self.book.as_deref()).await?;
        if self.toc {
            let toc: Vec<TocEntry> = client.get(&["books", &id], &[("toc", 1)]).await?;
            if self.json {
                return json(&toc);
            }
            for item in toc {
                output(&format!("{}\t{}", item.chapter, item.title))?;
            }
            return Ok(());
        }
        if let Some(query) = self.query.as_ref() {
            let mut parameters = vec![("q", query.clone())];
            parameters.extend(self.limit.map(|limit| ("limit", limit.to_string())));
            let hits: Vec<SearchHit> = client.get(&["books", &id], &parameters).await?;
            if self.json {
                return json(&hits);
            }
            for hit in hits {
                output(&format!("{}\t{}", location(hit.start), hit.text))?;
            }
            return Ok(());
        }
        self.chapter(client, &id, self.chapter.unwrap_or_default())
            .await
    }

    async fn chapter(&self, client: &Client, id: &str, chapter: usize) -> Result<()> {
        let chapter_index = chapter.to_string();
        if self.md {
            let response = client
                .request(Method::GET, &["books", id])?
                .query(&[("chapter", chapter_index.as_str()), ("format", "md")])
                .send()
                .await?;
            return output(&checked(response).await?.text().await?);
        }
        let content: Chapter = client
            .get(
                &["books", id],
                &[("chapter", chapter_index.as_str()), ("format", "json")],
            )
            .await?;
        if self.json {
            json(&content)
        } else {
            output(
                &content
                    .blocks
                    .iter()
                    .map(block_text)
                    .collect::<Vec<_>>()
                    .join("\n\n"),
            )
        }
    }
}

fn block_text(block: &Block) -> String {
    match *block {
        Block::Heading { ref runs, .. }
        | Block::Paragraph { ref runs }
        | Block::Blockquote { ref runs } => runs.iter().map(|run| run.text.as_str()).collect(),
        Block::Image { ref alt, .. } => alt.clone(),
        Block::Rule => String::new(),
    }
}

fn parse_word(input: &str) -> std::result::Result<WordId, String> {
    let parts: Vec<_> = input
        .split(':')
        .map(str::parse::<i64>)
        .collect::<std::result::Result<_, _>>()
        .map_err(|error| error.to_string())?;
    if let &[chapter, block, word] = parts.as_slice()
        && chapter >= 0
        && block >= 0
        && word >= 0
    {
        return Ok(WordId {
            chapter,
            block,
            word,
        });
    }
    Err("Expected a nonnegative chapter:block:word location".to_owned())
}

fn location(id: WordId) -> String {
    format!("{}:{}:{}", id.chapter, id.block, id.word)
}

fn resolve_location(document: &epub::BookDocument, input: &str) -> Result<WordId> {
    if let Ok(position) = parse_word(input) {
        return Ok(position);
    }
    if let Ok(chapter) = input.parse::<i64>() {
        return Ok(WordId {
            chapter,
            block: 0,
            word: 0,
        });
    }
    let query = input.to_lowercase();
    if let Some(entry) = document
        .toc
        .iter()
        .find(|entry| entry.title.to_lowercase() == query)
    {
        return Ok(WordId {
            chapter: i64::try_from(entry.chapter)?,
            block: i64::try_from(entry.block)?,
            word: 0,
        });
    }
    let chapter = document
        .chapters
        .iter()
        .find(|chapter| chapter.title.to_lowercase() == query)
        .ok_or_else(|| format!("No chapter titled {input:?}"))?;
    Ok(WordId {
        chapter: i64::try_from(chapter.chapter)?,
        block: 0,
        word: 0,
    })
}

impl Go {
    async fn run(&self, client: &Client) -> Result<()> {
        let book = match self.book.as_deref() {
            Some(target) => Some(client.find_book(target).await?),
            None => None,
        };
        let session = client
            .session(book.as_deref(), self.session.as_deref())
            .await?;
        let document = client.book(&session.book_id).await?;
        let position = resolve_location(&document, &self.location)?;
        let chapter_index = usize::try_from(position.chapter)?;
        let chapter = document
            .chapters
            .get(chapter_index)
            .ok_or("Chapter is out of range")?;
        if !(chapter.blocks.is_empty() && position.block == 0)
            && chapter
                .blocks
                .get(usize::try_from(position.block)?)
                .is_none()
        {
            return Err("Block is out of range".into());
        }
        let row = client
            .update(
                &session.id,
                &UpdateSessionInput {
                    status: Some(SessionStatus::Active),
                    chapter: Some(position.chapter),
                    block: Some(position.block),
                    word: Some(position.word),
                    chapter_title: Some(chapter.title.clone()),
                    progress: Some(reader::progress(chapter_index, document.chapters.len())),
                    visible_text: (position != session.current).then(String::new),
                    selected_text: (position != session.current).then(String::new),
                    ..UpdateSessionInput::default()
                },
            )
            .await?;
        if self.json {
            json(&row)
        } else {
            output(&location(row.current))
        }
    }
}

impl MetaPayload {
    fn data(&self) -> Result<Option<Value>> {
        if let Some(input) = self.data.as_ref() {
            let value: Value = serde_json::from_str(input)?;
            if !value.is_object() {
                return Err("Metadata data must be a JSON object".into());
            }
            return Ok(Some(value));
        }
        let mut fields = serde_json::Map::new();
        fields.extend(
            self.text
                .as_ref()
                .map(|value| ("text".to_owned(), json!(value))),
        );
        fields.extend(
            self.note
                .as_ref()
                .map(|value| ("note".to_owned(), json!(value))),
        );
        Ok((!fields.is_empty()).then_some(Value::Object(fields)))
    }
}

impl Meta {
    async fn run(self, client: &Client) -> Result<()> {
        match self.action.unwrap_or(MetaAction::List {
            book: None,
            kind: None,
        }) {
            MetaAction::List { book, kind } => {
                let id = match book {
                    Some(target) => Some(client.find_book(&target).await?),
                    None => None,
                };
                let rows = client.meta(id.as_deref(), kind.as_deref()).await?;
                if self.json {
                    return json(&rows);
                }
                for row in &rows {
                    show_meta(row, false)?;
                }
                Ok(())
            }
            MetaAction::Add {
                book,
                kind,
                payload,
            } => {
                let row: ApiMeta = client
                    .write(
                        Method::POST,
                        &["meta"],
                        &CreateMetaInput {
                            book_id: book_id(client, book.as_deref()).await?,
                            kind,
                            start: payload.start,
                            end: payload.end,
                            data: payload.data()?.unwrap_or_else(|| json!({})),
                        },
                    )
                    .await?;
                show_meta(&row, self.json)
            }
            MetaAction::Edit { id, payload } => {
                let mut data = payload.data()?;
                if payload.data.is_none()
                    && let Some(&mut Value::Object(ref mut changes)) = data.as_mut()
                {
                    let records = client.meta(None, None).await?;
                    let row = records
                        .into_iter()
                        .find(|row| row.id == id)
                        .ok_or("Metadata ID not found")?;
                    if let Value::Object(mut existing) = row.data {
                        existing.append(changes);
                        *changes = existing;
                    }
                }
                let row: ApiMeta = client
                    .write(
                        Method::PATCH,
                        &["meta", &id],
                        &UpdateMetaInput {
                            start: payload.start,
                            end: payload.end,
                            data,
                        },
                    )
                    .await?;
                show_meta(&row, self.json)
            }
            MetaAction::Rm { id } => {
                client.delete(&["meta", &id]).await?;
                if self.json {
                    json(&json!({"id": id, "deleted": true}))
                } else {
                    output(&id)
                }
            }
        }
    }
}

fn show_meta(row: &ApiMeta, structured: bool) -> Result<()> {
    if structured {
        json(row)
    } else {
        let start = row.start.map_or_else(String::new, location);
        let end = row.end.map_or_else(String::new, location);
        output(&format!(
            "{}\t{}\t{}\t{start}\t{end}\t{}",
            row.id, row.book_id, row.kind, row.data
        ))
    }
}
