//! A run of the plain subagent on the engine (lina#106).

use lina_core::goals::{self, GoalId, NewRun, NewTask, RunId, StartedBy, TaskKind};
use lina_core::store::{AgentId, Store};
use serde_json::{Value, json};
use uuid::Uuid;

use super::magpie::Magpie;
use super::server::Core;
use super::support::{self, Database};
use super::{StandIn, alpha, answer_frame, busy_frame, owner_client, scalar, wait_until};

const RESULT: &str = "result: done\nstands: Looked up.\nnext: Read the notes.\nartifacts: notes.md\n\nThe look-up is in the file.";

struct Run {
    database: Database,
    run: RunId,
    stand_in: StandIn,
    _core: Core,
}

async fn started(name: &str, brief: &str) -> Run {
    let database = support::database(&format!("engine_subagent_{name}"));
    alpha(&database);
    let store = Store::connect(&database.app_dsn(), 2).await.unwrap();
    let owner = AgentId::new("alpha");
    let conv: Uuid = store
        .scoped(&owner, async |tx| {
            Ok(tx
                .query_one(
                    "INSERT INTO talk.conversations (conversation_id, agent_id, kind, system_prompt)
                     VALUES (gen_random_uuid(), 'alpha', 'goal', 'You are alpha, a LINA agent.') RETURNING conversation_id",
                    &[],
                )
                .await?
                .get(0))
        })
        .await
        .unwrap();
    let run = store
        .shared(async |tx| {
            let goal: GoalId =
                goals::goal_open(tx, &owner, conv, "ship", "do it", None, None).await?;
            let task = NewTask {
                title: "Look it up".into(),
                purpose: "Look it up".into(),
                done_when: "it is looked up".into(),
                kind: TaskKind::Other { doer: None },
                brief: brief.into(),
                skills: Vec::new(),
                tool: Some("subagent".into()),
                after: Vec::new(),
                needs: Default::default(),
                secrets: Vec::new(),
            };
            let task = goals::plan_change(tx, goal, &[task], &[]).await?[0];
            Ok(goals::run_queue(
                tx,
                task,
                NewRun {
                    brief,
                    started_by: StartedBy::Plan,
                    tool: Some("subagent"),
                },
            )
            .await?
            .unwrap())
        })
        .await
        .unwrap();
    let stand_in = StandIn::new("engine-subagent", name);
    let core = stand_in.core(&database, &Magpie::start(Vec::new()), &[]);
    Run {
        database,
        run,
        stand_in,
        _core: core,
    }
}

impl Run {
    async fn judged(&self) -> (String, Option<i32>, Option<String>) {
        let owner = owner_client(&self.database).await;
        wait_until("the run stayed active", async || {
            let row = owner
                .query_one(
                    "SELECT state, exit_code, result FROM goals.runs WHERE run_id = $1",
                    &[&self.run.0],
                )
                .await
                .unwrap();
            let state: String = row.get(0);
            (!["queued", "running", "checking"].contains(&state.as_str()))
                .then(|| (state, row.get(1), row.get(2)))
        })
        .await
    }

    async fn rows(&self) -> (Vec<(String, Option<Uuid>)>, i64) {
        let owner = owner_client(&self.database).await;
        let calls = owner
            .query("SELECT purpose, run_id FROM public.model_calls", &[])
            .await
            .unwrap()
            .iter()
            .map(|r| (r.get(0), r.get(1)))
            .collect();
        let kept = owner.query_one("SELECT (SELECT count(*) FROM talk.messages) + (SELECT count(*) FROM talk.session_lines)", &[]).await.unwrap().get(0);
        (calls, kept)
    }

    fn retries(&self) -> usize {
        self.stand_in.of("retry").len()
    }
}

fn answer(text: &str) -> Value {
    answer_frame("e1", None, text)
}
fn usage() -> Value {
    json!({"type": "usage", "model": "test-model", "input": 12, "output": 3, "cache_read": 0, "cache_write": 0, "started_at": 1, "duration_ms": 2, "failed": false})
}
fn artifact(id: &str) -> Value {
    json!({"type": "tool_call", "id": id, "call": id, "tool": "artifact", "arguments": {"name": "notes.md", "text": "the look-up"}})
}

#[tokio::test]
async fn a_run_on_the_engine_keeps_its_artifact_and_ends_with_the_reply() {
    let frames = json!([
        artifact("c1"),
        {"type": "ask", "id": "a1", "call": "a1", "tool": "bash", "arguments": {"command": "ls"}, "tier": "exec"},
        answer(RESULT),
        usage(),
    ]);
    let brief = format!("await:{frames}");
    let run = started("done", &brief).await;
    assert_eq!(
        run.judged().await,
        ("proven".into(), Some(0), Some(RESULT.into()))
    );
    let sent = run.stand_in.sent();
    let of = |k: &str| -> Vec<&Value> { sent.iter().filter(|f| f["type"] == k).collect() };
    let tools: Vec<&Value> = of("open")[0]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| &t["name"])
        .collect();
    assert_eq!(tools, ["artifact"]);
    assert_eq!(of("say")[0]["text"], brief);
    assert_eq!(of("tool_result")[0]["text"], "saved notes.md");
    assert_eq!(of("verdict")[0]["verdict"], "block");
    assert_eq!(
        run.rows().await,
        (vec![("subagent".into(), Some(run.run.0))], 0)
    );
}

#[tokio::test]
async fn a_failed_session_ends_the_run_without_a_result() {
    let frames = json!([
        answer(RESULT),
        {"type": "settled", "says": 1, "outcome": "failed", "error": {"message": "the model is gone", "status": 400}},
    ]);
    let run = started("failed", &format!("send:{frames}")).await;
    assert_eq!(run.judged().await, ("unverified".into(), Some(1), None));
    assert!(!run.stand_in.of("say").is_empty());
}

#[tokio::test]
async fn a_tool_call_of_the_last_reply_runs_and_the_run_stops_with_no_result() {
    let mut frames = vec![answer(RESULT)];
    frames.extend(std::iter::repeat_n(usage(), 7));
    frames.push(artifact("c7"));
    let last = json!({"type": "tool_call", "id": "c8", "call": "c8", "tool": "artifact", "arguments": {"name": "last.md", "text": "kept"}});
    frames.extend([usage(), last]);
    let run = started("capped", &format!("await:{}", Value::from(frames))).await;
    assert_eq!(run.judged().await, ("unverified".into(), Some(1), None));
    let sent = run.stand_in.sent();
    assert!(sent.iter().any(|f| f["type"] == "stop"), "{sent:?}");
    let answered: Vec<&Value> = sent
        .iter()
        .filter(|f| f["type"] == "tool_result")
        .map(|f| &f["id"])
        .collect();
    assert_eq!(answered, ["c7"]);
    let owner = owner_client(&run.database).await;
    let kept: i64 = scalar(
        &owner,
        "SELECT count(*) FROM goals.artifacts WHERE run_id = $1 AND name = 'last.md'",
        &[&run.run.0],
    )
    .await;
    assert_eq!(kept, 1, "the last reply's artifact is kept");
}

#[tokio::test]
async fn an_empty_final_reply_is_the_result_and_not_the_text_of_an_earlier_reply() {
    let empty =
        json!({"type": "message", "id": "e2", "message": {"role": "assistant", "content": []}});
    let frames = json!([answer(RESULT), artifact("c1"), usage(), {"type": "line", "line": empty.to_string()}, usage()]);
    let run = started("empty", &format!("await:{frames}")).await;
    let (state, _, result) = run.judged().await;
    assert_eq!(result.as_deref(), Some(""));
    assert_ne!(state, "proven");
}

#[tokio::test]
async fn an_answer_of_the_last_reply_is_the_runs_result() {
    let mut frames = vec![artifact("c1")];
    frames.extend(std::iter::repeat_n(usage(), 8));
    frames.push(answer(RESULT));
    let run = started("last", &format!("await:{}", Value::from(frames))).await;
    assert_eq!(
        run.judged().await,
        ("proven".into(), Some(0), Some(RESULT.into()))
    );
}

#[tokio::test]
async fn a_busy_call_of_a_run_is_asked_again_and_the_run_completes() {
    let completed = json!({"type": "settled", "says": 1, "outcome": "completed"});
    let again = json!([artifact("c1"), answer(RESULT), usage(), completed]);
    let run = started(
        "retried",
        &format!("script:{}", json!([[busy_frame()], again])),
    )
    .await;
    assert_eq!(
        run.judged().await,
        ("proven".into(), Some(0), Some(RESULT.into()))
    );
    assert_eq!(run.retries(), 1);
}

#[tokio::test]
async fn a_run_whose_attempts_run_out_ends_without_a_result() {
    let turns = json!([
        [answer(RESULT), busy_frame()],
        [busy_frame()],
        [busy_frame()]
    ]);
    let run = started("spent", &format!("script:{turns}")).await;
    assert_eq!(run.judged().await, ("unverified".into(), Some(1), None));
    assert_eq!(run.retries(), 2);
}

#[tokio::test]
async fn a_run_that_saves_the_same_file_again_and_again_ends_as_repeated() {
    let frames: Vec<Value> = (1..=5).map(|i| artifact(&format!("c{i}"))).collect();
    let run = started("repeated", &format!("await:{}", Value::from(frames))).await;
    assert_eq!(run.judged().await, ("unverified".into(), Some(1), None));
    let owner = owner_client(&run.database).await;
    let cause: String = scalar(
        &owner,
        "SELECT cause FROM goals.runs WHERE run_id = $1",
        &[&run.run.0],
    )
    .await;
    assert!(cause.starts_with("repeated"), "{cause}");
    let sent = run.stand_in.sent();
    let answer = |id: &str| {
        sent.iter()
            .find(|f| f["type"] == "tool_result" && f["id"] == id)
            .unwrap_or_else(|| panic!("no answer to {id}"))
    };
    assert_eq!(answer("c2")["text"], "saved notes.md");
    assert!(
        answer("c3")["note"]
            .as_str()
            .unwrap()
            .contains("will not run")
    );
    assert_eq!(answer("c4")["is_error"], true);
    assert_eq!(answer("c5")["is_error"], true);
    assert!(sent.iter().any(|f| f["type"] == "stop"), "{sent:?}");
}
