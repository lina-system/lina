//! Thin Telegram client for the talk route (lina#1128): long-polls each agent's own bot, posts owner messages to
//! `POST /api/lina/agents/{agent}/talk`, and sends the replies back to the chat through the bot that got them.

#![cfg_attr(not(test), warn(clippy::allow_attributes_without_reason))]

use std::collections::BTreeSet;
use std::convert::Infallible;
use std::num::NonZeroU64;
use std::path::{Path, PathBuf};
use std::pin::pin;
use std::process::ExitCode;
use std::sync::Mutex;
use std::time::Duration;
use std::{env, mem, panic};

use futures_util::StreamExt;
use futures_util::stream::FuturesUnordered;
use reqwest::Url;
use serde_json::{Value, json};
use tokio::sync::oneshot;
use tokio::task::JoinSet;

mod client;
mod delivery;
mod error;
mod files;
mod inbound;
mod outgoing;
mod receipts;

use client::{Client, Update};
use error::Error;
use outgoing::ReleasedCursor;
use receipts::Receipts;

const USAGE: &str = "usage: lina-telegram --core <url of /api/lina> --owner <telegram user id> \
--receipts <file> [--bot-api <url>] [--app <url of the app>] [--preview-after <seconds>] \
(--agent <agent> | --bot <agent>=<environment variable with its bot token> [--bot ...])";
const DEFAULT_BOT_API: &str = "https://api.telegram.org";
const POLL_SECONDS: u64 = 30;
const RETRY: Duration = Duration::from_secs(1);
/// The owner reads finished messages. Only an answer slower than this is shown while it is written (lina#1820).
const PREVIEW_AFTER: NonZeroU64 = NonZeroU64::new(45).unwrap();

struct Config {
    app: Option<Url>,
    bot_api: String,
    bots: Bots,
    core: String,
    owner: i64,
    preview_after: Duration,
    receipts: PathBuf,
}

enum Bots {
    /// `--agent`: the agent of the one bot, whose token is in `TELEGRAM_BOT_TOKEN`.
    One(String),
    /// `--bot`: each agent and the variable that holds its bot's token.
    Each(Vec<(String, String)>),
}

fn parse_config(args: &[String]) -> Result<Config, Error> {
    let (mut agent, mut bot_api, mut core, mut owner, mut receipts) =
        (None, None, None, None, None);
    let mut app = None;
    let mut each = Vec::new();
    let mut preview_after = PREVIEW_AFTER;
    for pair in args.chunks(2) {
        let [flag, val] = pair else {
            return Err(Error::Usage);
        };
        match flag.as_str() {
            "--agent" => agent = Some(val.as_str()),
            "--app" => app = Some(val.parse().map_err(|_| Error::Usage)?),
            "--bot" => {
                let (agent, variable) = val.split_once('=').ok_or(Error::Usage)?;
                each.push((agent.to_owned(), variable.to_owned()));
            }
            "--bot-api" => bot_api = Some(val.as_str()),
            "--core" => core = Some(val.as_str()),
            "--owner" => owner = Some(val.as_str()),
            "--preview-after" => preview_after = val.parse().map_err(|_| Error::Usage)?,
            "--receipts" => receipts = Some(val.as_str()),
            _ => return Err(Error::Usage),
        }
    }
    let bots = match agent {
        Some(agent) if each.is_empty() => Bots::One(agent.to_owned()),
        None if !each.is_empty() => Bots::Each(each),
        _ => return Err(Error::Usage),
    };
    Ok(Config {
        app,
        bot_api: bot_api.unwrap_or(DEFAULT_BOT_API).to_owned(),
        bots,
        core: core.ok_or(Error::Usage)?.trim_end_matches('/').to_owned(),
        owner: owner
            .ok_or(Error::Usage)?
            .parse()
            .map_err(|_| Error::Usage)?,
        preview_after: Duration::from_secs(preview_after.get()),
        receipts: receipts.ok_or(Error::Usage)?.into(),
    })
}

fn required(name: &'static str) -> Result<String, Error> {
    env::var(name)
        .ok()
        .filter(|v| !v.is_empty())
        .ok_or(Error::Unset(name))
}

/// Update ids of two bots overlap, so each bot named with `--bot` keeps files of its own beside `--receipts`.
fn receipts_of(receipts: &Path, bot_id: i64) -> PathBuf {
    let mut name = receipts.file_name().unwrap_or_default().to_os_string();
    name.push(format!(".{bot_id}.json"));
    receipts.with_file_name(name)
}

/// A client for each bot, with its receipts file.
fn clients(config: Config) -> Result<Vec<(Client, PathBuf)>, Error> {
    let http = reqwest::Client::builder().build().map_err(Error::http)?;
    let app_token = required("LINA_APP_TOKEN")?;
    let api = config.bot_api.trim_end_matches('/');
    let client = |agent: String, token: &str| {
        let bot_id = token
            .split_once(':')
            .and_then(|(id, _)| id.parse().ok())
            .ok_or_else(|| Error::NoToken(agent.clone()))?;
        Ok::<_, Error>(Client {
            http: http.clone(),
            bot: format!("{api}/bot{token}"),
            files: format!("{api}/file/bot{token}"),
            bot_id,
            app_token: app_token.clone(),
            core: config.core.clone(),
            agent,
            app: config.app.clone(),
            owner: config.owner,
            preview_after: config.preview_after,
        })
    };
    let each = match config.bots {
        Bots::One(agent) => {
            let client = client(agent, &required("TELEGRAM_BOT_TOKEN")?)?;
            return Ok(vec![(client, config.receipts)]);
        }
        Bots::Each(each) => each,
    };
    let (mut agents, mut bots) = (BTreeSet::new(), BTreeSet::new());
    each.into_iter()
        .map(|(agent, variable)| {
            let client = client(agent, &env::var(variable).unwrap_or_default())?;
            if !agents.insert(client.agent.clone()) || !bots.insert(client.bot_id) {
                return Err(Error::SharedBot);
            }
            let receipts = receipts_of(&config.receipts, client.bot_id);
            Ok((client, receipts))
        })
        .collect()
}

async fn run(config: Config) -> Result<Infallible, Error> {
    let mut bots = JoinSet::new();
    for (client, receipts) in clients(config)? {
        bots.spawn(serve(client, receipts));
    }
    match bots.join_next().await {
        Some(Ok(stopped)) => stopped,
        Some(Err(crash)) => panic::resume_unwind(crash.into_panic()),
        None => unreachable!("a parsed command line names a bot"),
    }
}

/// One bot's loop. It ends only when its files cannot be written, and that stops the whole bridge.
/// It goes on polling while a reply is on its way, so a correction reaches the turn it is about. Telegram hears that an
/// update is done only once it and every earlier one are, and until then sends it again.
async fn serve(client: Client, receipts: PathBuf) -> Result<Infallible, Error> {
    let mut released_cursor = ReleasedCursor::load_or_init(&receipts)?;
    let receipts = Mutex::new(Receipts::load(&receipts)?);
    client.log("polling");
    let waiting = Mutex::default();
    let mut next = None;
    let mut open = BTreeSet::new();
    let mut running = FuturesUnordered::new();
    let mut ahead = oneshot::channel().1;
    loop {
        match client.deliver_released(&mut released_cursor).await {
            Err(error @ Error::Receipts(_)) => return Err(error),
            Err(error) => client.log(format_args!("outgoing sync failed: {error}")),
            Ok(()) => {}
        }
        // Telegram answers at once while an update is open, so a wait there would never happen.
        let wait = if open.is_empty() { POLL_SECONDS } else { 0 };
        let poll = json!({
            "offset": open.first().copied().or(next), "timeout": wait, "allowed_updates": ["message"],
        });
        let timeout = Duration::from_secs(POLL_SECONDS + 10);
        let mut polled = pin!(client.bot_api("getUpdates", poll, timeout));
        let updates = loop {
            tokio::select! {
                updates = &mut polled => break updates,
                Some((id, done)) = running.next() => finish(&client, &mut open, id, done)?,
            }
        };
        match updates {
            Ok(Value::Array(updates)) => {
                for update in updates {
                    let Some(id) = update["update_id"].as_i64() else {
                        continue;
                    };
                    if !open.insert(id) {
                        continue;
                    }
                    next = Some(id + 1);
                    let (accepted, behind) = oneshot::channel();
                    let ahead = mem::replace(&mut ahead, behind);
                    let about =
                        released_cursor.about(client.owner, client.bot_id, &update["message"]);
                    let update = Update { id, about, update };
                    let (client, receipts, waiting) = (&client, &receipts, &waiting);
                    running.push(async move {
                        let done = client.take(receipts, update, ahead, accepted, waiting);
                        (id, done.await)
                    });
                }
            }
            Ok(_) => {}
            Err(error) => {
                client.log(error);
                tokio::time::sleep(RETRY).await;
            }
        }
        let mut pause = pin!(tokio::time::sleep(RETRY));
        while !open.is_empty() {
            tokio::select! {
                () = &mut pause => break,
                Some((id, done)) = running.next() => finish(&client, &mut open, id, done)?,
            }
        }
    }
}

/// An update that ran no turn must not be confirmed, so files that cannot be written end the loop before it polls again.
fn finish(
    client: &Client,
    open: &mut BTreeSet<i64>,
    id: i64,
    done: Result<(), Error>,
) -> Result<(), Error> {
    open.remove(&id);
    match done {
        Err(error @ Error::Receipts(_)) => return Err(error),
        Err(error) => client.log(error),
        Ok(()) => {}
    }
    Ok(())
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
