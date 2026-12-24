// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! The display cache: when a write counts, and what is thrown away.

use std::fs;

use lina_native_client::{Cache, ChangeMessage, ClientState, Payload, ReadRequest, ServerUrl, Snapshot, Stored};
use serde_json::{Value, json};

fn server() -> ServerUrl {
    ServerUrl::parse("https://lina.example").unwrap()
}

fn snapshot(cursor: &str) -> Snapshot {
    let mut state = ClientState::new();
    let batch = json!({"cursor": cursor, "events": []});
    state.ingest_change(serde_json::from_value::<ChangeMessage>(batch).unwrap());
    for read in state.begin_reads() {
        let payload = match read.request {
            ReadRequest::Agents => Payload::Agents(serde_json::from_value(json!({"agents": []})).unwrap()),
            ReadRequest::Items => Payload::Items(serde_json::from_value(json!({"items": []})).unwrap()),
            ReadRequest::Talk { .. } => unreachable!("no conversation is open"),
        };
        state.ingest(read.id, payload);
    }
    state.snapshot().unwrap()
}

#[test]
fn a_write_from_before_a_resync_leaves_the_cache_as_it_is() {
    let folder = tempfile::tempdir().unwrap();
    let cache = Cache::new(folder.path().join("cache.json"), &server());
    let before = cache.generation();
    assert_eq!(cache.store(before, &snapshot("a.1")).unwrap(), Stored::Written);

    cache.invalidate().unwrap();
    assert_eq!(cache.load().unwrap(), None);
    assert_eq!(cache.store(before, &snapshot("a.2")).unwrap(), Stored::Stale);
    assert_eq!(cache.load().unwrap(), None);

    assert_eq!(
        cache.store(cache.generation(), &snapshot("b.1")).unwrap(),
        Stored::Written
    );
    assert_eq!(cache.store(before, &snapshot("a.3")).unwrap(), Stored::Stale);
    assert_eq!(cache.load().unwrap(), Some(snapshot("b.1")));
}

#[test]
fn a_file_this_build_cannot_use_is_deleted() {
    let folder = tempfile::tempdir().unwrap();
    let path = folder.path().join("cache.json");
    let cache = Cache::new(&path, &server());
    cache.store(cache.generation(), &snapshot("a.1")).unwrap();
    let good: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    let with = |key: &str, value: Value| {
        let mut changed = good.clone();
        changed[key] = value;
        changed.to_string()
    };
    let unusable = [
        ("half a file", good.to_string()[..20].to_owned()),
        ("an old format", with("format", json!(0))),
        ("another core", with("server", json!("https://other.example/"))),
        ("another shape", with("snapshot", json!({"cursor": "a.1"}))),
    ];
    for (what, text) in unusable {
        fs::write(&path, text).unwrap();
        assert_eq!(cache.load().unwrap(), None, "{what}");
        assert!(!path.exists(), "{what}");
    }
    fs::write(&path, good.to_string()).unwrap();
    assert_eq!(cache.load().unwrap(), Some(snapshot("a.1")));
}

#[test]
fn a_write_that_a_crash_cut_short_leaves_nothing_after_a_start_or_a_change() {
    let folder = tempfile::tempdir().unwrap();
    let cache = Cache::new(folder.path().join("cache.json"), &server());
    let cut_short = folder.path().join("cache.new");
    fs::write(&cut_short, "half a file").unwrap();
    assert_eq!(cache.load().unwrap(), None);
    assert!(!cut_short.exists(), "after a start");
    fs::write(&cut_short, "half a file").unwrap();
    cache.invalidate().unwrap();
    assert!(!cut_short.exists(), "after a change");

    cache.store(cache.generation(), &snapshot("a.1")).unwrap();
    fs::write(&cut_short, "half a file").unwrap();
    assert_eq!(cache.load().unwrap(), Some(snapshot("a.1")));
    assert!(!cut_short.exists(), "after a start with a good file");
}

#[cfg(unix)]
#[test]
fn only_the_owner_of_the_file_can_read_it() {
    use std::os::unix::fs::PermissionsExt;

    let folder = tempfile::tempdir().unwrap();
    let path = folder.path().join("deeper/cache.json");
    let cache = Cache::new(&path, &server());
    cache.store(cache.generation(), &snapshot("a.1")).unwrap();
    assert_eq!(fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o600);
}
