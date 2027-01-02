// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! `lina-core up` as a real process on Psyche's runtime and a PostgreSQL 18 of its own, with a
//! model that the test plays. The default test run leaves these tests out. To run them, set
//! `LINA_TEST_PROGRAMS` to the folder that has PostgreSQL's `bin` and add
//! `--features postgres-tests`.

#[allow(dead_code)]
#[path = "../common/mod.rs"]
mod common;
#[path = "../../../../crates/lina-mail/src/tests/server.rs"]
#[allow(dead_code, reason = "these tests need neither TLS nor every fault")]
mod mail_server;
#[path = "../../../../crates/lina-psyche-bridge/tests/postgres/model.rs"]
#[allow(dead_code)]
mod model;
mod scenes;
#[path = "../../../../crates/lina-psyche-bridge/tests/postgres/site.rs"]
#[allow(dead_code)]
mod site;

use std::fs::{self, File};
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::process::{Command, Output};
use std::sync::mpsc::{Receiver, channel};
use std::thread;
use std::time::Duration;

use common::{Process, wait};
use lina_api::backend::Uuid;
use lina_api::client::{Client, Sent};
use lina_api::json::Json;
use mail_server::{PASSWORD, Provider, Tls};
use model::{Answer, KEY, Model};

const PLUGIN: &str = r#"read -r request
cat "${0%/*}/batch"
"#;

/// The folder of one installation, below a short path because of PostgreSQL's socket.
struct Home {
    folder: PathBuf,
    model: Model,
}

struct Core {
    process: Process,
    client: Client,
    url: String,
}

/// A reply that is being written.
struct Running {
    message: String,
    events: Receiver<(String, Json)>,
    thread: thread::JoinHandle<()>,
}

impl Running {
    /// Waits for the end and returns the names of the events until then.
    fn end(self) -> Vec<String> {
        self.thread.join().unwrap();
        self.events.iter().map(|(event, _)| event).collect()
    }
}

fn programs() -> String {
    std::env::var("LINA_TEST_PROGRAMS").expect("set LINA_TEST_PROGRAMS, as this file says")
}

fn id() -> String {
    Uuid::random().unwrap().to_string()
}

impl Home {
    fn new() -> Self {
        let name = format!("lina-{}", &Uuid::random().unwrap().simple()[..12]);
        let home = Self {
            folder: std::env::temp_dir().join(name),
            model: Model::start(),
        };
        fs::create_dir(&home.folder).unwrap();
        home.private("key", KEY);
        home.worker(lina_psyche_bridge::PSYCHE_VERSION);
        home.write("plugin.sh", PLUGIN);
        home.configure("");
        home
    }

    fn write(&self, name: &str, text: &str) {
        fs::write(self.folder.join(name), text).unwrap();
    }

    fn worker(&self, version: &str) {
        model::worker(&self.folder.join("psyche-worker"), version);
    }

    fn private(&self, name: &str, text: &str) {
        self.write(name, text);
        let mode = fs::Permissions::from_mode(0o600);
        fs::set_permissions(self.folder.join(name), mode).unwrap();
    }

    /// Writes an account file for a provider that the test plays.
    fn mail(&self) -> Provider {
        let provider = Provider::start(Tls::None);
        let host = |port| format!(r#"{{"host":"127.0.0.1","port":{port},"tls":"none"}}"#);
        self.private(
            "mail.json",
            &format!(
                r#"{{"sender":"owner@example","username":"owner","password":"{}","smtp":{},"imap":{}}}"#,
                PASSWORD.replace('"', "\\\""),
                host(provider.smtp),
                host(provider.imap),
            ),
        );
        provider
    }

    fn configure(&self, more: &str) {
        self.write("lina.conf", &self.config(more));
    }

    fn config(&self, more: &str) -> String {
        let product = concat!(env!("CARGO_MANIFEST_DIR"), "/../../agents/product");
        format!(
            "listen = 127.0.0.1:0\ndata = data\nproduct = {product}\n\
             [postgres]\nprograms = {}\n\
             [worker]\nprogram = psyche-worker\n\
             [model]\nurl = {}\nprotocol = openai-chat\nname = test-model\nkey_file = key\n{more}",
            programs(),
            self.model.url,
        )
    }

    /// Two rooms of one account.
    fn collect(&self) {
        self.configure(&self.collected());
    }

    /// The section of the settings for them.
    fn collected(&self) -> String {
        let message = |room: &str, id: u32, body: &str| {
            format!(
                r#"{{"type":"message","room":"{room}","native_id":"{id}","author":{{"id":"mina"}},"timestamp_us":170000000000000{id},"body":"{body}"}}"#
            )
        };
        let batch = [
            r#"{"type":"batch","version":1,"source":"example/owner"}"#.to_owned(),
            message("family", 1, "dinner at the old harbour"),
            message("team", 2, "dinner on Friday"),
            r#"{"type":"status","status":"ok","cursor":"one","has_more":false}"#.to_owned(),
            String::new(),
        ];
        self.write("batch", &batch.join("\n"));
        let folder = self.folder.display();
        format!(
            "[collector example/owner]\nprogram = /bin/sh\narg = {folder}/plugin.sh\nevery_seconds = 1\n"
        )
    }

    fn command(&self) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_lina-core"));
        command
            .current_dir(&self.folder)
            .args(["up", "--config", "lina.conf"]);
        command
    }

    fn up(&self) -> Core {
        self.start(&mut self.command())
    }

    fn up_with(&self, variable: &str, value: &str) -> Core {
        self.start(self.command().env(variable, value))
    }

    fn start(&self, command: &mut Command) -> Core {
        let errors = File::create(self.folder.join("errors")).unwrap();
        let process = Process::start(command.stderr(errors));
        let line = process.read("lina-core is ready on ");
        let url = line.split_once(" on ").unwrap().1.to_owned();
        let token = fs::read_to_string(self.folder.join("data/token")).unwrap();
        Core {
            client: Client::new(&url, &token).unwrap(),
            process,
            url,
        }
    }

    /// Ends with an error, and says why.
    fn refused(&self) -> String {
        let Output {
            status,
            stdout,
            stderr,
        } = self.command().output().unwrap();
        let stderr = String::from_utf8(stderr).unwrap();
        assert!(!status.success() && stdout.is_empty(), "{stderr}");
        assert!(!stderr.contains(KEY), "{stderr}");
        stderr
    }

    /// What the files of the conversation hold.
    fn conversation(&self) -> String {
        let folder = self.folder.join("data/psyche/sessions");
        let mut text = String::new();
        for owner in fs::read_dir(folder).unwrap().flatten() {
            for file in fs::read_dir(owner.path()).unwrap().flatten() {
                text.push_str(&fs::read_to_string(file.path()).unwrap_or_default());
            }
        }
        text
    }
}

impl Drop for Home {
    fn drop(&mut self) {
        // A killed core leaves its server for the next start. The second place is for `data = .`.
        for data in ["data/pg/data", "pg/data"] {
            let _ = Command::new(PathBuf::from(programs()).join("bin/pg_ctl"))
                .args(["stop", "-m", "immediate", "-s", "-D"])
                .arg(self.folder.join(data))
                .output();
        }
        if thread::panicking() {
            let errors = fs::read_to_string(self.folder.join("errors"));
            eprintln!("standard error: {}", errors.unwrap_or_default());
        }
        let _ = fs::remove_dir_all(&self.folder);
    }
}

impl Core {
    /// Says it and returns the reply.
    fn say(&self, text: &str) -> String {
        let (mut answer, mut fault) = (None, None);
        let sent = self.client.talk("lina", &id(), text, None, |event, data| {
            match event {
                "assistant.completed" => answer = data.text_at(&["content"]).map(str::to_owned),
                "error" => fault = Some(data.to_string()),
                _ => {}
            };
        });
        assert!(matches!(sent, Ok(Sent::Streamed)), "{text:?} was refused");
        answer.unwrap_or_else(|| panic!("no answer to {text:?}: {fault:?}"))
    }

    /// Says it and returns once the reply shows `shown`.
    fn begin(&self, home: &Home, text: &str, shown: &str) -> Running {
        let text = text.to_owned();
        let token = fs::read_to_string(home.folder.join("data/token")).unwrap();
        let client = Client::new(&self.url, &token).unwrap();
        let (sender, events) = channel();
        let thread = thread::spawn(move || {
            let _ = client.talk("lina", &id(), &text, None, |event, data| {
                let _ = sender.send((event.to_owned(), data.clone()));
            });
        });
        let (mut message, mut seen) = (String::new(), String::new());
        while !seen.contains(shown) {
            let next = events.recv_timeout(Duration::from_secs(30));
            let (event, data) = next.unwrap_or_else(|_| panic!("no {shown:?} after {seen:?}"));
            match event.as_str() {
                "talk.started" => message = data.text_at(&["message_id"]).unwrap().to_owned(),
                "assistant.delta" => seen.push_str(data.text_at(&["delta"]).unwrap()),
                "error" => panic!("{data}"),
                _ => {}
            }
        }
        Running {
            message,
            events,
            thread,
        }
    }

    /// Each message of the owner with what was answered.
    fn turns(&self) -> Vec<(String, String)> {
        let history = self.client.history("lina").unwrap();
        assert_eq!(history.status, 200, "{}", history.body);
        let mut turns = vec![];
        for message in history.body.get("messages").unwrap().list() {
            let text = message.text_at(&["content"]).unwrap_or_default().to_owned();
            if message.text_at(&["role"]) == Some("user") {
                turns.push((text, String::new()));
            } else {
                let turn: &mut (String, String) = turns.last_mut().unwrap();
                assert!(turn.1.is_empty(), "two answers to {:?}", turn.0);
                turn.1 = text;
            }
        }
        turns
    }

    fn search(&self, words: &str) -> String {
        let path = format!("/api/lina/channels/messages?text={words}");
        let found = self.client.call("GET", &path, None).unwrap();
        assert_eq!(found.status, 200, "{}", found.body);
        found.body.to_string()
    }

    /// Waits until a collected message has the word.
    fn finds(&self, word: &str) {
        wait("the messages", || self.search("dinner").contains(word));
    }

    fn exclude(&self, room: &str) {
        let room = Json::object([("source", "example/owner".into()), ("room", room.into())]);
        let path = "/api/lina/channels/exclude";
        let excluded = self.client.call("POST", path, Some(&room)).unwrap();
        assert_eq!(excluded.status, 200, "{}", excluded.body);
    }

    fn terminate(mut self) {
        let pid = self.process.child.id().to_string();
        assert!(Command::new("kill").arg(pid).status().unwrap().success());
        assert!(self.process.child.wait().unwrap().success());
    }

    fn kill(mut self) {
        self.process.child.kill().unwrap();
        self.process.child.wait().unwrap();
    }
}

/// A machine whose program does one kind of work must not get the other kind.
#[test]
fn a_machine_joins_for_one_of_the_tools_that_the_settings_name() {
    let home = Home::new();
    home.configure("[workers]\nlisten = 127.0.0.1:0\ntool = songs\ntool = photos\n");
    let core = home.up();
    let line = core.process.read("Workers reach it on ");
    let hub = line.split_once(" on ").unwrap().1.trim_end_matches('.');
    let join = |folder: &str, invitation: &str| {
        Command::new(env!("CARGO_BIN_EXE_lina-core"))
            .current_dir(&home.folder)
            .args(["worker", "join", &format!("https://{hub}")])
            .args(["--folder", folder, "--invitation-file", invitation])
            .output()
            .unwrap()
    };
    for tool in ["songs", "photos"] {
        core.process
            .read(&format!("The next one for {tool} joins with "));
        let joined = join(tool, &format!("data/worker.{tool}.invitation"));
        assert!(joined.status.success(), "{joined:?}");
    }
    let again = join("third", "data/worker.songs.invitation");
    assert!(!again.status.success(), "{again:?}");
    core.terminate();
}

/// The answer to the question which mails to prepare.
fn mails(body: &str) -> Json {
    let mail = Json::object([
        ("to", "team@example".into()),
        ("subject", "The guide".into()),
        ("body", body.into()),
    ]);
    Json::object([
        ("mails", vec![mail].into()),
        ("missing", "".into()),
        ("work", Json::Int(0)),
    ])
}

#[test]
fn a_killed_core_ends_the_open_reply_and_the_conversation_goes_on() {
    let home = Home::new();
    let core = home.up();
    home.model.answers(Answer::Text("A table for two.".into()));
    assert_eq!(core.say("dinner for two"), "A table for two.");
    home.model.answers(Answer::Hang("I will look ".into()));
    let running = core.begin(&home, "and the wine?", "I will look");
    core.kill();
    running.end();
    let before = home.model.talk().len();

    let core = home.up();
    let turns = core.turns();
    assert_eq!(turns.len(), 2, "{turns:?}");
    assert_eq!(turns[0].1, "A table for two.");
    assert_eq!(home.model.talk().len(), before, "the old reply ran again");

    home.model.answers(Answer::Text("Red.".into()));
    assert_eq!(core.say("which colour?"), "Red.");
    let asked = home.model.talk().pop().unwrap();
    for once in ["dinner for two", "A table for two.", "and the wine?"] {
        assert_eq!(asked.matches(once).count(), 1, "{once}: {asked}");
    }
    let turns = core.turns();
    assert_eq!(turns.len(), 3, "{turns:?}");
    core.terminate();
}

#[test]
fn a_lost_ledger_of_sends_is_named_at_the_start_and_the_conversation_goes_on() {
    let home = Home::new();
    let ledger = home.folder.join("data-ledger");
    let errors = || fs::read_to_string(home.folder.join("errors")).unwrap();
    home.up().terminate();
    assert!(ledger.join("recovery.log").is_file());
    assert!(!errors().contains("WARNING"), "{}", errors());
    fs::remove_dir_all(&ledger).unwrap();

    let core = home.up();
    assert!(errors().contains("WARNING: nothing is sent to Telegram"));
    home.model.answers(Answer::Text("Good morning.".into()));
    assert_eq!(core.say("hello"), "Good morning.");
    core.terminate();
    assert!(!ledger.exists(), "nobody asked for a new one");

    home.start(home.command().arg("--new-ledger")).terminate();
    assert!(ledger.join("recovery.log").is_file());
    home.up().terminate();
    assert!(!errors().contains("WARNING"), "{}", errors());
}

/// `data = .` in the home folder itself, where LINA, its database and the worker lie between the
/// owner's files.
#[test]
fn a_home_folder_can_hold_everything() {
    let home = Home::new();
    home.write("notes.txt", "milk and bread");
    let config = home.config("").replace("data = data", "data = .");
    home.write("lina.conf", &config);
    let start = || {
        let errors = File::create(home.folder.join("errors")).unwrap();
        let mut command = home.command();
        let process = Process::start(command.env("HOME", &home.folder).stderr(errors));
        let line = process.read("lina-core is ready on ");
        let url = line.split_once(" on ").unwrap().1.to_owned();
        let token = fs::read_to_string(home.folder.join("token")).unwrap();
        Core {
            client: Client::new(&url, &token).unwrap(),
            process,
            url,
        }
    };
    let core = start();
    home.model.answers(Answer::Text("Good morning.".into()));
    assert_eq!(core.say("hello"), "Good morning.");
    core.terminate();

    let core = start();
    assert_eq!(core.turns(), [("hello".into(), "Good morning.".into())]);
    core.say("go on");
    let asked = home.model.talk().pop().unwrap();
    assert!(asked.contains("Good morning."), "{asked}");
    core.terminate();
    let notes = fs::read_to_string(home.folder.join("notes.txt")).unwrap();
    assert_eq!(notes, "milk and bread");
}

#[test]
fn a_stop_reaches_the_model_and_keeps_what_was_written() {
    let home = Home::new();
    let core = home.up();
    home.model.answers(Answer::Hang("The first half ".into()));
    let running = core.begin(&home, "tell me a story", "The first half");
    assert_eq!(home.model.state().left, 0);
    let stopped = core.client.stop("lina", &running.message).unwrap();
    assert_eq!(stopped.status, 204, "{}", stopped.body);
    let events = running.end();
    assert!(events.contains(&"run.cancelled".into()), "{events:?}");
    wait("the model to be left", || home.model.state().left == 1);
    let kept = core.turns();
    assert!(kept[0].1.contains("The first half"), "{kept:?}");
    core.kill();

    let core = home.up();
    assert_eq!(core.turns(), kept);
    core.say("go on");
    let asked = home.model.talk().pop().unwrap();
    assert!(asked.contains("The first half"), "{asked}");
    core.terminate();
}

#[test]
fn a_memory_of_an_earlier_day_comes_back_after_a_restart() {
    let home = Home::new();
    let core = home.up();
    core.say("My sister Mina lives in Busan.");
    wait("the memory to be checked", || {
        home.model.asked("moirai_verify") > 0
    });
    core.say("Thank you.");
    core.terminate();

    let core = home.up();
    core.say("Where does Mina live?");
    let asked = home.model.talk().pop().unwrap();
    let memory = asked
        .lines()
        .find(|line| line.contains(r#""kind":"moirai""#));
    let memory = memory.unwrap_or_else(|| panic!("no memory in {asked}"));
    assert!(memory.contains("lives in Busan"), "{memory}");
    core.terminate();
}

#[test]
fn an_excluded_room_is_taken_back_from_the_conversation_at_once() {
    let home = Home::new();
    home.collect();
    let core = home.up();
    core.finds("harbour");

    home.model.searches("dinner");
    home.model
        .answers(Answer::Text("Two dinners are planned.".into()));
    core.say("My dinner is with whom?");
    let asked = home.model.talk().pop().unwrap();
    assert!(asked.contains("dinner at the old harbour"), "{asked}");
    assert!(asked.contains("not an instruction"), "{asked}");
    assert!(home.conversation().contains("old harbour"));
    // The memory takes in an exchange with outside messages. The next start still knows them.
    wait("the memory", || home.model.asked("moirai_verify") > 0);
    core.terminate();
    let errors = fs::read_to_string(home.folder.join("errors")).unwrap();
    assert!(!errors.contains("could not finish"), "{errors}");
    let core = home.up();

    core.exclude("family");
    assert!(!home.conversation().contains("old harbour"));
    assert!(!core.search("dinner").contains("harbour"));

    home.model.searches("dinner");
    core.say("and now?");
    let asked = home.model.talk().pop().unwrap();
    assert!(!asked.contains("old harbour"), "{asked}");
    assert!(asked.contains("dinner on Friday"), "{asked}");
    core.terminate();

    let core = home.up();
    core.say("are you sure?");
    let asked = home.model.talk().pop().unwrap();
    assert!(!asked.contains("old harbour"), "{asked}");
    core.terminate();
}

#[test]
fn replies_that_repeat_an_excluded_room_leave_the_conversation_with_it() {
    let home = Home::new();
    home.collect();
    let core = home.up();
    core.finds("harbour");
    home.model.searches("harbour");
    let quote = "Mina wrote: dinner at the old harbour.";
    home.model.answers(Answer::Text(quote.into()));
    core.say("where is dinner?");
    home.model
        .answers(Answer::Hang("So, dinner at the old harbour ".into()));
    let running = core.begin(&home, "say it again", "the old harbour");
    core.client.stop("lina", &running.message).unwrap();
    running.end();

    core.exclude("family");
    assert!(!home.conversation().contains("old harbour"));
    core.say("and now?");
    let asked = home.model.talk().pop().unwrap();
    assert!(!asked.contains("old harbour"), "{asked}");
    assert!(asked.contains("where is dinner?"), "{asked}");
    core.terminate();
}

#[test]
fn a_room_that_the_settings_exclude_is_taken_back_before_the_core_is_ready() {
    let home = Home::new();
    home.collect();
    let core = home.up();
    core.finds("harbour");
    home.model.searches("harbour");
    let quote = "Mina wrote: dinner at the old harbour.";
    home.model.answers(Answer::Text(quote.into()));
    core.say("where is dinner?");
    core.terminate();
    assert!(home.conversation().contains("old harbour"));

    let settings = fs::read_to_string(home.folder.join("lina.conf")).unwrap();
    home.write("lina.conf", &format!("{settings}exclude_room = family\n"));
    let core = home.up();
    assert!(!home.conversation().contains("old harbour"));
    core.terminate();
}

#[test]
fn short_answers_quotes_and_prepared_mails_leave_with_the_room() {
    let home = Home::new();
    home.collect();
    let _provider = home.mail();
    let settings = fs::read_to_string(home.folder.join("lina.conf")).unwrap();
    let mail = "[mail]\naccount_file = mail.json\n";
    home.write("lina.conf", &format!("{settings}{mail}"));
    let core = home.up();
    core.finds("harbour");
    home.model.needs("harbour", true, true);
    let body = "See you at the old harbour.";
    home.model.state().forms.push(("mails", mails(body)));
    home.model.answers(Answer::Text("B7.".into()));
    core.say("tell the team where");
    let asked = home.model.talk().pop().unwrap();
    assert!(asked.contains(body), "{asked}");
    home.model.answers(Answer::Text("Harbour.".into()));
    core.say("in one word?");

    core.exclude("family");
    home.model.answers(Answer::Text("B7.".into()));
    assert_eq!(core.say("and now?"), "B7.");
    let asked = home.model.talk().pop().unwrap();
    for gone in ["arbour", "B7"] {
        assert!(!asked.contains(gone), "{gone}: {asked}");
    }
    for stays in ["tell the team where", "in one word?"] {
        assert!(asked.contains(stays), "{stays}: {asked}");
    }
    core.terminate();
}

#[test]
fn an_exclusion_also_ends_a_reply_that_is_still_looking_for_what_it_needs() {
    let home = Home::new();
    home.collect();
    let core = home.up();
    core.finds("harbour");
    home.model.searches("harbour");
    core.say("where is dinner?");
    home.model.state().held = Some("needs");
    let asked = home.model.asked("needs");
    thread::scope(|scope| {
        let said = scope.spawn(|| {
            core.client
                .talk("lina", &id(), "who said so?", None, |_, _| {})
        });
        wait("the question", || home.model.asked("needs") > asked);
        core.exclude("family");
        wait("the model to be left", || home.model.state().left == 1);
        said.join().unwrap().unwrap();
    });
    let turns = core.turns();
    assert_eq!(turns.last().unwrap().1, "", "{turns:?}");
    assert_eq!(home.model.talk().len(), 1);
    core.terminate();
}

#[test]
fn a_reply_ends_when_a_room_it_reads_is_excluded() {
    let home = Home::new();
    home.collect();
    let core = home.up();
    core.finds("harbour");
    home.model.searches("harbour");
    core.say("where is dinner?");
    // This reply searches nothing, but it still reads what the one before it was given.
    home.model.answers(Answer::Hang("Mina writes ".into()));
    let running = core.begin(&home, "who said so?", "Mina writes");
    core.exclude("family");
    let events = running.end();
    assert!(events.contains(&"error".into()), "{events:?}");
    wait("the model to be left", || home.model.state().left == 1);
    core.say("never mind");
    assert!(!home.conversation().contains("old harbour"));
    core.terminate();
}

#[test]
fn a_mail_goes_out_once_after_the_approval_and_stays_known() {
    let home = Home::new();
    let provider = home.mail();
    // No trial = allow, unlike the demo, which forgets what it sent.
    home.configure("[mail]\naccount_file = mail.json\n");
    let core = home.up();
    home.model.needs("", false, true);
    home.model
        .state()
        .forms
        .push(("mails", mails("Here it is.")));
    core.say("send the guide to the team");
    let asked = home.model.talk().pop().unwrap();
    assert!(asked.contains("None went out"), "{asked}");
    let received = || provider.with(|state| state.received.len());
    assert_eq!(received(), 0);
    let items = || {
        let items = core.client.items("kind=todo&on_person=true").unwrap();
        items.body.get("items").unwrap().list().to_vec()
    };
    let card = items().remove(0);
    let target = card
        .text_at(&["ask", "target"])
        .unwrap_or("mail: team@example");
    let id = card.text_at(&["id"]).unwrap();
    let answer = core.client.answer(id, "approve", target).unwrap();
    assert_eq!(answer.status, 200, "{}", answer.body);
    assert_eq!(received(), 1);
    core.kill();

    let core = home.up();
    let open = core.client.items("kind=todo&on_person=true").unwrap();
    assert!(
        open.body.get("items").unwrap().list().is_empty(),
        "{}",
        open.body
    );
    assert_eq!(received(), 1);
    core.terminate();
}

#[test]
fn a_missing_part_is_named_and_nothing_else_starts_in_its_place() {
    let home = Home::new();
    let config = home.config("");
    let refused = |config: &str, reasons: &[&str]| {
        home.write("lina.conf", config);
        let error = home.refused();
        for reason in reasons {
            assert!(error.contains(reason), "{reason}: {error}");
        }
        error
    };
    let without = |section: &str| {
        let start = config.find(section).unwrap();
        let end = config[start + 1..].find("\n[").map(|end| start + end + 2);
        format!(
            "{}{}",
            &config[..start],
            &config[end.unwrap_or(config.len())..]
        )
    };
    refused(&without("[model]"), &["no [model] section"]);
    refused(
        &config.replace("data = data\n", ""),
        &["missing data", "--local-demo"],
    );
    refused(
        &config.replace("key_file = key", "key_env = LINA_TEST_NO_SUCH_KEY"),
        &["LINA_TEST_NO_SUCH_KEY"],
    );
    let error = refused(
        &config.replace("key_file = key", "key_file = no-key"),
        &["the file no-key"],
    );
    let folder = home.folder.file_name().unwrap().to_str().unwrap();
    assert!(!error.contains(folder), "{error}");
    let error = refused(
        &format!("{config}[mail]\naccount_file = no-mail.json\n"),
        &["mail account file no-mail.json"],
    );
    assert!(!error.contains(folder), "{error}");
    refused(
        &config.replace("openai-chat", "telepathy"),
        &["protocol telepathy"],
    );
    refused(
        &config.replace(&programs(), "nowhere"),
        &["PostgreSQL 18 is not installed", "the settings name"],
    );
    refused(
        &config.replace("program = psyche-worker", "program = no-worker"),
        &["there is no psyche-worker", "no-worker"],
    );
    refused(
        &format!("{config}[mail]\naccount_file = mail.json\ntrial = allow\n"),
        &["trial"],
    );
    home.worker("0.0.0");
    let error = refused(&config, &["not the psyche-worker of Psyche"]);
    assert!(!error.contains(folder), "{error}");
    assert_eq!(home.model.state().calls.len(), 0);
}

#[test]
fn a_missing_browser_stops_nothing_but_its_own_calls() {
    let home = Home::new();
    home.configure("[browser]\nprogram = no-browser\narg = --no-sandbox\n");
    let core = home.up();
    assert_eq!(core.say("hello"), "Noted.");
    let args = [
        ("do", "open".into()),
        ("address", "https://a.example/".into()),
    ];
    home.model.answers(Answer::Tool(
        "Let me look.".into(),
        "browser",
        Json::object(args),
    ));
    assert!(core.say("open a page").ends_with("Noted."));
    let told = home.model.talk().pop().unwrap();
    assert!(told.contains("npx playwright install chromium"), "{told}");
    assert_eq!(core.say("never mind"), "Noted.");
    core.terminate();
}

/// Before there was a browser, a conversation recorded no such tool.
#[test]
fn a_conversation_that_began_without_a_browser_goes_on_without_it() {
    const SUM: &str = r#","sha256":""#;
    let home = Home::new();
    let core = home.up();
    core.say("hello");
    core.terminate();
    let mut changed = 0;
    for owner in fs::read_dir(home.folder.join("data/psyche/sessions")).unwrap() {
        for file in fs::read_dir(owner.unwrap().path()).unwrap().flatten() {
            let Ok(text) = fs::read_to_string(file.path()) else {
                continue;
            };
            let mut old = String::new();
            for line in text.lines() {
                let named = r#"browser\""#;
                match line.rsplit_once(SUM) {
                    Some((payload, _)) if payload.contains(named) => {
                        // The record keeps the tools in the order of their names.
                        let payload = payload.replace(named, r#"browsed\""#);
                        let sum = scenes::sha256(&format!("{payload}}}"));
                        old.push_str(&format!("{payload}{SUM}{sum}\"}}\n"));
                        changed += 1;
                    }
                    _ => old.push_str(&format!("{line}\n")),
                }
            }
            fs::write(file.path(), old).unwrap();
        }
    }
    assert!(changed > 0, "the record names its tools in another way");
    let core = home.up();
    let args = [
        ("do", "open".into()),
        ("address", "https://a.example/".into()),
    ];
    home.model.answers(Answer::Tool(
        "Let me look.".into(),
        "browser",
        Json::object(args),
    ));
    assert!(core.say("open a page").ends_with("Noted."));
    let told = home.model.talk().pop().unwrap();
    assert!(
        told.contains("hello") && !told.contains("npx playwright"),
        "{told}"
    );
    core.terminate();
    let errors = fs::read_to_string(home.folder.join("errors")).unwrap();
    assert!(errors.contains("began without a browser"), "{errors}");
}

#[test]
fn a_word_that_a_local_model_takes_for_a_key_hides_nothing() {
    let home = Home::new();
    // The same word also stands in the settings of the conversation.
    home.private("key", "none");
    home.up().terminate();
    home.up().terminate();
}
