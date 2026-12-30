// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! `lina-core --local-demo --config` with the Telegram bridge, a collector and a mail account, as real processes.

mod common;
#[path = "../../../crates/lina-mail/src/tests/server.rs"]
#[allow(dead_code, reason = "these tests need neither TLS nor every fault")]
mod mail_server;

use std::fs::{self, File};
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use std::process::Command;

use common::{BOT_TOKEN, OWNER, Process, Telegram, buttons, program, wait};
use lina_api::client::Client;
use mail_server::{After, PASSWORD, Provider, Tls};

/// Writes down each request and answers with what the test put into `batch`.
const PLUGIN: &str = r#"cd "${0%/*}" || exit 1
read -r request
echo "$request" >> requests
while [ -e hang ]; do sleep 1; done
cat batch
"#;

fn message(room: &str, id: u32, body: &str) -> String {
    format!(
        r#"{{"type":"message","room":"{room}","native_id":"{id}","author":{{"id":"mina"}},"timestamp_us":170000000000000{id},"body":"{body}"}}"#
    )
}

/// The folder of one test. What runs from it ends with the test, also when that fails.
struct Home {
    folder: PathBuf,
    telegram: Telegram,
}

impl Home {
    fn new(name: &str) -> Self {
        let folder = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("runner-{name}"));
        let _ = fs::remove_dir_all(&folder);
        fs::create_dir_all(folder.join("bin")).unwrap();
        fs::hard_link(
            env!("CARGO_BIN_EXE_lina-core"),
            folder.join("bin/lina-core"),
        )
        .unwrap();
        fs::hard_link(program("lina-telegram"), folder.join("bin/lina-telegram")).unwrap();
        let bot = folder.join("bot");
        fs::write(&bot, BOT_TOKEN).unwrap();
        fs::set_permissions(&bot, fs::Permissions::from_mode(0o600)).unwrap();
        fs::write(folder.join("plugin.sh"), PLUGIN).unwrap();
        let home = Self {
            folder,
            telegram: Telegram::start(),
        };
        home.answer("ok", "one", &[]);
        home
    }

    /// The bridge is the one beside the core, and the config is named by a relative path.
    fn configure(&self, collector: &str) {
        let telegram = &self.telegram.address;
        let folder = self.folder.display();
        fs::write(
            self.folder.join("lina.conf"),
            format!(
                "listen = 127.0.0.1:0\ntoken_file = state/token\n\
                 [telegram]\nbot_token_file = bot\nowner = {OWNER}\n\
                 offset_file = state/telegram.offset\nbot_api = {telegram}\n\
                 [collector example/owner]\nprogram = /bin/sh\narg = {folder}/plugin.sh\n\
                 every_seconds = 1\n{collector}"
            ),
        )
        .unwrap();
    }

    /// Names a mail account at a provider that this test plays.
    fn mail(&self) -> Provider {
        let provider = Provider::start(Tls::None);
        let account = self.folder.join("mail.json");
        let host = |port| format!(r#"{{"host":"127.0.0.1","port":{port},"tls":"none"}}"#);
        let text = format!(
            r#"{{"sender":"owner@example","username":"owner","password":"{}","smtp":{},"imap":{}}}"#,
            PASSWORD.replace('"', "\\\""),
            host(provider.smtp),
            host(provider.imap),
        );
        fs::write(&account, text).unwrap();
        fs::set_permissions(&account, fs::Permissions::from_mode(0o600)).unwrap();
        self.configure("[mail]\naccount_file = mail.json\ntrial = allow\n");
        provider
    }

    fn up(&self) -> Core {
        let errors = File::create(self.folder.join("errors")).unwrap();
        let process = Process::start(
            Command::new(self.folder.join("bin/lina-core"))
                .current_dir(&self.folder)
                .args(["--local-demo", "--config", "lina.conf"])
                .stderr(errors),
        );
        let line = process.read("LOCAL DEMO on ");
        let url = line.split_once(" on ").unwrap().1.to_owned();
        process.read("A lina-node joins");
        Core { process, url }
    }

    fn errors(&self) -> String {
        fs::read_to_string(self.folder.join("errors")).unwrap()
    }

    fn token(&self) -> String {
        fs::read_to_string(self.folder.join("state/token")).unwrap()
    }

    fn chat(&self, core: &Core) -> Process {
        let chat = Process::start(
            Command::new(env!("CARGO_BIN_EXE_lina-core"))
                .args(["chat", "--server", &core.url, "--token-file"])
                .arg(self.folder.join("state/token")),
        );
        chat.read("Connected to ");
        chat
    }

    /// What the plugin answers from now on.
    fn answer(&self, status: &str, cursor: &str, messages: &[String]) {
        let head = r#"{"type":"batch","version":1,"source":"example/owner"}"#;
        let end = format!(
            r#"{{"type":"status","status":"{status}","code":"unavailable","cursor":"{cursor}","has_more":false}}"#
        );
        let next = self.folder.join("batch.next");
        fs::write(&next, [head, &messages.join("\n"), &end, ""].join("\n")).unwrap();
        fs::rename(next, self.folder.join("batch")).unwrap();
    }

    fn requests(&self) -> Vec<String> {
        let requests = fs::read_to_string(self.folder.join("requests")).unwrap_or_default();
        requests.lines().map(str::to_owned).collect()
    }

    /// Waits until a pass that began after this call is stored, and returns the request that followed it.
    fn next_request(&self) -> String {
        let seen = self.requests().len();
        wait("two more passes", || self.requests().len() >= seen + 2);
        self.requests()[seen + 1].clone()
    }

    /// The process ids and command lines of what a test started from `part` of this folder.
    /// Something else that only names a file in it, such as an editor, is left out.
    fn running(&self, part: &str) -> Vec<(String, String)> {
        let output = Command::new("ps")
            .args(["-A", "-ww", "-o", "pid=", "-o", "command="])
            .output()
            .unwrap();
        let program = self.folder.join(part).display().to_string();
        let plugin = format!("/bin/sh {program}");
        String::from_utf8_lossy(&output.stdout)
            .lines()
            .filter_map(|line| line.trim().split_once(' '))
            .filter(|(_, command)| command.starts_with(&program) || command.starts_with(&plugin))
            .map(|(pid, command)| (pid.to_owned(), command.to_owned()))
            .collect()
    }

    /// The process id of the one bridge.
    fn bridge(&self) -> String {
        let mut found = vec![];
        wait("the bridge to run", || {
            found = self.running("bin/lina-telegram");
            found.len() == 1
        });
        let (pid, command) = found.remove(0);
        assert!(!command.contains("test-secret") && !command.contains(&self.token()));
        pid
    }
}

impl Drop for Home {
    fn drop(&mut self) {
        for (pid, _) in self.running("") {
            signal("KILL", &pid);
        }
    }
}

struct Core {
    process: Process,
    url: String,
}

impl Core {
    fn pid(&self) -> String {
        self.process.child.id().to_string()
    }

    /// Waits until the goal with this title is in `state`.
    fn goal(&self, token: &str, title: &str, state: &str) {
        let client = Client::new(&self.url, token).unwrap();
        wait(&format!("{title:?} to be {state}"), || {
            ["false", "true"].iter().any(|ended| {
                let goals = client.items(&format!("kind=goal&final={ended}")).unwrap();
                goals.body.get("items").unwrap().list().iter().any(|goal| {
                    let is = |name, value| goal.text_at(&[name]) == Some(value);
                    is("title", title) && is("state", state)
                })
            })
        });
    }

    fn is_ready(&self, token: &str) -> bool {
        let client = Client::new(&self.url, token).unwrap();
        client.call("GET", "/health/ready", None).unwrap().status == 200
    }
}

fn signal(name: &str, pid: &str) {
    let _ = Command::new("kill").args(["-s", name, pid]).status();
}

fn mode(path: &Path) -> u32 {
    fs::metadata(path).unwrap().permissions().mode() & 0o7777
}

#[test]
fn one_command_brings_collected_messages_to_the_terminal_and_telegram() {
    let home = Home::new("together");
    home.configure("");
    home.answer(
        "ok",
        "one",
        &[message("team", 1, "the launch is on Friday")],
    );
    let core = home.up();
    home.next_request();
    let mut chat = home.chat(&core);
    chat.enter("/search launch");
    chat.read("mina: the launch is on Friday");
    chat.enter("find launch");
    chat.read("I found 1 messages.");
    chat.read("mina: the launch is on Friday");

    home.telegram.says(10, "/search launch");
    home.telegram.shown("example/owner");
    home.telegram.says(11, "/search nothing");
    home.telegram.shown("찾은 메시지가 없어요.");
    home.telegram.says(12, "find Friday");
    home.telegram
        .shown("I found 1 messages.\nmina: the launch is on Friday");
    // The core knows the bot's token only to hide it.
    chat.enter(&format!("my token is {BOT_TOKEN}"));
    assert!(!chat.read("You said: my token is").contains("test-secret"));
}

#[test]
fn a_killed_bridge_comes_back_and_answers() {
    let home = Home::new("killed-bridge");
    home.configure("");
    let _core = home.up();
    home.telegram.says(20, "/goals");
    home.telegram.shown("진행 중인 목표가 없어요.");
    let first = home.bridge();
    signal("KILL", &first);
    wait("the first bridge to end", || {
        home.running("bin/lina-telegram")
            .iter()
            .all(|(pid, _)| *pid != first)
    });
    assert_ne!(home.bridge(), first);
    home.telegram.says(21, "hello again");
    home.telegram.shown("You said: hello again");
    let ends = home.errors().matches("Telegram bridge ended").count();
    assert_eq!(ends, 1, "{}", home.errors());
}

#[test]
fn a_restarted_bridge_keeps_the_token_that_the_core_hides() {
    let home = Home::new("other-token");
    home.configure("");
    let _core = home.up();
    let first = home.bridge();
    // The played Bot API takes only the first token.
    fs::write(home.folder.join("bot"), "7:another-secret").unwrap();
    signal("KILL", &first);
    home.telegram.says(25, "back again");
    home.telegram.shown("You said: back again");
    assert_ne!(home.bridge(), first);
}

#[test]
fn the_bridge_and_a_hanging_plugin_end_with_the_core() {
    let home = Home::new("ends");
    home.configure("");
    for name in ["KILL", "TERM", "INT", "HUP"] {
        let hang = home.folder.join("hang");
        if name != "KILL" {
            fs::write(&hang, "").unwrap();
        }
        let mut core = home.up();
        home.bridge();
        if name != "KILL" {
            wait("the plugin to hang", || {
                !home.running("plugin.sh").is_empty()
            });
        }
        signal(name, &core.pid());
        let status = core.process.child.wait().unwrap();
        assert_eq!(status.success(), name != "KILL", "{name}: {status}");
        if name == "KILL" {
            wait("the bridge to end", || {
                home.running("bin/lina-telegram").is_empty()
            });
        } else {
            assert_eq!(home.running(""), [], "{name}");
        }
    }
}

#[test]
fn a_restart_keeps_the_token_and_the_bridge_goes_on() {
    let home = Home::new("restart");
    home.configure("");
    let mut core = home.up();
    let token = home.token();
    home.telegram.says(30, "before");
    home.telegram.shown("You said: before");
    home.telegram.passes(30);
    signal("TERM", &core.pid());
    assert!(core.process.child.wait().unwrap().success());

    let core = home.up();
    assert_eq!(mode(&home.folder.join("state/token")), 0o600);
    assert!(home.token() == token && core.is_ready(&token));
    home.telegram.says(31, "after");
    home.telegram.shown("You said: after");
    assert_eq!(home.telegram.shown("You said: before").1, 1);
}

#[test]
fn exclusions_hold_and_only_a_good_pass_moves_the_cursor() {
    let home = Home::new("exclusions");
    home.configure("exclude_room = family\n");
    let first = [
        message("family", 1, "dinner at seven"),
        message("team", 2, "dinner on Friday"),
    ];
    home.answer("ok", "one", &first);
    let core = home.up();
    let request = home.next_request();
    assert!(
        home.requests()[0].contains(r#""cursor":null,"excluded_rooms":["family"]"#),
        "{:?}",
        home.requests()
    );
    assert!(request.contains(r#""cursor":"one""#), "{request}");
    let mut chat = home.chat(&core);
    chat.enter("/search seven");
    chat.read("No messages found.");
    chat.enter("find dinner");
    chat.read("I found 1 messages.");
    chat.read("mina: dinner on Friday");

    home.answer("failed", "lost", &[]);
    let request = home.next_request();
    assert!(request.contains(r#""cursor":"one""#), "{request}");
    home.answer("ok", "two", &[message("team", 3, "bring the plan")]);
    let request = home.next_request();
    assert!(request.contains(r#""cursor":"two""#), "{request}");
    chat.enter("/search plan");
    chat.read("mina: bring the plan");

    chat.enter("/rooms");
    chat.read("1. team");
    chat.enter("/exclude 1");
    chat.read("Excluded: team");
    chat.enter("/search plan");
    chat.read("No messages found.");
    let request = home.next_request();
    assert!(request.contains(r#"["family","team"]"#), "{request}");

    // The config counts again at the next start.
    chat.enter("/excluded");
    chat.read("1. family");
    chat.enter("/allow 1");
    chat.read("Allowed again: family");
    drop((chat, core));
    let core = home.up();
    let mut chat = home.chat(&core);
    chat.enter("/excluded");
    chat.read("1. family");
}

#[test]
fn a_helper_that_cannot_be_reached_only_gives_a_warning() {
    let home = Home::new("helper");
    let helper = home.folder.join("bin/lina-helperctl");
    home.configure("[collector example/helper]\nprogram = bin/lina-helperctl\n");
    let warned = || {
        let core = home.up();
        wait("the warning", || home.errors().contains("LINA Helper"));
        assert!(core.is_ready(&home.token()));
    };
    warned();

    // `lina-helperctl status` is then a shell that runs the file `status`. Linux may refuse to
    // start a program that a test has just written.
    symlink("/bin/sh", &helper).unwrap();
    let script = |text: &str| fs::write(home.folder.join("status"), text).unwrap();
    script("exit 1");
    warned();
    script("while :; do sleep 1; done");
    warned();
    // The core does not wait for the check to end.
    let mut core = home.up();
    wait("the check to run", || {
        !home.running("bin/lina-helperctl").is_empty()
    });
    signal("TERM", &core.pid());
    assert!(core.process.child.wait().unwrap().success());
    assert_eq!(home.running(""), []);

    script("exit 0");
    let core = home.up();
    core.process.read("LINA Helper");
    assert!(!home.errors().contains("LINA Helper"));
}

fn received(provider: &Provider) -> usize {
    provider.with(|state| state.received.len())
}

#[test]
fn a_mail_goes_out_once_and_only_after_the_approval() {
    let home = Home::new("mail");
    let provider = home.mail();
    let core = home.up();
    let warning = core.process.read("owner@example");
    assert!(warning.contains("twice after a restart"), "{warning}");
    let token = home.token();
    let mut chat = home.chat(&core);

    for line in [
        "mail team@example",
        "mail team@example The guide",
        "mail nobody The guide / Here it is.",
        "mail team@example / Here it is.",
    ] {
        chat.enter(line);
        chat.read("mail ADDRESS SUBJECT / BODY");
    }
    // An approval would show them as hidden, and the mail would still carry them.
    for hidden in [
        PASSWORD,
        &token,
        BOT_TOKEN,
        "ghp_0123456789abcdefghijABCDEFGHIJ456789",
    ] {
        for line in [
            format!("mail team@example The guide / It is {hidden}"),
            format!("mail team@example {hidden} / Here it is."),
        ] {
            chat.enter(&line);
            chat.read("hides in every answer");
        }
    }
    chat.enter("/goals");
    chat.read("No active goals.");

    // Asked in the terminal, approved in Telegram.
    chat.enter("mail team@example The guide / Here it is / as promised.");
    chat.read("Something waits for your approval");
    chat.enter("/approvals");
    chat.read("1. Send from owner@example to mail: team@example");
    chat.read("Subject: The guide");
    chat.read("\"Here it is / as promised.\"");
    let (request, _) = home.telegram.shown("Subject: The guide");
    let [(_, approve), _] = buttons(&request);
    provider.with(|state| assert_eq!((state.sign_ins, state.received.len()), (0, 0)));
    home.telegram.presses(60, &approve);
    home.telegram.presses(61, &approve);
    home.telegram.passes(61);
    let title = "mail team@example The guide / Here it is / as promised.";
    core.goal(&token, title, "done");
    wait("the answers to both presses", || {
        home.telegram.seen().notices.len() == 2
    });
    provider.with(|state| {
        assert_eq!(state.recipients, ["RCPT TO:<team@example>"]);
        let mail = String::from_utf8(state.received[0].clone()).unwrap();
        assert!(mail.contains("Subject: The guide\r\n"), "{mail}");
        assert!(mail.contains("\r\n\r\nHere it is / as promised."), "{mail}");
    });

    chat.enter("mail team@example Another / No thanks.");
    chat.read("Something waits for your approval");
    chat.enter("/approvals");
    chat.read("Subject: Another");
    chat.enter("/reject 1");
    chat.read("Rejected. Nothing was sent.");
    core.goal(&token, "mail team@example Another / No thanks.", "stuck");

    // The account of the demo still sends nothing real.
    chat.enter("send see you at nine");
    chat.read("Something waits for your approval");
    chat.enter("/approvals");
    chat.read("1. Send from local-demo-account");
    chat.enter("/approve 1");
    chat.read("Approved and sent.");
    core.goal(&token, "send see you at nine", "done");
    assert_eq!(received(&provider), 1);

    // As the provider shows the password, and without its spaces.
    for password in [PASSWORD.to_owned(), PASSWORD.replace(' ', "")] {
        chat.enter(&format!("my password is {password}"));
        let shown = chat.read("You said: my password is");
        assert!(!shown.contains("efgh"), "{shown}");
    }
}

#[test]
fn a_mail_whose_answer_was_lost_stays_unknown_and_is_not_sent_again() {
    let home = Home::new("lost-mail");
    let provider = home.mail();
    provider.with(|state| (state.after, state.stores_nothing) = (After::HangUp, true));
    let core = home.up();
    let token = home.token();
    let mut chat = home.chat(&core);
    let line = "mail team@example The guide / Here it is.";
    chat.enter(line);
    chat.read("Something waits for your approval");
    chat.enter("/approvals");
    chat.read("Subject: The guide");
    chat.enter("/approve 1");
    let answer = chat.read("! ");
    assert!(answer.contains("may have been sent"), "{answer}");
    chat.enter("/approve 1");
    chat.read("! ");
    core.goal(&token, line, "stuck");

    // The core looks again by itself, and a copy that comes late completes the goal.
    let lookups = || {
        provider.with(|state| {
            let commands = state.imap_commands.iter();
            commands
                .filter(|line| line.starts_with("UID SEARCH"))
                .count()
        })
    };
    wait("a lookup", || lookups() > 0);
    core.goal(&token, line, "stuck");
    provider.with(|state| state.sent = state.received.clone());
    core.goal(&token, line, "done");
    assert_eq!(received(&provider), 1);
}
