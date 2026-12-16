//! A run's outward act, asked of Permissions and recorded in one transaction (lina#572, lina#165). The act's card is
//! a to-do of its goal: Goals opens it, and the person's answer on it grants the act once or cancels the run.
//! Permissions says what the card asks, what it shows and whether an approval stands (crate::permissions::outward).

use std::time::SystemTime;

use serde_json::Value;
use uuid::Uuid;

use super::acts::{Begun, NewAct, Standing, act_begin, asked_again};
use super::{
    Claim, GoalId, NewTodo, OpenedBy, RunId, TaskId, TodoId, drive, run_refused, todo_approval,
    todo_open,
};
use crate::permissions::ask::todo::{APPROVE, REJECT};
use crate::permissions::outward::{self, Card, Kind};
use crate::store::{self, AgentId, StoreError, Transaction};

const RUN: &str = "SELECT t.task_id, t.n, g.goal_id, g.agent, g.conversation_id
    FROM goals.runs r JOIN goals.tasks t USING (task_id) JOIN goals.goals g USING (goal_id)
    WHERE r.run_id = $1 AND r.claim = $2 AND r.state = 'running'";
const OPEN: &str = "SELECT todo_id FROM goals.todos WHERE once_key = $1 AND state = 'open'";
const CLOSED: &str = "SELECT w.what, w.approval #>> '{data,digest}', g.agent, g.conversation_id
    FROM goals.todos w JOIN goals.goals g USING (goal_id)
    WHERE w.once_key = $1 AND w.created_at = $2 AND w.state = 'done'";

/// An outward act a run declares. Its kind is one of Permissions' list, so a kind off the list never reaches the
/// record or a card: the caller refuses it.
#[derive(Clone, Copy, Debug)]
pub struct OutwardAct<'a> {
    pub kind: Kind,
    pub summary: &'a str,
    /// The input the run acts on. Its key is made from all of it, and the card shows it with its secrets masked.
    pub content: &'a Value,
}

/// The run that holds the claim, and the goal its card belongs to.
struct Holder {
    task: TaskId,
    n: i32,
    goal: GoalId,
    agent: AgentId,
    conversation: Uuid,
}

/// Declares a run's outward act and asks Permissions about it in this transaction. `None` when the claim does not hold
/// the run. An act the record holds as done, started or unknown is answered from the record and asked of nobody. A new
/// act, or one that failed, waits on its own card ([`Begun::Wait`], nothing recorded) until the person approves it;
/// then the approval is spent with the write of `started` ([`Begun::Go`]), so an approval lets the act go out once. An
/// error rolls back both.
pub async fn outward_begin(
    tx: &Transaction<'_>,
    run: RunId,
    claim: Claim,
    act: OutwardAct<'_>,
) -> Result<Option<(String, Begun)>, StoreError> {
    let new = NewAct {
        kind: act.kind.as_str(),
        summary: act.summary,
        content: act.content,
    };
    let asked = async |tx: &Transaction<'_>, key: &str| ask(tx, run, claim, act, key).await;
    act_begin(tx, run, claim, new, asked).await
}

async fn ask(
    tx: &Transaction<'_>,
    run: RunId,
    claim: Claim,
    act: OutwardAct<'_>,
    key: &str,
) -> Result<Standing, StoreError> {
    // act_begin found the run under this claim and holds the lock, so its row is there.
    let row = tx.query_one(RUN, &[&run.0, &claim.0]).await?;
    let holder = Holder {
        task: TaskId(row.get(0)),
        n: row.get(1),
        goal: GoalId(row.get(2)),
        agent: AgentId::new(row.get::<_, String>(3)),
        conversation: row.get(4),
    };
    let card = Card::new(run.0, claim.0, holder.n, act.kind, key, act.content);
    let again = asked_again(tx, holder.task, key).await?;
    // The grant the person's approval wrote, like the card and its pointer, is a row of the goal's agent, which only
    // that agent's scope reads. The caller's scope comes back before the transaction goes on, on an error too.
    let decided = store::within(tx, &holder.agent, async || {
        decide(tx, &card, run, &holder, again).await
    });
    decided.await
}

async fn decide(
    tx: &Transaction<'_>,
    card: &Card,
    run: RunId,
    holder: &Holder,
    again: bool,
) -> Result<Standing, StoreError> {
    if let Some(floor) = card.spend(tx, holder.conversation).await? {
        return Ok(Standing::Go { floor });
    }
    if let Some(open) = tx.query_opt(OPEN, &[&card.once]).await? {
        return Ok(Standing::Wait {
            todo: TodoId(open.get(0)),
        });
    }
    let options = [APPROVE.to_owned(), REJECT.to_owned()];
    // What the act would send, masked, for the card's detail.
    let material = card.material();
    // A new attempt the person asked for while the earlier one's outcome was unknown is not a first attempt.
    let why = if again {
        format!("{} {}", outward::WHY, outward::MAY_BE_TWICE)
    } else {
        outward::WHY.to_owned()
    };
    let new = NewTodo {
        goal: Some(holder.goal),
        task: Some(holder.task),
        what: &card.what,
        why: &why,
        recommend: "",
        material: &material,
        once_key: Some(&card.once),
        options: &options,
        due: None,
        judgement: true,
        held: false,
        opened_by: OpenedBy::Agent,
    };
    let todo = todo_open(tx, &holder.agent, new)
        .await?
        .expect("under the lock no card of this act is open");
    todo_approval(tx, todo, &card.approval(run.0, holder.n)).await?;
    drive::point_card(tx, &holder.agent, todo).await?;
    Ok(Standing::Wait { todo })
}

/// The person's answer on an act's card, in the transaction that ends it: `approve` grants that act once under the
/// claim it was asked for, and `reject` cancels the run while it still holds that claim, whose cause the goal session
/// reads in its next digest. A late answer on the card of a claim that ended moves no later claim or run.
pub(super) async fn answered(
    tx: &Transaction<'_>,
    once_key: &str,
    made: SystemTime,
    answer: &str,
) -> Result<(), StoreError> {
    let Some((run, claim)) = outward::asked_under(once_key) else {
        return Ok(());
    };
    match answer {
        APPROVE => {
            let row = tx.query_one(CLOSED, &[&once_key, &made]).await?;
            let (what, digest, agent): (String, String, String) =
                (row.get(0), row.get(1), row.get(2));
            let agent = AgentId::new(agent);
            outward::approve(tx, &agent, row.get(3), once_key, &what, &digest).await
        }
        REJECT => run_refused(tx, RunId(run), Claim(claim), outward::REFUSED)
            .await
            .map(drop),
        _ => Ok(()),
    }
}
