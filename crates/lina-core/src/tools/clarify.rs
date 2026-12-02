//! clarify: one question to the person, with choices or open-ended. The round asks it and waits (crate::ask); this
//! file only says what to ask and turns the answer into the result.

use std::future;

use serde_json::{Value, json};

use super::{Entry, Sharing, Tools};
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
            "Ask the user a question when you need a decision or feedback, one question per call. Give up to {MAX_CHOICES} choices, your recommended option first, or omit choices to ask open-ended. Options go ONLY in `choices`, never enumerated inside the question text. The user may answer in their own words. Result: {{question, answer}}. Prefer deciding low-stakes questions yourself."
        ),
        parameters: json!({
            "type": "object",
            "properties": {
                "question": {"type": "string", "description": "The question text, options excluded"},
                "choices": {"type": "array", "items": {"type": "string"}, "maxItems": MAX_CHOICES, "description": "The offered answers, recommended first; omit for a free-form answer"}
            },
            "required": ["question"]
        }),
        preview: Box::new(preview),
        sharing: Box::new(|_| Sharing {
            paths: Vec::new(),
            writes: false,
        }),
        budget: None,
        ask: Box::new(|args| {
            let (question, choices) = parse(args).ok()?;
            Some(Question::Clarify { question, choices })
        }),
        body: Box::new(|args, answer, _| {
            let result = match parse(&args) {
                Ok((question, _)) => json!({"question": question, "answer": answer}),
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

/// The question and choices a call asks, or why it asks nobody. The ask and the body both read the arguments here,
/// so a call that was not asked says why in its result.
fn parse(args: &Value) -> Result<(String, Vec<String>), String> {
    let question = args["question"].as_str().unwrap_or_default().trim();
    if question.is_empty() {
        return Err("question must be non-empty text.".to_owned());
    }
    Ok((question.to_owned(), choices(&args["choices"])?))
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
