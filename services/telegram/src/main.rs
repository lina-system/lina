//! Thin Telegram test client for the talk route (lina#1128): long-polls the test bot, posts
//! owner messages to `POST /api/lina/agents/{agent}/talk`, and sends replies back to the chat.

#![cfg_attr(not(test), warn(clippy::allow_attributes_without_reason))]

use std::convert::Infallible;
use std::env;
use std::path::PathBuf;
use std::process::ExitCode;
use std::time::Duration;

use serde_json::{Value, json};

mod client;
mod error;
mod files;
mod inbound;
mod outgoing;
mod receipts;

use client::Client;
use error::Error;
use outgoing::ReleasedCursor;
use receipts::Receipts;

const USAGE: &str = "usage: lina-telegram --core <url of /api/lina> --agent <agent> \
--owner <telegram user id> --receipts <file> [--bot-api <url>]";
const DEFAULT_BOT_API: &str = "https://api.telegram.org";
const POLL_SECONDS: u64 = 30;
const RETRY: Duration = Duration::from_secs(1);

struct Config {
    agent: String,
    bot_api: String,
    core: String,
    owner: i64,
    receipts: PathBuf,
}

fn parse_config(args: &[String]) -> Result<Config, Error> {
    let (mut agent, mut bot_api, mut core, mut owner, mut receipts) =
        (None, None, None, None, None);
    for pair in args.chunks(2) {
        let [flag, val] = pair else {
            return Err(Error::Usage);
        };
        match flag.as_str() {
            "--agent" => agent = Some(val.as_str()),
            "--bot-api" => bot_api = Some(val.as_str()),
            "--core" => core = Some(val.as_str()),
            "--owner" => owner = Some(val.as_str()),
            "--receipts" => receipts = Some(val.as_str()),
            _ => return Err(Error::Usage),
        }
    }
    Ok(Config {
        agent: agent.ok_or(Error::Usage)?.to_owned(),
        bot_api: bot_api.unwrap_or(DEFAULT_BOT_API).to_owned(),
        core: core.ok_or(Error::Usage)?.trim_end_matches('/').to_owned(),
        owner: owner
            .ok_or(Error::Usage)?
            .parse()
            .map_err(|_| Error::Usage)?,
        receipts: receipts.ok_or(Error::Usage)?.into(),
    })
}

fn required(name: &'static str) -> Result<String, Error> {
    env::var(name)
        .ok()
        .filter(|v| !v.is_empty())
        .ok_or(Error::Unset(name))
}

async fn run(config: Config) -> Result<Infallible, Error> {
    let bot_token = required("TELEGRAM_BOT_TOKEN")?;
    let api = config.bot_api.trim_end_matches('/').to_owned();
    let client = Client {
        http: reqwest::Client::builder().build().map_err(Error::http)?,
        bot: format!("{api}/bot{bot_token}"),
        files: format!("{api}/file/bot{bot_token}"),
        app_token: required("LINA_APP_TOKEN")?,
        config,
    };
    let mut receipts = Receipts::load(&client.config.receipts)?;
    let mut released_cursor = ReleasedCursor::load_or_init(&client.config.receipts)?;
    eprintln!("lina-telegram: polling");
    let mut offset = None;
    loop {
        if let Err(error) = client.deliver_released(&mut released_cursor).await {
            eprintln!("lina-telegram: outgoing sync failed: {error}");
        }
        let poll = json!({
            "offset": offset, "timeout": POLL_SECONDS, "allowed_updates": ["message"],
        });
        let timeout = Duration::from_secs(POLL_SECONDS + 10);
        let updates = match client.bot_api("getUpdates", poll, timeout).await {
            Ok(Value::Array(list)) => list,
            Ok(_) => Vec::new(),
            Err(error) => {
                eprintln!("lina-telegram: {error}");
                tokio::time::sleep(RETRY).await;
                continue;
            }
        };
        for update in &updates {
            if let Some(id) = update["update_id"].as_i64() {
                offset = Some(id + 1);
            }
            match client.take(&mut receipts, update).await {
                // Next poll would confirm an update that ran no turn, so stop before polling again.
                Err(error @ Error::Receipts(_)) => return Err(error),
                Err(error) => eprintln!("lina-telegram: {error}"),
                Ok(()) => {}
            }
        }
    }
}

#[tokio::main]
async fn main() -> ExitCode {
    let args: Vec<String> = env::args().skip(1).collect();
    if args == ["--version"] {
        println!("lina-telegram {}", lina_core::VERSION);
        return ExitCode::SUCCESS;
    }
    let err = match parse_config(&args) {
        Ok(cfg) => {
            let Err(err) = run(cfg).await;
            err
        }
        Err(error) => error,
    };
    eprintln!("lina-telegram: {err}");
    ExitCode::FAILURE
}
