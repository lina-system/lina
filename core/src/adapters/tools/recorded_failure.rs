//! recorded_failure: what the store recorded of a turn, a run, a routine's due time or an outward act that failed or was
//! stopped, and the earlier failures its rows name (lina#1764). It reads the rows each domain keeps, in the agent's own
//! scope, and joins only links a row holds. It returns codes and references, never a text a row holds.

use std::time::SystemTime;

use chrono::{DateTime, SecondsFormat, Utc};
use serde::Deserialize;
use serde_json::{Value, json};
use uuid::Uuid;

use super::{Ctx, Needs, Step, ToolErr, Tools, arg_str, parse_args, refuse};
use crate::goals::recorded as goals;
use crate::permissions::redact;
use crate::scheduler::recorded as scheduler;
use crate::store::{AgentId, Transaction};
use crate::talk::recorded::{self as talk, TurnLink};

const BUDGET: usize = 16_000;
const DAYS: i32 = 7;
const MAX_DAYS: i32 = 90;
const LISTED: usize = 20;
const QUEUED_TURN: &str = "queued_turn";

#[derive(Deserialize)]
struct Arguments {
    #[serde(default, rename = "ref")]
    reference: Option<String>,
    #[serde(default)]
    days: Option<i32>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Ref {
    Turn(Uuid),
    Run(Uuid),
    Routine(Uuid, SystemTime),
    /// An outward act and its attempt, the current one when None.
    Act(Uuid, Option<i32>),
}

impl Ref {
    fn parse(reference: &str) -> Option<Self> {
        let (kind, id) = reference.split_once(':')?;
        match kind {
            "turn" => id.parse().ok().map(Self::Turn),
            "run" => id.parse().ok().map(Self::Run),
            "routine" => {
                let (id, slot) = id.split_once('@')?;
                let slot = DateTime::parse_from_rfc3339(slot).ok()?;
                Some(Self::Routine(id.parse().ok()?, slot.into()))
            }
            "act" => match id.split_once('@') {
                Some((id, attempt)) => {
                    Some(Self::Act(id.parse().ok()?, Some(attempt.parse().ok()?)))
                }
                None => id.parse().ok().map(|id| Self::Act(id, None)),
            },
            _ => None,
        }
    }

    fn text(self) -> String {
        match self {
            Self::Turn(id) => format!("turn:{id}"),
            Self::Run(id) => format!("run:{id}"),
            Self::Routine(id, slot) => format!(
                "routine:{id}@{}",
                DateTime::<Utc>::from(slot).to_rfc3339_opts(SecondsFormat::AutoSi, true)
            ),
            Self::Act(id, Some(attempt)) => format!("act:{id}@{attempt}"),
            Self::Act(id, None) => format!("act:{id}"),
        }
    }
}

struct Record {
    shown: Value,
    failed: bool,
    interrupted: bool,
    /// It was ended on purpose, by the person or with its goal or task.
    stopped: bool,
    /// A cause in words is recorded, which is not returned.
    words: bool,
    earlier: Option<(&'static str, Ref)>,
}

pub fn register(tools: &mut Tools, needs: &Needs) {
    tools.add(
        "recorded_failure",
        "Call this before you say why something failed, stopped or did not happen: a reply (turn), a task's run, a routine's due time or an outward act. With no ref it lists what was recorded as failed or stopped lately, newest first. With a ref from that list it returns that record, the earlier failures its rows lead to in `earlier`, nearest first, and in `start` the first of all. Each has its own cause; a `previous_attempt` is only the attempt before, not the cause of the next. An attempt that was stopped on purpose is not followed. It returns recorded codes and references only. A null `cause` means none was recorded: say so and do not guess one. Service restarts are not recorded.",
        obj!({
            "ref": {"type": "string", "description": "turn:<id>, run:<id>, routine:<id>@<due time> or act:<id>, as this tool returns them. work_list gives the run_id of a run. Leave it out for the list."},
            "days": {"type": "integer", "minimum": 1, "maximum": MAX_DAYS, "description": format!("How many days back the list goes (default {DAYS}).")}
        }),
        Step::Other,
        Some(BUDGET),
        |a| a["ref"].as_str().unwrap_or("recorded failures").to_owned(),
        Ctx::new(needs),
        |ctx, args, _| async move {
            let args = parse_args::<Arguments>("recorded_failure", args)?;
            let days = args.days.unwrap_or(DAYS);
            ensure!(
                (1..=MAX_DAYS).contains(&days),
                format!("days must be a whole number from 1 to {MAX_DAYS}")
            );
            Ok(ctx
                .tx(async |tx| {
                    let found = match args.reference.as_deref().map(str::trim) {
                        Some(reference) => look_up(tx, &ctx.agent, reference).await?,
                        None => list(tx, &ctx.agent, days).await?,
                    };
                    Ok(redact::stored_json(&found))
                })
                .await)
        },
    );
}

fn time(at: SystemTime) -> String {
    DateTime::<Utc>::from(at).to_rfc3339_opts(SecondsFormat::Secs, true)
}

async fn look_up(tx: &Transaction<'_>, agent: &AgentId, reference: &str) -> Result<Value, ToolErr> {
    let Some(asked) = Ref::parse(reference) else {
        return refuse(format!(
            "{reference:?} is not a reference recorded_failure knows; call it with no ref for the list."
        ));
    };
    let Some(mut last) = read(tx, agent, asked).await? else {
        return refuse(format!("{reference} is not readable."));
    };
    let mut out = json!({"record": last.shown, "start": null, "earlier": []});
    if !last.failed {
        out["note"] = json!("No failure is recorded for this.");
        return Ok(out);
    }
    let mut earlier = Vec::new();
    let mut left_out = 0;
    let mut notes = Notes::default();
    notes.add(&last);
    while let Some((link, next)) = last.earlier {
        // A failure did not come from an attempt that was ended on purpose. A routine's due time ended as its turn did.
        let Some(found) = read(tx, agent, next)
            .await?
            .filter(|found| found.failed && (link == QUEUED_TURN || !found.stopped))
        else {
            break;
        };
        if earlier.len() < LISTED {
            let mut shown = found.shown.clone();
            shown["link"] = json!(link);
            earlier.push(shown);
            notes.add(&found);
        } else {
            left_out += 1;
        }
        last = found;
    }
    out["start"] = last.shown["ref"].clone();
    out["earlier"] = json!(earlier);
    if left_out > 0 {
        out["earlier_left_out"] = json!(left_out);
    }
    if let Some(note) = notes.text() {
        out["note"] = json!(note);
    }
    Ok(out)
}

/// The records of a lookup that no code explains in full, by what the agent may say of them.
#[derive(Default)]
struct Notes {
    silent: Vec<String>,
    in_words: Vec<String>,
    interrupted: bool,
}

impl Notes {
    fn add(&mut self, record: &Record) {
        // A routine's due time that failed with the turn it queued has its cause on that turn.
        let told_by_turn = matches!(record.earlier, Some((QUEUED_TURN, _)));
        if told_by_turn {
            return;
        }
        let reference = arg_str(&record.shown, "ref").to_owned();
        if record.words {
            self.in_words.push(reference);
        } else if matches!(record.shown["cause"].as_str(), None | Some("other")) {
            self.silent.push(reference);
            self.interrupted |= record.interrupted;
        }
    }

    fn text(&self) -> Option<String> {
        let mut notes = Vec::new();
        if !self.silent.is_empty() {
            notes.push(format!(
                "No cause was recorded for {}. Say that, and do not guess one.",
                self.silent.join(", ")
            ));
        }
        if self.interrupted {
            notes.push("An interrupted turn here ended before it finished, and no stop by the person is recorded for it. Service restarts are not recorded, so one can be neither confirmed nor ruled out.".to_owned());
        }
        if !self.in_words.is_empty() {
            notes.push(format!(
                "A reason for {} is recorded in words, which this tool does not return. Say that a reason is recorded, not what it is.",
                self.in_words.join(", ")
            ));
        }
        (!notes.is_empty()).then(|| notes.join(" "))
    }
}

async fn list(tx: &Transaction<'_>, agent: &AgentId, days: i32) -> Result<Value, ToolErr> {
    let limit = LISTED as i64 + 1;
    let turns = talk::recent(tx, agent, days, limit).await?;
    let conversations = talk::conversations(tx, agent).await?;
    let times = scheduler::recent_times(tx, agent, &conversations, &turns, days, limit).await?;
    let runs = goals::recent_runs(tx, agent, days, limit).await?;
    let acts = goals::recent_acts(tx, agent, days, limit).await?;
    // A routine's due time stands for the turn it queued.
    let queued: Vec<Uuid> = times.iter().filter_map(|(.., turn)| *turn).collect();
    let mut found: Vec<(SystemTime, Ref)> = turns
        .into_iter()
        .filter(|(id, _)| !queued.contains(id))
        .map(|(id, at)| (at, Ref::Turn(id)))
        .chain(
            times
                .into_iter()
                .map(|((id, slot), at, _)| (at, Ref::Routine(id, slot))),
        )
        .chain(runs.into_iter().map(|(id, at)| (at, Ref::Run(id))))
        .chain(acts.into_iter().map(|(id, at)| (at, Ref::Act(id, None))))
        .collect();
    found.sort_by_key(|(at, _)| std::cmp::Reverse(*at));
    let mut records = Vec::new();
    for (_, reference) in found {
        if let Some(record) = read(tx, agent, reference).await?.filter(|r| r.failed) {
            records.push(record.shown);
        }
        if records.len() > LISTED {
            break;
        }
    }
    let more = records.len() > LISTED;
    records.truncate(LISTED);
    let mut out = json!({"days": days, "records": records, "more": more});
    if records.is_empty() {
        out["note"] = json!("Nothing is recorded as failed or stopped in these days.");
    }
    Ok(out)
}

async fn read(
    tx: &Transaction<'_>,
    agent: &AgentId,
    reference: Ref,
) -> Result<Option<Record>, ToolErr> {
    match reference {
        Ref::Turn(id) => turn(tx, agent, id).await,
        Ref::Run(id) => run(tx, agent, id).await,
        Ref::Routine(id, slot) => routine(tx, agent, id, slot).await,
        Ref::Act(id, attempt) => act(tx, agent, id, attempt).await,
    }
}

async fn turn(tx: &Transaction<'_>, agent: &AgentId, id: Uuid) -> Result<Option<Record>, ToolErr> {
    let Some(turn) = talk::turn(tx, agent, id).await? else {
        return Ok(None);
    };
    let mut shown = json!({
        "ref": Ref::Turn(id).text(),
        "kind": "turn",
        "session": if turn.kind == "goal" { "goal session" } else { "conversation" },
        "state": turn.state,
        "cause": turn.cause,
        "reason_in_words": turn.words,
        "at": time(turn.at),
    });
    if let Some(resets) = turn.resets {
        shown["limit_resets_at"] = json!(time(resets));
    }
    if let Some(message) = &turn.message {
        shown["message"] = json!(format!("msg:{message}"));
    }
    if !turn.calls.is_empty() {
        let calls = turn.calls.iter();
        shown["writes_not_done"] = calls
            .map(|(tool, state)| json!({"tool": tool, "state": state}))
            .collect();
    }
    if let Some((routine, slot)) = scheduler::time_of_turn(tx, agent, id).await? {
        shown["routine"] = json!(Ref::Routine(routine, slot).text());
    }
    let earlier = talk::earlier(tx, agent, &turn).await?.map(|(link, id)| {
        let link = match link {
            TurnLink::SameInstruction => "same_instruction",
            TurnLink::LimitReset => "limit_reset_of",
        };
        (link, Ref::Turn(id))
    });
    Ok(Some(Record {
        shown,
        failed: turn.failed(),
        interrupted: turn.state == "interrupted",
        stopped: turn.stopped,
        words: turn.words,
        earlier,
    }))
}

async fn run(tx: &Transaction<'_>, agent: &AgentId, id: Uuid) -> Result<Option<Record>, ToolErr> {
    let Some(run) = goals::run(tx, agent, id).await? else {
        return Ok(None);
    };
    let mut shown = json!({
        "ref": Ref::Run(id).text(),
        "kind": "run",
        "state": run.state,
        "cause": run.cause,
        "reason_in_words": run.words,
        "at": time(run.at),
        "attempt": run.attempt,
        "started_by": run.started_by,
        "goal": format!("goal:{}", run.goal),
        "goal_state": run.goal_state,
        "task": run.task,
        "task_state": run.task_state,
    });
    if let Some(reason) = run.goal_end_reason {
        shown["goal_end_reason"] = json!(reason);
    }
    if let Some(event) = run.node_event {
        shown["node_event"] = json!(event);
    }
    if !run.acts.is_empty() {
        let acts = run.acts.into_iter();
        shown["acts_not_done"] = acts
            .map(|(act, attempt, state)| {
                json!({"ref": Ref::Act(act, Some(attempt)).text(), "state": state})
            })
            .collect();
    }
    Ok(Some(Record {
        shown,
        failed: run.failed,
        interrupted: false,
        stopped: run.stopped,
        words: run.words,
        earlier: run.previous.map(|id| ("previous_attempt", Ref::Run(id))),
    }))
}

async fn act(
    tx: &Transaction<'_>,
    agent: &AgentId,
    id: Uuid,
    attempt: Option<i32>,
) -> Result<Option<Record>, ToolErr> {
    let Some(act) = goals::act(tx, agent, id, attempt).await? else {
        return Ok(None);
    };
    let failed = act.failed();
    let shown = json!({
        "ref": Ref::Act(id, Some(act.attempt)).text(),
        "kind": "act",
        "act": act.kind,
        "state": act.state,
        // An act's row has no cause code: only who said how it ended, and what was decided about it.
        "cause": null,
        "outcome_source": act.outcome_source,
        "decision": act.decision,
        "reason_in_words": failed && act.words,
        "at": time(act.at),
        "run": Ref::Run(act.run).text(),
    });
    Ok(Some(Record {
        shown,
        failed,
        interrupted: false,
        stopped: false,
        words: act.words,
        earlier: act
            .predecessor
            .map(|n| ("previous_attempt", Ref::Act(id, Some(n)))),
    }))
}

async fn routine(
    tx: &Transaction<'_>,
    agent: &AgentId,
    id: Uuid,
    slot: SystemTime,
) -> Result<Option<Record>, ToolErr> {
    let conversations = talk::conversations(tx, agent).await?;
    let Some(fire) = scheduler::time(tx, agent, &conversations, (id, slot)).await? else {
        return Ok(None);
    };
    let turn = match fire.turn {
        Some(turn) => talk::turn(tx, agent, turn).await?,
        None => None,
    };
    let ended = turn.as_ref().filter(|turn| turn.failed());
    let mut shown = json!({
        "ref": Ref::Routine(id, slot).text(),
        "kind": "routine_time",
        "cron": fire.cron,
        "zone": fire.zone,
        "state": fire.outcome.as_deref().or(fire.dispatch.as_deref()),
        // The row has no cause code. The turn it queued has one when the model or the store ended that turn.
        "cause": null,
        "reason_in_words": fire.words,
        "at": time(ended.map_or(fire.at, |turn| turn.at)),
    });
    if fire.missed > 0 {
        shown["missed_times"] = json!(fire.missed);
    }
    if let Some((from, to)) = fire.gap {
        shown["missed_from"] = json!(time(from));
        shown["missed_to"] = json!(time(to));
    }
    if let Some(turn) = &turn {
        shown["turn"] = json!(Ref::Turn(turn.turn).text());
    }
    Ok(Some(Record {
        shown,
        failed: fire.outcome.as_deref() == Some("failed") || fire.missed > 0 || ended.is_some(),
        interrupted: false,
        stopped: false,
        words: fire.words,
        earlier: ended.map(|turn| (QUEUED_TURN, Ref::Turn(turn.turn))),
    }))
}
