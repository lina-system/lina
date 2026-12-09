//! clarify: one question to the person, with choices or open-ended. It becomes the person's card (crate::host) and
//! their answer comes as a new message; this file says what to ask.

use std::future;

use serde_json::{Value, json};

use super::{Entry, Sharing, Step, Tools};
use crate::ask::Question;

const MAX_CHOICES: usize = 4;
const MAX_CHOICE_CHARS: usize = 8000;
const PREVIEW_CHARS: usize = 80;

pub fn register(tools: &mut Tools) {
    tools.register("clarify", entry());
}

fn entry() -> Entry {
    Entry {
        description: format!(
            "Ask the user a question when you need a decision or feedback, one question per call. This opens the question card: when you do ask, ask here and do not write the question or its options in your reply. Give up to {MAX_CHOICES} choices, or omit choices to ask open-ended. Set `recommend` to one of the choices when you have real ground for it, and leave it out when you do not. Options go ONLY in `choices`, never enumerated inside the question text. The question is one sentence, the question alone: the recommendation goes only in `recommend`, and it never says which question of how many it is, what happens without an answer, or that the rest may be answered as recommended; the app shows those. The user may answer in their own words. The call does not wait: its result is {{asked}}, a note that the card is open, and the answer comes as a new message. Prefer deciding low-stakes questions yourself. A decision a goal of yours needs is asked with todo_open on that goal, never here, since clarify is for a question of this conversation."
        ),
        parameters: json!({
            "type": "object",
            "properties": {
                "question": {"type": "string", "description": "The question text, options excluded"},
                "choices": {"type": "array", "items": {"type": "string"}, "maxItems": MAX_CHOICES, "description": "The offered answers; omit for a free-form answer"},
                "recommend": {"type": "string", "description": "One of the choices, when there is real ground for it. Leave it out otherwise."},
                "judgement": {"type": "boolean", "description": "True for a decision on the person's ground: money, people outside, anything that cannot be undone, what a thing is"}
            },
            "required": ["question"]
        }),
        step: Step::AskingThePerson,
        preview: Box::new(preview),
        sharing: Box::new(|_| Sharing {
            paths: Vec::new(),
            writes: false,
        }),
        budget: None,
        ask: Box::new(|args| {
            let (question, choices, recommend, judgement) = parse(args).ok()?;
            Some(Question::Clarify {
                question,
                choices,
                recommend,
                judgement,
                secret: None,
            })
        }),
        body: Box::new(|args, _, _, _| {
            let result = match parse(&args) {
                // The host answers every call that parses with its card (crate::host), so this arm never runs.
                Ok(_) => {
                    json!({"error": "clarify is answered by the host with its card; this body never runs."})
                }
                Err(reason) => json!({"error": reason}),
            };
            Box::pin(future::ready(result))
        }),
    }
}

/// The first line of the question, cut short.
fn preview(args: &Value) -> String {
    let question = args["question"].as_str().unwrap_or_default().trim();
    let line = question.lines().next().unwrap_or_default();
    line.chars().take(PREVIEW_CHARS).collect()
}

/// The question, choices, recommendation and judgement mark a call asks, or why it asks nobody. The ask and the body
/// both read the arguments here, so a call that was not asked says why in its result.
fn parse(args: &Value) -> Result<(String, Vec<String>, Option<String>, bool), String> {
    let question = args["question"].as_str().unwrap_or_default().trim();
    if question.is_empty() {
        return Err("question must be non-empty text.".to_owned());
    }
    if !crate::voice::checks::sole_sentence(question) {
        return Err("question must be one sentence, the question alone. Put the recommendation in `recommend`, and leave out which question of how many it is, what happens without an answer and answering the rest as recommended.".to_owned());
    }
    let choices = choices(&args["choices"])?;
    let recommend = recommend(&args["recommend"], &choices)?;
    let judgement = args["judgement"].as_bool().unwrap_or_default();
    Ok((question.to_owned(), choices, recommend, judgement))
}

/// One of `choices`, or none when the call leaves it out. Any other value asks nobody.
fn recommend(value: &Value, choices: &[String]) -> Result<Option<String>, String> {
    if value.is_null() {
        return Ok(None);
    }
    let text = value.as_str().unwrap_or_default().trim();
    match choices.iter().find(|choice| *choice == text) {
        Some(choice) => Ok(Some(choice.clone())),
        None => Err("recommend must be one of the choices, or be left out.".to_owned()),
    }
}

/// The choices without their blank entries; none for a free-form question.
fn choices(value: &Value) -> Result<Vec<String>, String> {
    if value.is_null() {
        return Ok(Vec::new());
    }
    let offered: Vec<&str> = value
        .as_array()
        .and_then(|all| all.iter().map(Value::as_str).collect())
        .ok_or("choices must be a list of strings.")?;
    let kept: Vec<String> = offered
        .iter()
        .map(|choice| choice.trim())
        .filter(|choice| !choice.is_empty())
        .map(str::to_owned)
        .collect();
    // A question that lost every option would silently turn open-ended.
    if kept.is_empty() && !offered.is_empty() {
        return Err(
            "choices are all blank. Send real labels, or omit choices to ask open-ended."
                .to_owned(),
        );
    }
    if kept.len() > MAX_CHOICES {
        return Err(format!("choices supports at most {MAX_CHOICES} items."));
    }
    if kept
        .iter()
        .any(|choice| choice.chars().count() > MAX_CHOICE_CHARS)
    {
        return Err(format!(
            "a choice is over the limit of {MAX_CHOICE_CHARS} characters. Move detail into the question text and resend."
        ));
    }
    Ok(kept)
}
