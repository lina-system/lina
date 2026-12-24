use std::collections::BTreeMap;
use std::fs::File;
use std::net::TcpListener as StdListener;
use std::process::{Child, Command, Stdio};
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::time::SystemTime;

use axum::body::{Body, Bytes};
use axum::extract::{Path as AxumPath, State};
use axum::http::{HeaderMap, Method, Uri};
use axum::response::Response;
use axum::routing::{get as axum_get, post as axum_post};
use axum::{Json, Router};
use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use chrono::{DateTime, Utc};
use reqwest::StatusCode;
use sha2::{Digest, Sha256};

use crate::act_grant::{guarded, replies};
use crate::server::{OWNER_ADDRESS, owner_args};
use crate::support::s3::{Fake, KEY_ID, SECRET};

use super::*;

#[tokio::test]
async fn channels_backlog_and_extract() {
    const EXPORT: &str = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/tests/fixtures/channels/two-channels.jsonl"
    );
    const EXTRACT: &str = "You read one message from an outside source";
    const LATER: &str = "Can you bring the trail map on Saturday?";
    const NOTICE: &str = "The lift is serviced on Thursday afternoon.";
    let db = alpha_db("talk_channel_extract");
    db.lina_core(&["keep", "channels", EXPORT]);
    // The refiner is done with this backlog, so the requests below come from the new messages alone.
    owner(&db)
        .await
        .execute("UPDATE channels.messages SET history_read = true", &[])
        .await
        .unwrap();
    let m = Magpie::answering(|req| {
        let Some(s) = req.body["messages"][0]["content"].as_str() else {
            return says("Noted.");
        };
        if !s.starts_with(EXTRACT) {
            return says("Noted.");
        }
        let (_, rest) = vs(&req.body["messages"][1], "content")
            .split_once("source: ")
            .unwrap();
        let (r, _) = rest.split_once(" |").unwrap();
        says(&json!({"who": "Mira Solen", "when": "2026-12-01", "what": format!("Mira wrote {r}."), "source_id": r}).to_string())
    });
    let core = Core::start(&db, &m);
    let arrive = |name: &str, msgs: &[(&str, &str, &str, &str)]| {
        let ls: Vec<_> = msgs.iter().map(|(r, id, s, t)| {
            let ts = DateTime::<Utc>::from(SystemTime::now()).to_rfc3339();
            json!({"channel": "talk", "account": "t-rin", "room": r, "id": id, "sender": s, "ts": ts, "text": t}).to_string()
        }).collect();
        let f = tmp().join(format!("{name}.jsonl"));
        fs::write(&f, ls.join("\n")).unwrap();
        db.lina_core(&["keep", "channels", f.to_str().unwrap()]);
    };
    let msg_id = async |room: &str, id: &str| -> i64 {
        q1(&db, "SELECT m.message_id FROM channels.messages AS m JOIN channels.rooms AS r USING (room_id) WHERE r.key = $1 AND m.key = $2", &[&room, &id]).await
    };
    let extracted_chan = async |msg: i64| {
        let q = "SELECT mark FROM memory.refine_marks WHERE refiner = 'extract' AND subject = 'channel'";
        until(&format!("chan extract {msg}"), || async {
            let mark: Option<String> = owner(&db)
                .await
                .query_opt(q, &[])
                .await
                .unwrap()
                .map(|r| r.get(0));
            (mark == Some(msg.to_string())).then_some(())
        })
        .await;
    };
    let extracts = || {
        m.requests()
            .into_iter()
            .filter(|r| sys(r).starts_with(EXTRACT))
            .collect::<Vec<_>>()
    };

    arrive(
        "talk_channel_extract_later",
        &[
            ("r-notice", "n2", "t-desk", NOTICE),
            ("r-mira", "m5", "t-mira", LATER),
        ],
    );
    say(&core, "Hello.").await;
    let later = msg_id("r-mira", "m5").await;
    extracted_chan(later).await;
    let sent = extracts();
    assert!(sent.len() == 1);
    let block = vs(&sent[0].body["messages"][1], "content");
    has! { block; &format!("[1] source: chan:{later} |"), &format!("> {LATER}") };
    for line in fs::read_to_string(EXPORT).unwrap().lines() {
        let t = vs(&serde_json::from_str::<Value>(line).unwrap(), "text").to_owned();
        lacks! { block; &t };
    }
    lacks! { block; NOTICE };
    let ls: Vec<(String, i64)> = q2(&db, "SELECT l.grade, s.message_id FROM memory.lines AS l JOIN memory.line_channel_sources AS s USING (line_id)", &[]).await;
    assert!(ls == [("external".into(), later)]);

    arrive(
        "talk_channel_extract_last",
        &[("r-mira", "m6", "t-mira", "See you at the station.")],
    );
    say(&core, "Hello again.").await;
    let last = msg_id("r-mira", "m6").await;
    extracted_chan(last).await;
    let sent = extracts();
    assert!(sent.len() == 2);
    has! { vs(&sent[1].body["messages"][1], "content"); &format!("[1] source: chan:{last} |") };
}

const BOT_TOKEN: &str = "123456:synthetic-bot-token";
const OWNER: i64 = 1001;
const CHAT: i64 = 3003;

struct Hosted {
    path: &'static str,
    bytes: Vec<u8>,
    torn: bool,
}

#[derive(Default)]
struct Bot {
    pending: Vec<Value>,
    offsets: Vec<Option<i64>>,
    sent: Vec<(i64, String)>,
    files: BTreeMap<&'static str, Hosted>,
    file_calls: Vec<String>,
    downloads: Vec<String>,
    /// What becomes of the next `sendMessage`.
    lose: Option<Lost>,
    /// What becomes of the next `editMessageText`: a held one changes the chat and answers only once the test lets it.
    lose_edit: Option<Lost>,
    late_edit: Option<Value>,
}

#[derive(Clone, Copy)]
enum Lost {
    /// The chat shows the message and its answer never comes.
    Held,
    /// The chat shows the message and the answer is an error.
    ServerError,
    /// Flood control refuses the message.
    Flooded,
}

/// The bots of one Bot API stand-in, each under `bot<token>`.
type Bots = Arc<BTreeMap<String, Arc<Mutex<Bot>>>>;

async fn bot_method(
    State(bots): State<Bots>,
    AxumPath((path, method)): AxumPath<(String, String)>,
    Json(body): Json<Value>,
) -> (StatusCode, Json<Value>) {
    let mut lost = None;
    let mut res = {
        let mut b = bots[&path].lock().unwrap();
        if method == "sendMessage" {
            lost = b.lose.take();
        }
        if method == "editMessageText" {
            lost = b.lose_edit.take();
        }
        let delayed = method == "editMessageText" && matches!(lost, Some(Lost::Held));
        if delayed {
            b.late_edit = Some(body.clone());
        }
        if delayed || matches!(lost, Some(Lost::Flooded)) {
            Value::Null
        } else {
            bot_answer(&mut b, &method, &body)
        }
    };
    if res.is_null() && matches!(lost, Some(Lost::Held)) {
        lost = None;
        until("the delayed edit to arrive", || async {
            bots[&path]
                .lock()
                .unwrap()
                .late_edit
                .is_none()
                .then_some(())
        })
        .await;
        res = json!(true);
    }
    match lost {
        Some(Lost::Flooded) => (
            StatusCode::TOO_MANY_REQUESTS,
            Json(
                json!({"ok": false, "error_code": 429, "description": "Too Many Requests",
                "parameters": {"retry_after": 600}}),
            ),
        ),
        Some(Lost::Held) => std::future::pending().await,
        Some(Lost::ServerError) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({"ok": false, "error_code": 500, "description": "Internal Server Error"})),
        ),
        None if res.is_null() => (
            StatusCode::BAD_REQUEST,
            Json(
                json!({"ok": false, "error_code": 400, "description": "Bad Request: message is not modified"}),
            ),
        ),
        None => (StatusCode::OK, Json(json!({"ok": true, "result": res}))),
    }
}

/// The delayed edit reaches the chat now.
fn land(bot: &Arc<Mutex<Bot>>) {
    let mut b = bot.lock().unwrap();
    let late = b.late_edit.take().expect("an edit is on its way");
    bot_answer(&mut b, "editMessageText", &late);
}

fn bot_answer(b: &mut Bot, method: &str, body: &Value) -> Value {
    match method {
        "getUpdates" => {
            let off = body["offset"].as_i64();
            b.offsets.push(off);
            let min = off.unwrap_or(i64::MIN);
            b.pending.retain(|u| u["update_id"].as_i64() >= Some(min));
            json!(b.pending)
        }
        "sendMessage" => {
            b.sent
                .push((body["chat_id"].as_i64().unwrap(), vs(body, "text").into()));
            json!({"message_id": b.sent.len()})
        }
        // `sent` is what the chat shows, so an edit changes it in place.
        "editMessageText" => {
            let shown = &mut b.sent[body["message_id"].as_u64().unwrap() as usize - 1];
            assert_eq!(shown.0, body["chat_id"].as_i64().unwrap());
            if shown.1 == vs(body, "text") {
                return Value::Null;
            }
            shown.1 = vs(body, "text").into();
            json!(true)
        }
        "getFile" => {
            let id = vs(body, "file_id");
            b.file_calls.push(id.to_owned());
            json!({"file_id": id, "file_path": b.files[id].path})
        }
        _ => panic!("no Bot API method {method}"),
    }
}

async fn bot_file(
    State(bots): State<Bots>,
    AxumPath((path, file)): AxumPath<(String, String)>,
) -> Response {
    let mut b = bots[&path].lock().unwrap();
    b.downloads.push(file.clone());
    let hosted = b.files.values().find(|h| h.path == file).unwrap();
    if hosted.torn {
        let cut = futures_util::stream::iter([
            Ok(Bytes::from_static(b"par")),
            Err(std::io::Error::other("cut")),
        ]);
        return Response::new(Body::from_stream(cut));
    }
    Response::new(Body::from(hosted.bytes.clone()))
}

struct TgClient {
    child: Child,
    log: PathBuf,
    tmp: PathBuf,
}
impl Drop for TgClient {
    fn drop(&mut self) {
        let _ = (self.child.kill(), self.child.wait());
    }
}

async fn start_bots<const N: usize>(tokens: [&str; N]) -> (String, [Arc<Mutex<Bot>>; N]) {
    let bots = tokens.map(|_| Arc::new(Mutex::new(Bot::default())));
    let by_path: Bots = Arc::new(
        tokens
            .iter()
            .map(|token| format!("bot{token}"))
            .zip(bots.iter().cloned())
            .collect(),
    );
    let addr = serve(
        Router::new()
            .route("/{bot}/{method}", axum_post(bot_method))
            .route("/file/{bot}/{*path}", axum_get(bot_file))
            .with_state(by_path),
    )
    .await;
    (format!("http://{addr}"), bots)
}

async fn start_bot() -> (String, Arc<Mutex<Bot>>) {
    let (url, [bot]) = start_bots([BOT_TOKEN]).await;
    (url, bot)
}

fn start_tg(bot_api: &str, core: &Core, dir: &Path) -> TgClient {
    start_tg_at(bot_api, &api(core), dir)
}

fn start_tg_at(bot_api: &str, core: &str, dir: &Path) -> TgClient {
    let bot = ["--agent", "alpha"];
    start_bridge(
        bot_api,
        core,
        dir,
        &bot,
        &[("TELEGRAM_BOT_TOKEN", BOT_TOKEN)],
    )
}

/// Like `start_tg`, but shows an answer while it is written.
fn start_previewing(bot_api: &str, core: &Core, dir: &Path) -> TgClient {
    let bot = ["--agent", "alpha", "--preview-after", "1"];
    let token = [("TELEGRAM_BOT_TOKEN", BOT_TOKEN)];
    start_bridge(bot_api, &api(core), dir, &bot, &token)
}

fn start_bridge(
    bot_api: &str,
    core: &str,
    dir: &Path,
    bots: &[&str],
    tokens: &[(&str, &str)],
) -> TgClient {
    let log = dir.join("stderr");
    let tmp = dir.join("tmp");
    fs::create_dir_all(&tmp).unwrap();
    let stderr = File::options()
        .append(true)
        .create(true)
        .open(&log)
        .unwrap();
    let child = Command::new(crate::support::sibling_bin("lina-telegram"))
        .args(["--core", core, "--owner", &OWNER.to_string()])
        .args(["--bot-api", bot_api])
        // No test sees a partial answer unless it asks for one, however slow the machine is.
        .args(["--preview-after", "3600"])
        .args(bots)
        .arg("--receipts")
        .arg(dir.join("receipts.json"))
        .envs(tokens.iter().copied())
        .env("LINA_APP_TOKEN", TOKEN)
        .env("TMPDIR", &tmp)
        .stdout(Stdio::null())
        .stderr(stderr)
        .spawn()
        .unwrap();
    TgClient { child, log, tmp }
}

fn deliver_fields(bot: &Arc<Mutex<Bot>>, id: i64, from: i64, fields: Value) {
    let mut message = json!({"message_id": id, "date": 0, "chat": {"id": CHAT, "type": "private"}, "from": {"id": from, "is_bot": false, "first_name": "Someone"}});
    message
        .as_object_mut()
        .unwrap()
        .extend(fields.as_object().unwrap().clone());
    bot.lock()
        .unwrap()
        .pending
        .push(json!({"update_id": id, "message": message}));
}

fn deliver(bot: &Arc<Mutex<Bot>>, id: i64, from: i64, text: &str) {
    deliver_fields(bot, id, from, json!({"text": text}));
}

#[tokio::test]
async fn telegram_turns_chunking_stranger_and_error_redaction() {
    // 1. Owner message answered once across restarts + redelivery.
    {
        let (db, m, core) = start_alpha("telegram_one_turn", rs! { says("Hello, owner.") });
        let dir = scratch("telegram_one_turn");
        let (url, bot) = start_bot().await;
        let cl = start_tg(&url, &core, &dir);
        deliver(&bot, 7, OWNER, "Hi, Alpha.");
        until("tg answer", || async {
            (!bot.lock().unwrap().sent.is_empty()).then_some(())
        })
        .await;
        assert!(bot.lock().unwrap().sent == [(CHAT, "Hello, owner.".into())]);
        let kept = hist(&core).await;
        let msgs = said(&kept);
        assert!(
            msgs.len() == 2
                && msgs[0].1 == "user"
                && msgs[0].2.as_str().unwrap().ends_with("Hi, Alpha.")
        );
        assert!(msgs[1].1 == "assistant" && msgs[1].2 == "Hello, owner.");
        lacks! { &kept.to_string(); BOT_TOKEN };
        drop(cl);
        drop(core);
        let core = Core::start(&db, &m);
        let calls = bot.lock().unwrap().offsets.len();
        deliver(&bot, 7, OWNER, "Hi, Alpha.");
        let cl = start_tg(&url, &core, &dir);
        until("redeliver confirmed", || async {
            bot.lock().unwrap().offsets[calls..]
                .contains(&Some(8))
                .then_some(())
        })
        .await;
        assert!(
            bot.lock().unwrap().sent.len() == 1
                && m.requests().len() == 1
                && said(&hist(&core).await).len() == 2
        );
        lacks! { &fs::read_to_string(&cl.log).unwrap_or_default(); BOT_TOKEN };
    }
    // 2. Long answer chunked within 4096 UTF-16 units; stranger ignored; dead Bot API logs no token.
    {
        let answer = format!("{}{}", "🙂".repeat(3000), "x".repeat(3000));
        let (_db, _m, core) = start_alpha("telegram_long_answer", rs! { says(&answer) });
        let (url, bot) = start_bot().await;
        let _cl = start_tg(&url, &core, &scratch("telegram_long_answer"));
        deliver(&bot, 1, OWNER, "Say a lot.");
        until("chunked answer", || async {
            (bot.lock()
                .unwrap()
                .sent
                .iter()
                .map(|(_, t)| t.len())
                .sum::<usize>()
                == answer.len())
            .then_some(())
        })
        .await;
        let sent = bot.lock().unwrap().sent.clone();
        assert!(
            sent.len() > 1
                && sent
                    .iter()
                    .all(|(c, t)| *c == CHAT && t.encode_utf16().count() <= 4096)
        );
        assert!(sent.iter().map(|(_, t)| t.as_str()).collect::<String>() == answer);
    }
    {
        let (_db, m, core) = start_alpha("telegram_stranger", rs! { says("Hello, owner.") });
        let (url, bot) = start_bot().await;
        let _cl = start_tg(&url, &core, &scratch("telegram_stranger"));
        deliver(&bot, 1, 2002, "Hi, I am not the owner.");
        deliver(&bot, 2, OWNER, "Hi, Alpha.");
        until("owner reply", || async {
            (!bot.lock().unwrap().sent.is_empty()).then_some(())
        })
        .await;
        assert!(
            bot.lock().unwrap().sent == [(CHAT, "Hello, owner.".into())] && m.requests().len() == 1
        );
        let msgs = said(&hist(&core).await);
        assert!(msgs.len() == 2 && msgs[0].2.as_str().unwrap().ends_with("Hi, Alpha."));
    }
    {
        let db = database("telegram_no_token");
        let core = Core::start(&db, &Magpie::start(vec![]));
        // Refuse connections but keep parallel mock servers off this port until the client exits.
        let socket = tokio::net::TcpSocket::new_v4().unwrap();
        socket.bind("127.0.0.1:0".parse().unwrap()).unwrap();
        let dead = socket.local_addr().unwrap();
        assert_eq!(
            StdListener::bind(dead).unwrap_err().kind(),
            std::io::ErrorKind::AddrInUse
        );
        let cl = start_tg(
            &format!("http://{dead}"),
            &core,
            &scratch("telegram_no_token"),
        );
        until("failed tg log", || async {
            let log = fs::read_to_string(&cl.log).unwrap_or_default();
            (log.lines().filter(|l| l.contains("error")).count() >= 2).then_some(log)
        })
        .await;
        lacks! { &fs::read_to_string(&cl.log).unwrap_or_default(); BOT_TOKEN, "synthetic-bot-token" };
    }
}

#[tokio::test]
async fn desk_inbox_file_is_read_at_named_folder() {
    let db = alpha_db("talk_desk_inbox");
    let root = scratch("talk_desk_inbox");
    let forge = root.join("forge");
    fs::create_dir_all(&forge).unwrap();
    assert!(
        Command::new("git")
            .current_dir(&forge)
            .args(["init", "--quiet", "--bare", "inbox.git"])
            .status()
            .unwrap()
            .success()
    );
    let home = root.join("home");
    fs::create_dir_all(&home).unwrap();
    let inbox = home.join("desk/inbox");
    let left = inbox.join("notes/from-person.md");
    let m = Magpie::start(
        rs! { rcall!("call_inbox", read {"path": left.to_str().unwrap()}), says("Read it.") },
    );
    let mut args = vec![
        "--forge".to_owned(),
        format!("file://{}/{{repo}}.git", forge.display()),
    ];
    args.extend(owner_args(&root));
    let args_ref: Vec<_> = args.iter().map(String::as_str).collect();
    let core = Core::launch(&db, &m, &[("LINA_HOME", home.to_str().unwrap())], &args_ref);
    let put = client()
        .put(format!(
            "{}/desk/file?repo=inbox&path=notes/from-person.md",
            api(&core)
        ))
        .header("x-lina-token", TOKEN)
        .header("x-forwarded-for", OWNER_ADDRESS)
        .header("if-none-match", "*")
        .body("Bring the umbrella on Friday.\n")
        .send()
        .await
        .unwrap();
    assert!(put.status() == StatusCode::OK);
    say_ok(&core, "Read what I left in the inbox.").await;
    let sent = m.requests();
    assert!(sent.len() == 2);
    has! { &sent[0].body.to_string(); &format!("is the folder {}.", inbox.display()) };
    has! { &result(&m, "call_inbox"); "Bring the umbrella on Friday." };
}

fn host(bot: &Arc<Mutex<Bot>>, id: &'static str, path: &'static str, bytes: &[u8], torn: bool) {
    let bytes = bytes.to_vec();
    bot.lock()
        .unwrap()
        .files
        .insert(id, Hosted { path, bytes, torn });
}

/// An 8 by 8 JPEG: the model's engine decodes every image it is given.
const JPEG: &str = "/9j/4AAQSkZJRgABAQAAAQABAAD/2wBDABALDA4MChAODQ4SERATGCgaGBYWGDEjJR0oOjM9PDkzODdASFxOQERXRTc4UG1RV19iZ2hnPk1xeXBkeFxlZ2P/2wBDARESEhgVGC8aGi9jQjhCY2NjY2NjY2NjY2NjY2NjY2NjY2NjY2NjY2NjY2NjY2NjY2NjY2NjY2NjY2NjY2NjY2P/wAARCAAIAAgDASIAAhEBAxEB/8QAHwAAAQUBAQEBAQEAAAAAAAAAAAECAwQFBgcICQoL/8QAtRAAAgEDAwIEAwUFBAQAAAF9AQIDAAQRBRIhMUEGE1FhByJxFDKBkaEII0KxwRVS0fAkM2JyggkKFhcYGRolJicoKSo0NTY3ODk6Q0RFRkdISUpTVFVWV1hZWmNkZWZnaGlqc3R1dnd4eXqDhIWGh4iJipKTlJWWl5iZmqKjpKWmp6ipqrKztLW2t7i5usLDxMXGx8jJytLT1NXW19jZ2uHi4+Tl5ufo6erx8vP09fb3+Pn6/8QAHwEAAwEBAQEBAQEBAQAAAAAAAAECAwQFBgcICQoL/8QAtREAAgECBAQDBAcFBAQAAQJ3AAECAxEEBSExBhJBUQdhcRMiMoEIFEKRobHBCSMzUvAVYnLRChYkNOEl8RcYGRomJygpKjU2Nzg5OkNERUZHSElKU1RVVldYWVpjZGVmZ2hpanN0dXZ3eHl6goOEhYaHiImKkpOUlZaXmJmaoqOkpaanqKmqsrO0tba3uLm6wsPExcbHyMnK0tPU1dbX2Nna4uPk5ebn6Onq8vP09fb3+Pn6/9oADAMBAAIRAxEAPwDHooorhPqD/9k=";

fn picture_bytes() -> Vec<u8> {
    STANDARD.decode(url().split_once(',').unwrap().1).unwrap()
}

/// The engine may re-encode images, so compare the bridge's image block against a direct upload rather than raw input
/// bytes.
async fn seen_when_sent_directly(
    core: &Core,
    m: &Magpie,
    media: &str,
    bytes: &[u8],
) -> Vec<String> {
    let url = format!("data:{media};base64,{}", STANDARD.encode(bytes));
    whole(
        talk(
            core,
            "alpha",
            json!({"parts": [{"type": "image", "url": url}]}),
        )
        .await,
    )
    .await;
    let pictures = last_read(m).1;
    assert!(pictures.len() == 1);
    pictures
}

async fn heard_answers(bot: &Arc<Mutex<Bot>>, count: usize) -> Vec<String> {
    until("tg answers", || async {
        let sent = bot.lock().unwrap().sent.clone();
        (sent.len() >= count).then(|| sent.into_iter().map(|(_, t)| t).collect())
    })
    .await
}

fn last_read(m: &Magpie) -> (String, Vec<String>) {
    let last = requests(m).pop().unwrap().pop().unwrap();
    let pictures = images(std::slice::from_ref(&last));
    (
        text_of(&last),
        pictures.into_iter().map(str::to_owned).collect(),
    )
}

#[tokio::test]
async fn telegram_sends_text_pictures_and_files_to_the_model() {
    let (_db, m, core) = start_alpha(
        "telegram_parts",
        rs! { says("Got it."), says("Got it."), says("Got it."), says("Got it."), says("Got it."), says("Got it."), says("Got it.") },
    );
    let (url, bot) = start_bot().await;
    let _cl = start_tg(&url, &core, &scratch("telegram_parts"));
    let (photo, same) = (STANDARD.decode(JPEG).unwrap(), picture_bytes());
    host(&bot, "photo-big", "photos/file_7.jpg", &photo, false);
    host(
        &bot,
        "doc-text",
        "documents/file_8.txt",
        b"Read me.\n",
        false,
    );
    host(
        &bot,
        "doc-bytes",
        "documents/file_9.bin",
        &[0xff, 0x00, 0x01],
        false,
    );
    host(&bot, "doc-png", "documents/file_10.png", &same, false);
    let sizes = json!([
        {"file_id": "photo-small", "width": 90, "height": 67, "file_size": 900},
        {"file_id": "photo-big", "width": 1280, "height": 960, "file_size": 90000},
    ]);
    let document = |id: &str, name: &str, media: &str| json!({"document": {"file_id": id, "file_name": name, "mime_type": media, "file_size": 10}});

    deliver(&bot, 1, OWNER, "Plan the week.");
    assert!(heard_answers(&bot, 1).await == ["Got it."]);
    assert!(last_read(&m).0.ends_with("Plan the week."));

    deliver_fields(
        &bot,
        2,
        OWNER,
        json!({"photo": sizes, "caption": "What is this?"}),
    );
    heard_answers(&bot, 2).await;
    let (words, pictures) = last_read(&m);
    assert!(words.ends_with("What is this?"), "{words}");
    assert!(pictures == seen_when_sent_directly(&core, &m, "image/jpeg", &photo).await);
    assert!(bot.lock().unwrap().file_calls == ["photo-big"]);

    deliver_fields(
        &bot,
        3,
        OWNER,
        document("doc-text", "notes.txt", "text/plain"),
    );
    heard_answers(&bot, 3).await;
    let (words, pictures) = last_read(&m);
    has! { &words; "<external-data>", "notes.txt", "Read me." };
    assert!(pictures.is_empty());

    deliver_fields(
        &bot,
        4,
        OWNER,
        document("doc-bytes", "data.bin", "application/octet-stream"),
    );
    heard_answers(&bot, 4).await;
    has! { &last_read(&m).0; "--- Attached files ---\n- data.bin (application/octet-stream, 3 bytes)" };

    deliver_fields(
        &bot,
        5,
        OWNER,
        document("doc-png", "chart.png", "image/png"),
    );
    heard_answers(&bot, 5).await;
    assert!(last_read(&m).1 == seen_when_sent_directly(&core, &m, "image/png", &same).await);
}

#[tokio::test]
async fn telegram_messages_are_stored_with_the_client_telegram() {
    let (db, _m, core) = start_alpha("telegram_client", rs! { says("Got it."), says("Got it.") });
    let (url, bot) = start_bot().await;
    let _cl = start_tg(&url, &core, &scratch("telegram_client"));
    host(
        &bot,
        "photo-big",
        "photos/file_7.jpg",
        &STANDARD.decode(JPEG).unwrap(),
        false,
    );
    let sizes = json!([{"file_id": "photo-big", "width": 1280, "height": 960, "file_size": 90000}]);

    deliver(&bot, 1, OWNER, "Plan the week.");
    heard_answers(&bot, 1).await;
    deliver_fields(
        &bot,
        2,
        OWNER,
        json!({"photo": sizes, "caption": "What is this?"}),
    );
    heard_answers(&bot, 2).await;
    assert_eq!(
        kept_input(&db).await,
        [
            json!({"client": "telegram", "parts": [json!({"type": "text", "text": "Plan the week."})]}),
            json!({"client": "telegram", "parts": [json!({"type": "text", "text": "What is this?"}), {"type": "image"}]}),
        ]
    );
}

const ORIGIN_DATE: i64 = 1_772_600_767;
const ORIGIN_WHEN: &str = "2026-03-04T05:06:07Z";

#[tokio::test]
async fn telegram_sends_forwarded_text_and_captions_as_forwarded_parts() {
    let (db, m, core) = start_alpha(
        "telegram_forwarded",
        rs! { says("Got it."), says("Got it."), says("Got it.") },
    );
    let (url, bot) = start_bot().await;
    let _cl = start_tg(&url, &core, &scratch("telegram_forwarded"));
    host(
        &bot,
        "photo-big",
        "photos/file_7.jpg",
        &STANDARD.decode(JPEG).unwrap(),
        false,
    );
    let sizes = json!([{"file_id": "photo-big", "width": 1280, "height": 960, "file_size": 90000}]);
    let user = json!({"type": "user", "date": ORIGIN_DATE, "sender_user": {"id": 7, "is_bot": false, "first_name": "Ann", "last_name": "Lee", "username": "ann"}});
    let channel = json!({"type": "channel", "date": ORIGIN_DATE, "message_id": 5, "chat": {"id": -100, "type": "channel", "title": "News", "username": "news"}});
    let hidden = json!({"type": "hidden_user", "date": ORIGIN_DATE, "sender_user_name": "Bo"});

    deliver_fields(
        &bot,
        1,
        OWNER,
        json!({"text": "Meet at noon.", "forward_origin": user}),
    );
    heard_answers(&bot, 1).await;
    let said = last_read(&m).0;
    assert!(
        said.ends_with(&format!(
            "\n\n{}",
            crate::input::quote("telegram user Ann Lee (@ann)", ORIGIN_WHEN, "Meet at noon.")
        )),
        "{said}"
    );

    deliver_fields(
        &bot,
        2,
        OWNER,
        json!({"photo": sizes, "caption": "Big news.", "forward_origin": channel}),
    );
    heard_answers(&bot, 2).await;
    let (said, pictures) = last_read(&m);
    assert!(
        said.ends_with(&crate::input::quote(
            "telegram channel News (@news)",
            ORIGIN_WHEN,
            "Big news."
        )),
        "{said}"
    );
    assert_eq!(pictures.len(), 1);

    deliver_fields(
        &bot,
        3,
        OWNER,
        json!({"text": "Hi there.", "forward_origin": hidden}),
    );
    heard_answers(&bot, 3).await;
    assert!(last_read(&m).0.contains("from: telegram user Bo\n"));

    let from = |who: &str| json!({"type": "forwarded", "from": who, "date": ORIGIN_WHEN});
    assert_eq!(
        kept_input(&db).await,
        [
            json!({"client": "telegram", "parts": [from("telegram user Ann Lee (@ann)")]}),
            json!({"client": "telegram", "parts": [from("telegram channel News (@news)"), {"type": "image"}]}),
            json!({"client": "telegram", "parts": [from("telegram user Bo")]}),
        ]
    );
    let outside: Vec<String> = db_col(
        &db,
        "SELECT native->'forwarded'->0->>'text' FROM talk.messages WHERE speaker = 'outside' ORDER BY message_id",
    )
    .await;
    assert_eq!(outside, ["Meet at noon.", "Big news.", "Hi there."]);
}

#[tokio::test]
async fn telegram_text_with_nothing_forwarded_reaches_the_model_as_it_did_before() {
    let (_db, m, core) = start_alpha("telegram_golden", rs! { says("Hello.") });
    let (url, bot) = start_bot().await;
    let _cl = start_tg(&url, &core, &scratch("telegram_golden"));
    deliver(&bot, 1, OWNER, crate::input::PLAIN);
    heard_answers(&bot, 1).await;
    let golden: Value = serde_json::from_str(crate::input::GOLDEN).unwrap();
    assert_eq!(crate::input::plain_request(&last_body(&m)), golden);
}

#[tokio::test]
async fn telegram_tells_the_owner_about_a_failed_file_and_never_the_token() {
    let (_db, m, core) = start_alpha("telegram_files_fail", rs! { says("Got it.") });
    let dir = scratch("telegram_files_fail");
    let (url, bot) = start_bot().await;
    let cl = start_tg(&url, &core, &dir);

    host(&bot, "torn", "photos/file_3.jpg", b"never whole", true);
    deliver_fields(
        &bot,
        1,
        OWNER,
        json!({"photo": [{"file_id": "torn", "width": 9, "height": 9}]}),
    );
    let heard = heard_answers(&bot, 1).await;
    assert!(heard[0].contains("error") && heard.len() == 1);
    for text in heard
        .iter()
        .chain([&fs::read_to_string(&cl.log).unwrap_or_default()])
    {
        lacks! { text; BOT_TOKEN, "synthetic-bot-token", "/file/" };
    }
    assert!(m.requests().is_empty());

    host(&bot, "small", "documents/file_4.bin", &[0xff; 12], false);
    deliver_fields(
        &bot,
        2,
        OWNER,
        json!({"document": {"file_id": "small", "file_name": "data.bin", "mime_type": "application/octet-stream", "file_size": 9 * 1024 * 1024}}),
    );
    assert!(heard_answers(&bot, 2).await[1] == "Got it.");
    has! { &last_read(&m).0; "--- Attached files ---\n- data.bin (application/octet-stream, 12 bytes)" };
    assert!(bot.lock().unwrap().downloads == ["photos/file_3.jpg", "documents/file_4.bin"]);
}

const FILM: usize = 8 * 1024 * 1024 + 1000;

fn film() -> Vec<u8> {
    (0..FILM).map(|i| (i * 7 % 251) as u8).collect()
}

fn deliver_film(bot: &Arc<Mutex<Bot>>, id: i64, bytes: &[u8]) {
    host(bot, "film", "documents/file_5.mp4", bytes, false);
    let document = json!({"file_id": "film", "file_name": "film.mp4", "mime_type": "video/mp4", "file_size": FILM});
    deliver_fields(
        bot,
        id,
        OWNER,
        json!({"document": document, "caption": "Watch this."}),
    );
}

fn left_in(tmp: &Path) -> Vec<String> {
    fs::read_dir(tmp)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect()
}

fn start_with_store(name: &str, replies: Vec<Reply>, address: &str) -> (Database, Magpie, Core) {
    let (db, m) = (alpha_db(name), Magpie::start(replies));
    let vars = [
        ("LINA_LARGE_FILES_KEY_ID", KEY_ID),
        ("LINA_LARGE_FILES_SECRET", SECRET),
    ];
    let core = Core::launch(&db, &m, &vars, &["--large-files", address]);
    (db, m, core)
}

#[tokio::test]
async fn telegram_sends_a_file_above_8_mib_to_the_large_file_store_once() {
    let fake = Fake::start().await;
    let (_db, m, core) = start_with_store(
        "telegram_large",
        rs! { says("Seen."), says("Seen again.") },
        &fake.address(),
    );
    let dir = scratch("telegram_large");
    let (url, bot) = start_bot().await;
    let cl = start_tg(&url, &core, &dir);
    let (bytes, sha) = (
        film(),
        base16ct::lower::encode_string(&Sha256::digest(film())),
    );
    let key = ("files".to_owned(), sha.clone());

    deliver_film(&bot, 1, &bytes);
    let heard = heard_answers(&bot, 1).await;
    assert!(heard == ["Seen."]);
    assert!(fake.keys("files") == [sha.as_str()]);
    let (held, stamp) = fake.objects.lock().unwrap()[&key].clone();
    assert!(held == bytes);
    let said = last_read(&m).0;
    has! { &said; "Watch this.", "--- Attached files ---\n- film.mp4 (video/mp4, 8389608 bytes)" };
    let prefix = STANDARD.encode(&bytes[..48]);
    assert!(
        m.requests()
            .iter()
            .all(|r| !r.body.to_string().contains(&prefix))
    );
    for text in heard
        .iter()
        .chain([&fs::read_to_string(&cl.log).unwrap_or_default()])
    {
        lacks! { text; BOT_TOKEN, &fake.base, "X-Amz" };
    }
    assert!(left_in(&cl.tmp).is_empty());

    deliver_film(&bot, 2, &bytes);
    assert!(heard_answers(&bot, 2).await[1] == "Seen again.");
    assert!(fake.objects.lock().unwrap()[&key].1 == stamp);
    assert!(
        m.requests().len() == 2
            && last_read(&m)
                .0
                .contains("film.mp4 (video/mp4, 8389608 bytes)")
    );
    assert!(left_in(&cl.tmp).is_empty());
}

#[tokio::test]
async fn telegram_sends_a_file_above_8_mib_to_the_built_in_store_of_a_core_with_no_store_named() {
    let (_db, m, core) = start_alpha("telegram_built_in", rs! { says("Seen.") });
    let dir = scratch("telegram_built_in");
    let (url, bot) = start_bot().await;
    let cl = start_tg(&url, &core, &dir);
    let (bytes, sha) = (
        film(),
        base16ct::lower::encode_string(&Sha256::digest(film())),
    );
    deliver_film(&bot, 1, &bytes);
    let heard = heard_answers(&bot, 1).await;
    assert!(heard == ["Seen."]);
    let kept = core.home.join("large-files/files").join(&sha);
    assert!(fs::read(&kept).unwrap() == bytes);
    let said = last_read(&m).0;
    has! { &said; "Watch this.", "--- Attached files ---\n- film.mp4 (video/mp4, 8389608 bytes)" };
    for text in heard
        .iter()
        .chain([&fs::read_to_string(&cl.log).unwrap_or_default()])
    {
        lacks! { text; BOT_TOKEN, "signature=" };
    }
    assert!(left_in(&cl.tmp).is_empty());
}

async fn refusing_store() -> (String, Arc<Mutex<Vec<String>>>) {
    async fn refuse(
        State(seen): State<Arc<Mutex<Vec<String>>>>,
        method: Method,
        uri: Uri,
    ) -> (StatusCode, String) {
        seen.lock().unwrap().push(method.to_string());
        match method {
            Method::HEAD => (StatusCode::NOT_FOUND, String::new()),
            Method::PUT => (StatusCode::FORBIDDEN, format!("refused {uri}")),
            _ => (StatusCode::METHOD_NOT_ALLOWED, String::new()),
        }
    }
    let seen = Arc::<Mutex<Vec<String>>>::default();
    let addr = serve(Router::new().fallback(refuse).with_state(Arc::clone(&seen))).await;
    (addr.to_string(), seen)
}

#[tokio::test]
async fn telegram_tells_the_owner_when_the_store_refuses_the_upload_and_never_the_address() {
    let (store, seen) = refusing_store().await;
    let (_db, m, core) =
        start_with_store("telegram_refused", vec![], &format!("http://{store}/files"));
    let dir = scratch("telegram_refused");
    let (url, bot) = start_bot().await;
    let cl = start_tg(&url, &core, &dir);
    deliver_film(&bot, 1, &film());
    let heard = heard_answers(&bot, 1).await;
    assert!(
        heard.len() == 1 && heard[0].contains("large-file store"),
        "{heard:?}"
    );
    assert!(seen.lock().unwrap().iter().any(|m| m == "PUT"));
    assert!(m.requests().is_empty());
    for text in heard
        .iter()
        .chain([&fs::read_to_string(&cl.log).unwrap_or_default()])
    {
        lacks! { text; BOT_TOKEN, &store, "X-Amz", "/files/" };
    }
    assert!(left_in(&cl.tmp).is_empty());
}

/// Where a message to the core is lost on the way between the bridge and the core.
#[derive(Clone, Copy, Debug)]
enum Gap {
    BeforeTheCore,
    /// The core answered in full and the bridge never hears it.
    AfterTheAnswer,
    /// The connection of the first message breaks once its turn has begun; everything after it passes.
    AfterTheStart,
    /// Nothing is lost.
    Nowhere,
    /// The core takes and answers the first message and the bridge hears a 500; everything after it passes.
    ServerError,
    /// Every try of a message that holds [`NEVER_STORED`] gets a 500 and does not reach the core; the others pass.
    AlwaysFails,
    /// As [`Gap::AfterTheStart`], and of the first [`FAILING_LOOKS`] looks at the history only the 15th passes.
    LooksFail,
    /// The first request to stop gets a 500 and does not reach the core; everything else passes.
    FirstStopFails,
}

/// 30 failures, as many as the bridge takes in a row, and one look that works.
const FAILING_LOOKS: usize = 31;

const NEVER_STORED: &str = "The store cannot take this.";

fn store_failed() -> Response {
    let failed = json!({"error": {"code": "store_error", "message": "the store failed"}});
    Response::builder()
        .status(StatusCode::INTERNAL_SERVER_ERROR)
        .body(Body::from(failed.to_string()))
        .unwrap()
}

struct Hop {
    core: String,
    gap: Gap,
    /// The requests under `/agents/`, each once it got as far as it will, or once the core took it when nothing is lost.
    seen: Mutex<Vec<(Method, String)>>,
}

impl Hop {
    async fn start(core: &Core, gap: Gap) -> (String, Arc<Self>) {
        let hop = Arc::new(Self {
            core: api(core),
            gap,
            seen: Mutex::default(),
        });
        let addr = serve(Router::new().fallback(pass).with_state(Arc::clone(&hop))).await;
        (format!("http://{addr}"), hop)
    }

    fn count(&self, method: &Method) -> usize {
        let seen = self.seen.lock().unwrap();
        seen.iter().filter(|(m, _)| m == method).count()
    }
}

async fn pass(
    State(hop): State<Arc<Hop>>,
    method: Method,
    uri: Uri,
    mut headers: HeaderMap,
    body: Bytes,
) -> Response {
    let talk = uri.path().ends_with("/talk");
    let message = talk && method == Method::POST;
    let see = || {
        let seen = (method.clone(), uri.path().to_owned());
        hop.seen.lock().unwrap().push(seen);
    };
    if message && matches!(hop.gap, Gap::BeforeTheCore) {
        see();
        return std::future::pending().await;
    }
    if message
        && matches!(hop.gap, Gap::AlwaysFails)
        && String::from_utf8_lossy(&body).contains(NEVER_STORED)
    {
        return store_failed();
    }
    // Only the message that is to be stopped came before it.
    if matches!(hop.gap, Gap::FirstStopFails)
        && uri.path().ends_with("/talk/stop")
        && hop.count(&Method::POST) == 1
    {
        see();
        return store_failed();
    }
    if talk && method == Method::GET && matches!(hop.gap, Gap::LooksFail) {
        see();
        let look = hop.count(&Method::GET);
        if look <= FAILING_LOOKS && look != 15 {
            return store_failed();
        }
    }
    headers.remove("host");
    let mut answer = client()
        .request(method.clone(), format!("{}{uri}", hop.core))
        .headers(headers)
        .body(body)
        .send()
        .await
        .unwrap();
    let status = answer.status();
    if message
        && matches!(hop.gap, Gap::AfterTheStart | Gap::LooksFail)
        && hop.count(&Method::POST) == 0
    {
        let start = answer.chunk().await.unwrap().unwrap();
        see();
        let cut = futures_util::stream::iter([Ok(start), Err(std::io::Error::other("cut"))]);
        return Response::new(Body::from_stream(cut));
    }
    if message && matches!(hop.gap, Gap::Nowhere | Gap::FirstStopFails) {
        see();
        let body = Body::from_stream(answer.bytes_stream());
        return Response::builder().status(status).body(body).unwrap();
    }
    let whole = answer.bytes().await.unwrap();
    if message || (talk && !matches!(hop.gap, Gap::LooksFail)) {
        see();
    }
    if message && matches!(hop.gap, Gap::AfterTheAnswer) {
        return std::future::pending().await;
    }
    if message && matches!(hop.gap, Gap::ServerError) && hop.count(&Method::POST) == 1 {
        return store_failed();
    }
    Response::builder()
        .status(status)
        .body(Body::from(whole))
        .unwrap()
}

/// Waits until the bridge that started after `polls` polls has confirmed every update up to `id`.
async fn confirmed(bot: &Arc<Mutex<Bot>>, polls: usize, id: i64) {
    until("the update confirmed", || async {
        bot.lock().unwrap().offsets[polls..]
            .contains(&Some(id + 1))
            .then_some(())
    })
    .await;
}

async fn owner_rows(db: &Database) -> i64 {
    db_cnt(
        db,
        "talk.messages WHERE role = 'user' AND speaker = 'owner'",
    )
    .await
}

const BETA_TOKEN: &str = "654321:other-synthetic-token";
const STRANGER: i64 = 2002;

#[tokio::test]
async fn telegram_two_bots_keep_their_own_messages_through_a_lost_acknowledgement() {
    for gap in [Gap::BeforeTheCore, Gap::AfterTheAnswer] {
        let name = format!("telegram_two_bots_{gap:?}").to_lowercase();
        let db = database(&name);
        for agent in ["alpha", "beta"] {
            db.lina_core(&["agent", "set", agent, "--model", "test-model"]);
        }
        let m = Magpie::answering(|req| {
            let asked = text_of(arr(&req.body["messages"]).last().unwrap());
            let of = |agent: &str| asked.contains(&format!("Plan the {agent} week."));
            says(match (of("alpha"), of("beta")) {
                (true, false) => "The alpha plan.",
                (false, true) => "The beta plan.",
                _ => "Noted.",
            })
        });
        let core = Core::start(&db, &m);
        let dir = scratch(&name);
        let (url, bots) = start_bots([BOT_TOKEN, BETA_TOKEN]).await;
        let start = |core: &str| {
            let named = ["--bot", "alpha=ALPHA_BOT", "--bot", "beta=BETA_BOT"];
            let tokens = [("ALPHA_BOT", BOT_TOKEN), ("BETA_BOT", BETA_TOKEN)];
            start_bridge(&url, core, &dir, &named, &tokens)
        };
        for (bot, agent) in bots.iter().zip(["alpha", "beta"]) {
            deliver(bot, 6, STRANGER, "I am not the owner.");
            deliver(bot, 7, OWNER, &format!("Plan the {agent} week."));
        }

        let (lossy, hop) = Hop::start(&core, gap).await;
        let cl = start(&lossy);
        until("both messages on their way", || async {
            (hop.count(&Method::POST) == 2).then_some(())
        })
        .await;
        drop(cl);
        let taken = if matches!(gap, Gap::BeforeTheCore) {
            0
        } else {
            2
        };
        assert_eq!(owner_rows(&db).await, taken, "{gap:?}");

        // The second restart meets both updates again after they were answered.
        for _ in 0..2 {
            let polls = bots.each_ref().map(|b| b.lock().unwrap().offsets.len());
            let cl = start(&api(&core));
            for (bot, polls) in bots.iter().zip(polls) {
                confirmed(bot, polls, 7).await;
            }
            drop(cl);
            for (bot, agent) in bots.iter().zip(["alpha", "beta"]) {
                deliver(bot, 7, OWNER, &format!("Plan the {agent} week."));
            }
        }
        for (bot, agent) in bots.iter().zip(["alpha", "beta"]) {
            let answer = format!("The {agent} plan.");
            assert_eq!(bot.lock().unwrap().sent, [(CHAT, answer.clone())]);
            let kept = history(&core, agent).await;
            lacks! { &kept.to_string(); "I am not the owner." };
            let kept = said(&kept);
            assert_eq!(kept.len(), 2, "{gap:?}: {kept:?}");
            has! { kept[0].2.as_str().unwrap(); &format!("Plan the {agent} week.") };
            assert_eq!(kept[1].2, json!(answer));
        }
        assert_eq!(owner_rows(&db).await, 2);
        assert_eq!(turns(&db).await, ["complete", "complete"]);
        let log = fs::read_to_string(dir.join("stderr")).unwrap();
        lacks! { &log; BOT_TOKEN, BETA_TOKEN };
    }
}

#[tokio::test]
async fn telegram_one_bot_recovers_the_reply_of_a_turn_that_outlives_the_connection() {
    let (release, gate) = mpsc::channel();
    let (db, _m, core) = start_alpha(
        "telegram_outlived",
        rs! { Reply::Gated(vec!["Still ".into(), "here.".into()], gate) },
    );
    let dir = scratch("telegram_outlived");
    // The file as a bridge from before the client message id left it: update 6 was taken.
    let now = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .unwrap()
        .as_secs();
    fs::write(dir.join("receipts.json"), json!({"6": now}).to_string()).unwrap();
    let (url, bot) = start_bot().await;
    let (lossy, hop) = Hop::start(&core, Gap::AfterTheStart).await;
    deliver(&bot, 6, OWNER, "Answered long ago.");
    deliver(&bot, 7, OWNER, "Are you there?");
    let _cl = start_bridge(
        &url,
        &lossy,
        &dir,
        &["--agent", "alpha"],
        &[("TELEGRAM_BOT_TOKEN", BOT_TOKEN)],
    );
    until("a look at the history", || async {
        (hop.count(&Method::GET) > 0).then_some(())
    })
    .await;
    assert!(bot.lock().unwrap().sent.is_empty());
    release.send(()).unwrap();
    confirmed(&bot, 0, 7).await;
    assert_eq!(bot.lock().unwrap().sent, [(CHAT, "Still here.".into())]);
    assert_eq!((owner_rows(&db).await, turns(&db).await.len()), (1, 1));
}

#[tokio::test]
async fn telegram_recovers_the_reply_to_a_forwarded_message() {
    for gap in [Gap::AfterTheStart, Gap::ServerError] {
        let name = format!("telegram_forward_{gap:?}").to_lowercase();
        let (_db, m, core) = start_alpha(&name, rs! { says("I read it.") });
        let (url, bot) = start_bot().await;
        let (lossy, hop) = Hop::start(&core, gap).await;
        let origin =
            json!({"type": "hidden_user", "date": ORIGIN_DATE, "sender_user_name": "Mira"});
        deliver_fields(
            &bot,
            7,
            OWNER,
            json!({"text": "The hall is free on Friday.", "forward_origin": origin}),
        );
        let _cl = start_bridge(
            &url,
            &lossy,
            &scratch(&name),
            &["--agent", "alpha"],
            &[("TELEGRAM_BOT_TOKEN", BOT_TOKEN)],
        );
        confirmed(&bot, 0, 7).await;
        assert_eq!(
            bot.lock().unwrap().sent,
            [(CHAT, "I read it.".into())],
            "{gap:?}"
        );
        assert!(hop.count(&Method::GET) > 0);
        assert_eq!(m.requests().len(), 1);
    }
}

#[tokio::test]
async fn telegram_goes_on_after_a_message_the_core_always_fails_on() {
    let (_db, _m, core) = start_alpha("telegram_always_fails", rs! { says("Hello, owner.") });
    let (url, bot) = start_bot().await;
    let (lossy, _hop) = Hop::start(&core, Gap::AlwaysFails).await;
    deliver(&bot, 1, OWNER, NEVER_STORED);
    deliver(&bot, 2, OWNER, "Hi, Alpha.");
    let _cl = start_bridge(
        &url,
        &lossy,
        &scratch("telegram_always_fails"),
        &["--agent", "alpha"],
        &[("TELEGRAM_BOT_TOKEN", BOT_TOKEN)],
    );
    // The bridge gives up after about 30 seconds, half of what `until` allows.
    until("the bridge to give up", || async {
        (!bot.lock().unwrap().sent.is_empty()).then_some(())
    })
    .await;
    confirmed(&bot, 0, 2).await;
    let texts = [
        "the core keeps failing, and it may or may not have your message",
        "Hello, owner.",
    ];
    // The second message starts as soon as the first is given up, so either text may reach the chat first.
    let mut sent = bot.lock().unwrap().sent.clone();
    sent.sort_by(|a, b| b.1.cmp(&a.1));
    assert_eq!(sent, texts.map(|t| (CHAT, t.into())));
}

#[tokio::test]
async fn telegram_recovers_the_reply_when_looks_at_the_history_fail_now_and_then() {
    let (release, gate) = mpsc::channel();
    let (_db, _m, core) = start_alpha(
        "telegram_looks_fail",
        rs! { Reply::Gated(vec!["Still ".into(), "here.".into()], gate) },
    );
    let (url, bot) = start_bot().await;
    let (lossy, hop) = Hop::start(&core, Gap::LooksFail).await;
    deliver(&bot, 7, OWNER, "Take your time.");
    let _cl = start_bridge(
        &url,
        &lossy,
        &scratch("telegram_looks_fail"),
        &["--agent", "alpha"],
        &[("TELEGRAM_BOT_TOKEN", BOT_TOKEN)],
    );
    // One look a second: about half of what `until` allows.
    until("the last failing look", || async {
        (hop.count(&Method::GET) >= FAILING_LOOKS).then_some(())
    })
    .await;
    release.send(()).unwrap();
    confirmed(&bot, 0, 7).await;
    assert_eq!(bot.lock().unwrap().sent, [(CHAT, "Still here.".into())]);
}

#[tokio::test]
async fn telegram_recovers_the_whole_reply_of_a_turn_steered_from_the_app() {
    let wait = r#"touch "$TMPDIR/running"; until [ -e "$TMPDIR/release" ]; do sleep 0.05; done"#;
    let plan = json!({"title": "Plan", "summary": "Two steps.", "body": "# Plan", "line": "Read the plan."});
    let (_db, _m, core) = start_alpha(
        "telegram_steered",
        rs! { bash("call_wait", wait), call1("call_report", "report", plan), says("Changed course.") },
    );
    let (url, bot) = start_bot().await;
    let (lossy, hop) = Hop::start(&core, Gap::AfterTheStart).await;
    deliver(&bot, 7, OWNER, "Start the long job.");
    let _cl = start_bridge(
        &url,
        &lossy,
        &scratch("telegram_steered"),
        &["--agent", "alpha"],
        &[("TELEGRAM_BOT_TOKEN", BOT_TOKEN)],
    );
    let running = written(&core.home, "running").await;
    until("a look at the history", || async {
        (hop.count(&Method::GET) > 0).then_some(())
    })
    .await;
    let steered = say(&core, "Do the short one instead.").await;
    assert_eq!(steered[0].data["delivery"], "steered");
    fs::write(running.with_file_name("release"), "").unwrap();
    confirmed(&bot, 0, 7).await;
    let whole = ["Read the plan.", "Changed course."];
    assert_eq!(bot.lock().unwrap().sent, whole.map(|t| (CHAT, t.into())));
}

#[tokio::test]
async fn telegram_recovers_no_words_of_a_later_turn() {
    let (db, _m, core) = start_alpha("telegram_later_turn", rs! { says("Started.") });
    let dir = scratch("telegram_later_turn");
    let (url, bot) = start_bot().await;
    let (lossy, hop) = Hop::start(&core, Gap::AfterTheAnswer).await;
    deliver(&bot, 7, OWNER, "Start the goal.");
    let cl = start_bridge(
        &url,
        &lossy,
        &dir,
        &["--agent", "alpha"],
        &[("TELEGRAM_BOT_TOKEN", BOT_TOKEN)],
    );
    until("the answer on its way", || async {
        (hop.count(&Method::POST) == 1).then_some(())
    })
    .await;
    drop(cl);
    // The turn the core opens when a goal ends: its opener is not in the history.
    owner(&db)
        .await
        .batch_execute(
            "WITH turn AS (
                INSERT INTO talk.turns (turn_id, agent_id, conversation_id, state, model, reasoning_effort)
                SELECT gen_random_uuid(), agent_id, conversation_id, 'complete', model, reasoning_effort
                FROM talk.turns RETURNING turn_id, conversation_id::text AS conversation)
             INSERT INTO talk.messages (uid, source, agent_id, session_id, conversation_id, turn_id, role, speaker,
                scope, content, content_sha256, ts, native)
             SELECT 'agent:alpha:' || said.role, 'agent', 'alpha', conversation, conversation, turn_id, said.role,
                said.speaker, 'agent', said.content, 'h', now(), said.native
             FROM turn, (VALUES ('user', 'gateway', 'The goal ended.', '{\"ended\": true}'::jsonb),
                ('assistant', 'agent', 'The goal ended overnight.', NULL)) AS said (role, speaker, content, native)
             ORDER BY said.role DESC",
        )
        .await
        .unwrap();
    let shown = said(&hist(&core).await);
    assert_eq!(shown.last().unwrap().2, "The goal ended overnight.");
    let polls = bot.lock().unwrap().offsets.len();
    let _cl = start_tg(&url, &core, &dir);
    confirmed(&bot, polls, 7).await;
    assert_eq!(bot.lock().unwrap().sent, [(CHAT, "Started.".into())]);
}

async fn release_notice(db: &Database, title: &str) {
    owner(db)
        .await
        .execute(
            "INSERT INTO public.outgoing (id, agent, kind, purpose, class, state, title, sent_at)
             VALUES (gen_random_uuid(), 'alpha', 'notice', 'result', 'now', 'sent', $1, clock_timestamp())",
            &[&title],
        )
        .await
        .unwrap();
}

#[tokio::test]
async fn telegram_never_repeats_a_send_whose_result_is_unknown() {
    let (first, second) = ("a".repeat(4096), "b".repeat(100));
    let answer = format!("{first}{second}");
    let (db, _m, core) = start_alpha(
        "telegram_unknown_send",
        rs! { says(&answer), says("Short."), says("Last.") },
    );
    let dir = scratch("telegram_unknown_send");
    let (url, bot) = start_bot().await;
    let texts = || -> Vec<String> {
        let sent = bot.lock().unwrap().sent.clone();
        sent.into_iter().map(|(_, text)| text).collect()
    };
    let lose = |how: Lost| bot.lock().unwrap().lose = Some(how);
    let shown = async |count: usize| {
        until("the chat to show it", || async {
            (texts().len() >= count).then_some(())
        })
        .await;
    };

    // The bridge stops while a part of a reply, then a notification, waits for its result.
    lose(Lost::Held);
    deliver(&bot, 1, OWNER, "Say a lot.");
    let cl = start_tg(&url, &core, &dir);
    shown(1).await;
    drop(cl);
    let cl = start_tg(&url, &core, &dir);
    shown(2).await;
    lose(Lost::Held);
    release_notice(&db, "Held notice").await;
    shown(3).await;
    drop(cl);

    // The Bot API fails after it took a message, and the bridge runs on.
    lose(Lost::ServerError);
    release_notice(&db, "Failed notice").await;
    let _cl = start_tg(&url, &core, &dir);
    shown(4).await;
    lose(Lost::ServerError);
    deliver(&bot, 2, OWNER, "Say little.");
    shown(5).await;
    deliver(&bot, 3, OWNER, "Say goodbye.");
    confirmed(&bot, 0, 3).await;

    let expected = [
        first.as_str(),
        &second,
        "Held notice",
        "Failed notice",
        "Short.",
        "Last.",
    ];
    assert_eq!(texts(), expected);
    let kept = |file: &str| -> Value {
        serde_json::from_slice(&fs::read(dir.join(file)).unwrap()).unwrap()
    };
    let receipts = kept("receipts.json");
    for update in ["1", "2"] {
        assert_eq!(receipts[update]["reply"]["unknown"], json!([0]));
    }
    assert!(receipts["3"].is_u64());
    lacks! { &receipts.to_string(); "aaaa", "Short." };
    let notices = kept("receipts.json.outgoing-cursor.json");
    assert_eq!(arr(&notices["unknown"]).len(), 2);
}

#[tokio::test]
async fn telegram_sends_a_notification_after_a_restart_in_a_flood_wait() {
    let (db, _m, core) = start_alpha("telegram_flood", vec![]);
    let dir = scratch("telegram_flood");
    let (url, bot) = start_bot().await;
    bot.lock().unwrap().lose = Some(Lost::Flooded);
    let cl = start_tg(&url, &core, &dir);
    until("the first poll", || async {
        (!bot.lock().unwrap().offsets.is_empty()).then_some(())
    })
    .await;
    release_notice(&db, "Held notice").await;
    until("the refusal on record", || async {
        let file = fs::read(dir.join("receipts.json.outgoing-cursor.json")).unwrap();
        let kept: Value = serde_json::from_slice(&file).unwrap();
        (kept["sending"]["sending"] == false).then_some(())
    })
    .await;
    assert!(bot.lock().unwrap().sent.is_empty());
    drop(cl);
    let _cl = start_tg(&url, &core, &dir);
    until("the notification", || async {
        (!bot.lock().unwrap().sent.is_empty()).then_some(())
    })
    .await;
    assert_eq!(bot.lock().unwrap().sent, [(OWNER, "Held notice".into())]);
}

#[tokio::test]
async fn telegram_prints_no_token_named_by_mistake_as_a_variable() {
    let dir = scratch("telegram_token_as_variable");
    let mut cl = start_bridge(
        "http://127.0.0.1:9",
        "http://127.0.0.1:9",
        &dir,
        &["--bot", &format!("alpha={BOT_TOKEN}")],
        &[],
    );
    assert!(!cl.child.wait().unwrap().success());
    let log = fs::read_to_string(&cl.log).unwrap();
    has! { &log; "alpha" };
    lacks! { &log; BOT_TOKEN, "synthetic-bot-token" };
}

#[tokio::test]
async fn telegram_a_correction_reaches_the_turn_that_is_still_running() {
    let (release, gate) = mpsc::channel();
    let db = database("telegram_correction");
    for agent in ["alpha", "beta"] {
        db.lina_core(&["agent", "set", agent, "--model", "test-model"]);
    }
    let mut first = Some(Reply::Gated(vec!["Looking at Monday.".into()], gate));
    let m = Magpie::concurrent(move |req| {
        if req.body.to_string().contains("Plan the week.") {
            return says("The beta plan.");
        }
        first.take().unwrap_or_else(|| says("Booked for Tuesday."))
    });
    let core = Core::start(&db, &m);
    let (url, [bot, other]) = start_bots([BOT_TOKEN, BETA_TOKEN]).await;
    let (through, hop) = Hop::start(&core, Gap::Nowhere).await;
    let _cl = start_bridge(
        &url,
        &through,
        &scratch("telegram_correction"),
        &["--bot", "alpha=ALPHA_BOT", "--bot", "beta=BETA_BOT"],
        &[("ALPHA_BOT", BOT_TOKEN), ("BETA_BOT", BETA_TOKEN)],
    );
    deliver(&bot, 1, OWNER, "Book it for Monday.");
    until_requests(&m, 1).await;
    // Another agent's conversation goes on while the turn waits.
    deliver(&other, 1, OWNER, "Plan the week.");
    confirmed(&other, 0, 1).await;
    deliver(&bot, 2, OWNER, "Make it Tuesday.");
    // The core answers a steered message at once, and the first one only when its turn ends.
    until("the correction to reach the running turn", || async {
        (hop.count(&Method::POST) == 3).then_some(())
    })
    .await;
    release.send(()).unwrap();

    confirmed(&bot, 0, 2).await;
    let asked = m.requests();
    assert_eq!(asked.len(), 3);
    let corrected = asked[2].body.to_string();
    assert_eq!(corrected.matches("Make it Tuesday.").count(), 1);
    assert_eq!((owner_rows(&db).await, turns(&db).await.len()), (3, 2));
    let sent = bot.lock().unwrap().sent.clone();
    let last = (CHAT, "Booked for Tuesday.".to_owned());
    assert_eq!(sent.last(), Some(&last));
    assert_eq!(sent.iter().filter(|s| **s == last).count(), 1);
    assert_eq!(
        other.lock().unwrap().sent,
        [(CHAT, "The beta plan.".into())]
    );
    lacks! { &history(&core, "beta").await.to_string(); "Monday", "Tuesday" };
}

#[tokio::test]
async fn telegram_a_corrected_turn_is_answered_once_after_both_answers_are_lost() {
    let (release, gate) = mpsc::channel();
    let (db, m, core) = start_alpha(
        "telegram_correction_lost",
        rs! { Reply::Gated(vec!["Looking at Monday.".into()], gate), says("Booked for Tuesday.") },
    );
    let dir = scratch("telegram_correction_lost");
    let (url, bot) = start_bot().await;
    let (through, hop) = Hop::start(&core, Gap::Nowhere).await;
    let start = |core: &str| {
        let token = [("TELEGRAM_BOT_TOKEN", BOT_TOKEN)];
        start_bridge(&url, core, &dir, &["--agent", "alpha"], &token)
    };
    let cl = start(&through);
    deliver(&bot, 1, OWNER, "Book it for Monday.");
    until_requests(&m, 1).await;
    deliver(&bot, 2, OWNER, "Make it Tuesday.");
    until("the correction to reach the running turn", || async {
        (hop.count(&Method::POST) == 2).then_some(())
    })
    .await;
    // The bridge stops before the core has answered either.
    drop(cl);
    release.send(()).unwrap();
    ended_turns(&db, 1).await;
    assert!(bot.lock().unwrap().sent.is_empty());

    let polls = bot.lock().unwrap().offsets.len();
    let _cl = start(&api(&core));
    confirmed(&bot, polls, 2).await;
    let sent = bot.lock().unwrap().sent.clone();
    let last = (CHAT, "Booked for Tuesday.".to_owned());
    assert_eq!(sent.last(), Some(&last));
    assert_eq!(sent.iter().filter(|s| **s == last).count(), 1);
    assert_eq!((owner_rows(&db).await, m.requests().len()), (2, 2));
}

#[tokio::test]
async fn telegram_a_reply_with_a_report_is_whole_after_a_restart_in_the_middle() {
    let (release, gate) = mpsc::channel();
    let line = "Read the plan and tell me yes or no.";
    let plan = json!({"title": "Plan", "summary": "Three steps.", "body": "Copy, check, switch.", "line": line});
    let call = ("call_report".into(), "report".into(), plan.to_string());
    let (db, m, core) = start_alpha(
        "telegram_report_restart",
        rs! {
            Reply::Said(vec!["I wrote the plan.".into()], vec![call]),
            Reply::Gated(vec!["Tell me when you have read it.".into()], gate)
        },
    );
    let dir = scratch("telegram_report_restart");
    let (url, bot) = start_bot().await;
    let cl = start_tg(&url, &core, &dir);
    deliver(&bot, 1, OWNER, "Plan the calendar move.");
    until("the report's line in the chat", || async {
        let sent = bot.lock().unwrap().sent.clone();
        sent.iter().any(|(_, text)| text == line).then_some(())
    })
    .await;
    drop(cl);
    until_requests(&m, 2).await;
    release.send(()).unwrap();
    ended_turns(&db, 1).await;

    let polls = bot.lock().unwrap().offsets.len();
    let _cl = start_tg(&url, &core, &dir);
    confirmed(&bot, polls, 1).await;
    let whole = ["I wrote the plan.", line, "Tell me when you have read it."];
    assert_eq!(bot.lock().unwrap().sent, whole.map(|t| (CHAT, t.into())));
}

async fn shows(bot: &Arc<Mutex<Bot>>, text: &str) {
    until(&format!("the chat to show {text:?}"), || async {
        (bot.lock().unwrap().sent == [(CHAT, text.to_owned())]).then_some(())
    })
    .await;
}

async fn delayed_edit(bot: &Arc<Mutex<Bot>>) {
    until("a partial edit on its way", || async {
        bot.lock().unwrap().late_edit.is_some().then_some(())
    })
    .await;
}

#[tokio::test]
async fn telegram_a_late_partial_edit_never_replaces_the_final_answer() {
    for late_after_final in [false, true] {
        let name = format!("telegram_late_edit_{late_after_final}");
        let (release, gate) = mpsc::channel();
        let chunks = ["The hall", " is free", " on Friday."].map(str::to_owned);
        let (db, m, core) = start_alpha(&name, rs! { Reply::Stepped(chunks.to_vec(), gate) });
        let dir = scratch(&name);
        let (url, bot) = start_bot().await;
        let cl = start_previewing(&url, &core, &dir);
        deliver(&bot, 1, OWNER, "When is the hall free?");
        shows(&bot, "The hall \u{2026}").await;
        bot.lock().unwrap().lose_edit = Some(Lost::Held);
        release.send(()).unwrap();
        delayed_edit(&bot).await;
        release.send(()).unwrap();
        ended_turns(&db, 1).await;
        drop(cl);

        if !late_after_final {
            land(&bot);
        }
        let polls = bot.lock().unwrap().offsets.len();
        // The final edit takes effect and its answer is lost.
        bot.lock().unwrap().lose_edit = Some(Lost::ServerError);
        let _cl = start_previewing(&url, &core, &dir);
        shows(&bot, "The hall is free on Friday.").await;
        if late_after_final {
            land(&bot);
            shows(&bot, "The hall is free \u{2026}").await;
        }
        confirmed(&bot, polls, 1).await;
        let answer = "The hall is free on Friday.";
        assert_eq!(bot.lock().unwrap().sent, [(CHAT, answer.to_owned())]);
        let kept = said(&hist(&core).await);
        assert_eq!((kept.len(), &kept[1].2), (2, &json!(answer)));
        assert_eq!(m.requests().len(), 1);
    }
}

/// A turn then fails when the core stores its answer.
async fn refuse_answers(db: &Database) {
    db_batch(
        db,
        "CREATE FUNCTION memory.refuse() RETURNS trigger LANGUAGE plpgsql AS
            $$ BEGIN RAISE EXCEPTION 'no replies today'; END $$;
         CREATE TRIGGER refuse BEFORE INSERT ON talk.messages FOR EACH ROW WHEN (NEW.role = 'assistant')
            EXECUTE FUNCTION memory.refuse();",
    )
    .await;
}

const NOT_SAVED: &str = "the answer broke off: the conversation could not be saved";

#[tokio::test]
async fn telegram_a_failed_answer_keeps_its_words_and_says_why_it_failed() {
    let (release, gate) = mpsc::channel();
    let (db, _m, core) = start_alpha(
        "telegram_failed_answer",
        rs! { Reply::Gated(vec!["The hall is free".into()], gate) },
    );
    refuse_answers(&db).await;
    let (url, bot) = start_bot().await;
    let _cl = start_previewing(&url, &core, &scratch("telegram_failed_answer"));
    deliver(&bot, 1, OWNER, "When is the hall free?");
    shows(&bot, "The hall is free \u{2026}").await;
    release.send(()).unwrap();
    confirmed(&bot, 0, 1).await;
    let chat = ["The hall is free", NOT_SAVED];
    assert_eq!(bot.lock().unwrap().sent, chat.map(|t| (CHAT, t.into())));
}

#[tokio::test]
async fn telegram_a_failed_answer_reads_alike_after_a_restart() {
    let (release, gate) = mpsc::channel();
    let (db, _m, core) = start_alpha(
        "telegram_failed_restart",
        rs! { Reply::Gated(vec!["The hall is free".into()], gate) },
    );
    refuse_answers(&db).await;
    let dir = scratch("telegram_failed_restart");
    let (url, bot) = start_bot().await;
    let cl = start_previewing(&url, &core, &dir);
    deliver(&bot, 1, OWNER, "When is the hall free?");
    let begun = "The hall is free \u{2026}";
    shows(&bot, begun).await;
    // The id of the message in the chat is on record, so the bridge could still edit it.
    until("the message on record", || async {
        (!kept_receipts(&dir)["1"]["reply"]["shown"].is_null()).then_some(())
    })
    .await;
    drop(cl);
    release.send(()).unwrap();
    assert_eq!(ended_turns(&db, 1).await, ["failed"]);

    let polls = bot.lock().unwrap().offsets.len();
    let _cl = start_previewing(&url, &core, &dir);
    confirmed(&bot, polls, 1).await;
    let chat = [begun, NOT_SAVED];
    assert_eq!(bot.lock().unwrap().sent, chat.map(|t| (CHAT, t.into())));
}

fn kept_receipts(dir: &Path) -> Value {
    serde_json::from_slice(&fs::read(dir.join("receipts.json")).unwrap()).unwrap()
}

#[tokio::test]
async fn telegram_stop_leaves_the_answer_at_its_cutoff() {
    let cut = "The hall is free";
    for restart_before_final in [false, true] {
        let name = format!("telegram_stop_{restart_before_final}");
        let (release, gate) = mpsc::channel();
        let chunks = ["The hall", " is free", " on Friday."].map(str::to_owned);
        let (db, m, core) = start_alpha(&name, rs! { Reply::Stepped(chunks.to_vec(), gate) });
        let dir = scratch(&name);
        let (url, bot) = start_bot().await;
        let cl = start_previewing(&url, &core, &dir);
        deliver(&bot, 1, OWNER, "When is the hall free?");
        shows(&bot, "The hall \u{2026}").await;
        bot.lock().unwrap().lose_edit = Some(Lost::Held);
        release.send(()).unwrap();
        delayed_edit(&bot).await;
        deliver(&bot, 2, OWNER, "/stop");
        assert_eq!(ended_turns(&db, 1).await, ["interrupted"]);
        let _ = release.send(());
        if restart_before_final {
            // The core confirmed the stop, and the answer still waits for its last edit.
            until("the stop to be done", || async {
                kept_receipts(&dir)["2"].is_u64().then_some(())
            })
            .await;
        } else {
            land(&bot);
            confirmed(&bot, 0, 2).await;
        }
        drop(cl);

        let polls = bot.lock().unwrap().offsets.len();
        let _cl = start_previewing(&url, &core, &dir);
        if restart_before_final {
            shows(&bot, cut).await;
            land(&bot);
        } else {
            deliver(&bot, 2, OWNER, "/stop");
        }
        confirmed(&bot, polls, 2).await;
        assert_eq!(bot.lock().unwrap().sent, [(CHAT, cut.to_owned())]);
        let kept = said(&hist(&core).await);
        assert_eq!((kept.len(), &kept[1].2), (2, &json!(cut)));
        assert_eq!((owner_rows(&db).await, m.requests().len()), (1, 1));
    }
}

#[tokio::test]
async fn telegram_stop_is_tried_again_after_the_core_fails_on_it() {
    // Never released: only a stop ends the turn.
    let (_release, gate) = mpsc::channel();
    let (db, _m, core) = start_alpha(
        "telegram_stop_fails",
        rs! { Reply::Gated(vec!["The hall is free".into()], gate) },
    );
    let (url, bot) = start_bot().await;
    let (lossy, _hop) = Hop::start(&core, Gap::FirstStopFails).await;
    let _cl = start_bridge(
        &url,
        &lossy,
        &scratch("telegram_stop_fails"),
        &["--agent", "alpha", "--preview-after", "1"],
        &[("TELEGRAM_BOT_TOKEN", BOT_TOKEN)],
    );
    deliver(&bot, 1, OWNER, "When is the hall free?");
    shows(&bot, "The hall is free \u{2026}").await;
    deliver(&bot, 2, OWNER, "/stop");
    assert_eq!(ended_turns(&db, 1).await, ["interrupted"]);
    confirmed(&bot, 0, 2).await;
    let cut = "The hall is free";
    assert_eq!(bot.lock().unwrap().sent, [(CHAT, cut.into())]);
}

/// What the acts that ran wrote to the log in the conversation's scratch folder.
fn ran(core: &Core) -> String {
    in_scratch(&core.home, "log")
        .filter(|log| log.exists())
        .map_or_else(String::new, |log| fs::read_to_string(log).unwrap())
}

/// Lets the notice of the card `id` out now, as the dispatcher does when its time comes.
async fn release_card(db: &Database, id: &str) {
    db_exec(
        db,
        "UPDATE public.outgoing SET state = 'sent', sent_at = clock_timestamp()
         WHERE item_id = $1 AND state <> 'sent'",
        &[&id],
    )
    .await;
}

/// The number of the message that shows `title`, once the chat has it, and its whole text.
async fn notice_of(bot: &Arc<Mutex<Bot>>, title: &str) -> (usize, String) {
    until("the card's notice", || async {
        let b = bot.lock().unwrap();
        let mut sent = b.sent.iter().enumerate();
        sent.find(|(_, (chat, text))| *chat == OWNER && text.starts_with(title))
            .map(|(at, (_, text))| (at + 1, text.clone()))
    })
    .await
}

/// The owner's words `text` as a reply to the bot's message number `to`.
fn deliver_reply(bot: &Arc<Mutex<Bot>>, id: i64, to: usize, text: &str, more: Value) {
    let mut fields = json!({
        "text": text, "chat": {"id": OWNER, "type": "private"},
        "reply_to_message": {"message_id": to, "from": {"id": 123_456, "is_bot": true}},
    });
    let more = more.as_object().unwrap().clone();
    fields.as_object_mut().unwrap().extend(more);
    deliver_fields(bot, id, OWNER, fields);
}

fn asks(id: &str, question: &str) -> Reply {
    call1(
        id,
        "clarify",
        json!({"question": question, "choices": ["Monday", "Friday"], "recommend": "Friday", "reason": "The hall is free on Friday."}),
    )
}

async fn answer_of(db: &Database, question: &str) -> (Option<String>, Option<String>) {
    let row = qrow(
        db,
        "SELECT answer, ended_by FROM goals.todos WHERE what = $1",
        &[&question],
    )
    .await;
    (row.get(0), row.get(1))
}

const DAY: &str = "Which day?";
const SETTLED: &str = "That question is not waiting for a reply now, so yours changed nothing.";
const OUTCOME: &str = "Its card in the app shows what became of it, and still takes your answer if the work went ahead without one.";

fn texts(bot: &Arc<Mutex<Bot>>) -> Vec<String> {
    let sent = bot.lock().unwrap().sent.clone();
    sent.into_iter().map(|(_, text)| text).collect()
}

async fn polling(bot: &Arc<Mutex<Bot>>) {
    until("the bridge to poll", || async {
        (!bot.lock().unwrap().offsets.is_empty()).then_some(())
    })
    .await;
}

#[tokio::test]
async fn telegram_a_reply_to_a_question_settles_that_card_once() {
    let (db, m, core) = start_alpha(
        "telegram_card_reply",
        rs! { asks("call_day", DAY), says("I asked."), says("Noted."), asks("call_room", "Which room day?"), says("I asked again.") },
    );
    let dir = scratch("telegram_card_reply");
    let (url, bot) = start_bot().await;
    let (lossy, hop) = Hop::start(&core, Gap::AfterTheAnswer).await;
    let named = ["--agent", "alpha"];
    let cl = start_bridge(
        &url,
        &lossy,
        &dir,
        &named,
        &[("TELEGRAM_BOT_TOKEN", BOT_TOKEN)],
    );
    polling(&bot).await;
    ev_end(&say(&core, "Book the meeting.").await, "run.completed done");
    let card = on_person(&core).await.remove(0);
    release_card(&db, vs(&card, "id")).await;
    let (at, text) = notice_of(&bot, DAY).await;
    assert_eq!(
        text,
        "Which day?\nThe hall is free on Friday.\n\n1. Friday (recommended)\n2. Monday\n\
         Reply to this message with a number or in your own words."
    );

    // The core takes the reply, and the bridge stops before it hears the answer.
    deliver_reply(&bot, 2, at, "2", json!({}));
    until("the reply on its way", || async {
        (hop.count(&Method::POST) == 1).then_some(())
    })
    .await;
    drop(cl);
    let polls = bot.lock().unwrap().offsets.len();
    let _cl = start_tg(&url, &core, &dir);
    confirmed(&bot, polls, 2).await;
    let person = |answer: &str| (Some(answer.to_owned()), Some("person".to_owned()));
    assert_eq!(answer_of(&db, DAY).await, person("Monday"));
    assert!(
        on_person(&core).await.is_empty(),
        "the app shows it settled"
    );
    assert_eq!(texts(&bot)[at..], ["Noted."]);

    // A late reply to the settled question answers nothing, least of all the one that is open now.
    ev_end(&say(&core, "And the room?").await, "run.completed done");
    let asked = m.requests().len();
    deliver_reply(&bot, 3, at, "1", json!({}));
    confirmed(&bot, polls, 3).await;
    assert!(texts(&bot).ends_with(&[SETTLED.into(), OUTCOME.into()]));
    assert_eq!(answer_of(&db, DAY).await, person("Monday"));
    assert_eq!(answer_of(&db, "Which room day?").await, (None, None));
    assert_eq!(m.requests().len(), asked, "a late reply starts no turn");
}

#[tokio::test]
async fn telegram_a_reply_to_a_goals_question_is_answered_after_a_lost_connection() {
    let goal = json!({"title": "Plan the fair", "purpose": "A fair", "direction": "Pick a day.", "expected": "A day is picked.", "how": "proceed"});
    // A goal's session asks through `todo_open`. Only its agent or the app settles such a to-do, never a reply.
    let ask = json!({"what": DAY, "why": "The hall must be booked."});
    let (db, _m, core) = start_alpha(
        "telegram_goal_reply",
        rs! { call1("call_goal", "goal_open", goal), says("Opened."), call1("call_day", "todo_open", ask), says("I asked."), says("Monday it is.") },
    );
    let (url, bot) = start_bot().await;
    let (lossy, _hop) = Hop::start(&core, Gap::AfterTheStart).await;
    let _cl = start_bridge(
        &url,
        &lossy,
        &scratch("telegram_goal_reply"),
        &["--agent", "alpha"],
        &[("TELEGRAM_BOT_TOKEN", BOT_TOKEN)],
    );
    polling(&bot).await;
    say_ok(&core, "Plan the fair.").await;
    let goal: String = db_one(&db, "SELECT goal_id::text FROM goals.goals").await;
    done(&reply_to(&core, &goal, "Which day suits?").await);
    let open = on_person(&core).await;
    let card = open.iter().find(|item| item["title"] == DAY).unwrap();
    release_card(&db, vs(card, "id")).await;
    let (at, _) = notice_of(&bot, DAY).await;

    // The connection breaks once the core took the reply, so the bridge reads the answer in the goal's history.
    deliver_reply(&bot, 2, at, "Monday.", json!({}));
    confirmed(&bot, 0, 2).await;
    assert_eq!(answer_of(&db, DAY).await, (None, None));
    let answers = texts(&bot)[at..]
        .iter()
        .filter(|text| *text == "Monday it is.")
        .count();
    assert_eq!(answers, 1, "{:?}", texts(&bot));
    let history = get_json(&core, &format!("/goals/items/{goal}/talk")).await;
    let joined: Vec<&Value> = arr(&history["messages"])
        .iter()
        .filter(|entry| entry["role"] == "user" && !entry["steered_into"].is_null())
        .collect();
    assert!(joined.is_empty(), "each opened its own turn: {joined:?}");
}

#[tokio::test]
async fn telegram_a_reply_to_a_message_without_a_known_number_answers_no_other_question() {
    let room = "Which room day?";
    let (db, m, core) = start_alpha(
        "telegram_card_unnumbered",
        rs! { asks("call_day", DAY), says("I asked."), says("Noted."), asks("call_room", room), says("I asked again."), says("Which one do you mean?") },
    );
    let (url, bot) = start_bot().await;
    let _cl = start_tg(&url, &core, &scratch("telegram_card_unnumbered"));
    polling(&bot).await;
    say_ok(&core, "Book the meeting.").await;
    let card = on_person(&core).await.remove(0);
    let id = vs(&card, "id");
    // The chat shows the question and the bridge never gets the number of its message.
    bot.lock().unwrap().lose = Some(Lost::ServerError);
    release_card(&db, id).await;
    let (at, _) = notice_of(&bot, DAY).await;
    ans_ok(&core, id, json!({"option": "Friday"})).await;
    settled(&db, &m, 3).await;
    say_ok(&core, "And the room?").await;

    // "2" is Monday on both cards. The open question goes ahead on its own recommendation, as after any other message.
    deliver_reply(&bot, 2, at, "2", json!({}));
    confirmed(&bot, 0, 2).await;
    let by = |who: &str| (Some("Friday".to_owned()), Some(who.to_owned()));
    assert_eq!(answer_of(&db, room).await, by("core"));
    assert_eq!(answer_of(&db, DAY).await, by("person"));
    assert_eq!(texts(&bot).last().unwrap(), "Which one do you mean?");
}

#[tokio::test]
async fn telegram_a_failed_answer_about_an_approval_still_names_its_card() {
    let act = json!({"command": "chmod 777 no-such-file"});
    let (db, _m, core) = start_alpha(
        "telegram_approval_failed",
        rs! { call1("call_run", "bash", act), says("I asked."), says("Noted.") },
    );
    let (url, bot) = start_bot().await;
    let (lossy, _hop) = Hop::start(&core, Gap::AfterTheStart).await;
    let _cl = start_bridge(
        &url,
        &lossy,
        &scratch("telegram_approval_failed"),
        &["--agent", "alpha"],
        &[("TELEGRAM_BOT_TOKEN", BOT_TOKEN)],
    );
    polling(&bot).await;
    say_ok(&core, "Tidy up.").await;
    let card = on_person(&core).await.remove(0);
    release_card(&db, vs(&card, "id")).await;
    let (at, _) = notice_of(&bot, vs(&card, "title")).await;
    refuse_answers(&db).await;
    // The bridge loses the connection and finds the failed turn in the history.
    deliver_reply(&bot, 2, at, "Why?", json!({}));
    confirmed(&bot, 0, 2).await;
    let place = "Only its card in the app can answer this.";
    assert_eq!(texts(&bot)[at..], [NOT_SAVED, place]);
}

#[tokio::test]
async fn telegram_no_message_answers_an_approval_card() {
    let act = json!({"command": r#"chmod 777 no-such-file; echo run >> "$TMPDIR/log""#});
    let (db, m, core) = start_alpha(
        "telegram_card_approval",
        rs! { call1("call_run", "bash", act.clone()), says("I asked."), says("Noted."), says("Noted."), says("Noted."), call1("call_again", "bash", act), says("Done.") },
    );
    let (url, bot) = start_bot().await;
    let named = ["--agent", "alpha", "--app", "https://lina.example/app/"];
    let _cl = start_bridge(
        &url,
        &api(&core),
        &scratch("telegram_card_approval"),
        &named,
        &[("TELEGRAM_BOT_TOKEN", BOT_TOKEN)],
    );
    polling(&bot).await;
    ev_end(&say(&core, "Tidy up.").await, "run.completed done");
    let card = on_person(&core).await.remove(0);
    let id = vs(&card, "id").to_owned();
    release_card(&db, &id).await;
    let (at, text) = notice_of(&bot, vs(&card, "title")).await;
    let place = format!(
        "Only its card in the app can answer this: https://lina.example/app/#/talk/alpha?card={id}"
    );
    assert!(text.ends_with(&place), "{text}");

    let forwarded = json!({"type": "hidden_user", "date": ORIGIN_DATE, "sender_user_name": "Mira"});
    deliver(&bot, 2, OWNER, "approve");
    confirmed(&bot, 0, 2).await;
    deliver_reply(&bot, 3, at, "approve", json!({"forward_origin": forwarded}));
    confirmed(&bot, 0, 3).await;
    deliver_reply(&bot, 4, at, "approve", json!({}));
    confirmed(&bot, 0, 4).await;
    let open = on_person(&core).await;
    assert!(
        open.len() == 1 && open[0]["id"] == card["id"] && open[0]["todo"]["answer"].is_null(),
        "{open:?}"
    );
    assert_eq!(ran(&core), "");
    let sent = bot.lock().unwrap().sent.clone();
    let after: Vec<&str> = sent[at..].iter().map(|(_, text)| text.as_str()).collect();
    assert_eq!(after, ["Noted.", "Noted.", "Noted.", &place]);

    ans_ok(&core, &id, json!({"option": "approve"})).await;
    settled(&db, &m, 7).await;
    assert_eq!(ran(&core), "run\n", "the card itself still approves");
}

const MAY_I: &str = "May I run it?";
const YES: &str = "Yes, run it";

/// A command that asks first and writes `mark` to the log when it runs.
fn marked(mark: &str) -> String {
    format!(r#"chmod 777 no-such-file; echo {mark} >> "$TMPDIR/log""#)
}

/// A question that names `command` as its act and recommends the yes.
fn asks_act(id: &str, question: &str, command: &str) -> Reply {
    call1(
        id,
        "clarify",
        json!({
            "question": question, "choices": [YES, "No"], "recommend": YES, "yes": YES,
            "reason": "The task needs this command.", "act": {"command": command},
        }),
    )
}

#[tokio::test]
async fn telegram_a_yes_of_someone_else_grants_no_act() {
    let act = marked("run");
    let (db, m, core) = start_alpha(
        "telegram_act_others",
        rs! { asks_act("call_may", MAY_I, &act), says("I asked."), bash("call_act", &act), says("Waiting.") },
    );
    let (url, bot) = start_bot().await;
    let _cl = start_tg(&url, &core, &scratch("telegram_act_others"));
    polling(&bot).await;
    say_ok(&core, "Do it.").await;
    let card = on_person(&core).await.remove(0);
    release_card(&db, vs(&card, "id")).await;
    let (at, _) = notice_of(&bot, MAY_I).await;

    let stranger = json!({"id": STRANGER, "is_bot": false, "first_name": "Someone"});
    deliver(&bot, 2, STRANGER, YES);
    deliver_reply(&bot, 3, at, YES, json!({"from": stranger}));
    confirmed(&bot, 0, 3).await;
    assert_eq!(answer_of(&db, MAY_I).await, (None, None));
    assert_eq!(m.requests().len(), 2, "a stranger's yes starts no turn");

    // The owner forwards someone's yes. The question goes ahead on its recommendation, the same yes, and the agent tries.
    let origin = json!({"type": "hidden_user", "date": ORIGIN_DATE, "sender_user_name": "Mira"});
    deliver_fields(
        &bot,
        4,
        OWNER,
        json!({"text": YES, "forward_origin": origin}),
    );
    confirmed(&bot, 0, 4).await;
    let default = (Some(YES.to_owned()), Some("core".to_owned()));
    assert_eq!(answer_of(&db, MAY_I).await, default);
    assert_eq!(m.requests().len(), 4, "the agent tried the act");
    assert_eq!(ran(&core), "");
    assert_eq!(db_cnt(&db, "permissions.call_grants").await, 0);
    let open = on_person(&core).await;
    assert!(
        open.len() == 1 && open[0]["id"] != card["id"],
        "the act asks on its own card: {open:?}"
    );
}

#[tokio::test]
async fn telegram_a_repeated_or_late_yes_answers_one_question_and_grants_no_act() {
    let other = "May I run the other one?";
    let (act, second) = (marked("run"), marked("second"));
    let (db, m, core) = start_alpha(
        "telegram_act_once",
        rs! {
            asks_act("call_may", MAY_I, &act), says("I asked."), bash("call_act", &act), says("Waiting."),
            asks_act("call_other", other, &second), says("I asked again."),
            bash("call_repeat", &act), bash("call_second", &second), says("Waiting.")
        },
    );
    let dir = scratch("telegram_act_once");
    let (url, bot) = start_bot().await;
    let (lossy, hop) = Hop::start(&core, Gap::AfterTheAnswer).await;
    let named = ["--agent", "alpha"];
    let token = [("TELEGRAM_BOT_TOKEN", BOT_TOKEN)];
    let cl = start_bridge(&url, &lossy, &dir, &named, &token);
    polling(&bot).await;
    say_ok(&core, "Do it.").await;
    let card = on_person(&core).await.remove(0);
    release_card(&db, vs(&card, "id")).await;
    let (at, _) = notice_of(&bot, MAY_I).await;

    // The core takes the yes, and the bridge stops before it hears so and sends it again.
    deliver_reply(&bot, 2, at, YES, json!({}));
    until("the yes on its way", || async {
        (hop.count(&Method::POST) == 1).then_some(())
    })
    .await;
    drop(cl);
    let polls = bot.lock().unwrap().offsets.len();
    let _cl = start_tg(&url, &core, &dir);
    confirmed(&bot, polls, 2).await;
    let by = |who: &str| (Some(YES.to_owned()), Some(who.to_owned()));
    assert_eq!(answer_of(&db, MAY_I).await, by("person"));
    let open = on_person(&core).await;
    assert!(
        open.len() == 1 && open[0]["id"] != card["id"],
        "Telegram is no owner device, so the act asks on its own card: {open:?}"
    );
    assert_eq!(ran(&core), "");

    // A late yes to the first question, while another one with the same yes is open.
    say_ok(&core, "And the other one?").await;
    deliver_reply(&bot, 3, at, YES, json!({}));
    confirmed(&bot, polls, 3).await;
    assert_eq!(answer_of(&db, other).await, (None, None));

    // A yes to a message the bridge does not know. The agent then tries both acts.
    deliver_reply(&bot, 4, 900, YES, json!({}));
    confirmed(&bot, polls, 4).await;
    assert_eq!(answer_of(&db, other).await, by("core"));
    assert_eq!(m.requests().len(), 9, "the agent tried both acts");
    assert_eq!(ran(&core), "", "neither act ran");
    assert_eq!(db_cnt(&db, "permissions.call_grants").await, 0);
}

#[tokio::test]
async fn telegram_a_yes_to_an_act_on_the_approval_floor_only_opens_its_card() {
    let mail = "printf 'done' | mail -s report ops@example.com";
    let mut script = replies(mail, "true");
    script.push(says("Noted."));
    let (db, m, core, fakes) = guarded("telegram_act_floor", script).await;
    let (url, bot) = start_bot().await;
    let _cl = start_bridge(
        &url,
        &api(&core),
        &scratch("telegram_act_floor"),
        &["--agent", "alpha", "--app", "https://lina.example/app/"],
        &[("TELEGRAM_BOT_TOKEN", BOT_TOKEN)],
    );
    polling(&bot).await;
    let asked = on_person(&core).await.remove(0);
    release_card(&db, vs(&asked, "id")).await;
    let (at, _) = notice_of(&bot, MAY_I).await;
    deliver_reply(&bot, 2, at, YES, json!({}));
    confirmed(&bot, 0, 2).await;
    let answer = (Some(YES.to_owned()), Some("person".to_owned()));
    assert_eq!(answer_of(&db, MAY_I).await, answer);
    assert_eq!(result(&m, "call_act"), CARD_FULL);
    assert_eq!(fakes.calls(&core), "", "the yes let the mail go out");

    let card = on_person(&core).await.remove(0);
    let id = vs(&card, "id");
    assert_eq!(card["title"], "send mail");
    release_card(&db, id).await;
    let (at, text) = notice_of(&bot, "send mail").await;
    let place = format!(
        "Only its card in the app can answer this: https://lina.example/app/#/talk/alpha?card={id}"
    );
    assert!(text.ends_with(&place), "{text}");
    deliver_reply(&bot, 3, at, YES, json!({}));
    confirmed(&bot, 0, 3).await;
    let open = on_person(&core).await;
    assert!(open.len() == 1 && open[0]["id"] == card["id"], "{open:?}");
    assert_eq!(fakes.calls(&core), "", "a reply let the mail go out");
}

#[tokio::test]
async fn telegram_and_the_app_answering_together_leave_one_answer() {
    let (db, m, core) = start_alpha(
        "telegram_card_race",
        rs! { asks("call_day", DAY), says("I asked."), says("Noted.") },
    );
    let (url, bot) = start_bot().await;
    let _cl = start_tg(&url, &core, &scratch("telegram_card_race"));
    polling(&bot).await;
    ev_end(&say(&core, "Book the meeting.").await, "run.completed done");
    let card = on_person(&core).await.remove(0);
    let id = vs(&card, "id");
    release_card(&db, id).await;
    let (at, _) = notice_of(&bot, DAY).await;
    deliver_reply(&bot, 2, at, "2", json!({}));
    let ((status, body), ()) = tokio::join!(
        answer_card(&core, id, json!({"option": "Friday"})),
        confirmed(&bot, 0, 2),
    );
    let app = status == 200;
    let answer = if app { "Friday" } else { "Monday" };
    assert_eq!(
        answer_of(&db, DAY).await,
        (Some(answer.to_owned()), Some("person".to_owned())),
        "{status} {body}"
    );
    let told = bot.lock().unwrap().sent.iter().any(|(_, t)| t == SETTLED);
    assert_eq!(told, app, "the one that came second is told");
    settled(&db, &m, 3).await;
    assert_eq!(m.requests().len(), 3, "one answer, one turn");
}

const THRESHOLD: usize = 2_000_000;

fn deliver_file(bot: &Arc<Mutex<Bot>>, id: i64, name: &'static str, bytes: &[u8]) {
    host(bot, name, name, bytes, false);
    let document = json!({"file_id": name, "file_name": name, "mime_type": "video/mp4"});
    deliver_fields(bot, id, OWNER, json!({"document": document}));
}

async fn telegram_splits_files_at_the_cores_setting(name: &str, fake: Option<Fake>) {
    let address = fake.as_ref().map(Fake::address);
    let threshold = THRESHOLD.to_string();
    let mut args = vec!["--large-files-threshold", &threshold];
    if let Some(address) = &address {
        args.extend(["--large-files", address]);
    }
    let vars = [
        ("LINA_LARGE_FILES_KEY_ID", KEY_ID),
        ("LINA_LARGE_FILES_SECRET", SECRET),
    ];
    let replies = rs! { says("One."), says("Two."), says("Three.") };
    let (db, m) = (alpha_db(name), Magpie::start(replies));
    let core = Core::launch(&db, &m, &vars, &args);
    let dir = scratch(name);
    let (url, bot) = start_bot().await;
    let cl = start_tg(&url, &core, &dir);
    for (at, (name, size, stored)) in [
        ("below.mp4", THRESHOLD - 1, false),
        ("at.mp4", THRESHOLD, false),
        ("above.mp4", THRESHOLD + 1, true),
    ]
    .into_iter()
    .enumerate()
    {
        let bytes = &film()[..size];
        deliver_file(&bot, at as i64 + 1, name, bytes);
        heard_answers(&bot, at + 1).await;
        let kept = kept_input(&db).await;
        let part = &kept[at]["parts"][0];
        assert!(part["name"] == name && part["size"] == size, "{name}");
        assert_eq!(part.get("data").is_none(), stored, "{name}");
        let sha = base16ct::lower::encode_string(&Sha256::digest(bytes));
        let held = match &fake {
            Some(fake) => fake.keys("files").contains(&sha),
            None => core.home.join("large-files/files").join(&sha).exists(),
        };
        assert_eq!(held, stored, "{name}");
    }
    assert!(left_in(&cl.tmp).is_empty());
}

#[tokio::test]
async fn telegram_splits_files_at_the_setting_of_a_core_with_the_built_in_store() {
    telegram_splits_files_at_the_cores_setting("telegram_threshold", None).await;
}

#[tokio::test]
async fn telegram_splits_files_at_the_setting_of_a_core_with_an_external_store() {
    let fake = Fake::start().await;
    telegram_splits_files_at_the_cores_setting("telegram_threshold_s3", Some(fake)).await;
}

#[tokio::test]
async fn telegram_splits_files_at_8_mib_for_a_core_that_publishes_no_threshold() {
    let said = Arc::<Mutex<Vec<Value>>>::default();
    let hear = async |State(said): State<Arc<Mutex<Vec<Value>>>>, Json(body): Json<Value>| {
        said.lock().unwrap().push(body["parts"][0].clone());
        "event: assistant.completed\ndata: {\"message_id\":\"seen\",\"content\":\"Seen.\"}\n\nevent: done\ndata: {}\n\n"
    };
    let older = Router::new()
        .route(
            "/api/lina/talk/files",
            axum_post(async || StatusCode::NO_CONTENT),
        )
        .route("/api/lina/agents/alpha/talk", axum_post(hear))
        .layer(axum::extract::DefaultBodyLimit::disable())
        .with_state(Arc::clone(&said));
    let core = format!("http://{}/api/lina", serve(older).await);
    let dir = scratch("telegram_older_core");
    let (url, bot) = start_bot().await;
    let _cl = start_tg_at(&url, &core, &dir);
    deliver_file(&bot, 1, "at.mp4", &film()[..8 * 1024 * 1024]);
    deliver_file(&bot, 2, "above.mp4", &film()[..8 * 1024 * 1024 + 1]);
    assert_eq!(heard_answers(&bot, 2).await, ["Seen.", "Seen."]);
    let said = said.lock().unwrap();
    assert!(said[0]["data"].is_string() && said[1].get("data").is_none());
    assert_eq!(said[1]["size"], 8 * 1024 * 1024 + 1);
}
