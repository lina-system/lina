//! The host tool `lina_act` of a worker run (lina#165): `begin` declares an outward act before the run does it, and
//! `end` reports how it ended. Both run in one transaction under the run's claim, and the record answers a run that
//! would do again what is done or may have gone out (crate::goals::act_begin).

use axum::Json;
use axum::extract::{Path, State};
use serde::Deserialize;
use serde_json::{Value, json};
use uuid::Uuid;

use super::{Machine, stale_claim};
use crate::goals::{
    self, Begun, Claim, NewAct, Outcome, OutwardAct, Reported, RunId, Standing, act_begin, act_end,
};
use crate::permissions::{floor, outward};
use crate::serve::{AppState, JsonRes, Refusal};
use crate::store::Transaction;

const HELD: &str = "SELECT FROM goals.runs WHERE run_id = $1 AND node_id = $2 AND claim = $3
    AND state = 'running' AND lease_until > clock_timestamp() AND tool = 'lina-engine' FOR UPDATE";
const SUMMARY_CHARS: usize = 500;
const RESULT_CHARS: usize = 4000;
const CONTENT_BYTES: usize = 64 * 1024;
const NO_CARD: &str = "The core cannot ask the person about this kind of act from a run. Do not do it; end the \
    run with result: blocked and say what it would do.";
const NOT_BEGUN: &str = "No act of this run was begun under that key.";

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Request {
    claim: Uuid,
    args: Value,
}

#[derive(Deserialize)]
#[serde(tag = "call", rename_all = "lowercase", deny_unknown_fields)]
enum Call {
    Begin {
        kind: String,
        summary: String,
        content: Value,
    },
    End {
        key: String,
        ok: Option<bool>,
        result: String,
    },
}

fn invalid() -> Refusal {
    Refusal::bad_request(
        "invalid_act",
        "Pass call begin with kind, summary and content, or call end with key, result and ok.",
    )
}

fn checked(call: Call) -> Option<Call> {
    let ok = match &call {
        Call::Begin {
            kind,
            summary,
            content,
        } => {
            (1..=64).contains(&kind.len())
                && kind.starts_with(|c: char| c.is_ascii_lowercase())
                && kind
                    .bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
                && !summary.trim().is_empty()
                && summary.chars().count() <= SUMMARY_CHARS
                && !content.is_null()
                && content.to_string().len() <= CONTENT_BYTES
        }
        Call::End { key, result, .. } => {
            key.len() == 64
                && key
                    .bytes()
                    .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
                && result.chars().count() <= RESULT_CHARS
        }
    };
    ok.then_some(call)
}

fn recorded(outcome: Outcome) -> &'static str {
    match outcome {
        Outcome::Done => "done",
        Outcome::NotDone => "failed",
        Outcome::Unknown => "outcome_unknown",
    }
}

fn begun(key: String, begun: Begun) -> Value {
    match begun {
        Begun::Go => json!({"answer": "go", "key": key}),
        Begun::Done { result } => json!({"answer": "done", "key": key, "result": result}),
        Begun::OutcomeUnknown => json!({"answer": "outcome_unknown", "key": key}),
        Begun::Wait { todo } => json!({"answer": "wait", "key": key, "todo": todo.0}),
    }
}

pub(super) async fn act(
    State(app): AppState,
    Machine(machine): Machine,
    Path(run): Path<Uuid>,
    Json(request): Json<Request>,
) -> JsonRes<Value> {
    let call = serde_json::from_value(request.args)
        .ok()
        .and_then(checked)
        .ok_or_else(invalid)?;
    let (run, claim) = (RunId(run), Claim(request.claim));
    let answer = app
        .shared(async |tx| {
            // The event lock before the run's row, in the order every writer of goals takes them.
            tx.execute(crate::events::LOCK, &[]).await?;
            if tx
                .query_opt(HELD, &[&run.0, &machine.0, &claim.0])
                .await?
                .is_none()
            {
                return Ok(None);
            }
            match &call {
                Call::Begin {
                    kind,
                    summary,
                    content,
                } => {
                    let declared = if let Some(kind) = outward::Kind::parse(kind) {
                        let act = OutwardAct {
                            kind,
                            summary,
                            content,
                        };
                        goals::outward_begin(tx, run, claim, act).await?
                    } else if floor::ground(kind).is_some() {
                        return Ok(Some(json!({"answer": "refused", "why": NO_CARD})));
                    } else {
                        let new = NewAct {
                            kind,
                            summary,
                            content,
                        };
                        // Off the approval floor Permissions decides without asking (lina#607).
                        let off_floor =
                            async |_: &Transaction<'_>, _: &str| Ok(Standing::Go { floor: false });
                        act_begin(tx, run, claim, new, off_floor).await?
                    };
                    Ok(declared.map(|(key, answer)| begun(key, answer)))
                }
                Call::End { key, ok, result } => {
                    let outcome = match ok {
                        Some(true) => Outcome::Done,
                        Some(false) => Outcome::NotDone,
                        None => Outcome::Unknown,
                    };
                    Ok(match act_end(tx, run, claim, key, outcome, result).await? {
                        Reported::Stale => None,
                        Reported::NotStarted => Some(json!({"recorded": null, "why": NOT_BEGUN})),
                        Reported::Recorded => Some(json!({"recorded": recorded(outcome)})),
                    })
                }
            }
        })
        .await?
        .ok_or_else(stale_claim)?;
    Ok(Json(answer))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parsed(args: Value) -> Option<Call> {
        serde_json::from_value(args).ok().and_then(checked)
    }

    #[test]
    fn an_end_with_no_word_on_how_it_went_is_an_unknown_outcome_and_a_stray_field_is_refused() {
        let key = "a".repeat(64);
        let end = parsed(json!({"call": "end", "key": key, "result": "timed out"}));
        assert!(matches!(end, Some(Call::End { ok: None, .. })));
        let mail = json!({"to": "a@example.com"});
        let begin =
            json!({"call": "begin", "kind": "mail_send", "summary": "Mail A", "content": mail});
        assert!(parsed(begin.clone()).is_some());
        let mut stray = begin.clone();
        stray["key"] = json!(key);
        assert!(parsed(stray).is_none());
        for (field, value) in [
            ("kind", json!("Mail Send")),
            ("kind", json!("")),
            ("summary", json!(" ")),
            ("content", Value::Null),
        ] {
            let mut bad = begin.clone();
            bad[field] = value;
            assert!(parsed(bad).is_none(), "{field}");
        }
        assert!(parsed(json!({"call": "end", "key": "ab", "result": ""})).is_none());
    }
}
