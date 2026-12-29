// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! The built core, Telegram bridge, node and terminal client as separate processes on localhost.
//! Only Telegram itself is played by this test.

mod common;

use std::fs;
use std::io::{Read, Write};
use std::net::TcpStream;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::process::Command;

use common::{BOT_TOKEN, OWNER, Process, Telegram, int, program, wait};
use lina_api::client::Client;
use lina_api::json::Json;

/// The hash of `["demo",null,null,null,null]`.
const SETUP: &str = "564be58e92faa41d64956988ca91783852539bd04ac602e4dcec7e149af6f050";

/// One core and what connects to it. Each part ends with this.
struct World {
    folder: PathBuf,
    _core: Process,
    address: String,
    telegram: Telegram,
}

impl World {
    fn new(name: &str) -> Self {
        let folder = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("apps-{name}"));
        let _ = fs::remove_dir_all(&folder);
        fs::create_dir_all(&folder).unwrap();
        let core = Process::start(
            Command::new(env!("CARGO_BIN_EXE_lina-core"))
                .current_dir(&folder)
                .args(["--local-demo", "--listen", "127.0.0.1:0"])
                .args(["--token-file", "token"]),
        );
        let line = core.read("LOCAL DEMO on ");
        let address = line.split_once("http://").unwrap().1.to_owned();
        core.read("A lina-node joins as local-demo-node");
        Self {
            telegram: Telegram::start(),
            folder,
            _core: core,
            address,
        }
    }

    fn bridge(&self) -> Process {
        self.bridge_with(&["--language", "en"])
    }

    fn bridge_with(&self, options: &[&str]) -> Process {
        fs::write(self.folder.join("bot"), BOT_TOKEN).unwrap();
        Process::start(
            Command::new(program("lina-telegram"))
                .current_dir(&self.folder)
                .args([
                    "--bot-api",
                    &self.telegram.address,
                    "--bot-token-file",
                    "bot",
                ])
                .args(["--core", &format!("http://{}/api/lina", self.address)])
                .args(["--core-token-file", "token", "--offset-file", "offset"])
                .args(["--owner", &OWNER.to_string()])
                .args(options),
        )
    }

    fn node_token(&self) -> String {
        fs::read_to_string(self.folder.join("token.node")).unwrap()
    }

    fn node(&self) -> Process {
        let tool = self.folder.join("worker");
        fs::write(
            &tool,
            "#!/bin/sh\nread -r brief\necho \"$brief\" >> starts\n[ \"$brief\" = hold ] && exec sleep 60\necho \"result of $brief\"\n",
        )
        .unwrap();
        fs::set_permissions(&tool, fs::Permissions::from_mode(0o700)).unwrap();
        Process::start(
            Command::new(program("lina-node"))
                .current_dir(&self.folder)
                .args(["--serve", &self.address, "local-demo-node", "state"])
                .args(["demo", "./worker"])
                .env("LINA_NODE_TOKEN", self.node_token()),
        )
    }

    fn starts(&self) -> String {
        fs::read_to_string(self.folder.join("starts")).unwrap_or_default()
    }

    fn chat(&self) -> Process {
        let chat = Process::start(
            Command::new(env!("CARGO_BIN_EXE_lina-core"))
                .current_dir(&self.folder)
                .args(["chat", "--server", &format!("http://{}", self.address)])
                .args(["--token-file", "token"]),
        );
        chat.read("Connected to ");
        chat
    }

    fn presses(&self, id: i64, data: &str) {
        self.telegram.update(
            id,
            &format!(
                r#""callback_query":{{"id":"{id}","from":{{"id":{OWNER}}},"message":{{"message_id":1,"chat":{{"id":{OWNER}}}}},"data":"{data}"}}"#
            ),
        );
    }

    /// The update is stored: Telegram may forget it, on the wire and on disk.
    fn passes(&self, id: i64) {
        wait("the offset to move", || {
            self.telegram.seen().offset == Some(id + 1)
        });
        let saved = fs::read_to_string(self.folder.join("offset")).unwrap();
        assert_eq!(saved.split(' ').nth(1), Some(&*(id + 1).to_string()));
    }

    /// The goal is done, with every step verified.
    fn completes(&self, title: &str) {
        let token = fs::read_to_string(self.folder.join("token")).unwrap();
        let client = Client::new(&format!("http://{}", self.address), &token).unwrap();
        wait("the goal to complete", || {
            let items = client.items("kind=goal&final=true").unwrap().body;
            let goals = items.get("items").unwrap().list().iter();
            goals
                .filter(|item| item.text_at(&["title"]) == Some(title))
                .any(|item| {
                    let count = |name| int(item.get("goal").unwrap().get(name));
                    item.text_at(&["state"]) == Some("done")
                        && (count("tasks_verified"), count("tasks_planned")) == (Some(1), Some(1))
                })
        });
    }

    /// What a node sends that speaks the protocol by hand.
    fn as_node(&self, route: &str, body: &str) -> (u16, Json) {
        let mut stream = TcpStream::connect(&self.address).unwrap();
        write!(
            stream,
            "POST /api/lina/node/{route} HTTP/1.1\r\nAuthorization: Bearer {}\r\nContent-Length: {}\r\n\r\n{body}",
            self.node_token(),
            body.len()
        )
        .unwrap();
        let mut answer = String::new();
        stream.read_to_string(&mut answer).unwrap();
        let (head, body) = answer.split_once("\r\n\r\n").unwrap();
        let status = head.split(' ').nth(1).unwrap().parse().unwrap();
        (status, Json::parse(body).unwrap_or(Json::Null))
    }
}

/// The callback data of the approve and the reject button.
fn buttons(message: &Json) -> [String; 2] {
    let rows = message.get("reply_markup").unwrap();
    let row = rows.get("inline_keyboard").unwrap().list()[0].list();
    assert_eq!(row[0].text_at(&["text"]), Some("Approve"));
    assert_eq!(row[1].text_at(&["text"]), Some("Reject"));
    [0, 1].map(|i| row[i].text_at(&["callback_data"]).unwrap().to_owned())
}

#[test]
fn telegram_and_the_terminal_share_one_conversation_and_one_approval() {
    let world = World::new("telegram");
    let bridge = world.bridge();
    let mut chat = world.chat();
    world.telegram.says(10, "hello");
    world.passes(10);
    world.telegram.shown("[local demo] You said: hello");
    chat.enter("/history");
    chat.read("[you] hello");
    chat.read("[lina] [local demo] You said: hello");

    // Asked in the terminal, approved in Telegram.
    chat.enter("send see you at nine");
    chat.read("Something waits for your approval");
    let (request, _) = world.telegram.shown("see you at nine");
    let [approve, reject] = buttons(&request);
    world.presses(11, &approve);
    world.presses(12, &reject);
    world.presses(13, &approve);
    world.passes(13);
    wait("the answers to the presses", || {
        world.telegram.seen().notices.len() == 3
    });
    assert_eq!(world.telegram.seen().notices, ["Approved and sent."; 3]);
    chat.enter("/approvals");
    chat.read("Nothing waits for your approval.");
    world.completes("send see you at nine");

    // Asked in Telegram, rejected there, and the terminal hears of it over its cursor.
    world.telegram.says(14, "send no thanks");
    chat.read("Something waits for your approval");
    let (request, _) = world.telegram.shown("\n\nno thanks");
    let [approve, reject] = buttons(&request);
    world.presses(15, &reject);
    world.presses(16, &approve);
    world.passes(16);
    wait("the answers to the presses", || {
        world.telegram.seen().notices.len() == 5
    });
    assert_eq!(
        world.telegram.seen().notices[3..],
        ["Rejected. Nothing was sent."; 2]
    );
    chat.enter("/goals");
    chat.read("send no thanks [stuck] 0/1 steps verified");

    drop(bridge);
    let _bridge = world.bridge();
    world.telegram.says(17, "still there?");
    world.telegram.shown("You said: still there?");
    for text in ["You said: hello", "see you at nine", "\n\nno thanks"] {
        assert_eq!(world.telegram.shown(text).1, 1, "{text} was sent again");
    }
}

#[test]
fn the_node_works_for_the_conversation_and_an_old_claim_changes_nothing() {
    let world = World::new("node");
    let _bridge = world.bridge();
    let mut chat = world.chat();
    world.telegram.says(30, "work sort the photos");
    world.telegram.shown("I give this to a node.");

    // A node takes the job and is never heard of again.
    let (_, offer) = world.as_node(
        "poll",
        r#"{"build":"0.0.1","tools":["demo"],"room":1,"claims":[],"facts":{}}"#,
    );
    let field = |name| offer.text_at(&["prepare", name]).unwrap().to_owned();
    let (run, claim) = (field("run"), field("claim"));
    let start = format!(
        r#"{{"start":{{"run":"{run}","claim":"{claim}","observed":{{"node":"0.0.1","setup":"{SETUP}"}}}}}}"#
    );
    let (_, given) = world.as_node("poll", &start);
    let brief = given.text_at(&["run", "brief"]);
    assert_eq!(brief, Some("sort the photos"));
    chat.enter("/goals");
    chat.read("work sort the photos [running] 0/1");

    let _node = world.node();
    let (_, times) = world.telegram.shown("result of sort the photos");
    assert_eq!(times, 1);
    let end =
        format!(r#"{{"claim":"{claim}","cause":"exit","exit_code":0,"result":"old","head":null}}"#);
    let (status, answer) = world.as_node(&format!("runs/{run}/end"), &end);
    let code = answer.text_at(&["error", "code"]);
    assert_eq!((status, code), (409, Some("stale_claim")));
    assert_eq!(world.starts(), "sort the photos\n");
    chat.enter("/history");
    chat.read("[lina] Finished \"work sort the photos\".");
    chat.read("result of sort the photos");
    world.completes("work sort the photos");
    chat.enter("report");
    chat.read("The latest report: Finished \"work sort the photos\".");

    // Work that is no longer wanted is ended on the node, which is then free again.
    chat.enter("work hold");
    wait("the work to start", || world.starts().ends_with("hold\n"));
    chat.enter("/edit work something else");
    world.telegram.shown("result of something else");
    assert_eq!(world.starts().lines().count(), 3);
    assert!(!world.telegram.seen().shown.iter().any(|message| {
        message
            .text_at(&["text"])
            .is_some_and(|text| text.contains("hold"))
    }));
}

#[test]
fn the_terminal_and_telegram_search_messengers_and_an_exclusion_holds_in_both() {
    let world = World::new("messengers");
    let _bridge = world.bridge();
    let mut chat = world.chat();
    let row = |id: &str, room: &str, at: i64, text: &str| {
        format!(
            r#"{{"guid":"{id}","chat_guid":"{room}","display_name":"{room} chat","handle":"mina","date":{at},"text":"{text}"}}"#
        )
    };
    let export = [
        row("1", "family", 730_900_800, "dinner at seven"),
        row("2", "family", 730_900_860, "bring https://example.com/once"),
        row("3", "team", 730_900_920, "team dinner on Friday"),
    ]
    .join("\n");
    let collect = || {
        let mut stream = TcpStream::connect(&world.address).unwrap();
        write!(
            stream,
            "POST /api/lina/channels/batches?source=imessage%2Fowner&format=imessage HTTP/1.1\r\nX-Lina-Token: {}\r\nContent-Length: {}\r\n\r\n{export}",
            fs::read_to_string(world.folder.join("token")).unwrap(),
            export.len()
        )
        .unwrap();
        let mut answer = String::new();
        stream.read_to_string(&mut answer).unwrap();
        Json::parse(answer.split_once("\r\n\r\n").unwrap().1).unwrap()
    };
    assert_eq!(int(collect().get("stored")), Some(3));

    chat.enter("/context 1");
    chat.read("Use a number from /search.");
    chat.enter("/search DINNER");
    chat.read("1. 2024-02-29 12:02 UTC, team chat (imessage/owner)");
    chat.read("mina: team dinner on Friday");
    chat.read("2. 2024-02-29 12:00 UTC, family chat (imessage/owner)");
    chat.enter("/context 2");
    chat.read("> 2024-02-29 12:00 UTC mina: dinner at seven");
    chat.read("bring https://example.com/once");

    world.telegram.says(40, "/search@lina_bot dinner");
    let (found, _) = world.telegram.shown("team dinner on Friday");
    let preview = found.get("link_preview_options").unwrap();
    assert_eq!(preview.get("is_disabled"), Some(&true.into()));
    assert!(
        found
            .text_at(&["text"])
            .unwrap()
            .contains("dinner at seven")
    );
    world.telegram.says(41, "/context 2");
    world.telegram.shown("bring https://example.com/once");
    world.telegram.says(42, "/rooms family");
    world
        .telegram
        .shown("1. family chat (imessage/owner), 2 messages");
    world.telegram.says(43, "/exclude 1");
    world
        .telegram
        .shown("Excluded: family chat (imessage/owner).");

    // Excluded in Telegram, gone in the terminal, also for the number it still shows.
    chat.enter("/context 2");
    chat.read("no such message");
    chat.enter("/search dinner");
    chat.read("team dinner on Friday");
    chat.enter("/search seven");
    assert_eq!(chat.read("No messages found."), "No messages found.");
    assert_eq!(int(collect().get("excluded")), Some(2));
    chat.enter("/excluded");
    chat.read("1. family (imessage/owner)");
    chat.enter("/allow 1");
    chat.read("Allowed again: family (imessage/owner).");
    chat.enter("/search seven");
    chat.read("dinner at seven");
    chat.enter("/rooms");
    chat.read("1. team chat");
    chat.enter("/exclude source 1");
    chat.read("Excluded: everything from imessage/owner.");
    chat.enter("/rooms");
    chat.read("No rooms.");

    // What a command shows does not become part of the conversation with Lina.
    chat.enter("/history");
    chat.read("No messages yet.");

    // The conversation itself reaches the messages too, under the same exclusions.
    chat.enter("/excluded");
    chat.read("everything from imessage/owner");
    chat.enter("find dinner");
    chat.read("I found 0 messages.");
    chat.enter("/allow 1");
    chat.read("Allowed again: everything from imessage/owner.");
    chat.enter("find dinner");
    chat.read("I found 2 messages.");
    chat.read("mina: team dinner on Friday");
}

#[test]
fn without_a_language_the_owner_reads_korean_but_the_agent_is_not_translated() {
    let world = World::new("korean");
    let _bridge = world.bridge_with(&[]);
    world.telegram.says(50, "/rooms");
    world.telegram.shown("대화방이 없어요.");
    world.telegram.says(51, "/goals");
    world.telegram.shown("진행 중인 목표가 없어요.");

    world.telegram.says(52, "send see you at nine");
    world
        .telegram
        .shown("[local demo] I need your approval to send this.");
    let (request, _) = world.telegram.shown("보낼까요?");
    let row = request.get("reply_markup").unwrap();
    let row = row.get("inline_keyboard").unwrap().list()[0].list();
    let words = [0, 1].map(|i| row[i].text_at(&["text"]).unwrap());
    assert_eq!(words, ["승인", "거절"]);
    world.presses(53, row[0].text_at(&["callback_data"]).unwrap());
    wait("the answer to the press", || {
        world.telegram.seen().notices == ["승인했고, 보냈어요."]
    });

    let _node = world.node();
    world.telegram.says(54, "work sort the photos");
    world
        .telegram
        .shown("작업을 마쳤어요: \"work sort the photos\"\nresult of sort the photos");
    // The agent quotes the core's words.
    world.telegram.says(55, "report");
    world
        .telegram
        .shown("The latest report: Finished \"work sort the photos\".");
}
