use std::process::Command;
use std::time::SystemTime;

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
