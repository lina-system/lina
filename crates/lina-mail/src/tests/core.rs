// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! The adapter behind the real core: the owner approves a card, and the core sends and looks.

use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use lina_api::backend::*;
use lina_api::client::Client;
use lina_api::{Config, Secrets, Server};

use super::server::{After, Provider};
use super::{OWNER, file, start};
use crate::MailAccount;

const TOKEN: &str = "test-token";

struct Runtime {
    draft: MailDraft,
    /// Without one, an approved mail is only kept.
    account: Option<Arc<MailAccount>>,
    approved: Mutex<Vec<ApprovedSend>>,
}

/// The runtime as the core owns it. The test keeps the other end.
struct Shared(Arc<Runtime>);

impl Accounts for Shared {
    fn controller(&self, _: &AccountId) -> Option<Controller> {
        Some(Controller::Owner)
    }
}

impl RuntimeBackend for Shared {
    fn start(&self) -> Result<(), Fault> {
        Ok(())
    }

    fn search(&self, _: &Ask, _: &Stop) -> Result<Option<SearchQuery>, Fault> {
        Ok(None)
    }

    fn reply(&self, _: &Ask, _: &ReplyLog<'_>, _: &Stop) -> Result<Reply, Fault> {
        Ok(Reply::Mail {
            text: "I need your approval.".into(),
            revises: None,
            steps: vec![Step::new(1)],
            sends: vec![self.0.draft.clone()],
            jobs: vec![],
        })
    }

    fn send(&self, send: &ApprovedSend) -> Result<String, Fault> {
        self.0.approved.lock().unwrap().push(send.clone());
        match &self.0.account {
            Some(account) => account.send(send),
            None => Ok("kept".into()),
        }
    }

    fn find(&self, send: &ApprovedSend) -> Result<Finding, Fault> {
        self.0.account.as_ref().expect("an account").find(send)
    }

    fn verify(&self, _: &Finished, _: &Stop) -> Result<Evidence, Fault> {
        Ok(Evidence::Verified("checked".into()))
    }

    fn judge(&self, _: &Finished, _: &Stop) -> Result<bool, Fault> {
        Ok(true)
    }
}

struct Host {
    runtime: Arc<Runtime>,
    client: Client,
    _server: Server,
}

impl Host {
    /// Asks for the mail and approves its card.
    fn approve(
        account: Option<Arc<MailAccount>>,
        subject: &str,
        body: &str,
        attachments: Vec<MailFile>,
    ) -> Self {
        let runtime = Arc::new(Runtime {
            draft: MailDraft {
                send: SendDraft {
                    step: 1,
                    account: AccountId::new(OWNER).unwrap(),
                    target: TargetId::new("mail").unwrap(),
                    recipient: RecipientId::new("team@example.org").unwrap(),
                    body: body.into(),
                },
                subject: subject.into(),
                attachments,
            },
            account,
            approved: Mutex::default(),
        });
        let secrets = runtime.account.iter().flat_map(|account| account.secrets());
        let config = Config {
            lookup_pause: Duration::from_millis(20),
            secrets: Secrets::new(secrets),
            ..Config::default()
        };
        let server = Server::start(
            "127.0.0.1:0",
            TOKEN.into(),
            config,
            Box::new(MemoryStore::default()),
            Box::new(MemoryChannels::default()),
            Box::new(Shared(runtime.clone())),
        )
        .unwrap();
        let client = Client::new(&format!("http://{}", server.addr()), TOKEN).unwrap();
        let host = Self {
            runtime,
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
            .answer(card.unwrap(), "approve", "mail: team@example.org");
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

/// A mail as the core hands it to an adapter once the owner approved it.
pub fn approved(subject: &str, body: &str, attachments: Vec<MailFile>) -> ApprovedSend {
    let host = Host::approve(None, subject, body, attachments);
    host.runtime.approved.lock().unwrap().remove(0)
}

fn mail(account: MailAccount) -> Host {
    let files = vec![file("a.pdf", "application/pdf", b"abc")];
    Host::approve(Some(Arc::new(account)), "The guide", "Here it is.", files)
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
