//! The core judges a finished run (build 5 design on lina#1146). A run of a task of another kind than code that ended
//! is judged by its result and its uploaded files, and a proven one is told to the person in the same transaction as
//! the change: a card in the owner's chat and a report in the goal's conversation. There is no queue to lose: a run
//! still `checking` is the work left, so a crash, or a failed report, leaves the run to the next pass, and the state
//! guard of the change with the one-card index make a repeated pass change nothing.

use tokio_postgres::Row;
use uuid::Uuid;

use crate::memo::{Memo, Outcome};
use crate::point::{self, NewReport};
use crate::store::{AgentId, Store, StoreError};
use crate::turn;
use crate::work::{self, Check, RunId, TaskId, TaskKind};

/// What `judge` reads of a run, from one shared read.
const RUN: &str = "SELECT g.agent, r.state, t.task_id, t.kind, t.title, r.memo, g.conversation_id,
        ARRAY(SELECT a.name FROM work.artifacts a WHERE a.run_id = r.run_id ORDER BY a.name), r.cause
    FROM work.runs r JOIN work.tasks t USING (task_id) JOIN work.goals g USING (goal_id)
    WHERE r.run_id = $1";

const CHECKING: &str = "SELECT run_id FROM work.runs WHERE state = 'checking' ORDER BY state_at";

const STATE: &str = "SELECT state FROM work.runs WHERE run_id = $1";

/// What [`check`] found, with a cause that may name a file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Found {
    Proven,
    Rejected(String),
    Unverified(String),
}

impl Found {
    fn as_check(&self) -> Check<'_> {
        match self {
            Found::Proven => Check::Proven,
            Found::Rejected(cause) => Check::Rejected(cause),
            Found::Unverified(cause) => Check::Unverified(cause),
        }
    }
}

/// The core's check of an ended run from how it ended, its memo text and the names it uploaded; None for a task of code,
/// which is judged by its forge. The hash of an upload is checked when it arrives, so a name here was uploaded with its
/// hash. A cause starts with the end's own (exit, timeout, stopped), which the judgement would otherwise replace.
pub fn check(
    kind: &TaskKind,
    ended: &str,
    memo: Option<&str>,
    uploaded: &[String],
) -> Option<Found> {
    if matches!(kind, TaskKind::Code { .. }) {
        return None;
    }
    let Some(memo) = memo.and_then(Memo::parse) else {
        return Some(Found::Unverified(format!(
            "{ended}: RESULT.md is missing or does not parse"
        )));
    };
    if memo.result == Outcome::Blocked {
        return Some(Found::Unverified(format!(
            "{ended}: the run says it is blocked"
        )));
    }
    Some(
        match memo.artifacts.iter().find(|name| !uploaded.contains(name)) {
            Some(name) => Found::Rejected(format!("{ended}: {name} was not uploaded")),
            None => Found::Proven,
        },
    )
}

/// What the judgement reads of a run.
struct Read {
    agent: AgentId,
    state: String,
    task: TaskId,
    kind: TaskKind,
    title: String,
    memo: Option<String>,
    conversation: Uuid,
    uploaded: Vec<String>,
    ended: String,
}

impl From<&Row> for Read {
    fn from(row: &Row) -> Self {
        let kind = match row.get::<_, &str>(3) {
            "code" => TaskKind::Code {
                repo: String::new(),
                base: None,
            },
            _ => TaskKind::Other { doer: None },
        };
        Read {
            agent: AgentId::new(row.get::<_, String>(0)),
            state: row.get(1),
            task: TaskId(row.get(2)),
            kind,
            title: row.get(4),
            memo: row.get(5),
            conversation: row.get(6),
            uploaded: row.get(7),
            ended: row.get(8),
        }
    }
}

/// The body of a run's report: the memo's text, then the files it produced.
fn body(memo: &Memo) -> String {
    if memo.artifacts.is_empty() {
        return memo.body.clone();
    }
    let names: Vec<String> = memo
        .artifacts
        .iter()
        .map(|name| format!("- {name}"))
        .collect();
    format!("{}\n\n## Artifacts\n\n{}", memo.body, names.join("\n"))
}

/// Judges one run that is `checking`: applies the check, and when it proves the run, writes the card and the report in
/// the same transaction. Anything else, or a run another pass judged first, changes nothing.
pub async fn judge(store: &Store, run: RunId) -> Result<(), StoreError> {
    let read = store
        .shared(async |transaction| {
            Ok(transaction
                .query_opt(RUN, &[&run.0])
                .await?
                .as_ref()
                .map(Read::from))
        })
        .await?;
    let Some(read) = read else { return Ok(()) };
    if read.state != "checking" {
        return Ok(());
    }
    let Some(found) = check(
        &read.kind,
        &read.ended,
        read.memo.as_deref(),
        &read.uploaded,
    ) else {
        return Ok(());
    };
    store
        .scoped(&read.agent, async |transaction| {
            // An agent the core does not serve has no chat to tell: its run waits, and no change is made.
            let Some(served) = turn::agent(transaction, &read.agent).await? else {
                return Ok(());
            };
            if !work::run_check(transaction, run, found.as_check()).await? {
                return Ok(());
            }
            let state: String = transaction.query_one(STATE, &[&run.0]).await?.get(0);
            if state != "proven" {
                return Ok(());
            }
            let memo = read
                .memo
                .as_deref()
                .and_then(Memo::parse)
                .expect("a proven run has a memo that parses");
            let chat = turn::app_conversation(transaction, &read.agent, &served).await?;
            point::card(transaction, chat, read.task.0).await?;
            // A summary is one line and never empty; a memo that leaves `stands` out is summarised by its task.
            let summary = if memo.stands.is_empty() {
                &read.title
            } else {
                &memo.stands
            };
            let report = NewReport {
                title: &read.title,
                summary,
                body: &body(&memo),
                line: &format!("Done: {}", read.title),
                item: Some(read.task.0),
            };
            point::report_save(transaction, read.conversation, &report).await?;
            Ok(())
        })
        .await
}

/// Judges every run that is `checking`. An error is reported and the pass moves on: the run stays `checking`, so the
/// next pass tries its change and its report again.
pub async fn drive(store: &Store) {
    let runs = store
        .shared(async |transaction| {
            Ok(transaction
                .query(CHECKING, &[])
                .await?
                .iter()
                .map(|row| RunId(row.get(0)))
                .collect::<Vec<_>>())
        })
        .await;
    match runs {
        Ok(runs) => {
            for run in runs {
                if let Err(error) = judge(store, run).await {
                    turn::report(&error);
                }
            }
        }
        Err(error) => turn::report(&error),
    }
}
