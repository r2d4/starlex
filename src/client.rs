use std::{
    io,
    net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr},
    time::Duration,
};

use futures_util::{SinkExt, StreamExt};
use reqwest::{Method, RequestBuilder, Response, StatusCode, Url};
use serde::{Serialize, de::DeserializeOwned};
use starlex_api::{
    API_VERSION, EmbeddedServer,
    epub::BookDocument,
    wire::{
        ApiMeta, ApiSession, BookSummary, CreateSessionInput, SessionStatus, UpdateSessionInput,
        WebSocketClientFrame, WebSocketServerFrame,
    },
};
use tokio::net::TcpStream;
use tokio_tungstenite::{
    MaybeTlsStream, WebSocketStream,
    tungstenite::{Message, client::IntoClientRequest},
};

use crate::{Result, runtime::Config};

const VERSION_HEADER: &str = "Starlex-Version";

pub(crate) type Socket = WebSocketStream<MaybeTlsStream<TcpStream>>;

#[derive(Clone)]
pub(crate) struct Client {
    http: reqwest::Client,
    base: Url,
    token: Option<String>,
}

impl Client {
    fn new(url: &str, token: Option<String>) -> Result<Self> {
        let base = Url::parse(url)?;
        if !matches!(base.scheme(), "http" | "https")
            || base.host_str().is_none()
            || base.query().is_some()
            || base.fragment().is_some()
            || !base.username().is_empty()
            || base.password().is_some()
        {
            return Err("Expected an HTTP or HTTPS server URL".into());
        }
        Ok(Self {
            http: reqwest::Client::builder()
                .connect_timeout(Duration::from_secs(2))
                .timeout(Duration::from_secs(30))
                .redirect(reqwest::redirect::Policy::none())
                .build()?,
            base,
            token,
        })
    }

    pub(crate) async fn connect(config: &Config) -> Result<(Self, Option<EmbeddedServer>)> {
        let client = Self::new(&config.url, config.server.token.clone())?;
        match client.health()?.send().await {
            Ok(response) => {
                checked(response).await?;
                Ok((client, None))
            }
            Err(error)
                if error.is_connect()
                    && client.base.scheme() == "http"
                    && client.base.path() == "/" =>
            {
                let address = match client.base.host_str() {
                    Some("127.0.0.1" | "localhost") => IpAddr::V4(Ipv4Addr::LOCALHOST),
                    Some("[::1]") => IpAddr::V6(Ipv6Addr::LOCALHOST),
                    None | Some(_) => return Err(error.into()),
                };
                let mut server = config.server.clone();
                let port = client
                    .base
                    .port_or_known_default()
                    .ok_or("Missing local server port")?;
                server.bind = SocketAddr::new(address, port);
                client.start(server).await
            }
            Err(error) => Err(error.into()),
        }
    }

    fn health(&self) -> Result<RequestBuilder> {
        Ok(self
            .request(Method::GET, &["health"])?
            .timeout(Duration::from_secs(3)))
    }

    async fn start(
        mut self,
        server: starlex_api::ServerConfig,
    ) -> Result<(Self, Option<EmbeddedServer>)> {
        match starlex_api::spawn_embedded(server).await {
            Ok(embedded) => {
                self.base = Url::parse(&format!("http:/\x2f{}", embedded.addr()))?;
                Ok((self, Some(embedded)))
            }
            Err(error)
                if error
                    .downcast_ref::<io::Error>()
                    .is_some_and(|cause| cause.kind() == io::ErrorKind::AddrInUse) =>
            {
                checked(self.health()?.send().await?).await?;
                Ok((self, None))
            }
            Err(error) => Err(error),
        }
    }

    fn url(&self, segments: &[&str]) -> Result<Url> {
        let mut url = self.base.clone();
        url.path_segments_mut()
            .map_err(|()| "Server URL cannot contain API paths")?
            .pop_if_empty()
            .push("v1")
            .extend(segments.iter().copied());
        Ok(url)
    }

    pub(crate) fn request(&self, method: Method, segments: &[&str]) -> Result<RequestBuilder> {
        let mut request = self.http.request(method, self.url(segments)?);
        if segments != ["health"] {
            request = request.header(VERSION_HEADER, API_VERSION);
        }
        if let Some(token) = self.token.as_deref() {
            request = request.bearer_auth(token);
        }
        Ok(request)
    }

    pub(crate) async fn get<T: DeserializeOwned>(
        &self,
        path: &[&str],
        query: &(impl Serialize + Sync),
    ) -> Result<T> {
        decode(self.request(Method::GET, path)?.query(query)).await
    }

    pub(crate) async fn write<T: DeserializeOwned>(
        &self,
        method: Method,
        path: &[&str],
        body: &(impl Serialize + Sync),
    ) -> Result<T> {
        decode(self.request(method, path)?.json(body)).await
    }

    pub(crate) async fn delete(&self, path: &[&str]) -> Result<()> {
        checked(self.request(Method::DELETE, path)?.send().await?).await?;
        Ok(())
    }

    pub(crate) async fn books(&self, query: Option<&str>) -> Result<Vec<BookSummary>> {
        self.get(
            &["books"],
            &query.map(|q| ("q", q)).into_iter().collect::<Vec<_>>(),
        )
        .await
    }

    pub(crate) async fn find_book(&self, target: &str) -> Result<String> {
        let books = self.books(None).await?;
        if let Some(book) = books.iter().find(|book| book.id == target) {
            return Ok(book.id.clone());
        }
        let query = target.to_lowercase();
        let mut matches = books.into_iter().filter(|book| {
            [&book.title, &book.author, &book.filename]
                .into_iter()
                .any(|field| field.to_lowercase().contains(&query))
        });
        let book = matches
            .next()
            .ok_or_else(|| format!("No book matches {target:?}"))?;
        if matches.next().is_some() {
            return Err(format!(
                "More than one book matches {target:?}. Use a book ID from starlex ls."
            )
            .into());
        }
        Ok(book.id)
    }

    pub(crate) async fn book(&self, id: &str) -> Result<BookDocument> {
        self.get(&["books", id], &Vec::<(&str, &str)>::new()).await
    }

    pub(crate) async fn sessions(
        &self,
        book: Option<&str>,
        active: bool,
    ) -> Result<Vec<ApiSession>> {
        let mut query = Vec::new();
        query.extend(book.map(|id| ("book", id)));
        query.extend(active.then_some(("status", "active")));
        self.get(&["sessions"], &query).await
    }

    pub(crate) async fn session(
        &self,
        book: Option<&str>,
        session: Option<&str>,
    ) -> Result<ApiSession> {
        self.sessions(book, session.is_none())
            .await?
            .into_iter()
            .find(|row| session.is_none_or(|id| row.id == id))
            .ok_or_else(|| "No matching reading session".into())
    }

    pub(crate) async fn open_session(&self, book: &str) -> Result<ApiSession> {
        match self.sessions(Some(book), false).await?.into_iter().next() {
            Some(session) => self.resume(session).await,
            None => {
                self.write(
                    Method::POST,
                    &["sessions"],
                    &CreateSessionInput {
                        book_id: book.to_owned(),
                        device: Some("terminal".to_owned()),
                        start: None,
                        chapter_title: None,
                        progress: None,
                    },
                )
                .await
            }
        }
    }

    pub(crate) async fn resume(&self, session: ApiSession) -> Result<ApiSession> {
        if session.status == SessionStatus::Active {
            return Ok(session);
        }
        self.update(
            &session.id,
            &UpdateSessionInput {
                status: Some(SessionStatus::Active),
                ..UpdateSessionInput::default()
            },
        )
        .await
    }

    pub(crate) async fn cover(&self, id: &str) -> Result<Option<Vec<u8>>> {
        let response = self
            .request(Method::GET, &["books", id, "cover"])?
            .send()
            .await?;
        if response.status() == StatusCode::NOT_FOUND {
            return Ok(None);
        }
        Ok(Some(checked(response).await?.bytes().await?.to_vec()))
    }

    pub(crate) async fn update(&self, id: &str, update: &UpdateSessionInput) -> Result<ApiSession> {
        self.write(Method::PATCH, &["sessions", id], update).await
    }

    pub(crate) async fn meta(
        &self,
        book: Option<&str>,
        kind: Option<&str>,
    ) -> Result<Vec<ApiMeta>> {
        let mut query = Vec::new();
        query.extend(book.map(|id| ("book", id)));
        query.extend(kind.map(|value| ("kind", value)));
        self.get(&["meta"], &query).await
    }

    pub(crate) async fn image(&self, book: &str, member: &str) -> Result<Vec<u8>> {
        let path = ["books", book, "images"];
        let segments: Vec<_> = path.into_iter().chain(member.split('/')).collect();
        Ok(checked(self.request(Method::GET, &segments)?.send().await?)
            .await?
            .bytes()
            .await?
            .to_vec())
    }

    pub(crate) async fn subscribe(&self, book_id: Option<String>) -> Result<Socket> {
        let mut url = self.url(&["ws"])?;
        let scheme = if url.scheme() == "https" { "wss" } else { "ws" };
        url.set_scheme(scheme)
            .map_err(|()| "Invalid WebSocket URL scheme")?;
        url.query_pairs_mut().append_pair("version", API_VERSION);
        let mut request = url.as_str().into_client_request()?;
        request
            .headers_mut()
            .insert(VERSION_HEADER, API_VERSION.parse()?);
        if let Some(token) = self.token.as_deref() {
            request
                .headers_mut()
                .insert("Authorization", format!("Bearer {token}").parse()?);
        }
        let (mut socket, _) = tokio::time::timeout(
            Duration::from_secs(5),
            tokio_tungstenite::connect_async(request),
        )
        .await??;
        let subscription = WebSocketClientFrame::Subscribe { book_id };
        socket
            .send(Message::Text(serde_json::to_string(&subscription)?.into()))
            .await?;
        Ok(socket)
    }
}

pub(crate) async fn checked(response: Response) -> Result<Response> {
    let status = response.status();
    if status.is_success() {
        Ok(response)
    } else {
        let body = response.text().await?;
        Err(format!("Starlex API returned {status} {body}").into())
    }
}

async fn decode<T: DeserializeOwned>(request: RequestBuilder) -> Result<T> {
    Ok(checked(request.send().await?).await?.json().await?)
}

pub(crate) async fn receive(socket: &mut Option<Socket>) -> Result<Option<WebSocketServerFrame>> {
    let Some(connection) = socket.as_mut() else {
        return std::future::pending().await;
    };
    match connection.next().await.transpose()? {
        Some(Message::Text(text)) => Ok(Some(serde_json::from_str(&text)?)),
        None | Some(Message::Close(_)) => {
            *socket = None;
            Ok(None)
        }
        Some(Message::Ping(_)) => {
            connection.flush().await?;
            Ok(None)
        }
        Some(Message::Pong(_) | Message::Binary(_) | Message::Frame(_)) => Ok(None),
    }
}
