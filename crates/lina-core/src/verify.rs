//! The core verifies a finished run (build 5 design on lina#1146). A run of a task of another kind than code that ended
//! is verified by its result and its uploaded files. A proven run makes its task done and writes no message: the goal's
//! item shows it. There is no queue to lose: a run still `checking` is the work left, so a crash leaves the run to the
//! next pass, and the state guard of the change makes a repeated pass change nothing.

use tokio_postgres::Row;

use crate::run_result::{Outcome, RunResult};
use crate::store::{Store, StoreError};
use crate::turn;
use crate::work::{self, Check, RunId, TaskKind};

/// What `one` reads of a run that is `checking`.
const RUN: &str = "SELECT t.kind, r.result,
        ARRAY(SELECT a.name FROM work.artifacts a WHERE a.run_id = r.run_id ORDER BY a.name), r.cause
    FROM work.runs r JOIN work.tasks t USING (task_id)
    WHERE r.run_id = $1 AND r.state = 'checking'";

const CHECKING: &str = "SELECT run_id FROM work.runs WHERE state = 'checking' ORDER BY state_at";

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

/// The core's check of an ended run from how it ended, its run result text and the names it uploaded; None for a task of
/// code, which its forge checks, unless its run says it is blocked: a run that stopped for an approval left nothing for
/// a forge to check, and only the goal session can ask the person. The hash of an upload is checked when it arrives,
/// so a name here was uploaded with its hash. A cause starts with the end's own (exit, timeout, stopped), which the
/// verification would otherwise replace.
pub fn check(
    kind: &TaskKind,
    ended: &str,
    text: Option<&str>,
    uploaded: &[String],
) -> Option<Found> {
    let run_result = text.and_then(RunResult::parse);
    if let Some(run_result) = run_result
        .as_ref()
        .filter(|run_result| run_result.result == Outcome::Blocked)
    {
        return Some(Found::Unverified(match run_result.needs.as_str() {
            "" => format!("{ended}: the run says it is blocked"),
            needs => format!("{ended}: the run says it is blocked, needs {needs}"),
        }));
    }
    if matches!(kind, TaskKind::Code { .. }) {
        return None;
    }
    let Some(run_result) = run_result else {
        return Some(Found::Unverified(format!(
            "{ended}: RESULT.md is missing or does not parse"
        )));
    };
    Some(
        match run_result
            .artifacts
            .iter()
            .find(|name| !uploaded.contains(name))
        {
            Some(name) => Found::Rejected(format!("{ended}: {name} was not uploaded")),
            None => Found::Proven,
        },
    )
}

/// What the verification reads of a run.
struct Read {
    kind: TaskKind,
    text: Option<String>,
    uploaded: Vec<String>,
    ended: String,
}

impl From<&Row> for Read {
    fn from(row: &Row) -> Self {
        let kind = match row.get::<_, &str>(0) {
            "code" => TaskKind::Code {
                repo: String::new(),
                base: None,
            },
            _ => TaskKind::Other { doer: None },
        };
        Read {
            kind,
            text: row.get(1),
            uploaded: row.get(2),
            ended: row.get(3),
        }
    }
}

/// Verifies one run that is `checking`: applies the check and changes the run by it. A task of code, or a run another
/// pass verified first, changes nothing.
pub async fn one(store: &Store, run: RunId) -> Result<(), StoreError> {
    store
        .shared(async |transaction| {
            let Some(read) = transaction.query_opt(RUN, &[&run.0]).await? else {
                return Ok(());
            };
            let read = Read::from(&read);
            let found = check(
                &read.kind,
                &read.ended,
                read.text.as_deref(),
                &read.uploaded,
            );
            if let Some(found) = found {
                work::run_check(transaction, run, found.as_check()).await?;
            }
            Ok(())
        })
        .await
}

/// Verifies every run that is `checking`. An error is reported and the pass moves on: the run stays `checking`, so the
/// next pass tries its change again.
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
                if let Err(error) = one(store, run).await {
                    turn::report(&error);
                }
            }
        }
        Err(error) => turn::report(&error),
    }
}
