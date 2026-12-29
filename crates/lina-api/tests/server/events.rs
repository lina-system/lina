// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
use lina_api::backend::MemoryStore;
use lina_api::client::Events;
use lina_api::json::Json;

use crate::common::*;

fn cursor(change: &Json) -> String {
    change.text_at(&["cursor"]).unwrap().to_owned()
}

/// Reads until a change of `source` has come and returns the last cursor.
fn read_until(events: &mut Events, source: &str) -> String {
    loop {
        let change = events.next().unwrap().unwrap();
        let sources = change.get("events").unwrap().list().iter();
        if sources
            .clone()
            .any(|event| event.text_at(&["source"]) == Some(source))
        {
            return cursor(&change);
        }
    }
}

#[test]
fn a_cursor_continues_a_broken_stream_and_an_unknown_one_resyncs() {
    let (store, script) = (MemoryStore::default(), Script::default());
    let host = Host::start(&store, &script);
    let mut live = host.client.events(None).unwrap();
    let start = live.next().unwrap().unwrap();
    assert_eq!(start.get("events"), Some(&Json::List(vec![])));
    host.say("hello");
    let seen = read_until(&mut live, "talk");
    drop(live);

    host.say("send the guide");
    let mut again = host.client.events(Some(&seen)).unwrap();
    let last = read_until(&mut again, "goals");
    let mut idle = host.client.events(Some(&last)).unwrap();
    let nothing = idle.next().unwrap().unwrap();
    assert_eq!(nothing.get("events"), Some(&Json::List(vec![])));

    let resyncs = |host: &Host, since: &str| {
        let first = host
            .client
            .events(Some(since))
            .unwrap()
            .next()
            .unwrap()
            .unwrap();
        assert_eq!(first.get("events"), None);
        first.get("resync") == Some(&Json::Bool(true))
    };
    let (boot, _) = last.split_once('.').unwrap();
    assert!(resyncs(&host, &format!("{boot}.99999")));
    // More changes than the core keeps: the client has to read again.
    for i in 0..260 {
        host.say(&i.to_string());
    }
    assert!(resyncs(&host, &last));
    drop(host);
    assert!(resyncs(&Host::start(&store, &script), &last));
}
