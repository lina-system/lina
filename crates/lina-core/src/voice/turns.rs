//! The agents a check makes and the turns it asks them. A turn goes the real path, `talk::admit` then `turn::run`, or
//! `talk::run::run` with an engine, so its request is built from the stored conversation as every turn's is, and a
//! change there reaches the check.

use std::collections::HashMap;
use std::iter;

use serde::Serialize;
use tokio::sync::{Notify, mpsc};
use tokio_postgres::Client;
use uuid::Uuid;

use super::set::{Agent, CardLine};
use crate::ask::todo;
use crate::frames::Frame;
use crate::point::{Pointer, PointerKind};
use crate::store::{self, AgentId};
use crate::talk::run::Engine;
use crate::talk::{self, Admission, Target};
use crate::turn::{self, Services};

const AGENT: &str = "INSERT INTO memory.agents (agent_id, model, reasoning_effort, persona, display_name, specialty)
    VALUES ($1, $2, $3, $4, $5, $6)";

/// The agent's own page about the person, which the briefing of its prompt reads. The slug is the store's own form.
const PAGE: &str = "INSERT INTO brain.pages (slug, agent_id, type, title, compiled_truth, person)
    VALUES ('person:owner@' || $1::text, $1, 'person', 'person:owner@' || $1::text, '', 'owner')";

const LINE: &str = "INSERT INTO brain.lines (agent_id, page_slug, at, grade, text)
    VALUES ($1, 'person:owner@' || $1::text, $2::text::date, 'agent', $3)";

const WINDOW: &str = "UPDATE memory.agents SET context_window = $2 WHERE agent_id = $1";

const CUT: &str =
    "SELECT after_turn FROM memory.conversations WHERE agent_id = $1 AND kind = 'app'";

const ITEM: &str = "SELECT kind, title, line FROM work.items WHERE item_id = $1";

/// The questions a turn on the engine left open: it asks by a to-do and no frame (crate::host).
const RAISED: &str = "SELECT what, options, once_key FROM work.todos
    WHERE state = 'open' AND starts_with(once_key, $1) ORDER BY created_at, todo_id";

/// The most times one message's questions are answered on the engine, so a model that always asks again ends.
const ANSWERS: usize = 8;

/// A card the turn opened. The score names it and nothing else of the item.
#[derive(Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Opened {
    Goal,
    Todo,
}

/// What one turn said. `messages` is each message as the person sees it, and `text` is those messages joined by a
/// blank line, which the fixed checks read. When the turn asked the person a question or for an approval, both are
/// that request as the person sees it. A card it opened contributes that card's title and line, and [`Said::opened`]
/// names the card. `looked_up_first` is whether a tool ran before the turn's first message to the person, a question
/// or an approval being one.
pub struct Said {
    pub messages: Vec<String>,
    pub text: String,
    pub asked: bool,
    pub opened: Option<Opened>,
    pub looked_up_first: bool,
}

struct Shown {
    opened: Opened,
    text: String,
}

/// Writes the row of `id` with the set's agent settings, this persona and, when given, this context window. Through the
/// owner's connection: `lina_app` cannot write `memory.agents`.
pub async fn make(
    owner: &Client,
    id: &AgentId,
    agent: &Agent,
    persona: &str,
    window: Option<i32>,
) -> Result<(), tokio_postgres::Error> {
    owner
        .execute(
            AGENT,
            &[
                &id.as_str(),
                &agent.model,
                &agent.reasoning_effort,
                &persona,
                &agent.name,
                &agent.specialty,
            ],
        )
        .await?;
    if let Some(window) = window {
        owner.execute(WINDOW, &[&id.as_str(), &window]).await?;
    }
    Ok(())
}

/// Writes `card` onto the agent's own page about the person, as lines the agent wrote itself, so the briefing of the
/// prompt the agent's conversation is created with carries them. Through the owner's connection: `lina_app` cannot
/// write them. A card with no line writes no page.
pub async fn know(
    owner: &Client,
    id: &AgentId,
    card: &[&CardLine],
) -> Result<(), tokio_postgres::Error> {
    if card.is_empty() {
        return Ok(());
    }
    owner.execute(PAGE, &[&id.as_str()]).await?;
    for line in card {
        owner
            .execute(LINE, &[&id.as_str(), &line.at.text(), &line.text])
            .await?;
    }
    Ok(())
}

/// What one turn of `agent` said to `words`. Err is an error of the core or of the model. A question to the person is
/// answered at once with `answer`, and without one it stops the turn: it would wait its limit and become a to-do
/// nobody answers. An approval is denied, and the turn goes on so the model reads the refusal. A to-do or a goal the
/// turn opens stays in the store and the turn goes on. This check starts no session, run or wake for it.
///
/// On the engine a question never waits: the turn ends with it as the person's to-do. `answer` then comes as a new
/// message, which closes the to-do, and the turn it starts is part of this one. An approval stays unanswered, so its
/// call never runs.
pub async fn ask(
    services: &Services,
    engine: Option<&Engine>,
    agent: &AgentId,
    words: &str,
    answer: Option<&str>,
) -> Result<Said, String> {
    // The agent's app conversation, as the talk route's own turn.
    let target = Target {
        conversation: None,
        item: None,
    };
    let mut said = Vec::new();
    let mut asked_text = None;
    let mut opened = None;
    // A message counts as said once its first text streams: the core sends every `AssistantCompleted` after the turn.
    let mut spoke = false;
    let mut looked_up_first = false;
    // The card frame names the item and carries no words. The person sees the item's title and line.
    let mut cards = HashMap::new();
    let mut ended = Ok(());
    let mut words = words;
    for _ in 0..=ANSWERS {
        let admitted = talk::admit(
            &services.store,
            &services.shells,
            agent,
            target,
            Uuid::new_v4(),
            words,
            &[],
        )
        .await
        .map_err(store::stored)?;
        let Admission::Admitted(admitted) = admitted else {
            return Err("the store does not serve the agent the check made".to_owned());
        };
        let conversation = admitted.conversation;
        let (frames, mut received) = mpsc::unbounded_channel();
        let asked = Notify::new();
        // A clarify call on the engine: its to-do is read after the turn, and no tool after it is a look-up.
        let mut asking = false;
        let run = async {
            match engine {
                Some(engine) => {
                    talk::run::run(services, engine, admitted, frames, asked.notified()).await
                }
                None => turn::run(services, admitted, frames, asked.notified()).await,
            }
        };
        // The turn drops its sender when it ends, which ends the loop.
        tokio::join!(run, async {
            while let Some(frame) = received.recv().await {
                match frame {
                    Frame::AssistantCompleted {
                        message_id,
                        content,
                    } => match cards.remove(&message_id) {
                        Some(text) => said.push(text),
                        None if !content.is_empty() => said.push(content),
                        None => {}
                    },
                    Frame::AssistantDelta { delta, .. } => spoke |= !delta.trim().is_empty(),
                    Frame::ToolStarted(call) => {
                        asking |= engine.is_some() && call.tool_name == "clarify";
                        looked_up_first |= !spoke && !asking && asked_text.is_none();
                    }
                    Frame::Error(failure) => ended = Err(failure.text),
                    Frame::ApprovalRequest(approval) => {
                        asked_text.get_or_insert_with(|| approval.seen());
                        let _ = services.questions.decide(
                            approval.request_id(),
                            approval.content_version(),
                            false,
                        );
                    }
                    Frame::MessageStarted {
                        id,
                        pointer:
                            Some(Pointer {
                                kind: PointerKind::Item,
                                id: item,
                            }),
                        call_id: _,
                    } => match card(services, &item).await {
                        Ok(Some(shown)) => {
                            opened.get_or_insert(shown.opened);
                            cards.insert(id, shown.text);
                        }
                        Ok(None) => {}
                        Err(why) => ended = Err(why),
                    },
                    Frame::ClarifyRequest {
                        request_id,
                        question: sentence,
                        choices,
                        ..
                    } => {
                        asked_text.get_or_insert_with(|| {
                            iter::once(sentence)
                                .chain(choices)
                                .collect::<Vec<_>>()
                                .join("\n")
                        });
                        match answer {
                            Some(line) => {
                                services.questions.answer(&request_id, line.to_owned());
                            }
                            None => asked.notify_one(),
                        }
                    }
                    _ => {}
                }
            }
        });
        if engine.is_none() {
            break;
        }
        let raised = raised(services, conversation).await?;
        if let Some(first) = raised.first() {
            asked_text.get_or_insert_with(|| first.text.clone());
        }
        match answer {
            Some(line) if raised.iter().any(|question| question.clarify) => words = line,
            _ => break,
        }
    }
    let asked = asked_text.is_some();
    let messages = match asked_text {
        Some(text) => vec![text],
        None => said,
    };
    let text = messages.join("\n\n");
    ended.map(|()| Said {
        text,
        messages,
        asked,
        opened,
        looked_up_first,
    })
}

/// A question the turn left open, as the person sees it on its card.
struct Raised {
    text: String,
    clarify: bool,
}

async fn raised(services: &Services, conversation: Uuid) -> Result<Vec<Raised>, String> {
    let prefix = todo::prefix(conversation);
    let rows = services
        .store
        .shared(async |transaction| Ok(transaction.query(RAISED, &[&prefix]).await?))
        .await
        .map_err(store::stored)?;
    Ok(rows
        .iter()
        .map(|row| {
            let what: String = row.get(0);
            let options: Vec<String> = row.get(1);
            let clarify = matches!(
                todo::Key::parse(row.get(2)),
                Some(todo::Key::Question {
                    kind: todo::Kind::Clarify,
                    ..
                })
            );
            // An approval's options are the card's two buttons, not words of the agent.
            let choices = if clarify { options } else { Vec::new() };
            Raised {
                text: iter::once(what)
                    .chain(choices)
                    .collect::<Vec<_>>()
                    .join("\n"),
                clarify,
            }
        })
        .collect())
}

/// The card's title and line, or nothing when the id is not a goal or a to-do.
async fn card(services: &Services, id: &str) -> Result<Option<Shown>, String> {
    let Ok(id) = id.parse::<Uuid>() else {
        return Ok(None);
    };
    let row = services
        .store
        .shared(async |transaction| Ok(transaction.query_opt(ITEM, &[&id]).await?))
        .await
        .map_err(store::stored)?;
    let Some(row) = row else {
        return Ok(None);
    };
    let kind: String = row.get(0);
    let opened = match kind.as_str() {
        "goal" => Opened::Goal,
        "todo" => Opened::Todo,
        _ => return Ok(None),
    };
    let title: String = row.get(1);
    let line: String = row.get(2);
    let text = if line.is_empty() {
        title
    } else {
        format!("{title}\n{line}")
    };
    Ok(Some(Shown { opened, text }))
}

/// Where `agent`'s conversation is cut; a compression moves it.
pub async fn cut(owner: &Client, agent: &AgentId) -> Result<Option<i64>, tokio_postgres::Error> {
    Ok(owner
        .query_opt(CUT, &[&agent.as_str()])
        .await?
        .and_then(|row| row.get(0)))
}
