// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! A mail with a subject and files, and a send whose outcome is unknown while the core runs.

use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use lina_api::Config;
use lina_api::backend::*;
use lina_api::json::Json;

use crate::common::*;

const MAIL: &str = "mail The guide\nHere it is.";
/// SHA-256 of `abc`.
const ABC: &str = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";

fn file(name: &str, bytes: &[u8]) -> MailFile {
    MailFile {
        name: name.into(),
        mime: "application/pdf".into(),
        bytes: bytes.into(),
    }
}

/// Looks for a send soon and asks the owner after `limit`.
fn soon(store: &MemoryStore, script: &Script, limit: Duration) -> Host {
    let config = Config {
        lookup_pause: Duration::from_millis(20),
        lookup_limit: limit,
        ..config()
    };
    let host = Host::open(store.clone(), script, config);
    eventually(|| host.get("/health/ready").status == 200);
    host
}

const LONG: Duration = Duration::from_secs(600);

/// An approved mail whose outcome was lost. Returns its card.
fn lost(host: &Host, script: &Script) -> String {
    script.with(|state| {
        state.files = vec![file("guide.pdf", b"abc")];
        state.send_results = [Err(fault(FaultKind::OutcomeUnknown))].into();
    });
    host.say(MAIL);
    let card = host.open_cards().remove(0);
    assert_eq!(host.answer(&card, "approve").status, 200);
    card
}

fn item(host: &Host, id: &str) -> Json {
    host.get(&format!("/api/lina/goals/items/{id}")).body
}

fn goal(host: &Host) -> String {
    host.goal().0
}

/// What the receiver has when the mail went out as approved.
fn arrived(send: &ApprovedSend) -> ReceiverRecord {
    ReceiverRecord {
        message_id: send.message_id(),
        account: send.act.account.clone(),
        recipients: send.act.recipients.clone(),
        subject: send.subject.clone(),
        body: format!("{}\r\n", send.body),
        attachments: send.attachments.clone(),
    }
}

fn arrived_with_another_file(send: &ApprovedSend) -> ReceiverRecord {
    ReceiverRecord {
        attachments: vec![file("guide.pdf", b"other")],
        ..arrived(send)
    }
}

#[test]
fn the_card_shows_the_subject_and_files_and_exactly_they_go_out() {
    let (store, script) = (MemoryStore::default(), Script::default());
    let host = Host::start(&store, &script);
    script.with(|state| state.files = vec![file("guide.pdf", b"abc")]);
    host.say(MAIL);
    let card = host.open_cards().remove(0);
    // The original changes after the owner was asked.
    script.with(|state| state.files = vec![file("guide.pdf", b"other")]);
    let view = item(&host, &card);
    let read = view
        .text_at(&["todo", "approval", "words", "text"])
        .unwrap();
    for part in ["The guide", "Here it is.", "guide.pdf", "3 bytes", ABC] {
        assert!(read.contains(part), "{part} is missing in {read}");
    }
    let data = view.get("todo").unwrap().get("approval").unwrap();
    let data = data.get("data").unwrap();
    assert_eq!(data.text_at(&["subject"]), Some("The guide"));
    let files = data.get("attachments").unwrap().list();
    assert_eq!(files[0].text_at(&["sha256"]), Some(ABC));

    assert_eq!(host.answer(&card, "approve").status, 200);
    script.with(|state| {
        let send = &state.sends[0];
        assert_eq!((&*send.subject, &*send.body), ("The guide", "Here it is."));
        assert_eq!(send.attachments, [file("guide.pdf", b"abc")]);
        assert_eq!(send.act.subject, "The guide");
        assert_eq!(send.act.attachments[0].name, "guide.pdf");
        assert!(send.started_at > 0);
    });
}

#[test]
fn a_mail_that_could_forge_a_header_is_left_out_and_the_answer_stays() {
    let (store, script) = (MemoryStore::default(), Script::default());
    let host = Host::start(&store, &script);
    for name in ["a\r\nBcc: rival", "fdp.\u{202e}exe", " "] {
        script.with(|state| state.files = vec![file(name, b"abc")]);
        let answer = host.say(MAIL).1.answer.unwrap();
        assert!(
            answer.contains("a message to team (“The guide”): its subject or the name"),
            "{name}"
        );
    }
    script.with(|state| state.files.clear());
    let (_, talk) = host.say("mail Hi\rBcc: rival\nbody");
    let answer = talk.answer.unwrap();
    assert!(answer.starts_with("I need your approval.\n\nNone of the work in this reply was started:\n- a message to team (“Hi Bcc: rival”): "));
    assert!(host.open_cards().is_empty());
}

#[test]
fn a_record_completes_a_send_only_with_its_id_account_and_content() {
    let (store, script) = (MemoryStore::default(), Script::default());
    let host = Host::start(&store, &script);
    lost(&host, &script);
    let send = script.with(|state| state.sends[0].clone());
    assert_eq!(send.compare(&arrived(&send)), Finding::Accepted);
    type Change = fn(&mut ReceiverRecord);
    let changes: [(&str, Finding, Change); 10] = [
        ("another id", Finding::Inconclusive, |r| {
            r.message_id = "<x@y>".into()
        }),
        ("another account", Finding::Inconclusive, |r| {
            r.account = AccountId::new("other@").unwrap()
        }),
        ("another recipient", Finding::Altered, |r| {
            r.recipients = [RecipientId::new("rival").unwrap()].into()
        }),
        ("another subject", Finding::Altered, |r| {
            r.subject = "x".into()
        }),
        ("another body", Finding::Altered, |r| r.body = "x".into()),
        ("other bytes", Finding::Altered, |r| {
            r.attachments[0].bytes = (*b"x").into()
        }),
        ("another file name", Finding::Altered, |r| {
            r.attachments[0].name = "x".into()
        }),
        ("another file type", Finding::Altered, |r| {
            r.attachments[0].mime = "text/html".into()
        }),
        // A provider may write the same type in another way.
        ("the same file type", Finding::Accepted, |r| {
            r.attachments[0].mime = "Application/PDF; name=guide.pdf".into()
        }),
        ("no file", Finding::Altered, |r| r.attachments.clear()),
    ];
    for (what, finding, change) in changes {
        let mut record = arrived(&send);
        change(&mut record);
        assert_eq!(send.compare(&record), finding, "{what}");
    }
}

#[test]
fn an_unknown_send_is_looked_up_at_growing_intervals_and_completes_without_a_restart() {
    let (store, script) = (MemoryStore::default(), Script::default());
    script.with(|state| state.finding = Some(Finding::Inconclusive));
    let host = soon(&store, &script, LONG);
    lost(&host, &script);
    script.until(|state| state.finds >= 2);
    // At a fixed pause it would be about 30 lookups.
    thread::sleep(Duration::from_millis(600));
    script.with(|state| assert!(state.finds < 10, "{} lookups", state.finds));
    assert_eq!(goal(&host), "stuck");

    script.with(|state| state.record = Some(arrived));
    eventually(|| goal(&host) == "done");
    script.with(|state| assert_eq!(state.sends.len(), 1));
}

#[test]
fn an_altered_arrival_blocks_a_repeat_and_never_completes_the_goal() {
    let (store, script) = (MemoryStore::default(), Script::default());
    script.with(|state| state.record = Some(arrived_with_another_file));
    let host = soon(&store, &script, Duration::ZERO);
    let card = lost(&host, &script);
    let told = |host: &Host| {
        let altered = |text: &String| text.contains("is not what you approved");
        host.answers().iter().filter(|text| altered(text)).count()
    };
    eventually(|| told(&host) == 1);
    drop(host);

    // A later record cannot make it good, and a restart changes nothing.
    script.with(|state| state.record = Some(arrived));
    let finds = script.with(|state| state.finds);
    let host = soon(&store, &script, Duration::ZERO);
    thread::sleep(Duration::from_millis(100));
    let view = item(&host, &card);
    assert_eq!(view.text_at(&["state"]), Some("stuck"));
    let line = view.text_at(&["line"]).unwrap();
    assert!(line.contains("not what you approved"), "{line}");
    assert_eq!((goal(&host).as_str(), told(&host)), ("stuck", 1));
    assert!(host.open_cards().is_empty());
    script.with(|state| assert_eq!((state.sends.len(), state.finds), (1, finds)));
}

#[test]
fn the_owner_is_asked_once_and_their_word_completes_the_send() {
    let (store, script) = (MemoryStore::default(), Script::default());
    script.with(|state| state.finding = Some(Finding::Inconclusive));
    let host = soon(&store, &script, Duration::ZERO);
    let card = lost(&host, &script);
    eventually(|| !host.open_cards().is_empty());
    let questions = host.open_cards();
    assert_eq!(questions.len(), 1);
    assert_ne!(questions[0], card);
    // A late press on the approval does not answer the question.
    assert_eq!(host.answer(&card, "approve").code(), Some("not_open"));
    drop(host);

    let host = soon(&store, &script, Duration::ZERO);
    thread::sleep(Duration::from_millis(100));
    assert_eq!(host.open_cards(), questions);
    let asked = |text: &String| text.contains("could not find out");
    assert_eq!(host.answers().iter().filter(|text| asked(text)).count(), 1);

    assert_eq!(host.answer(&questions[0], "approve").status, 200);
    eventually(|| goal(&host) == "done");
    let again = host.answer(&questions[0], "reject");
    assert_eq!(again.code(), Some("not_open"));
    drop(host);
    let host = soon(&store, &script, Duration::ZERO);
    eventually(|| goal(&host) == "done");
    let view = item(&host, &questions[0]);
    assert_eq!(view.text_at(&["todo", "answer"]), Some("approve"));
    script.with(|state| assert_eq!(state.sends.len(), 1));
}

#[test]
fn an_owner_who_cannot_confirm_is_not_asked_again_and_nothing_is_sent() {
    let (store, script) = (MemoryStore::default(), Script::default());
    let host = soon(&store, &script, Duration::ZERO);
    lost(&host, &script);
    eventually(|| !host.open_cards().is_empty());
    let question = host.open_cards().remove(0);
    assert_eq!(host.answer(&question, "reject").status, 200);
    drop(host);
    let host = soon(&store, &script, Duration::ZERO);
    thread::sleep(Duration::from_millis(100));
    assert!(host.open_cards().is_empty());
    assert_eq!(goal(&host), "stuck");
    script.with(|state| assert_eq!(state.sends.len(), 1));
}

/// The ledger that the store has answers, and the next attempt cannot be written.
#[derive(Clone, Default)]
struct Unwritable(MemoryStore, Arc<Mutex<bool>>);

impl StoreBackend for Unwritable {
    fn open(&mut self) -> Result<Vec<Logged>, Fault> {
        self.0.open()
    }

    fn append(&mut self, key: LogKey, request: Uuid, entry: &Entry) -> Result<Appended, Fault> {
        self.0.append(key, request, entry)
    }

    fn is_withdrawn(&mut self, request: Uuid) -> Result<bool, Fault> {
        self.0.is_withdrawn(request)
    }

    fn withdraw(&mut self, request: Uuid) -> Result<(), Fault> {
        StoreBackend::withdraw(&mut self.0, request)
    }

    fn alerts(&mut self) -> &mut dyn AlertLedger {
        self.0.alerts()
    }

    fn sends(&mut self) -> &mut dyn SendLedger {
        self
    }
}

impl SendLedger for Unwritable {
    fn standing(&mut self, keys: SendKeys) -> Result<(SendStanding, SendStanding), Fault> {
        self.0.standing(keys)
    }

    fn begin(&mut self, keys: SendKeys, attempt: u32) -> Result<(), Fault> {
        if std::mem::take(&mut *self.1.lock().unwrap()) {
            return Err(fault(FaultKind::Transient));
        }
        self.0.begin(keys, attempt)
    }

    fn note(&mut self, keys: SendKeys, attempt: u32, state: SendState) -> Result<(), Fault> {
        self.0.note(keys, attempt, state)
    }
}

#[test]
fn a_mail_whose_attempt_could_not_be_written_down_is_asked_for_again() {
    let (store, script) = (Unwritable::default(), Script::default());
    let host = Host::open(store.clone(), &script, config());
    eventually(|| host.get("/health/ready").status == 200);
    host.say(MAIL);
    let card = host.open_cards().remove(0);
    *store.1.lock().unwrap() = true;
    let refused = host.answer(&card, "approve");
    assert_eq!(
        (refused.status, refused.code()),
        (409, Some("send_blocked"))
    );
    script.with(|state| assert!(state.sends.is_empty()));
    let next = host.open_cards();
    assert!(next.len() == 1 && next[0] != card, "{next:?}");
    assert_eq!(host.answer(&next[0], "approve").status, 200);
    eventually(|| goal(&host) == "done");
    script.with(|state| assert_eq!(state.sends.len(), 1));
}
