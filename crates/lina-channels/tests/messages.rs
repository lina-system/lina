// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! From collector lines to search, for outside plugins and the Discord and Messages readers.

use std::time::{Duration, SystemTime};

use lina_channels::sdk::*;

const NOW: i64 = 1_800_000_000_000_000;
const HEADER: &str = r#"{"type":"batch","version":1,"source":"example/owner"}"#;
const OK: &str = r#"{"type":"status","status":"ok"}"#;

fn source(id: &str) -> SourceId {
    SourceId::new(id).unwrap()
}

fn room(id: &str) -> RoomKey {
    RoomKey::new(source("example/owner"), RoomId::new(id).unwrap())
}

fn line(room: &str, id: &str, at: i64, body: &str) -> String {
    format!(
        r#"{{"type":"message","room":"{room}","native_id":"{id}","author":{{"id":"u1","name":"Mina Kim"}},"timestamp_us":{at},"body":"{body}"}}"#
    )
}

fn read_with(policy: &ChannelExclusionPolicy, lines: &[&str]) -> PluginBatch {
    let text = lines.join("\n");
    read_plugin_batch(text.as_bytes(), &source("example/owner"), policy, NOW)
}

fn read(lines: &[&str]) -> PluginBatch {
    read_with(&ChannelExclusionPolicy::default(), lines)
}

fn store_of(lines: &[&str]) -> MemoryChannelStore {
    let batch = read(&[&[HEADER], lines, &[OK]].concat());
    assert_eq!(batch.status, PassStatus::Complete);
    let mut store = MemoryChannelStore::new(Holder::Owner);
    store.ingest(batch.messages, received(1)).unwrap();
    store
}

fn received(seconds: u64) -> SystemTime {
    SystemTime::UNIX_EPOCH + Duration::from_secs(seconds)
}

fn ids(messages: &[StoredMessage]) -> Vec<&str> {
    messages
        .iter()
        .map(|stored| stored.message.native_id.as_str())
        .collect()
}

fn found(store: &MemoryChannelStore, query: SearchQuery) -> Vec<String> {
    ids(&store.search(&query).unwrap().messages)
        .into_iter()
        .map(str::to_owned)
        .collect()
}

#[test]
fn the_documented_batch_is_read_in_full() {
    let batch = read(&[include_str!("fixtures/plugin-batch.jsonl")]);
    assert_eq!(batch.status, PassStatus::Complete);
    assert_eq!(batch.cursor.as_deref(), Some("2"));
    let message = &batch.messages[1];
    assert_eq!(message.timestamp_us, 1_700_000_060_000_000);
    assert_eq!(message.attachments[0].name, "plan.pdf");
    assert_eq!(message.attachments[0].size, Some(2048));
}

#[test]
fn a_message_collected_again_is_stored_once_and_only_a_later_edit_replaces_it() {
    let edit = |at: i64, body: &str| {
        line("a", "1", 10, body).replace(
            r#""timestamp_us":10"#,
            &format!(r#""timestamp_us":10,"edited_us":{at}"#),
        )
    };
    let mut store = store_of(&[&line("a", "1", 10, "first")]);
    let mut pass = |lines: &[&str]| {
        let batch = read(&[&[HEADER], lines, &[OK]].concat());
        store.ingest(batch.messages, received(99)).unwrap()
    };
    // The same id in another room is another message.
    let again = pass(&[&line("a", "1", 10, "first"), &line("b", "1", 10, "other")]);
    assert_eq!((again.stored, again.duplicate), (1, 1));
    let edits = pass(&[&edit(30, "third"), &edit(20, "second")]);
    assert_eq!((edits.revised, edits.duplicate), (1, 1));

    let page = store.recent_messages(Some(&room("a")), 10).unwrap();
    assert_eq!(page.messages.len(), 1);
    assert_eq!(page.messages[0].message.body, "third");
    assert_eq!(page.messages[0].original.original.revision, "edited:30");

    let other = store.recent_messages(Some(&room("b")), 10).unwrap();
    let original = &other.messages[0].original;
    assert_eq!(original.room.as_str(), "b");
    assert_eq!(original.original.instance, "example/owner");
    assert_eq!(original.original.received_at, received(99));
}

#[test]
fn a_uid_is_stable_and_distinct_ids_never_share_one() {
    let uid = |source_id: &str, room: &str, id: &str| MessageUid {
        room: RoomKey::new(source(source_id), RoomId::new(room).unwrap()),
        native_id: NativeId::new(id).unwrap(),
    };
    // Stored references depend on this form.
    assert_eq!(uid("d/1", "방", "7").to_string(), "3:d/13:방7");
    assert_ne!(
        uid("d", "1", "23").to_string(),
        uid("d", "12", "3").to_string()
    );
    let tricky = uid("a1:b", "2:c", ":9");
    assert_eq!(tricky.to_string().parse(), Ok(tricky));
    for broken in ["", "3:d/1", "03:d/13:방7", "9:d", "3:d/12:방7"] {
        assert!(broken.parse::<MessageUid>().is_err(), "{broken}");
    }
}

#[test]
fn excluded_rooms_are_dropped_on_collection() {
    let mut policy = ChannelExclusionPolicy::default();
    assert!(policy.exclude(Exclusion::Room(room("private"))));
    let request = PluginRequest::new(source("example/owner"), None, &policy).unwrap();
    assert_eq!(
        request.to_line(),
        "{\"type\":\"read\",\"version\":1,\"source\":\"example/owner\",\"cursor\":null,\"excluded_rooms\":[\"private\"]}\n"
    );
    let batch = read_with(
        &policy,
        &[
            HEADER,
            &line("private", "1", 10, "x"),
            &line("open", "2", 10, "y"),
            OK,
        ],
    );
    assert_eq!((batch.messages.len(), batch.excluded), (1, 1));
    assert_eq!(batch.messages[0].room, room("open"));

    policy.exclude(Exclusion::Source(source("example/owner")));
    assert_eq!(
        PluginRequest::new(source("example/owner"), None, &policy),
        None
    );
}

#[test]
fn excluding_after_collection_hides_every_read_at_once() {
    let lines = [
        line("private", "1", 10, "plan"),
        line("private", "2", 20, "plan"),
        line("open", "3", 30, "plan"),
    ];
    let mut store = store_of(&lines.each_ref().map(String::as_str));
    let hidden = MessageUid {
        room: room("private"),
        native_id: NativeId::new("1").unwrap(),
    };
    let plan = || SearchQuery {
        text: "plan".into(),
        ..SearchQuery::default()
    };
    assert!(store.room_context(&hidden, 1, 1).unwrap().is_some());

    for (exclusion, left) in [
        (Exclusion::Room(room("private")), vec!["3"]),
        (Exclusion::Source(source("example/owner")), vec![]),
    ] {
        assert!(store.exclude(exclusion.clone()).unwrap());
        assert_eq!(found(&store, plan()), left);
        assert_eq!(ids(&store.recent_messages(None, 9).unwrap().messages), left);
        assert_eq!(store.list_rooms().unwrap().len(), left.len());
        assert_eq!(store.room_context(&hidden, 1, 1).unwrap(), None);
        let direct = store.recent_messages(Some(&room("private")), 9).unwrap();
        assert_eq!((direct.messages.len(), direct.more), (0, false));
        // A pass that began before the exclusion brings nothing in either.
        let late = read(&[HEADER, &line("private", "4", 40, "plan"), OK]);
        let report = store.ingest(late.messages, received(2)).unwrap();
        assert_eq!((report.stored, report.excluded), (0, 1));
        assert!(store.include(&exclusion).unwrap());
        assert_eq!(found(&store, plan()), ["3", "2", "1"]);
    }
}

#[test]
fn search_combines_its_filters_and_says_when_it_stops_early() {
    let store = store_of(&[
        &line("a", "1", 10, "Launch on Friday"),
        &line("a", "2", 20, "friday LAUNCH moved"),
        &line("b", "3", 30, "launch"),
        r#"{"type":"message","room":"b","native_id":"4","author":{"id":"u2"},"timestamp_us":40,"body":"","attachments":[{"name":"launch.pdf"}]}"#,
    ]);
    let query = |change: fn(&mut SearchQuery)| {
        let mut query = SearchQuery {
            text: "launch".into(),
            ..SearchQuery::default()
        };
        change(&mut query);
        query
    };
    for (query, expected) in [
        (query(|_| ()), vec!["4", "3", "2", "1"]),
        (query(|q| q.text = "FRIDAY launch".into()), vec!["2", "1"]),
        (query(|q| q.room = Some(room("b"))), vec!["4", "3"]),
        (query(|q| q.source = Some(source("example/x"))), vec![]),
        (
            query(|q| q.author = Some("mina".into())),
            vec!["3", "2", "1"],
        ),
        (query(|q| q.author = Some("u2".into())), vec!["4"]),
        (
            query(|q| (q.since_us, q.until_us) = (Some(20), Some(40))),
            vec!["3", "2"],
        ),
    ] {
        assert_eq!(found(&store, query.clone()), expected, "{query:?}");
    }
    let page = store.search(&query(|q| q.limit = 3)).unwrap();
    assert_eq!((page.messages.len(), page.more), (3, true));
    assert!(!store.search(&query(|q| q.limit = 4)).unwrap().more);

    let rooms = store.list_rooms().unwrap();
    assert_eq!(rooms[0].key, room("b"));
    assert_eq!((rooms[0].messages, rooms[0].latest_us), (2, 40));
}

#[test]
fn context_stays_in_the_room_and_in_order() {
    // Two messages share a time. `9` was sent before `10`.
    let store = store_of(&[
        &line("a", "10", 20, "x"),
        &line("a", "9", 20, "x"),
        &line("b", "7", 20, "x"),
        &line("a", "8", 10, "x"),
        &line("a", "11", 30, "x"),
    ]);
    let uid = MessageUid {
        room: room("a"),
        native_id: NativeId::new("10").unwrap(),
    };
    let context = store.room_context(&uid, 9, 9).unwrap().unwrap();
    assert_eq!(ids(&context.before), ["8", "9"]);
    assert_eq!(context.message.message.uid(), uid);
    assert_eq!(ids(&context.after), ["11"]);
    let near = store.room_context(&uid, 1, 0).unwrap().unwrap();
    assert_eq!((ids(&near.before), ids(&near.after)), (vec!["9"], vec![]));
}

#[test]
fn an_expired_sign_in_a_partial_pass_and_an_empty_one_stay_apart() {
    let message = line("a", "1", 10, "x");
    let expired = r#"{"type":"status","status":"failed","code":"auth_expired","cursor":"9","detail":"s3cret"}"#;
    let limited = r#"{"type":"status","status":"partial","code":"rate_limited","cursor":"9"}"#;
    let leaky = r#"{"type":"status","status":"failed","code":"401 for s3cret"}"#;
    let wrong_source = HEADER.replace("owner", "other");
    let newer = HEADER.replace(":1,", ":2,");
    use PassStatus::{Complete, Failed, Partial};
    for (lines, status, cursor) in [
        (vec![HEADER, OK], Complete, None),
        (vec![HEADER, expired], Failed(PassCode::AuthExpired), None),
        (
            vec![HEADER, &message, expired],
            Partial(PassCode::AuthExpired),
            None,
        ),
        (
            vec![HEADER, &message, limited],
            Partial(PassCode::RateLimited),
            Some("9"),
        ),
        (vec![HEADER, leaky], Failed(PassCode::Other), None),
        (vec![HEADER, &message], Partial(PassCode::Truncated), None),
        (vec![HEADER], Failed(PassCode::Truncated), None),
        (vec![], Failed(PassCode::Truncated), None),
        (
            vec![HEADER, "not json", &message, OK],
            Partial(PassCode::Malformed),
            None,
        ),
        (vec![HEADER, "[]", OK], Failed(PassCode::Malformed), None),
        (vec![&message, OK], Failed(PassCode::Malformed), None),
        (
            vec![&wrong_source, &message, OK],
            Failed(PassCode::WrongSource),
            None,
        ),
        (
            vec![&newer, &message, OK],
            Failed(PassCode::UnsupportedVersion),
            None,
        ),
    ] {
        let batch = read(&lines);
        assert_eq!(batch.status, status, "{lines:?}");
        assert_eq!(batch.cursor.as_deref(), cursor, "{lines:?}");
        assert!(!format!("{batch:?}").contains("s3cret"));
    }
    assert!(PassCode::AuthExpired.needs_sign_in());
    assert!(!PassCode::RateLimited.needs_sign_in());

    // Only the complete pass counts as good.
    let mut pass = ChannelPass::new("example", "core");
    read(&[HEADER, expired]).record_in(&mut pass, received(1));
    assert_eq!(pass.latest_good(), None);
    assert_eq!(pass.latest_failed().unwrap().code, "auth_expired");
    read(&[HEADER, OK]).record_in(&mut pass, received(2));
    assert_eq!(pass.latest_good().unwrap().items, ItemCount::Count(0));
}

#[test]
fn oversized_input_is_bounded_and_never_reported_as_complete() {
    let long = "x".repeat(MAX_LINE_BYTES + 1);
    let batch = read(&[HEADER, &long, &line("a", "1", 10, "x"), OK]);
    assert_eq!((batch.messages.len(), batch.rejected), (1, 1));
    assert_eq!(batch.status, PassStatus::Partial(PassCode::Malformed));

    let many: Vec<_> = (0..=MAX_MESSAGES)
        .map(|id| line("a", &id.to_string(), 10, "x"))
        .collect();
    let mut lines = vec![HEADER];
    lines.extend(many.iter().map(String::as_str));
    lines.push(OK);
    let batch = read(&lines);
    assert_eq!(batch.messages.len(), MAX_MESSAGES);
    assert_eq!(batch.status, PassStatus::Partial(PassCode::TooLarge));

    // Blank lines hold no message, but they do use up the batch.
    let blank = format!("{}\n", " ".repeat(MAX_LINE_BYTES - 1));
    let batch = read(&[HEADER, &blank.repeat(MAX_BATCH_BYTES / MAX_LINE_BYTES), OK]);
    assert_eq!(batch.status, PassStatus::Failed(PassCode::TooLarge));
}

#[test]
fn a_message_that_mentions_a_password_is_kept_as_written_and_found() {
    let store = store_of(&[&line(
        "a",
        "1",
        10,
        r"pass\u0000word: hunter2 for the router",
    )]);
    let page = store.recent_messages(None, 1).unwrap();
    // PostgreSQL text cannot hold a NUL.
    let body = &page.messages[0].message.body;
    assert_eq!(body, "password: hunter2 for the router");
    // A log still shows no text of a message.
    assert!(!format!("{page:?}").contains("router"));
    let query = SearchQuery {
        text: "hunter2".into(),
        ..SearchQuery::default()
    };
    assert_eq!(found(&store, query), ["1"]);
}

#[test]
fn discord_lines_become_messages_and_impossible_times_are_refused() {
    let line = |id: &str, channel: &str, at: &str| {
        format!(
            r#"{{"id":"{id}","type":0,"channel_id":"{channel}","timestamp":"{at}","edited_timestamp":null,"content":"hello","author":{{"id":"77","username":"mina","global_name":"Mina"}},"attachments":[{{"id":"5","filename":"a.png","content_type":"image/png","size":12,"url":"https://cdn.example/a?hm=signed"}}]}}"#
        )
    };
    let day = "2024-02-29T12:00:00.123000+00:00";
    let lines = [
        line("101", "9", day),
        line("101", "9", day),
        line("102", "9", "2024-02-30T12:00:00+00:00"),
        // A few minutes ahead is clock drift, a day is not.
        line("103", "9", "2027-01-15T08:04:00+00:00"),
        line("104", "9", "2027-01-16T08:00:00+00:00"),
        line("105", "8", day),
        r#"{"message":"401: Unauthorized","code":0}"#.to_owned(),
    ]
    .join("\r\n");
    let discord = source("discord/owner");
    let mut policy = ChannelExclusionPolicy::default();
    policy.exclude(Exclusion::Room(RoomKey::new(
        discord.clone(),
        RoomId::new("8").unwrap(),
    )));
    let batch = read_discord_jsonl(lines.as_bytes(), &discord, &policy, NOW);
    assert_eq!(batch.status, PassStatus::Partial(PassCode::Malformed));
    assert_eq!((batch.rejected, batch.excluded), (3, 1));

    let mut store = MemoryChannelStore::new(Holder::Owner);
    let report = store.ingest(batch.messages, received(1)).unwrap();
    assert_eq!((report.stored, report.duplicate), (2, 1));
    let page = store.recent_messages(None, 9).unwrap();
    assert_eq!(ids(&page.messages), ["103", "101"]);
    let message = &page.messages[1].message;
    assert_eq!(message.timestamp_us, 1_709_208_000_123_000);
    assert_eq!(message.author.name.as_deref(), Some("Mina"));
    assert_eq!(
        message.attachments,
        [Attachment {
            name: "a.png".into(),
            kind: Some("image/png".into()),
            size: Some(12),
        }]
    );
}

#[test]
fn exported_messages_rows_become_messages_without_reactions_and_group_events() {
    let mac = source("imessage/owner");
    let read = |lines: &str, policy: &ChannelExclusionPolicy| {
        read_imessage_jsonl(lines.as_bytes(), &mac, policy, NOW)
    };
    let open = ChannelExclusionPolicy::default();
    let row = |guid: &str, fields: &str| {
        format!(
            r#"{{"guid":"{guid}","chat_guid":"SMS;-;+15550100","handle":"+15550100","date":730900800{fields}}}"#
        )
    };
    let documented = read(include_str!("fixtures/imessage.jsonl"), &open);
    assert_eq!(documented.status, PassStatus::Complete);
    let [first, second] = &documented.messages[..] else {
        panic!("two messages");
    };
    assert_eq!(first.timestamp_us, 1_709_208_000_123_456);
    assert_eq!(first.author.id.as_str(), "+15550100");
    assert_eq!(first.room_name.as_deref(), Some("Team"));
    assert_eq!(second.author.id.as_str(), "me");
    assert_eq!(second.body, "Here is the plan");
    assert_eq!(second.edited_us, Some(1_709_208_100_000_000));
    assert_eq!(
        second.attachments,
        [Attachment {
            name: "plan.pdf".into(),
            kind: Some("application/pdf".into()),
            size: Some(2048),
        }]
    );

    // What is no message leaves the pass complete.
    let lines = [
        row("1", r#","text":"Loved it","associated_message_type":2000"#),
        row("2", r#","text":null,"associated_message_type":3001"#),
        row("3", r#","text":null,"item_type":2"#),
        row(
            "4",
            r#","text":"\ufffc","attachments":[{"filename":"~/Library/a/IMG 1.heic","uti":"public.heic"},{"transfer_name":"x.pluginPayloadAttachment"}]"#,
        ),
    ];
    let batch = read(&lines.join("\n"), &open);
    assert_eq!(batch.status, PassStatus::Complete);
    assert_eq!((batch.messages.len(), batch.rejected), (1, 0));
    assert_eq!(batch.messages[0].body, "");
    let names: Vec<_> = batch.messages[0]
        .attachments
        .iter()
        .map(|a| &a.name)
        .collect();
    assert_eq!(names, ["IMG 1.heic"]);

    // A row whose text the export missed is not an empty message.
    let missed = read(&row("5", r#","text":null"#), &open);
    assert_eq!(missed.status, PassStatus::Failed(PassCode::Malformed));
    let undated = read(&row("5", r#","text":"x""#).replace("730900800", "0"), &open);
    assert_eq!(undated.rejected, 1);

    // An unsent message takes the text of the earlier pass with it.
    let mut store = MemoryChannelStore::new(Holder::Owner);
    for fields in [
        r#","text":"regret""#,
        r#","text":null,"date_retracted":730900900"#,
    ] {
        store
            .ingest(read(&row("6", fields), &open).messages, received(1))
            .unwrap();
    }
    let page = store.recent_messages(None, 9).unwrap();
    assert_eq!(
        (ids(&page.messages), &*page.messages[0].message.body),
        (vec!["6"], "")
    );

    let mut policy = ChannelExclusionPolicy::default();
    policy.exclude(Exclusion::Room(RoomKey::new(
        mac.clone(),
        RoomId::new("SMS;-;+15550100").unwrap(),
    )));
    let batch = read(&row("7", r#","text":"x""#), &policy);
    assert_eq!((batch.messages.len(), batch.excluded), (0, 1));
}

#[cfg(unix)]
mod process {
    use super::*;

    fn collect(script: &str, timeout: Duration) -> PluginBatch {
        let policy = ChannelExclusionPolicy::default();
        let request =
            PluginRequest::new(source("example/owner"), Some("c1".into()), &policy).unwrap();
        PluginCommand {
            program: "/bin/sh".into(),
            args: vec!["-c".into(), script.into()],
            pass_env: vec![],
            timeout,
        }
        .collect(&request, &policy, NOW)
    }

    #[test]
    fn a_plugin_program_gets_the_request_and_no_environment() {
        // It answers with the request's cursor and, if it could see it, HOME.
        let script = format!(
            r#"read -r request
            case "$request" in *'"cursor":"c1"'*) next=c2 ;; esac
            echo 's3cret' >&2
            echo '{HEADER}'
            echo '{}'
            echo "{{\"type\":\"status\",\"status\":\"ok\",\"cursor\":\"$next$HOME\"}}"
            exit 3"#,
            line("a", "1", 10, "hello")
        );
        let batch = collect(&script, Duration::from_secs(30));
        assert_eq!(batch.status, PassStatus::Complete);
        assert_eq!(batch.cursor.as_deref(), Some("c2"));
        assert_eq!(batch.messages.len(), 1);
    }

    #[test]
    fn a_timeout_keeps_what_arrived_and_ends_the_programs_a_plugin_started() {
        // The subprocess holds the output open after the shell is gone.
        let mark = std::env::temp_dir().join(format!("lina-plugin-{}", std::process::id()));
        let script = format!(
            "echo '{HEADER}'; echo '{}'; (sleep 2; echo late > '{}'); :",
            line("a", "1", 10, "hello"),
            mark.display()
        );
        let begun = std::time::Instant::now();
        let batch = collect(&script, Duration::from_secs(1));
        assert_eq!(batch.status, PassStatus::Partial(PassCode::TimedOut));
        assert_eq!(batch.messages.len(), 1);
        std::thread::sleep(Duration::from_secs(3).saturating_sub(begun.elapsed()));
        assert!(!mark.exists());
    }

    #[test]
    fn a_plugin_that_hangs_or_cannot_start_is_a_failed_pass() {
        let hanging = format!(
            "echo '{HEADER}'; echo '{}'; exec sleep 60",
            line("a", "1", 10, "hello")
        );
        let batch = collect(&hanging, Duration::from_secs(1));
        assert_eq!(batch.status, PassStatus::Partial(PassCode::TimedOut));
        assert_eq!(batch.messages.len(), 1);

        let policy = ChannelExclusionPolicy::default();
        let request = PluginRequest::new(source("example/owner"), None, &policy).unwrap();
        let missing = PluginCommand {
            program: "/nonexistent/plugin".into(),
            args: vec![],
            pass_env: vec![],
            timeout: Duration::from_secs(1),
        };
        assert_eq!(
            missing.collect(&request, &policy, NOW).status,
            PassStatus::Failed(PassCode::NotStarted)
        );
    }
}
