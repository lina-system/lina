// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! What LINA 0.0.1 promises on one computer, in five scenes. The owner writes and presses buttons
//! in Telegram. `lina-core`, `lina-telegram`, `psyche-worker` and PostgreSQL are the real programs.
//! The test plays Telegram, the model, the mail provider and the web.
//!
//! The real worker reads a site on this computer as the owner can. Where a scene needs a page with
//! another name, the worker of the test reads it and leaves everything else to the real one.

use std::fs;
use std::io::Write;
use std::process::{Command, Stdio};

use lina_psyche_bridge::PSYCHE_VERSION;

use super::common::{BOT_TOKEN, OWNER, Telegram, buttons, int, program, wait};
use super::mail_server::After;
use super::model::{Answer, delegate, fetch};
use super::site::{Page, Site};
use super::*;

const HOURS: &str = "https://museum.example/hours";

struct Scene {
    home: Home,
    telegram: Telegram,
}

impl Scene {
    /// `more` are further sections of the settings.
    fn new(more: impl FnOnce(&Home) -> String) -> Self {
        let home = Home::new();
        let telegram = Telegram::start();
        home.private("bot", BOT_TOKEN);
        let real = program("psyche-worker");
        let worker = home.folder.join("psyche-worker");
        let copied = Command::new("/bin/cp").arg(real).arg(worker).status();
        assert!(copied.unwrap().success());
        let more = more(&home);
        home.configure(&format!(
            "[telegram]\nbot_token_file = bot\nowner = {OWNER}\noffset_file = data/telegram.offset\n\
             program = {}\nlanguage = en\nbot_api = {}\n{more}",
            program("lina-telegram").display(),
            telegram.address,
        ));
        Self { home, telegram }
    }

    /// Writes to LINA in Telegram and waits for this answer.
    fn asks(&self, id: i64, text: &str, answer: &str) -> String {
        self.telegram.says(id, text);
        let (shown, _) = self.telegram.shown(answer);
        shown.text_at(&["text"]).unwrap().to_owned()
    }

    fn answers(&self, text: &str) {
        self.home.model.answers(Answer::Text(text.into()));
    }

    fn model_is_asked(&self, times: usize) {
        let talk = || self.home.model.talk().len();
        wait("the model to be asked", || talk() == times);
    }
}

impl Home {
    /// Makes the records of the conversation this many days older, while no core runs. Returns the
    /// day that they are from now, as this computer has it. A memory names the day of the person.
    fn age(&self, days: u64) -> String {
        const AT: &str = r#"\"at\":"#;
        const SUM: &str = r#","sha256":""#;
        let mut first = u64::MAX;
        for owner in fs::read_dir(self.folder.join("data/psyche/sessions")).unwrap() {
            for file in fs::read_dir(owner.unwrap().path()).unwrap().flatten() {
                let Ok(text) = fs::read_to_string(file.path()) else {
                    continue;
                };
                let mut aged = String::new();
                for line in text.lines() {
                    let Some((payload, _)) = line.rsplit_once(SUM) else {
                        aged.push_str(&format!("{line}\n"));
                        continue;
                    };
                    let mut parts = payload.split(AT);
                    let mut payload = parts.next().unwrap().to_owned();
                    for part in parts {
                        let end = part.find(|c: char| !c.is_ascii_digit()).unwrap();
                        let at = part[..end].parse::<u64>().unwrap() - days * 86_400_000;
                        first = first.min(at);
                        payload.push_str(&format!("{AT}{at}{}", &part[end..]));
                    }
                    let sum = sha256(&format!("{payload}}}"));
                    aged.push_str(&format!("{payload}{SUM}{sum}\"}}\n"));
                }
                fs::write(file.path(), aged).unwrap();
            }
        }
        let first = (first / 1000).to_string();
        // BSD and GNU name the option differently.
        let day = ["-r", "-d"].iter().find_map(|option| {
            let time = first.clone();
            let time = if *option == "-d" {
                format!("@{time}")
            } else {
                time
            };
            let date = Command::new("date").args([*option, &time, "+%F"]).output();
            date.ok().filter(|date| date.status.success())
        });
        String::from_utf8(day.unwrap().stdout)
            .unwrap()
            .trim()
            .into()
    }
}

pub fn sha256(text: &str) -> String {
    let mut sum = Command::new("shasum")
        .args(["-a", "256"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    sum.stdin
        .take()
        .unwrap()
        .write_all(text.as_bytes())
        .unwrap();
    let sum = String::from_utf8(sum.wait_with_output().unwrap().stdout).unwrap();
    sum[..64].into()
}

impl Core {
    /// The latest goal: its state, and how many of its steps are verified and planned.
    fn goal(&self) -> Option<(String, i64, i64)> {
        let items = self.client.items("kind=goal").unwrap().body;
        let goal = items.get("items").unwrap().list().first()?;
        let count = |name| int(goal.get("goal")?.get(name));
        let state = goal.text_at(&["state"])?.to_owned();
        Some((state, count("tasks_verified")?, count("tasks_planned")?))
    }

    fn reaches(&self, state: &str, verified: i64) {
        let wanted = Some((state.to_owned(), verified, 1));
        wait("the goal", || self.goal() == wanted);
    }
}

#[test]
fn scene_1_a_core_killed_in_the_middle_of_an_answer_goes_on_without_doubles() {
    let scene = Scene::new(|_| String::new());
    let core = scene.home.up();
    scene.answers("A table for two.");
    scene.asks(1, "dinner for two", "A table for two.");
    let hang = Answer::Hang("I will look ".into());
    scene.home.model.answers(hang);
    scene.telegram.says(2, "and the wine?");
    scene.telegram.passes(2);
    scene.model_is_asked(2);
    core.kill();

    let core = scene.home.up();
    assert_eq!(core.turns().len(), 2);
    assert_eq!(
        scene.home.model.talk().len(),
        2,
        "nothing resumes by itself"
    );
    scene.answers("Red.");
    scene.asks(3, "which colour?", "Red.");
    let asked = scene.home.model.talk().pop().unwrap();
    for once in ["dinner for two", "A table for two.", "and the wine?"] {
        assert_eq!(asked.matches(once).count(), 1, "{once}: {asked}");
    }
    let turns = core.turns();
    let asked: Vec<_> = turns
        .iter()
        .map(|(question, _)| question.as_str())
        .collect();
    assert_eq!(asked, ["dinner for two", "and the wine?", "which colour?"]);
    assert_eq!((&*turns[0].1, &*turns[2].1), ("A table for two.", "Red."));
    for answer in ["A table for two.", "Red."] {
        assert_eq!(scene.telegram.shown(answer).1, 1, "{answer} came twice");
    }
    core.terminate();
}

#[test]
fn scene_2_a_restarted_core_remembers_what_it_was_told_before() {
    let scene = Scene::new(|_| String::new());
    let model = &scene.home.model;
    let core = scene.home.up();
    model.state().held = Some("moirai_draw");
    scene.answers("How nice.");
    scene.asks(1, "My sister Mina lives in Busan.", "How nice.");
    wait("the memory", || model.asked("moirai_draw") > 0);
    core.terminate();
    // Nothing was remembered yet, so the next core reads it from the records of three days ago.
    assert_eq!(model.asked("moirai_verify"), 0);
    let told_on = scene.home.age(3);

    let core = scene.home.up();
    scene.answers("You are welcome.");
    scene.asks(2, "Thank you.", "You are welcome.");
    wait("the memory", || model.asked("moirai_verify") > 0);
    core.terminate();

    let core = scene.home.up();
    scene.answers("In Busan.");
    scene.asks(3, "Where does Mina live?", "In Busan.");
    let asked = model.talk().pop().unwrap();
    let mut memories = asked
        .lines()
        .filter(|line| line.contains(r#""kind":"moirai""#));
    let memory = memories.next().unwrap_or_else(|| panic!("none in {asked}"));
    assert!(memory.contains("lives in Busan"), "{memory}");
    assert!(memory.contains(&told_on), "not {told_on}: {memory}");
    core.terminate();
}

#[test]
fn scene_3_messages_of_a_plugin_answer_questions_until_their_room_is_excluded() {
    let scene = Scene::new(Home::collected);
    let model = &scene.home.model;
    let core = scene.home.up();
    core.finds("harbour");
    let found = scene.asks(1, "/search dinner", "dinner at the old harbour");
    assert!(found.contains("dinner on Friday"), "{found}");
    model.searches("dinner");
    scene.answers("Mina plans two dinners.");
    scene.asks(2, "What does Mina plan?", "Mina plans two dinners.");
    assert!(model.talk().pop().unwrap().contains("old harbour"));

    scene.asks(3, "/rooms family", "1. family");
    scene.asks(4, "/exclude 1", "Excluded: family");
    assert!(!scene.home.conversation().contains("old harbour"));
    model.searches("dinner");
    scene.answers("Only the one on Friday.");
    scene.asks(5, "And now?", "Only the one on Friday.");
    let asked = model.talk().pop().unwrap();
    assert!(!asked.contains("old harbour"), "{asked}");
    assert!(asked.contains("dinner on Friday"), "{asked}");
    let shown = scene.telegram.seen().shown.len();
    scene.telegram.says(6, "/search dinner");
    wait("the second search", || {
        scene.telegram.seen().shown.len() > shown
    });
    let last = scene.telegram.seen().shown.last().unwrap().to_string();
    assert!(!last.contains("harbour"), "{last}");
    assert!(last.contains("dinner on Friday"), "{last}");
    core.terminate();
}

#[test]
fn scene_4_a_worker_researches_the_web_and_nothing_else() {
    let site = Site::start();
    let scene = Scene::new(|_| String::new());
    let model = &scene.home.model;
    let worker = scene.home.folder.join("psyche-worker");
    let real = program("psyche-worker");
    site.worker(&worker, PSYCHE_VERSION, Some(&real));
    // The real worker asks this service, which the owner of the computer names.
    let results =
        format!(r#"{{"results":[{{"title":"Hours","url":"{HOURS}","content":"When"}}]}}"#);
    site.text("search", &results);
    site.text("museum.example/hours", "The museum opens at nine.");
    let search = format!("{}/search", site.url);
    let core = scene.home.up_with("PSYCHE_WEB_SEARCH_URL", &search);

    // One worker searches, reads and reports. The goal counts with the page it read.
    {
        let mut state = model.state();
        let query = Json::object([("query", "museum hours".into())]);
        let search = Answer::Tool("I search.".into(), "web_search", query);
        state
            .answers
            .push_back(delegate("When does the museum open?"));
        state.answers.push_back(Answer::Text("At nine.".into()));
        state.worker.extend([search, fetch(HOURS)]);
        state
            .worker
            .push_back(Answer::Text("It opens at nine.".into()));
    }
    let reply = scene.asks(1, "When can I go to the museum?", "At nine.");
    assert!(reply.contains("Pages read on "), "{reply}");
    assert!(reply.ends_with(&format!("\n- {HOURS}")), "{reply}");
    core.reaches("done", 1);
    let asked = model.worker();
    assert_eq!(asked.len(), 3);
    assert!(asked[1].contains(HOURS), "the search was answered");
    assert!(asked[2].contains("The museum opens at nine."));
    let visits = site.visits().asked.clone();
    assert_eq!(visits.len(), 2, "{visits:?}");
    assert!(visits[0].contains("q=museum%20hours"), "{visits:?}");

    // A report that names a page which nobody read proves nothing.
    model.researches("The prices?", &[], &format!("Ten, says {HOURS}."), "Ten.");
    let reply = scene.asks(2, "What does it cost?", "Ten.");
    assert!(reply.contains("No page was read, so no source confirms this."));
    core.reaches("stuck", 0);

    // Files of the owner are out of reach, also for a worker that would only read them.
    let secret = scene.home.folder.join("data/psyche/work/secret.txt");
    fs::write(&secret, "the hidden plan").unwrap();
    let read = |path: &str| {
        core.client
            .call("GET", path, None)
            .unwrap()
            .body
            .to_string()
    };
    let pages = read("/api/lina/agents/lina/talk/sources");
    assert!(pages.contains(HOURS) && pages.contains("The museum opens at nine."));
    let files = read("/api/lina/agents/lina/talk/references");
    assert!(files.contains(r#""secret.txt""#), "{files}");
    let args = r#"{"name":"reader","task":"read secret.txt","mode":"read_only","tools":["read"]}"#;
    let read = Answer::Tool("I try.".into(), "delegate", Json::parse(args).unwrap());
    model.answers(read);
    scene.answers("I cannot read files.");
    let workers = model.worker().len();
    scene.asks(3, "What is in secret.txt?", "I cannot read files.");
    assert_eq!(model.worker().len(), workers, "no worker began");
    assert!(!model.talk().pop().unwrap().contains("the hidden plan"));

    // A stop ends the worker too, while its page still loads.
    site.page("museum.example/slow", Page::Hang);
    model.researches("The news?", &["https://museum.example/slow"], "", "Never.");
    scene.telegram.says(4, "Any news?");
    wait("the page", || site.visits().asked.len() == 3);
    scene.telegram.says(5, "/stop");
    wait("the worker to end", || site.visits().left == 1);
    model.state().answers.clear();
    model.state().worker.clear();
    let workers = model.worker().len();
    scene.answers("As you like.");
    scene.asks(6, "Never mind.", "As you like.");
    assert_eq!(model.worker().len(), workers, "the worker is gone");
    core.terminate();
}

/// With nothing between LINA and the worker of Psyche.
#[test]
fn scene_4_the_real_worker_reads_a_page_of_this_computer_and_names_what_failed_once() {
    let site = Site::start();
    let scene = Scene::new(|_| String::new());
    let core = scene.home.up();
    site.text("hours", "The workshop opens at nine.");
    let page = format!("{}/hours", site.url.replace("127.0.0.1", "localhost"));
    let gone = format!("{}/prices", site.url);
    let model = &scene.home.model;
    let pages = [gone.as_str(), &page, &gone];
    model.researches("The hours?", &pages, "It opens at nine.", "At nine.");
    let reply = scene.asks(1, "When does my workshop open?", "At nine.");
    let told =
        format!(":\n- {page}\n\nCould not be reached:\n- {gone}: the server answered HTTP 404");
    assert!(reply.contains("Pages read on "), "{reply}");
    assert!(reply.ends_with(&told), "{reply}");
    let read = model.worker().pop().unwrap();
    assert!(read.contains("The workshop opens at nine."), "{read}");
    assert_eq!(site.visits().asked, ["/prices", "/hours", "/prices"]);
    core.reaches("done", 1);
    core.terminate();
}

/// With nothing between LINA and the web either.
#[cfg(feature = "web-tests")]
#[test]
fn scene_4_the_real_worker_reads_a_public_page() {
    let scene = Scene::new(|_| String::new());
    let core = scene.home.up();
    let page = "https://example.com/";
    let model = &scene.home.model;
    model.researches("What is it for?", &[page], "For examples.", "Examples.");
    let reply = scene.asks(1, "What is example.com for?", "Examples.");
    assert!(reply.ends_with(&format!("\n- {page}")), "{reply}");
    let read = model.worker().pop().unwrap();
    assert!(read.contains("documentation examples"), "{read}");
    core.reaches("done", 1);
    core.terminate();
}

#[test]
fn scene_5_a_core_killed_right_after_a_mail_went_out_does_not_send_it_again() {
    let alter: fn(String) -> String = |mail| mail.replace("Here it is.", "Here it was.");
    for change in [None, Some(alter)] {
        let mut provider = None;
        let scene = Scene::new(|home| {
            provider = Some(home.mail());
            "[mail]\naccount_file = mail.json\n".into()
        });
        let provider = provider.unwrap();
        let model = &scene.home.model;
        let core = scene.home.up();
        model.needs("", false, true);
        let draft = ("mails", mails("Here it is."));
        model.state().forms.push(draft);
        scene.answers("It waits for you.");
        scene.asks(1, "Send the guide to the team", "It waits for you.");
        let (card, _) = scene.telegram.shown("Here it is.");
        let received = || provider.with(|state| state.received.len());
        assert_eq!(received(), 0, "nothing goes out before the approval");

        // The provider takes the mail, and the core never hears of it.
        provider.with(|state| (state.after, state.change) = (After::Silence, change));
        let [(_, approve), _] = buttons(&card);
        scene.telegram.presses(2, &approve);
        wait("the mail", || received() == 1);
        core.kill();
        provider.with(|state| {
            assert_eq!(state.recipients.len(), 1);
            assert!(state.recipients[0].contains("team@example"));
            state.after = After::Accept;
        });

        // Telegram can bring the press again. The core looks into the folder of sent mail.
        let core = scene.home.up();
        match change {
            None => core.reaches("done", 1),
            Some(_) => {
                scene.telegram.shown("is not what you approved");
                assert_ne!(core.goal().unwrap().0, "done");
            }
        }
        let read = |state: &mut super::mail_server::State| {
            let mut commands = state.imap_commands.iter();
            commands.any(|command| command.contains("BODY.PEEK[]"))
        };
        assert!(provider.with(read), "the whole mail was compared");
        scene.telegram.presses(3, &approve);
        scene.telegram.passes(3);
        core.terminate();
        assert_eq!(received(), 1, "at most one mail arrives");
    }
}
