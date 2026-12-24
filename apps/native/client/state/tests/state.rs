// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! The state through its public calls, with payloads as `contracts/openapi` writes them.

use lina_native_state::{
    AgentId, Change, ChangeMessage, ClientState, ConversationKey, Item, ItemDetail, ItemState, LoadStatus,
    MessageState, Payload, Read, ReadFailure, ReadRequest, Role, TalkPage,
};
use serde_json::{Value, json};

fn change(value: Value) -> ChangeMessage {
    serde_json::from_value(value).unwrap()
}

fn batch(cursor: &str, events: &[(&str, &str, &str)]) -> ChangeMessage {
    let events: Vec<Value> = events
        .iter()
        .map(|(source, kind, id)| json!({"source": source, "kind": kind, "id": id, "at": 1_766_000_000}))
        .collect();
    change(json!({"cursor": cursor, "events": events}))
}

fn resync(cursor: &str) -> ChangeMessage {
    change(json!({"cursor": cursor, "resync": true}))
}

fn agents(names: &[&str]) -> Payload {
    let agents: Vec<Value> = names
        .iter()
        .map(|name| {
            json!({"id": name, "name": name, "specialty": "", "model": null, "reasoning_effort": null, "color": null})
        })
        .collect();
    Payload::Agents(serde_json::from_value(json!({"agents": agents})).unwrap())
}

fn no_items() -> Payload {
    Payload::Items(serde_json::from_value(json!({"items": []})).unwrap())
}

fn page(messages: &[(&str, &str)], next_before: Option<&str>) -> Payload {
    let messages: Vec<Value> = messages
        .iter()
        .map(|(id, text)| json!({"id": id, "role": "assistant", "content": text, "timestamp": 1.5}))
        .collect();
    let mut body = json!({"agent": "alpha", "session_id": null, "messages": messages});
    if let Some(id) = next_before {
        body["next_before"] = json!(id);
    }
    Payload::Talk(serde_json::from_value(body).unwrap())
}

fn alpha() -> ConversationKey {
    ConversationKey::Agent(AgentId::new("alpha"))
}

/// The read of alpha's newest messages while `held` are held: it covers those and has room for a page of new ones.
fn latest_of_alpha(held: usize) -> ReadRequest {
    ReadRequest::Talk {
        conversation: alpha(),
        before: None,
        limit: held + 50,
    }
}

fn requests(reads: &[Read]) -> Vec<ReadRequest> {
    reads.iter().map(|read| read.request.clone()).collect()
}

fn only(mut reads: Vec<Read>) -> Read {
    assert_eq!(reads.len(), 1, "{reads:?}");
    reads.remove(0)
}

fn shown(state: &ClientState) -> Vec<(&str, &str)> {
    let open = state.conversation().unwrap();
    open.messages()
        .iter()
        .map(|m| (m.id.as_str(), m.shown_text()))
        .collect()
}

/// Connected at cursor `c.1` with alpha's conversation open on `messages`, and nothing left to read or draw.
fn settled(messages: &[(&str, &str)], next_before: Option<&str>) -> ClientState {
    let mut state = ClientState::new();
    state.open_conversation(alpha());
    state.ingest_change(batch("c.1", &[]));
    for read in state.begin_reads() {
        let payload = match read.request {
            ReadRequest::Agents => agents(&["alpha"]),
            ReadRequest::Items => no_items(),
            ReadRequest::Talk { .. } => page(messages, next_before),
        };
        state.ingest(read.id, payload);
    }
    state.drain_changes(usize::MAX);
    assert!(state.begin_reads().is_empty());
    state
}

#[test]
fn a_batch_reads_again_only_what_it_names_and_what_is_shown() {
    let cases: [(&str, &str, &str, Vec<ReadRequest>); 7] = [
        (
            "talk",
            "message",
            "alpha",
            vec![ReadRequest::Agents, latest_of_alpha(1)],
        ),
        ("talk", "message", "beta", vec![ReadRequest::Agents]),
        ("agents", "agents", "alpha", vec![ReadRequest::Agents]),
        ("goals", "todo", "t1", vec![ReadRequest::Items]),
        ("goals", "notice", "n1", vec![]),
        ("settings", "revised", "r1", vec![]),
        ("a_source_from_later", "x", "y", vec![]),
    ];
    for (source, kind, id, expected) in cases {
        let mut state = settled(&[("m1", "hello")], None);
        state.ingest_change(batch("c.2", &[(source, kind, id)]));
        assert_eq!(requests(&state.begin_reads()), expected, "{source}/{kind}/{id}");
        assert_eq!(state.cursor().unwrap().as_str(), "c.2");
    }
}

#[test]
fn a_change_during_a_read_causes_exactly_one_more_read() {
    let mut state = settled(&[("m1", "hello")], None);
    state.ingest_change(batch("c.2", &[("goals", "todo", "t1")]));
    let first = only(state.begin_reads());
    state.ingest_change(batch("c.3", &[("goals", "todo", "t1")]));
    state.ingest_change(batch("c.4", &[("goals", "todo", "t1")]));
    assert!(
        state.begin_reads().is_empty(),
        "two reads of one part must not run at once"
    );
    state.ingest(first.id, no_items());
    let second = only(state.begin_reads());
    assert_eq!(second.request, ReadRequest::Items);
    state.ingest(second.id, no_items());
    assert!(state.begin_reads().is_empty());
}

#[test]
fn a_resync_reads_everything_again_and_drops_answers_from_before_it() {
    let mut state = settled(&[("m1", "old")], None);
    state.ingest_change(batch("c.2", &[("agents", "agents", "alpha")]));
    let before = only(state.begin_reads());
    state.ingest_change(resync("d.9"));
    let reads = state.begin_reads();
    assert_eq!(
        requests(&reads),
        [ReadRequest::Agents, ReadRequest::Items, latest_of_alpha(0)]
    );
    state.ingest(before.id, agents(&["from-before"]));
    assert_eq!(state.agents()[0].id.as_str(), "alpha");
    state.ingest(reads[0].id, agents(&["from-after"]));
    assert_eq!(state.agents()[0].id.as_str(), "from-after");
    assert_eq!(state.cursor().unwrap().as_str(), "d.9");
}

#[test]
fn a_resync_keeps_messages_visible_until_the_new_page_replaces_all_of_them() {
    let mut state = settled(&[("m1", "one"), ("m2", "two"), ("m3", "three")], None);
    state.ingest_change(resync("d.1"));
    assert_eq!(shown(&state).len(), 3);
    let read = state.begin_reads().remove(2);
    state.ingest(read.id, page(&[("m2", "two"), ("m3", "three")], Some("m2")));
    assert_eq!(shown(&state), [("m2", "two"), ("m3", "three")]);
}

#[test]
fn a_conversation_read_before_a_resync_is_outdated_when_it_is_opened_again() {
    let beta = || ConversationKey::Agent(AgentId::new("beta"));
    let status = |state: &ClientState| state.conversation().unwrap().status();
    let mut state = settled(&[("m1", "hello")], None);
    state.open_conversation(beta());
    assert_eq!(status(&state), LoadStatus::Loading);
    state.ingest_change(resync("d.1"));

    state.open_conversation(alpha());
    assert_eq!(status(&state), LoadStatus::Outdated);
    let reads = state.begin_reads();
    let read = reads.iter().find(|read| read.request == latest_of_alpha(0)).unwrap();
    state.ingest(read.id, page(&[("m9", "after")], None));
    assert_eq!(status(&state), LoadStatus::Ready);

    // Beta was never read, so there is nothing old of it to draw. Alpha was read since the resync.
    for (key, expected) in [(beta(), LoadStatus::Loading), (alpha(), LoadStatus::Loading)] {
        state.open_conversation(key);
        assert_eq!(status(&state), expected);
    }
}

#[test]
fn an_answer_for_a_closed_conversation_changes_nothing() {
    let mut state = settled(&[("m1", "hello")], None);
    state.ingest_change(batch("c.2", &[("talk", "message", "alpha")]));
    let late = state.begin_reads().remove(1);
    state.open_conversation(ConversationKey::Agent(AgentId::new("beta")));
    state.open_conversation(alpha());
    let current = only(state.begin_reads());
    state.ingest(late.id, page(&[("m0", "late")], None));
    assert_eq!(shown(&state), []);
    state.ingest(current.id, page(&[("m1", "current")], None));
    assert_eq!(shown(&state), [("m1", "current")]);
}

#[test]
fn a_live_read_covers_the_older_pages_and_keeps_where_they_begin() {
    let mut state = settled(&[("m3", "three"), ("m4", "four")], Some("m3"));
    state.request_older();
    let older = only(state.begin_reads());
    let ReadRequest::Talk { before, .. } = &older.request else {
        panic!("{older:?}")
    };
    assert_eq!(before.as_ref().unwrap().as_str(), "m3");
    state.ingest(older.id, page(&[("m1", "one"), ("m2", "two")], Some("m1")));
    state.drain_changes(usize::MAX);

    state.ingest_change(batch("c.2", &[("talk", "message", "alpha")]));
    let live = state.begin_reads().remove(1);
    assert_eq!(live.request, latest_of_alpha(4));
    let all = [
        ("m1", "one"),
        ("m2", "two"),
        ("m3", "three"),
        ("m4", "four, edited"),
        ("m5", "five"),
    ];
    let with_an_older_one: Vec<_> = [("m0", "zero")].into_iter().chain(all).collect();
    state.ingest(live.id, page(&with_an_older_one, None));
    assert_eq!(shown(&state), all);
    assert!(state.conversation().unwrap().has_older());
    let edited = state.conversation().unwrap().messages()[3].id.clone();
    assert_eq!(
        state.drain_changes(usize::MAX),
        [Change::Conversation, Change::Message(edited)]
    );
}

#[test]
fn a_message_that_a_live_read_no_longer_brings_is_gone_from_older_pages_too() {
    let mut state = settled(&[("m1", "one"), ("m2", "two"), ("m3", "three")], Some("m1"));
    for (cursor, left) in [
        ("c.2", vec![("m1", "one"), ("m3", "three")]),
        ("c.3", vec![("m3", "three")]),
    ] {
        state.ingest_change(batch(cursor, &[("talk", "message", "alpha")]));
        let live = state.begin_reads().pop().unwrap();
        let with_an_older_one: Vec<_> = [("m0", "zero")].into_iter().chain(left.clone()).collect();
        state.ingest(live.id, page(&with_an_older_one, None));
        assert_eq!(shown(&state), left);
    }
}

#[test]
fn a_live_read_asks_for_no_more_than_the_core_gives_at_once() {
    let ids: Vec<String> = (1..=480).map(|n| format!("m{n}")).collect();
    let held: Vec<_> = ids.iter().map(|id| (id.as_str(), "text")).collect();
    let mut state = settled(&held, Some("m1"));
    state.ingest_change(batch("c.2", &[("talk", "message", "alpha")]));
    let live = state.begin_reads().remove(1);
    let ReadRequest::Talk { limit, .. } = live.request else {
        panic!("{live:?}")
    };
    assert_eq!(limit, 500);
}

#[test]
fn an_older_page_asked_for_before_a_change_is_read_again_after_it() {
    let mut state = settled(&[("m3", "three")], Some("m3"));
    state.request_older();
    let old = only(state.begin_reads());
    state.ingest_change(batch("c.2", &[("talk", "message", "alpha")]));
    let reads = state.begin_reads();
    assert_eq!(requests(&reads), [ReadRequest::Agents, latest_of_alpha(1)]);
    state.ingest(reads[1].id, page(&[("m3", "three")], Some("m3")));
    state.ingest(old.id, page(&[("m1", "one"), ("m2", "forgotten since")], None));
    assert_eq!(shown(&state), [("m3", "three")]);
    let again = only(state.begin_reads());
    assert_eq!(again.request, old.request);
    state.ingest(again.id, page(&[("m1", "one")], None));
    assert_eq!(shown(&state), [("m1", "one"), ("m3", "three")]);
}

#[test]
fn an_older_page_asked_for_before_a_change_begins_where_the_messages_begin_after_it() {
    let cases = [
        (vec![("m1", "one"), ("m2", "two"), ("m4", "four")], Some("m4")),
        // Everything before the first one held was forgotten, so there is no older page any more.
        (vec![("m3", "three"), ("m4", "four")], None),
    ];
    for (left, from) in cases {
        let mut state = settled(&[("m3", "three"), ("m4", "four")], Some("m3"));
        state.request_older();
        only(state.begin_reads());
        state.ingest_change(batch("c.2", &[("talk", "message", "alpha")]));
        let live = state.begin_reads().pop().unwrap();
        state.ingest(live.id, page(&left, None));
        let asked: Vec<_> = state
            .begin_reads()
            .into_iter()
            .filter_map(|read| match read.request {
                ReadRequest::Talk { before, .. } => Some(before.map(|id| id.as_str().to_owned())),
                ReadRequest::Agents | ReadRequest::Items => None,
            })
            .collect();
        let expected: Vec<_> = from.into_iter().map(|id| Some(id.to_owned())).collect();
        assert_eq!(asked, expected);
    }
}

#[test]
fn a_live_page_that_leaves_a_gap_replaces_the_messages() {
    let mut state = settled(&[("m1", "one"), ("m2", "two")], Some("m1"));
    state.request_older();
    let older = only(state.begin_reads());
    state.ingest_change(batch("c.2", &[("talk", "message", "alpha")]));
    let live = state.begin_reads().remove(1);
    state.ingest(live.id, page(&[("m8", "eight"), ("m9", "nine")], Some("m8")));
    state.ingest(older.id, page(&[("m0", "zero")], None));
    assert_eq!(shown(&state), [("m8", "eight"), ("m9", "nine")]);
    assert!(state.conversation().unwrap().has_older());
}

#[test]
fn an_empty_older_page_reads_the_conversation_again_instead_of_calling_it_the_start() {
    let mut state = settled(&[("m2", "two"), ("m3", "three")], Some("m2"));
    state.request_older();
    let older = only(state.begin_reads());
    state.ingest(older.id, page(&[], None));
    let again = only(state.begin_reads());
    assert_eq!(again.request, latest_of_alpha(0));
    state.ingest(again.id, page(&[("m1", "one"), ("m3", "three")], Some("m1")));
    assert_eq!(shown(&state), [("m1", "one"), ("m3", "three")]);
    assert!(state.conversation().unwrap().has_older());
}

#[test]
fn a_failed_read_keeps_the_data_and_is_retried_unless_the_core_has_nothing() {
    for (failure, retried) in [(ReadFailure::Unavailable, 1), (ReadFailure::Missing, 0)] {
        let mut state = settled(&[("m1", "hello")], None);
        state.ingest_change(batch("c.2", &[("agents", "agents", "alpha")]));
        let read = only(state.begin_reads());
        state.fail(read.id, failure);
        assert_eq!(state.agents_status(), LoadStatus::Failed(failure));
        assert_eq!(state.agents().len(), 1);
        assert_eq!(state.drain_changes(usize::MAX), [Change::Agents]);
        assert!(state.begin_reads().is_empty(), "a failed read waits for retry_failed");
        state.retry_failed();
        assert_eq!(state.begin_reads().len(), retried, "{failure:?}");
    }
}

#[test]
fn changes_are_merged_and_come_out_in_batches() {
    let mut state = ClientState::new();
    state.open_conversation(alpha());
    state.open_conversation(ConversationKey::Agent(AgentId::new("beta")));
    let reads = state.begin_reads();
    state.ingest(reads[0].id, agents(&["alpha"]));
    state.ingest(reads[1].id, no_items());
    assert_eq!(state.drain_changes(2), [Change::Conversation, Change::Agents]);
    assert!(state.has_changes());
    assert_eq!(state.drain_changes(2), [Change::Items]);
    assert!(!state.has_changes());
}

#[test]
fn an_answer_equal_to_what_is_shown_gives_the_ui_nothing_to_draw() {
    let mut state = settled(&[("m1", "hello")], None);
    state.ingest_change(batch("c.2", &[("talk", "message", "alpha")]));
    let reads = state.begin_reads();
    state.ingest(reads[0].id, agents(&["alpha"]));
    state.ingest(reads[1].id, page(&[("m1", "hello")], None));
    assert!(!state.has_changes());
}

#[test]
fn a_snapshot_never_holds_less_than_its_cursor_says() {
    let mut state = settled(&[("m1", "hello")], None);
    let saved = serde_json::to_value(state.snapshot().unwrap()).unwrap();
    let mut restored = ClientState::restore(serde_json::from_value(saved).unwrap());
    assert_eq!(shown(&restored), [("m1", "hello")]);
    assert_eq!(restored.cursor(), state.cursor());
    assert!(restored.begin_reads().is_empty(), "the change stream says what to read");

    state.ingest_change(batch("c.2", &[("talk", "message", "alpha"), ("goals", "todo", "t1")]));
    let reads = state.begin_reads();
    assert!(state.snapshot().is_none(), "the lists are behind c.2");
    state.ingest(reads[0].id, agents(&["alpha"]));
    state.ingest(reads[1].id, no_items());
    let mut behind = ClientState::restore(state.snapshot().unwrap());
    assert!(behind.conversation().is_none(), "the conversation is behind c.2");
    behind.open_conversation(alpha());
    assert_eq!(requests(&behind.begin_reads()), [latest_of_alpha(0)]);
}

#[test]
fn the_revision_goes_up_when_an_equal_answer_completes_the_snapshot() {
    let mut state = settled(&[("m1", "hello")], None);
    state.ingest_change(batch("c.2", &[("talk", "message", "alpha")]));
    let reads = state.begin_reads();
    state.ingest(reads[0].id, agents(&["alpha"]));
    let (partial, revision) = (state.snapshot().unwrap(), state.revision());
    state.ingest(reads[1].id, page(&[("m1", "hello")], None));
    assert_ne!(state.snapshot().unwrap(), partial);
    assert_ne!(state.revision(), revision);
}

fn todo(id: &str, change: impl FnOnce(&mut Value)) -> Value {
    let mut item = json!({
        "id": id, "kind": "todo", "title": "Pick a date", "state": "waiting", "detail": [], "since": 1_766_000_000,
        "line": "", "agent": "alpha", "doer": null, "on_person": true, "goal_id": null, "task_id": null,
        "conversation_id": null, "due": "2026-01-05",
        "todo": {
            "options": ["Monday", "Friday"], "recommend": "Friday", "reason": "Both are free", "material": "",
            "answer": null, "note": null, "answered_by": null, "answer_source": null, "opened_by": "agent",
            "judgement": false, "shown": true, "went_ahead": false, "endable": false, "assignedAgent": null,
            "prepared": null
        }
    });
    change(&mut item);
    item
}

#[test]
fn only_open_todos_the_owner_was_shown_wait_on_them() {
    let goal = json!({
        "id": "g1", "kind": "goal", "title": "Trip", "state": "waiting", "detail": [], "since": 1, "line": "",
        "agent": "alpha", "doer": null, "on_person": true, "goal_id": null, "task_id": null, "conversation_id": null,
        "due": null, "goal": {"purpose": null, "nowLine": "Comparing trains", "waits": [{"kind": "todo", "todo": "Pick a date"}]}
    });
    let items = json!({"items": [
        todo("waits", |_| {}),
        todo("held", |t| t["todo"]["shown"] = json!(false)),
        todo("went-ahead", |t| t["todo"]["went_ahead"] = json!(true)),
        todo("done", |t| t["state"] = json!("done")),
        todo("not-theirs", |t| t["on_person"] = json!(false)),
        goal,
    ]});
    let mut state = ClientState::new();
    let read = state.begin_reads().remove(1);
    state.ingest(read.id, Payload::Items(serde_json::from_value(items).unwrap()));
    assert_eq!(state.items().len(), 6);
    let waiting: Vec<_> = state
        .waiting()
        .map(|(item, todo)| (item.id.as_str(), todo.recommend.as_deref()))
        .collect();
    assert_eq!(waiting, [("waits", Some("Friday"))]);
}

#[test]
fn values_from_a_newer_core_do_not_blank_a_list() {
    let page: TalkPage = serde_json::from_value(json!({
        "agent": "alpha", "session_id": null, "awaiting_reset": "m0",
        "messages": [
            {"id": "m1", "role": "banner", "content": "?", "timestamp": null},
            {"id": "m2", "role": "user", "content": "[note] hi", "text": "hi", "timestamp": 2.0, "state": "resting",
             "parts": [{"type": "hologram", "depth": 3}, {"type": "file", "name": "a.txt", "media_type": "text/plain", "size": 9}]}
        ]
    }))
    .unwrap();
    assert_eq!(page.messages[0].role, Role::Other);
    assert_eq!(page.messages[1].state, Some(MessageState::Other));
    assert_eq!(page.messages[1].parts.len(), 2);
    assert_eq!(page.messages[1].shown_text(), "hi");

    let item = todo("x", |t| {
        t["kind"] = json!("ritual");
        t["state"] = json!("resting");
    });
    let item: Item = serde_json::from_value(item).unwrap();
    assert_eq!((item.state, item.detail), (ItemState::Other, ItemDetail::Other));
}
