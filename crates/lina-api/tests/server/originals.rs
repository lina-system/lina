// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! What people write stays as they wrote it, from a messenger to the owner's screens and
//! Telegram, also when it looks like it holds a secret.

use std::time::Duration;

use lina_api::Config;
use lina_api::backend::*;
use lina_api::json::Json;

use crate::common::*;
use crate::nodes::open;

/// Everyday Korean, code, settings, addresses and mails. The last ones have the form of a key.
const ORIGINALS: [&str; 36] = [
    "와이파이 비번: sunny-day-2026",
    "암호: 내일 정하자",
    "비밀번호：가나다라 맞지?",
    "현관 비밀번호: 1234* 누르고 들어와",
    "패스워드 = 아직 안 정함",
    "토큰 얘기는 내일 하자. 인증번호는 482913이래",
    "계좌 110-234-567890 김민아, 3만원 보내줘",
    "제 번호는 010-1234-5678이에요 😀",
    "page_token=CAUQAA",
    "max_token=4096",
    "next_token: null",
    "password: string",
    "interface Login { user: string; password: string; token?: string }",
    "token = lexer.next()",
    "let token = parser.token(); // token: Token",
    "use std::pin::Pin; fn poll(self: Pin<&mut Self>)",
    "def sign(secret: bytes, signature: str = \"\") -> bool:",
    "if (password === confirmPassword) { return true; }",
    "const { accessToken, secretKey } = await getCredentials();",
    "SELECT token, passwd FROM users WHERE sig = 'none';",
    "export API_KEY=your-key-here",
    "DATABASE_URL=postgres://app:app@localhost:5432/dev",
    "[auth]\npassword_file = /run/secrets/db\ntoken = \"${TOKEN}\"",
    r#"{"api_key": "a\"b c", "max_tokens": 1024, "password": null}"#,
    "https://example.com/list?page_token=CAUQAA&sig=abc%3D&b=1",
    "git clone https://me:pw@example.com/a.git",
    "curl -H 'Authorization: Bearer abc.def' https://example.com",
    "email signature: Kim",
    "Subject: Your password: how to change it\n\nHi Kim,\nthe password: field moved.\n\nBest, Lee",
    "the bearer of bad news",
    "  two  spaces,\ta tab and a line end \n",
    "a <b>tag</b> &amp; [redacted] stay",
    "ghp_a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1",
    "eyJhbGciOiJIUzI1.eyJzdWIiOiIxMjM0.a1b2c3d4e5f6",
    "sk-test-0123456789abcdef0123",
    "-----BEGIN PRIVATE KEY-----\nMIIEabc\n-----END PRIVATE KEY-----",
];

fn post(host: &Host, path: &str, body: &str) -> Json {
    let answer = host.raw(&format!(
        "POST /api/lina/{path} HTTP/1.1\r\nX-Lina-Token: {TOKEN}\r\nX-Lina-Client: telegram\r\nContent-Length: {}\r\n\r\n{body}",
        body.len()
    ));
    let (head, body) = answer.split_once("\r\n\r\n").unwrap();
    assert!(head.starts_with("HTTP/1.1 200 "), "{head}\n{body}");
    Json::parse(body).unwrap()
}

/// What Telegram shows next. It is confirmed, so the one after it can come.
fn sent(host: &Host) -> Json {
    let send = post(host, "telegram/outbox/claim", r#"{"bot":7}"#);
    let send = send.get("send").unwrap().clone();
    let receipt = format!(
        r#"{{"bot":7,"key":{},"attempt":{},"outcome":"received","error_code":null}}"#,
        send.get("key").expect("a send is due"),
        send.get("attempt").unwrap(),
    );
    post(host, "telegram/outbox/receipt", &receipt);
    send
}

fn history(host: &Host) -> Vec<String> {
    let messages = host.history().into_iter();
    messages.map(|(.., content)| content).collect()
}

#[test]
fn a_messenger_message_is_stored_and_read_as_it_was_written() {
    let mut batch = vec![r#"{"type":"batch","version":1,"source":"example/owner"}"#.to_owned()];
    for (id, original) in ORIGINALS.iter().enumerate() {
        let body = Json::from(*original);
        let time = 1_700_000_000_000_000 + id as i64;
        batch.push(format!(
            r#"{{"type":"message","room":"r{id}","room_name":{body},"native_id":"1","author":{{"id":"u","name":{body}}},"timestamp_us":{time},"body":{body},"attachments":[{{"name":{body}}}]}}"#
        ));
    }
    batch.push(r#"{"type":"status","status":"ok"}"#.into());
    let channels = MemoryChannels::default();
    let (store, script) = (MemoryStore::default(), Script::default());
    let host = Host::with_channels(store, &channels, &script, Config::default());
    eventually(|| host.get("/health/ready").status == 200);
    let source = "channels/batches?source=example%2Fowner";
    let stored = post(&host, source, &batch.join("\n"));
    assert_eq!(
        stored.get("stored"),
        Some(&Json::Int(ORIGINALS.len() as i64))
    );

    for (id, original) in ORIGINALS.iter().enumerate() {
        let query = format!("messages?source=example%2Fowner&room=r{id}");
        let page = host.get(&format!("/api/lina/channels/{query}")).body;
        let message = &page.get("messages").unwrap().list()[0];
        assert_eq!(message.text_at(&["text"]), Some(*original));
        let shown = message.to_string();
        let written = Json::from(*original).to_string();
        // The room, the author, the text and the file.
        assert_eq!(shown.matches(&written).count(), 4, "{shown}");
    }
    let page = host.get("/api/lina/channels/messages?text=sunny-day-2026");
    assert_eq!(page.body.get("messages").unwrap().list().len(), 1);
}

#[test]
fn an_answer_and_a_message_are_shown_as_they_were_written() {
    let (store, script) = (MemoryStore::default(), Script::default());
    let host = Host::start(&store, &script);
    for (id, original) in ORIGINALS.iter().enumerate() {
        let (_, talk) = host.say(&format!("says {original}"));
        assert_eq!(talk.answer.as_deref(), Some(*original));

        let text = Json::from(format!("says {original}"));
        let body = format!(
            r#"{{"key":"telegram:7:message:{id}","kind":"message","text":{text},"forwarded":false,"message":{{"text":{text}}}}}"#
        );
        post(&host, "telegram/inbound", &body);
        eventually(|| history(&host).len() == 4 * (id + 1));
        eventually(|| host.answers().len() == 2 * (id + 1));
        assert_eq!(sent(&host).text_at(&["text"]), Some(*original));

        let shown = history(&host);
        let [asked, answered, asked_there, answered_there] = &shown[4 * id..] else {
            panic!("two exchanges");
        };
        assert_eq!([asked, asked_there], [&format!("says {original}"); 2]);
        assert_eq!([answered, answered_there], [original; 2]);
    }
}

#[test]
fn a_mail_is_shown_for_approval_and_goes_out_as_it_was_written() {
    let (store, script) = (MemoryStore::default(), Script::default());
    let host = Host::start(&store, &script);
    for original in ORIGINALS {
        // A subject is one line.
        let subject = original.lines().next().unwrap().replace('\t', " ");
        host.say(&format!("mail {subject}\n{original}"));
        let card = host.open_cards().remove(0);
        let expected = format!("Subject: {subject}\n\n{original}");
        let view = host.get(&format!("/api/lina/goals/items/{card}")).body;
        let read = view.text_at(&["todo", "approval", "words", "text"]);
        assert!(read.unwrap().contains(&expected), "{view}");
        let telegram = sent(&host);
        let telegram = telegram.text_at(&["text"]).unwrap();
        assert!(telegram.ends_with(&expected), "{telegram}");

        assert_eq!(host.answer(&card, "approve").status, 200);
        script.with(|state| {
            let send = state.sends.last().unwrap();
            assert_eq!((&*send.subject, &*send.body), (&*subject, original));
        });
    }
}

#[test]
fn a_report_and_an_error_are_shown_as_they_were_written() {
    let (store, script) = (MemoryStore::default(), Script::default());
    let host = open(&store, &script, Duration::from_secs(15));
    for original in ["와이파이 비번: sunny-day-2026", "password: string", TOKEN] {
        host.say(&format!("work {original}"));
        let held = host.offer("a").unwrap();
        host.begin("a", &held);
        assert_eq!(host.end("a", &held, "0", original).0, 204);
        let send = sent(&host);
        let own = |name| send.text_at(&["own", name]).unwrap().to_owned();
        assert_eq!(own("title"), format!("work {original}"));
        assert_eq!(own("detail"), original);
        assert!(history(&host).last().unwrap().contains(original));

        let mut message = None;
        let id = Uuid::random().unwrap().to_string();
        let asked = format!("fails {original}");
        let talk = host.client.talk("lina", &id, &asked, None, |event, data| {
            if event == "error" {
                message = data.text_at(&["message"]).map(str::to_owned);
            }
        });
        talk.unwrap();
        assert_eq!(message.as_deref(), Some(original));
    }
}
