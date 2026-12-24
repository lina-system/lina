use serde_json::{Value, json};
use uuid::Uuid;

use super::manifest::{amount, is_id};
use super::{Call, Quote, Room};
use crate::events;
use crate::goals::{self, GoalId, NewTodo, OpenedBy, TodoId};
use crate::permissions::ask::todo::{APPROVE, REJECT};
use crate::store::{AgentId, StoreError, Transaction};

pub const DEFAULT_BUDGET: i64 = 50_000_000;

#[derive(Clone, Copy, serde::Deserialize, serde::Serialize)]
#[serde(deny_unknown_fields)]
pub struct Caps {
    pub day: i64,
    pub month: i64,
    pub margin_percent: i32,
}

impl Caps {
    /// The largest whole number a JSON client reads exactly.
    pub(crate) const MOST_AMOUNT: i64 = 9_007_199_254_740_991;

    /// The limits in force under a settings object. An unreadable entry is an error, never the defaults: those could
    /// be higher than what the person set.
    pub(crate) fn from_settings(settings: &Value) -> Result<Self, StoreError> {
        settings.get("spending").map_or_else(
            || Ok(Self::default()),
            |saved| {
                serde_json::from_value(saved.clone())
                    .map_err(|e| StoreError::InvalidSpending(e.to_string()))
            },
        )
    }

    fn can_be_saved(&self) -> bool {
        let amounts = 0..=Self::MOST_AMOUNT;
        amounts.contains(&self.day) && amounts.contains(&self.month) && self.margin_percent >= 0
    }
}

impl Default for Caps {
    fn default() -> Self {
        Self {
            day: 120_000_000,
            month: 600_000_000,
            margin_percent: 50,
        }
    }
}

fn default_budget() -> i64 {
    DEFAULT_BUDGET
}

#[derive(serde::Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum Proposal {
    Goal {
        #[serde(default = "default_budget")]
        budget: i64,
        estimate: i64,
    },
    Standing {
        service: String,
        monthly: i64,
    },
    Caps(Caps),
}

pub(super) async fn pending(
    tx: &Transaction<'_>,
    goal: GoalId,
) -> Result<Option<TodoId>, StoreError> {
    Ok(tx
        .query_opt(
            "SELECT todo_id FROM goals.spend_cards WHERE goal_id = $1 AND approved IS NULL ORDER BY (kind = 'review') DESC LIMIT 1",
            &[&goal.0],
        )
        .await?
        .map(|r| TodoId(r.get(0))))
}

pub(super) async fn idle(tx: &Transaction<'_>, goal: GoalId) -> Result<bool, StoreError> {
    Ok(tx
        .query_opt(
            "SELECT FROM goals.goals WHERE goal_id = $1 AND state = 'open'
        AND NOT EXISTS (SELECT FROM goals.paid_calls WHERE goal_id = $1 AND left(service, 11) <> 'core.judge.' AND actual IS NULL AND stopped_at IS NULL)",
            &[&goal.0],
        )
        .await?
        .is_some())
}

/// A paid kit proposes the budget in the transaction that opens the goal. Only a card can grant it.
pub async fn propose(
    tx: &Transaction<'_>,
    goal: GoalId,
    proposal: Proposal,
) -> Result<Option<TodoId>, StoreError> {
    tx.execute(events::LOCK, &[]).await?;
    if let Some(todo) = pending(tx, goal).await? {
        return Ok(Some(todo));
    }
    if !idle(tx, goal).await? {
        return Ok(None);
    }
    let (kind, service, value, caps, text) = match proposal {
        Proposal::Goal { budget, estimate } if budget > 0 && estimate >= 0 => {
            if tx.query_opt("SELECT FROM goals.spend_cards WHERE goal_id = $1 AND kind = 'budget' AND approved", &[&goal.0]).await?.is_some() { return Ok(None); }
            (
                "budget",
                None,
                budget,
                None,
                format!(
                    "Goal budget {}. Estimated cost {}.",
                    amount(budget),
                    amount(estimate)
                ),
            )
        }
        Proposal::Standing {
            ref service,
            monthly,
        } if is_id(service) && monthly >= 0 => (
            "standing",
            Some(service),
            monthly,
            None,
            format!(
                "Allow {} per month for metered calls to {service}.",
                amount(monthly)
            ),
        ),
        Proposal::Caps(c) if c.can_be_saved() => (
            "caps",
            None,
            0,
            Some(c),
            format!(
                "Set spending limits for all goals to {} per day and {} per month. Pause at more than {}% over the estimate.",
                amount(c.day),
                amount(c.month),
                c.margin_percent
            ),
        ),
        _ => return Ok(None),
    };
    let todo = open(tx, goal, &text, Card::Request, None).await?;
    tx.execute("INSERT INTO goals.spend_cards (todo_id, goal_id, kind, service, amount, day_cap, month_cap, margin) VALUES ($1,$2,$3,$4,$5,$6,$7,$8)",
        &[&todo.0, &goal.0, &kind, &service, &value, &caps.map(|c|c.day), &caps.map(|c|c.month), &caps.map(|c|c.margin_percent)]).await?;
    Ok(Some(todo))
}

enum Card {
    Request,
    Unpriced,
    Review,
}

async fn open(
    tx: &Transaction<'_>,
    goal: GoalId,
    text: &str,
    card: Card,
    revise: Option<TodoId>,
) -> Result<TodoId, StoreError> {
    let mut options = vec![REJECT.to_owned()];
    if !matches!(card, Card::Unpriced) {
        options.push(APPROVE.to_owned());
    }
    let todo = if let Some(todo) = revise {
        goals::todo_revise(
            tx,
            todo,
            goals::Revision {
                what: text,
                why: "",
                recommend: "",
                material: "",
                options: &options,
            },
        )
        .await?;
        todo
    } else {
        let agent = tx
            .query_one(
                "SELECT agent FROM goals.goals WHERE goal_id = $1",
                &[&goal.0],
            )
            .await?
            .get::<_, String>(0);
        let group = if matches!(card, Card::Review) {
            "review"
        } else {
            "request"
        };
        goals::todo_open(
            tx,
            &AgentId::new(agent),
            NewTodo {
                goal: Some(goal),
                task: None,
                what: text,
                why: "",
                recommend: "",
                material: "",
                once_key: Some(&format!("spend:{group}:{}", goal.0)),
                options: &options,
                due: None,
                judgement: true,
                held: false,
                opened_by: OpenedBy::Agent,
            },
        )
        .await?
        .expect("the goal has no pending spending card under the event lock")
    };
    goals::todo_approval(tx, todo, &json!({"target":text})).await?;
    Ok(todo)
}

pub(super) async fn ask(
    tx: &Transaction<'_>,
    call: &Call<'_>,
    quote: &Quote,
    left: &Room,
    revise: Option<TodoId>,
) -> Result<TodoId, StoreError> {
    let (kind, price, raise) = match quote.estimate {
        None => ("quote", "Price unknown. Waiting for a quote".to_owned(), 0),
        Some(n) => (
            "call",
            format!("{} for this call", amount(n)),
            (n - left.goal.max(0)).max(0),
        ),
    };
    let action = match quote.kind {
        super::Kind::Purchase => "Purchase",
        super::Kind::Subscription => "Subscription",
        super::Kind::Metered => "Metered call",
    };
    let text = format!(
        "{action} to {} for {} ({} units). {price}. Left for this goal {}, today {}, this month {}. Add {} to this goal only.",
        quote.service,
        quote.tool,
        call.units,
        amount(left.goal),
        amount(left.day),
        amount(left.month),
        amount(raise)
    );
    let card = if quote.estimate.is_some() {
        Card::Request
    } else {
        Card::Unpriced
    };
    let todo = open(tx, call.goal, &text, card, revise).await?;
    tx.execute("INSERT INTO goals.spend_cards (todo_id,goal_id,kind,call_id,request,amount) VALUES ($1,$2,$3,$4,$5,$6)
        ON CONFLICT (todo_id) DO UPDATE SET kind = excluded.kind, request = excluded.request, amount = excluded.amount",
        &[&todo.0, &call.goal.0, &kind, &call.id, &call.digest(quote), &raise]).await?;
    Ok(todo)
}

pub(super) async fn review(
    tx: &Transaction<'_>,
    goal: GoalId,
    id: Uuid,
    text: &str,
) -> Result<TodoId, StoreError> {
    goals::goal_stop(tx, goal, text).await?;
    let prior = tx.query_opt("SELECT todo_id FROM goals.spend_cards WHERE goal_id=$1 AND kind='review' AND approved IS NULL", &[&goal.0]).await?.map(|r| TodoId(r.get(0)));
    let todo = open(tx, goal, text, Card::Review, prior).await?;
    if prior.is_some() {
        return Ok(todo);
    }
    tx.execute(
        "INSERT INTO goals.spend_cards (todo_id,goal_id,kind,call_id) VALUES ($1,$2,'review',$3)",
        &[&todo.0, &goal.0, &id],
    )
    .await?;
    Ok(todo)
}

pub(crate) async fn is_card(tx: &Transaction<'_>, todo: TodoId) -> Result<bool, StoreError> {
    Ok(tx
        .query_opt(
            "SELECT FROM goals.spend_cards WHERE todo_id = $1",
            &[&todo.0],
        )
        .await?
        .is_some())
}

/// `by` is the owner device that answered. Approved caps become the settings' spending limits, attributed to it. When
/// the settings refuse them, their faults come back and the caller rolls the answer back.
pub(crate) async fn answered(
    tx: &Transaction<'_>,
    todo: TodoId,
    by: &Value,
) -> Result<Result<(), Vec<(String, String)>>, StoreError> {
    let row = tx.query_one("UPDATE goals.spend_cards c SET approved = t.answer = 'approve', answered_at = clock_timestamp()
        FROM goals.todos t WHERE c.todo_id = $1 AND t.todo_id = c.todo_id AND c.approved IS NULL
        AND t.ended_by = 'person' AND t.answer IN ('approve','reject') RETURNING c.goal_id, c.kind, c.approved, c.day_cap, c.month_cap, c.margin", &[&todo.0]).await?;
    if !row.get::<_, bool>(2) {
        return Ok(Ok(()));
    }
    match row.get(1) {
        "review" => {
            goals::goal_resume(tx, GoalId(row.get(0))).await?;
        }
        "caps" => {
            let caps = Caps {
                day: row.get(3),
                month: row.get(4),
                margin_percent: row.get(5),
            };
            return crate::settings::write_spending(tx, &caps, by).await;
        }
        _ => {}
    }
    Ok(Ok(()))
}
