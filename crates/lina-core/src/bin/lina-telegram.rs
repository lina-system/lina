//! A thin Telegram test client of the talk route (lina#1128), kept for development: it long-polls the test bot, posts
//! each text message of the owner to `POST /api/lina/agents/{agent}/talk` and sends the answer back to the chat.

use std::collections::BTreeMap;
use std::convert::Infallible;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use std::{env, fs};

use serde::Deserialize;
use serde_json::{Value, json};

const USAGE: &str =
    "usage: lina-telegram --core <url of /api/lina> --agent <agent> --owner <telegram user id>
                     --receipts <file> [--bot-api <url>]";

const DEFAULT_BOT_API: &str = "https://api.telegram.org";
/// Telegram counts this limit of a message's text in UTF-16 code units.
const MAX_MESSAGE_UTF16: usize = 4096;
/// The Bot API keeps an unconfirmed update for at most this long, so an older receipt never matches a redelivery.
/// Telegram may restart update ids at a random value after a week of silence, so a stored high-water mark is unsafe.
const RECEIPT_LIFE: Duration = Duration::from_secs(24 * 60 * 60);
const POLL_SECONDS: u64 = 30;
const RETRY: Duration = Duration::from_secs(1);

#[derive(Debug, thiserror::Error)]
enum Error {
    #[error("{USAGE}")]
    Usage,
    #[error("{0} must be set")]
    Unset(&'static str),
    /// The text never holds the bot token: every Bot API address carries it, so an error drops its address.
    #[error("{0}")]
    Http(reqwest::Error),
    #[error("the Bot API refused {method}: {description}")]
    Refused {
        method: &'static str,
        description: String,
    },
    #[error("the core refused the message: {0}")]
    Core(String),
    #[error("receipts file: {0}")]
    Receipts(#[from] std::io::Error),
}

impl Error {
    fn http(error: reqwest::Error) -> Self {
        Self::Http(error.without_url())
    }
}

struct Config {
    agent: String,
    bot_api: String,
    core: String,
    owner: i64,
    receipts: PathBuf,
}

fn config(args: &[String]) -> Result<Config, Error> {
    let mut flags = BTreeMap::new();
    for pair in args.chunks(2) {
        let [flag, value] = pair else {
            return Err(Error::Usage);
        };
        let name = match flag.as_str() {
            "--agent" | "--bot-api" | "--core" | "--owner" | "--receipts" => &flag[2..],
            _ => return Err(Error::Usage),
        };
        flags.insert(name, value.clone());
    }
    let mut take = |name| flags.remove(name).ok_or(Error::Usage);
    Ok(Config {
        agent: take("agent")?,
        bot_api: take("bot-api").unwrap_or_else(|_| DEFAULT_BOT_API.to_owned()),
        core: take("core")?.trim_end_matches('/').to_owned(),
        owner: take("owner")?.parse().map_err(|_| Error::Usage)?,
        receipts: take("receipts")?.into(),
    })
}

fn required(name: &'static str) -> Result<String, Error> {
    env::var(name)
        .ok()
        .filter(|value| !value.is_empty())
        .ok_or(Error::Unset(name))
}

#[derive(Deserialize)]
struct Update {
    update_id: i64,
    message: Option<Message>,
}

#[derive(Deserialize)]
struct Message {
    chat: Chat,
    from: Option<User>,
    text: Option<String>,
}

#[derive(Deserialize)]
struct Chat {
    id: i64,
}

#[derive(Deserialize)]
struct User {
    id: i64,
}

#[derive(Deserialize)]
struct Reply<T> {
    ok: bool,
    result: Option<T>,
    description: Option<String>,
    parameters: Option<Parameters>,
}

/// Set on a refusal of flood control: the seconds to wait before the call may be made again.
#[derive(Deserialize)]
struct Parameters {
    retry_after: Option<u64>,
}

/// The ids of the updates already taken, each with the second it was taken, kept in a file across restarts.
struct Receipts {
    path: PathBuf,
    taken: BTreeMap<i64, u64>,
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

impl Receipts {
    fn load(path: &Path) -> Result<Self, Error> {
        let taken = match fs::read(path) {
            Ok(bytes) => serde_json::from_slice(&bytes).unwrap_or_default(),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => BTreeMap::new(),
            Err(error) => return Err(error.into()),
        };
        Ok(Self {
            path: path.to_owned(),
            taken,
        })
    }

    /// Records the update as taken and writes the file, before any work on it: a crash then loses an answer rather
    /// than giving one twice. False when it was taken already.
    fn take(&mut self, update_id: i64) -> Result<bool, Error> {
        let now = now();
        self.taken
            .retain(|_, taken| now.saturating_sub(*taken) < RECEIPT_LIFE.as_secs());
        if self.taken.insert(update_id, now).is_some() {
            return Ok(false);
        }
        let temporary = self.path.with_extension("tmp");
        fs::write(
            &temporary,
            serde_json::to_vec(&self.taken).unwrap_or_default(),
        )?;
        fs::rename(&temporary, &self.path)?;
        Ok(true)
    }
}

struct Client {
    http: reqwest::Client,
    /// The Bot API address of the bot, `<bot api>/bot<token>`; never printed.
    bot: String,
    app_token: String,
    config: Config,
}

impl Client {
    async fn bot_api<T: for<'de> Deserialize<'de>>(
        &self,
        method: &'static str,
        body: Value,
        timeout: Duration,
    ) -> Result<T, Error> {
        loop {
            let reply: Reply<T> = self
                .http
                .post(format!("{}/{method}", self.bot))
                .json(&body)
                .timeout(timeout)
                .send()
                .await
                .map_err(Error::http)?
                .json()
                .await
                .map_err(Error::http)?;
            match reply {
                Reply {
                    ok: true,
                    result: Some(result),
                    ..
                } => return Ok(result),
                // Flood control: the same call is made again once Telegram allows it, so no part of an answer is lost.
                Reply {
                    parameters:
                        Some(Parameters {
                            retry_after: Some(seconds),
                        }),
                    ..
                } => tokio::time::sleep(Duration::from_secs(seconds)).await,
                Reply { description, .. } => {
                    return Err(Error::Refused {
                        method,
                        description: description.unwrap_or_default(),
                    });
                }
            }
        }
    }

    async fn updates(&self, offset: Option<i64>) -> Result<Vec<Update>, Error> {
        let body =
            json!({"offset": offset, "timeout": POLL_SECONDS, "allowed_updates": ["message"]});
        let timeout = Duration::from_secs(POLL_SECONDS + 10);
        self.bot_api("getUpdates", body, timeout).await
    }

    async fn send(&self, chat: i64, text: &str) -> Result<(), Error> {
        for part in split(text) {
            let body = json!({"chat_id": chat, "text": part});
            self.bot_api::<Value>("sendMessage", body, Duration::from_secs(30))
                .await?;
        }
        Ok(())
    }

    /// Runs one turn on the talk route and returns the messages of its answer, an error frame's text among them.
    async fn talk(&self, text: &str) -> Result<Vec<String>, Error> {
        let response = self
            .http
            .post(format!(
                "{}/agents/{}/talk",
                self.config.core, self.config.agent
            ))
            .header("x-hermes-session-token", &self.app_token)
            .json(&json!({"message": text}))
            .send()
            .await
            .map_err(Error::http)?;
        if !response.status().is_success() {
            let body: Value = response.json().await.unwrap_or_default();
            let message = body["error"]["message"]
                .as_str()
                .unwrap_or("no reason given");
            return Err(Error::Core(message.to_owned()));
        }
        let body = response.text().await.map_err(Error::http)?;
        Ok(answers(&body))
    }

    /// Takes one update: an update of anyone but the owner, or one taken before, does nothing.
    async fn take(&self, receipts: &mut Receipts, update: Update) -> Result<(), Error> {
        let Some(message) = update.message else {
            return Ok(());
        };
        if message.from.map(|user| user.id) != Some(self.config.owner) {
            return Ok(());
        }
        let Some(text) = message.text else {
            return Ok(());
        };
        if !receipts.take(update.update_id)? {
            return Ok(());
        }
        let answers = match self.talk(&text).await {
            Ok(answers) => answers,
            Err(error) => vec![error.to_string()],
        };
        for answer in answers {
            self.send(message.chat.id, &answer).await?;
        }
        Ok(())
    }
}

/// The text of each `assistant.completed` and `error` frame of a talk response, in order.
fn answers(body: &str) -> Vec<String> {
    let mut answers = Vec::new();
    for block in body.split("\n\n") {
        let field = |name: &str| block.lines().find_map(|line| line.strip_prefix(name));
        let (Some(event), Some(data)) = (field("event: "), field("data: ")) else {
            continue;
        };
        let key = match event {
            "assistant.completed" => "content",
            "error" => "message",
            _ => continue,
        };
        let data: Value = serde_json::from_str(data).unwrap_or_default();
        if let Some(text) = data[key].as_str().filter(|text| !text.trim().is_empty()) {
            answers.push(text.to_owned());
        }
    }
    answers
}

/// The text in parts of at most MAX_MESSAGE_UTF16 code units, in order, cut only between characters.
fn split(text: &str) -> Vec<&str> {
    let mut parts = Vec::new();
    let (mut start, mut units) = (0, 0);
    for (index, character) in text.char_indices() {
        if units + character.len_utf16() > MAX_MESSAGE_UTF16 {
            parts.push(&text[start..index]);
            (start, units) = (index, 0);
        }
        units += character.len_utf16();
    }
    parts.push(&text[start..]);
    parts
}

async fn run(config: Config) -> Result<Infallible, Error> {
    let bot_token = required("TELEGRAM_BOT_TOKEN")?;
    let client = Client {
        http: reqwest::Client::builder().build().map_err(Error::http)?,
        bot: format!("{}/bot{bot_token}", config.bot_api.trim_end_matches('/')),
        app_token: required("LINA_APP_TOKEN")?,
        config,
    };
    let mut receipts = Receipts::load(&client.config.receipts)?;
    eprintln!("lina-telegram: polling");
    let mut offset = None;
    loop {
        let updates = match client.updates(offset).await {
            Ok(updates) => updates,
            Err(error) => {
                eprintln!("lina-telegram: {error}");
                tokio::time::sleep(RETRY).await;
                continue;
            }
        };
        for update in updates {
            offset = Some(update.update_id + 1);
            match client.take(&mut receipts, update).await {
                // The next poll would confirm an update that ran no turn, so the client stops before it.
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
    match config(&args) {
        Ok(config) => {
            let Err(error) = run(config).await;
            eprintln!("lina-telegram: {error}");
        }
        Err(error) => eprintln!("lina-telegram: {error}"),
    }
    ExitCode::FAILURE
}
