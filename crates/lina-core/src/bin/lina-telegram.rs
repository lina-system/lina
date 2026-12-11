//! Thin Telegram test client for the talk route (lina#1128): long-polls the test bot, posts
//! owner messages to `POST /api/lina/agents/{agent}/talk`, and sends replies back to the chat.

use std::collections::BTreeMap;
use std::convert::Infallible;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use std::{env, fs};

use serde_json::{Value, json};

const USAGE: &str = "usage: lina-telegram --core <url of /api/lina> --agent <agent> \
--owner <telegram user id> --receipts <file> [--bot-api <url>]";
const DEFAULT_BOT_API: &str = "https://api.telegram.org";
const MAX_MESSAGE_UTF16: usize = 4096;
/// Bot API drops unconfirmed updates after 24h; update ids can reset after silence, so a
/// high-water mark is unsafe.
const RECEIPT_LIFE: Duration = Duration::from_secs(24 * 60 * 60);
const POLL_SECONDS: u64 = 30;
const RETRY: Duration = Duration::from_secs(1);

#[derive(Debug, thiserror::Error)]
enum Error {
    #[error("{USAGE}")]
    Usage,
    #[error("{0} must be set")]
    Unset(&'static str),
    /// Bot API URLs carry the bot token, so `without_url()` strips it before logging.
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

struct Receipts {
    path: PathBuf,
    taken: BTreeMap<i64, u64>,
}

impl Receipts {
    fn load(path: &Path) -> Result<Self, Error> {
        let taken = match fs::read(path) {
            Ok(bytes) => serde_json::from_slice(&bytes).unwrap_or_default(),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => BTreeMap::new(),
            Err(e) => return Err(e.into()),
        };
        Ok(Self {
            path: path.to_owned(),
            taken,
        })
    }

    /// Records the update before work starts so a crash loses a reply rather than doubling it.
    fn take(&mut self, update_id: i64) -> Result<bool, Error> {
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs();
        self.taken
            .retain(|_, t| now.saturating_sub(*t) < RECEIPT_LIFE.as_secs());
        if self.taken.insert(update_id, now).is_some() {
            return Ok(false);
        }
        let tmp = self.path.with_extension("tmp");
        fs::write(&tmp, serde_json::to_vec(&self.taken).unwrap_or_default())?;
        fs::rename(&tmp, &self.path)?;
        Ok(true)
    }
}

struct Client {
    http: reqwest::Client,
    /// `<bot api>/bot<token>`; never printed.
    bot: String,
    app_token: String,
    config: Config,
}

impl Client {
    async fn bot_api(
        &self,
        method: &'static str,
        body: Value,
        timeout: Duration,
    ) -> Result<Value, Error> {
        loop {
            let resp = self
                .http
                .post(format!("{}/{method}", self.bot))
                .json(&body)
                .timeout(timeout)
                .send()
                .await
                .map_err(Error::http)?;
            let mut reply: Value = resp.json().await.map_err(Error::http)?;
            if reply["ok"].as_bool() == Some(true) && !reply["result"].is_null() {
                return Ok(reply["result"].take());
            }
            // Retry flood-controlled calls after `retry_after` so no reply part is lost.
            if let Some(secs) = reply["parameters"]["retry_after"].as_u64() {
                tokio::time::sleep(Duration::from_secs(secs)).await;
                continue;
            }
            return Err(Error::Refused {
                method,
                description: reply["description"].as_str().unwrap_or_default().to_owned(),
            });
        }
    }

    async fn talk(&self, text: &str) -> Result<Vec<String>, Error> {
        let url = format!("{}/agents/{}/talk", self.config.core, self.config.agent);
        let resp = self
            .http
            .post(url)
            .header("x-lina-token", &self.app_token)
            .header("x-lina-client", "telegram")
            .json(&json!({"parts": [{"type": "text", "text": text}]}))
            .send()
            .await
            .map_err(Error::http)?;
        if !resp.status().is_success() {
            let body: Value = resp.json().await.unwrap_or_default();
            let msg = body["error"]["message"]
                .as_str()
                .unwrap_or("no reason given");
            return Err(Error::Core(msg.to_owned()));
        }
        Ok(answers(&resp.text().await.map_err(Error::http)?))
    }

    async fn take(&self, receipts: &mut Receipts, update: &Value) -> Result<(), Error> {
        let Some(id) = update["update_id"].as_i64() else {
            return Ok(());
        };
        let msg = &update["message"];
        if msg["from"]["id"].as_i64() != Some(self.config.owner) {
            return Ok(());
        }
        let (Some(chat), Some(text)) = (msg["chat"]["id"].as_i64(), msg["text"].as_str()) else {
            return Ok(());
        };
        if !receipts.take(id)? {
            return Ok(());
        }
        let replies = self
            .talk(text)
            .await
            .unwrap_or_else(|e| vec![e.to_string()]);
        for reply in replies {
            for part in split(&reply) {
                let body = json!({"chat_id": chat, "text": part});
                self.bot_api("sendMessage", body, Duration::from_secs(30))
                    .await?;
            }
        }
        Ok(())
    }
}

fn answers(body: &str) -> Vec<String> {
    body.split("\n\n")
        .filter_map(|block| {
            let field = |name: &str| block.lines().find_map(|l| l.strip_prefix(name));
            let key = match field("event: ")? {
                "assistant.completed" => "content",
                "error" => "message",
                _ => return None,
            };
            let data: Value = serde_json::from_str(field("data: ")?).unwrap_or_default();
            data[key]
                .as_str()
                .filter(|t| !t.trim().is_empty())
                .map(str::to_owned)
        })
        .collect()
}

fn split(text: &str) -> Vec<&str> {
    let (mut parts, mut start, mut units) = (Vec::new(), 0, 0);
    for (idx, ch) in text.char_indices() {
        if units + ch.len_utf16() > MAX_MESSAGE_UTF16 {
            parts.push(&text[start..idx]);
            (start, units) = (idx, 0);
        }
        units += ch.len_utf16();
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
