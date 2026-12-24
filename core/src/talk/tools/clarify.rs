//! clarify: one question to the person, opened as a card (crate::host).

use std::future;

use serde_json::Value;

use crate::permissions::ask::{Act, Question};
use crate::tools::{Entry, Step, Tools, arg_str, err, obj};

const MAX_CHOICES: usize = 4;
const MAX_CHOICE_CHARS: usize = 8000;
const PREVIEW_CHARS: usize = 80;

pub fn register(tools: &mut Tools) {
    tools.register(
        "clarify",
        Entry {
            description: format!(
                "Ask the user a question when you need a decision or feedback, one question per call. This opens the question card: when you do ask, ask here and do not write the question or its options in your reply. Give up to {MAX_CHOICES} choices, or omit choices to ask open-ended. Set `recommend` on every ordinary question: one of the choices, or your answer to an open-ended question. When nobody answers, the conversation goes on with it after a short wait or the person's next message. Always ask a judgement (money, people outside, anything that cannot be undone, what a thing is) here with `judgement: true`, never answered or recommended in plain text: it takes no `recommend`, waits for the person's own answer, and requires `reason` stating the premise the decision rests on and the cost of getting it wrong. Options go ONLY in `choices`, never enumerated inside the question text. The question is one sentence, the question alone: the recommendation goes only in `recommend`, and it never says which question of how many it is, or that the rest may be answered as recommended (the app shows those), nor what happens without an answer. Write `question` (and sentence-form `reason`) in your persona's voice, keeping its required form of address and question speech level or ending on every approval request and personal choice; keep `choices` as short voice-free labels. The user may answer in their own words. The call does not wait: its result is {{asked}}, a note that the card is open, and the answer comes as a new message. Prefer deciding low-stakes questions yourself. A decision a goal of yours needs is asked with todo_open on that goal, never here, since clarify is for a question of this conversation."
            ),
            parameters: obj!({
                "question": {"type": "string", "description": "The question text, options excluded, using your persona's form of address and question speech level or ending"},
                "choices": {"type": "array", "items": {"type": "string"}, "maxItems": MAX_CHOICES, "description": "Short voice-free option labels; omit for a free-form answer"},
                "recommend": {"type": "string", "description": "The answer the work goes on with when nobody answers: one of the choices, or, when there are none, the value you assume or that you leave that part out, never a request to the person. Leave it out on a judgement"},
                "reason": {"type": "string", "description": "Required with recommend or judgement. For an ordinary question, explain what supports the recommended answer. For a judgement, state the premise the decision rests on and the cost of getting it wrong."},
                "judgement": {"type": "boolean", "description": "True for a decision on the person's ground: money, people outside, anything that cannot be undone, what a thing is"},
                "act": {"type": "object", "description": "When you ask whether to do one act: the command, or the tool and its target. A yes from an owner device lets that act run once with no second card, unless approvals need a passkey or the act always asks on its own card", "properties": {"command": {"type": "string"}, "tool": {"type": "string"}, "target": {"type": "string"}}},
                "yes": {"type": "string", "description": "With act: the choice that says yes"}
            }, "question"),
            step: Step::AskingThePerson,
            step_of: None,
            mutating: true,
            mutating_of: None,
            preview: Box::new(|args| arg_str(args, "question").trim().lines().next().unwrap_or_default().chars().take(PREVIEW_CHARS).collect()),
            budget: None,
            ask: Box::new(|args| {
                let (question, choices, recommend, judgement, reason, act) = parse(args).ok()?;
                Some(Question::Clarify { question, choices, recommend, judgement, reason, secret: None, act })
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

type Parsed = (
    String,
    Vec<String>,
    Option<String>,
    bool,
    String,
    Option<Act>,
);

fn parse(args: &Value) -> Result<Parsed, String> {
    let question = arg_str(args, "question").trim();
    if question.is_empty() {
        return Err("question must be non-empty text.".into());
    }
    if !crate::voice::checks::sole_sentence(question) {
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
        let open = choices.is_empty() && !t.is_empty();
        Some(
            choices
                .iter()
                .find(|c| *c == t)
                .cloned()
                .or_else(|| open.then(|| t.to_owned()))
                .ok_or("recommend must be one of the choices.")?,
        )
    };
    let judge = args["judgement"].as_bool().unwrap_or_default();
    if judge && recommend.is_some() {
        return Err("a judgement takes no recommend: put the premise and the cost of getting it wrong in `reason`, and wait for the person's answer.".into());
    }
    if !judge && recommend.is_none() {
        return Err(
            "recommend is needed: the answer the work goes on with when nobody answers.".into(),
        );
    }
    let reason = arg_str(args, "reason").trim().to_owned();
    if judge && reason.is_empty() {
        return Err(
            "Provide a non-empty `reason` stating the premise the decision rests on and the cost of getting it wrong."
                .into(),
        );
    }
    if recommend.is_some() && reason.is_empty() {
        return Err(
            "Provide a non-empty `reason` explaining what supports your recommendation.".into(),
        );
    }
    let act = act(args, &choices)?;
    Ok((question.into(), choices, recommend, judge, reason, act))
}

/// The act a question names, with the choice that approves it.
fn act(args: &Value, choices: &[String]) -> Result<Option<Act>, String> {
    let act = &args["act"];
    if act.is_null() {
        return Ok(None);
    }
    let text = |k: &str| act[k].as_str().map(str::trim).filter(|t| !t.is_empty());
    let (tool, target) = match (text("command"), text("tool")) {
        (Some(command), None) => ("bash", command),
        (None, Some(tool)) => (tool, text("target").unwrap_or_default()),
        _ => return Err("act takes either command, or tool with an optional target.".into()),
    };
    let yes = arg_str(args, "yes").trim();
    let yes = choices
        .iter()
        .find(|c| *c == yes)
        .ok_or("with act, yes must be the choice that says yes.")?;
    Ok(Some(Act::new(tool, target, yes.clone())))
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::parse;

    #[test]
    fn judgement_requires_non_empty_reason_and_forbids_recommend() {
        let missing = json!({"question": "Take the 400 pound lens quote?", "choices": ["Take it", "Decline"], "judgement": true});
        assert!(parse(&missing).unwrap_err().contains("premise"));
        let blank = json!({"question": "Take the 400 pound lens quote?", "choices": ["Take it", "Decline"], "judgement": true, "reason": "   "});
        assert!(parse(&blank).unwrap_err().contains("premise"));
        let with_rec = json!({"question": "Take the 400 pound lens quote?", "choices": ["Take it", "Decline"], "judgement": true, "recommend": "Take it", "reason": "Premise and cost."});
        assert!(parse(&with_rec).unwrap_err().contains("no recommend"));
        let ok = json!({"question": "Take the 400 pound lens quote?", "choices": ["Take it", "Decline"], "judgement": true, "reason": "It rests on the old lens being past repair; if not, 400 pounds are spent for nothing."});
        assert!(parse(&ok).is_ok());
    }

    #[test]
    fn ordinary_clarification_requires_recommend_and_supporting_reason() {
        let no_rec = json!({"question": "Which day works?", "choices": ["Monday", "Friday"], "reason": "Monday is open."});
        assert!(parse(&no_rec).unwrap_err().contains("recommend is needed"));
        let no_reason = json!({"question": "Which day works?", "choices": ["Monday", "Friday"], "recommend": "Monday"});
        assert!(
            parse(&no_reason)
                .unwrap_err()
                .contains("non-empty `reason`")
        );
        let blank_reason = json!({"question": "Which day works?", "choices": ["Monday", "Friday"], "recommend": "Monday", "reason": "   "});
        assert!(
            parse(&blank_reason)
                .unwrap_err()
                .contains("non-empty `reason`")
        );
        let ok = json!({"question": "Which day works?", "choices": ["Monday", "Friday"], "recommend": "Monday", "reason": "The room booking calendar shows Monday open and Friday full."});
        assert!(parse(&ok).is_ok());
    }
}
