// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! What the core does most with this crate, at the size of real use and without a store or a network:
//! `cargo test --manifest-path crates/Cargo.toml --locked --release -p lina-contract --bench hot_paths -- --nocapture`
//! A plain `cargo test` leaves it out.
//!
//! Every result is checked, so no time is for skipped work.

use std::hint::black_box;
use std::time::{Duration, Instant};

use lina_contract::backend::*;
use lina_contract::channels::*;
use lina_contract::digest::sha256;
use lina_contract::hex::{hex, unhex};
use lina_contract::json::Json;
use lina_contract::outward::id::{AgentId, TaskId};
use lina_contract::outward::{ActKind, Voice};

const ROUNDS: usize = 15;
const MESSAGES: usize = 10_000;
const IDS: usize = 10_000;
const FILE_BYTES: usize = 10 << 20;

fn measure<T>(name: &str, mut work: impl FnMut() -> T, right: impl Fn(&T) -> bool) {
    let mut times: Vec<Duration> = (0..ROUNDS)
        .map(|_| {
            let begin = Instant::now();
            let result = black_box(work());
            let time = begin.elapsed();
            assert!(right(&result), "{name}");
            time
        })
        .collect();
    times.sort();
    let (min, median, max) = (times[0], times[ROUNDS / 2], times[ROUNDS - 1]);
    println!("{name:<44} {median:>9.2?}  ({min:.2?} to {max:.2?})");
}

/// A line as a collector plugin writes it.
fn line(n: usize) -> String {
    let text =
        "내일 회의는 3시로 옮겼어요. See \\\"plan\\\" at https://example.com/a?b=1\\n".repeat(3);
    format!(
        r#"{{"type":"message","room":"room-{}","room_name":"팀 대화","native_id":"{n}","author":{{"id":"user-{}","name":"민아"}},"timestamp_us":{},"edited_us":null,"body":"{text}","attachments":[]}}"#,
        n % 50,
        n % 200,
        1_700_000_000_000_000 + n,
    )
}

/// The same checks that the collector makes of every line.
fn message(line: &str) -> ChannelMessage {
    let line = Json::parse(line).unwrap();
    let text = |name| line.get(name).and_then(Json::text).unwrap();
    let source = SourceId::new("slack/team").unwrap();
    let author = line.get("author").unwrap();
    let Some(Json::Int(timestamp_us)) = line.get("timestamp_us") else {
        panic!("no time")
    };
    let draft = MessageDraft {
        room: RoomKey::new(source, RoomId::new(text("room")).unwrap()),
        room_name: Some(text("room_name").into()),
        native_id: NativeId::new(text("native_id")).unwrap(),
        author: Author {
            id: AuthorId::new(author.text_at(&["id"]).unwrap()).unwrap(),
            name: author.text_at(&["name"]).map(Into::into),
        },
        timestamp_us: *timestamp_us,
        edited_us: None,
        body: text("body").into(),
        attachments: vec![],
    };
    ChannelMessage::new(draft, i64::MAX).unwrap()
}

fn mail() -> (ApprovedSend, ReceiverRecord) {
    let file = MailFile {
        name: "plan.pdf".into(),
        mime: "application/pdf".into(),
        bytes: (0..FILE_BYTES).map(|i| (i * 31) as u8).collect(),
    };
    let body = "The plan is attached.\n".repeat(50);
    let act = OutwardAct {
        kind: ActKind::Send,
        task: TaskId::new("task").unwrap(),
        agent: AgentId::new("lina").unwrap(),
        voice: Voice::Owner,
        account: AccountId::new("jun@example.com").unwrap(),
        target: TargetId::new("mail").unwrap(),
        recipients: [RecipientId::new("mina@example.com").unwrap()].into(),
        subject: "Plan".into(),
        body: ContentDigest(sha256(body.as_bytes())),
        attachments: vec![file.approved()],
        material: None,
    };
    let send = ApprovedSend {
        id: Uuid::derived("mail", Uuid::NIL, 1),
        subject: act.subject.clone(),
        body: body.clone(),
        attachments: vec![file.clone()],
        started_at: 0,
        act,
    };
    let record = ReceiverRecord {
        message_id: send.message_id(),
        account: send.act.account.clone(),
        recipients: send.act.recipients.clone(),
        subject: send.subject.clone(),
        body,
        attachments: vec![file],
    };
    (send, record)
}

#[test]
fn hot_paths() {
    println!(
        "{:<44} {:>9}  (min to max of {ROUNDS} rounds)",
        "", "median"
    );
    let lines: Vec<_> = (0..MESSAGES).map(line).collect();
    measure(
        "collect a pass of 10,000 messages",
        || lines.iter().map(|line| message(line)).collect::<Vec<_>>(),
        |all| all.len() == MESSAGES && all[7].body.contains("\"plan\""),
    );
    let page = Json::List(
        lines
            .iter()
            .map(|line| Json::parse(line).unwrap())
            .collect(),
    );
    let written = page.to_string();
    measure(
        "write 10,000 messages as JSON",
        || page.to_string(),
        |text| *text == written,
    );
    for fields in [1_000, 20_000] {
        let object: Vec<_> = (0..fields).map(|n| format!("\"key-{n}\":{n}")).collect();
        let object = format!("{{{}}}", object.join(","));
        measure(
            &format!(
                "read an object of {fields} fields ({} KB)",
                object.len() / 1000
            ),
            || Json::parse(&object),
            |read| {
                read.as_ref()
                    .is_some_and(|read| read.get("key-999").is_some())
            },
        );
    }

    let (send, record) = mail();
    measure(
        "check a mail of 10 MiB before it goes out",
        || send.is_as_approved(),
        |same| *same,
    );
    measure(
        "compare it with the receiver's record",
        || send.compare(&record),
        |found| *found == Finding::Accepted,
    );

    let ids: Vec<_> = (0..IDS as u64)
        .map(|n| Uuid::derived("id", Uuid::NIL, n))
        .collect();
    let texts: Vec<_> = ids.iter().map(Uuid::to_string).collect();
    measure(
        "derive 10,000 ids",
        || {
            (0..IDS as u64)
                .map(|n| Uuid::derived("id", Uuid::NIL, n))
                .collect::<Vec<_>>()
        },
        |all| *all == ids,
    );
    measure(
        "write 10,000 ids",
        || ids.iter().map(Uuid::to_string).collect::<Vec<_>>(),
        |all| *all == texts,
    );
    measure(
        "read 10,000 ids",
        || {
            texts
                .iter()
                .map(|text| Uuid::parse(text))
                .collect::<Option<Vec<_>>>()
        },
        |all| all.as_ref() == Some(&ids),
    );
    let hashes: Vec<_> = ids.iter().map(|id| sha256(&id.bytes())).collect();
    let digits: Vec<_> = hashes.iter().map(|hash| hex(hash)).collect();
    measure(
        "write 10,000 hashes",
        || hashes.iter().map(|hash| hex(hash)).collect::<Vec<_>>(),
        |all| *all == digits,
    );
    measure(
        "read 10,000 hashes",
        || {
            digits
                .iter()
                .map(|text| unhex(text))
                .collect::<Option<Vec<_>>>()
        },
        |all| all.as_ref() == Some(&hashes),
    );
}
