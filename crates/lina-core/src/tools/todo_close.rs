//! todo_close: ends an open to-do this agent keeps, as the agent's, saying where the answer came from. Only on the
//! person's message of this turn are their words its answer; on something they said earlier, or on evidence, it has no
//! answer and the agent's line is its note. A judgement is on the person's ground, so only their words of this turn end
//! it.

use serde_json::json;
use uuid::Uuid;

use super::{Entry, Needs, Sharing, Step, Tools};
use crate::store;
use crate::talk;
use crate::work::{self, EndedBy, Source, TodoId};

/// A result is a to-do id, with its stored answer when it had ended, or one short refusal.
const BUDGET: usize = 1_000;

/// Whether the to-do is kept by the agent, and whether it is an open judgement.
const KEEPER: &str =
    "SELECT judgement AND state = 'open' FROM work.todos WHERE todo_id = $1 AND keeper = $2";

const ENDED: &str = "SELECT answer, ended_by FROM work.todos
    WHERE todo_id = $1 AND keeper = $2 AND state = 'done'";

const NOT_KEPT: &str = "no open to-do you keep has that id";

/// The person's latest message in the turn, its opening one or its last steer: the one goal_tell points at a goal.
const WORD: &str = "SELECT message_id, content FROM memory.messages
    WHERE turn_id = $1 AND role = 'user' AND speaker = 'owner'
    ORDER BY message_id DESC LIMIT 1";

const NO_SOURCE: &str = "todo_close needs a source: this_turn, earlier or evidence";

const NO_WORD: &str = "this turn holds no message of the person's: say earlier or evidence";

const JUDGEMENT: &str = "a judgement is the person's to answer: close it only with this_turn, on their words of this \
    turn; your reading of earlier talk or of evidence is not their answer";

pub fn register(tools: &mut Tools, needs: &Needs) {
    let (store, agent, id) = (
        needs.services.store.clone(),
        needs.agent.clone(),
        needs.turn.id,
    );
    tools.register(
        "todo_close",
        Entry {
            description: "End an open to-do you keep, with one line of what was decided or done, and where that came \
                from: this_turn when the person's message of this turn answers this to-do, earlier when they said or \
                chose it before, evidence when it is settled with no word of theirs. A judgement ends only with \
                this_turn."
                .to_owned(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "todo": {"type": "string", "description": "The to-do's id"},
                    "answer": {"type": "string", "description": "What was decided or done, in one line"},
                    "source": {
                        "type": "string",
                        "enum": ["this_turn", "earlier", "evidence"],
                        "description": "this_turn: the person's message of this turn is the answer. earlier: \
                            something the person said or chose before. evidence: settled with no word of theirs."
                    }
                },
                "required": ["todo", "answer", "source"]
            }),
            step: Step::TodoList,
            preview: Box::new(|args| args["todo"].as_str().unwrap_or_default().to_owned()),
            sharing: Box::new(|_| Sharing {
                paths: Vec::new(),
                writes: true,
            }),
            budget: Some(BUDGET),
            ask: Box::new(|_| None),
            body: Box::new(move |args, _, _, _| {
                let (store, agent) = (store.clone(), agent.clone());
                Box::pin(async move {
                    let Some(answer) = args["answer"].as_str() else {
                        return json!({"error": "todo_close needs an answer"});
                    };
                    // None is this turn's message, which the transaction reads.
                    let source = match args["source"].as_str() {
                        Some("this_turn") => None,
                        Some("earlier") => Some(Source::Earlier),
                        Some("evidence") => Some(Source::Evidence),
                        _ => return json!({"error": NO_SOURCE}),
                    };
                    let Some(todo) = args["todo"]
                        .as_str()
                        .and_then(|todo| Uuid::parse_str(todo.trim()).ok())
                    else {
                        return json!({"error": NOT_KEPT});
                    };
                    store
                        .scoped(&agent, async |transaction| {
                            let row = transaction
                                .query_opt(KEEPER, &[&todo, &agent.as_str()])
                                .await?;
                            let kept = row.is_some();
                            if source.is_some() && row.is_some_and(|row| row.get::<_, bool>(0)) {
                                return Ok(json!({"error": JUDGEMENT}));
                            }
                            let (source, stored) = match source {
                                Some(source) => (source, None),
                                None => {
                                    let Some(row) = transaction.query_opt(WORD, &[&id]).await? else {
                                        return Ok(json!({"error": NO_WORD}));
                                    };
                                    let words = row
                                        .get::<_, Option<&str>>(1)
                                        .map(|content| talk::words(content).to_owned());
                                    (Source::ThisTurn(row.get(0)), words)
                                }
                            };
                            // The close is guarded by state, so of two calls on one to-do only the first closes it.
                            if !kept
                                || !work::todo_close(
                                    transaction,
                                    TodoId(todo),
                                    stored.as_deref(),
                                    EndedBy::Agent(source),
                                    Some(answer),
                                )
                                .await?
                            {
                                // Read after the close, so an answer that landed first is the one reported.
                                let ended = transaction
                                    .query_opt(ENDED, &[&todo, &agent.as_str()])
                                    .await?;
                                let Some(row) = ended else {
                                    return Ok(json!({"error": NOT_KEPT}));
                                };
                                let by = match row.get::<_, &str>("ended_by") {
                                    "person" => "the person",
                                    "agent" => "an agent",
                                    _ => "the core",
                                };
                                return Ok(json!({
                                    "already_ended": todo,
                                    "answer": row.get::<_, Option<&str>>("answer"),
                                    "note": format!(
                                        "{by} already ended this to-do with this answer; it needs no closing"
                                    ),
                                }));
                            }
                            Ok(json!({"closed": todo}))
                        })
                        .await
                        .unwrap_or_else(|error| json!({"error": store::stored(error)}))
                })
            }),
        },
    );
}
