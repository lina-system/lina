//! The record of outward acts (lina#165). The engine cannot say whether a call that was cut off took effect, so an act
//! nobody reported is `outcome_unknown`, and only proof or the person's word lets a run do it again.

use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use uuid::Uuid;

use super::{
    Claim, EndedBy, Kind, NewTodo, OpenedBy, RunId, TaskId, TodoId, event, exec_hit, lock,
    query_map, query_opt_col, todo_close, todo_open,
};
use crate::permissions::ask::todo::sorted;
use crate::permissions::{decision, redact};
use crate::store::{AgentId, StoreError, Transaction};

/// The answers of the to-do that asks the person about a floor act whose outcome is unknown.
pub const WAS_DONE: &str = "it was done";
pub const AGAIN: &str = "do it again";

/// Whether the act `a` is `failed` only because the person answered [`AGAIN`] on its to-do while its outcome was
/// unknown, and has not begun since: its earlier attempt may have gone out, so the state alone does not say that nothing
/// did. The mark is the row's own, which only that answer writes: the core asks the person only about an unknown
/// outcome it already read (`read_at`), and every other way to `failed` leaves `read_at` empty (a new attempt clears
/// it, and a reading settles only an unread row). A new attempt clears both, and nothing done later to the to-do, such
/// as reopening and answering it again, changes them. `$n` is the parameter that holds [`BY_PERSON_AGAIN`].
macro_rules! retried {
    ($by_person_again:literal) => {
        concat!(
            "(a.state = 'failed' AND a.read_at IS NOT NULL AND a.result = ",
            $by_person_again,
            ")"
        )
    };
}
pub(super) use retried;

const RETRIED: &str = concat!(
    "SELECT ",
    retried!("$3"),
    " FROM goals.acts a WHERE a.task_id = $1 AND a.key = $2"
);

const BY_PERSON_DONE: &str = "the person said it was done";
pub(super) const BY_PERSON_AGAIN: &str = "the person said to do it again";

const HOLDER: &str =
    "SELECT task_id FROM goals.runs WHERE run_id = $1 AND claim = $2 AND state = 'running'";
const ROW: &str = "SELECT state, result FROM goals.acts WHERE task_id = $1 AND key = $2";
const START: &str = "INSERT INTO goals.acts (act_id, task_id, run_id, key, kind, summary, floor, state)
    VALUES (gen_random_uuid(), $1, $2, $3, $4, $5, $6, 'started')
    ON CONFLICT (task_id, key) DO UPDATE SET run_id = EXCLUDED.run_id, kind = EXCLUDED.kind,
        summary = EXCLUDED.summary, floor = EXCLUDED.floor, state = 'started', result = NULL, read_at = NULL,
        state_at = now(), attempt = goals.acts.attempt + 1
    WHERE goals.acts.state = 'failed'
    RETURNING act_id";
const END: &str = "UPDATE goals.acts SET state = $3, result = $4, state_at = now()
    WHERE run_id = $1 AND key = $2 AND state = 'started' RETURNING act_id";
const READ: &str = "UPDATE goals.acts SET read_at = now()
    WHERE act_id = $1 AND attempt = $2 AND state = 'outcome_unknown' AND read_at IS NULL";
const UNKNOWN: &str = "UPDATE goals.acts SET state = 'outcome_unknown', state_at = now()
    WHERE run_id = $1 AND state = 'started' RETURNING act_id";
/// Settles the attempt a reading or an answer was about (`$4`), and no later one.
const SETTLE: &str = "UPDATE goals.acts SET state = $2, result = $3, state_at = now()
    WHERE act_id = $1 AND attempt = $4 AND state = 'outcome_unknown'";
/// The person answers only about an attempt the core read and asked about.
const ANSWER: &str = "UPDATE goals.acts SET state = $2, result = $3, state_at = now()
    WHERE act_id = $1 AND attempt = $4 AND state = 'outcome_unknown' AND read_at IS NOT NULL";
/// Whether the attempt a pass is about to ask about is still the act's attempt, unknown and read.
const ASKABLE: &str = "SELECT FROM goals.acts
    WHERE act_id = $1 AND attempt = $2 AND state = 'outcome_unknown' AND read_at IS NOT NULL";
/// Open questions about the act that are not the question about attempt `$2`.
const STALE: &str = "SELECT todo_id FROM goals.todos
    WHERE state = 'open' AND (once_key = 'act:' || $1::uuid OR starts_with(once_key, 'act:' || $1::uuid || ':'))
      AND once_key <> 'act:' || $1::uuid || ':' || $2::int";
const STALE_NOTE: &str = "this question was about another attempt of the act";
const UNSETTLED: &str =
    "SELECT a.act_id, a.task_id, a.run_id, a.key, a.kind, a.summary, a.floor, a.attempt,
        a.read_at IS NULL AS unread, g.agent
    FROM goals.acts a JOIN goals.tasks t USING (task_id) JOIN goals.goals g USING (goal_id)
    WHERE a.state = 'outcome_unknown'
      AND (a.read_at IS NULL OR a.floor AND NOT EXISTS (
          SELECT FROM goals.todos w WHERE w.once_key = 'act:' || a.act_id || ':' || a.attempt
            AND w.state = 'open'))
    ORDER BY a.state_at, a.act_id";

str_enum!(enum State [Clone, Copy] {
    Done => "done", Failed => "failed", Unknown => "outcome_unknown",
});

/// What Permissions says of an act that may begin (lina#572, lina#607). The record keeps no list of its own.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Standing {
    Refused(&'static str),
    /// The act may go out now. `floor`: it is on the approval floor, and this spent the person's approval of it.
    Go {
        floor: bool,
    },
    /// It waits for the person's answer on this to-do.
    Wait {
        todo: TodoId,
    },
}

#[derive(Clone, Copy, Debug)]
pub struct NewAct<'a> {
    pub kind: &'a str,
    pub summary: &'a str,
    pub content: &'a Value,
}

/// The core's answer to a run that declares an act.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Begun {
    Refused(&'static str),
    /// The act is recorded as started: the run acts, then reports with [`act_end`].
    Go,
    /// An earlier run did it. The run does not act and goes on from the stored result.
    Done {
        result: Option<String>,
    },
    /// It was begun and nobody knows how it ended. The run does not act and ends as blocked.
    OutcomeUnknown,
    /// It waits for the person's approval on this to-do. Nothing is recorded; the run does not act and ends as
    /// blocked.
    Wait {
        todo: TodoId,
    },
}

/// What the run says of an act it began. Its word that the act failed is not proof that nothing went out: a call that
/// timed out or was cut off may have arrived, and that is [`Outcome::Unknown`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Outcome {
    /// It took effect.
    Done,
    /// It did not happen: the receiver refused it, or the call never left.
    NotDone,
    /// The run cannot tell.
    Unknown,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Reported {
    Recorded,
    /// The claim does not hold the run.
    Stale,
    /// The run has no started act under that key.
    NotStarted,
}

/// The key of an act: the sha256 of its kind and content with object keys in order, so the same act of a later run
/// has the same key. A receiver that takes an idempotency key is given this one.
pub fn act_key(kind: &str, content: &Value) -> String {
    let fixed = sorted(&json!({"kind": kind, "content": content})).to_string();
    base16ct::lower::encode_string(&Sha256::digest(fixed))
}

async fn holder(
    tx: &Transaction<'_>,
    run: RunId,
    claim: Claim,
) -> Result<Option<Uuid>, StoreError> {
    query_opt_col(tx, HOLDER, &[&run.0, &claim.0]).await
}

/// Declares an act before the run does it, and gives its key with the answer. `None` when the claim does not hold the
/// run. An act the record already holds as done, started or unknown is answered from the record. Only a new act, or
/// one that failed, is put to Permissions with its key, in this transaction, so an approval is spent with the write of
/// `started` or not at all. Only [`Begun::Go`] writes: it appends one event, and it is given once for a key until that
/// act is recorded as failed.
pub async fn act_begin(
    tx: &Transaction<'_>,
    run: RunId,
    claim: Claim,
    new: NewAct<'_>,
    permissions: impl AsyncFnOnce(&Transaction<'_>, &str) -> Result<Standing, StoreError>,
) -> Result<Option<(String, Begun)>, StoreError> {
    lock(tx).await?;
    let Some(task) = holder(tx, run, claim).await? else {
        return Ok(None);
    };
    let key = act_key(new.kind, new.content);
    let answer = match tx.query_opt(ROW, &[&task, &key]).await? {
        Some(row) if row.get::<_, &str>(0) == "done" => Begun::Done { result: row.get(1) },
        Some(row) if row.get::<_, &str>(0) != "failed" => Begun::OutcomeUnknown,
        _ => match permissions(tx, &key).await? {
            Standing::Refused(reason) => Begun::Refused(reason),
            Standing::Wait { todo } => Begun::Wait { todo },
            Standing::Go { floor } => {
                let summary = redact::stored(new.summary);
                let act: Uuid = tx
                    .query_one(START, &[&task, &run.0, &key, &new.kind, &summary, &floor])
                    .await?
                    .get(0);
                event(tx, Kind::Act, act).await?;
                Begun::Go
            }
        },
    };
    Ok(Some((key, answer)))
}

/// Reports how a started act of the run ended, with one event. An act that did not happen is `failed` and may be
/// begun again; one the run cannot tell about is `outcome_unknown` at once.
pub async fn act_end(
    tx: &Transaction<'_>,
    run: RunId,
    claim: Claim,
    key: &str,
    outcome: Outcome,
    result: &str,
) -> Result<Reported, StoreError> {
    lock(tx).await?;
    if holder(tx, run, claim).await?.is_none() {
        return Ok(Reported::Stale);
    }
    let state = match outcome {
        Outcome::Done => State::Done,
        Outcome::NotDone => State::Failed,
        Outcome::Unknown => State::Unknown,
    };
    let result = redact::stored(result);
    let Some(act) = query_opt_col(tx, END, &[&run.0, &key, &state.as_str(), &result]).await? else {
        return Ok(Reported::NotStarted);
    };
    super::spend::settle_checkout(tx, act).await?;
    event(tx, Kind::Act, act).await?;
    Ok(Reported::Recorded)
}

/// Whether the act of the task under `key` is a new attempt the person asked for while the earlier one's outcome was
/// unknown ([`retried`]).
pub(super) async fn asked_again(
    tx: &Transaction<'_>,
    task: TaskId,
    key: &str,
) -> Result<bool, StoreError> {
    Ok(
        query_opt_col(tx, RETRIED, &[&task.0, &key, &BY_PERSON_AGAIN])
            .await?
            .unwrap_or(false),
    )
}

pub(super) async fn started_to_unknown(tx: &Transaction<'_>, run: RunId) -> Result<(), StoreError> {
    for row in tx.query(UNKNOWN, &[&run.0]).await? {
        event(tx, Kind::Act, row.get(0)).await?;
    }
    Ok(())
}

async fn settle_row(
    tx: &Transaction<'_>,
    sql: &str,
    (act, attempt): (Uuid, i32),
    state: State,
    result: &str,
) -> Result<bool, StoreError> {
    if !exec_hit(tx, sql, &[&act, &state.as_str(), &result, &attempt]).await? {
        return Ok(false);
    }
    // A person's answer runs as the keeper. Only the core can settle paid_calls.
    let core = AgentId::new("");
    crate::store::within(tx, &core, async || {
        super::spend::settle_checkout(tx, act).await
    })
    .await?;
    event(tx, Kind::Act, act).await?;
    Ok(true)
}

/// The once key of the question about one attempt of an act: an answer settles that attempt and no other.
fn question_key(act: Uuid, attempt: i32) -> String {
    format!("act:{act}:{attempt}")
}

fn asked_about(once_key: &str) -> Option<(Uuid, i32)> {
    let (act, attempt) = once_key.strip_prefix("act:")?.split_once(':')?;
    Some((Uuid::parse_str(act).ok()?, attempt.parse().ok()?))
}

/// The person's answer on the question about one attempt, in the transaction that ends it. A question of another
/// attempt, or of a record from before attempts were counted (`act:<act_id>`), settles nothing.
pub(super) async fn answered(
    tx: &Transaction<'_>,
    once_key: &str,
    answer: &str,
) -> Result<(), StoreError> {
    let Some(attempt) = asked_about(once_key) else {
        return Ok(());
    };
    let (state, result) = match answer {
        WAS_DONE => (State::Done, BY_PERSON_DONE),
        AGAIN => (State::Failed, BY_PERSON_AGAIN),
        _ => return Ok(()),
    };
    settle_row(tx, ANSWER, attempt, state, result).await?;
    Ok(())
}

/// What the core read about an act whose outcome nobody reported, without repeating the act. Only proof settles it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Seen {
    /// Proof that it took effect.
    Done,
    /// Proof that it did not happen.
    NotDone,
    /// The core has no place to read it, or the place did not answer.
    Unavailable,
    /// What the core read proves neither.
    Inconclusive,
    /// What the core read says both.
    Contradictory,
}

impl Seen {
    fn settles(self) -> Option<(State, &'static str)> {
        match self {
            Seen::Done => Some((State::Done, "recorded as done")),
            Seen::NotDone => Some((
                State::Failed,
                "recorded as not done, so a later run may do it",
            )),
            Seen::Unavailable | Seen::Inconclusive | Seen::Contradictory => None,
        }
    }

    fn read(self) -> &'static str {
        match self {
            Seen::Done => "the core read that it took effect",
            Seen::NotDone => "the core read that it did not happen",
            Seen::Unavailable => "the core could not read whether it took effect",
            Seen::Inconclusive => "what the core read does not say whether it took effect",
            Seen::Contradictory => {
                "what the core read says both that it took effect and that it did not"
            }
        }
    }
}

/// An act whose outcome is unknown, as the reader of the settling pass is given it.
#[derive(Clone, Debug)]
pub struct Unknown {
    pub act: Uuid,
    pub task: TaskId,
    pub run: RunId,
    pub kind: String,
    pub summary: String,
}

pub(super) struct Unsettled {
    pub unknown: Unknown,
    pub agent: AgentId,
    pub floor: bool,
    pub unread: bool,
    /// The attempt the pass saw, which it reads, settles and asks about, and no later one.
    attempt: i32,
    key: String,
}

pub(super) async fn unsettled(tx: &Transaction<'_>) -> Result<Vec<Unsettled>, StoreError> {
    query_map(tx, UNSETTLED, &[], |row| Unsettled {
        unknown: Unknown {
            act: row.get("act_id"),
            task: TaskId(row.get("task_id")),
            run: RunId(row.get("run_id")),
            kind: row.get("kind"),
            summary: row.get("summary"),
        },
        agent: AgentId::new(row.get::<_, String>("agent")),
        floor: row.get("floor"),
        unread: row.get("unread"),
        attempt: row.get("attempt"),
        key: row.get("key"),
    })
    .await
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Decided {
    Settled,
    StillUnknown,
}

pub(super) async fn decide(
    tx: &Transaction<'_>,
    act: &Unsettled,
    seen: Seen,
) -> Result<Decided, StoreError> {
    lock(tx).await?;
    let id = act.unknown.act;
    let settles = seen.settles();
    let (written, choice) = match settles {
        Some((state, choice)) => (
            settle_row(tx, SETTLE, (id, act.attempt), state, seen.read()).await?,
            choice,
        ),
        None => (
            exec_hit(tx, READ, &[&id, &act.attempt]).await?,
            "left unknown, so no run does it again",
        ),
    };
    if !written {
        return Ok(Decided::Settled);
    }
    if settles.is_some() || !act.floor {
        let evidence = json!({
            "act": id, "task": act.unknown.task.0, "run": act.unknown.run.0,
            "kind": act.unknown.kind, "key": act.key, "read": seen.read(),
        });
        decision::act(tx, &act.agent, &act.unknown.summary, choice, &evidence).await?;
    }
    Ok(if settles.is_some() {
        Decided::Settled
    } else {
        Decided::StillUnknown
    })
}

pub(super) async fn ask(
    tx: &Transaction<'_>,
    act: &Unsettled,
) -> Result<Option<TodoId>, StoreError> {
    lock(tx).await?;
    let (id, attempt) = (act.unknown.act, act.attempt);
    // The pass saw this attempt in an earlier transaction: it asks only while that attempt is still unknown and read.
    if tx.query_opt(ASKABLE, &[&id, &attempt]).await?.is_none() {
        return Ok(None);
    }
    for row in tx.query(STALE, &[&id, &attempt]).await? {
        todo_close(
            tx,
            TodoId(row.get(0)),
            None,
            EndedBy::Core,
            Some(STALE_NOTE),
        )
        .await?;
    }
    let Unknown { kind, summary, .. } = &act.unknown;
    let key = question_key(id, attempt);
    let what = format!("Was this done? {summary}");
    let why = format!(
        "The run stopped before it reported how this {kind} ended, so nobody knows whether it went out."
    );
    let options = [WAS_DONE.to_owned(), AGAIN.to_owned()];
    let new = NewTodo {
        goal: None,
        task: Some(act.unknown.task),
        what: &what,
        why: &why,
        recommend: "",
        material: "",
        once_key: Some(&key),
        options: &options,
        due: None,
        judgement: false,
        held: false,
        opened_by: OpenedBy::Agent,
    };
    todo_open(tx, &act.agent, new).await
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::act_key;

    #[test]
    fn the_same_act_has_the_same_key_however_its_content_is_ordered() {
        let mail = json!({"to": "a@example.com", "body": {"subject": "Hello", "text": "Hi"}});
        let reordered = json!({"body": {"text": "Hi", "subject": "Hello"}, "to": "a@example.com"});
        let key = act_key("mail", &mail);
        assert_eq!(key, act_key("mail", &reordered));
        assert_eq!(key.len(), 64);
        assert!(
            key.bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        );
        assert_ne!(key, act_key("message", &mail));
        assert_ne!(
            key,
            act_key(
                "mail",
                &json!({"to": "b@example.com", "body": mail["body"]})
            )
        );
        assert_ne!(
            act_key("post", &json!(["a", "b"])),
            act_key("post", &json!(["b", "a"]))
        );
    }
}
