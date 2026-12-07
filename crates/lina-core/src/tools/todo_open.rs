//! todo_open: a to-do on the person, kept by this agent and recorded only with its reason, and with a recommendation
//! when the agent has ground for one. In a goal's conversation it names the goal, and the task when one is given. Its
//! card goes to the person's chat either way, in the same commit, and streams with the turn when the turn is in that
//! chat. From the person's conversation the call names a goal this agent keeps that is not done, and the to-do is that
//! goal's. An agent that already keeps an open to-do with the same choices opens nothing until the call says which it is:
//! `same_as` that to-do, or `different`. The same decision is one card for a goal and its agent: a goal's call makes a
//! to-do of no goal the goal's, on its task, and a judgement call makes it a judgement. Named from another goal or
//! task, it is a row of its own whose answer ends both. A question the agent keeps open, or ended with no answer of the
//! person's, is asked again in place, on its own card. A new judgement of a goal turn that holds no message of the
//! person, was told none with goal_tell and is not due today is held while its goal has other work: it writes no card,
//! and the driver shows it at a set time, or sooner when the goal has none (crate::drive).

use chrono::NaiveDate;
use serde::Deserialize;
use serde_json::{Value, json};
use uuid::Uuid;

use super::{Entry, Needs, Sharing, Step, Tools};
use crate::drive;
use crate::goal;
use crate::point::{self, Pointer, PointerKind};
use crate::store::{self, AgentId, Store, StoreError, Transaction};
use crate::talk::{self, Kind};
use crate::work::{self, GoalId, Held, NewTodo, OpenedBy, Same, TodoId};

/// Every result is a to-do id, the to-dos held, or one short refusal.
const BUDGET: usize = 1_000;

/// Whether a judgement of turn $1, due on $2, may be held until a set time: the turn holds no message of the person,
/// none was told to it with goal_tell (such a message stays on its own turn and names this one in `told`, as
/// crate::goal marks it), and the due date is not today or past in the person's zone $3. A told message is of the
/// agent $4.
const MAY_HOLD: &str = "SELECT ($2::text::date IS NULL OR $2::text::date > (now() AT TIME ZONE $3)::date)
    AND NOT EXISTS (SELECT FROM memory.messages WHERE turn_id = $1 AND role = 'user' AND speaker = 'owner')
    AND NOT EXISTS (SELECT FROM memory.messages
        WHERE agent_id = $4 AND native ->> 'told' = $1::text AND role = 'user' AND speaker = 'owner')";

#[derive(Deserialize)]
struct Arguments {
    what: String,
    #[serde(default)]
    why: String,
    recommend: Option<String>,
    #[serde(default)]
    options: Vec<String>,
    due: Option<String>,
    #[serde(default)]
    material: String,
    task: Option<i32>,
    #[serde(default)]
    judgement: bool,
    same_as: Option<String>,
    #[serde(default)]
    different: bool,
    #[serde(default)]
    own: bool,
    goal: Option<String>,
}

pub fn register(tools: &mut Tools, needs: &Needs) {
    let (store, agent, conversation, frames) = (
        needs.services.store.clone(),
        needs.agent.clone(),
        needs.conversation,
        needs.frames.clone(),
    );
    let mut parameters = json!({
        "type": "object",
        "properties": {
            "what": {"type": "string", "description": "What the person must do or decide, as one short line"},
            "why": {"type": "string", "description": "Why it is needed: what waits on it"},
            "recommend": {"type": "string", "description": "One of the options when options are given, when there is real ground for it. Leave it out otherwise."},
            "options": {"type": "array", "items": {"type": "string"}, "description": "The answers you offer, for a decision; leave out for a plain to-do"},
            "due": {"type": "string", "description": "The date it is due, YYYY-MM-DD"},
            "material": {"type": "string", "description": "What the person needs at hand to answer: the facts, links, drafts"},
            "judgement": {"type": "boolean", "description": "True for a decision on the person's ground: money, people outside, anything that cannot be undone, what a thing is"},
            "same_as": {"type": "string", "description": "The id of an open to-do you already keep that is this same decision, when the call told you of it"},
            "different": {"type": "boolean", "description": "True when you already keep an open to-do with these choices and this one is another decision"}
        },
        "required": ["what"]
    });
    let with_person = needs.kind != Kind::Goal;
    let goal_turn = (!with_person).then_some(needs.turn.id);
    if needs.kind == Kind::Goal {
        parameters["properties"]["task"] = json!({"type": "integer", "description": "The number of the task that waits on it; it does not start until the to-do is done"});
    } else {
        parameters["properties"]["goal"] = json!({"type": "string", "description": "The id of a goal you keep that is not done, when this to-do is that goal's"});
        parameters["properties"]["own"] = json!({"type": "boolean", "description": "True when the person asked for this on their list"});
    }
    tools.register(
        "todo_open",
        Entry {
            description: "Put a to-do on the person: a decision, an answer or an action only they can give. It is the \
                only way to ask the person something that outlives this turn. Always give the reason. Give \
                your recommendation when you have real ground for one, and leave `recommend` out when you do not. A decision you \
                already keep open with the same choices is not opened again until you say which it is. The same what \
                as a to-do you keep open, or closed with no answer from the person, changes that to-do in place. Tell \
                the person the recommendation as your own, with its reason, or not at all, never \
                as something this tool asked for. A decision a goal of yours needs is asked here, \
                on that goal, as one card the goal session sees, never with clarify; from your \
                conversation, name the goal with `goal`. When the person asked for this on their list, set own true and \
                leave out the reason, the choices, the recommendation and judgement; a due day they said as tomorrow \
                is taken from the day line of the prompt."
                .to_owned(),
            parameters,
            step: Step::TodoList,
            preview: Box::new(|args| args["what"].as_str().unwrap_or_default().to_owned()),
            sharing: Box::new(|_| Sharing {
                paths: Vec::new(),
                writes: true,
            }),
            budget: Some(BUDGET),
            ask: Box::new(|_| None),
            body: Box::new(move |args, _, _, _| {
                let (store, agent, frames) = (store.clone(), agent.clone(), frames.clone());
                Box::pin(async move {
                    let arguments = match serde_json::from_value::<Arguments>(args) {
                        Ok(arguments) => arguments,
                        Err(error) => return json!({"error": format!("todo_open arguments: {error}")}),
                    };
                    let due = match checked(&arguments, with_person) {
                        Ok(due) => due,
                        Err(refusal) => return json!({"error": refusal}),
                    };
                    let held = match goal_turn {
                        Some(id) if arguments.judgement => may_hold(&store, &agent, id, due).await,
                        _ => Ok(false),
                    };
                    let held = match held {
                        Ok(held) => held,
                        Err(error) => return json!({"error": store::stored(error)}),
                    };
                    let opened = store
                        .scoped(&agent, async |transaction| {
                            if arguments.own {
                                return open_own(transaction, &agent, conversation, &arguments, due)
                                    .await;
                            }
                            open(transaction, &agent, conversation, &arguments, due, held).await
                        })
                        .await;
                    let (result, streamed) = match opened {
                        Ok(opened) => opened,
                        Err(error) => return json!({"error": store::stored(error)}),
                    };
                    if let Some((card, pointer)) = streamed {
                        talk::pointed(&frames, card, pointer, "", None);
                    }
                    result
                })
            }),
        },
    );
}

/// The due date, or the refusal of arguments the record would not take.
fn checked(arguments: &Arguments, with_person: bool) -> Result<Option<NaiveDate>, String> {
    if arguments.own && !with_person {
        return Err("own is taken only in a conversation with the person".to_owned());
    }
    if arguments.what.trim().is_empty() || (!arguments.own && arguments.why.trim().is_empty()) {
        return Err("a to-do needs what and why: it is recorded only with its reason".to_owned());
    }
    if arguments.own {
        if own_refused(arguments) {
            return Err(
                "a to-do on the person's list takes no choices, recommendation, judgement or task"
                    .to_owned(),
            );
        }
    } else if let Some(recommend) = &arguments.recommend
        && (recommend.trim().is_empty()
            || !arguments.options.is_empty() && !arguments.options.contains(recommend))
    {
        return Err("recommend must be one of the options, or be left out".to_owned());
    }
    arguments
        .due
        .as_deref()
        .map(|due| {
            due.parse::<NaiveDate>()
                .map_err(|_| format!("due '{due}' is not a date of the form YYYY-MM-DD"))
        })
        .transpose()
}

async fn may_hold(
    store: &Store,
    agent: &AgentId,
    turn: Uuid,
    due: Option<NaiveDate>,
) -> Result<bool, StoreError> {
    let zone = drive::person_zone(store).await?;
    store
        .scoped(agent, async |transaction| {
            let due = due.map(|due| due.to_string());
            Ok(transaction
                .query_one(MAY_HOLD, &[&turn, &due, &zone, &agent.as_str()])
                .await?
                .get(0))
        })
        .await
}

/// The result, and the card with its pointer when the turn streams it. A held to-do has no card.
async fn open(
    transaction: &Transaction<'_>,
    agent: &AgentId,
    conversation: Uuid,
    arguments: &Arguments,
    due: Option<NaiveDate>,
    held: bool,
) -> Result<(Value, Option<(String, Pointer)>), StoreError> {
    let Some(chat) = goal::chat(transaction, agent).await? else {
        return Ok((json!({"error": goal::UNSERVED}), None));
    };
    let conversation_goal = goal::of_conversation(transaction, conversation).await?;
    let goal = match &conversation_goal {
        Some(goal) => Some(goal.id),
        None => match arguments.goal.as_deref() {
            Some(raw) => match named(transaction, agent, raw).await? {
                Ok(goal) => Some(goal),
                Err(refusal) => return Ok((json!({"error": refusal}), None)),
            },
            None => None,
        },
    };
    let task = match (&conversation_goal, arguments.task) {
        (Some(goal), Some(n)) => match goal::task(transaction, goal.id, n).await? {
            Some(task) => Some(task),
            None => return Ok((json!({"error": format!("the goal has no task {n}")}), None)),
        },
        _ => None,
    };
    // A judgement waits only while the goal has other work once this to-do parks its task.
    let held = match goal {
        Some(goal) if held => work::goal_busy(transaction, goal, task).await?,
        _ => false,
    };
    let same_as = match arguments
        .same_as
        .as_deref()
        .map(Uuid::parse_str)
        .transpose()
    {
        Ok(same_as) => same_as.map(TodoId),
        Err(_) => return Ok((json!({"error": "same_as is not a to-do id"}), None)),
    };
    let new = NewTodo {
        goal,
        task,
        what: &arguments.what,
        why: &arguments.why,
        recommend: arguments.recommend.as_deref().unwrap_or_default(),
        material: &arguments.material,
        once_key: None,
        options: &arguments.options,
        due,
        judgement: arguments.judgement,
        held,
        opened_by: OpenedBy::Agent,
    };
    let todo = match same_as {
        Some(same_as) => match work::todo_same(transaction, agent, same_as, new).await? {
            Same::Merged(todo) => {
                return reused(transaction, chat, conversation, todo, held).await;
            }
            Same::Opened(todo) => todo,
            Same::NotHeld => {
                let refusal = "same_as is not an open to-do you keep with these choices";
                return Ok((json!({"error": refusal}), None));
            }
        },
        None => {
            if !arguments.different {
                let held = work::todo_held(transaction, agent, &arguments.options).await?;
                if !held.is_empty() {
                    return Ok((held_refusal(&held), None));
                }
            }
            if !arguments.different
                && let Some(todo) = work::todo_ask_again(transaction, agent, new).await?
            {
                return reused(transaction, chat, conversation, todo, held).await;
            }
            work::todo_open(transaction, agent, new)
                .await?
                .expect("a to-do with no once key always opens")
        }
    };
    if held {
        let shown = "at the next set time, or sooner when the goal has no other work";
        let result = json!({"todo": todo.0, "shown": shown});
        return Ok((result, None));
    }
    result_with_card(transaction, chat, conversation, todo).await
}

/// The result of a call that made no row. One that does not hold shows a held to-do at once, with its card.
async fn reused(
    transaction: &Transaction<'_>,
    chat: Uuid,
    conversation: Uuid,
    todo: TodoId,
    held: bool,
) -> Result<(Value, Option<(String, Pointer)>), StoreError> {
    if !held && work::todo_release(transaction, todo).await? {
        return result_with_card(transaction, chat, conversation, todo).await;
    }
    Ok((json!({"todo": todo.0}), None))
}

fn own_refused(arguments: &Arguments) -> bool {
    arguments
        .recommend
        .as_deref()
        .is_some_and(|text| !text.trim().is_empty())
        || !arguments.options.is_empty()
        || arguments.judgement
        || arguments.same_as.is_some()
        || arguments.different
        || arguments.task.is_some()
        || arguments.goal.is_some()
}

async fn open_own(
    transaction: &Transaction<'_>,
    agent: &AgentId,
    conversation: Uuid,
    arguments: &Arguments,
    due: Option<NaiveDate>,
) -> Result<(Value, Option<(String, Pointer)>), StoreError> {
    let Some(chat) = goal::chat(transaction, agent).await? else {
        return Ok((json!({"error": goal::UNSERVED}), None));
    };
    let options: &[String] = &[];
    let todo = work::todo_open(
        transaction,
        agent,
        NewTodo {
            goal: None,
            task: None,
            what: &arguments.what,
            why: &arguments.why,
            recommend: "",
            material: &arguments.material,
            once_key: None,
            options,
            due,
            judgement: false,
            held: false,
            opened_by: OpenedBy::Person,
        },
    )
    .await?
    .expect("a to-do with no once key always opens");
    result_with_card(transaction, chat, conversation, todo).await
}

async fn result_with_card(
    transaction: &Transaction<'_>,
    chat: Uuid,
    conversation: Uuid,
    todo: TodoId,
) -> Result<(Value, Option<(String, Pointer)>), StoreError> {
    let card = point::card(transaction, chat, todo.0).await?;
    // Only a card in the turn's own conversation is the turn's to stream.
    let streamed = card.filter(|_| chat == conversation).map(|card| {
        let pointer = Pointer {
            kind: PointerKind::Item,
            id: todo.0.to_string(),
        };
        (card, pointer)
    });
    Ok((json!({"todo": todo.0}), streamed))
}

const KEPT: &str = "SELECT state FROM work.goals WHERE goal_id = $1 AND agent = $2";

/// A goal this agent keeps that is not done, or why a call from the person's conversation is refused. A goal's own
/// conversation never asks: there the goal is the conversation's.
async fn named(
    transaction: &Transaction<'_>,
    agent: &AgentId,
    raw: &str,
) -> Result<Result<GoalId, &'static str>, StoreError> {
    let Ok(id) = Uuid::parse_str(raw.trim()) else {
        return Ok(Err("goal is not a goal id"));
    };
    let Some(row) = transaction.query_opt(KEPT, &[&id, &agent.as_str()]).await? else {
        return Ok(Err("no goal of yours has that id"));
    };
    if row.get::<_, String>(0) == "done" {
        return Ok(Err("that goal is done"));
    }
    Ok(Ok(GoalId(id)))
}

/// The to-dos the agent keeps with these choices, and what to say next.
fn held_refusal(held: &[Held]) -> Value {
    let held: Vec<Value> = held
        .iter()
        .map(|held| {
            let place = match (&held.goal, held.task) {
                (None, _) => "your conversation".to_owned(),
                (Some((goal, title)), None) => format!("goal \"{title}\" ({})", goal.0),
                (Some((goal, title)), Some(n)) => {
                    format!("goal \"{title}\" ({}), task {n}", goal.0)
                }
            };
            json!({"todo": held.todo.0, "what": held.what, "where": place})
        })
        .collect();
    json!({
        "held": held,
        "error": "No to-do opened: you already keep an open to-do with these choices. Call again with same_as set to its id if it is the same decision, or with different: true if it is not."
    })
}
