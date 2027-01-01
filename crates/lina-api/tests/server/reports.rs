// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! What came of the work and where it comes from: reports, pages that were read and files to name.
//! Each answer is made from the journal and the records of the runtime, so a restart keeps it.

use std::path::Path;
use std::time::Duration;

use lina_api::backend::*;
use lina_api::client::Response;
use lina_api::json::Json;

use crate::common::*;
use crate::nodes;

const HOURS: &str = "https://museum.example/hours";

fn ask(host: &Host, path: &str) -> Response {
    host.get(&format!("/api/lina/{path}"))
}

fn read(host: &Host, path: &str) -> Json {
    let answer = ask(host, path);
    assert_eq!(answer.status, 200, "{path}: {}", answer.body);
    answer.body
}

fn refused(host: &Host, path: &str) -> (u16, String) {
    let answer = ask(host, path);
    (answer.status, answer.code().unwrap().to_owned())
}

fn reports(host: &Host) -> Vec<Json> {
    read(host, "reports")
        .get("reports")
        .unwrap()
        .list()
        .to_vec()
}

fn text<'a>(value: &'a Json, name: &str) -> &'a str {
    value.text_at(&[name]).unwrap()
}

fn goal_id(host: &Host) -> String {
    let items = host.client.items("kind=goal").unwrap().body;
    text(&items.get("items").unwrap().list()[0], "id").to_owned()
}

/// The finished work cannot be verified, so its goal stays open and can be corrected.
fn unproven(script: &Script, times: usize) {
    script.with(|state| {
        state
            .proofs
            .extend((0..times).map(|_| Ok(Evidence::Missing)))
    });
}

#[test]
fn research_leaves_a_report_with_its_pages_that_a_restart_keeps() {
    let (store, script) = (MemoryStore::default(), Script::default());
    let host = Host::start(&store, &script);
    assert!(reports(&host).is_empty());
    host.say("only talk");
    assert!(reports(&host).is_empty(), "an answer is no report");

    let asked = format!("research {HOURS} 아홉 시에 연다.\nClosed on Monday.");
    host.say(&asked);
    let all = reports(&host);
    let [report] = &all[..] else {
        panic!("{all:?}");
    };
    assert_eq!(text(report, "summary"), "아홉 시에 연다.");
    assert_eq!(text(report, "title"), asked);
    assert_eq!(text(report, "agent"), "lina");
    assert_eq!(text(report, "item_id"), goal_id(&host));
    assert_eq!(report.get("version"), Some(&Json::Int(1)));
    assert_eq!(report.get("private"), Some(&Json::Bool(false)));

    let of_item = |item: &str| read(&host, &format!("reports?item={item}"));
    assert_eq!(of_item(&goal_id(&host)), read(&host, "reports"));
    assert!(of_item("other").get("reports").unwrap().list().is_empty());

    let path = format!("reports/{}", text(report, "id"));
    let whole = read(&host, &path);
    let body = format!("아홉 시에 연다.\nClosed on Monday.\n\nPages read:\n- {HOURS}");
    assert_eq!(text(&whole, "body"), body);
    assert_eq!(whole.get("shownVersion"), Some(&Json::Int(1)));
    assert_eq!(read(&host, &format!("{path}?version=1")), whole);
    let missing = (404, "unknown_report".to_owned());
    assert_eq!(refused(&host, &format!("{path}?version=2")), missing);
    for unknown in ["reports/nothing".into(), format!("reports/{}", Uuid::NIL)] {
        assert_eq!(refused(&host, &unknown), missing);
    }
    for version in ["0", "-1", "new", ""] {
        let wrong = refused(&host, &format!("{path}?version={version}"));
        assert_eq!(wrong, (400, "invalid_version".into()));
    }
    drop(host);
    let again = Host::start(&store, &script);
    assert_eq!(read(&again, &path), whole);
    assert_eq!(reports(&again), all);
}

#[test]
fn a_report_says_when_no_page_was_read() {
    let (store, script) = (MemoryStore::default(), Script::default());
    let host = Host::start(&store, &script);
    host.say("tell It opens at nine.");
    let report = reports(&host).remove(0);
    let whole = read(&host, &format!("reports/{}", text(&report, "id")));
    let body = "It opens at nine.\n\nNo page was read, so no source confirms this.";
    assert_eq!(text(&whole, "body"), body);
}

#[test]
fn a_correction_adds_a_version_and_a_withdrawal_takes_only_its_own() {
    let (store, script) = (MemoryStore::default(), Script::default());
    let host = Host::start(&store, &script);
    unproven(&script, 2);
    let (first, _) = host.say(&format!("research {HOURS} It opens at nine."));
    eventually(|| host.goal().0 == "stuck");
    let report = reports(&host).remove(0);
    let path = format!("reports/{}", text(&report, "id"));
    let before = read(&host, &path);
    let second = Uuid::random().unwrap();
    host.talk(
        second,
        "research https://museum.example/new At ten.",
        Some(first),
    );
    eventually(|| host.goal().0 == "stuck");

    let all = reports(&host);
    assert_eq!(all.len(), 1, "one report for the one goal");
    assert_eq!(text(&all[0], "summary"), "At ten.");
    assert_eq!(all[0].get("version"), Some(&Json::Int(2)));
    let old = read(&host, &format!("{path}?version=1"));
    assert_eq!(text(&old, "body"), text(&before, "body"));
    assert_eq!(text(&old, "title"), text(&before, "title"));
    let shown = (old.get("version"), old.get("shownVersion"));
    assert_eq!(shown, (Some(&Json::Int(2)), Some(&Json::Int(1))));
    let new = read(&host, &path);
    assert!(!text(&new, "body").contains("nine"), "{new}");
    let versions = new.get("versions").unwrap().list();
    let summaries: Vec<_> = versions.iter().map(|one| text(one, "summary")).collect();
    assert_eq!(summaries, ["It opens at nine.", "At ten."]);

    drop(host);
    let host = Host::start(&store, &script);
    assert_eq!(read(&host, &path), new);
    drop(host);
    store.withdraw(first);
    let host = Host::start(&store, &script);
    let left = read(&host, &path);
    assert!(!left.to_string().contains("nine"), "{left}");
    assert_eq!(text(&left, "body"), text(&new, "body"));
    assert_eq!(left.get("version"), Some(&Json::Int(2)));
    assert_eq!(refused(&host, &format!("{path}?version=1")).0, 404);
    drop(host);
    store.withdraw(second);
    let host = Host::start(&store, &script);
    assert!(reports(&host).is_empty());
    assert_eq!(refused(&host, &path).0, 404);
}

#[test]
fn a_part_that_is_finished_can_be_read_while_the_rest_goes_on() {
    let (store, script) = (MemoryStore::default(), Script::default());
    let host = nodes::open(&store, &script, Duration::from_secs(15));
    host.say("pair of songs");
    let (one, two) = (host.offer("a").unwrap(), host.offer("b").unwrap());
    host.begin("a", &one);
    host.begin("b", &two);
    assert!(reports(&host).is_empty());
    assert_eq!(host.end("a", &one, "0", "The first song.").0, 204);
    let part = reports(&host).remove(0);
    let path = format!("reports/{}", text(&part, "id"));
    assert_eq!(text(&read(&host, &path), "body"), "The first song.");
    assert_ne!(host.goal().0, "done");

    // What did not finish is told as a notice and proves nothing, so it is no result.
    assert_eq!(host.end("b", &two, "1", "half a song").0, 204);
    assert_eq!(text(&read(&host, &path), "body"), "The first song.");
    assert_ne!(host.goal().0, "done");

    host.say("pair of photos");
    for (node, result) in [("a", "The first."), ("b", "The second.")] {
        let held = host.offer(node).unwrap();
        host.begin(node, &held);
        assert_eq!(host.end(node, &held, "0", result).0, 204);
    }
    let all = reports(&host);
    assert_eq!(all.len(), 2);
    let photos = all
        .iter()
        .find(|one| text(one, "title") == "pair of photos");
    let photos = format!("reports/{}", text(photos.unwrap(), "id"));
    let whole = read(&host, &photos);
    assert_eq!(text(&whole, "body"), "The first.\n\n---\n\nThe second.");
    assert_eq!(whole.get("version"), Some(&Json::Int(1)));
}

#[test]
fn only_pages_in_the_records_are_sources_and_the_newest_come_first() {
    let (store, script) = (MemoryStore::default(), Script::default());
    let host = Host::start(&store, &script);
    let sources = |host: &Host| read(host, "agents/lina/talk/sources").list().to_vec();
    assert!(sources(&host).is_empty());
    let long = "가".repeat(700);
    script.with(|state| {
        state.pages = (0..14)
            .map(|n| {
                (
                    format!("https://a.example/{n}"),
                    format!("\n Page {n} \nBody"),
                )
            })
            .chain([
                (HOURS.into(), long.clone()),
                ("https://a.example/empty".into(), " \n".into()),
            ])
            .collect();
    });
    host.say(&format!("research {HOURS} At nine."));
    host.say("research https://a.example/named A page that only the report names.");
    host.say("research https://a.example/empty Nothing.");
    script.with(|state| state.pages.retain(|(url, _)| !url.ends_with("/named")));
    let page = sources(&host).remove(0);
    assert_eq!(sources(&host).len(), 1);
    assert_eq!(text(&page, "origin"), HOURS);
    assert_eq!(text(&page, "title"), "가".repeat(80));
    assert_eq!(text(&page, "excerpt"), "가".repeat(600));

    for n in 0..14 {
        host.say(&format!("research https://a.example/{n} At nine."));
    }
    host.say("research https://a.example/5 Again.");
    let listed = sources(&host);
    let origins: Vec<_> = listed.iter().map(|one| text(one, "origin")).collect();
    let wanted = [5, 13, 12, 11, 10, 9, 8, 7, 6, 4, 3, 2];
    assert_eq!(origins, wanted.map(|n| format!("https://a.example/{n}")));
    assert_eq!(text(&listed[0], "title"), "Page 5");
    let mut references: Vec<_> = listed.iter().map(|one| text(one, "reference")).collect();
    references.sort_unstable();
    references.dedup();
    assert_eq!(references.len(), 12);

    script.with(|state| state.pages_fault = Some(fault(FaultKind::DependencyDown)));
    let down = refused(&host, "agents/lina/talk/sources");
    assert_eq!(down, (503, "dependency_down".into()), "not an empty list");
    assert_eq!(refused(&host, "agents/other/talk/sources").0, 404);
    drop(host);
    assert_eq!(sources(&Host::start(&store, &script)), listed);
}

#[test]
fn a_withdrawn_request_leaves_no_source() {
    let (store, script) = (MemoryStore::default(), Script::default());
    let host = Host::start(&store, &script);
    script.with(|state| state.pages = vec![(HOURS.into(), "Open from nine.".into())]);
    let (request, _) = host.say(&format!("research {HOURS} At nine."));
    let sources = || read(&host, "agents/lina/talk/sources").list().len();
    assert_eq!(sources(), 1);
    host.server.withdraw(request).unwrap();
    assert_eq!(sources(), 0);
    assert!(reports(&host).is_empty());
}

#[test]
fn the_files_of_the_work_folder_can_be_named() {
    let (store, script) = (MemoryStore::default(), Script::default());
    let host = Host::start(&store, &script);
    let files = |query: &str| -> Vec<String> {
        let answer = read(&host, &format!("agents/lina/talk/references{query}"));
        let files = answer.get("files").unwrap().list().iter();
        files.map(|file| text(file, "path").to_owned()).collect()
    };
    assert!(files("").is_empty(), "there is no folder");

    let place = Path::new(env!("CARGO_TARGET_TMPDIR")).join(Uuid::random().unwrap().simple());
    let (folder, outside) = (place.join("work"), place.join("outside"));
    std::fs::create_dir_all(&folder).unwrap();
    script.with(|state| state.work_folder = Some(folder.clone()));
    assert!(files("").is_empty());
    for path in [
        "notes/회의록.md",
        "notes/Plan.TXT",
        "a.txt",
        ".env",
        ".git/config",
        "node_modules/x/plan.js",
        "target/plan",
    ] {
        let path = folder.join(path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, "x").unwrap();
    }
    let all = [".env", "a.txt", "notes/Plan.TXT", "notes/회의록.md"];
    #[cfg(unix)]
    {
        std::fs::create_dir(&outside).unwrap();
        std::fs::write(outside.join("plan"), "x").unwrap();
        for (to, link) in [(outside.join("plan"), "link"), (outside, "folder")] {
            std::os::unix::fs::symlink(to, folder.join(link)).unwrap();
        }
    }
    assert_eq!(files(""), all);
    assert_eq!(files("?q=plan"), ["notes/Plan.TXT"]);
    assert_eq!(files("?q=NOTES%2F"), all[2..]);
    assert_eq!(files("?q=%ED%9A%8C%EC%9D%98"), all[3..]);
    assert!(files("?q=nowhere").is_empty());
    for n in 0..60 {
        std::fs::write(folder.join(format!("b{n:02}")), "x").unwrap();
    }
    let most = files("");
    assert_eq!((most.len(), most[49].as_str()), (50, "b47"));
    std::fs::create_dir(folder.join("a")).unwrap();
    for n in 0..60 {
        std::fs::write(folder.join(format!("a/{n:02}")), "x").unwrap();
    }
    let most = files("");
    assert_eq!(
        most[..3],
        [".env", "a.txt", "a/00"],
        "the whole path counts"
    );
    assert!(most.is_sorted() && most.len() == 50);
    assert_eq!(refused(&host, "agents/other/talk/references").0, 404);
    std::fs::remove_dir_all(place).unwrap();
}

#[test]
fn a_goal_names_no_file_as_its_source_while_messages_take_none() {
    let (store, script) = (MemoryStore::default(), Script::default());
    let host = Host::start(&store, &script);
    let (request, _) = host.say(&format!("research {HOURS} At nine."));
    let goal = goal_id(&host);
    let path = format!("goals/items/{goal}/sources");
    for query in [String::new(), format!("?instruction={request}")] {
        let answer = read(&host, &format!("{path}{query}"));
        assert_eq!(text(&answer, "goal"), goal);
        assert!(answer.get("sources").unwrap().list().is_empty());
    }
    let wrong = refused(&host, &format!("{path}?instruction=x"));
    assert_eq!(wrong, (404, "goal_source_unavailable".into()));
    for unknown in ["x".to_owned(), Uuid::NIL.to_string()] {
        let path = format!("goals/items/{unknown}/sources");
        assert_eq!(refused(&host, &path), (404, "unknown_item".into()));
    }
}

#[test]
fn the_last_pages_of_one_long_research_are_kept_also_without_a_report() {
    let (store, script) = (MemoryStore::default(), Script::default());
    let host = Host::start(&store, &script);
    let urls: Vec<_> = (0..14).map(|n| format!("https://a.example/{n}")).collect();
    script.with(|state| {
        let page = |url: &String| (url.clone(), "A page.".to_owned());
        state.pages = urls.iter().map(page).collect();
    });
    host.say(&format!("research {}", urls.join(",")));
    let listed = read(&host, "agents/lina/talk/sources");
    let origins = listed.list().iter().map(|one| text(one, "origin"));
    let newest = urls.iter().rev().take(12);
    assert!(origins.eq(newest), "{listed}");
    let report = reports(&host).remove(0);
    assert_eq!(text(&report, "summary"), "The worker wrote no report.");
}
