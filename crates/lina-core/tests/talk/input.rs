//! One input shape for every client (lina#646): what each client sends reaches the core as parts with the client's
//! name, and what the owner types is masked before a turn stores it or sends it to a model.

use std::sync::mpsc;

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use regex::Regex;
use sha2::{Digest, Sha256};

use super::*;

const GOLDEN: &str = include_str!("golden/plain_request.json");
const PLAIN: &str = "  Plan the week.\n\n한국어도 그대로, let x = 1; PATH=/usr/bin  ";

/// What one plain-text message makes the model read, without what is not the input's to change: the system prompt
/// and the tool list follow `library/` and the tools, and the dates and the clock follow the day the test runs.
fn plain_request(body: &Value) -> Value {
    let day = Regex::new(r"\d{4}-\d{2}-\d{2}").unwrap();
    let clock = Regex::new(r"\d{2}:\d{2}").unwrap();
    let weekday = Regex::new(r"\b(Mon|Tue|Wed|Thu|Fri|Sat|Sun)(day|sday|nesday|urday)?\b").unwrap();
    let text = serde_json::to_string(&body["messages"][1]).unwrap();
    let text = day.replace_all(&text, "DATE");
    let text = clock.replace_all(&text, "TIME");
    let text = weekday.replace_all(&text, "WEEKDAY");
    let mut shaped = body.clone();
    shaped["messages"] = json!([{"role": "system"}, serde_json::from_str::<Value>(&text).unwrap()]);
    shaped["tools"] = Value::Null;
    shaped
}

/// A client that names itself in the header, or none.
fn sender(client: Option<&str>) -> reqwest::Client {
    let mut headers = reqwest::header::HeaderMap::new();
    headers.insert("x-lina-token", TOKEN.parse().unwrap());
    if let Some(client) = client {
        headers.insert("x-lina-client", client.parse().unwrap());
    }
    reqwest::Client::builder()
        .no_proxy()
        .default_headers(headers)
        .build()
        .unwrap()
}

async fn post_as(core: &Core, client: Option<&str>, path: &str, body: &Value) -> (u16, Value) {
    let r = sender(client)
        .post(format!("{}{path}", api(core)))
        .json(body)
        .send()
        .await
        .unwrap();
    let status = r.status().as_u16();
    (status, r.json().await.unwrap_or(Value::Null))
}

async fn talk_as(core: &Core, client: &str, body: &Value) -> reqwest::Response {
    let r = sender(Some(client))
        .post(format!("{}/alpha/talk", core.agents))
        .json(body)
        .send()
        .await
        .unwrap();
    assert!(r.status() == 200 && r.headers()["content-type"] == "text/event-stream");
    r
}

/// Sends `body` as a steer while the first turn streams its answer, and lets that turn end.
async fn steered_by(core: &Core, release: &mpsc::Sender<()>, client: &str, body: &Value) {
    let (mut first, mut b1) = (send(core, "alpha", "First.").await, String::new());
    read(&mut first, &mut b1, Some("event: assistant.delta")).await;
    let (mut steer, mut b2) = (talk_as(core, client, body).await, String::new());
    read(&mut steer, &mut b2, None).await;
    assert_eq!(frames(&b2)[0].data["delivery"], "steered");
    release.send(()).unwrap();
    read(&mut first, &mut b1, None).await;
}

fn gated() -> (mpsc::Sender<()>, Vec<Reply>) {
    let (release, gate) = mpsc::channel();
    let replies =
        rs! { Reply::Gated(vec!["First ".into(), "answer.".into()], gate), says("Second answer.") };
    (release, replies)
}

fn text_part(text: &str) -> Value {
    json!({"type": "text", "text": text})
}

fn fake(prefix: &str, length: usize) -> String {
    let body: String = "aB3dE5gH7jK9mN1pQ".chars().cycle().take(length).collect();
    format!("{prefix}{body}")
}

/// Every stored row and every request the model got, searched for `secret`.
async fn holders(db: &Database, m: &Magpie, secret: &str) -> (i64, usize) {
    let sql = "SELECT count(*) FROM talk.messages WHERE content LIKE '%' || $1 || '%' OR native::text LIKE '%' || $1 || '%'";
    let sent = m
        .requests()
        .iter()
        .filter(|r| r.body.to_string().contains(secret))
        .count();
    (q1(db, sql, &[&secret]).await, sent)
}

async fn kept_input(db: &Database) -> Vec<Value> {
    db_col(db, "SELECT native->'input' FROM talk.messages WHERE native->'input' IS NOT NULL ORDER BY message_id").await
}

#[tokio::test]
async fn a_steered_message_keeps_every_part_and_its_client() {
    let db = alpha_db("input_parts");
    let work = workdir(&db, "input_parts");
    fs::write(work.join("notes.txt"), "Read me.\n").unwrap();
    let addr = serve_text("/page.txt", "A page.").await;
    let (release, replies) = gated();
    let (m, core) = run(&db, replies);
    let (todo, blob) = ("buy milk\n", [0xff_u8, 0x00, 0x01]);
    let (url_target, b64) = (format!("http://{addr}/page.txt"), |b: &[u8]| {
        STANDARD.encode(b)
    });
    let body = json!({"parts": [
        text_part("Take these in. See @file:notes.txt"),
        {"type": "image", "url": url()},
        {"type": "screen_capture", "url": url()},
        {"type": "file", "name": "todo.txt", "media_type": "text/plain", "data": b64(todo.as_bytes())},
        {"type": "file", "name": "blob.bin", "media_type": "application/octet-stream", "data": b64(&blob)},
        {"type": "reference", "kind": "url", "target": url_target},
    ]});
    steered_by(&core, &release, "desktop", &body).await;

    let file = |name: &str, media: &str, bytes: &[u8]| {
        json!({"type": "file", "name": name, "media_type": media, "size": bytes.len(),
               "sha256": format!("{:x}", Sha256::digest(bytes)), "data": b64(bytes)})
    };
    let kept = json!({"client": "desktop", "parts": [
        {"type": "text"},
        {"type": "reference", "kind": "file", "target": "notes.txt"},
        {"type": "image"},
        {"type": "screen_capture"},
        file("todo.txt", "text/plain", todo.as_bytes()),
        file("blob.bin", "application/octet-stream", &blob),
        {"type": "reference", "kind": "url", "target": url_target},
    ]});
    assert_eq!(kept_input(&db).await, [kept]);
    let content: String = db_one(
        &db,
        "SELECT content FROM talk.messages WHERE native->'input' IS NOT NULL",
    )
    .await;
    let words = content.split_once("\n\n").unwrap().1;
    for line in [
        "Take these in. See @file:notes.txt\n\n--- Attached Context ---",
        "@file:notes.txt\n```\nRead me.\n\n```",
        "todo.txt\n```\nbuy milk\n\n```",
        "@url:http://",
        "A page.",
        "--- Attached files ---\n- blob.bin (application/octet-stream, 3 bytes)",
    ] {
        assert!(words.contains(line), "{line:?} is not in {words:?}");
    }
    let sent = requests(&m);
    assert_eq!(images(&sent[1]), [url(), url()]);
    assert!(text_of(sent[1].last().unwrap()).contains("buy milk"));
}

#[tokio::test]
async fn a_message_names_its_client_and_the_old_body_is_refused() {
    let (db, m, core) = start_alpha("input_wire", vec![]);
    let hello = json!({"parts": [text_part("Hello.")]});
    let id = "5c0a8b30-6b7e-4d86-9f0b-1f1cb1bc4a2e";
    for (client, want) in [
        (None, "unknown_client"),
        (Some("toaster"), "unknown_client"),
    ] {
        for path in [
            "/agents/alpha/talk".to_owned(),
            format!("/goals/items/{id}/talk"),
            format!("/goals/items/{id}/answer"),
        ] {
            let (st, body) = post_as(&core, client, &path, &hello).await;
            assert!(
                st == 400 && body["error"]["code"] == want,
                "{path} {client:?} {body}"
            );
            let said = vs(&body["error"], "message");
            assert!(
                said.contains("X-Lina-Client")
                    && said.contains("web, desktop, mobile, glasses, telegram")
            );
        }
    }
    for old in [
        json!({"message": "Hello."}),
        json!({"parts": [text_part("Hello.")], "images": [url()]}),
        json!({"parts": [text_part("Hello.")], "message": "Hello."}),
    ] {
        let (st, body) = post_as(&core, Some("web"), "/agents/alpha/talk", &old).await;
        assert!(
            st == 400 && body["error"]["code"] == "invalid_talk_body",
            "{old} {body}"
        );
    }
    for (parts, want, status) in [
        (json!([]), "empty_message", 400),
        (json!([text_part("  \n")]), "empty_message", 400),
        (
            json!([text_part(&"a".repeat(4001))]),
            "message_too_long",
            413,
        ),
        (
            json!([{"type": "file", "name": "a", "media_type": "b/c", "data": "not base64!"}]),
            "invalid_file",
            400,
        ),
        (
            json!([{"type": "image", "url": "https://example.com/dot.png"}]),
            "invalid_image",
            400,
        ),
    ] {
        let (st, body) = post_as(
            &core,
            Some("web"),
            "/agents/alpha/talk",
            &json!({"parts": parts}),
        )
        .await;
        assert!(
            st == status && body["error"]["code"] == want,
            "{parts} {body}"
        );
    }
    assert!(
        m.requests().is_empty()
            && db_one::<i64>(&db, "SELECT count(*) FROM talk.messages").await == 0
    );
}

#[tokio::test]
async fn a_secret_in_any_part_reaches_neither_the_row_nor_the_model() {
    let (key, token, found, past) = (
        fake("sk-", 30),
        fake("ghp_", 36),
        fake("sk-", 32),
        "hunter2pw",
    );
    // 1. A text part of an ordinary message.
    {
        let (db, m, core) = start_alpha("input_secret_text", rs! { says("Noted.") });
        say_ok(&core, &format!("Use {key} and {token} for the deploy.")).await;
        for secret in [&key, &token] {
            assert_eq!(holders(&db, &m, secret).await, (0, 0), "{secret}");
        }
        let content: String =
            db_one(&db, "SELECT content FROM talk.messages WHERE role = 'user'").await;
        assert!(content.contains("for the deploy."));
    }
    // 2. A text, a text file and a reference to an address with credentials, in a steered message.
    {
        let db = alpha_db("input_secret_parts");
        let page: &'static str = format!("Deploy notes: use {found} later.").leak();
        let addr = serve_text("/page.txt", page).await;
        let (release, replies) = gated();
        let (m, core) = run(&db, replies);
        let address = format!("http://deploy:{past}@{addr}/page.txt?token=abcd1234efgh");
        let body = json!({"parts": [
            text_part(&format!("Use {key} for the deploy.")),
            {"type": "file", "name": "env.txt", "media_type": "text/plain", "data": STANDARD.encode(format!("token: {token}\n"))},
            {"type": "reference", "kind": "url", "target": address},
        ]});
        steered_by(&core, &release, "mobile", &body).await;
        for secret in [&key, &token, &found, past, "abcd1234efgh"] {
            assert_eq!(holders(&db, &m, secret).await, (0, 0), "{secret}");
        }
        let content: String = db_one(
            &db,
            "SELECT content FROM talk.messages WHERE native->'input' IS NOT NULL",
        )
        .await;
        assert!(
            content.contains("Deploy notes: use ") && content.contains("for the deploy."),
            "{content}"
        );
        let target = kept_input(&db).await[0]["parts"][2]["target"].clone();
        assert_eq!(
            target,
            json!(format!("http://***:***@{addr}/page.txt?token=***"))
        );
    }
}

#[tokio::test]
async fn text_without_a_secret_is_stored_as_it_was_typed() {
    let typed = "한국어 문장도 그대로.\nlet x = 1;\nPATH=/usr/bin\nSee https://example.com/a?lang=en at 12:30.";
    let (db, _m, core) = start_alpha("input_plain_text", rs! { says("Noted.") });
    say_ok(&core, typed).await;
    let content: String =
        db_one(&db, "SELECT content FROM talk.messages WHERE role = 'user'").await;
    assert_eq!(content.split_once("\n\n").unwrap().1, typed);
}

#[tokio::test]
async fn a_picture_with_no_text_is_a_message() {
    let (db, m, core) = start_alpha("input_picture", rs! { says("A red dot.") });
    let body = json!({"parts": [{"type": "image", "url": url()}]});
    let f = frames(&whole(talk_as(&core, "mobile", &body).await).await);
    done(&f);
    assert_eq!(images(&requests(&m)[0]), [url()]);
    let rows: i64 = db_one(
        &db,
        "SELECT count(*) FROM talk.messages WHERE role = 'user' AND native->'parts' IS NOT NULL",
    )
    .await;
    assert_eq!(rows, 1);
}

#[tokio::test]
async fn an_answered_to_do_starts_a_turn_from_the_client_that_answered() {
    let db = alpha_db("input_answer");
    let todo = open_todo_why(
        &db,
        "alpha",
        "Call the plumber",
        "The pipes wait.",
        None,
        &[],
    )
    .await;
    let (m, core) = run(&db, rs! { says("Noted.") });
    let (st, body) = post_as(
        &core,
        Some("glasses"),
        &format!("/goals/items/{todo}/answer"),
        &json!({"text": "Tomorrow morning"}),
    )
    .await;
    assert_eq!(st, 200, "{body}");
    ended_turns(&db, 1).await;
    let kept = kept_input(&db).await;
    assert_eq!(
        kept,
        [json!({"client": "glasses", "parts": [{"type": "text"}]})]
    );
    let said = last_said(m.requests().last().unwrap());
    assert!(said.contains("Tomorrow morning"), "{said}");
}

#[tokio::test]
async fn plain_text_reaches_the_model_as_it_did_before_the_input_shape() {
    let (_db, m, core) = start_alpha("input_golden", rs! { says("Hello.") });
    say_ok(&core, PLAIN).await;
    let golden: Value = serde_json::from_str(GOLDEN).unwrap();
    assert_eq!(plain_request(&last_body(&m)), golden);
}
