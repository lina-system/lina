//! todo_close: ends an open to-do this agent keeps, as the agent's: on the person's word in the conversation, whose
//! words are its answer, or on clear evidence that it is settled, with no answer and the agent's line as its note.

use serde_json::json;
use uuid::Uuid;

use super::{Entry, Needs, Sharing, Step, Tools};
use crate::store::{StoreError, Transaction};
use crate::turn;
use crate::work::{self, EndedBy, TodoId};

/// A result is a to-do id, with its stored answer when it had ended, or one short refusal.
const BUDGET: usize = 1_000;

const KEEPER: &str = "SELECT FROM work.todos WHERE todo_id = $1 AND keeper = $2";

const ENDED: &str = "SELECT answer, ended_by FROM work.todos
    WHERE todo_id = $1 AND keeper = $2 AND state = 'done'";

const NOT_KEPT: &str = "no open to-do you keep has that id";

/// The person's latest message in the turn, its opening one or its last steer: the one goal_tell points at a goal.
const WORD: &str = "SELECT message_id FROM memory.messages
    WHERE turn_id = $1 AND role = 'user' AND speaker = 'owner'
    ORDER BY message_id DESC LIMIT 1";

const SAID: &str = "SELECT content FROM memory.messages WHERE message_id = $1";

/// The stored answer and the agent's note. With the person's message in the turn, their words are the answer and
/// `answer` the note. With none, the agent's `answer` is no answer of theirs: it is the note, and the answer is empty.
async fn persons_words(
    transaction: &Transaction<'_>,
    word: Option<i64>,
    answer: &str,
) -> Result<(Option<String>, Option<String>), StoreError> {
    let Some(word) = word else {
        return Ok((None, Some(answer.to_owned())));
    };
    let Some(content) = transaction
        .query_opt(SAID, &[&word])
        .await?
        .and_then(|row| row.get::<_, Option<String>>(0))
    else {
        return Ok((Some(answer.to_owned()), None));
    };
    Ok((
        Some(turn::words(&content).to_owned()),
        Some(answer.to_owned()),
    ))
}

pub fn register(tools: &mut Tools, needs: &Needs) {
    let (store, agent, id) = (
        needs.services.store.clone(),
        needs.agent.clone(),
        needs.turn.id,
    );
    tools.register(
        "todo_close",
        Entry {
            description: "End an open to-do you keep, with its answer: when the person gave it in the conversation, \
                or when it is settled on clear evidence. The answer is one line: what was decided or done."
                .to_owned(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "todo": {"type": "string", "description": "The to-do's id"},
                    "answer": {"type": "string", "description": "What was decided or done, in one line"}
                },
                "required": ["todo", "answer"]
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
                    let Some(todo) = args["todo"]
                        .as_str()
                        .and_then(|todo| Uuid::parse_str(todo.trim()).ok())
                    else {
                        return json!({"error": NOT_KEPT});
                    };
                    store
                        .scoped(&agent, async |transaction| {
                            let kept = transaction
                                .query_opt(KEEPER, &[&todo, &agent.as_str()])
                                .await?
                                .is_some();
                            let word = transaction
                                .query_opt(WORD, &[&id])
                                .await?
                                .map(|row| row.get(0));
                            let ended_by = EndedBy::Agent { word };
                            let (stored, note) = persons_words(transaction, word, answer).await?;
                            // The close is guarded by state, so of two calls on one to-do only the first closes it.
                            if !kept
                                || !work::todo_close(
                                    transaction,
                                    TodoId(todo),
                                    stored.as_deref(),
                                    ended_by,
                                    note.as_deref(),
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
                        .unwrap_or_else(|error| json!({"error": turn::stored(error)}))
                })
            }),
        },
    );
}
