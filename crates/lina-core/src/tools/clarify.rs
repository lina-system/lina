//! clarify: one question to the person, opened as a card (crate::host).

use std::future;

use serde_json::Value;

use super::{Entry, Step, Tools, arg_str, err};
use crate::permissions::ask::Question;

const MAX_CHOICES: usize = 4;
const MAX_CHOICE_CHARS: usize = 8000;
const PREVIEW_CHARS: usize = 80;

pub fn register(tools: &mut Tools) {
    tools.register(
        "clarify",
        Entry {
            description: format!(
                "Ask the user a question when you need a decision or feedback, one question per call. This opens the question card: when you do ask, ask here and do not write the question or its options in your reply. Give up to {MAX_CHOICES} choices, or omit choices to ask open-ended. Set `recommend` to one of the choices when you have real ground for it, and leave it out when you do not. Options go ONLY in `choices`, never enumerated inside the question text. The question is one sentence, the question alone: the recommendation goes only in `recommend`, and it never says which question of how many it is, or that the rest may be answered as recommended (the app shows those), nor what happens without an answer (silence is never consent). The user may answer in their own words. The call does not wait: its result is {{asked}}, a note that the card is open, and the answer comes as a new message. Prefer deciding low-stakes questions yourself. A decision a goal of yours needs is asked with todo_open on that goal, never here, since clarify is for a question of this conversation."
            ),
            parameters: obj!({
                "question": {"type": "string", "description": "The question text, options excluded"},
                "choices": {"type": "array", "items": {"type": "string"}, "maxItems": MAX_CHOICES, "description": "The offered answers; omit for a free-form answer"},
                "recommend": {"type": "string", "description": "One of the choices, when there is real ground for it. Leave it out otherwise."},
                "judgement": {"type": "boolean", "description": "True for a decision on the person's ground: money, people outside, anything that cannot be undone, what a thing is"}
            }, "question"),
            step: Step::AskingThePerson,
            preview: Box::new(|args| arg_str(args, "question").trim().lines().next().unwrap_or_default().chars().take(PREVIEW_CHARS).collect()),
            budget: None,
            ask: Box::new(|args| {
                let (question, choices, recommend, judgement) = parse(args).ok()?;
                Some(Question::Clarify { question, choices, recommend, judgement, secret: None })
            }),
            body: Box::new(|args, _| {
                let res = match parse(&args) {
                    Ok(_) => err("clarify is answered by the host with its card; this body never runs."),
                    Err(reason) => err(reason),
                };
                Box::pin(future::ready(res))
            }),
        },
    );
}

fn parse(args: &Value) -> Result<(String, Vec<String>, Option<String>, bool), String> {
    let question = arg_str(args, "question").trim();
    if question.is_empty() {
        return Err("question must be non-empty text.".into());
    }
    if !crate::world::voice::checks::sole_sentence(question) {
        return Err("question must be one sentence, the question alone. Put the recommendation in `recommend`, and leave out which question of how many it is, answering the rest as recommended, or claiming silence picks an option.".into());
    }
    let choices = if args["choices"].is_null() {
        Vec::new()
    } else {
        let all = args["choices"]
            .as_array()
            .and_then(|a| a.iter().map(Value::as_str).collect::<Option<Vec<_>>>());
        let offered = all.ok_or("choices must be a list of strings.")?;
        let trimmed = offered.iter().map(|c| c.trim()).filter(|c| !c.is_empty());
        let kept: Vec<String> = trimmed.map(str::to_owned).collect();
        if kept.is_empty() && !offered.is_empty() {
            return Err(
                "choices are all blank. Send real labels, or omit choices to ask open-ended."
                    .into(),
            );
        }
        if kept.len() > MAX_CHOICES {
            return Err(format!("choices supports at most {MAX_CHOICES} items."));
        }
        if kept.iter().any(|c| c.chars().count() > MAX_CHOICE_CHARS) {
            return Err(format!(
                "a choice is over the limit of {MAX_CHOICE_CHARS} characters. Move detail into the question text and resend."
            ));
        }
        kept
    };
    let recommend = if args["recommend"].is_null() {
        None
    } else {
        let t = arg_str(args, "recommend").trim();
        Some(
            choices
                .iter()
                .find(|c| *c == t)
                .cloned()
                .ok_or("recommend must be one of the choices, or be left out.")?,
        )
    };
    let judge = args["judgement"].as_bool().unwrap_or_default();
    Ok((question.into(), choices, recommend, judge))
}
