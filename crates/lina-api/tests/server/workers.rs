// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! What the core makes of the news about work on the owner's machines. Who holds the work, and that
//! an old holder is refused, is tested with Psyche's hub in `lina-psyche-bridge/tests/workers`.

use std::thread;

use lina_api::backend::*;

use crate::common::*;
use crate::machines::{SETTLED, ended, started};

#[test]
fn a_result_counts_once_also_when_it_comes_again_after_a_restart() {
    let (store, script) = (MemoryStore::default(), Script::default());
    let host = Host::start(&store, &script);
    assert!(host.is_idle());
    host.say("work sort the photos");
    assert_eq!(host.goal().0, "not_started");
    let order = host.take("a");
    assert_eq!((&*order.tool, &*order.brief), ("demo", "sort the photos"));
    assert_eq!(host.goal().0, "running");
    assert_eq!(host.answers().len(), 1);
    let machines = host.machines.clone();
    machines.repeat(&order, 1, started("a"));
    host.end(&order, 0, "42 photos");
    machines.repeat(&order, 2, ended(0, "42 photos"));
    drop(host);

    // The core went down before the workers heard that it had the result.
    let host = Host::start(&store, &script);
    machines.repeat(&order, 2, ended(0, "42 photos"));
    host.end(&order, 0, "43 photos");
    let answers = host.answers();
    assert_eq!(answers.len(), 2);
    assert!(answers[1].ends_with("42 photos"));
    eventually(|| host.goal().0 == "done");
    assert!(!machines.wants(&order));
    assert!(host.is_idle());
}

#[test]
fn lost_work_waits_and_goes_on_with_the_next_machine() {
    let (store, script) = (MemoryStore::default(), Script::default());
    let host = Host::start(&store, &script);
    host.say("work slowly");
    let order = host.take("a");
    host.machines.tell(&order, JobStep::Lost);
    assert_ne!(host.goal().0, "running");
    assert!(host.machines.wants(&order), "another machine may take it");
    assert_eq!(host.answers().len(), 1);
    drop(host);

    let host = Host::start(&store, &script);
    assert_ne!(host.goal().0, "running");
    host.machines.tell(&order, started("b"));
    assert_eq!(host.goal().0, "running");
    host.end(&order, 0, "new");
    assert!(host.answers()[1].ends_with("new"));
}

#[test]
fn a_corrected_request_stops_its_work_and_takes_no_result() {
    let (store, script) = (MemoryStore::default(), Script::default());
    let host = Host::start(&store, &script);
    let (old, _) = host.say("work on this");
    let order = host.take("a");
    host.talk(Uuid::random().unwrap(), "never mind", Some(old));
    eventually(|| !host.machines.wants(&order));
    host.end(&order, 0, "late");
    assert_eq!(host.goal().0, "stopped");
    assert!(host.is_idle());
    assert_eq!(host.answers(), ["re: never mind"]);
}

#[test]
fn failed_or_interrupted_work_is_reported_and_not_repeated() {
    let (store, script) = (MemoryStore::default(), Script::default());
    let host = Host::start(&store, &script);
    host.say("work badly");
    let order = host.take("a");
    host.end(&order, 3, "");
    assert_eq!(host.goal().0, "stuck");
    assert!(host.answers()[1].contains("exit code 3"));
    eventually(|| !host.machines.wants(&order));

    host.say("work in the dark");
    let order = host.take("a");
    let cut_off = JobEnd {
        digest: [0; 32],
        finished: false,
        exit_code: None,
        result: None,
    };
    host.machines.tell(&order, JobStep::Ended(cut_off));
    assert_eq!(host.goal().0, "stuck");
    assert!(host.answers()[3].contains("was cut off"));
    eventually(|| !host.machines.wants(&order));
    drop(host);
    let host = Host::start(&store, &script);
    assert!(host.is_idle());
}

#[test]
fn a_core_that_starts_neither_stops_the_work_nor_loses_its_news() {
    let (store, script) = (MemoryStore::default(), Script::default());
    let host = Host::start(&store, &script);
    host.say("work on and on");
    let order = host.take("a");
    let machines = host.machines.clone();
    drop(host);
    let asked = machines.with(|state| state.asked.len());

    script.with(|state| state.start_shut = true);
    let host = Host::open(store.clone(), &script, config());
    script.until(|state| state.starts == 2);
    machines.with(|state| state.news.push_back((order.id, 2, ended(0, "finished"))));
    thread::sleep(SETTLED);
    machines.with(|state| assert_eq!((state.asked.len(), state.news.len()), (asked, 1)));
    script.with(|state| state.start_shut = false);
    machines.delivered();
    assert!(host.answers()[1].ends_with("finished"));
    machines.with(|state| assert_eq!(state.asked[asked], [order], "it went on"));
}

#[test]
fn a_withdrawn_request_takes_its_work_back_and_leaves_the_rest() {
    let (store, script) = (MemoryStore::default(), Script::default());
    let host = Host::start(&store, &script);
    let (secret, _) = host.say("work on the secret");
    let withdrawn = host.take("a");
    host.say("work on the garden");
    let other = host.take("b");
    host.server.withdraw(secret).unwrap();
    eventually(|| !host.machines.wants(&withdrawn));
    host.end(&withdrawn, 0, "the secret result");
    assert!(host.machines.wants(&other), "nothing else is stopped");
    host.end(&other, 0, "the roses");
    let history = host.history();
    assert!(
        !history.iter().any(|(.., text)| text.contains("secret")),
        "{history:?}"
    );
    assert!(host.answers().last().unwrap().ends_with("the roses"));
}

#[test]
fn the_former_node_routes_are_closed_for_everybody() {
    let host = Host::start(&MemoryStore::default(), &Script::default());
    let poll = |header: &str| {
        host.raw(&format!(
            "POST /api/lina/node/poll HTTP/1.1\r\n{header}\r\nContent-Length: 2\r\n\r\n{{}}"
        ))
    };
    assert!(poll("Authorization: Bearer a-token").starts_with("HTTP/1.1 401 "));
    assert!(poll(&format!("X-Lina-Token: {TOKEN}")).starts_with("HTTP/1.1 404 "));
}
