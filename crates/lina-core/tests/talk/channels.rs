use std::fs::File;
use std::net::TcpListener as StdListener;
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::SystemTime;

use axum::extract::{Path as AxumPath, State};
use axum::routing::post as axum_post;
use axum::{Json, Router};
use chrono::{DateTime, Utc};
use reqwest::StatusCode;

use crate::server::{OWNER_ADDRESS, owner_args};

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
        let f = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("{name}.jsonl"));
        fs::write(&f, ls.join("\n")).unwrap();
        db.lina_core(&["keep", "channels", f.to_str().unwrap()]);
    };
    let msg_id = async |room: &str, id: &str| -> i64 {
        q1(&db, "SELECT m.message_id FROM memory.channel_messages AS m JOIN memory.channel_rooms AS r USING (room_id) WHERE r.key = $1 AND m.key = $2", &[&room, &id]).await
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

#[derive(Default)]
struct Bot {
    pending: Vec<Value>,
    offsets: Vec<Option<i64>>,
    sent: Vec<(i64, String)>,
}

async fn bot_method(
    State(bot): State<Arc<Mutex<Bot>>>,
    AxumPath((path, method)): AxumPath<(String, String)>,
    Json(body): Json<Value>,
) -> Json<Value> {
    assert!(path == format!("bot{BOT_TOKEN}"));
    let mut b = bot.lock().unwrap();
    let res = match method.as_str() {
        "getUpdates" => {
            let off = body["offset"].as_i64();
            b.offsets.push(off);
            let min = off.unwrap_or(i64::MIN);
            b.pending.retain(|u| u["update_id"].as_i64() >= Some(min));
            json!(b.pending)
        }
        "sendMessage" => {
            b.sent
                .push((body["chat_id"].as_i64().unwrap(), vs(&body, "text").into()));
            json!({"message_id": b.sent.len()})
        }
        _ => panic!("no Bot API method {method}"),
    };
    Json(json!({"ok": true, "result": res}))
}

struct TgClient {
    child: Child,
    log: PathBuf,
}
impl Drop for TgClient {
    fn drop(&mut self) {
        let _ = (self.child.kill(), self.child.wait());
    }
}

#[tokio::test]
async fn telegram_turns_chunking_stranger_and_error_redaction() {
    let start_bot = async || -> (String, Arc<Mutex<Bot>>) {
        let bot = Arc::new(Mutex::new(Bot::default()));
        let addr = serve(
            Router::new()
                .route("/{bot}/{method}", axum_post(bot_method))
                .with_state(Arc::clone(&bot)),
        )
        .await;
        (format!("http://{addr}"), bot)
    };
    let start_tg = |bot_api: &str, core: &Core, dir: &Path| -> TgClient {
        let log = dir.join("stderr");
        let stderr = File::options()
            .append(true)
            .create(true)
            .open(&log)
            .unwrap();
        let child = Command::new(env!("CARGO_BIN_EXE_lina-telegram"))
            .args([
                "--core",
                &api(core),
                "--agent",
                "alpha",
                "--owner",
                &OWNER.to_string(),
                "--bot-api",
                bot_api,
            ])
            .arg("--receipts")
            .arg(dir.join("receipts.json"))
            .env("TELEGRAM_BOT_TOKEN", BOT_TOKEN)
            .env("LINA_APP_TOKEN", TOKEN)
            .stdout(Stdio::null())
            .stderr(stderr)
            .spawn()
            .unwrap();
        TgClient { child, log }
    };
    let deliver = |bot: &Arc<Mutex<Bot>>, id: i64, from: i64, text: &str| {
        let u = json!({"update_id": id, "message": {"message_id": id, "date": 0, "chat": {"id": CHAT, "type": "private"}, "from": {"id": from, "is_bot": false, "first_name": "Someone"}, "text": text}});
        bot.lock().unwrap().pending.push(u);
    };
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
        let db = support::database("telegram_no_token");
        let core = Core::start(&db, &Magpie::start(vec![]));
        let dead = StdListener::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap();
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
        .header("x-hermes-session-token", TOKEN)
        .header("x-forwarded-for", OWNER_ADDRESS)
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
