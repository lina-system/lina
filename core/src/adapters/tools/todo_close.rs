//! todo_close: ends an open to-do this agent keeps, recording where the answer came from.

use serde_json::json;
use uuid::Uuid;

use super::{Ctx, Needs, Step, Tools, arg_str, err};
use crate::goals::{self, EndedBy, Source, TodoId};
use crate::talk;

const BUDGET: usize = 1_000;
/// Whether the to-do is an open judgement, whether it is a card at the gate: an approval card or a matching of
/// people's accounts, as `todos_gated_wait` (0213) tells one, whether it is the person's to end: one they opened,
/// or one with evidence, as `todos_person_ends` holds, whether the person put it on hold, and whether a goal step waits
/// on it for a connection.
const KEEPER: &str = "SELECT judgement AND state = 'open',
        state = 'open' AND (approval IS NOT NULL OR coalesce(once_key = 'linking' OR once_key LIKE 'question:%:approval:%', false)),
        state = 'open' AND (opened_by = 'person'
            OR EXISTS (SELECT FROM goals.todo_evidence AS e WHERE e.todo_id = goals.todos.todo_id)),
        on_hold_since IS NOT NULL,
        state = 'open' AND starts_with(coalesce(once_key, ''), 'connection:')
    FROM goals.todos WHERE todo_id = $1 AND keeper = $2";
const ENDED: &str = "SELECT answer, ended_by FROM goals.todos
    WHERE todo_id = $1 AND keeper = $2 AND state = 'done'";
const NOT_KEPT: &str = "no open to-do you keep has that id";
const GATE: &str = "this card is at the gate: only the person's own answer on it ends it, never a message or your reading \
of one (lina#134). Leave it open; it stays on their list";
const PERSONS: &str = "this to-do is the person's to check off: only their own check on it ends it, never a message, \
earlier talk or evidence, nor your reading of one (lina#56). Leave it open; it stays on their list";
const CONNECTION: &str = "a goal step waits here for a connection: only a read you make through it ends this, never an answer \
or what you know of it (lina#856). Read through the connection, or drop the step";
const NO_SOURCE: &str = "todo_close needs a source: this_turn, earlier or evidence";
const NO_WORD: &str = "this turn holds no words of the person's: say earlier or evidence";
const JUDGEMENT: &str = "a judgement is the person's to answer: close it only with this_turn, on their words of this turn; your reading of earlier talk or of evidence is not their answer";
const ON_HOLD: &str = "the person put this question on hold: close it only with this_turn, when their words of this turn answer it (lina#607)";

pub fn register(tools: &mut Tools, needs: &Needs) {
    tools.add(
        "todo_close",
        "End an open to-do you keep, with one line of what was decided or done, and where that came from: this_turn when the person's message of this turn answers this to-do, earlier when they said or chose it before, evidence when it is settled with no word of theirs. A judgement ends only with this_turn.",
        obj!({
            "todo": {"type": "string", "description": "The to-do's id"},
            "answer": {"type": "string", "description": "What was decided or done, in one line"},
            "source": {
                "type": "string",
                "enum": ["this_turn", "earlier", "evidence"],
                "description": "this_turn: the person's message of this turn is the answer. earlier: something the person said or chose before. evidence: settled with no word of theirs."
            }
        }, "todo", "answer", "source"),
        Step::TodoList,
        Some(BUDGET),
        |args| arg_str(args, "todo").to_owned(),
        Ctx::new(needs),
        |ctx, args, _| async move {
            let answer = args["answer"].as_str().ok_or_else(|| err("todo_close needs an answer"))?;
            // None represents `this_turn`, which resolves the owner's message inside the transaction.
            let source = match args["source"].as_str() {
                Some("this_turn") => None,
                Some("earlier") => Some(Source::Earlier),
                Some("evidence") => Some(Source::Evidence),
                _ => return Err(err(NO_SOURCE)),
            };
            let todo = args["todo"].as_str().and_then(|s| Uuid::parse_str(s.trim()).ok()).ok_or_else(|| err(NOT_KEPT))?;
            Ok(ctx.tx(async |tx| {
                let row = tx.query_opt(KEEPER, &[&todo, &ctx.agent.as_str()]).await?;
                let kept = row.is_some();
                ensure!(!row.as_ref().is_some_and(|r| r.get::<_, bool>(1)), GATE);
                ensure!(!row.as_ref().is_some_and(|r| r.get::<_, bool>(2)), PERSONS);
                ensure!(!row.as_ref().is_some_and(|r| r.get::<_, bool>(4)), CONNECTION);
                ensure!(source.is_none() || !row.as_ref().is_some_and(|r| r.get::<_, bool>(3)), ON_HOLD);
                ensure!(source.is_none() || !row.is_some_and(|r| r.get::<_, bool>(0)), JUDGEMENT);
                let mut note = answer.to_owned();
                let (source, stored) = match source {
                    Some(s) => (s, None),
                    None => {
                        let (message_id, said) = talk::queries::latest_owner_words(tx, ctx.turn)
                            .await?
                            .ok_or_else(|| err(NO_WORD))?;
                        // The words answered another question, so the record says which.
                        if let Some(asked) = said.asked {
                            note = format!("{note} (the person's answer to \"{asked}\")");
                        }
                        (Source::ThisTurn(message_id), Some(said.words))
                    }
                };
                if !kept || !goals::todo_close(tx, TodoId(todo), stored.as_deref(), EndedBy::Agent(source), Some(&note)).await? {
                    let row = tx.query_opt(ENDED, &[&todo, &ctx.agent.as_str()]).await?.ok_or_else(|| err(NOT_KEPT))?;
                    let by = match row.get::<_, &str>("ended_by") { "person" => "the person", "agent" => "an agent", _ => "the core" };
                    let note = format!("{by} already ended this to-do with this answer; it needs no closing");
                    return Ok(json!({"already_ended": todo, "answer": row.get::<_, Option<&str>>("answer"), "note": note}));
                }
                Ok(json!({"closed": todo}))
            }).await)
        },
    );
}
