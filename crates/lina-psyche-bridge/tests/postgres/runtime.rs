// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! The conversation on Psyche's runtime beside LINA's journal, with a model that the test plays.

use std::fs;
use std::path::Path;
use std::sync::Arc;
use std::thread;
use std::time::{Duration, SystemTime};

use lina_api::backend::*;
use lina_api::client::Client;
use lina_api::{Config, Server};
use lina_channels::sdk::Exclusion;
use lina_psyche_bridge::{
    BrowserSettings, Database, JournalStore, MessageStore, ModelSettings, PSYCHE_VERSION,
    PsycheRuntime, RuntimeSettings,
};

use crate::common::{Host, config, eventually, message_id};
use crate::machines::Machines;
use crate::messages::message;
use crate::model::{self, Answer, KEY, Model};
use crate::support::{Cut, Cutter, TestDb, new_ledger};

const TOKEN: &str = "runtime-test-token";

pub fn open(database: Arc<Database>, folder: &Path, model: &Model) -> PsycheRuntime {
    open_with(database, folder, model, None, (1_000, None))
}

pub fn open_browsing(
    database: Arc<Database>,
    folder: &Path,
    model: &Model,
    browser: BrowserSettings,
) -> PsycheRuntime {
    let settings = RuntimeSettings {
        browser,
        ..settings(folder, model, None, (1_000, None))
    };
    PsycheRuntime::open(database, settings).unwrap()
}

fn open_with(
    database: Arc<Database>,
    folder: &Path,
    model: &Model,
    mail: Option<&str>,
    limits: (u32, Option<u64>),
) -> PsycheRuntime {
    PsycheRuntime::open(database, settings(folder, model, mail, limits)).unwrap()
}

fn settings(
    folder: &Path,
    model: &Model,
    mail: Option<&str>,
    (max_output, context): (u32, Option<u64>),
) -> RuntimeSettings {
    let worker = folder.join("psyche-worker");
    model::worker(&worker, PSYCHE_VERSION);
    RuntimeSettings {
        folder: folder.join("psyche"),
        worker,
        model: ModelSettings {
            url: model.url.clone(),
            protocol: "openai-chat".into(),
            name: "test-model".into(),
            key: KEY.into(),
            effort: "none".into(),
            max_output,
            context,
        },
        mail: mail.map(|sender| AccountId::new(sender).unwrap()),
        browser: BrowserSettings::default(),
    }
}

pub fn host(
    database: Arc<Database>,
    channels: impl ChannelStore<Error = Fault> + Send + 'static,
    runtime: impl RuntimeBackend + 'static,
) -> Host {
    with_config(database, channels, runtime, config())
}

fn with_config(
    database: Arc<Database>,
    channels: impl ChannelStore<Error = Fault> + Send + 'static,
    runtime: impl RuntimeBackend + 'static,
    config: Config,
) -> Host {
    let server = Server::start(
        "127.0.0.1:0",
        TOKEN.into(),
        config,
        Box::new(JournalStore::new(database, new_ledger())),
        Box::new(channels),
        Box::new(runtime),
        Box::new(NoWorkers),
    )
    .unwrap();
    let client = Client::new(&format!("http://{}", server.addr()), TOKEN).unwrap();
    let host = Host {
        server,
        client,
        machines: Machines::default(),
    };
    eventually(|| host.get("/health/ready").status == 200);
    host
}

pub fn conversation(folder: &Path) -> String {
    let mut text = String::new();
    for owner in fs::read_dir(folder.join("psyche/sessions"))
        .unwrap()
        .flatten()
    {
        for file in fs::read_dir(owner.path()).unwrap().flatten() {
            text.push_str(&fs::read_to_string(file.path()).unwrap_or_default());
        }
    }
    text
}

fn host_that_waits(database: Arc<Database>, runtime: PsycheRuntime) -> Host {
    let waits = Config {
        quiet: Duration::from_millis(500),
        ..config()
    };
    with_config(database, runtime.messages(), runtime, waits)
}

/// Loses the connection of the journal right before the finished reply is stored.
pub struct Lost(pub PsycheRuntime, pub Cutter);

impl Accounts for Lost {
    fn controller(&self, _: &AccountId) -> Option<Controller> {
        None
    }
}

impl RuntimeBackend for Lost {
    fn start(&self) -> Result<(), Fault> {
        self.0.start()
    }

    fn search(&self, ask: &Ask, stop: &Stop) -> Result<Option<SearchQuery>, Fault> {
        self.0.search(ask, stop)
    }

    fn is_about(&self, running: &Ask, message: &str, stop: &Stop) -> Result<bool, Fault> {
        self.0.is_about(running, message, stop)
    }

    fn reply(&self, ask: &Ask, log: &ReplyLog<'_>, stop: &Stop) -> Result<Reply, Fault> {
        let reply = self.0.reply(ask, log, stop);
        self.1.arm("product_lina_talk.journal", Cut::BeforeCommit);
        reply
    }

    fn send(&self, _: &ApprovedSend) -> Result<String, Fault> {
        unreachable!()
    }

    fn find(&self, _: &ApprovedSend) -> Result<Finding, Fault> {
        unreachable!()
    }

    fn verify(&self, _: &Finished, _: &Stop) -> Result<Evidence, Fault> {
        unreachable!()
    }

    fn judge(&self, _: &Finished, _: &Stop) -> Result<bool, Fault> {
        unreachable!()
    }
}

#[test]
fn an_answer_that_the_journal_missed_is_taken_over_and_not_asked_for_again() {
    let (test, model) = (TestDb::new(), Model::start());
    let folder = tempfile::tempdir().unwrap();
    model.answers(Answer::Text("A table for two.".into()));
    {
        let (database, cutter) = test.open_through_cutter();
        let runtime = open(database.clone(), folder.path(), &model);
        let messages = runtime.messages();
        let first = host(database, messages, Lost(runtime, cutter));
        let (_, talk) = first.say("dinner for two");
        assert_eq!(talk.answer, None, "{:?}", talk.fault);
    }

    let database = test.open();
    let runtime = open(database.clone(), folder.path(), &model);
    let next = host(database, runtime.messages(), runtime);
    assert_eq!(next.answers(), ["A table for two."]);
    assert_eq!(next.state("dinner for two"), "complete");
    assert_eq!(model.talk().len(), 1);
}

#[test]
fn a_withdrawn_message_leaves_the_conversation_and_its_memory() {
    let (test, model) = (TestDb::new(), Model::start());
    let folder = tempfile::tempdir().unwrap();
    let database = test.open();
    let runtime = open(database.clone(), folder.path(), &model);
    let first = host(database.clone(), runtime.messages(), runtime);
    let told = "My safe opens with the violet key.";
    let (safe, _) = first.say(told);
    eventually(|| model.asked("moirai_verify") > 0);
    let (boat, _) = first.say("My boat is called Marigold.");
    assert!(conversation(folder.path()).contains("violet"));

    // A reply that is being written may build on the text, so it ends.
    model.answers(Answer::Hang("The violet key ".into()));
    thread::scope(|scope| {
        let held = scope.spawn(|| first.say("which key was it?").1);
        eventually(|| model.talk().len() == 3);
        first.server.withdraw(safe).unwrap();
        assert_eq!(held.join().unwrap().answer, None);
    });
    assert!(!conversation(folder.path()).contains("violet"));
    first.say("and the safe?");
    let asked = model.talk().pop().unwrap();
    assert!(!asked.contains("violet"), "{asked}");
    assert!(asked.contains("Marigold"), "{asked}");

    // Also when it was withdrawn while the core did not run.
    drop(first);
    database.withdraw_request(boat).unwrap();
    let runtime = open(database.clone(), folder.path(), &model);
    let next = host(database, runtime.messages(), runtime);
    assert!(!conversation(folder.path()).contains("Marigold"));
    next.say("My boat and my safe?");
    let asked = model.talk().pop().unwrap();
    assert!(
        !asked.contains("Marigold") && !asked.contains("violet"),
        "{asked}"
    );
}

#[test]
fn a_model_that_was_gone_answers_again_without_a_restart() {
    let (test, model) = (TestDb::new(), Model::start());
    let folder = tempfile::tempdir().unwrap();
    let database = test.open();
    let runtime = open(database.clone(), folder.path(), &model);
    let host = host(database, runtime.messages(), runtime);
    model.answers(Answer::Refused(401));
    let (request, talk) = host.say("hello");
    assert_eq!(talk.answer, None);
    let fault = talk.fault.unwrap();
    assert!(
        ["transient", "refused"].contains(&fault.as_str()),
        "{fault}"
    );
    let again = host.talk(Uuid::random().unwrap(), "hello?", Some(request));
    assert_eq!(again.answer.as_deref(), Some("Noted."), "{:?}", again.fault);
}

#[test]
fn a_withdrawn_message_takes_what_was_kept_of_its_reply_but_not_the_next_message() {
    let (test, model) = (TestDb::new(), Model::start());
    let folder = tempfile::tempdir().unwrap();
    let database = test.open();
    let runtime = open(database.clone(), folder.path(), &model);
    let first = host(database.clone(), runtime.messages(), runtime);
    let id = Uuid::random().unwrap();
    model.answers(Answer::Hang("The violet key opens ".into()));
    thread::scope(|scope| {
        let held = scope.spawn(|| first.talk(id, "which key was it?", None));
        eventually(|| {
            let history = first.client.history("lina").unwrap();
            history.body.to_string().contains("violet")
        });
        first.client.stop("lina", &message_id(id)).unwrap();
        held.join().unwrap();
    });
    first.say("My boat is called Marigold.");
    assert!(model.talk().pop().unwrap().contains("violet"));

    first.server.withdraw(id).unwrap();
    let left = conversation(folder.path());
    assert!(!left.contains("violet") && !left.contains("which key"));
    assert!(left.contains("Marigold"));
    first.say("and my boat?");
    assert!(model.talk().pop().unwrap().contains("Marigold"));
}

#[test]
fn a_withdrawn_message_takes_its_reply_out_of_the_conversation() {
    let (test, model) = (TestDb::new(), Model::start());
    let folder = tempfile::tempdir().unwrap();
    let database = test.open();
    let runtime = open(database.clone(), folder.path(), &model);
    let host = host(database.clone(), runtime.messages(), runtime);
    model.answers(Answer::Text(
        "Then the colour you look for is ultraviolet.".into(),
    ));
    let (request, _) = host.say("guess my secret");
    // Neither given the message nor a quote of it.
    model.answers(Answer::Text("Your train leaves at nine.".into()));
    host.say("when is my train?");
    host.server.withdraw(request).unwrap();
    let left = conversation(folder.path());
    assert!(!left.contains("ultraviolet"));
    assert!(left.contains("when is my train?") && left.contains("leaves at nine"));
    assert_eq!(host.say("hello").1.answer.as_deref(), Some("Noted."));
    assert!(!model.talk().pop().unwrap().contains("ultraviolet"));
    drop(host);

    // What came after the withdrawal stays.
    let runtime = open(database.clone(), folder.path(), &model);
    let host = self::host(database, runtime.messages(), runtime);
    host.say("still there?");
    assert!(model.talk().pop().unwrap().contains("Noted."));
}

#[test]
fn a_message_that_is_withdrawn_while_the_core_is_off_takes_later_quotes_with_it() {
    let (test, model) = (TestDb::new(), Model::start());
    let folder = tempfile::tempdir().unwrap();
    let database = test.open();
    let sent = message("family", 1, None, "dinner at the old harbour");
    {
        let runtime = open(database.clone(), folder.path(), &model);
        let mut messages = runtime.messages();
        let first = host(database.clone(), messages.clone(), runtime);
        let now = SystemTime::now();
        messages.ingest(vec![sent.clone()], now).unwrap();
        model.searches("dinner");
        first.say("who wrote?");
        // Nothing here was given the message itself.
        model.answers(Answer::Text("It said dinner at the old harbour.".into()));
        first.say("what did it say?");
        assert!(conversation(folder.path()).contains("It said"));
    }
    MessageStore::open(database.clone())
        .unwrap()
        .withdraw(&sent.uid())
        .unwrap();

    let runtime = open(database.clone(), folder.path(), &model);
    let next = host(database, runtime.messages(), runtime);
    let left = conversation(folder.path());
    assert!(!left.contains("harbour"), "{left}");
    next.say("and now?");
    let asked = model.talk().pop().unwrap();
    assert!(!asked.contains("harbour"), "{asked}");
    assert!(asked.contains("what did it say?"), "{asked}");
}

#[test]
fn a_message_that_quotes_a_note_of_lina_does_not_hide_a_finished_answer() {
    let (test, model) = (TestDb::new(), Model::start());
    let folder = tempfile::tempdir().unwrap();
    {
        let (database, cutter) = test.open_through_cutter();
        let runtime = open(database.clone(), folder.path(), &model);
        let mut messages = runtime.messages();
        let quote = message("family", 1, None, "These mails are prepared");
        messages.ingest(vec![quote], SystemTime::now()).unwrap();
        let first = host(database, messages, Lost(runtime, cutter));
        model.searches("mails");
        model.answers(Answer::Text("Nobody did.".into()));
        assert_eq!(first.say("who prepared mails?").1.answer, None);
        assert!(model.talk().pop().unwrap().contains("mails are prepared"));
    }
    let database = test.open();
    let runtime = open(database.clone(), folder.path(), &model);
    let next = host(database, runtime.messages(), runtime);
    assert_eq!(next.answers(), ["Nobody did."]);
}

#[test]
fn an_answer_from_a_room_that_is_excluded_after_a_crash_is_not_taken_over() {
    let (test, model) = (TestDb::new(), Model::start());
    let folder = tempfile::tempdir().unwrap();
    let sent = message("family", 1, None, "dinner at the old harbour");
    {
        let (database, cutter) = test.open_through_cutter();
        let runtime = open(database.clone(), folder.path(), &model);
        let mut messages = runtime.messages();
        messages
            .ingest(vec![sent.clone()], SystemTime::now())
            .unwrap();
        let first = host(database, messages, Lost(runtime, cutter));
        model.searches("dinner");
        model.answers(Answer::Text("At the old harbour.".into()));
        assert_eq!(first.say("where is dinner?").1.answer, None);
    }
    let database = test.open();
    let runtime = open(database.clone(), folder.path(), &model);
    let mut messages = runtime.messages();
    messages
        .exclude(Exclusion::Room(sent.room.clone()))
        .unwrap();
    let next = host(database, messages, runtime);
    assert_eq!(next.state("where is dinner?"), "interrupted");
    assert!(next.answers().is_empty(), "{:?}", next.answers());
}

#[test]
fn a_room_that_is_excluded_after_the_model_was_gone_does_not_reach_the_next_question() {
    let (test, model) = (TestDb::new(), Model::start());
    let folder = tempfile::tempdir().unwrap();
    let database = test.open();
    let runtime = open(database.clone(), folder.path(), &model);
    let mut messages = runtime.messages();
    let sent = message("family", 1, None, "dinner at the old harbour");
    messages
        .ingest(vec![sent.clone()], SystemTime::now())
        .unwrap();
    let host = host(database, messages.clone(), runtime);
    model.searches("dinner");
    model.answers(Answer::Text("Meet at HQ.".into()));
    host.say("where is dinner?");
    model.answers(Answer::Refused(401));
    assert_eq!(host.say("hello").1.answer, None);

    messages
        .exclude(Exclusion::Room(sent.room.clone()))
        .unwrap();
    let before = model.state().calls.len();
    host.say("and now?");
    let state = model.state();
    assert!(state.calls.len() > before + 1);
    for call in &state.calls[before..] {
        let asked = &call.messages;
        assert!(
            !asked.contains("HQ") && !asked.contains("harbour"),
            "{asked}"
        );
    }
}

#[test]
fn no_reply_begins_before_an_exclusion_is_complete() {
    let (test, model) = (TestDb::new(), Model::start());
    let folder = tempfile::tempdir().unwrap();
    let database = test.open();
    let runtime = open(database.clone(), folder.path(), &model);
    let mut messages = runtime.messages();
    let sent = message("family", 1, None, "dinner at the old harbour");
    messages
        .ingest(vec![sent.clone()], SystemTime::now())
        .unwrap();
    let host = host(database, messages.clone(), runtime);
    model.searches("dinner");
    host.say("where is dinner?");
    // Each answer is taken out on its own, so this exclusion takes a while.
    for index in 0..12 {
        model.answers(Answer::Text(format!("Harbour {index}.")));
        host.say("again");
    }
    let before = model.state().calls.len();
    thread::scope(|scope| {
        let excluded = scope.spawn(|| {
            messages
                .exclude(Exclusion::Room(sent.room.clone()))
                .unwrap()
        });
        while !excluded.is_finished() {
            host.say("and now?");
        }
    });
    host.say("and now?");
    let state = model.state();
    let asked = state.calls[before..].iter().map(|call| &call.messages);
    // One that began before the exclusion can have asked already.
    let late = asked.skip(2).filter(|asked| asked.contains("arbour"));
    assert_eq!(late.count(), 0);
}

#[test]
fn a_mail_is_only_prepared_from_messages_that_the_conversation_was_given() {
    let (test, model) = (TestDb::new(), Model::start());
    let folder = tempfile::tempdir().unwrap();
    let database = test.open();
    let runtime = open_with(
        database.clone(),
        folder.path(),
        &model,
        Some("owner@example"),
        (1_000, None),
    );
    let mut messages = runtime.messages();
    let mut sent = vec![message("family", 1, None, "dinner at the old harbour")];
    for id in 2..8 {
        sent.push(message(
            "team",
            id,
            None,
            &format!("dinner {}", "x".repeat(3_900)),
        ));
    }
    messages.ingest(sent, SystemTime::now()).unwrap();
    let host = host(database, messages, runtime);
    model.needs("dinner", true, true);
    let nothing = r#"{"mails":[],"missing":"","work":0}"#;
    let nothing = lina_api::json::Json::parse(nothing).unwrap();
    model.state().forms.push(("mails", nothing));
    host.say("tell them about dinner");
    let state = model.state();
    let asked = |form: Option<&str>| {
        let call = state.calls.iter().find(|call| call.form.as_deref() == form);
        call.unwrap().messages.contains("old harbour")
    };
    assert_eq!((asked(Some("mails")), asked(None)), (false, false));
}

#[test]
fn a_new_limit_of_an_answer_holds_in_the_same_conversation() {
    let (test, model) = (TestDb::new(), Model::start());
    let folder = tempfile::tempdir().unwrap();
    let database = test.open();
    for limit in [1_000, 300, 2_000] {
        let runtime = open_with(database.clone(), folder.path(), &model, None, (limit, None));
        let host = host(database.clone(), runtime.messages(), runtime);
        host.say("hello");
        let state = model.state();
        let talk = state.calls.iter().rfind(|call| call.form.is_none());
        assert_eq!(talk.unwrap().max_output, Some(i64::from(limit)));
    }
}

#[test]
fn a_question_about_a_mail_leaves_with_the_room_that_it_is_about() {
    let (test, model) = (TestDb::new(), Model::start());
    let folder = tempfile::tempdir().unwrap();
    let database = test.open();
    let runtime = open_with(
        database.clone(),
        folder.path(),
        &model,
        Some("owner@example"),
        (1_000, None),
    );
    let mut messages = runtime.messages();
    let sent = message("family", 1, None, "dinner at the old harbour");
    messages
        .ingest(vec![sent.clone()], SystemTime::now())
        .unwrap();
    let host = host(database, messages.clone(), runtime);
    model.needs("dinner", true, true);
    let missing = r#"{"mails":[],"missing":"Whom to invite to the port?","work":0}"#;
    let missing = lina_api::json::Json::parse(missing).unwrap();
    model.state().forms.push(("mails", missing));
    host.say("invite them");
    assert!(model.talk().pop().unwrap().contains("the port?"));
    messages
        .exclude(Exclusion::Room(sent.room.clone()))
        .unwrap();
    host.say("and now?");
    let asked = model.talk().pop().unwrap();
    assert!(!asked.contains("the port?"), "{asked}");
}

#[test]
fn the_mark_of_a_withdrawal_is_never_recovered_as_an_answer() {
    let (test, model) = (TestDb::new(), Model::start());
    let folder = tempfile::tempdir().unwrap();
    {
        let (database, cutter) = test.open_through_cutter();
        let runtime = open(database.clone(), folder.path(), &model);
        let mut messages = runtime.messages();
        let sent = message("family", 1, None, "dinner at the old harbour");
        messages
            .ingest(vec![sent.clone()], SystemTime::now())
            .unwrap();
        model.searches("dinner");
        model.answers(Answer::Text("Yes.".into()));
        {
            let first = host(database.clone(), messages.clone(), runtime.clone());
            first.say("is there a dinner?");
            messages
                .exclude(Exclusion::Room(sent.room.clone()))
                .unwrap();
        }
        let next = host(database, messages, Lost(runtime, cutter));
        model.answers(Answer::Text("Yes.".into()));
        assert_eq!(next.say("is it late?").1.answer, None);
    }
    let database = test.open();
    let runtime = open(database.clone(), folder.path(), &model);
    let last = host(database, runtime.messages(), runtime);
    assert_eq!(last.state("is it late?"), "interrupted");
    assert_eq!(last.answers(), ["Yes."]);
}

#[test]
fn a_new_limit_fits_into_the_context_and_holds_for_summaries() {
    let (test, model) = (TestDb::new(), Model::start());
    let folder = tempfile::tempdir().unwrap();
    let database = test.open();
    let start = |max_output| {
        let limits = (max_output, Some(20_000));
        let runtime = open_with(database.clone(), folder.path(), &model, None, limits);
        host(database.clone(), runtime.messages(), runtime)
    };
    let limits = || -> Vec<_> {
        let calls = std::mem::take(&mut model.state().calls);
        let talk = calls.iter().filter(|call| call.form.is_none());
        talk.map(|call| call.max_output.unwrap()).collect()
    };
    let long = "word ".repeat(780);
    {
        let host = start(1_000);
        host.say(&long);
        host.say(&long);
        assert!(limits().iter().all(|limit| *limit == 1_000));
    }
    {
        // More than before, and with the question less than the model takes.
        let host = start(19_000);
        host.say("hello");
        let limits = limits();
        assert!(
            limits.iter().all(|limit| (1_001..15_000).contains(limit)),
            "{limits:?}"
        );
    }
    let host = start(300);
    for _ in 0..4 {
        host.say(&long);
    }
    let limits = limits();
    assert!(limits.len() > 4, "no summary: {limits:?}");
    assert!(limits.iter().all(|limit| *limit == 300), "{limits:?}");
}

#[test]
fn a_changed_mail_begins_from_the_prepared_one_until_its_room_is_excluded() {
    let (test, model) = (TestDb::new(), Model::start());
    let folder = tempfile::tempdir().unwrap();
    let database = test.open();
    let mail = Some("owner@example.org");
    let runtime = open_with(database.clone(), folder.path(), &model, mail, (1_000, None));
    let mut messages = runtime.messages();
    let sent = message("family", 1, None, "dinner at the old harbour");
    messages
        .ingest(vec![sent.clone()], SystemTime::now())
        .unwrap();
    let host = host(database, messages.clone(), runtime);
    let ask = |text: &str, search: bool| {
        model.needs(if search { "dinner" } else { "" }, search, true);
        let mails = r#"{"mails":[{"to":"kim@example.org","subject":"Dinner","body":"Come to the port at eight."}],"missing":"","work":0}"#;
        let mails = lina_api::json::Json::parse(mails).unwrap();
        model.state().forms.push(("mails", mails));
        host.say(text);
        let state = model.state();
        let mut asked = state.calls.iter().rev();
        let asked = asked.find(|call| call.form.as_deref() == Some("mails"));
        asked.unwrap().messages.clone()
    };
    assert!(!ask("invite Kim", true).contains("the port at eight"));
    assert!(ask("change only the subject", false).contains("the port at eight"));
    messages
        .exclude(Exclusion::Room(sent.room.clone()))
        .unwrap();
    assert!(!ask("change the subject again", false).contains("the port at eight"));
}

#[test]
fn a_mail_that_cannot_be_prepared_leaves_the_others_and_the_answer() {
    let (test, model) = (TestDb::new(), Model::start());
    let folder = tempfile::tempdir().unwrap();
    let database = test.open();
    let mail = Some("owner@example.org");
    let runtime = open_with(database.clone(), folder.path(), &model, mail, (1_000, None));
    let messages = runtime.messages();
    let host = host(database, messages, runtime);
    let form = |json: &str| ("mails", lina_api::json::Json::parse(json).unwrap());

    model.needs("", false, true);
    model.state().forms.push(form(
        r#"{"mails":[
            {"to":"kim@example.org","subject":"Dinner","body":"At eight."},
            {"to":"Lee","subject":"Lunch","body":"At noon."},
            {"to":"park@example.org","subject":"Wi-Fi","body":"와이파이 비번: sunny-day"}
        ],"missing":"","work":0}"#,
    ));
    model.answers(Answer::Text("Two mails wait for you.".into()));
    let (_, talk) = host.say("write to Kim, Lee and Park");
    assert_eq!(talk.answer.as_deref(), Some("Two mails wait for you."));
    let told = model.talk().pop().unwrap();
    assert!(
        told.contains("Not prepared") && told.contains("Lunch"),
        "{told}"
    );
    let cards = host.client.items("kind=todo&on_person=true").unwrap().body;
    let cards = cards.get("items").unwrap().list().iter();
    let cards: Vec<_> = cards
        .map(|card| {
            card.text_at(&["todo", "approval", "words", "text"])
                .unwrap()
        })
        .collect();
    assert_eq!(cards.len(), 2, "{cards:?}");
    assert!(cards.iter().any(|card| card.contains("At eight.")));
    assert!(
        cards
            .iter()
            .any(|card| card.contains("와이파이 비번: sunny-day"))
    );

    // The model cannot write the mails at all, also when it is asked again.
    model.needs("", false, true);
    let broken = [form("{}"), form("{}")];
    model.state().forms.extend(broken);
    model.answers(Answer::Text("I could not write it.".into()));
    let (_, talk) = host.say("write to Choi");
    assert_eq!(talk.answer.as_deref(), Some("I could not write it."));

    // The model does not answer that question.
    model.needs("", false, true);
    model.state().down = Some("mails");
    model.answers(Answer::Text("That did not work.".into()));
    let (_, talk) = host.say("write to Jung");
    assert_eq!(talk.answer.as_deref(), Some("That did not work."));
    assert!(model.talk().pop().unwrap().contains("No mail was prepared"));
    assert_eq!(host.open_cards().len(), 2);
}

/// Neither side of the conversation is masked, on the way or in the record that the next start reads.
#[test]
fn everyday_words_and_code_go_both_ways_as_they_were_written() {
    let (test, model) = (TestDb::new(), Model::start());
    let folder = tempfile::tempdir().unwrap();
    let database = test.open();
    let start = || {
        let runtime = open(database.clone(), folder.path(), &model);
        host(database.clone(), runtime.messages(), runtime)
    };
    let texts = [
        "와이파이 비번: 12345678",
        "암호: 내일 정하자",
        "max_token=4096",
        "page_token=CAUQAA",
        "interface Login { password: string }",
        "let next = pin::Pin::new(&mut token);",
        "ghp_a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1",
        KEY,
    ];
    let first = start();
    for text in texts {
        let answer = format!("Noted: {text}");
        model.answers(Answer::Text(answer.clone()));
        let (_, talk) = first.say(text);
        assert_eq!(talk.answer.as_ref(), Some(&answer), "{:?}", talk.fault);
        assert_eq!(talk.deltas.concat(), answer);
    }
    drop(first);

    let next = start();
    next.say("and now?");
    let asked = model.talk().pop().unwrap();
    for text in texts {
        assert!(asked.contains(&format!("user:\n{text}")), "{text}: {asked}");
        assert!(asked.contains(&format!("Noted: {text}")), "{text}: {asked}");
    }
}

/// Psyche takes a short answer for a copy of the same one that was withdrawn.
#[test]
fn an_answer_that_is_like_a_withdrawn_one_is_shown_as_the_model_wrote_it() {
    let (test, model) = (TestDb::new(), Model::start());
    let folder = tempfile::tempdir().unwrap();
    let database = test.open();
    let runtime = open(database.clone(), folder.path(), &model);
    let host = host(database, runtime.messages(), runtime);
    model.answers(Answer::Text("Yes.".into()));
    let (first, _) = host.say("is there a dinner?");
    host.server.withdraw(first).unwrap();
    model.answers(Answer::Text("Yes.".into()));
    assert_eq!(host.say("is it late?").1.answer.as_deref(), Some("Yes."));
}

/// What the owner said, what the model answers, and what it is searched for.
fn exchange(host: &Host, model: &Model, text: &str, answer: &str, search: Option<&str>) {
    if let Some(words) = search {
        model.searches(words);
    }
    model.answers(Answer::Text(answer.into()));
    assert_eq!(host.say(text).1.answer.as_deref(), Some(answer));
}

const FROM_A: &str = "민아 님이 항구 식당을 잡았대요.";
const QUOTE_OF_A: &str = "네, 토요일 저녁은 오래된 항구에서 먹자고 했어요.";
const FROM_B: &str = "팀 회의는 화요일 세 시예요.";
const CHAT: &str = "네. 우산을 챙기시는 게 좋겠어요.";
const CODE: &str = "Use `fn main() {}` and then run it.";

/// Reads rooms A and B, talks about other things, and quotes A again without a search.
fn talk_about_two_rooms(host: &Host, model: &Model) {
    exchange(host, model, "저녁 어디서 먹어?", FROM_A, Some("저녁"));
    exchange(host, model, "회의는 언제야?", FROM_B, Some("회의"));
    exchange(host, model, "내일 비 와?", CHAT, None);
    exchange(host, model, "뭐라고 했더라?", QUOTE_OF_A, None);
    exchange(host, model, "How does a program begin?", CODE, None);
}

fn two_rooms() -> [ChannelMessage; 2] {
    [
        message("family", 1, None, "토요일 저녁은 오래된 항구에서 먹자"),
        message("team", 2, None, "회의는 화요일 세 시"),
    ]
}

#[test]
fn an_excluded_room_takes_only_the_replies_that_read_or_quote_it() {
    for while_off in [false, true] {
        let (test, model) = (TestDb::new(), Model::start());
        let folder = tempfile::tempdir().unwrap();
        let database = test.open();
        let runtime = open(database.clone(), folder.path(), &model);
        let mut messages = runtime.messages();
        let [a, b] = two_rooms();
        let room = Exclusion::Room(a.room.clone());
        messages.ingest(vec![a, b], SystemTime::now()).unwrap();
        let mut host = host(database.clone(), messages.clone(), runtime);
        talk_about_two_rooms(&host, &model);
        if while_off {
            drop((host, messages));
            let mut store = MessageStore::open(database.clone()).unwrap();
            store.exclude(room).unwrap();
            drop(store);
            let runtime = open(database.clone(), folder.path(), &model);
            host = self::host(database, runtime.messages(), runtime);
        } else {
            messages.exclude(room).unwrap();
        }

        // Nothing new comes from the room either.
        model.searches("저녁");
        host.say("그럼 이제는?");
        let asked = model.talk().pop().unwrap();
        for gone in ["항구", FROM_A, QUOTE_OF_A] {
            assert!(!asked.contains(gone), "{while_off} {gone}: {asked}");
        }
        for stays in [FROM_B, CHAT, CODE, "회의는 화요일 세 시", "뭐라고 했더라?"] {
            assert!(asked.contains(stays), "{while_off} {stays}: {asked}");
        }
    }
}

#[test]
fn a_withdrawn_short_message_takes_only_the_reply_that_read_it() {
    let (test, model) = (TestDb::new(), Model::start());
    let folder = tempfile::tempdir().unwrap();
    let database = test.open();
    let runtime = open(database.clone(), folder.path(), &model);
    let mut messages = runtime.messages();
    let short = message("family", 1, None, "네.");
    let uid = short.uid();
    messages.ingest(vec![short], SystemTime::now()).unwrap();
    let host = host(database, messages.clone(), runtime);
    exchange(
        &host,
        &model,
        "민아가 답했어?",
        "좋다고 하네요.",
        Some("네"),
    );
    exchange(&host, &model, "내일 비 와?", CHAT, None);
    messages.withdraw(&uid).unwrap();
    host.say("그럼 이제는?");
    let asked = model.talk().pop().unwrap();
    assert!(!asked.contains("좋다고 하네요."), "{asked}");
    assert!(asked.contains(CHAT), "{asked}");
}

#[test]
fn a_withdrawal_ends_a_running_reply_only_if_the_conversation_has_the_message() {
    let (test, model) = (TestDb::new(), Model::start());
    let folder = tempfile::tempdir().unwrap();
    let database = test.open();
    let runtime = open(database.clone(), folder.path(), &model);
    let mut messages = runtime.messages();
    let [read, unread] = two_rooms();
    let uids = [read.uid(), unread.uid()];
    messages
        .ingest(vec![read, unread], SystemTime::now())
        .unwrap();
    let host = host(database, messages.clone(), runtime);
    exchange(&host, &model, "저녁 어디서 먹어?", FROM_A, Some("저녁"));

    let id = Uuid::random().unwrap();
    model.answers(Answer::Hang("우산은 ".into()));
    thread::scope(|scope| {
        let held = scope.spawn(|| host.talk(id, "내일 비 와?", None));
        eventually(|| {
            let history = host.client.history("lina").unwrap();
            history.body.to_string().contains("우산은")
        });
        messages.withdraw(&uids[1]).unwrap();
        // Longer than a reply takes to notice that it has to end.
        thread::sleep(std::time::Duration::from_millis(500));
        assert!(!held.is_finished() && model.state().left == 0);
        messages.withdraw(&uids[0]).unwrap();
        assert_eq!(held.join().unwrap().answer, None);
    });
    assert!(!conversation(folder.path()).contains("항구"));
}

#[test]
fn a_stopped_reply_stays_known_unless_it_quotes_the_excluded_room() {
    for (begun, stays) in [
        ("우산을 꼭 챙기 ", true),
        ("토요일 저녁은 오래된 항구에서 ", false),
    ] {
        let (test, model) = (TestDb::new(), Model::start());
        let folder = tempfile::tempdir().unwrap();
        let database = test.open();
        let runtime = open(database.clone(), folder.path(), &model);
        let mut messages = runtime.messages();
        let [a, b] = two_rooms();
        let room = Exclusion::Room(a.room.clone());
        messages.ingest(vec![a, b], SystemTime::now()).unwrap();
        let host = host(database, messages.clone(), runtime);
        exchange(&host, &model, "저녁 어디서 먹어?", FROM_A, Some("저녁"));
        exchange(&host, &model, "회의는 언제야?", FROM_B, Some("회의"));
        let id = Uuid::random().unwrap();
        model.answers(Answer::Hang(begun.into()));
        thread::scope(|scope| {
            let held = scope.spawn(|| host.talk(id, "이어서 말해 줘", None));
            eventually(|| {
                let history = host.client.history("lina").unwrap();
                history.body.to_string().contains(begun.trim())
            });
            host.client.stop("lina", &message_id(id)).unwrap();
            held.join().unwrap();
        });
        messages.exclude(room).unwrap();
        host.say("그럼 이제는?");
        let asked = model.talk().pop().unwrap();
        assert_eq!(asked.contains(begun.trim()), stays, "{asked}");
    }
}

#[test]
fn a_message_of_a_reply_that_ended_before_it_was_told_ends_no_later_reply() {
    let (test, model) = (TestDb::new(), Model::start());
    let folder = tempfile::tempdir().unwrap();
    let database = test.open();
    let mail = Some("owner@example.org");
    let runtime = open_with(database.clone(), folder.path(), &model, mail, (1_000, None));
    let mut messages = runtime.messages();
    let [sent, _] = two_rooms();
    let uid = sent.uid();
    messages.ingest(vec![sent], SystemTime::now()).unwrap();
    let host = host(database, messages.clone(), runtime);
    let shows = |text: &str| {
        let history = host.client.history("lina").unwrap();
        history.body.to_string().contains(text)
    };
    model.needs("저녁", true, true);
    model.state().held = Some("mails");
    let id = Uuid::random().unwrap();
    thread::scope(|scope| {
        let held = scope.spawn(|| host.talk(id, "민아에게 메일 써 줘", None));
        eventually(|| model.asked("mails") == 1);
        host.client.stop("lina", &message_id(id)).unwrap();
        held.join().unwrap();
    });
    assert!(!conversation(folder.path()).contains("항구"));

    let id = Uuid::random().unwrap();
    model.answers(Answer::Hang("우산은 ".into()));
    thread::scope(|scope| {
        let held = scope.spawn(|| host.talk(id, "내일 비 와?", None));
        eventually(|| shows("우산은"));
        messages.withdraw(&uid).unwrap();
        // Longer than a reply takes to notice that it has to end.
        thread::sleep(std::time::Duration::from_millis(500));
        let goes_on = !held.is_finished() && model.state().left == 1;
        host.client.stop("lina", &message_id(id)).unwrap();
        held.join().unwrap();
        assert!(goes_on);
    });
}

#[test]
fn words_that_the_agent_used_before_it_read_the_room_are_no_quote_of_it() {
    const COMMAND: &str = "Run `cargo test --workspace --locked` from the root.";
    const AGAIN: &str = "As I said, `cargo test --workspace --locked` does it.";
    const QUOTE: &str = "Mina wrote that CI is green after the long night.";
    let (test, model) = (TestDb::new(), Model::start());
    let folder = tempfile::tempdir().unwrap();
    let database = test.open();
    let runtime = open(database.clone(), folder.path(), &model);
    let mut messages = runtime.messages();
    let body = "CI is green after the long night of cargo test --workspace --locked";
    let sent = message("team", 1, None, body);
    let room = Exclusion::Room(sent.room.clone());
    messages.ingest(vec![sent], SystemTime::now()).unwrap();
    let host = host(database, messages.clone(), runtime);
    exchange(&host, &model, "how do I test it?", COMMAND, None);
    exchange(&host, &model, "how is CI?", "Fine now.", Some("green"));
    exchange(&host, &model, "how did I test it?", AGAIN, None);
    exchange(&host, &model, "what was the news?", QUOTE, None);
    messages.exclude(room).unwrap();
    host.say("and now?");
    let asked = model.talk().pop().unwrap();
    for gone in ["Fine now.", QUOTE, "CI is green"] {
        assert!(!asked.contains(gone), "{gone}: {asked}");
    }
    for stays in [COMMAND, AGAIN] {
        assert!(asked.contains(stays), "{stays}: {asked}");
    }
}

#[test]
fn three_messages_and_a_correction_during_the_reply_get_one_answer() {
    let (test, model) = (TestDb::new(), Model::start());
    let folder = tempfile::tempdir().unwrap();
    let database = test.open();
    let runtime = open(database.clone(), folder.path(), &model);
    let first = host_that_waits(database.clone(), runtime);
    model.answers(Answer::Hang("A table for two on".into()));
    model.answers(Answer::Text("A table for three on Friday.".into()));
    let same = lina_api::json::Json::object([("same", true.into())]);
    model.state().forms.push(("about", same));
    let two = thread::scope(|scope| {
        let said = ["Book dinner.", "On Friday.", "For two."].map(|text| {
            let before = first.history().len();
            let talk = scope.spawn(|| first.say(text));
            eventually(|| first.history().len() == before + 1);
            talk
        });
        eventually(|| {
            let history = first.client.history("lina").unwrap();
            history.body.to_string().contains("for two on")
        });
        let fixed = first.say("No, for three.").1;
        assert_eq!(fixed.delivery.as_deref(), Some("steered"));
        let said = said.map(|talk| talk.join().unwrap());
        let answer = Some("A table for three on Friday.".to_owned());
        let answers = said.each_ref().map(|(_, talk)| talk.answer.clone());
        assert_eq!(answers, [answer, None, None]);
        said[2].0
    });
    assert_eq!(first.answers(), ["A table for three on Friday."]);
    // The broken request to the model ended, and the next one has every message and the reason.
    assert_eq!(model.state().left, 1);
    let talk = model.talk();
    assert_eq!(talk.len(), 2);
    assert!(talk[0].contains("Book dinner.\nOn Friday.\nFor two."));
    assert!(!talk[0].contains("does not count"));
    assert!(talk[1].contains("Book dinner.\nOn Friday.\nFor two.\nNo, for three."));
    assert!(talk[1].contains("the person added to it while you worked on it"));

    let history = first.history();
    drop(first);
    let runtime = open(database.clone(), folder.path(), &model);
    let next = host_that_waits(database.clone(), runtime);
    assert_eq!(next.history(), history);
    assert_eq!(model.talk().len(), 2, "nothing is asked again");

    // The reply had the message, so it goes too, also when the core did not run.
    drop(next);
    test.open().withdraw_request(two).unwrap();
    let runtime = open(database.clone(), folder.path(), &model);
    let last = host_that_waits(database, runtime);
    let shown = format!("{:?}", last.history());
    assert!(
        !shown.contains("For two") && !shown.contains("for three on"),
        "{shown}"
    );
    assert!(shown.contains("On Friday."), "{shown}");
}
