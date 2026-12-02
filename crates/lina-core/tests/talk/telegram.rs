//! The thin Telegram test client `lina-telegram` (lina#1128): the real binary against a fake Bot API and the core.

use std::fs::{self, File};
use std::net::TcpListener as StdListener;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use axum::extract::{Path, State};
use axum::routing::post;
use axum::{Json, Router};
use serde_json::{Value, json};

use super::{alpha, history, said};
use crate::magpie::{Magpie, Reply};
use crate::server::{Core, TOKEN};
use crate::support;

const BOT_TOKEN: &str = "123456:synthetic-bot-token";
const OWNER: i64 = 1001;
const STRANGER: i64 = 2002;
const CHAT: i64 = 3003;

/// What the fake Bot API holds: the updates Telegram has not had confirmed, every `getUpdates` offset in order, and
/// every message sent.
#[derive(Default)]
struct Bot {
    pending: Vec<Value>,
    offsets: Vec<Option<i64>>,
    sent: Vec<(i64, String)>,
}

/// A fake Bot API on a local port. `getUpdates` drops the updates its offset confirms, as Telegram does, and answers
/// the rest at once.
#[derive(Clone)]
struct BotApi {
    url: String,
    bot: Arc<Mutex<Bot>>,
}

async fn method(
    State(bot): State<Arc<Mutex<Bot>>>,
    Path((path, method)): Path<(String, String)>,
    Json(body): Json<Value>,
) -> Json<Value> {
    assert_eq!(path, format!("bot{BOT_TOKEN}"));
    let mut bot = bot.lock().unwrap();
    let result = match method.as_str() {
        "getUpdates" => {
            let offset = body["offset"].as_i64();
            bot.offsets.push(offset);
            let offset = offset.unwrap_or(i64::MIN);
            bot.pending
                .retain(|update| update["update_id"].as_i64() >= Some(offset));
            json!(bot.pending)
        }
        "sendMessage" => {
            let text = body["text"].as_str().unwrap().to_owned();
            bot.sent.push((body["chat_id"].as_i64().unwrap(), text));
            json!({"message_id": bot.sent.len()})
        }
        _ => panic!("no Bot API method {method}"),
    };
    Json(json!({"ok": true, "result": result}))
}

impl BotApi {
    async fn start() -> Self {
        let bot = Arc::new(Mutex::new(Bot::default()));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let router = Router::new()
            .route("/{bot}/{method}", post(method))
            .with_state(Arc::clone(&bot));
        tokio::spawn(async move { axum::serve(listener, router).await });
        Self { url, bot }
    }

    /// Delivers an update with this text from this Telegram user, in the one chat.
    fn deliver(&self, update_id: i64, from: i64, text: &str) {
        self.bot.lock().unwrap().pending.push(json!({
            "update_id": update_id,
            "message": {
                "message_id": update_id,
                "date": 0,
                "chat": {"id": CHAT, "type": "private"},
                "from": {"id": from, "is_bot": false, "first_name": "Someone"},
                "text": text,
            },
        }));
    }

    fn sent(&self) -> Vec<(i64, String)> {
        self.bot.lock().unwrap().sent.clone()
    }

    fn offsets(&self) -> Vec<Option<i64>> {
        self.bot.lock().unwrap().offsets.clone()
    }
}

/// Waits until `done` holds.
async fn until(what: &str, done: impl Fn() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(30);
    while !done() {
        assert!(Instant::now() < deadline, "timed out waiting until {what}");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

/// An empty directory of this test under the target's temporary directory, for the client's receipts and log.
fn fresh(name: &str) -> PathBuf {
    let dir = std::path::Path::new(env!("CARGO_TARGET_TMPDIR")).join(name);
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir
}

/// `lina-telegram` against this Bot API and core, its stderr kept in a file; killed when dropped.
struct Client {
    child: Child,
    log: PathBuf,
}

impl Client {
    fn start(bot_api: &str, core: &Core, dir: &std::path::Path) -> Self {
        let log = dir.join("stderr");
        let core_url = core.agents.strip_suffix("/agents").unwrap();
        let child = Command::new(env!("CARGO_BIN_EXE_lina-telegram"))
            .args(["--core", core_url, "--agent", "alpha"])
            .args(["--owner", &OWNER.to_string(), "--bot-api", bot_api])
            .arg("--receipts")
            .arg(dir.join("receipts.json"))
            .env("TELEGRAM_BOT_TOKEN", BOT_TOKEN)
            .env("LINA_APP_TOKEN", TOKEN)
            .stdout(Stdio::null())
            .stderr(
                File::options()
                    .append(true)
                    .create(true)
                    .open(&log)
                    .unwrap(),
            )
            .spawn()
            .unwrap();
        Self { child, log }
    }

    fn log(&self) -> String {
        fs::read_to_string(&self.log).unwrap_or_default()
    }
}

impl Drop for Client {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

#[tokio::test]
async fn an_owner_message_is_one_turn_answered_once_across_restarts() {
    let database = support::database("telegram_one_turn");
    let dir = fresh("telegram_one_turn");
    alpha(&database);
    let magpie = Magpie::start(vec![Reply::Stream(vec!["Hello, owner.".into()], None)]);
    let bot = BotApi::start().await;
    let core = Core::start(&database, &magpie);
    let client = Client::start(&bot.url, &core, &dir);

    bot.deliver(7, OWNER, "Hi, Alpha.");
    until("the answer reaches the chat", || !bot.sent().is_empty()).await;

    assert_eq!(bot.sent(), [(CHAT, "Hello, owner.".to_owned())]);
    let kept = history(&core, "alpha").await;
    let messages = said(&kept);
    assert_eq!(messages.len(), 2, "{messages:?}");
    assert_eq!(messages[0].1, "user");
    assert!(
        messages[0].2.as_str().unwrap().ends_with("Hi, Alpha."),
        "{messages:?}"
    );
    assert_eq!(
        (&messages[1].1, &messages[1].2),
        (&json!("assistant"), &json!("Hello, owner."))
    );
    assert!(!kept.to_string().contains(BOT_TOKEN));

    // Telegram redelivers an update whose confirmation never landed; the restarted client and core leave it alone.
    drop(client);
    drop(core);
    let core = Core::start(&database, &magpie);
    let calls = bot.offsets().len();
    bot.deliver(7, OWNER, "Hi, Alpha.");
    let client = Client::start(&bot.url, &core, &dir);
    until("the redelivered update is confirmed", || {
        bot.offsets()[calls..].contains(&Some(8))
    })
    .await;

    assert_eq!(bot.sent().len(), 1);
    assert_eq!(magpie.requests().len(), 1);
    assert_eq!(said(&history(&core, "alpha").await).len(), 2);
    assert!(!client.log().contains(BOT_TOKEN));
}

#[tokio::test]
async fn a_long_answer_arrives_in_order_within_the_limit() {
    let database = support::database("telegram_long_answer");
    let dir = fresh("telegram_long_answer");
    alpha(&database);
    let answer = format!("{}{}", "🙂".repeat(3000), "x".repeat(3000));
    let magpie = Magpie::start(vec![Reply::Stream(vec![answer.clone()], None)]);
    let bot = BotApi::start().await;
    let core = Core::start(&database, &magpie);
    let _client = Client::start(&bot.url, &core, &dir);

    bot.deliver(1, OWNER, "Say a lot.");
    until("the whole answer reaches the chat", || {
        bot.sent().iter().map(|(_, text)| text.len()).sum::<usize>() == answer.len()
    })
    .await;

    let sent = bot.sent();
    assert!(sent.len() > 1, "{} messages", sent.len());
    assert!(
        sent.iter()
            .all(|(chat, text)| *chat == CHAT && text.encode_utf16().count() <= 4096)
    );
    let texts: Vec<&str> = sent.iter().map(|(_, text)| text.as_str()).collect();
    assert_eq!(texts.concat(), answer);
}

#[tokio::test]
async fn a_stranger_runs_no_turn() {
    let database = support::database("telegram_stranger");
    let dir = fresh("telegram_stranger");
    alpha(&database);
    let magpie = Magpie::start(vec![Reply::Stream(vec!["Hello, owner.".into()], None)]);
    let bot = BotApi::start().await;
    let core = Core::start(&database, &magpie);
    let _client = Client::start(&bot.url, &core, &dir);

    bot.deliver(1, STRANGER, "Hi, I am not the owner.");
    bot.deliver(2, OWNER, "Hi, Alpha.");
    until("the owner's answer reaches the chat", || {
        !bot.sent().is_empty()
    })
    .await;

    assert_eq!(bot.sent(), [(CHAT, "Hello, owner.".to_owned())]);
    assert_eq!(magpie.requests().len(), 1);
    let messages = said(&history(&core, "alpha").await);
    assert_eq!(messages.len(), 2, "{messages:?}");
    assert!(
        messages[0].2.as_str().unwrap().ends_with("Hi, Alpha."),
        "{messages:?}"
    );
}

#[tokio::test]
async fn a_failed_bot_api_call_logs_no_token() {
    let database = support::database("telegram_no_token");
    let magpie = Magpie::start(vec![]);
    let core = Core::start(&database, &magpie);
    // A port nobody listens on, so every call fails to connect.
    let dir = fresh("telegram_no_token");
    let dead = StdListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap();
    let client = Client::start(&format!("http://{dead}"), &core, &dir);

    until("a failed call is logged", || {
        client
            .log()
            .lines()
            .filter(|line| line.contains("error"))
            .count()
            >= 2
    })
    .await;

    let log = client.log();
    assert!(!log.contains(BOT_TOKEN), "{log}");
    assert!(!log.contains("synthetic-bot-token"), "{log}");
}
