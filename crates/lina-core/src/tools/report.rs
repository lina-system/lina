//! report: a long report as a document the app opens, and one message in the chat that points at it. The message is
//! stored when the report is, so its frames go out at once and it stays when the turn fails. The card frames go out
//! while the arguments arrive and are not stored, so a turn that never finishes leaves no report.

use serde_json::{Value, json};
use tokio::sync::mpsc::UnboundedSender;
use uuid::Uuid;

use super::{Entry, Needs, Sharing, Step, Tools};
use crate::frames::Frame;
use crate::goal;
use crate::point::{self, NewReport, Pointer, PointerKind};
use crate::store::{self, AgentId, Store};
use crate::talk;

const TITLE_MAX: usize = 200;
/// The summary is one line in a chat.
const SUMMARY_MAX: usize = 280;

/// Every result is a report id or one short refusal, well under this.
const BUDGET: usize = 200;

pub fn register(tools: &mut Tools, needs: &Needs) {
    tools.register(
        "report",
        entry(
            needs.services.store.clone(),
            needs.agent.clone(),
            needs.conversation,
            needs.frames.clone(),
        ),
    );
}

/// report in the table for one turn: it writes in the turn's conversation as the turn's agent, and sends the pointing
/// message on the turn's frames.
fn entry(
    store: Store,
    agent: AgentId,
    conversation: Uuid,
    frames: UnboundedSender<Frame>,
) -> Entry {
    Entry {
        description: "Write a long report as a document the person opens from the chat. Use it when you have more to tell than about three short chat messages: a long result, findings, a plan, a review. The full text (markdown: headings, tables, lists, links) goes into body. The chat shows the report's title and summary and your line on what the person must do with it, so never paste the report's text into the chat.".into(),
        parameters: json!({
            "type": "object",
            "properties": {
                "title": {"type": "string", "description": "The report's title."},
                "summary": {"type": "string", "description": "One line, at most 280 characters, that says what the report tells."},
                "body": {"type": "string", "description": "The whole report, in markdown."},
                "line": {"type": "string", "description": "One sentence that tells the person what they must do with the report."}
            },
            "required": ["title", "summary", "body", "line"]
        }),
        step: Step::Report,
        preview: Box::new(|args| one_line(&args["title"])),
        // It touches no path, and it has an effect: a stop while it runs tells the model it may have written.
        sharing: Box::new(|_| Sharing {
            paths: Vec::new(),
            writes: true,
        }),
        budget: Some(BUDGET),
        ask: Box::new(|_| None),
        body: Box::new(move |args, _, _, call| {
            let (store, agent, frames) = (store.clone(), agent.clone(), frames.clone());
            Box::pin(async move { write(&store, &agent, conversation, &frames, &args, &call).await })
        }),
    }
}

/// The text with every run of whitespace one space, and no space at either end.
fn one_line(value: &Value) -> String {
    value
        .as_str()
        .unwrap_or_default()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

/// The title, summary, body and line the arguments give, or the refusal the model reads.
fn checked(args: &Value) -> Result<(String, String, &str, &str), &'static str> {
    let (title, summary) = (one_line(&args["title"]), one_line(&args["summary"]));
    let text = |name: &str| args[name].as_str().unwrap_or_default().trim();
    let (body, line) = (text("body"), text("line"));
    if title.is_empty() {
        return Err("a report needs a title");
    }
    if summary.is_empty() {
        return Err("a report needs a one-line summary: the line the chat shows");
    }
    if title.chars().count() > TITLE_MAX {
        return Err("the title is longer than 200 characters");
    }
    if summary.chars().count() > SUMMARY_MAX {
        return Err("the summary is longer than 280 characters: it is one line in a chat");
    }
    if body.is_empty() {
        return Err("a report needs a body (markdown)");
    }
    if line.is_empty() {
        return Err("a report needs a line: what the person must do with it");
    }
    Ok((title, summary, body, line))
}

async fn write(
    store: &Store,
    agent: &AgentId,
    conversation: Uuid,
    frames: &UnboundedSender<Frame>,
    args: &Value,
    call: &str,
) -> Value {
    let (title, summary, body, line) = match checked(args) {
        Ok(checked) => checked,
        Err(refusal) => return json!({"error": refusal}),
    };
    let saved = store
        .scoped(agent, async |transaction| {
            // A report in a goal's conversation belongs to that goal; in the person's conversation, to no item.
            let report = NewReport {
                title: &title,
                summary: &summary,
                body,
                line,
                item: goal::of_conversation(transaction, conversation)
                    .await?
                    .map(|goal| goal.id.0),
            };
            point::report_save(transaction, conversation, &report).await
        })
        .await;
    let saved = match saved {
        Ok(saved) => saved,
        Err(error) => {
            store::report(&error);
            return json!({"error": store::STORE_FAILED});
        }
    };
    let pointer = Pointer {
        kind: PointerKind::Report,
        id: saved.report.clone(),
    };
    talk::pointed(frames, saved.message, pointer, line, Some(call.to_owned()));
    json!({"report_id": saved.report})
}
