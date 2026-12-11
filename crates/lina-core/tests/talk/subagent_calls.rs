//! A subagent's model requests on the real engine are recorded in `public.model_calls` on the turn that started
//! them, and only there: they are not the turn's own usage and do not count toward the conversation's length (lina#458).

use super::*;

const LEAD_FIRST: (u64, u64) = (1_000, 10);
const LEAD_LAST: (u64, u64) = (2_000, 20);
const WINDOW: i32 = 4_000;

/// The lead asks for `names` as subagents, then answers. A subagent answers at once, or runs one `bash` command first.
fn gateway(names: &'static [&'static str], steps: bool, subagent_prompt: u64) -> Magpie {
    Magpie::answering(move |req| {
        let first = results(&req.body).is_empty();
        if !sys(req).contains("How LINA works") {
            return if steps && first {
                Reply::Asked(
                    vec![call("call_step", "bash", json!({"command": "true"}))],
                    usage(subagent_prompt, 1),
                )
            } else {
                Reply::Stream(vec!["Looked.".into()], Some(usage(subagent_prompt, 1)))
            };
        }
        if first {
            let tasks: Vec<Value> = names
                .iter()
                .map(|n| json!({"task": "Look.", "solutionSpace": "one look", "name": n}))
                .collect();
            Reply::Asked(
                vec![call(
                    "call_task",
                    "task",
                    json!({"context": "Check the build.", "tasks": tasks}),
                )],
                usage(LEAD_FIRST.0, LEAD_FIRST.1),
            )
        } else {
            Reply::Stream(vec!["Done.".into()], Some(usage(LEAD_LAST.0, LEAD_LAST.1)))
        }
    })
}

/// Checks the rows against the requests the gateway got, and returns the sum of their `total_tokens`.
async fn recorded(db: &Database, m: &Magpie, model: &str) -> i64 {
    let turn = db_row(db, "SELECT turn_id, usage FROM talk.turns").await;
    let (turn_id, turn_usage): (uuid::Uuid, Value) = (turn.get(0), turn.get(1));
    let rows = db_rows(
        db,
        "SELECT purpose, turn_id, model, usage, failed FROM public.model_calls",
    )
    .await;
    assert!(
        rows.len() == m.requests().len(),
        "{} rows for {} requests",
        rows.len(),
        m.requests().len()
    );
    for r in &rows {
        assert!(
            r.get::<_, String>(0) == "turn"
                && r.get::<_, Option<uuid::Uuid>>(1) == Some(turn_id)
                && r.get::<_, String>(2) == model
                && !r.get::<_, bool>(4)
        );
    }
    // What the next turn's compaction trigger reads is the lead's own last call.
    assert!(turn_usage == counted(LEAD_LAST.0, LEAD_LAST.1));
    rows.iter()
        .map(|r| r.get::<_, Value>(3)["total_tokens"].as_i64().unwrap())
        .sum()
}

fn lead_total() -> i64 {
    i64::try_from(LEAD_FIRST.0 + LEAD_FIRST.1 + LEAD_LAST.0 + LEAD_LAST.1).unwrap()
}

#[tokio::test]
async fn a_subagent_that_answers_at_once_leaves_a_row() {
    let db = alpha_db("subagent_calls_at_once");
    let m = gateway(&["Looker"], false, 7);
    let core = Core::start(&db, &m);
    done(&say(&core, "Have a helper look.").await);
    assert!(m.requests().len() == 3);
    assert!(recorded(&db, &m, "test-model").await == lead_total() + 8);
}

#[tokio::test]
async fn a_subagent_that_runs_a_command_leaves_a_row_for_each_request() {
    let db = alpha_db("subagent_calls_with_step");
    let m = gateway(&["Looker"], true, 7);
    let core = Core::start(&db, &m);
    done(&say(&core, "Have a helper look.").await);
    assert!(m.requests().len() == 4);
    assert!(recorded(&db, &m, "test-model").await == lead_total() + 16);
}

#[tokio::test]
async fn two_subagents_in_one_call_leave_a_row_for_each_request() {
    let db = alpha_db("subagent_calls_two");
    let m = gateway(&["First", "Second"], false, 7);
    let core = Core::start(&db, &m);
    done(&say(&core, "Have two helpers look.").await);
    assert!(m.requests().len() == 4);
    assert!(recorded(&db, &m, "test-model").await == lead_total() + 16);
}

#[tokio::test]
async fn a_subagent_runs_at_the_turns_model_and_effort() {
    let db = alpha_db("subagent_calls_routed");
    db.lina_core(&[
        "agent",
        "set",
        "alpha",
        "--model",
        "hub/route/test:model",
        "--reasoning-effort",
        "high",
    ]);
    let m = gateway(&["Looker"], false, 7);
    let core = Core::start(&db, &m);
    done(&say(&core, "Have a helper look.").await);
    assert!(
        m.requests()
            .iter()
            .all(|r| r.body["model"] == "hub/route/test:model"
                && r.body["reasoning_effort"] == "high")
    );
    recorded(&db, &m, "hub/route/test:model").await;
}

#[tokio::test]
async fn a_subagent_with_a_long_prompt_does_not_start_the_conversations_hold() {
    let db = alpha_db("subagent_calls_long");
    db_exec(
        &db,
        "UPDATE world.agents SET context_window = $1 WHERE agent_id = 'alpha'",
        &[&WINDOW],
    )
    .await;
    // Over three quarters of the window: the length of the subagent's own conversation, not the turn's.
    let m = gateway(&["Looker"], true, 3_500);
    let core = Core::start(&db, &m);
    done(&say(&core, "Have a helper look.").await);
    assert!(m.requests().len() == 4);
    assert!(recorded(&db, &m, "test-model").await == lead_total() + 2 * 3_501);
}
