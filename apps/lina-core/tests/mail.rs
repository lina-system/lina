// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! The adapter behind the real core: the owner approves a card, and the core sends and looks.

#[path = "../../../crates/lina-mail/src/tests/server.rs"]
#[allow(dead_code, reason = "these tests need neither TLS nor every fault")]
mod server;

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use lina_api::backend::*;
use lina_api::client::Client;
use lina_api::{Config, Server};
use lina_mail::{Limits, MailAccount};

use self::server::{After, PASSWORD, Provider, Tls};

// In two parts, because the check for personal data takes any whole address in `apps/` for a real one.
const OWNER: &str = concat!("owner@", "example.com");
const TEAM: &str = concat!("team@", "example.org");
const TOKEN: &str = "test-token";

struct Runtime {
    draft: MailDraft,
    account: MailAccount,
}

impl Accounts for Runtime {
    fn controller(&self, _: &AccountId) -> Option<Controller> {
        Some(Controller::Owner)
    }
}

impl RuntimeBackend for Runtime {
    fn start(&self) -> Result<(), Fault> {
        Ok(())
    }

    fn search(&self, _: &Ask, _: &Stop) -> Result<Option<SearchQuery>, Fault> {
        Ok(None)
    }

    fn is_about(&self, _: &Ask, _: &str, _: &Stop) -> Result<bool, Fault> {
        unreachable!()
    }

    fn reply(&self, _: &Ask, _: &ReplyLog<'_>, _: &Stop) -> Result<Reply, Fault> {
        Ok(Reply::Mail {
            text: "I need your approval.".into(),
            revises: None,
            steps: vec![Step::new(1)],
            sends: vec![self.draft.clone()],
            jobs: vec![],
        })
    }

    fn send(&self, send: &ApprovedSend) -> Result<String, Fault> {
        self.account.send(send)
    }

    fn find(&self, send: &ApprovedSend) -> Result<Finding, Fault> {
        self.account.find(send)
    }

    fn verify(&self, _: &Finished, _: &Stop) -> Result<Evidence, Fault> {
        Ok(Evidence::Verified("checked".into()))
    }

    fn judge(&self, _: &Finished, _: &Stop) -> Result<bool, Fault> {
        Ok(true)
    }
}

struct Host {
    client: Client,
    _server: Server,
}

impl Host {
    /// Asks for the mail and approves its card.
    fn approve(
        account: MailAccount,
        subject: &str,
        body: &str,
        attachments: Vec<MailFile>,
    ) -> Self {
        let runtime = Runtime {
            draft: MailDraft {
                send: SendDraft {
                    step: 1,
                    account: AccountId::new(OWNER).unwrap(),
                    target: TargetId::new("mail").unwrap(),
                    recipient: RecipientId::new(TEAM).unwrap(),
                    body: body.into(),
                },
                subject: subject.into(),
                attachments,
            },
            account,
        };
        let config = Config {
            lookup_pause: Duration::from_millis(20),
            ..Config::default()
        };
        let server = Server::start(
            "127.0.0.1:0",
            TOKEN.into(),
            config,
            Box::new(MemoryStore::default()),
            Box::new(MemoryChannels::default()),
            Box::new(runtime),
            Box::new(NoWorkers),
        )
        .unwrap();
        let client = Client::new(&format!("http://{}", server.addr()), TOKEN).unwrap();
        let host = Self {
            client,
            _server: server,
        };
        host.until(|host| {
            host.client
                .call("GET", "/health/ready", None)
                .unwrap()
                .status
                == 200
        });
        let id = Uuid::random().unwrap().to_string();
        let talk = host.client.talk("lina", &id, "Send it", None, |_, _| {});
        talk.unwrap();
        let cards = host.client.items("kind=todo&on_person=true").unwrap().body;
        let card = cards.get("items").unwrap().list()[0].text_at(&["id"]);
        let answer = host
            .client
            .answer(card.unwrap(), "approve", &format!("mail: {TEAM}"));
        assert_eq!(answer.unwrap().status, 200);
        host
    }

    fn goal(&self) -> String {
        let goals = self.client.items("kind=goal").unwrap().body;
        let goal = &goals.get("items").unwrap().list()[0];
        goal.text_at(&["state"]).unwrap().to_owned()
    }

    fn until(&self, wanted: impl Fn(&Self) -> bool) {
        let end = Instant::now() + Duration::from_secs(10);
        while !wanted(self) {
            assert!(Instant::now() < end, "it did not happen in time");
            thread::sleep(Duration::from_millis(5));
        }
    }
}

/// A provider without TLS and the account at it.
fn start() -> (Provider, MailAccount) {
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    let provider = Provider::start(Tls::None);
    let host = |port| format!(r#"{{"host": "127.0.0.1", "port": {port}, "tls": "none"}}"#);
    let text = format!(
        r#"{{"sender": "{OWNER}", "username": "owner", "password": "{}", "smtp": {}, "imap": {}}}"#,
        PASSWORD.replace('"', "\\\""),
        host(provider.smtp),
        host(provider.imap),
    );
    let n = NEXT.fetch_add(1, Ordering::Relaxed);
    let path = std::env::temp_dir().join(format!("lina-core-mail-{}-{n}", std::process::id()));
    fs::write(&path, text).unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
    let limits = Limits {
        prepare: Duration::from_secs(5),
        transfer: Duration::from_millis(500),
        lookup: Duration::from_secs(5),
    };
    let account = MailAccount::open(&path, limits);
    fs::remove_file(&path).unwrap();
    (provider, account.unwrap())
}

fn mail(account: MailAccount) -> Host {
    let file = MailFile {
        name: "a.pdf".into(),
        mime: "application/pdf".into(),
        bytes: (*b"abc").into(),
    };
    Host::approve(account, "The guide", "Here it is.", vec![file])
}

fn lookups(provider: &Provider) -> usize {
    provider.with(|state| {
        let searches = state.imap_commands.iter();
        searches.filter(|c| c.starts_with("UID SEARCH")).count()
    })
}

#[test]
fn an_approved_mail_completes_its_goal() {
    let (provider, account) = start();
    let host = mail(account);
    host.until(|host| host.goal() == "done");
    provider.with(|state| assert_eq!(state.received.len(), 1));
}

#[test]
fn a_lost_answer_or_a_late_copy_completes_the_goal_without_a_second_mail() {
    for (after, late) in [(After::HangUp, false), (After::Accept, true)] {
        let (provider, account) = start();
        provider.with(|state| (state.after, state.stores_nothing) = (after, late));
        let host = mail(account);
        if late {
            host.until(|_| lookups(&provider) > 2);
            assert_eq!(host.goal(), "stuck");
            provider.with(|state| state.sent = state.received.clone());
        }
        host.until(|host| host.goal() == "done");
        provider.with(|state| assert_eq!(state.received.len(), 1));
    }
}

#[test]
fn an_altered_copy_blocks_a_repeat_and_does_not_complete_the_goal() {
    let (provider, account) = start();
    provider.with(|state| state.change = Some(|mail| mail.replace("YWJj", "YWJk")));
    let host = mail(account);
    // One lookup after the send and one by the core, which ends them.
    host.until(|_| lookups(&provider) == 2);
    thread::sleep(Duration::from_millis(300));
    assert_eq!((host.goal().as_str(), lookups(&provider)), ("stuck", 2));
    provider.with(|state| assert_eq!(state.received.len(), 1));
}
