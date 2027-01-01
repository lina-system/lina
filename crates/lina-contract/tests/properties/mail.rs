// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! An approved mail stays itself however a server rewrites it, and nothing else passes for it.

use lina_contract::backend::*;
use lina_contract::digest::sha256;
use lina_contract::outward::id::{AgentId, TaskId};
use lina_contract::outward::{ActKind, Voice};

use crate::Random;

const KINDS: [&str; 3] = ["application/pdf", "text/plain", "image/png"];

fn file(random: &mut Random) -> MailFile {
    MailFile {
        name: random.pick(&["plan", "계획", "plan "]).into(),
        mime: random.pick(&KINDS).into(),
        bytes: (0..random.below(4))
            .map(|_| random.below(2) as u8)
            .collect(),
    }
}

fn send(random: &mut Random) -> ApprovedSend {
    let attachments: Vec<_> = (0..random.below(4)).map(|_| file(random)).collect();
    let (subject, body) = (random.text(6), random.text(10));
    let act = OutwardAct {
        kind: ActKind::Send,
        task: TaskId::new("task").unwrap(),
        agent: AgentId::new("lina").unwrap(),
        voice: Voice::Owner,
        account: AccountId::new("jun@example.com").unwrap(),
        target: TargetId::new("mail").unwrap(),
        recipients: [RecipientId::new("mina@example.com").unwrap()].into(),
        subject: subject.clone(),
        body: ContentDigest(sha256(body.as_bytes())),
        attachments: attachments.iter().map(MailFile::approved).collect(),
        material: None,
    };
    ApprovedSend {
        id: Uuid::derived("mail", Uuid::NIL, random.word()),
        act,
        subject,
        body,
        attachments,
        started_at: 0,
    }
}

/// What a server may make of it: long headers folded, other line ends and a last one, other
/// parameters and letter case of a type, and the files in another order.
fn record(random: &mut Random, send: &ApprovedSend) -> ReceiverRecord {
    let subject = send.subject.split_whitespace().collect::<Vec<_>>();
    let body = send.body.replace("\r\n", "\n");
    let mut attachments = send.attachments.clone();
    for file in &mut attachments {
        file.mime = match random.below(3) {
            0 => file.mime.to_uppercase(),
            1 => format!("{} ; name=\"a\"", file.mime),
            _ => file.mime.clone(),
        };
    }
    for i in (1..attachments.len()).rev() {
        attachments.swap(i, random.below(i + 1));
    }
    let id = send.message_id();
    ReceiverRecord {
        message_id: random
            .pick(&[id.trim_matches(['<', '>']), &id, &format!(" {id}\r\n")])
            .into(),
        account: send.act.account.clone(),
        recipients: send.act.recipients.clone(),
        subject: subject.join(random.pick(&[" ", "\r\n ", "\t"])),
        body: body.replace('\n', random.pick(&["\n", "\r\n"])) + random.pick(&["", "\n", "\r\n"]),
        attachments,
    }
}

#[test]
fn a_rewritten_mail_is_accepted_and_a_changed_one_never_is() {
    for seed in 0..50_000 {
        let random = &mut Random(seed);
        let send = send(random);
        assert!(send.is_as_approved(), "{seed}");
        let right = record(random, &send);
        assert_eq!(send.compare(&right), Finding::Accepted, "{seed}: {right:?}");

        let mut other = right.clone();
        other.message_id = format!("<{}@lina.local>", Uuid::NIL);
        assert_eq!(send.compare(&other), Finding::Inconclusive, "{seed}");
        let mut other = right.clone();
        other.account = AccountId::new("mina@example.com").unwrap();
        assert_eq!(send.compare(&other), Finding::Inconclusive, "{seed}");

        let mut wrong = right.clone();
        let mut changed = send.clone();
        match random.below(4) {
            0 => {
                wrong
                    .recipients
                    .insert(RecipientId::new("eve@example.com").unwrap());
                changed.subject.push(' ');
            }
            1 => {
                wrong.subject.push('!');
                changed.subject.push('!');
            }
            2 => {
                wrong.body.insert(0, '!');
                changed.body.push('\n');
            }
            _ => {
                change_file(random.below(4), random, &mut wrong.attachments);
                change_file(random.below(4), random, &mut changed.attachments);
            }
        }
        assert_eq!(send.compare(&wrong), Finding::Altered, "{seed}: {wrong:?}");
        assert!(!changed.is_as_approved(), "{seed}: {changed:?}");
    }
}

/// One file more, or one with another name, type or content.
fn change_file(how: usize, random: &mut Random, files: &mut Vec<MailFile>) {
    let extra = file(random);
    if files.is_empty() || how == 0 {
        return files.push(extra);
    }
    let at = random.below(files.len());
    let file = &mut files[at];
    match how {
        1 => file.name.push('!'),
        2 => file.mime = "text/html".into(),
        _ => file.bytes = file.bytes.iter().copied().chain([0]).collect(),
    }
}
