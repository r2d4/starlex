use std::{
    env, io,
    net::{Ipv4Addr, SocketAddr},
    path::{Path, PathBuf},
};

use clap::Args;
use serde::Deserialize;
use starlex_api::ServerConfig;

use crate::Result;

const DEFAULT_URL: &str = "http:/\x2f127.0.0.1:8742";

#[derive(Args)]
pub(crate) struct Overrides {
    #[arg(long, global = true)]
    server: Option<String>,
    #[arg(long, global = true)]
    token: Option<String>,
    #[arg(long, global = true)]
    books_dir: Option<PathBuf>,
    #[arg(long, global = true)]
    db_path: Option<PathBuf>,
}

#[derive(Default, Deserialize)]
struct FileConfig {
    server: Option<String>,
    token: Option<String>,
    books_dir: Option<PathBuf>,
    db_path: Option<PathBuf>,
    bind: Option<SocketAddr>,
    font: Option<String>,
}

pub(crate) struct Config {
    pub(crate) url: String,
    pub(crate) server: ServerConfig,
    pub(crate) font: Option<String>,
}

pub(crate) fn home() -> Result<PathBuf> {
    env::var_os("HOME")
        .map(PathBuf::from)
        .ok_or_else(|| "HOME is unset".into())
}

fn file_config(home: &Path) -> Result<FileConfig> {
    match fs_err::read_to_string(home.join(".config/starlex/config.toml")) {
        Ok(contents) => Ok(toml::from_str(&contents)?),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(FileConfig::default()),
        Err(error) => Err(error.into()),
    }
}

fn resolve(path: &Path, home: &Path) -> Result<PathBuf> {
    path.strip_prefix("~").map_or_else(
        |_| Ok(std::path::absolute(path)?),
        |relative| Ok(home.join(relative)),
    )
}

impl Config {
    pub(crate) fn load(flags: Overrides) -> Result<Self> {
        let home_dir = home()?;
        let file = file_config(&home_dir)?;
        let books_dir = flags
            .books_dir
            .or_else(|| env::var_os("STARLEX_BOOKS_DIR").map(PathBuf::from))
            .or(file.books_dir)
            .unwrap_or_else(|| home_dir.join("Books/epub"));
        let db_path = flags
            .db_path
            .or_else(|| env::var_os("STARLEX_DB_PATH").map(PathBuf::from))
            .or(file.db_path)
            .unwrap_or_else(|| home_dir.join(".local/share/starlex/starlex.db"));
        Ok(Self {
            url: flags
                .server
                .or_else(|| env::var("STARLEX_SERVER").ok())
                .or(file.server)
                .unwrap_or_else(|| DEFAULT_URL.to_owned()),
            server: ServerConfig {
                bind: file
                    .bind
                    .unwrap_or_else(|| SocketAddr::from((Ipv4Addr::LOCALHOST, 8742))),
                books_dir: resolve(&books_dir, &home_dir)?,
                db_path: resolve(&db_path, &home_dir)?,
                token: flags
                    .token
                    .or_else(|| env::var("STARLEX_TOKEN").ok())
                    .or(file.token),
            },
            font: file.font,
        })
    }
}
