pub mod cli;
pub mod client;
pub mod covers;
pub mod footer;
pub mod home;
pub mod kitty;
pub mod reader;
pub mod render;
#[path = "runtime.env.rs"]
pub mod runtime;
pub mod search;
pub mod shelf;
pub mod skill;
pub mod toc;
pub mod typeset;

use std::{
    io::{self, Write},
    process::ExitCode,
};

use clap::Parser;

type Result<T> = std::result::Result<T, starlex_api::Error>;

#[tokio::main]
async fn main() -> ExitCode {
    let args = match cli::Cli::try_parse() {
        Ok(args) => args,
        Err(error) => {
            let result = if error.use_stderr() {
                writeln!(io::stderr(), "{error}")
            } else {
                write!(io::stdout(), "{error}")
            };
            return if error.use_stderr() || result.is_err() {
                ExitCode::from(2)
            } else {
                ExitCode::SUCCESS
            };
        }
    };
    match args.run().await {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            drop(writeln!(io::stderr(), "starlex: {error}"));
            ExitCode::FAILURE
        }
    }
}

fn output(text: &str) -> Result<()> {
    Ok(writeln!(io::stdout().lock(), "{text}")?)
}

fn json(value: &impl serde::Serialize) -> Result<()> {
    output(&serde_json::to_string_pretty(value)?)
}
