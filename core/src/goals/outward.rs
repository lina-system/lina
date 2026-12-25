//! A run's outward act, asked of Permissions and recorded in one transaction (lina#572, lina#165). The act's card is
//! a to-do of its goal: Goals opens it, and the person's answer on it grants the act once or cancels the run.
//! Permissions says what the card asks, what it shows and whether an approval stands (crate::permissions::outward).

use std::time::SystemTime;

use serde_json::Value;
use uuid::Uuid;

use super::acts::{
    ActLookup, Begun, NewAct, Standing, Unknown, act_begin, act_begin_checked, asked_again,
    prior_receipts,
};
use super::todo::{revise_with_outgoing, store_approval};
use super::{
    Claim, Content, Decision, GoalId, NewTodo, OpenedBy, Origin, Reopened, Revision, RunId, TaskId,
    TodoId, decision_add, drive, exec_hit, lock, prepare, query_col, run_refused, todo_approval,
    todo_open, todo_reopen,
};
use crate::permissions::ask::grant;
use crate::permissions::ask::todo::{APPROVE, REJECT};
use crate::permissions::outward::{self, Card, Kind};
use crate::store::{self, AgentId, Store, StoreError, Transaction};

const RUN: &str = "SELECT t.task_id, t.n, g.goal_id, g.agent, g.conversation_id
    FROM goals.runs r JOIN goals.tasks t USING (task_id) JOIN goals.goals g USING (goal_id)
    WHERE r.run_id = $1 AND r.claim = $2 AND r.state = 'running'";
const OPEN: &str = "SELECT todo_id FROM goals.todos WHERE once_key = $1 AND state = 'open'";
const EVER_ASKED: &str = "SELECT EXISTS (SELECT FROM goals.todos WHERE once_key = $1)";
const CLOSED: &str = "SELECT w.what, w.approval #>> '{data,digest}', g.agent, g.conversation_id
    FROM goals.todos w JOIN goals.goals g USING (goal_id)
    WHERE w.once_key = $1 AND w.created_at = $2 AND w.state = 'done'";
const NEWEST: &str =
    "SELECT w.todo_id, w.state = 'open', w.what, w.why, w.material, w.options, w.approval,
        w.goal_id, g.agent, g.conversation_id
    FROM goals.todos w JOIN goals.goals g USING (goal_id)
    WHERE w.once_key = $1 ORDER BY w.state = 'open' DESC, w.created_at DESC LIMIT 1";

/// How many grounds of the work of run `$run` of goal `$goal` were withdrawn: those the run had read, and those the
/// goal's own session had read, which all its runs work from. The number only grows.
macro_rules! withdrawn {
    ($goal:literal, $run:literal) => {
        concat!(
            "(SELECT count(*) FROM goals.withdrawn_grounds n WHERE n.goal_id = ",
            $goal,
            " AND (n.run_id IS NULL OR n.run_id = ",
            $run,
            "))"
        )
    };
}
const WITHDRAWN: &str = concat!("SELECT ", withdrawn!("$1", "$2"));
/// How many withdrawn grounds the newest card of an act was written with.
const WITHDRAWN_ON_CARD: &str =
    "SELECT coalesce((approval #>> '{data,withdrawn}')::bigint, 0) FROM goals.todos
    WHERE once_key = $1 ORDER BY created_at DESC LIMIT 1";
/// The newest attempt of each act that started with fewer withdrawn grounds than there are now, and that is not on the
/// goal's record as such. A failed one is left out: it asks again, on a card that says so itself.
const WITHDRAWN_AFTER_START: &str = concat!(
    "SELECT t.goal_id, t.n, a.act_id, a.attempt, a.kind
    FROM (SELECT DISTINCT goal_id FROM goals.withdrawn_grounds) touched
    JOIN goals.tasks t USING (goal_id)
    JOIN goals.acts a USING (task_id)
    JOIN goals.act_attempts h ON h.act_id = a.act_id AND h.attempt = a.attempt
    WHERE a.floor AND h.withdrawn_at IS NULL AND a.state <> 'failed'
        AND ",
    withdrawn!("t.goal_id", "a.run_id"),
    " > h.withdrawn_before
    ORDER BY a.created_at, a.act_id"
);
const RECORD_WITHDRAWN: &str = "UPDATE goals.act_attempts SET withdrawn_at = now()
    WHERE act_id = $1 AND attempt = $2 AND withdrawn_at IS NULL";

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

impl Holder {
    async fn load(tx: &Transaction<'_>, run: RunId, claim: Claim) -> Result<Self, StoreError> {
        let row = tx.query_one(RUN, &[&run.0, &claim.0]).await?;
        Ok(Self {
            task: TaskId(row.get(0)),
            n: row.get(1),
            goal: GoalId(row.get(2)),
            agent: AgentId::new(row.get::<_, String>(3)),
            conversation: row.get(4),
        })
    }

    async fn question(
        &self,
        tx: &Transaction<'_>,
        once: &str,
        what: &str,
        why: &str,
        material: &str,
    ) -> Result<(), StoreError> {
        let question = NewTodo {
            goal: Some(self.goal),
            task: Some(self.task),
            what,
            why,
            recommend: "",
            material,
            once_key: Some(once),
            options: &[],
            due: None,
            judgement: true,
            held: false,
            opened_by: OpenedBy::Agent,
        };
        store::within(tx, &self.agent, async || {
            if let Some(todo) = todo_open(tx, &self.agent, question).await? {
                drive::point_card(tx, &self.agent, todo).await?;
            }
            Ok(())
        })
        .await
    }
}

/// An unsupported write has no act to approve. Ask for direction without creating a grant. What a web page tried to
/// send (`page`) is untrusted and has no end: under one claim it opens one card at most, answered or not, and that card
/// holds nothing a page can choose (lina#1206).
pub(crate) async fn blocked_send(
    tx: &Transaction<'_>,
    run: RunId,
    claim: Claim,
    host: &str,
    size: Option<u64>,
    page: bool,
) -> Result<(crate::nodes::outbound::Answer, &'static str), StoreError> {
    let holder = Holder::load(tx, run, claim).await?;
    let decision =
        crate::permissions::send::decide(tx, &holder.agent, run.0, host, size, page).await?;
    if prepare::only_prepares(tx, holder.goal).await? {
        return Ok(decision);
    }
    if page {
        let once = format!("blocked-page-send:{}:{}", run.0, claim.0);
        // The caller renewed the run under the goals lock, so no other page of it asks at the same time.
        let asked = store::within(tx, &holder.agent, async || {
            Ok(tx.query_one(EVER_ASKED, &[&once]).await?.get::<_, bool>(0))
        });
        if !asked.await? {
            let what = format!(
                "The browser of task {} tried to send to a site its work does not list, and it was blocked. How should it proceed?",
                holder.n
            );
            holder.question(tx, &once, &what, decision.1, "").await?;
        }
        return Ok(decision);
    }
    let once = format!("blocked-send:{}:{}:{host}", run.0, claim.0);
    let what = format!(
        "Task {} could not send to {host}. How should it proceed?",
        holder.n
    );
    let material = size.map(|n| format!("{n} bytes")).unwrap_or_default();
    holder
        .question(tx, &once, &what, decision.1, &material)
        .await?;
    Ok(decision)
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

/// Like [`outward_begin`], except that for a retry requested after an unknown outcome it runs `read` outside any
/// transaction first; a matching receipt cancels the retry without opening a card or spending a grant.
pub async fn outward_begin_checked(
    store: &Store,
    run: RunId,
    claim: Claim,
    act: OutwardAct<'_>,
    read: impl AsyncFn(&Unknown) -> ActLookup,
) -> Result<Option<(String, Begun)>, StoreError> {
    let new = NewAct {
        kind: act.kind.as_str(),
        summary: act.summary,
        content: act.content,
    };
    let asked = async |tx: &Transaction<'_>, key: &str| ask(tx, run, claim, act, key).await;
    act_begin_checked(store, run, claim, new, read, asked).await
}

async fn ask(
    tx: &Transaction<'_>,
    run: RunId,
    claim: Claim,
    act: OutwardAct<'_>,
    key: &str,
) -> Result<Standing, StoreError> {
    // act_begin found the run under this claim and holds the lock, so its row is there.
    let holder = Holder::load(tx, run, claim).await?;
    let card = Card::new(run.0, claim.0, holder.n, act.kind, key, act.content);
    if prepare::only_prepares(tx, holder.goal).await? {
        store::within(tx, &holder.agent, async || {
            crate::permissions::decision::refused(
                tx,
                &holder.agent,
                holder.conversation,
                &card.what,
                prepare::REFUSED,
            )
            .await
        })
        .await?;
        return Ok(Standing::Refused(prepare::REFUSED));
    }
    let again = asked_again(tx, holder.task, key).await?;
    let receipts = prior_receipts(tx, holder.task, key).await?;
    let checkout = matches!(act.kind.as_str(), "order_place" | "payment");
    let amount = if checkout {
        let blocked = async |why: &'static str| {
            let once = format!("blocked-checkout:{}:{}", run.0, claim.0);
            let what = format!(
                "Task {} could not check out. How should it proceed?",
                holder.n
            );
            crate::permissions::decision::refused(
                tx,
                &holder.agent,
                holder.conversation,
                &what,
                why,
            )
            .await?;
            holder
                .question(tx, &once, &what, why, &card.material())
                .await?;
            Ok(Standing::Refused(why))
        };
        let terms = act
            .content
            .get("body")
            .filter(|_| act.content.get("request_sha256").is_some())
            .unwrap_or(act.content);
        let Some(amount) = terms["amount_micros"].as_i64().filter(|n| *n >= 0) else {
            return blocked("The checkout needs a price in millionths.").await;
        };
        if !super::spend::checkout_fits(tx, holder.goal, &holder.agent, amount).await? {
            return blocked("The checkout exceeds the remaining spending limit.").await;
        }
        if let Some(deadline) = terms.get("valid_until") {
            let Some(until) = deadline.as_i64() else {
                return blocked("The offer deadline is invalid.").await;
            };
            if !tx
                .query_one(
                    "SELECT extract(epoch FROM clock_timestamp()) < $1::bigint",
                    &[&until],
                )
                .await?
                .get::<_, bool>(0)
            {
                return blocked("The offer expired.").await;
            }
        }
        Some(amount)
    } else {
        None
    };
    // The grant the person's approval wrote, like the card and its pointer, is a row of the goal's agent, which only
    // that agent's scope reads. The caller's scope comes back before the transaction goes on, on an error too.
    let decided = store::within(tx, &holder.agent, async || {
        decide(tx, &card, run, &holder, again, &receipts).await
    });
    let standing = decided.await?;
    if let Some(price) = amount
        && matches!(standing, Standing::Go { .. })
    {
        super::spend::reserve_checkout(tx, holder.goal, run, key, price).await?;
    }
    Ok(standing)
}

/// Gives the act's newest card back to the person when something its work had read was withdrawn since the card was
/// written: an approval given on it is revoked, and the card says so and is open. `None` when nothing was withdrawn, or
/// when no approval of the card is left to hold. Runs under the goals lock.
pub(super) async fn hold(
    tx: &Transaction<'_>,
    once_key: &str,
) -> Result<Option<TodoId>, StoreError> {
    let Some((run, _)) = outward::asked_under(once_key) else {
        return Ok(None);
    };
    let Some(row) = tx.query_opt(NEWEST, &[&once_key]).await? else {
        return Ok(None);
    };
    let (todo, open) = (TodoId(row.get(0)), row.get::<_, bool>(1));
    let (approval, goal): (Value, Uuid) = (row.get(6), row.get(7));
    let (agent, conversation) = (AgentId::new(row.get::<_, String>(8)), row.get::<_, Uuid>(9));
    let count: i64 = query_col(tx, WITHDRAWN, &[&goal, &run]).await?;
    if count <= outward::withdrawn_on(&approval) {
        return Ok(None);
    }
    store::within(tx, &agent, async || {
        if !open {
            if !grant::unspent(tx, conversation, once_key).await? {
                return Ok(None);
            }
            assert_eq!(
                todo_reopen(tx, todo).await?,
                Reopened::Open,
                "under the lock the newest card of an act reopens while its approval is unspent"
            );
        }
        let mut why: String = row.get(3);
        if !why.contains(outward::WITHDRAWN) {
            why = format!("{why} {}", outward::WITHDRAWN);
        }
        let options: Vec<String> = row.get(5);
        let revision = Revision {
            what: row.get(2),
            why: &why,
            recommend: "",
            material: row.get(4),
            options: &options,
        };
        // A card that comes back is told of again. The person is looking at an open one: they just answered it.
        revise_with_outgoing(tx, todo, revision, !open, false).await?;
        store_approval(tx, todo, &outward::with_withdrawn(approval, count)).await?;
        Ok(Some(todo))
    })
    .await
}

/// How many grounds were withdrawn when the approval that starts this act was given, for the attempt to keep. The card
/// holds the number `hold` just compared, in this transaction; one read now could count a later withdrawal as known.
pub(super) async fn withdrawn_before(
    tx: &Transaction<'_>,
    run: RunId,
    claim: Claim,
    key: &str,
) -> Result<i64, StoreError> {
    let once = outward::once_key(run.0, claim.0, key);
    let on_card = tx.query_opt(WITHDRAWN_ON_CARD, &[&once]).await?;
    Ok(on_card.map_or(0, |row| row.get(0)))
}

/// Records on its goal each act that had already started when a ground of its work was withdrawn: the act is neither
/// taken back nor done again. Once for each attempt, and it names no source.
pub async fn outward_withdrawn(store: &Store) {
    let recorded = store.shared(async |tx| {
        if tx.query(WITHDRAWN_AFTER_START, &[]).await?.is_empty() {
            return Ok(());
        }
        lock(tx).await?;
        for row in tx.query(WITHDRAWN_AFTER_START, &[]).await? {
            let (act, attempt): (Uuid, i32) = (row.get(2), row.get(3));
            if !exec_hit(tx, RECORD_WITHDRAWN, &[&act, &attempt]).await? {
                continue;
            }
            let (n, kind): (i32, &str) = (row.get(1), row.get(4));
            let sentence = format!(
                "Something this work had read was withdrawn after task {n} had started an act ({kind}). \
                 The act is not taken back and not done again."
            );
            let decision = Decision {
                content: Content::Sentence(&sentence),
                origin: Origin::Default,
                tier: None,
                todo: None,
                message: None,
                why: None,
                turn: None,
            };
            decision_add(tx, GoalId(row.get(0)), decision).await?;
        }
        Ok(())
    });
    drive::or_report(recorded.await);
}

async fn decide(
    tx: &Transaction<'_>,
    card: &Card,
    run: RunId,
    holder: &Holder,
    again: bool,
    receipts: &[super::acts::PriorReceipt],
) -> Result<Standing, StoreError> {
    // An open card is left as the person sees it: its approve finds out what was withdrawn since (todo_answer), so
    // nobody approves words that changed under their hand.
    if let Some(open) = tx.query_opt(OPEN, &[&card.once]).await? {
        return Ok(Standing::Wait {
            todo: TodoId(open.get(0)),
        });
    }
    if let Some(todo) = hold(tx, &card.once).await? {
        return Ok(Standing::Wait { todo });
    }
    if let Some(floor) = card.spend(tx, &holder.agent, holder.conversation).await? {
        return Ok(Standing::Go { floor });
    }
    let options = [APPROVE.to_owned(), REJECT.to_owned()];
    // What the act would send, masked, for the card's detail.
    let mut material = card.material();
    if !receipts.is_empty() {
        if !material.is_empty() {
            material.push_str("\n\n");
        }
        material.push_str(
            "Previous receipts on this task (context only; not proof or approval for this action):",
        );
        for receipt in receipts {
            material.push('\n');
            material.push_str(&receipt.line());
        }
    }
    // A new attempt the person asked for while the earlier one's outcome was unknown is not a first attempt.
    let mut why = if again {
        format!("{} {}", outward::WHY, outward::MAY_BE_TWICE)
    } else {
        outward::WHY.to_owned()
    };
    let withdrawn: i64 = query_col(tx, WITHDRAWN, &[&holder.goal.0, &run.0]).await?;
    if withdrawn > 0 {
        why = format!("{why} {}", outward::WITHDRAWN);
    }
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
    let mut approval = card.approval(run.0, holder.n);
    if withdrawn > 0 {
        approval = outward::with_withdrawn(approval, withdrawn);
    }
    if let Some(decision) = crate::permissions::decision::applicable(
        tx,
        &holder.agent,
        Some(holder.conversation),
        card.kind.as_str(),
    )
    .await?
    {
        approval["decision"] = decision;
    }
    todo_approval(tx, todo, card.kind.code(), &approval).await?;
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
