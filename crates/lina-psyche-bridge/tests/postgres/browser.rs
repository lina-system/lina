// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! The conversation with Theia's browser. The model and the site are played by the test, and the
//! browser is a real Chromium. Name one in `LINA_TEST_BROWSER`, or the tests take the one that LINA
//! would find. On a computer without any, they say so and try nothing. In CI on Linux it has to be there.

use std::env;
use std::os::unix::fs::symlink;
use std::path::PathBuf;
use std::process::Command;
use std::thread;

use lina_api::backend::Uuid;
use lina_api::json::Json;
use lina_psyche_bridge::BrowserSettings;
use psyche_system::theia::surface_browser::chromium;

use crate::common::{Host, eventually, message_id};
use crate::model::{Answer, Call, Model};
use crate::runtime::{host, open_browsing};
use crate::site::{Page, Site};
use crate::support::TestDb;

const ORDER: &str = r#"<!doctype html><title>Order</title><h1>Order a cake</h1>
<input aria-label="City" value="Seoul">
<select aria-label="Size"><option>Small</option><option>Large</option></select>
<button>Send</button><p id="said">Nothing yet</p><a href="/help" target="_blank">Help</a>
<script>document.querySelector("button").onclick = async () => {
  const order = document.querySelector("input").value + "-" + document.querySelector("select").value;
  await fetch("/sent?order=" + order);
  said.textContent = "We got " + order;
}</script>"#;

fn program() -> Option<PathBuf> {
    let named = env::var_os("LINA_TEST_BROWSER").map(PathBuf::from);
    let found = named.or_else(chromium);
    let must = env::var_os("CI").is_some() && cfg!(target_os = "linux");
    assert!(found.is_some() || !must, "CI has no Chromium");
    if found.is_none() {
        eprintln!("no Chromium here, so nothing was tried");
    }
    found
}

struct Place {
    test: TestDb,
    model: Model,
    site: Site,
    folder: tempfile::TempDir,
    /// Stands in the command line of the browser, which finds the processes of this test.
    mark: String,
}

impl Place {
    fn new() -> Self {
        Self {
            test: TestDb::new(),
            model: Model::start(),
            site: Site::start(),
            folder: tempfile::tempdir().unwrap(),
            mark: format!("lina-test-{}", Uuid::random().unwrap()),
        }
    }

    fn host(&self, program: PathBuf) -> Host {
        let browser = BrowserSettings {
            program: Some(program),
            // The pages are our own, and some systems refuse the sandbox to an unpacked browser.
            args: vec!["--no-sandbox".into(), format!("--{}", self.mark)],
        };
        let database = self.test.open();
        let runtime = open_browsing(database.clone(), self.folder.path(), &self.model, browser);
        host(database, runtime.messages(), runtime)
    }

    fn is_running(&self) -> bool {
        let found = Command::new("pgrep").args(["-f", &self.mark]).output();
        !found.unwrap().stdout.is_empty()
    }

    fn calls(&self, args: String) {
        self.model.answers(browser(&args));
    }

    /// The next call is made from what the last look showed.
    fn sees(&self, args: impl FnOnce(&Look) -> String + Send + 'static) {
        let decide = |call: &Call| browser(&args(&Look::last(call)));
        self.model.answers(Answer::Seen(Box::new(decide)));
    }
}

fn browser(args: &str) -> Answer {
    let args = Json::parse(args).unwrap_or_else(|| panic!("{args}"));
    Answer::Tool("".into(), "browser", args)
}

/// The latest result of the tool that the model was given.
struct Look(String);

impl Look {
    fn last(call: &Call) -> Self {
        Self(call.messages.rsplit("tool:\n").next().unwrap().to_owned())
    }

    fn json(&self) -> Json {
        let from = self.0.find('{').unwrap_or_else(|| panic!("{}", self.0));
        let to = self.0.rfind('}').unwrap();
        Json::parse(&self.0[from..=to]).unwrap_or_else(|| panic!("{}", self.0))
    }

    fn id(&self, role: &str, name: &str) -> String {
        let look = self.json();
        let elements = look.get("elements").unwrap().list().iter();
        let mut found = elements.filter(|one| {
            one.text_at(&["role"]) == Some(role) && one.text_at(&["name"]) == Some(name)
        });
        let element = found.next().unwrap_or_else(|| panic!("no {name}: {look}"));
        element.text_at(&["id"]).unwrap().to_owned()
    }

    fn click(&self, role: &str, name: &str) -> String {
        let id = self.id(role, name);
        format!(r#"{{"do":"act","act":{{"act":"click","at":{{"element":"{id}"}}}}}}"#)
    }
}

fn open(address: &str) -> String {
    format!(r#"{{"do":"open","address":"{address}"}}"#)
}

const LOOK: &str = r#"{"do":"look"}"#;

#[test]
fn the_agent_fills_in_a_form_and_follows_a_new_tab() {
    let Some(program) = program() else {
        return;
    };
    let place = Place::new();
    place.site.text("order", ORDER);
    place.site.text("sent", "{}");
    place
        .site
        .text("help", "<title>Help</title><p>Call us before noon.</p>");
    let host = place.host(program);
    place.calls(open(&format!("{}/order", place.site.url)));
    place.calls(LOOK.into());
    place.sees(|look| {
        assert!(look.0.contains("Nothing yet"), "{}", look.0);
        let id = look.id("textbox", "City");
        format!(
            r#"{{"do":"act","act":{{"act":"type","text":"Busan","into":"{id}","replace":true}}}}"#
        )
    });
    place.calls(LOOK.into());
    place.sees(|look| {
        let id = look.id("combobox", "Size");
        format!(r#"{{"do":"act","act":{{"act":"choose","from":"{id}","option":"Large"}}}}"#)
    });
    place.calls(r#"{"do":"look","picture":"view"}"#.into());
    place.sees(|look| look.click("button", "Send"));
    place.calls(r#"{"do":"wait","until":{"text":"We got Busan-Large"}}"#.into());
    place.calls(LOOK.into());
    place.model.answers(Answer::Text("It is ordered.".into()));
    let said = host.say("order a large cake to Busan").1;
    assert!(said.answer.unwrap().ends_with("It is ordered."));
    let asked = place.site.visits().asked.clone();
    assert!(
        asked.contains(&"/sent?order=Busan-Large".into()),
        "{asked:?}"
    );
    let seen = place.model.talk().pop().unwrap();
    assert!(seen.contains(r#""text":"Order a cake"#), "{seen}");
    assert!(place.is_running());

    // The tab is still there for the next message.
    place.calls(LOOK.into());
    place.sees(|look| look.click("link", "Help"));
    // The tab opens a moment after the click.
    let visits = place.site.clone();
    let tabs = move |_: &Call| {
        eventually(|| visits.visits().asked.contains(&"/help".into()));
        browser(r#"{"do":"tabs"}"#)
    };
    place.model.answers(Answer::Seen(Box::new(tabs)));
    place.sees(|look| {
        let tabs = look.json();
        let tabs = tabs.get("tabs").unwrap().list();
        assert_eq!(tabs.len(), 2, "{}", look.0);
        let is_new = |tab: &&Json| !tab.text_at(&["address"]).unwrap().ends_with("/order");
        let new = tabs.iter().find(is_new).unwrap();
        let tab = new.text_at(&["tab"]).unwrap();
        format!(r#"{{"do":"wait","tab":"{tab}","until":{{"text":"Call us"}}}}"#)
    });
    place.calls(LOOK.into());
    place.calls(r#"{"do":"close"}"#.into());
    place.calls(r#"{"do":"close"}"#.into());
    place.model.answers(Answer::Text("Before noon.".into()));
    let said = host.say("when can I call them?").1;
    assert!(said.answer.unwrap().ends_with("Before noon."));
    let seen = place.model.talk().pop().unwrap();
    assert!(seen.contains("Call us before noon."), "{seen}");
    eventually(|| !place.is_running());

    // It starts again, and ends with the core.
    place.calls(open(&format!("{}/help", place.site.url)));
    host.say("open it again");
    assert!(place.is_running());
    drop(host);
    assert!(!place.is_running());
}

#[test]
fn without_a_browser_only_its_calls_fail_until_one_is_installed() {
    let place = Place::new();
    place
        .site
        .text("help", "<title>Help</title><p>Call us before noon.</p>");
    let missing = place.folder.path().join("chromium");
    let host = place.host(missing.clone());
    assert_eq!(host.say("hello").1.answer.as_deref(), Some("Noted."));
    let address = format!("{}/help", place.site.url);
    place.calls(open(&address));
    place.calls(LOOK.into());
    place
        .model
        .answers(Answer::Text("I have no browser.".into()));
    let said = host.say("open the help").1;
    assert!(said.answer.unwrap().ends_with("I have no browser."));
    let told = place.model.talk().pop().unwrap();
    for part in [
        "npx playwright install chromium",
        "[browser]",
        "Open one first",
    ] {
        assert!(told.contains(part), "{told}");
    }
    assert!(place.site.visits().asked.is_empty());
    let Some(program) = program() else {
        return;
    };
    symlink(program, missing).unwrap();
    place.calls(open(&address));
    place.calls(LOOK.into());
    host.say("I installed one");
    let seen = place.model.talk().pop().unwrap();
    assert!(seen.contains("Call us before noon."), "{seen}");
}

#[test]
fn a_stop_ends_the_wait_for_a_page_and_the_page_can_be_opened_again() {
    let Some(program) = program() else {
        return;
    };
    let place = Place::new();
    let host = place.host(program);
    place.site.page("help", Page::Hang);
    let address = format!("{}/help", place.site.url);
    place.calls(open(&address));
    let id = Uuid::random().unwrap();
    thread::scope(|scope| {
        let held = scope.spawn(|| host.talk(id, "open the help", None));
        eventually(|| !place.site.visits().asked.is_empty());
        host.client.stop("lina", &message_id(id)).unwrap();
        held.join().unwrap();
    });
    assert_eq!(host.state("open the help"), "interrupted");
    eventually(|| place.site.visits().left == 1 && !place.is_running());
    place
        .site
        .text("help", "<title>Help</title><p>Call us before noon.</p>");
    place.calls(open(&address));
    place.calls(LOOK.into());
    host.say("try again");
    let seen = place.model.talk().pop().unwrap();
    assert!(seen.contains("Call us before noon."), "{seen}");
}

#[test]
fn the_browser_ends_when_its_last_tab_closes_itself() {
    let Some(program) = program() else {
        return;
    };
    let place = Place::new();
    place.site.text(
        "order",
        r#"<title>Order</title><button onclick="window.open('/help')">Pay</button>"#,
    );
    place.site.text(
        "help",
        r#"<title>Paid</title><button onclick="window.close()">Done</button>"#,
    );
    let host = place.host(program);
    place.calls(open(&format!("{}/order", place.site.url)));
    place.calls(LOOK.into());
    place.sees(|look| look.click("button", "Pay"));
    let visits = place.site.clone();
    let close = move |_: &Call| {
        eventually(|| visits.visits().asked.contains(&"/help".into()));
        browser(r#"{"do":"close"}"#)
    };
    place.model.answers(Answer::Seen(Box::new(close)));
    place.sees(|look| {
        let closed = look.json();
        let tabs = closed.get("tabs").unwrap().list();
        assert_eq!(tabs.len(), 1, "{}", look.0);
        let tab = tabs[0].text_at(&["tab"]).unwrap();
        format!(r#"{{"do":"wait","tab":"{tab}","until":{{"text":"Done"}}}}"#)
    });
    place.calls(LOOK.into());
    place.model.answers(Answer::Text("Shall I finish?".into()));
    host.say("pay for it");
    // A tab that is open and only waits for the person stays.
    thread::sleep(std::time::Duration::from_secs(5));
    assert!(place.is_running());

    place.calls(LOOK.into());
    place.sees(|look| look.click("button", "Done"));
    host.say("yes");
    // Nobody calls the tool again.
    eventually(|| !place.is_running());
}
