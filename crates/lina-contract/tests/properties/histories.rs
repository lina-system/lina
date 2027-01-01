// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! Random histories of deliveries and exclusions against flat models, and the names
//! and codes that a store reads back.

use std::collections::BTreeSet;
use std::time::SystemTime;

use lina_contract::channels::*;
use lina_contract::delivery::{self, DeliveryLedger, NotificationSettings, Report, Status};
use lina_contract::{AgentId, ConversationId, OnceKey};

use crate::Random;

const CASES: u64 = 3_000;
const STEPS: usize = 60;

#[test]
fn a_report_is_out_once_at_a_time_and_ends_for_good() {
    for seed in 0..CASES {
        let random = &mut Random(seed);
        let mut ledger = DeliveryLedger::default();
        // Each report as it first came, its state and how many sends were handed out.
        let mut model: Vec<(Report, Status, usize)> = vec![];
        let mut handed = vec![];
        for step in 0..STEPS {
            if random.below(2) == 0 {
                let name = |random: &mut Random| random.pick(&["a", "b", "c"]);
                let report = Report {
                    key: OnceKey::new(name(random)).unwrap(),
                    conversation: ConversationId::new("talk").unwrap(),
                    agent: AgentId::new(name(random)).unwrap(),
                    promised_at: SystemTime::UNIX_EPOCH,
                    kind: name(random).into(),
                    text: format!("{step}"),
                };
                let settings = NotificationSettings {
                    mute_all: random.below(12) == 0,
                    muted_kinds: (0..random.below(2)).map(|_| name(random).into()).collect(),
                    muted_agents: (0..random.below(2))
                        .map(|_| AgentId::new(name(random)).unwrap())
                        .collect(),
                };
                let at = model.iter().position(|(known, ..)| known.key == report.key);
                let at = at.unwrap_or_else(|| {
                    model.push((report.clone(), Status::Ready, 0));
                    model.len() - 1
                });
                let (kept, status, sends) = &mut model[at];
                let muted = settings.mute_all
                    || settings.muted_kinds.contains(&kept.kind)
                    || settings.muted_agents.contains(&kept.agent);
                let sent = ledger.deliver(report, &settings);
                assert_eq!(sent.is_some(), *status == Status::Ready && !muted, "{seed}");
                if *status == Status::Ready {
                    *status = if muted {
                        Status::Muted
                    } else {
                        Status::OutcomeUnknown
                    };
                }
                if let Some(sent) = sent {
                    *sends += 1;
                    handed.push((sent, at, *sends));
                }
            } else if !handed.is_empty() {
                let (sent, at, number) = &handed[random.below(handed.len())];
                let (_, status, sends) = &mut model[*at];
                let counts = *status == Status::OutcomeUnknown && number == sends;
                let (receipt, next) = match random.below(3) {
                    0 => (delivery::Receipt::Received, Status::Sent),
                    _ => (delivery::Receipt::NotReceived, Status::Ready),
                };
                assert_eq!(ledger.reconcile(sent, receipt), counts, "{seed}");
                if counts {
                    *status = next;
                }
            }
            for (report, status, _) in &model {
                assert_eq!(ledger.report(&report.key), Some(report), "{seed}");
                assert_eq!(ledger.status(&report.key), Some(*status), "{seed}");
            }
        }
    }
}

#[test]
fn a_message_has_one_name_and_no_two_messages_share_it() {
    // Names that read the same when they are put together.
    let parts = [
        "a", "aa", "1:a", "1", ":", "01:a", "한", " a", "a ", "2:", "😀",
    ];
    let mut names = BTreeSet::new();
    let uid = |source: &str, room: &str, id: &str| MessageUid {
        room: RoomKey::new(SourceId::new(source).unwrap(), RoomId::new(room).unwrap()),
        native_id: NativeId::new(id).unwrap(),
    };
    for source in parts {
        for room in parts {
            for id in parts {
                let uid = uid(source, room, id);
                let name = uid.to_string();
                assert_eq!(name.parse(), Ok(uid), "{name}");
                for sign in ["+", "0", " "] {
                    assert!(format!("{sign}{name}").parse::<MessageUid>().is_err());
                }
                assert!(names.insert(name));
            }
        }
    }
    assert_eq!(names.len(), parts.len().pow(3));
    for seed in 0..300_000 {
        let random = &mut Random(seed);
        let pieces = [
            "0",
            "1",
            "2",
            "3",
            "+",
            ":",
            "a",
            "한",
            "-",
            "\0",
            " ",
            "99999999999999999999",
        ];
        let text: String = (0..random.below(9)).map(|_| random.pick(&pieces)).collect();
        if let Ok(uid) = text.parse::<MessageUid>() {
            assert_eq!(uid.to_string(), text, "{seed}");
        }
    }
}

#[test]
fn a_message_keeps_its_text_without_nul() {
    for seed in 0..50_000 {
        let random = &mut Random(seed);
        let body = random.text(12);
        let name = (random.below(2) == 0).then(|| random.text(4));
        let times = [1, 2, i64::MAX, 0, -1, 400_000_000];
        let (timestamp_us, now_us) = (random.pick(&times), random.pick(&times));
        let draft = MessageDraft {
            room: RoomKey::new(SourceId::new("s").unwrap(), RoomId::new("r").unwrap()),
            room_name: name.clone(),
            native_id: NativeId::new("1").unwrap(),
            author: Author {
                id: AuthorId::new("u").unwrap(),
                name: name.clone(),
            },
            timestamp_us,
            edited_us: (random.below(2) == 0).then_some(1),
            body: body.clone(),
            attachments: vec![Attachment {
                name: body.clone(),
                kind: name.clone(),
                size: None,
            }],
        };
        let latest = i128::from(now_us) + 300_000_000;
        let fits = timestamp_us > 0
            && i128::from(timestamp_us) <= latest
            && (draft.edited_us.is_none() || latest >= 1);
        let message = ChannelMessage::new(draft, now_us);
        assert_eq!(message.is_ok(), fits, "{seed}");
        let Ok(message) = message else { continue };
        let clean = |text: &String| text.chars().filter(|c| *c != '\0').collect::<String>();
        let (body, name) = (clean(&body), name.as_ref().map(clean));
        assert_eq!(
            (&message.body, &message.attachments[0].name),
            (&body, &body),
            "{seed}"
        );
        for kept in [
            &message.room_name,
            &message.author.name,
            &message.attachments[0].kind,
        ] {
            assert_eq!(*kept, name, "{seed}");
        }
        // The latest time there is has an original too.
        let original = message
            .original(Holder::Owner, SystemTime::UNIX_EPOCH)
            .original;
        assert!(original.observed_at > SystemTime::UNIX_EPOCH);
    }
}

#[test]
fn an_exclusion_covers_its_source_or_its_room_and_nothing_else() {
    let sources = ["a", "b"].map(|name| SourceId::new(name).unwrap());
    let rooms = ["1", "2"].map(|name| RoomId::new(name).unwrap());
    for seed in 0..CASES {
        let random = &mut Random(seed);
        let mut policy = ChannelExclusionPolicy::default();
        let mut model: Vec<Exclusion> = vec![];
        for _ in 0..STEPS {
            let source = random.pick(&sources);
            let exclusion = match random.below(2) {
                0 => Exclusion::Source(source),
                _ => Exclusion::Room(RoomKey::new(source, random.pick(&rooms))),
            };
            let known = model.contains(&exclusion);
            if random.below(2) == 0 {
                assert_eq!(policy.exclude(exclusion.clone()), !known, "{seed}");
                if !known {
                    model.push(exclusion);
                }
            } else {
                assert_eq!(policy.include(&exclusion), known, "{seed}");
                model.retain(|other| *other != exclusion);
            }
            assert_eq!(policy.exclusions().count(), model.len(), "{seed}");
            assert!(
                policy.exclusions().all(|one| model.contains(&one)),
                "{seed}"
            );
            for source in &sources {
                let whole = model.contains(&Exclusion::Source(source.clone()));
                assert_eq!(policy.allows_source(source), !whole, "{seed}");
                let mut of_source = vec![];
                for room in &rooms {
                    let key = RoomKey::new(source.clone(), room.clone());
                    let out = model.contains(&Exclusion::Room(key.clone()));
                    assert_eq!(policy.allows(&key), !whole && !out, "{seed}");
                    of_source.extend(out.then_some(room));
                }
                assert!(policy.rooms_of(source).eq(of_source), "{seed}");
            }
        }
    }
}

#[test]
fn a_stored_code_of_a_pass_reads_back() {
    use PassCode::*;
    let all = [
        AuthExpired,
        CredentialMissing,
        GrantRefused,
        RateLimited,
        Unavailable,
        Other,
        NotStarted,
        TimedOut,
        Truncated,
        Malformed,
        TooLarge,
        UnsupportedVersion,
        WrongSource,
    ];
    for code in all {
        assert_eq!(PassCode::parse(code.as_str()), Some(code));
        assert_eq!(PassCode::parse(&code.as_str().to_uppercase()), None);
    }
    let names: BTreeSet<_> = all.iter().map(|code| code.as_str()).collect();
    assert_eq!(names.len(), all.len());
}
