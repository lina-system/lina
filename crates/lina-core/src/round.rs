//! One round: a reply that ends with tool calls. Its calls are checked and its identical calls dropped, each call is
//! staged with its call row before any body starts, each puts its question to the person one at a time, the rest run
//! together where they may, and their results are stored in reply order, a result with images as text and image parts.
//! A question left unanswered past the question limit becomes the person's to-do and ends the turn with no call run.
//! A call id the conversation already staged never runs again. The shell hooks (crate::hooks) hear each call that
//! would run before its question, and may block it or change its arguments, and each call that ran with its result.

use std::collections::{BTreeSet, HashSet};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};

use futures_util::future;
use serde_json::{Value, json};
use tokio::sync::mpsc::UnboundedSender;
use tokio_postgres::types::{Json, ToSql};

use crate::ask::todo::{APPROVE, REJECT, Todo};
use crate::ask::{ApprovalAsk, Question, Verdict};
use crate::failure::Failure;
use crate::frames::{Frame, ToolCall};
use crate::hooks::{At, Hooks};
use crate::model::{Call, with_images};
use crate::sources::{self, Original};
use crate::store::{StoreError, Transaction, report};
use crate::talk::{Reply, Turn, insert_reply, send, uid};
use crate::tools::guard::{Guard, canonical};
use crate::tools::{Progress, Tools};
use crate::turn::{Services, retract};

const STAGE: &str =
    "INSERT INTO memory.tool_calls (conversation_id, call_id, agent_id, turn_id, state, tool_name)
    VALUES ($1, $2, $3, $4, 'staged', $5) ON CONFLICT DO NOTHING";

/// A call staged before: its state, and the result of its first tool row.
const STAGED: &str = "SELECT state, (SELECT content FROM memory.messages
            WHERE conversation_id = $3 AND role = 'tool' AND tool_call_id = $2 ORDER BY message_id LIMIT 1)
    FROM memory.tool_calls WHERE conversation_id = $1 AND call_id = $2";

const TOOL_MESSAGE: &str = "INSERT INTO memory.messages (uid, source, agent_id, session_id, conversation_id, turn_id,
                                 role, scope, content, content_sha256, ts, tool_call_id, tool_name, native)
    VALUES ($1, 'agent', $2, $3, $3, $4, 'tool', 'agent', $5, encode(sha256(convert_to($5, 'UTF8')), 'hex'), now(),
            $6, $7, $8)
    RETURNING message_id";

/// What a call asked the person, as they were asked it.
const ASKED: &str = "UPDATE memory.tool_calls SET question = $3, asked_at = now()
    WHERE conversation_id = $1 AND call_id = $2";

/// The person's answer to the call's question: the option, their words, or NULL for an answer that is not stored.
const ANSWERED: &str = "UPDATE memory.tool_calls SET answer = $3, answered_at = now()
    WHERE conversation_id = $1 AND call_id = $2";

/// A staged call says whether it may have an effect once it is let run, after any question, so the recovery of a core
/// that died while it ran writes the outcome_unknown row the stop writes (memory.recover_turns, migration 0064).
const WRITES: &str =
    "UPDATE memory.tool_calls SET writes = true WHERE conversation_id = $1 AND call_id = ANY($2)";

const DONE: &str =
    "UPDATE memory.tool_calls SET state = 'done' WHERE conversation_id = $1 AND call_id = $2";

/// A turn that fails or is stopped between running its calls and storing their results leaves no result for them.
pub const UNKNOWN: &str =
    "UPDATE memory.tool_calls SET state = 'unknown' WHERE turn_id = $1 AND state = 'staged'
    RETURNING call_id";

const OUTCOME_UNKNOWN: &str = r#"{"code":"outcome_unknown","error":"No result was recorded for this call before its turn ended, so it may or may not have run. It is not run again. Check the current state before you call the tool again."}"#;

const SKIPPED: &str = r#"{"error":"Skipped: other tool call in this response had invalid JSON."}"#;

const REJECTED: &str = r#"{"error":"The person rejected this call in the app, so it did not run. Do not retry it, and do not reach the same outcome another way."}"#;

const WITHDRAWN: &str = r#"{"error":"The person stopped the turn while this question was open, so it is withdrawn and the call did not run. Do not ask it again unless the person brings it up."}"#;

const SAID: &str = "The person answered the approval request in words instead of approving or rejecting it, so the \
                    call did not run. Act on what they said.";

/// The tools whose calls edit the files they name.
const EDITS: [&str; 2] = ["patch", "write_file"];
const UNANSWERED: &str = r#"{"error":"The person did not answer this question within the time limit, so the call did not run. The question is now on the person's to-do list, and their answer will arrive as a new message. Do not ask it again, and do not wait for it."}"#;

const NOT_RUN: &str = r#"{"error":"Not run: the turn ended while a question of this response waited for the person."}"#;

/// The replies in a row with arguments that are not JSON; the last of them is stored with error results, so a model
/// that keeps sending them still moves on.
const INVALID: u32 = 3;

/// What became of a reply with calls.
pub enum Outcome {
    /// The reply and its results are stored.
    Stored,
    /// Nothing was stored; the same request goes again.
    Dropped,
    /// The reply and its results are stored, and the turn ends with this reply.
    Halted(String),
    /// The reply and its results are stored, and the turn ends with no reply: a question became the person's to-do.
    Asked,
}

/// The rounds of one turn.
pub struct Round {
    pub tools: Tools,
    guard: Guard,
    /// Replies in a row whose arguments were not all JSON.
    invalid: u32,
    /// The files the turn's patch and write_file calls edited.
    edited: BTreeSet<PathBuf>,
}

impl Round {
    pub fn new(tools: Tools) -> Self {
        Self {
            tools,
            guard: Guard::default(),
            invalid: 0,
            edited: BTreeSet::new(),
        }
    }

    /// The files the turn's patch and write_file calls edited, sorted.
    pub fn edited(&self) -> &BTreeSet<PathBuf> {
        &self.edited
    }

    /// Takes a reply that ends with calls. The calls of a reply that is stored are the ones that were kept, with the
    /// arguments the model reads from then on. `open` holds, for a stop that drops the round there, each call that has
    /// no result stored yet with the result the stop stores: the call whose question waits, then the running calls
    /// that may have had an effect.
    pub async fn take(
        &mut self,
        services: &Services,
        at: &At<'_>,
        turn: &Turn,
        reply: &mut Reply,
        frames: &UnboundedSender<Frame>,
        open: &mut Vec<(Call, &'static str)>,
    ) -> Result<Outcome, Failure> {
        let parsed: Vec<Result<Value, serde_json::Error>> = reply
            .calls
            .iter()
            .map(|call| parse(&call.arguments))
            .collect();
        let invalid = parsed.iter().any(Result::is_err);
        if invalid {
            self.invalid += 1;
            if self.invalid < INVALID {
                return Ok(Outcome::Dropped);
            }
        }
        self.invalid = 0;
        // Each call with its arguments and, when it does not run, its result.
        let mut calls: Vec<_> = reply
            .calls
            .drain(..)
            .zip(parsed)
            .map(|(mut call, parsed)| {
                if call.arguments.trim().is_empty() || parsed.is_err() {
                    call.arguments = "{}".to_owned();
                }
                let answer = invalid.then(|| match &parsed {
                    Err(error) => json!({"error": format!(
                        "Invalid JSON arguments. {error}. For tools with no required parameters, use an empty object: {{}}. Please retry with valid JSON."
                    )})
                    .to_string(),
                    Ok(_) => SKIPPED.to_owned(),
                });
                (call, parsed.unwrap_or_else(|_| json!({})), answer)
            })
            .collect();
        let removed = dedupe(&mut calls);
        retract(&self.tools, &removed, frames);
        reply.calls = calls.iter().map(|(call, ..)| call.clone()).collect();

        let reply = &*reply;
        let conversation = turn.conversation.to_string();
        let earlier = services
            .store
            .scoped(&turn.agent, async |transaction| {
                insert_reply(transaction, turn, reply).await?;
                let mut earlier = Vec::with_capacity(reply.calls.len());
                for call in &reply.calls {
                    let staged = transaction
                        .execute(
                            STAGE,
                            &[
                                &turn.conversation,
                                &call.id,
                                &turn.agent.as_str(),
                                &turn.id,
                                &call.name,
                            ],
                        )
                        .await?;
                    if staged == 1 {
                        earlier.push(None);
                        continue;
                    }
                    let row = transaction
                        .query_one(STAGED, &[&turn.conversation, &call.id, &conversation])
                        .await?;
                    earlier.push(Some(
                        match (row.get::<_, &str>(0), row.get::<_, Option<String>>(1)) {
                            ("done", Some(result)) => result,
                            _ => OUTCOME_UNKNOWN.to_owned(),
                        },
                    ));
                }
                Ok(earlier)
            })
            .await
            .map_err(Failure::store)?;
        let staged: Vec<bool> = earlier.iter().map(Option::is_none).collect();
        for ((.., answer), earlier) in calls.iter_mut().zip(earlier) {
            if earlier.is_some() {
                *answer = earlier;
            }
        }

        let steered = || services.steers.waits(turn.conversation);
        // No call runs once the person steered, so no hook hears it and none asks. A hook takes time, so a message
        // may arrive while it runs: the steer is looked for again before any question opens.
        let asks = !steered() && {
            hooked(&services.hooks, at, &mut calls).await;
            !steered()
        };
        let (mut replies, todo) = if asks {
            self.ask(services, turn, frames, &mut calls, open).await
        } else {
            (vec![None; calls.len()], None)
        };
        // A question left unanswered ends the turn, so no call of the round runs.
        if todo.is_some() {
            for (.., answer) in &mut calls {
                answer.get_or_insert_with(|| NOT_RUN.to_owned());
            }
        }
        // A report call answered here never runs, so its card has no failure to clear it.
        retract(&self.tools, &unrun(&calls), frames);
        let runs: Vec<usize> = (0..calls.len())
            .filter(|index| calls[*index].2.is_none())
            .collect();
        let named: Vec<(&str, &Value, Option<String>, &str)> = runs
            .iter()
            .map(|index| {
                let (call, arguments, _) = &calls[*index];
                (
                    call.name.as_str(),
                    arguments,
                    replies[*index].take(),
                    call.id.as_str(),
                )
            })
            .collect();
        *open = runs
            .iter()
            .map(|index| &calls[*index])
            .filter(|(call, arguments, _)| self.tools.writes(&call.name, arguments))
            .map(|(call, ..)| (call.clone(), OUTCOME_UNKNOWN))
            .collect();
        let writing: Vec<&str> = open.iter().map(|(call, _)| call.id.as_str()).collect();
        if !writing.is_empty() {
            services
                .store
                .scoped(&turn.agent, async |transaction| {
                    transaction
                        .execute(WRITES, &[&turn.conversation, &writing])
                        .await?;
                    Ok(())
                })
                .await
                .map_err(Failure::store)?;
        }
        // A call a steer kept from starting never ran, so no post_tool_call hook hears it.
        let started: Vec<AtomicBool> = runs.iter().map(|_| AtomicBool::new(false)).collect();
        let mut results = self
            .tools
            .run(&named, steered, |index, progress| {
                let (call, arguments, _) = &calls[runs[index]];
                if matches!(progress, Progress::Started) {
                    started[index].store(true, Ordering::Relaxed);
                    services
                        .questions
                        .spend(turn.conversation, &call.name, arguments);
                }
                let call = ToolCall {
                    call_id: call.id.clone(),
                    tool_name: call.name.clone(),
                    preview: self.tools.preview(&call.name, arguments),
                    step: self.tools.step(&call.name),
                };
                send(
                    frames,
                    match progress {
                        Progress::Started => Frame::ToolStarted(call),
                        Progress::Ended { failed } => Frame::ToolEnded { call, failed },
                    },
                );
            })
            .await;
        // What a call read is kept beside its tool row and never reaches a hook, the guard, a frame or the model. A
        // result with an error read nothing the model can cite.
        let originals: Vec<Option<Original>> = results
            .iter_mut()
            .map(|result| {
                let original = Original::take(result);
                original.filter(|_| result.get("error").is_none())
            })
            .collect();
        let ran: Vec<(&Call, &Value, &Value)> = runs
            .iter()
            .zip(&results)
            .zip(&started)
            .filter(|(_, started)| started.load(Ordering::Relaxed))
            .map(|((index, result), _)| (&calls[*index].0, &calls[*index].1, result))
            .collect();
        // A steer can keep a call from starting after its card was sent, and that path emits no tool frame.
        let missed: Vec<Call> = runs
            .iter()
            .zip(&started)
            .filter(|(_, started)| !started.load(Ordering::Relaxed))
            .map(|(index, _)| calls[*index].0.clone())
            .filter(|call| call.name == "report")
            .collect();
        retract(&self.tools, &missed, frames);
        self.ran(&services.hooks, at, &ran).await;
        // The guard hears every call, the ones the core answered too, so a call id the model repeats or arguments
        // that are never JSON still end the turn. A stored text that is not JSON is a shortened result.
        let mut results = results.into_iter();
        let mut originals = originals.into_iter();
        let mut halt = None;
        let mut kept = Vec::with_capacity(calls.len());
        let mut texts = Vec::with_capacity(calls.len());
        let mut images = Vec::with_capacity(calls.len());
        for (call, arguments, answer) in &calls {
            let (mut result, answer) = match answer {
                Some(text) => (
                    serde_json::from_str(text).unwrap_or_else(|_| Value::String(text.clone())),
                    Some(text.clone()),
                ),
                None => (
                    results
                        .next()
                        .expect("the registry answers each call it runs"),
                    None,
                ),
            };
            kept.push(if answer.is_none() {
                originals.next().flatten()
            } else {
                None
            });
            // The guard hears the images too: a screenshot that changed is not the same result.
            halt = halt.or(self.guard.after(&call.name, arguments, &result));
            images.push(if answer.is_none() {
                take_images(&mut result)
            } else {
                Vec::new()
            });
            texts.push((
                call.name.as_str(),
                answer.unwrap_or_else(|| result.to_string()),
            ));
        }
        let rows: Vec<(String, Option<Value>)> = self
            .tools
            .fit(texts)
            .into_iter()
            .zip(images)
            .map(|(text, images)| with_images(text, images))
            .collect();
        services
            .store
            .scoped(&turn.agent, async |transaction| {
                // A work change takes the events lock before any other write.
                if let Some(todo) = &todo {
                    todo.open(transaction, &turn.agent).await?;
                }
                for (((call, (content, native)), staged), original) in
                    reply.calls.iter().zip(&rows).zip(&staged).zip(&kept)
                {
                    let row = transaction
                        .query_one(
                            TOOL_MESSAGE,
                            &[
                                &uid(&turn.agent),
                                &turn.agent.as_str(),
                                &conversation,
                                &turn.id,
                                content,
                                &call.id,
                                &call.name,
                                native,
                            ],
                        )
                        .await?;
                    if let Some(original) = original {
                        sources::keep(transaction, turn, row.get(0), original).await?;
                    }
                    if *staged {
                        transaction
                            .execute(DONE, &[&turn.conversation, &call.id])
                            .await?;
                    }
                }
                Ok(())
            })
            .await
            .map_err(Failure::store)?;
        open.clear();
        Ok(match (todo, halt) {
            (Some(_), _) => Outcome::Asked,
            (None, Some(halt)) => Outcome::Halted(halt.reply()),
            (None, None) => Outcome::Stored,
        })
    }

    /// Each call that ran fires post_tool_call with its result, the calls together, and the files a patch or write_file
    /// call that did not fail edited join the turn's.
    async fn ran(&mut self, hooks: &Hooks, at: &At<'_>, ran: &[(&Call, &Value, &Value)]) {
        future::join_all(
            ran.iter()
                .map(|(call, arguments, result)| hooks.post_tool_call(at, call, arguments, result)),
        )
        .await;
        for (call, arguments, result) in ran {
            if EDITS.contains(&call.name.as_str()) && result.get("error").is_none() {
                self.edited.extend(self.tools.paths(&call.name, arguments));
            }
        }
    }

    /// Puts the question of each call the core has not answered to the person, in reply order and one at a time. A
    /// rejected call gets the refusal as its answer and never runs, and one the person answered in words gets their
    /// words; the answer to a Clarify question comes back at its call's index, for the call's body. While a question
    /// waits, its call is `open` with the withdrawn result. A question whose wait runs out gets the unanswered result
    /// and comes back as the person's to-do, and no question after it is asked. A question put to the person is kept
    /// on its call row, and its answer when it comes, for the history.
    async fn ask(
        &self,
        services: &Services,
        turn: &Turn,
        frames: &UnboundedSender<Frame>,
        calls: &mut [(Call, Value, Option<String>)],
        open: &mut Vec<(Call, &'static str)>,
    ) -> (Vec<Option<String>>, Option<Todo>) {
        let questions = &services.questions;
        let mut replies = vec![None; calls.len()];
        for (index, (call, arguments, answer)) in calls.iter_mut().enumerate() {
            let question = answer
                .is_none()
                .then(|| self.tools.question(&call.name, arguments))
                .flatten();
            let Some(question) = question else {
                continue;
            };
            let asks = match &question {
                Question::Approval { summary, .. } => {
                    !questions.granted(turn.conversation, &call.name, arguments, summary)
                }
                Question::Clarify { .. } => true,
            };
            if asks {
                let asked = Json(question.asked());
                keep(services, turn, &call.id, ASKED, &asked).await;
            }
            *open = vec![(call.clone(), WITHDRAWN)];
            let answered = match &question {
                Question::Approval {
                    target,
                    summary,
                    code,
                    data,
                } => {
                    let verdict = questions
                        .approval(
                            turn,
                            &call.name,
                            arguments,
                            ApprovalAsk {
                                target,
                                summary,
                                code: *code,
                                data: data.as_ref(),
                            },
                            frames,
                        )
                        .await;
                    if asks && let Some(verdict) = &verdict {
                        let words = match verdict {
                            Verdict::Approved => APPROVE,
                            Verdict::Rejected => REJECT,
                            Verdict::Said(text) => text,
                        };
                        keep(services, turn, &call.id, ANSWERED, &Some(words)).await;
                    }
                    verdict.map(|verdict| *answer = refused(verdict))
                }
                Question::Clarify {
                    question,
                    choices,
                    recommend,
                    secret,
                    ..
                } => {
                    let text = questions
                        .clarify(
                            turn.conversation,
                            question.clone(),
                            choices.clone(),
                            recommend.clone(),
                            frames,
                        )
                        .await;
                    if let Some(text) = &text {
                        let kept = secret.is_none().then_some(text.as_str());
                        keep(services, turn, &call.id, ANSWERED, &kept).await;
                    }
                    text.map(|text| replies[index] = Some(text))
                }
            };
            open.clear();
            if answered.is_none() {
                *answer = Some(UNANSWERED.to_owned());
                let todo = Todo::new(turn.conversation, &call.name, arguments, &question);
                return (replies, Some(todo));
            }
        }
        (replies, None)
    }
}

/// Keeps what a call asked, or the answer it got, on its call row for the history (crate::talk::history::history). The person
/// is asked whether or not it is kept, so a store error is only reported.
async fn keep(
    services: &Services,
    turn: &Turn,
    call: &str,
    statement: &str,
    value: &(dyn ToSql + Sync),
) {
    let kept = services
        .store
        .scoped(&turn.agent, async |transaction| {
            transaction
                .execute(statement, &[&turn.conversation, &call, value])
                .await?;
            Ok(())
        })
        .await;
    if let Err(error) = kept {
        report(&error);
    }
}

/// The result of a call the person did not approve; None for an approved call, which runs.
fn refused(verdict: Verdict) -> Option<String> {
    match verdict {
        Verdict::Approved => None,
        Verdict::Rejected => Some(REJECTED.to_owned()),
        Verdict::Said(text) => Some(json!({"error": SAID, "said": text}).to_string()),
    }
}

/// Fires pre_tool_call for each call the core has not answered, the calls together and the hooks of one call in order.
/// A blocked call is answered with the block's message, so it never asks or runs and the model reads why; any other
/// runs with the arguments its hooks left, which the question and the guard see too. The stored call keeps the
/// arguments the model sent.
async fn hooked(hooks: &Hooks, at: &At<'_>, calls: &mut [(Call, Value, Option<String>)]) {
    future::join_all(
        calls
            .iter_mut()
            .filter(|(.., answer)| answer.is_none())
            .map(async |(call, arguments, answer)| {
                match hooks.pre_tool_call(at, call, arguments.clone()).await {
                    Ok(changed) => *arguments = changed,
                    Err(message) => *answer = Some(json!({"error": message}).to_string()),
                }
            }),
    )
    .await;
}

fn unrun(calls: &[(Call, Value, Option<String>)]) -> Vec<Call> {
    calls
        .iter()
        .filter(|(call, _, answer)| call.name == "report" && answer.is_some())
        .map(|(call, ..)| call.clone())
        .collect()
}

/// The staged calls of a stopped turn become unknown, and each of `open` among them gets its row: the outcome_unknown
/// row tells every later request that the call may have run, and the withdrawn row that its question is withdrawn. A
/// staged call that only reads gets no row.
pub async fn interrupted(
    transaction: &Transaction<'_>,
    turn: &Turn,
    open: &[(Call, &'static str)],
) -> Result<(), StoreError> {
    let unknown: Vec<String> = transaction
        .query(UNKNOWN, &[&turn.id])
        .await?
        .iter()
        .map(|row| row.get(0))
        .collect();
    let conversation = turn.conversation.to_string();
    for (call, result) in open.iter().filter(|(call, _)| unknown.contains(&call.id)) {
        transaction
            .execute(
                TOOL_MESSAGE,
                &[
                    &uid(&turn.agent),
                    &turn.agent.as_str(),
                    &conversation,
                    &turn.id,
                    result,
                    &call.id,
                    &call.name,
                    &None::<Value>,
                ],
            )
            .await?;
    }
    Ok(())
}

/// Takes a result's `images` member, its data URLs, out of the result: the model reads them as image parts.
fn take_images(result: &mut Value) -> Vec<String> {
    let images = result
        .as_object_mut()
        .and_then(|object| object.remove("images"));
    images
        .as_ref()
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|url| url.as_str().map(str::to_owned))
        .collect()
}

/// Empty arguments are the empty object, which a tool with no required parameter takes.
fn dedupe(calls: &mut Vec<(Call, Value, Option<String>)>) -> Vec<Call> {
    let mut seen = HashSet::new();
    let mut removed = Vec::new();
    calls.retain(|(call, arguments, _)| {
        let keep = seen.insert((call.name.clone(), canonical(arguments)));
        if !keep {
            removed.push(call.clone());
        }
        keep
    });
    removed
}

fn parse(arguments: &str) -> Result<Value, serde_json::Error> {
    if arguments.trim().is_empty() {
        return Ok(json!({}));
    }
    serde_json::from_str(arguments)
}
