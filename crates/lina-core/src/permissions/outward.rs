//! The core's one question before a run's outward act (lina#572). An act on the approval floor runs only after the
//! person approves it on its own card, and each approval lets it run once, under the claim and the act key it was asked
//! for. A brief, an answer to another question and a kind off the list never stand for that approval.

use serde_json::{Value, json};
use uuid::Uuid;

use crate::events;
use crate::goals::{
    self, Claim, EndedBy, GoalId, NewTodo, OpenedBy, RunId, TaskId, TodoId, session,
};
use crate::permissions::ask::grant;
use crate::permissions::ask::todo::{APPROVE, REJECT, content_version};
use crate::permissions::floor;
use crate::store::{self, AgentId, StoreError, Transaction};
use crate::talk::point;

/// An outward act a run may ask about: one of [`KINDS`], so a kind off the list cannot be named.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Kind {
    code: &'static str,
    does: &'static str,
}

/// Every kind is a code of the approval floor (crate::permissions::floor::FLOOR), which classifies it.
pub const KINDS: &[Kind] = &[
    Kind {
        code: "mail_send",
        does: "send a mail",
    },
    Kind {
        code: "message_send",
        does: "send a message",
    },
    Kind {
        code: "post_publish",
        does: "publish a post",
    },
    Kind {
        code: "comment_post",
        does: "post a comment",
    },
    Kind {
        code: "order_place",
        does: "place an order",
    },
    Kind {
        code: "payment",
        does: "make a payment",
    },
    Kind {
        code: "git_force_push",
        does: "force-push a branch",
    },
    Kind {
        code: "git_remote_delete",
        does: "delete a remote branch",
    },
    Kind {
        code: "repo_delete",
        does: "delete a repository",
    },
    Kind {
        code: "delete_for_good",
        does: "delete something for good",
    },
];

impl Kind {
    pub fn parse(code: &str) -> Option<Kind> {
        KINDS.iter().copied().find(|k| k.code == code)
    }

    pub fn as_str(self) -> &'static str {
        self.code
    }
}

pub struct Asked<'a> {
    pub run: RunId,
    pub claim: Claim,
    pub kind: Kind,
    /// The act's key as the record of outward acts makes it (lina#165), never made again here.
    pub key: &'a str,
    /// The act as it will go out, checked and made safe to show by the record of outward acts (lina#165) from the
    /// input the run acts on. The card shows it, and the approval holds only for this draft.
    pub draft: &'a Value,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Answer {
    /// The act may run once. `floor` says whether it is on the approval floor, apart from who answered.
    Go { floor: bool },
    /// The act waits for the person's answer on this card.
    Wait { todo: TodoId },
}

/// What a refused run's cause says, in the goal session's next digest.
pub const REFUSED: &str = "refused by the person on its card";
const PREFIX: &str = "outward:";
const WHY: &str = "The run waits for this answer before it acts.";

const RUN: &str = "SELECT t.task_id, t.n, g.goal_id, g.agent, g.conversation_id
    FROM goals.runs r JOIN goals.tasks t USING (task_id) JOIN goals.goals g USING (goal_id)
    WHERE r.run_id = $1 AND r.claim = $2 AND r.state = 'running' FOR UPDATE OF r";
/// The agent the transaction acts for, to put back once the act is decided; unset (NULL) and '' both mean the core.
const SCOPE: &str = "SELECT current_setting('lina.agent_id', true)";
const RESCOPE: &str = "SELECT set_config('lina.agent_id', $1, true)";
/// The act's open card, when it shows this draft; a card of another draft is closed by [`ask`] and asked again.
const OPEN: &str = "SELECT todo_id FROM goals.todos
    WHERE once_key = $1 AND state = 'open' AND approval #>> '{data,digest}' = $2";
const STALE: &str = "SELECT todo_id FROM goals.todos WHERE once_key = $1 AND state = 'open'";
const CLOSED: &str = "SELECT w.what, w.approval #>> '{data,digest}', g.agent, g.conversation_id
    FROM goals.todos w JOIN goals.goals g USING (goal_id)
    WHERE w.once_key = $1 AND w.created_at = $2 AND w.state = 'done'";

fn once_key(run: RunId, claim: Claim, key: &str) -> String {
    format!("{PREFIX}{}:{}:{key}", run.0, claim.0)
}

/// The card's words name the task by its number and the kind alone: a title, a summary or a draft is text the run or
/// the session wrote, and showing the act's target is the record of outward acts' (lina#165).
fn what(n: i32, kind: Kind) -> String {
    format!("Task {n} asks to {}.", kind.does)
}

/// What a grant holds the approval to: the card's words and the draft it showed, by digest, so a changed draft finds
/// no grant.
fn granted(what: &str, digest: &str) -> String {
    format!("{what} {digest}")
}

/// Asks the core whether the act may run now. `None` when the run is not running under this claim.
pub async fn ask(tx: &Transaction<'_>, asked: Asked<'_>) -> Result<Option<Answer>, StoreError> {
    tx.execute(events::LOCK, &[]).await?;
    let Some(row) = tx.query_opt(RUN, &[&asked.run.0, &asked.claim.0]).await? else {
        return Ok(None);
    };
    let (task, n, goal, agent, conversation) = (
        TaskId(row.get(0)),
        row.get::<_, i32>(1),
        GoalId(row.get(2)),
        AgentId::new(row.get::<_, String>(3)),
        row.get(4),
    );
    // The grant the person's approval wrote, like the card and its pointer, is a row of the goal's agent, which only
    // that agent's scope reads. The agent is the one of the run that holds this claim, never one the caller names, and
    // the caller's scope comes back before the transaction goes on.
    let was: Option<String> = tx.query_one(SCOPE, &[]).await?.get(0);
    store::scope(tx, &agent).await?;
    let answer = decide(tx, &asked, task, n, goal, &agent, conversation).await?;
    tx.query_one(RESCOPE, &[&was.unwrap_or_default()]).await?;
    Ok(Some(answer))
}

async fn decide(
    tx: &Transaction<'_>,
    asked: &Asked<'_>,
    task: TaskId,
    n: i32,
    goal: GoalId,
    agent: &AgentId,
    conversation: Uuid,
) -> Result<Answer, StoreError> {
    let once = once_key(asked.run, asked.claim, asked.key);
    let what = what(n, asked.kind);
    let digest = content_version(asked.kind.code, asked.draft);
    if grant::take(tx, conversation, &once, &granted(&what, &digest)).await? {
        let floor = floor::ground(asked.kind.code).is_some();
        return Ok(Answer::Go { floor });
    }
    if let Some(open) = tx.query_opt(OPEN, &[&once, &digest]).await? {
        return Ok(Answer::Wait {
            todo: TodoId(open.get(0)),
        });
    }
    for stale in tx.query(STALE, &[&once]).await? {
        goals::todo_close(tx, TodoId(stale.get(0)), None, EndedBy::Core, None).await?;
    }
    let options = [APPROVE.to_owned(), REJECT.to_owned()];
    let new = NewTodo {
        goal: Some(goal),
        task: Some(task),
        what: &what,
        why: WHY,
        recommend: "",
        material: "",
        once_key: Some(&once),
        options: &options,
        due: None,
        judgement: true,
        held: false,
        opened_by: OpenedBy::Agent,
    };
    let todo = goals::todo_open(tx, agent, new)
        .await?
        .expect("under the lock no card of this act is open");
    let code = asked.kind.code;
    let data = json!({"run": asked.run.0, "task": n, "draft": asked.draft, "digest": digest});
    let approval = json!({"target": code, "code": code, "data": data});
    goals::todo_approval(tx, todo, &approval).await?;
    if let Some(chat) = session::chat(tx, agent).await? {
        point::card(tx, chat, todo.0).await?;
    }
    Ok(Answer::Wait { todo })
}

/// The person's answer on an act's card, in the transaction that ends it: `approve` grants that act once under the
/// claim it was asked for, and `reject` cancels the run while it still holds that claim, whose cause the goal session
/// reads in its next digest. A late answer on the card of a claim that ended moves no later claim or run.
pub(crate) async fn answered(
    tx: &Transaction<'_>,
    once_key: &str,
    made: std::time::SystemTime,
    answer: &str,
) -> Result<(), StoreError> {
    let mut parts = once_key.strip_prefix(PREFIX).unwrap_or_default().split(':');
    let (Some(Ok(run)), Some(Ok(claim))) = (
        parts.next().map(str::parse::<Uuid>),
        parts.next().map(str::parse::<Uuid>),
    ) else {
        return Ok(());
    };
    let (run, claim) = (RunId(run), Claim(claim));
    match answer {
        APPROVE => {
            let row = tx.query_one(CLOSED, &[&once_key, &made]).await?;
            let (what, digest, agent): (String, String, String) =
                (row.get(0), row.get(1), row.get(2));
            let agent = AgentId::new(agent);
            grant::grant(tx, &agent, row.get(3), once_key, &granted(&what, &digest)).await
        }
        REJECT => goals::run_refused(tx, run, claim, REFUSED).await.map(drop),
        _ => Ok(()),
    }
}

pub(crate) fn is_act(once_key: &str) -> bool {
    once_key.starts_with(PREFIX)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_kind_is_on_the_floor_and_a_kind_off_the_list_is_none() {
        for kind in KINDS {
            assert!(floor::ground(kind.code).is_some(), "{}", kind.code);
            assert_eq!(Kind::parse(kind.code), Some(*kind));
        }
        for code in ["push", "pull_request", "MAIL_SEND", "", "chmod_world"] {
            assert_eq!(Kind::parse(code), None, "{code}");
        }
    }
}
