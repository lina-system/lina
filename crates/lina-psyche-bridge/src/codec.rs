// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! Entries of the core's journal as JSON text. Text and not `jsonb`, because that takes no NUL
//! character, which a message can have.
//!
//! What a reply asked to send stands beside the JSON, since it has files and a table of its own.
//! The events of a send are no JSON at all. They are rows of the ledger.

use std::collections::BTreeMap;

use lina_contract::backend::*;
use lina_contract::hex::{hex, unhex};
use serde_json::{Map, Value, json};

/// Why an entry cannot be read. It names a field and quotes nothing.
pub(crate) type Unreadable = &'static str;

/// PostgreSQL's `bigint` has a sign, so half of the numbers do not fit.
pub(crate) fn bigint(number: u64) -> Result<i64, Fault> {
    i64::try_from(number).map_err(|_| {
        Fault::new(
            FaultKind::Refused,
            format!("the number {number} is too large to be stored"),
        )
    })
}

/// The end of a reply has the highest place there is, here as well as in the core.
pub(crate) fn place(log_seq: u64) -> Result<i64, Fault> {
    match log_seq {
        LogKey::END => Ok(i64::MAX),
        // It would read as the end.
        number if number == i64::MAX as u64 => bigint(number + 1),
        number => bigint(number),
    }
}

pub(crate) fn placed(stored: i64) -> Result<u64, Unreadable> {
    match stored {
        i64::MAX => Ok(LogKey::END),
        number => u64::try_from(number).map_err(|_| "a negative place"),
    }
}

/// One row of the ledger of sends.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Event {
    pub(crate) name: &'static str,
    pub(crate) at: u64,
    pub(crate) send: Option<Dispatch>,
}

const EVENTS: [&str; 10] = [
    "approved",
    "rejected",
    "reconsidered",
    "sent",
    "not_sent",
    "unknown",
    "altered",
    "asked",
    "confirmed",
    "unconfirmed",
];

/// The word for the kind of an entry.
pub(crate) fn kind(entry: &Entry) -> &'static str {
    match entry {
        Entry::Asked { .. } => "asked",
        Entry::Kept { .. } => "kept",
        Entry::Delta(_) => "delta",
        Entry::Turn { .. } => "turn",
        Entry::Ended { .. } => "ended",
        Entry::Decided { .. }
        | Entry::Sent { .. }
        | Entry::OutcomeAsked { .. }
        | Entry::OutcomeAnswered { .. }
        | Entry::Reconsidered { .. } => "send",
        Entry::Alerted { .. } => "alerted",
        Entry::Job { .. } => "job",
        Entry::Checked { .. } => "checked",
        Entry::Judged { .. } => "judged",
        Entry::Goal { .. } => "goal",
        Entry::Todo { .. } => "todo",
        Entry::Commanded { .. } => "commanded",
        Entry::NoticesRead { .. } => "notices_read",
        Entry::Settings { .. } => "settings",
        Entry::Dropped { .. } => "dropped",
    }
}

/// What the ledger keeps of a send's event, and `None` for every other entry.
pub(crate) fn event(entry: &Entry) -> Option<Event> {
    let (name, at, send) = match entry {
        Entry::Decided { send, at } => {
            let name = if send.is_some() {
                "approved"
            } else {
                "rejected"
            };
            (name, at, *send)
        }
        Entry::Sent { result, at } => {
            let name = match result {
                SendResult::Accepted(_) => "sent",
                SendResult::NotSent => "not_sent",
                SendResult::Unknown => "unknown",
                SendResult::Altered => "altered",
            };
            (name, at, None)
        }
        Entry::Reconsidered { at } => ("reconsidered", at, None),
        Entry::OutcomeAsked { at } => ("asked", at, None),
        Entry::OutcomeAnswered { sent: true, at } => ("confirmed", at, None),
        Entry::OutcomeAnswered { sent: false, at } => ("unconfirmed", at, None),
        _ => return None,
    };
    Some(Event {
        name,
        at: *at,
        send,
    })
}

pub(crate) fn event_name(stored: &str) -> Option<&'static str> {
    EVENTS.into_iter().find(|name| *name == stored)
}

/// The entry of a row of the ledger. `body` is what a receiver answered, when it is still there or
/// was blank.
pub(crate) fn from_event(event: Event, body: Option<&str>) -> Result<Entry, Unreadable> {
    let Event { name, at, send } = event;
    Ok(match (name, send) {
        ("approved", Some(send)) => Entry::Decided {
            send: Some(send),
            at,
        },
        ("rejected", None) => Entry::Decided { send: None, at },
        ("reconsidered", None) => Entry::Reconsidered { at },
        ("sent", None) => Entry::Sent {
            result: SendResult::Accepted(match body {
                Some(body) => serde_json::from_str(body).map_err(|_| "receipt")?,
                None => WITHDRAWN.into(),
            }),
            at,
        },
        ("not_sent", None) => sent(SendResult::NotSent, at),
        ("unknown", None) => sent(SendResult::Unknown, at),
        ("altered", None) => sent(SendResult::Altered, at),
        ("asked", None) => Entry::OutcomeAsked { at },
        ("confirmed", None) => Entry::OutcomeAnswered { sent: true, at },
        ("unconfirmed", None) => Entry::OutcomeAnswered { sent: false, at },
        _ => return Err("event of a send"),
    })
}

fn sent(result: SendResult, at: u64) -> Entry {
    Entry::Sent { result, at }
}

/// The JSON of an entry and what it asks to send.
pub(crate) fn encode(entry: &Entry) -> Result<(String, Vec<MailDraft>), Fault> {
    let mut mails = vec![];
    let value = match entry {
        Entry::Asked {
            text,
            corrects,
            arrival,
            at,
            deadline,
            telegram,
        } => json!({
            "text": text,
            "corrects": corrects.map(|id| id.to_string()),
            "arrival": match arrival {
                Arrival::Replaced => "replaced".into(),
                Arrival::Queued => "queued".into(),
                Arrival::Apart => "apart".into(),
                Arrival::Joined(opener) => opener.to_string(),
            },
            "at": bigint(*at)?,
            "deadline": bigint(*deadline)?,
            "telegram": telegram,
        }),
        Entry::Kept {
            text,
            forwarded_from,
            bot,
            at,
        } => json!({
            "text": text,
            "forwarded_from": forwarded_from,
            "bot": bot,
            "at": bigint(*at)?,
        }),
        Entry::Delta(text) => json!({ "text": text }),
        Entry::Turn { step, at } => {
            let mut value = match step {
                TurnStep::Joined { opener } => {
                    json!({ "step": "joined", "opener": opener.to_string() })
                }
                TurnStep::Begun { deadline, without } => json!({
                    "step": "begun",
                    "deadline": bigint(*deadline)?,
                    "without": without.iter().map(Uuid::to_string).collect::<Vec<_>>(),
                }),
                TurnStep::Held { edit } => json!({ "step": "held", "edit": edit }),
                TurnStep::Edited { edit, text } => {
                    json!({ "step": "edited", "edit": edit, "text": text })
                }
                TurnStep::EditCancelled { edit } => {
                    json!({ "step": "edit_cancelled", "edit": edit })
                }
            };
            value["at"] = bigint(*at)?.into();
            value
        }
        Entry::Ended { outcome, at } => {
            let mut value = match outcome {
                Outcome::Reply(reply) => {
                    let (value, asked) = encode_reply(reply);
                    mails = asked;
                    value
                }
                Outcome::Stopped => json!({ "end": "stopped" }),
                Outcome::TimedOut => json!({ "end": "timed_out" }),
                Outcome::Interrupted => json!({ "end": "interrupted" }),
                Outcome::Failed(fault) => json!({
                    "end": "failed",
                    "fault": fault.kind.code(),
                    "message": fault.message,
                }),
            };
            value["at"] = bigint(*at)?.into();
            value
        }
        // Only the receipt. The rest is in the ledger.
        Entry::Sent {
            result: SendResult::Accepted(reference),
            ..
        } => json!(reference),
        Entry::Decided { .. }
        | Entry::Sent { .. }
        | Entry::OutcomeAsked { .. }
        | Entry::OutcomeAnswered { .. }
        | Entry::Reconsidered { .. } => Value::Null,
        Entry::Alerted { step, at } => {
            let (step, last) = match step {
                AlertStep::Queued { last } => ("queued", Some(last)),
                AlertStep::Attempted { last } => ("attempted", Some(last)),
                AlertStep::Received => ("received", None),
                AlertStep::NotReceived => ("not_received", None),
                AlertStep::Refused => ("refused", None),
            };
            json!({ "step": step, "last": last, "at": bigint(*at)? })
        }
        Entry::Job { step, at } => {
            let mut value = match step {
                JobStep::Claimed { node, claim_hash } => {
                    json!({ "step": "claimed", "node": node, "claim_hash": hex(claim_hash) })
                }
                JobStep::Started => json!({ "step": "started" }),
                JobStep::Released => json!({ "step": "released" }),
                JobStep::Lost => json!({ "step": "lost" }),
                JobStep::Ended(end) => json!({
                    "step": "ended",
                    "digest": hex(&end.digest),
                    "finished": end.finished,
                    "exit_code": end.exit_code,
                    "result": end.result,
                }),
            };
            value["at"] = bigint(*at)?.into();
            value
        }
        Entry::Checked { proof, at } => {
            let (proof, reference) = match proof {
                Evidence::Verified(reference) => ("verified", Some(reference)),
                Evidence::Missing => ("missing", None),
                Evidence::Unreadable => ("unreadable", None),
            };
            json!({ "proof": proof, "reference": reference, "at": bigint(*at)? })
        }
        Entry::Judged { accepted, at } => json!({ "accepted": accepted, "at": bigint(*at)? }),
        Entry::Goal { step, at } => {
            let (step, text) = match step {
                GoalStep::Renamed(title) => ("renamed", Some(title)),
                GoalStep::Filed(area) => ("filed", Some(area)),
                GoalStep::MarkedDone => ("marked_done", None),
                GoalStep::Undone => ("undone", None),
                GoalStep::Seen => ("seen", None),
            };
            json!({ "step": step, "text": text, "at": bigint(*at)? })
        }
        Entry::Todo { step, at } => {
            let mut value = match step {
                TodoStep::Written(content) => json!({
                    "step": "written",
                    "text": content.text,
                    "due": content.due,
                    "once_key": content.once_key,
                    "revision": content.revision,
                    "reference": content.reference,
                    "closed": content.closed,
                    "milestone": content.milestone,
                    "labels": content.labels,
                }),
                TodoStep::Answered(text) => json!({ "step": "answered", "text": text }),
                TodoStep::Reopened => json!({ "step": "reopened" }),
            };
            value["at"] = bigint(*at)?.into();
            value
        }
        Entry::NoticesRead { notices, at } => json!({
            "notices": notices.iter().map(Uuid::to_string).collect::<Vec<_>>(),
            "at": bigint(*at)?,
        }),
        Entry::Settings {
            document,
            device,
            rolled_back,
            at,
        } => json!({
            "document": document,
            "device": device,
            "rolled_back": rolled_back,
            "at": bigint(*at)?,
        }),
        Entry::Commanded { at } | Entry::Dropped { at } => json!({ "at": bigint(*at)? }),
    };
    Ok((value.to_string(), mails))
}

fn encode_reply(reply: &Reply) -> (Value, Vec<MailDraft>) {
    let mut researched = None;
    let (end, text, revises, steps, mails, jobs) = match reply {
        Reply::Text(text) => return (json!({ "end": "text", "text": text }), vec![]),
        Reply::Goal {
            text,
            revises,
            steps,
            sends,
            jobs,
        } => {
            let mails = sends.iter().cloned().map(MailDraft::from).collect();
            ("goal", text, revises, steps, mails, jobs)
        }
        Reply::Mail {
            text,
            revises,
            steps,
            sends,
            jobs,
        } => ("mail", text, revises, steps, sends.clone(), jobs),
        Reply::Researched {
            text,
            revises,
            steps,
            sends,
            research,
        } => {
            researched = Some(json!({
                "step": research.step,
                "workers": research.workers,
                "brief": research.brief,
                "report": research.report,
                "sources": research.sources,
            }));
            const NO_JOBS: &Vec<JobDraft> = &vec![];
            ("researched", text, revises, steps, sends.clone(), NO_JOBS)
        }
    };
    let jobs: Vec<_> = jobs
        .iter()
        .map(|job| json!({ "step": job.step, "tool": job.tool, "brief": job.brief }))
        .collect();
    let mut value = json!({
        "end": end,
        "text": text,
        "revises": revises.map(|id| id.to_string()),
        "steps": steps.iter().map(encode_step).collect::<Vec<_>>(),
        "sends": mails.iter().map(|mail| mail.send.step).collect::<Vec<_>>(),
        "jobs": jobs,
    });
    if let Some(research) = researched {
        value["research"] = research;
    }
    (value, mails)
}

fn encode_step(step: &Step) -> Value {
    let agent = match &step.kind {
        StepKind::Worker => None,
        StepKind::Delegated(agent) => Some(agent),
    };
    let needs: Vec<_> = step
        .needs
        .iter()
        .map(|access| match access {
            Access::Login(key) => json!(["login", key]),
            Access::Permission(key) => json!(["permission", key]),
            Access::Program(key) => json!(["program", key]),
        })
        .collect();
    let outputs: Map<_, _> = step
        .outputs
        .iter()
        .map(|(name, kind)| {
            let kind = match kind {
                OutputType::Bool => "bool",
                OutputType::Integer => "integer",
                OutputType::Text => "text",
                OutputType::FileHash => "file_hash",
            };
            (name.clone(), kind.into())
        })
        .collect();
    let when = step.when.as_ref().map(|condition| {
        let (kind, value) = match &condition.equals {
            TypedOutput::Bool(value) => ("bool", json!(value)),
            TypedOutput::Integer(value) => ("integer", json!(value)),
            TypedOutput::Text(value) => ("text", json!(value)),
            TypedOutput::FileHash(value) => ("file_hash", json!(hex(value))),
        };
        json!({ "step": condition.step, "field": condition.field, "type": kind, "equals": value })
    });
    let uses: Vec<_> = step
        .uses
        .iter()
        .map(|input| json!([input.step, input.field, input.repeat_as]))
        .collect();
    json!({
        "id": step.id,
        "agent": agent,
        "replaces": step.replaces,
        "after": step.after,
        "when": when,
        "needs": needs,
        "outputs": outputs,
        "uses": uses,
    })
}

fn text(value: &Value) -> Result<String, Unreadable> {
    value.as_str().map(str::to_owned).ok_or("text")
}

fn number(value: &Value) -> Result<u64, Unreadable> {
    value.as_u64().ok_or("number")
}

fn flag(value: &Value) -> Result<bool, Unreadable> {
    value.as_bool().ok_or("flag")
}

fn list(value: &Value) -> Result<&[Value], Unreadable> {
    value.as_array().map(Vec::as_slice).ok_or("list")
}

fn hash(value: &Value) -> Result<[u8; 32], Unreadable> {
    value.as_str().and_then(unhex).ok_or("hash")
}

fn id(value: &Value) -> Result<Uuid, Unreadable> {
    value.as_str().and_then(Uuid::parse).ok_or("id")
}

/// A field that was never written is a fault, unlike one that is null.
fn optional<T>(
    value: &Value,
    name: &str,
    read: impl FnOnce(&Value) -> Result<T, Unreadable>,
) -> Result<Option<T>, Unreadable> {
    match value.get(name) {
        Some(Value::Null) => Ok(None),
        Some(value) => read(value).map(Some),
        None => Err("a missing field"),
    }
}

fn texts(value: &Value) -> Result<Vec<String>, Unreadable> {
    list(value)?.iter().map(text).collect()
}

fn signed(value: &Value) -> Result<i64, Unreadable> {
    value.as_i64().ok_or("number")
}

/// Reads what [`encode`] wrote. Without `mails` the receivers are gone, and the result only has the
/// shape that [`Entry::redacted`] gives it.
pub(crate) fn decode(
    kind: &str,
    body: &str,
    mails: Option<Vec<MailDraft>>,
) -> Result<Entry, Unreadable> {
    let value: Value = serde_json::from_str(body).map_err(|_| "JSON")?;
    let at = || number(&value["at"]);
    Ok(match kind {
        "asked" => Entry::Asked {
            text: text(&value["text"])?,
            corrects: optional(&value, "corrects", id)?,
            arrival: match value.get("arrival") {
                // Written before messages were collected.
                None => Arrival::Replaced,
                Some(arrival) => match arrival.as_str().ok_or("arrival")? {
                    "replaced" => Arrival::Replaced,
                    "queued" => Arrival::Queued,
                    "apart" => Arrival::Apart,
                    _ => Arrival::Joined(id(arrival)?),
                },
            },
            at: at()?,
            deadline: number(&value["deadline"])?,
            telegram: optional(&value, "telegram", signed)?,
        },
        "kept" => Entry::Kept {
            text: text(&value["text"])?,
            forwarded_from: optional(&value, "forwarded_from", text)?,
            bot: signed(&value["bot"])?,
            at: at()?,
        },
        "delta" => Entry::Delta(text(&value["text"])?),
        "turn" => Entry::Turn {
            step: match value["step"].as_str().ok_or("step")? {
                "joined" => TurnStep::Joined {
                    opener: id(&value["opener"])?,
                },
                "begun" => TurnStep::Begun {
                    deadline: number(&value["deadline"])?,
                    without: list(&value["without"])?
                        .iter()
                        .map(id)
                        .collect::<Result<_, _>>()?,
                },
                "held" => TurnStep::Held {
                    edit: text(&value["edit"])?,
                },
                "edited" => TurnStep::Edited {
                    edit: text(&value["edit"])?,
                    text: text(&value["text"])?,
                },
                "edit_cancelled" => TurnStep::EditCancelled {
                    edit: text(&value["edit"])?,
                },
                _ => return Err("step of a message"),
            },
            at: at()?,
        },
        "ended" => Entry::Ended {
            outcome: match value["end"].as_str().ok_or("end")? {
                "stopped" => Outcome::Stopped,
                "timed_out" => Outcome::TimedOut,
                "interrupted" => Outcome::Interrupted,
                "failed" => Outcome::Failed(Fault::new(
                    [
                        FaultKind::Refused,
                        FaultKind::Transient,
                        FaultKind::DependencyDown,
                        FaultKind::OutcomeUnknown,
                    ]
                    .into_iter()
                    .find(|kind| value["fault"] == kind.code())
                    .ok_or("fault")?,
                    text(&value["message"])?,
                )),
                _ => Outcome::Reply(decode_reply(&value, mails)?),
            },
            at: at()?,
        },
        "alerted" => Entry::Alerted {
            step: match value["step"].as_str().ok_or("step")? {
                "queued" => AlertStep::Queued {
                    last: flag(&value["last"])?,
                },
                "attempted" => AlertStep::Attempted {
                    last: flag(&value["last"])?,
                },
                "received" => AlertStep::Received,
                "not_received" => AlertStep::NotReceived,
                "refused" => AlertStep::Refused,
                _ => return Err("step of an alert"),
            },
            at: at()?,
        },
        "job" => Entry::Job {
            step: match value["step"].as_str().ok_or("step")? {
                "claimed" => JobStep::Claimed {
                    node: text(&value["node"])?,
                    claim_hash: hash(&value["claim_hash"])?,
                },
                "started" => JobStep::Started,
                "released" => JobStep::Released,
                "lost" => JobStep::Lost,
                "ended" => JobStep::Ended(JobEnd {
                    digest: hash(&value["digest"])?,
                    finished: flag(&value["finished"])?,
                    exit_code: optional(&value, "exit_code", signed)?,
                    result: optional(&value, "result", text)?,
                }),
                _ => return Err("step of a job"),
            },
            at: at()?,
        },
        "checked" => Entry::Checked {
            proof: match value["proof"].as_str().ok_or("proof")? {
                "verified" => Evidence::Verified(text(&value["reference"])?),
                "missing" => Evidence::Missing,
                "unreadable" => Evidence::Unreadable,
                _ => return Err("proof"),
            },
            at: at()?,
        },
        "judged" => Entry::Judged {
            accepted: flag(&value["accepted"])?,
            at: at()?,
        },
        "goal" => Entry::Goal {
            step: match value["step"].as_str().ok_or("step")? {
                "renamed" => GoalStep::Renamed(text(&value["text"])?),
                "filed" => GoalStep::Filed(text(&value["text"])?),
                "marked_done" => GoalStep::MarkedDone,
                "undone" => GoalStep::Undone,
                "seen" => GoalStep::Seen,
                _ => return Err("step of a goal"),
            },
            at: at()?,
        },
        "todo" => Entry::Todo {
            step: match value["step"].as_str().ok_or("step")? {
                "written" => TodoStep::Written(Box::new(TodoContent {
                    text: text(&value["text"])?,
                    due: optional(&value, "due", text)?,
                    once_key: optional(&value, "once_key", text)?,
                    revision: optional(&value, "revision", signed)?,
                    reference: optional(&value, "reference", text)?,
                    closed: optional(&value, "closed", flag)?,
                    milestone: optional(&value, "milestone", text)?,
                    labels: texts(&value["labels"])?,
                })),
                "answered" => TodoStep::Answered(text(&value["text"])?),
                "reopened" => TodoStep::Reopened,
                _ => return Err("step of a to-do"),
            },
            at: at()?,
        },
        "notices_read" => Entry::NoticesRead {
            notices: list(&value["notices"])?
                .iter()
                .map(id)
                .collect::<Result<_, _>>()?,
            at: at()?,
        },
        "settings" => Entry::Settings {
            document: text(&value["document"])?,
            device: text(&value["device"])?,
            rolled_back: flag(&value["rolled_back"])?,
            at: at()?,
        },
        "commanded" => Entry::Commanded { at: at()? },
        "dropped" => Entry::Dropped { at: at()? },
        _ => return Err("an unknown kind of entry"),
    })
}

fn decode_reply(value: &Value, mails: Option<Vec<MailDraft>>) -> Result<Reply, Unreadable> {
    let written = text(&value["text"])?;
    let end = value["end"].as_str().ok_or("end")?;
    if end == "text" {
        return Ok(Reply::Text(written));
    }
    let revises = optional(value, "revises", id)?;
    let steps = list(&value["steps"])?.iter().map(decode_step);
    let steps = steps.collect::<Result<Vec<_>, _>>()?;
    let sends = list(&value["sends"])?.iter().map(number);
    let sends = sends.collect::<Result<Vec<_>, _>>()?;
    let mails = match mails {
        Some(mails) => mails,
        None => sends.iter().map(|step| nobody(*step)).collect(),
    };
    if !mails.iter().map(|mail| mail.send.step).eq(sends) {
        return Err("the sends of a reply");
    }
    let jobs = list(&value["jobs"])?.iter().map(|job| {
        Ok::<_, Unreadable>(JobDraft {
            step: number(&job["step"])?,
            tool: text(&job["tool"])?,
            brief: text(&job["brief"])?,
        })
    });
    let jobs = jobs.collect::<Result<Vec<_>, _>>()?;
    match end {
        "goal" => Ok(Reply::Goal {
            text: written,
            revises,
            steps,
            sends: mails.into_iter().map(|mail| mail.send).collect(),
            jobs,
        }),
        "mail" => Ok(Reply::Mail {
            text: written,
            revises,
            steps,
            sends: mails,
            jobs,
        }),
        "researched" => {
            let research = &value["research"];
            Ok(Reply::Researched {
                text: written,
                revises,
                steps,
                sends: mails,
                research: Research {
                    step: number(&research["step"])?,
                    workers: texts(&research["workers"])?,
                    brief: text(&research["brief"])?,
                    report: text(&research["report"])?,
                    sources: texts(&research["sources"])?,
                },
            })
        }
        _ => Err("end"),
    }
}

fn nobody(step: StepId) -> MailDraft {
    MailDraft::from(SendDraft {
        step,
        account: AccountId::new(WITHDRAWN).expect("valid id"),
        target: TargetId::new(WITHDRAWN).expect("valid id"),
        recipient: RecipientId::new(WITHDRAWN).expect("valid id"),
        body: WITHDRAWN.into(),
    })
}

fn decode_step(value: &Value) -> Result<Step, Unreadable> {
    let needs = list(&value["needs"])?.iter().map(|access| {
        let key = text(&access[1])?;
        match access[0].as_str() {
            Some("login") => Ok(Access::Login(key)),
            Some("permission") => Ok(Access::Permission(key)),
            Some("program") => Ok(Access::Program(key)),
            _ => Err("access"),
        }
    });
    let outputs = value["outputs"].as_object().ok_or("outputs")?.iter();
    let outputs = outputs.map(|(name, kind)| {
        let kind = match kind.as_str() {
            Some("bool") => OutputType::Bool,
            Some("integer") => OutputType::Integer,
            Some("text") => OutputType::Text,
            Some("file_hash") => OutputType::FileHash,
            _ => return Err("type of an output"),
        };
        Ok((name.clone(), kind))
    });
    let when = |value: &Value| {
        let equals = &value["equals"];
        Ok(Condition {
            step: number(&value["step"])?,
            field: text(&value["field"])?,
            equals: match value["type"].as_str() {
                Some("bool") => TypedOutput::Bool(flag(equals)?),
                Some("integer") => TypedOutput::Integer(signed(equals)?),
                Some("text") => TypedOutput::Text(text(equals)?),
                Some("file_hash") => TypedOutput::FileHash(hash(equals)?),
                _ => return Err("type of a condition"),
            },
        })
    };
    let uses = list(&value["uses"])?.iter().map(|input| {
        Ok::<_, Unreadable>(Input {
            step: number(&input[0])?,
            field: text(&input[1])?,
            repeat_as: text(&input[2])?,
        })
    });
    Ok(Step {
        id: number(&value["id"])?,
        kind: match optional(value, "agent", text)? {
            None => StepKind::Worker,
            Some(agent) => StepKind::Delegated(agent),
        },
        replaces: optional(value, "replaces", number)?,
        after: list(&value["after"])?
            .iter()
            .map(number)
            .collect::<Result<_, _>>()?,
        when: optional(value, "when", when)?,
        needs: needs.collect::<Result<_, _>>()?,
        outputs: outputs.collect::<Result<BTreeMap<_, _>, _>>()?,
        uses: uses.collect::<Result<_, _>>()?,
    })
}

/// A mail without the bytes of its files, which are rows of their own.
pub(crate) fn encode_mail(mail: &MailDraft) -> String {
    let files: Vec<_> = mail
        .attachments
        .iter()
        .map(|file| json!([file.name, file.mime]))
        .collect();
    json!({
        "step": mail.send.step,
        "account": mail.send.account.as_str(),
        "target": mail.send.target.as_str(),
        "recipient": mail.send.recipient.as_str(),
        "body": mail.send.body,
        "subject": mail.subject,
        "files": files,
    })
    .to_string()
}

/// `files` has the bytes in the order of the files.
pub(crate) fn decode_mail(content: &str, files: Vec<Vec<u8>>) -> Result<MailDraft, Unreadable> {
    let value: Value = serde_json::from_str(content).map_err(|_| "JSON")?;
    let named = list(&value["files"])?;
    if named.len() != files.len() {
        return Err("the files of a mail");
    }
    let files = named.iter().zip(files).map(|(file, bytes)| {
        Ok::<_, Unreadable>(MailFile {
            name: text(&file[0])?,
            mime: text(&file[1])?,
            bytes: bytes.into(),
        })
    });
    Ok(MailDraft {
        send: SendDraft {
            step: number(&value["step"])?,
            account: AccountId::new(text(&value["account"])?).map_err(|_| "account")?,
            target: TargetId::new(text(&value["target"])?).map_err(|_| "target")?,
            recipient: RecipientId::new(text(&value["recipient"])?).map_err(|_| "recipient")?,
            body: text(&value["body"])?,
        },
        subject: text(&value["subject"])?,
        attachments: files.collect::<Result<_, _>>()?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn plan(mails: Vec<MailDraft>) -> Reply {
        let mut step = Step::new(u64::MAX);
        step.kind = StepKind::Delegated("planner".into());
        step.replaces = Some(4);
        step.after = vec![1, 2];
        step.needs = vec![
            Access::Login("a".into()),
            Access::Permission("b".into()),
            Access::Program("c".into()),
        ];
        for (name, kind) in [
            ("bool", OutputType::Bool),
            ("integer", OutputType::Integer),
            ("text", OutputType::Text),
            ("hash", OutputType::FileHash),
        ] {
            step.outputs.insert(name.into(), kind);
        }
        step.uses.push(Input {
            step: 1,
            field: "f".into(),
            repeat_as: "g".into(),
        });
        let conditions = [
            TypedOutput::Bool(true),
            TypedOutput::Integer(i64::MIN),
            TypedOutput::Text("salary".into()),
            TypedOutput::FileHash([9; 32]),
        ];
        let steps = conditions.map(|equals| Step {
            when: Some(Condition {
                step: 1,
                field: "f".into(),
                equals,
            }),
            ..step.clone()
        });
        Reply::Mail {
            text: "the salary\0".into(),
            revises: Some(Uuid::random().unwrap()),
            steps: steps.into(),
            sends: mails,
            jobs: vec![JobDraft {
                step: 3,
                tool: "demo".into(),
                brief: "salary".into(),
            }],
        }
    }

    fn entries() -> Vec<Entry> {
        let mut mail = nobody(2);
        mail.send.recipient = RecipientId::new("salary@office").unwrap();
        mail.subject = "salary".into();
        mail.attachments = vec![MailFile {
            name: "salary.pdf".into(),
            mime: "application/pdf".into(),
            bytes: (*b"salary\0\xff").into(),
        }];
        let goal = Reply::Goal {
            text: "salary".into(),
            revises: None,
            steps: vec![Step::new(1)],
            sends: vec![mail.send.clone()],
            jobs: vec![],
        };
        let mut ends = vec![Outcome::Stopped, Outcome::TimedOut, Outcome::Interrupted];
        ends.extend(
            [
                FaultKind::Refused,
                FaultKind::Transient,
                FaultKind::DependencyDown,
                FaultKind::OutcomeUnknown,
            ]
            .map(|kind| Outcome::Failed(Fault::new(kind, "salary"))),
        );
        let researched = Reply::Researched {
            text: "salary".into(),
            revises: None,
            steps: vec![Step::new(1), Step::new(2)],
            sends: vec![mail.clone()],
            research: Research {
                step: 1,
                workers: vec!["child-salary".into()],
                brief: "salary".into(),
                report: "salary".into(),
                sources: vec!["https://salary.example/".into()],
            },
        };
        let replies = [
            Reply::Text("salary".into()),
            goal,
            plan(vec![mail]),
            researched,
        ];
        ends.extend(replies.map(Outcome::Reply));
        let at = i64::MAX as u64;
        let mut entries: Vec<_> = ends
            .into_iter()
            .map(|outcome| Entry::Ended { outcome, at })
            .collect();
        let end = JobEnd {
            digest: [255; 32],
            finished: true,
            exit_code: Some(-1),
            result: Some("salary".into()),
        };
        let claimed = JobStep::Claimed {
            node: "a".into(),
            claim_hash: [1; 32],
        };
        let steps = [
            claimed,
            JobStep::Started,
            JobStep::Released,
            JobStep::Lost,
            JobStep::Ended(end),
        ];
        entries.extend(steps.map(|step| Entry::Job { step, at }));
        let alerts = [
            AlertStep::Queued { last: true },
            AlertStep::Attempted { last: false },
            AlertStep::Received,
            AlertStep::NotReceived,
            AlertStep::Refused,
        ];
        entries.extend(alerts.map(|step| Entry::Alerted { step, at }));
        let proofs = [
            Evidence::Verified("salary".into()),
            Evidence::Missing,
            Evidence::Unreadable,
        ];
        entries.extend(proofs.map(|proof| Entry::Checked { proof, at }));
        let opener = Uuid::random().unwrap();
        let edit = || "edit".to_owned();
        let steps = [
            TurnStep::Joined { opener },
            TurnStep::Begun {
                deadline: at,
                without: vec![opener],
            },
            TurnStep::Held { edit: edit() },
            TurnStep::Edited {
                edit: edit(),
                text: "salary".into(),
            },
            TurnStep::EditCancelled { edit: edit() },
        ];
        entries.extend(steps.map(|step| Entry::Turn { step, at }));
        let asked = |arrival| Entry::Asked {
            text: "salary".into(),
            corrects: None,
            arrival,
            at,
            deadline: at,
            telegram: None,
        };
        let arrivals = [Arrival::Queued, Arrival::Apart, Arrival::Joined(opener)];
        entries.extend(arrivals.map(asked));
        entries.extend([
            Entry::Asked {
                text: "salary\0\u{1}".into(),
                corrects: Some(Uuid::random().unwrap()),
                arrival: Arrival::Replaced,
                at,
                deadline: at,
                telegram: Some(-5),
            },
            Entry::Kept {
                text: "salary".into(),
                forwarded_from: Some("salary".into()),
                bot: i64::MIN,
                at,
            },
            Entry::Delta("salary".into()),
            Entry::Judged { accepted: true, at },
            Entry::Commanded { at },
            Entry::NoticesRead {
                notices: vec![opener],
                at,
            },
            Entry::Settings {
                document: r#"{"channels":{"salary\u0000":true}}"#.into(),
                device: "web".into(),
                rolled_back: true,
                at,
            },
            Entry::Dropped { at },
        ]);
        let steps = [
            GoalStep::Renamed("salary\0".into()),
            GoalStep::Filed("salary".into()),
            GoalStep::MarkedDone,
            GoalStep::Undone,
            GoalStep::Seen,
        ];
        entries.extend(steps.map(|step| Entry::Goal { step, at }));
        let imported = TodoContent {
            text: "salary".into(),
            due: Some("2027-01-02".into()),
            once_key: Some("salary/1".into()),
            revision: Some(i64::MIN),
            reference: Some("https://salary.example/1".into()),
            closed: Some(true),
            milestone: Some("salary".into()),
            labels: vec!["salary".into()],
        };
        let plain = TodoContent {
            text: "salary".into(),
            ..TodoContent::default()
        };
        let steps = [
            TodoStep::Written(Box::new(imported)),
            TodoStep::Written(Box::new(plain)),
            TodoStep::Answered("salary".into()),
            TodoStep::Answered(String::new()),
            TodoStep::Reopened,
        ];
        entries.extend(steps.map(|step| Entry::Todo { step, at }));
        entries
    }

    #[test]
    fn every_entry_reads_back_and_its_redacted_form_names_nothing() {
        for entry in entries() {
            let (body, mails) = encode(&entry).unwrap();
            let mails = mails.iter().map(|mail| {
                let files = mail.attachments.iter().map(|file| file.bytes.to_vec());
                decode_mail(&encode_mail(mail), files.collect()).unwrap()
            });
            let read = decode(kind(&entry), &body, Some(mails.collect()));
            assert_eq!(read, Ok(entry.clone()));

            let (shape, _) = encode(&entry.redacted()).unwrap();
            assert!(!shape.contains("salary"), "{shape}");
            let read = decode(kind(&entry), &shape, None).unwrap();
            assert_eq!(read.redacted(), entry.redacted());
        }
    }

    #[test]
    fn every_event_of_a_send_reads_back_from_the_ledger() {
        let send = Dispatch {
            act: [1; 32],
            receiver: [2; 32],
            attempt: u32::MAX,
        };
        let at = 7;
        let mut entries = vec![
            Entry::Decided {
                send: Some(send),
                at,
            },
            Entry::Decided { send: None, at },
            Entry::Reconsidered { at },
            Entry::OutcomeAsked { at },
        ];
        entries.extend([true, false].map(|sent| Entry::OutcomeAnswered { sent, at }));
        let results = [
            SendResult::Accepted("receipt\0".into()),
            SendResult::NotSent,
            SendResult::Unknown,
            SendResult::Altered,
        ];
        entries.extend(results.map(|result| Entry::Sent { result, at }));
        for entry in entries {
            let event = event(&entry).unwrap();
            assert_eq!(event_name(event.name), Some(event.name));
            let (body, _) = encode(&entry).unwrap();
            assert_eq!(from_event(event, Some(&body)), Ok(entry.clone()));
            assert_eq!(from_event(event, None), Ok(entry.redacted()));
        }
    }

    #[test]
    fn a_number_that_bigint_cannot_hold_is_refused_and_never_wraps() {
        let most = i64::MAX as u64;
        assert_eq!(bigint(most), Ok(i64::MAX));
        for number in [most + 1, u64::MAX] {
            assert_eq!(bigint(number).unwrap_err().kind, FaultKind::Refused);
        }
        for number in [0, 1, most - 1, LogKey::END] {
            assert_eq!(placed(place(number).unwrap()), Ok(number));
        }
        for number in [most, most + 1, LogKey::END - 1] {
            assert_eq!(place(number).unwrap_err().kind, FaultKind::Refused);
        }
        assert!(placed(-1).is_err());
        let late = Entry::Asked {
            text: String::new(),
            corrects: None,
            arrival: Arrival::Queued,
            at: 0,
            deadline: most + 1,
            telegram: None,
        };
        assert_eq!(encode(&late).unwrap_err().kind, FaultKind::Refused);
    }
}
