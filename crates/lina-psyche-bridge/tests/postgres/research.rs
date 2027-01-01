// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! Research by a worker of the conversation. The model and the web site are played by the test.

use std::fs;
use std::path::Path;
use std::sync::Arc;
use std::sync::mpsc::{Sender, channel};
use std::thread;
use std::time::{Duration, SystemTime};

use lina_api::backend::*;
use lina_api::json::Json;
use lina_psyche_bridge::{Database, PSYCHE_VERSION, PsycheRuntime};

use crate::common::{Host, eventually, message_id};
use crate::messages::message;
use crate::model::{Answer, Model, delegate, fetch};
use crate::runtime::{Lost, conversation, host, open};
use crate::site::{Page, Site};
use crate::support::TestDb;

const OPENS: &str = "https://museum.example/hours";

fn open_on(database: Arc<Database>, folder: &Path, model: &Model, site: &Site) -> PsycheRuntime {
    let runtime = open(database, folder, model);
    // After the check of the settings, which writes one that only greets.
    site.worker(&folder.join("psyche-worker"), PSYCHE_VERSION, None);
    runtime
}

fn shown(state: &str, verified: i64) -> (String, Json, Json) {
    (state.to_owned(), Json::Int(verified), Json::Int(1))
}

/// The address and the text of every page that the app can quote.
fn listed(host: &Host) -> Vec<(String, String)> {
    let answer = host.get("/api/lina/agents/lina/talk/sources");
    assert_eq!(answer.status, 200, "{}", answer.body);
    let text = |page: &Json, name| page.text_at(&[name]).unwrap().to_owned();
    let pages = answer.body.list().iter();
    pages
        .map(|page| (text(page, "origin"), text(page, "excerpt")))
        .collect()
}

struct Place {
    test: TestDb,
    model: Model,
    site: Site,
    folder: tempfile::TempDir,
}

impl Place {
    fn new() -> Self {
        Self {
            test: TestDb::new(),
            model: Model::start(),
            site: Site::start(),
            folder: tempfile::tempdir().unwrap(),
        }
    }

    fn host(&self) -> Host {
        let database = self.test.open();
        let runtime = open_on(
            database.clone(),
            self.folder.path(),
            &self.model,
            &self.site,
        );
        host(database, runtime.messages(), runtime)
    }
}

#[test]
fn research_names_the_pages_that_were_read_and_completes_its_goal() {
    let place = Place::new();
    let host = place.host();
    place.site.text("museum.example/hours", "Open from nine.");
    place.site.page("museum.example/news", Page::Status(403));
    // Not every site has https, and the record keeps the address that was really read.
    let opens = "http://museum.example/hours";
    let blocked = "https://museum.example/news";
    let pages = [blocked, opens, blocked];
    let (report, answer) = ("It opens at nine.", "The museum opens at nine.");
    place
        .model
        .researches("When does the museum open?", &pages, report, answer);
    let talk = host.say("when can I go to the museum?").1;
    let reply = talk.answer.unwrap();
    let (said, sources) = reply.split_once("\n\nPages read on ").unwrap();
    assert_eq!(said, answer);
    let list =
        format!(":\n- {opens}\n\nCould not be reached:\n- {blocked}: the server answered HTTP 403");
    assert!(sources.ends_with(&list), "{sources}");
    eventually(|| host.goal() == shown("done", 1));

    let asked = place.model.worker();
    assert!(asked[0].contains("When does the museum open?"));
    assert!(!asked[0].contains("when can I go"), "only the task");
    assert!(asked.last().unwrap().contains("Open from nine."));
    let state = place.model.state();
    let worker = state.calls.iter().find(|call| call.worker).unwrap();
    assert_eq!(worker.tools, ["web_fetch", "web_search"]);
    drop(state);

    // The app reads the same pages from the same record, also after a restart.
    let read = [(opens.to_owned(), "Open from nine.".to_owned())];
    assert_eq!(listed(&host), read);
    fs::write(place.folder.path().join("psyche/work/plan.txt"), "x").unwrap();
    drop(host);
    let host = place.host();
    assert_eq!(listed(&host), read);
    let files = host.get("/api/lina/agents/lina/talk/references").body;
    assert_eq!(files.to_string(), r#"{"files":[{"path":"plan.txt"}]}"#);
}

#[test]
fn a_report_without_a_page_that_was_read_never_completes_its_goal() {
    let place = Place::new();
    let host = place.host();
    let report = format!("I read {OPENS}. It opens at nine.");
    for (pages, missing) in [(&[][..], None), (&[OPENS][..], Some("HTTP 404"))] {
        place
            .model
            .researches("the opening hours", pages, &report, "It opens at nine.");
        let reply = host.say("when does it open?").1.answer.unwrap();
        assert!(reply.contains("No page was read, so no source confirms this."));
        assert!(!reply.contains("Pages read on"), "{reply}");
        assert_eq!(missing.is_some(), reply.contains("Could not be reached:"));
        assert!(missing.is_none_or(|why| reply.contains(why)), "{reply}");
        eventually(|| host.goal() == shown("stuck", 0));
    }
    assert!(listed(&host).is_empty(), "the report names one");
    assert_eq!(
        place.model.asked("judgment"),
        0,
        "there is nothing to judge"
    );
}

/// Asks for the proof of other results than those that the journal has.
struct Altered(PsycheRuntime, Sender<Vec<Evidence>>);

impl Accounts for Altered {
    fn controller(&self, _: &AccountId) -> Option<Controller> {
        None
    }
}

impl RuntimeBackend for Altered {
    fn start(&self) -> Result<(), Fault> {
        self.0.start()
    }

    fn search(&self, ask: &Ask, stop: &Stop) -> Result<Option<SearchQuery>, Fault> {
        self.0.search(ask, stop)
    }

    fn is_about(&self, _: &Ask, _: &str, _: &Stop) -> Result<bool, Fault> {
        unreachable!()
    }

    fn reply(&self, ask: &Ask, log: &ReplyLog<'_>, stop: &Stop) -> Result<Reply, Fault> {
        self.0.reply(ask, log, stop)
    }

    fn send(&self, _: &ApprovedSend) -> Result<String, Fault> {
        unreachable!()
    }

    fn find(&self, _: &ApprovedSend) -> Result<Finding, Fault> {
        unreachable!()
    }

    fn verify(&self, work: &Finished, stop: &Stop) -> Result<Evidence, Fault> {
        let changes: [fn(&mut Research); 5] = [
            |_| (),
            |research| research.sources.push("https://museum.example/news".into()),
            |research| research.sources.clear(),
            |research| research.workers.clear(),
            // One that never began takes nothing from the others.
            |research| research.workers.push("child-unknown".into()),
        ];
        let proofs = changes.iter().map(|change| {
            let mut work = work.clone();
            for result in &mut work.results {
                if let StepResult::Research(research) = result {
                    change(research);
                }
            }
            self.0.verify(&work, stop).unwrap()
        });
        self.1.send(proofs.collect()).unwrap();
        self.0.verify(work, stop)
    }

    fn judge(&self, _: &Finished, _: &Stop) -> Result<bool, Fault> {
        Ok(true)
    }
}

#[test]
fn a_source_counts_only_when_the_record_of_a_worker_has_it() {
    let place = Place::new();
    place.site.text("museum.example/hours", "Open from nine.");
    let database = place.test.open();
    let runtime = open_on(
        database.clone(),
        place.folder.path(),
        &place.model,
        &place.site,
    );
    let (sender, proofs) = channel();
    let messages = runtime.messages();
    let host = host(database, messages, Altered(runtime, sender));
    place
        .model
        .researches("the hours", &[OPENS], "At nine.", "At nine.");
    host.say("when does it open?");
    let proofs = proofs.recv_timeout(Duration::from_secs(20)).unwrap();
    let verified = Evidence::Verified(format!("web_fetch read {OPENS}"));
    assert_eq!(proofs[0], verified);
    assert_eq!(proofs[1..4], [const { Evidence::Missing }; 3]);
    assert_eq!(proofs[4], verified);
}

#[test]
fn only_a_read_only_worker_for_the_web_starts() {
    let place = Place::new();
    let host = place.host();
    let secret = place.folder.path().join("psyche/work/secret.txt");
    fs::write(&secret, "the hidden plan").unwrap();
    let args = |more: &str| {
        let text = format!(r#"{{"name":"reader","task":"read secret.txt"{more}}}"#);
        Json::parse(&text).unwrap()
    };
    let refused = [
        "",
        r#","mode":"read_only""#,
        r#","mode":"read_only","tools":[]"#,
        r#","mode":"read_only","tools":["read"]"#,
        r#","mode":"read_only","tools":["web_fetch","read"]"#,
        r#","mode":"edit","tools":["web_fetch"]"#,
        r#","tools":["web_fetch","web_search"]"#,
        r#","mode":"read_only","tools":["shell","write"]"#,
    ];
    for more in refused {
        let call = Answer::Tool("I try.".into(), "delegate", args(more));
        place.model.answers(call);
        let answer = host.say("read my file").1.answer;
        assert_eq!(answer.as_deref(), Some("Noted."), "{more}");
    }
    assert!(place.model.worker().is_empty(), "no worker began");

    // The conversation has no hands of its own.
    place.site.text("museum.example/hours", "Open from nine.");
    place.model.answers(fetch(OPENS));
    host.say("look yourself");
    assert!(place.site.visits().asked.is_empty());

    // Nor does a worker get what it was not given.
    let read = Json::object([("path", "secret.txt".into())]);
    {
        let mut state = place.model.state();
        state.answers.push_back(delegate("the hours"));
        let call = Answer::Tool("I read it.".into(), "read", read);
        state.worker.push_back(call);
    }
    let reply = host.say("and now?").1.answer.unwrap();
    assert!(reply.contains("No page was read"), "{reply}");
    let seen = [place.model.worker(), place.model.talk()].concat();
    assert!(!seen.iter().any(|text| text.contains("the hidden plan")));
    eventually(|| host.goal() == shown("stuck", 0));
}

#[test]
fn a_stop_ends_the_worker_and_shows_nothing_of_it() {
    let place = Place::new();
    let host = place.host();
    place.site.page("museum.example/hours", Page::Hang);
    place
        .model
        .researches("the hours", &[OPENS], "never", "never");
    let id = Uuid::random().unwrap();
    thread::scope(|scope| {
        let held = scope.spawn(|| host.talk(id, "when does it open?", None));
        eventually(|| !place.site.visits().asked.is_empty());
        host.client.stop("lina", &message_id(id)).unwrap();
        let left = || place.site.visits().left == 1;
        eventually(left);
        held.join().unwrap();
    });
    assert_eq!(host.state("when does it open?"), "interrupted");
    assert_eq!(host.answers(), ["Let me look."]);
    place.model.state().answers.clear();
    place.model.state().worker.clear();
    let next = host.say("never mind").1.answer;
    assert_eq!(next.as_deref(), Some("Noted."), "the conversation goes on");
    assert_eq!(place.model.worker().len(), 1, "the worker does not");
}

#[test]
fn research_that_was_stopped_can_be_asked_for_again_also_after_a_withdrawal() {
    let place = Place::new();
    let host = place.host();
    place.site.text("museum.example/hours", "Open from nine.");
    let slow = "https://museum.example/slow";
    place.site.page("museum.example/slow", Page::Hang);
    let id = Uuid::random().unwrap();
    place.model.researches("the hours", &[slow], "", "");
    thread::scope(|scope| {
        let held = scope.spawn(|| host.talk(id, "when does it open?", None));
        eventually(|| !place.site.visits().asked.is_empty());
        host.client.stop("lina", &message_id(id)).unwrap();
        held.join().unwrap();
    });
    place.model.state().answers.clear();
    place.model.state().worker.clear();
    // The same task again, and then another one that a withdrawn task could have been. It needs
    // another page, because Psyche hides every copy of what was withdrawn.
    let prices = "https://museum.example/prices";
    place.site.text("museum.example/prices", "Ten euros.");
    for (task, page, withdraw) in [("the hours", OPENS, false), ("the prices", prices, true)] {
        if withdraw {
            host.server.withdraw(id).unwrap();
        }
        place
            .model
            .researches(task, &[page], &format!("I know {task}."), "It is known.");
        let reply = host.say(task).1.answer.unwrap();
        assert!(reply.ends_with(&format!("\n- {page}")), "{task}: {reply}");
        eventually(|| host.goal() == shown("done", 1));
    }
}

#[test]
fn a_worker_that_broke_off_is_named_and_the_others_still_count() {
    let place = Place::new();
    let host = place.host();
    place.site.text("museum.example/hours", "Open from nine.");
    place.site.text("museum.example/about", "A museum.");
    {
        let mut state = place.model.state();
        let page = "https://museum.example/prices";
        state
            .answers
            .extend([delegate("the hours"), delegate("the prices")]);
        state.answers.push_back(Answer::Text("At nine.".into()));
        state
            .worker
            .extend([fetch(OPENS), Answer::Text("At nine.".into())]);
        // It reads a page too, but never comes to an end by itself and uses up its turns.
        state
            .worker
            .push_back(fetch("https://museum.example/about"));
        state.worker.extend((0..40).map(|_| fetch(page)));
    }
    let reply = host.say("when is it open, and for how much?").1.answer;
    let reply = reply.unwrap();
    let read = format!("\n- {OPENS}\n- https://museum.example/about\n");
    assert!(reply.contains(&read), "{reply}");
    for missing in [
        "- https://museum.example/prices: the server answered HTTP 404",
        "- a part of the research: the worker broke off",
    ] {
        assert_eq!(reply.matches(missing).count(), 1, "{reply}");
    }
    assert!(reply.starts_with("At nine.\n\n"), "{reply}");
    eventually(|| host.goal() == shown("done", 1));
    judged_with_its_gap(&place);
}

/// Whoever judges the result is told what is missing from it.
fn judged_with_its_gap(place: &Place) {
    let state = place.model.state();
    let mut calls = state.calls.iter();
    let judged = calls.find(|call| call.form.as_deref() == Some("judgment"));
    let asked = &judged.unwrap().messages;
    for gap in ["https://museum.example/prices: the server", "broke off"] {
        assert!(asked.contains(gap), "{asked}");
    }
}

#[test]
fn a_worker_that_reads_no_page_takes_nothing_from_the_others() {
    let place = Place::new();
    let host = place.host();
    place.site.text("museum.example/hours", "Open from nine.");
    let down = "https://shop.example/prices";
    place.site.page("shop.example/prices", Page::Status(503));
    {
        let mut state = place.model.state();
        let answers = [delegate("the prices"), delegate("the hours")];
        state.answers.extend(answers);
        state.answers.push_back(Answer::Text("At nine.".into()));
        state
            .worker
            .extend([fetch(down), Answer::Text("I found nothing.".into())]);
        state
            .worker
            .extend([fetch(OPENS), Answer::Text("At nine.".into())]);
    }
    let talk = host.say("when is it open, and for how much?").1;
    let reply = talk.answer.unwrap();
    assert!(reply.starts_with("At nine.\n\nPages read on "), "{reply}");
    let list =
        format!(":\n- {OPENS}\n\nCould not be reached:\n- {down}: the server answered HTTP 503");
    assert!(reply.ends_with(&list), "{reply}");
    eventually(|| host.goal() == shown("done", 1));
}

#[test]
fn a_worker_with_another_name_and_role_does_its_research() {
    let place = Place::new();
    let host = place.host();
    place.site.text("museum.example/hours", "Open from nine.");
    let args = r#"{"name":"조사원 hours","role":"museum expert","task":"the hours","mode":"read_only","tools":["web_fetch"]}"#;
    {
        let mut state = place.model.state();
        let args = Json::parse(args).unwrap();
        let call = Answer::Tool("Let me look.".into(), "delegate", args);
        state
            .answers
            .extend([call, Answer::Text("At nine.".into())]);
        state
            .worker
            .extend([fetch(OPENS), Answer::Text("At nine.".into())]);
    }
    let reply = host.say("when does it open?").1.answer.unwrap();
    assert!(reply.ends_with(&format!("- {OPENS}")), "{reply}");
    eventually(|| host.goal() == shown("done", 1));
}

#[test]
fn a_judgment_that_is_made_again_sees_nothing_that_was_withdrawn() {
    // The model never answers and the core starts again, or it is busy and gets asked again.
    for busy in [false, true] {
        let place = Place::new();
        let database = place.test.open();
        let folder = place.folder.path();
        let runtime = open_on(database.clone(), folder, &place.model, &place.site);
        let mut messages = runtime.messages();
        let room = message("family", 1, None, "a violet marigold");
        let uid = room.uid().clone();
        messages.ingest(vec![room], SystemTime::now()).unwrap();
        let mut host = host(database, runtime.messages(), runtime);
        place.site.text("museum.example/hours", "Open from nine.");
        place.model.searches("marigold");
        {
            let mut state = place.model.state();
            let first = Some("judgment");
            (state.busy, state.held) = if busy { (first, None) } else { (None, first) };
        }
        place
            .model
            .researches("violet shows", &[OPENS], "Violet.", "Yes.");
        host.say("is there a show like what Mina wrote?");
        eventually(|| place.model.asked("judgment") == 1);
        messages.withdraw(&uid).unwrap();
        drop(messages);
        if !busy {
            drop(host);
            host = place.host();
        }
        eventually(|| host.goal() == shown("stuck", 1));
        assert_eq!(place.model.asked("judgment"), 1);
        assert!(listed(&host).is_empty(), "its record went too");
    }
}

#[test]
fn a_repeated_task_that_broke_off_is_still_named() {
    let place = Place::new();
    let host = place.host();
    place.site.text("museum.example/hours", "Open from nine.");
    {
        let mut state = place.model.state();
        state.answers.extend([delegate("look"), delegate("look")]);
        state.worker.push_back(fetch(OPENS));
        state.worker.push_back(Answer::Text("At nine.".into()));
        let page = "https://museum.example/prices";
        state.worker.extend((0..40).map(|_| fetch(page)));
    }
    let reply = host.say("when is it open?").1.answer.unwrap();
    let missing = "- https://museum.example/prices: the server answered HTTP 404";
    assert!(reply.contains(missing), "{reply}");
    eventually(|| host.goal() == shown("done", 1));
    judged_with_its_gap(&place);
}

#[test]
fn a_withdrawn_message_takes_what_its_worker_found_with_it() {
    let place = Place::new();
    let first = place.host();
    place
        .site
        .text("museum.example/hours", "The ultraviolet room.");
    let page = [OPENS];
    place
        .model
        .researches("a marigold", &page, "It is indigo.", "The room is crimson.");
    let (request, _) = first.say("guess my secret");
    eventually(|| first.goal() == shown("done", 1));
    let words = ["ultraviolet", "marigold", "indigo", "crimson"];
    let left = conversation(place.folder.path());
    assert!(words.iter().all(|word| left.contains(word)), "{left}");
    first.server.withdraw(request).unwrap();
    let left = conversation(place.folder.path());
    assert!(!words.iter().any(|word| left.contains(word)), "{left}");
    first.say("hello");
    let asked = place.model.talk().pop().unwrap();
    assert!(!words.iter().any(|word| asked.contains(word)), "{asked}");

    // Also when it was withdrawn while the core did not run.
    place
        .model
        .researches("a marigold", &page, "It is indigo.", "The room is crimson.");
    let (request, _) = first.say("guess again");
    drop(first);
    place.test.open().withdraw_request(request).unwrap();
    let next = place.host();
    let left = conversation(place.folder.path());
    assert!(!words.iter().any(|word| left.contains(word)), "{left}");
    assert_eq!(next.say("hello").1.answer.as_deref(), Some("Noted."));
}

#[test]
fn research_that_the_journal_missed_is_taken_over_with_its_sources() {
    let place = Place::new();
    place.site.text("museum.example/hours", "Open from nine.");
    place
        .model
        .researches("the hours", &[OPENS], "At nine.", "It opens at nine.");
    {
        let (database, cutter) = place.test.open_through_cutter();
        let runtime = open_on(
            database.clone(),
            place.folder.path(),
            &place.model,
            &place.site,
        );
        let messages = runtime.messages();
        let first = host(database, messages, Lost(runtime, cutter));
        assert_eq!(first.say("when does it open?").1.answer, None);
    }
    let next = place.host();
    let answers = next.answers();
    assert!(answers[0].starts_with("It opens at nine.\n\nPages read on "));
    assert!(answers[0].ends_with(&format!("- {OPENS}")), "{answers:?}");
    eventually(|| next.goal() == shown("done", 1));
    assert_eq!(place.model.worker().len(), 2, "nothing was read again");
}
