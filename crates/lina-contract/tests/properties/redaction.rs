// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! What a withdrawal leaves of an entry: nothing that anyone wrote, and everything that decides how
//! the journal replays.

use lina_contract::backend::*;
use lina_contract::goals::TypedOutput;

use crate::Random;

const SECRET: &str = "salary";

/// Something a person, an agent or a receiver wrote. Sometimes it is blank.
fn words(random: &mut Random) -> String {
    random
        .pick(&[SECRET, SECRET, "salary 한\0", "", " \n"])
        .into()
}

/// A blank one would become a proof (lina#3414). No backend gives one, and the core records no such
/// check.
fn receipt(random: &mut Random) -> String {
    random.pick(&[SECRET, "salary 한\0"]).into()
}

fn maybe<T>(random: &mut Random, make: impl FnOnce(&mut Random) -> T) -> Option<T> {
    (random.below(2) == 0).then(|| make(random))
}

fn many<T>(random: &mut Random, mut make: impl FnMut(&mut Random) -> T) -> Vec<T> {
    (0..random.below(3)).map(|_| make(random)).collect()
}

fn step(random: &mut Random) -> Step {
    let condition = |random: &mut Random| Condition {
        step: 1,
        field: words(random),
        equals: TypedOutput::Text(words(random)),
    };
    Step {
        kind: match random.below(2) {
            0 => StepKind::Worker,
            _ => StepKind::Delegated(words(random)),
        },
        replaces: maybe(random, Random::word),
        after: many(random, Random::word),
        when: maybe(random, condition),
        needs: many(random, |random| Access::Login(words(random))),
        outputs: many(random, |random| (words(random), OutputType::Text))
            .into_iter()
            .collect(),
        uses: many(random, |random| Input {
            step: 1,
            field: words(random),
            repeat_as: words(random),
        }),
        ..Step::new(random.word())
    }
}

fn send(random: &mut Random) -> SendDraft {
    SendDraft {
        step: random.word(),
        account: AccountId::new(SECRET).unwrap(),
        target: TargetId::new(SECRET).unwrap(),
        recipient: RecipientId::new(SECRET).unwrap(),
        body: words(random),
    }
}

fn mail(random: &mut Random) -> MailDraft {
    MailDraft {
        send: send(random),
        subject: words(random),
        attachments: many(random, |random| MailFile {
            name: words(random),
            mime: words(random),
            bytes: SECRET.as_bytes().into(),
        }),
    }
}

fn job(random: &mut Random) -> JobDraft {
    JobDraft {
        step: random.word(),
        tool: words(random),
        brief: words(random),
    }
}

fn reply(random: &mut Random) -> Reply {
    let text = words(random);
    let revises = maybe(random, |random| {
        Uuid::derived("goal", Uuid::NIL, random.word())
    });
    let steps = many(random, step);
    match random.below(4) {
        0 => Reply::Text(text),
        1 => Reply::Goal {
            text,
            revises,
            steps,
            sends: many(random, send),
            jobs: many(random, job),
        },
        2 => Reply::Mail {
            text,
            revises,
            steps,
            sends: many(random, mail),
            jobs: many(random, job),
        },
        _ => Reply::Researched {
            text,
            revises,
            steps,
            sends: many(random, mail),
            research: Research {
                step: random.word(),
                workers: many(random, words),
                brief: words(random),
                report: words(random),
                sources: many(random, words),
            },
        },
    }
}

fn todo(random: &mut Random) -> TodoContent {
    TodoContent {
        text: words(random),
        due: maybe(random, words),
        once_key: maybe(random, words),
        revision: maybe(random, |random| random.word() as i64),
        reference: maybe(random, words),
        closed: maybe(random, |random| random.below(2) == 0),
        milestone: maybe(random, words),
        labels: many(random, words),
    }
}

fn entry(random: &mut Random) -> Entry {
    let at = random.word();
    let id = Uuid::derived("id", Uuid::NIL, random.word());
    match random.below(16) {
        0 => Entry::Asked {
            text: words(random),
            corrects: maybe(random, |_| id),
            arrival: random.pick(&[Arrival::Queued, Arrival::Apart, Arrival::Joined(id)]),
            at,
            deadline: random.word(),
            telegram: maybe(random, |random| random.word() as i64),
        },
        1 => Entry::Kept {
            text: words(random),
            forwarded_from: maybe(random, words),
            bot: 7,
            at,
        },
        2 => Entry::Delta(words(random)),
        3 => {
            let (edit, text) = ("edit".into(), words(random));
            let step = TurnStep::Edited { edit, text };
            Entry::Turn { step, at }
        }
        4..=6 => {
            let fault = Fault::new(FaultKind::Transient, words(random));
            let reply = Outcome::Reply(reply(random));
            let outcome = random.pick(&[
                reply.clone(),
                reply,
                Outcome::Failed(fault),
                Outcome::Stopped,
            ]);
            Entry::Ended { outcome, at }
        }
        7 => {
            let accepted = SendResult::Accepted(receipt(random));
            let result = random.pick(&[accepted.clone(), accepted, SendResult::Unknown]);
            Entry::Sent { result, at }
        }
        8 => {
            let verified = Evidence::Verified(receipt(random));
            let proof = random.pick(&[verified.clone(), verified, Evidence::Missing]);
            Entry::Checked { proof, at }
        }
        9 => {
            let end = JobEnd {
                digest: [7; 32],
                finished: random.below(2) == 0,
                exit_code: maybe(random, |random| random.word() as i64),
                result: maybe(random, words),
            };
            let step = JobStep::Ended(end);
            Entry::Job { step, at }
        }
        10 => {
            let text = words(random);
            let step = random.pick(&[
                GoalStep::Renamed(text.clone()),
                GoalStep::Filed(text),
                GoalStep::Seen,
            ]);
            Entry::Goal { step, at }
        }
        11 | 12 => {
            let step = match random.below(3) {
                0 => TodoStep::Written(Box::new(todo(random))),
                1 => TodoStep::Answered(words(random)),
                _ => TodoStep::Reopened,
            };
            Entry::Todo { step, at }
        }
        13 => Entry::Settings {
            document: format!("{{\"name\":\"{SECRET}\"}}"),
            device: "mac".into(),
            rolled_back: random.below(2) == 0,
            at,
        },
        14 => {
            let dispatch = Dispatch {
                act: [1; 32],
                receiver: [2; 32],
                attempt: 3,
            };
            let send = maybe(random, |_| dispatch);
            Entry::Decided { send, at }
        }
        _ => random.pick(&[
            Entry::NoticesRead {
                notices: vec![id],
                at,
            },
            Entry::Judged { accepted: true, at },
            Entry::Dropped { at },
        ]),
    }
}

/// What decides how an entry replays, as one text.
fn shape(entry: &Entry) -> String {
    let plan = |steps: &[Step], sends: Vec<StepId>, jobs: &[JobDraft]| {
        let steps = steps.iter().map(|step| {
            let delegated = matches!(step.kind, StepKind::Delegated(_));
            (step.id, delegated, step.replaces, step.after.clone())
        });
        let jobs = jobs.iter().map(|job| job.step);
        format!(
            "{:?} {sends:?} {:?}",
            steps.collect::<Vec<_>>(),
            jobs.collect::<Vec<_>>()
        )
    };
    let mails = |sends: &[MailDraft]| sends.iter().map(|mail| mail.send.step).collect();
    match entry {
        Entry::Ended { outcome, at } => match outcome {
            Outcome::Reply(reply) => match reply {
                Reply::Text(_) => format!("text {at}"),
                Reply::Goal {
                    revises,
                    steps,
                    sends,
                    jobs,
                    ..
                } => {
                    let sends = sends.iter().map(|send| send.step).collect();
                    format!("goal {at} {revises:?} {}", plan(steps, sends, jobs))
                }
                Reply::Mail {
                    revises,
                    steps,
                    sends,
                    jobs,
                    ..
                } => {
                    format!("mail {at} {revises:?} {}", plan(steps, mails(sends), jobs))
                }
                Reply::Researched {
                    revises,
                    steps,
                    sends,
                    research,
                    ..
                } => {
                    let plan = plan(steps, mails(sends), &[]);
                    format!("research {at} {revises:?} {plan} {}", research.step)
                }
            },
            Outcome::Failed(fault) => format!("failed {at} {:?}", fault.kind),
            other => format!("{other:?} {at}"),
        },
        // A receipt proves the plan of its goal like a check does.
        Entry::Sent {
            result: SendResult::Accepted(receipt),
            at,
        } => {
            let proof = Evidence::Verified(receipt.clone());
            format!("sent {at} {}", proof.reference().is_some())
        }
        Entry::Checked { proof, at } => {
            let missing = matches!(proof, Evidence::Missing);
            format!("checked {at} {missing} {}", proof.reference().is_some())
        }
        Entry::Job {
            step: JobStep::Ended(end),
            at,
        } => {
            format!(
                "job {at} {} {:?} {}",
                end.finished,
                end.exit_code,
                end.result.is_some()
            )
        }
        Entry::Todo {
            step: TodoStep::Written(content),
            at,
        } => {
            format!("todo {at} {:?} {:?}", content.revision, content.closed)
        }
        Entry::Todo {
            step: TodoStep::Answered(words),
            at,
        } => {
            format!("answered {at} {}", words.is_empty())
        }
        Entry::Asked {
            corrects,
            arrival,
            at,
            deadline,
            telegram,
            ..
        } => {
            format!("asked {corrects:?} {arrival:?} {at} {deadline} {telegram:?}")
        }
        Entry::Kept {
            forwarded_from,
            bot,
            at,
            ..
        } => {
            format!("kept {} {bot} {at}", forwarded_from.is_some())
        }
        Entry::Delta(_) => "delta".into(),
        Entry::Turn {
            step: TurnStep::Edited { edit, .. },
            at,
        } => format!("edited {edit} {at}"),
        Entry::Goal {
            step: GoalStep::Renamed(_),
            at,
        } => format!("renamed {at}"),
        Entry::Goal {
            step: GoalStep::Filed(_),
            at,
        } => format!("filed {at}"),
        Entry::Settings {
            device,
            rolled_back,
            at,
            ..
        } => {
            format!("settings {device} {rolled_back} {at}")
        }
        // A withdrawal takes nothing from the others.
        other => format!("{other:?}"),
    }
}

#[test]
fn a_withdrawal_takes_every_word_and_keeps_how_the_journal_replays() {
    for seed in 0..100_000 {
        let entry = entry(&mut Random(seed));
        let left = entry.redacted();
        let text = format!("{left:?}");
        assert!(!text.contains(SECRET), "{seed}: {text}");
        assert_eq!(shape(&left), shape(&entry), "{seed}: {entry:?}");
        assert_eq!(left.starts_send(), entry.starts_send(), "{seed}");
        assert_eq!(left.redacted(), left, "{seed}: {entry:?}");
        assert!(!left.has_content(), "{seed}");
        assert!(entry.has_content() || left == entry, "{seed}");
    }
}
