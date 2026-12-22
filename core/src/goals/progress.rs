//! A run's progress file and the first message of a later run of its task (lina#165). A worker keeps `PROGRESS.md` in
//! its folder, and the node sends each version of it to the core as the run's activity text named after the file. A
//! later run of the task, on any node and with or without the earlier run's session, starts from that text and from
//! the core's record of the task's outward acts, which the file may predate.

use super::acts::{BY_PERSON_AGAIN, lineage, retried};
use super::{RunId, TaskId, exists, query_map, query_opt_col};
use crate::store::{StoreError, Transaction};

/// The file's name in the run's folder, and the `message` of the activity text that carries it.
pub const FILE: &str = "PROGRESS.md";

/// The most bytes of the file the node sends, which it sends whole: a later run reads its last step at its end. Its
/// masked text in one activity batch stays well inside the body limit of the node's activity route.
pub const LIMIT: usize = 128 * 1024;
/// The text the node sends in place of a file over [`LIMIT`], which replaces the run's earlier version at the core, so
/// a later run never takes an older version or a start of the file for the last one.
pub const OVER: &str = "PROGRESS.md is over 128 KiB, so the core holds no copy of it.";
/// What the node tells the worker the first time its file goes over [`LIMIT`].
pub const TOO_LONG: &str = "Error: your PROGRESS.md is over 128 KiB, the most the core keeps, so a later run of this \
    task would start without it. Cut it down to what is done, what is left and what you are doing now, a few lines \
    each.";

const EARLIER: &str =
    "SELECT FROM goals.runs WHERE task_id = $1 AND run_id <> $2 AND node_id IS NOT NULL LIMIT 1";
/// The core numbers a task's runs as it queues them, and a run numbers its own lines, so neither order rests on a
/// node's clock: `at` is the time the node read, and nodes' clocks differ.
const LATEST: &str =
    "SELECT a.data->>'text' FROM goals.run_activity a JOIN goals.runs r USING (run_id)
    WHERE r.task_id = $1 AND a.kind = 'text' AND a.data->>'message' = $2
    ORDER BY r.attempt DESC, a.seq DESC LIMIT 1";
const ACTS: &str = concat!(
    lineage!(),
    ", ranked AS (
        SELECT DISTINCT ON (a.key)
            a.kind, a.summary, a.state, a.result, ",
    retried!("$2"),
    " AS retried, a.outcome_source, a.evidence_ref, a.created_at, a.act_id
        FROM lineage l JOIN goals.acts a ON a.task_id = l.task_id
        ORDER BY a.key, (a.state = 'failed'), l.depth
    )
    SELECT kind, summary, state, result, retried, outcome_source, evidence_ref
    FROM ranked ORDER BY created_at, act_id"
);
/// A stored result is shown up to this many characters: the run reads it to go on, not to audit it.
const RESULT_CHARS: usize = 300;

/// An act's state as a later run reads it. `failed` alone would read as proof that nothing went out, which an act the
/// person asked to do again while its outcome was unknown is not.
fn described(state: &str, asked_again: bool) -> &str {
    match state {
        "failed" if asked_again => {
            "outcome_unknown, and the person asked to do it again (an earlier attempt may have gone out, so a new one \
             may arrive twice; a new attempt asks again)"
        }
        "failed" => "failed (recorded as not done; a new attempt asks again)",
        state => state,
    }
}

/// What a later run of the task reads first, before its brief: the progress file as the last run sent it, the task's
/// acts with their states, and the rule to read the folder before going on. `None` for a task no other run was ever
/// given and that recorded no act.
pub(crate) async fn resume_note(
    tx: &Transaction<'_>,
    task: TaskId,
    run: RunId,
) -> Result<Option<String>, StoreError> {
    let acts = query_map(tx, ACTS, &[&task.0, &BY_PERSON_AGAIN], |row| {
        let result: Option<String> = row.get(3);
        let kind: String = row.get(0);
        let summary: String = row.get(1);
        let retried: bool = row.get(4);
        let state = described(row.get(2), retried);
        let source: Option<String> = row.get(5);
        let evidence: Option<String> = row.get(6);
        let mut line = match result.filter(|r| !r.trim().is_empty()) {
            Some(r) => format!(
                "- {state}: {kind}, {summary}. Result: {}",
                r.chars().take(RESULT_CHARS).collect::<String>()
            ),
            None => format!("- {state}: {kind}, {summary}."),
        };
        if !retried {
            match source.as_deref() {
                Some("owner_confirmation") => {
                    line.push_str(" Source: owner confirmation (not receiver proof).");
                }
                Some("receiver_proof") => line.push_str(" Source: receiver proof."),
                _ => {}
            }
        }
        if let Some(ev) = evidence.filter(|e| !e.trim().is_empty()) {
            line.push_str(&format!(" Evidence: {ev}."));
        }
        line
    })
    .await?;
    let earlier = exists(tx, EARLIER, &[&task.0, &run.0]).await?;
    if acts.is_empty() && !earlier {
        return Ok(None);
    }
    if !earlier {
        return Ok(Some(format!(
            "This task replaces an earlier task that recorded outward acts.\n\n\
             The outward acts, as the core recorded them:\n{}\n\n\
             Do not do again what is recorded as done here. An act recorded as `outcome_unknown` \
             is not done again: `lina_act begin` answers it from the record.",
            acts.join("\n")
        )));
    }
    let progress: Option<Option<String>> = query_opt_col(tx, LATEST, &[&task.0, &FILE]).await?;
    let mut note =
        String::from("This task ran before. This run goes on from where the last one stopped.\n\n");
    match progress.flatten().filter(|p| !p.trim().is_empty()) {
        Some(text) if text == OVER => note.push_str(&format!(
            "The last run's {FILE} grew over 128 KiB, so the core holds no copy of it.\n\n"
        )),
        Some(text) => {
            note.push_str(&format!(
                "{FILE} as the last run sent it:\n\n{}\n\n",
                text.trim_end()
            ));
        }
        None => note.push_str(&format!("The last run sent no {FILE}.\n\n")),
    }
    if acts.is_empty() {
        note.push_str("The core recorded no outward act of this task.\n\n");
    } else {
        note.push_str("The task's outward acts, as the core recorded them:\n");
        note.push_str(&acts.join("\n"));
        note.push_str("\n\n");
    }
    note.push_str(&format!(
        "Before you go on, read the state of the folder you start in: {FILE}, the files it names, and in a repository \
         `git status` and `git log`. Do not do again what is done there or recorded as done here. An act recorded as \
         `outcome_unknown` is not done again: `lina_act begin` answers it from the record."
    ));
    Ok(Some(note))
}
