use std::process::Command;

use lina_core::goals::GoalId;
use lina_core::store::Store;
use serde_json::{Value, json};
use uuid::Uuid;

use crate::magpie::Magpie;
use crate::server::Core;
use crate::support::Database;
use crate::{api_get, db_init, new_task, open_goal, owner, plan, queue, store};

async fn runs(s: &Store, goal: GoalId, names: &[&str]) -> Vec<Uuid> {
    let tasks: Vec<_> = names.iter().map(|name| new_task(name, &[])).collect();
    let mut ids = Vec::new();
    for task in plan(s, goal, &tasks).await {
        ids.push(queue(s, task, None).await.unwrap().0);
    }
    ids
}

fn receipt(db: &Database, goal: GoalId) -> Value {
    let output = Command::new(env!("CARGO_BIN_EXE_lina-core"))
        .args(["goal", "receipt", &goal.0.to_string()])
        .env("LINA_STORE_DSN", db.app_dsn())
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    serde_json::from_slice(&output.stdout).unwrap()
}

#[tokio::test]
async fn reads_count_each_call_once_and_name_the_unpriced_and_absent_runs() {
    let db = db_init("receipt_calls", &["alpha", "beta"]);
    let s = store(&db, 2).await;
    let goal = open_goal(&s, "alpha", "draft", None).await;
    let ids = runs(&s, goal, &["write", "edit", "check"]).await;
    let other = open_goal(&s, "alpha", "other", None).await;
    let unrelated = runs(&s, other, &["unrelated"]).await[0];
    let o = owner(&db).await;
    let turn: Uuid = o.query_one("INSERT INTO talk.turns (turn_id, agent_id, conversation_id, state, model, reasoning_effort, usage, ended_at)
        SELECT gen_random_uuid(), agent, conversation_id, 'complete', 'test', 'medium', '{\"total_tokens\":999}', now()
        FROM goals.goals WHERE goal_id = $1 RETURNING turn_id", &[&goal.0]).await.unwrap().get(0);
    o.execute("INSERT INTO public.model_calls (agent_id, purpose, run_id, turn_id, model, usage, started_at, duration_ms, failed) VALUES
        ('alpha','turn',$1,NULL,'test','{\"total_tokens\":10,\"prompt_tokens\":8,\"completion_tokens\":2,\"prompt_tokens_details\":{\"cached_tokens\":3},\"cost\":0.10}',now(),1,false),
        ('alpha','summary',$1,NULL,'test','{\"input_tokens\":3,\"output_tokens\":1,\"cost\":0.20}',now(),1,false),
        ('alpha','turn',$2,NULL,'test','{\"prompt_tokens\":8,\"completion_tokens\":2,\"prompt_tokens_details\":{\"cached_tokens\":3,\"cache_write_tokens\":4}}',now(),1,false),
        ('alpha','goal_turn',NULL,$3,'test','{\"total_tokens\":6,\"cost\":0}',now(),1,false),
        ('alpha','subagent',NULL,$3,'test','{\"prompt_tokens\":2,\"completion_tokens\":1,\"cost\":0.05}',now(),1,false),
        ('alpha','turn',$4,NULL,'test','{\"total_tokens\":999,\"cost\":99}',now(),1,false),
        ('beta','turn',$1,NULL,'test','{\"total_tokens\":999,\"cost\":99}',now(),1,false)",
        &[&ids[0], &ids[1], &turn, &unrelated]).await.unwrap();
    let expected = json!({"tokens":33, "tokens_at_least":true, "cost":0.35, "at_least":true, "missing_price":[ids[1]],
        "missing_sessions":[ids[2]], "missing_tokens":[], "failed_calls":0});
    let magpie = Magpie::start(Vec::new());
    let core = Core::start(&db, &magpie);
    let detail: Value = api_get(&core, &format!("/goals/items/{}", goal.0))
        .await
        .json()
        .await
        .unwrap();
    assert_eq!(detail["goal"]["receipt"], expected);
    let list: Value = api_get(&core, "/goals/items").await.json().await.unwrap();
    let item = list["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|i| i["id"] == goal.0.to_string())
        .unwrap();
    assert_eq!(item["goal"]["receipt"], expected);
    assert_eq!(receipt(&db, goal), expected);
}

#[tokio::test]
async fn no_measurement_and_a_failed_call_differ_from_a_reported_zero() {
    let db = db_init("receipt_zero", &["alpha"]);
    let s = store(&db, 1).await;
    let goal = open_goal(&s, "alpha", "count", None).await;
    let empty = receipt(&db, goal);
    assert_eq!(
        empty,
        json!({"tokens":null, "tokens_at_least":false, "cost":null, "at_least":false, "missing_price":[],
        "missing_sessions":[], "missing_tokens":[], "failed_calls":0})
    );
    let id = runs(&s, goal, &["count"]).await[0];
    let o = owner(&db).await;
    let insert = "INSERT INTO public.model_calls (agent_id, purpose, run_id, model, usage, started_at, duration_ms, failed)
        VALUES ('alpha','turn',$1,'test',$2,now(),1,$3)";
    let all_zero = json!({"prompt_tokens":0, "completion_tokens":0, "total_tokens":0,
        "prompt_tokens_details":{"cached_tokens":0,"cache_write_tokens":0}, "missing_tokens":[], "cost":0});
    o.execute(insert, &[&id, &all_zero, &false]).await.unwrap();
    let zero = receipt(&db, goal);
    assert_eq!(zero["cost"], 0);
    assert_eq!(zero["tokens"], 0);
    assert_eq!(zero["at_least"], false);
    assert_eq!(zero["missing_tokens"], json!([]));
    let input = open_goal(&s, "alpha", "input only", None).await;
    let input_id = runs(&s, input, &["input"]).await[0];
    let input_usage = json!({"prompt_tokens":0,"total_tokens":0,"missing_tokens":["output","cache_read","cache_write"]});
    o.execute(insert, &[&input_id, &input_usage, &false])
        .await
        .unwrap();
    let input_only = receipt(&db, input);
    assert_eq!(input_only["tokens"], 0);
    assert_eq!(input_only["missing_tokens"], json!([input_id]));
    assert_eq!(input_only["cost"], Value::Null);
    let next = open_goal(&s, "alpha", "retry", None).await;
    let ids = runs(&s, next, &["first", "second"]).await;
    o.execute(insert, &[&ids[0], &None::<Value>, &true])
        .await
        .unwrap();
    o.execute(
        insert,
        &[&ids[1], &json!({"cost":null,"total_tokens":null}), &false],
    )
    .await
    .unwrap();
    let partial = receipt(&db, next);
    assert_eq!(partial["tokens"], Value::Null);
    assert_eq!(partial["cost"], Value::Null);
    assert_eq!(partial["at_least"], false);
    assert_eq!(partial["failed_calls"], 1);
    assert_eq!(partial["missing_tokens"], json!([ids[1]]));

    let usage = json!({"total_tokens":5,"cost":0.12});
    for _ in 0..2 {
        o.execute(insert, &[&ids[0], &usage, &false]).await.unwrap();
    }
    let retried = receipt(&db, next);
    assert_eq!(retried["tokens"], 10);
    assert_eq!(retried["cost"], json!(0.24));
    assert_eq!(retried["at_least"], true);
    assert_eq!(retried["failed_calls"], 1);
    assert_eq!(retried["missing_tokens"], json!([ids[1]]));
    assert_eq!(receipt(&db, next), retried);
}

#[tokio::test]
async fn a_partial_total_and_a_price_only_call_keep_their_known_amounts() {
    let db = db_init("receipt_parts", &["alpha"]);
    let s = store(&db, 1).await;
    let goal = open_goal(&s, "alpha", "parts", None).await;
    let ids = runs(
        &s,
        goal,
        &["partial", "price only", "output only", "cache only"],
    )
    .await;
    let partial = json!({"prompt_tokens":7,"completion_tokens":2,"total_tokens":9,"cost":1,
        "prompt_tokens_details":{"cached_tokens":3},"missing_tokens":["cache_write"]});
    let o = owner(&db).await;
    let insert = "INSERT INTO public.model_calls (agent_id, purpose, run_id, model, usage, started_at, duration_ms, failed)
        VALUES ('alpha','turn',$1,'test',$2,now(),1,false)";
    for (run, usage) in ids.iter().zip([
        partial,
        json!({"cost":2}),
        json!({"output_tokens":1,"cost":0}),
        json!({"total_tokens":7,"cost":0,"missing_tokens":["input","output"],
            "prompt_tokens_details":{"cached_tokens":3,"cache_write_tokens":4}}),
    ]) {
        o.execute(insert, &[run, &usage]).await.unwrap();
    }
    let mut expected = ids;
    expected.sort_unstable();
    assert_eq!(
        receipt(&db, goal),
        json!({"tokens":17, "tokens_at_least":true, "cost":3, "at_least":false, "missing_price":[],
        "missing_sessions":[], "missing_tokens":expected, "failed_calls":0})
    );

    let details = json!({"cached_tokens":12,"cache_write_tokens":4});
    for (name, usage, tokens, complete) in [
        (
            "cache",
            json!({"prompt_tokens_details":details}),
            Some(16),
            false,
        ),
        (
            "cache and output",
            json!({"completion_tokens":3,"prompt_tokens_details":details}),
            Some(19),
            false,
        ),
        (
            "full prompt",
            json!({"prompt_tokens":32,"completion_tokens":3,"prompt_tokens_details":details}),
            Some(35),
            true,
        ),
        (
            "hit and miss",
            json!({"prompt_cache_hit_tokens":6,"prompt_cache_miss_tokens":4}),
            Some(6),
            false,
        ),
        (
            "miss only",
            json!({"prompt_cache_miss_tokens":4}),
            None,
            false,
        ),
        (
            "overlapping counts",
            json!({"prompt_tokens":4,"completion_tokens":2,
            "prompt_tokens_details":{"cached_tokens":3,"cache_write_tokens":5}}),
            Some(6),
            true,
        ),
    ] {
        let goal = open_goal(&s, "alpha", name, None).await;
        let run = runs(&s, goal, &[name]).await[0];
        o.execute(insert, &[&run, &usage]).await.unwrap();
        let result = receipt(&db, goal);
        assert_eq!(result["tokens"], json!(tokens), "{name}");
        assert_eq!(
            result["tokens_at_least"],
            json!(tokens.is_some() && !complete),
            "{name}"
        );
        assert_eq!(
            result["missing_tokens"],
            if complete { json!([]) } else { json!([run]) }
        );
    }
}

#[tokio::test]
async fn a_background_summary_counts_only_for_the_goal_it_summarizes() {
    let db = db_init("receipt_summary", &["alpha"]);
    let s = store(&db, 1).await;
    let goal = open_goal(&s, "alpha", "long history", None).await;
    let other = open_goal(&s, "alpha", "unrelated", None).await;
    let o = owner(&db).await;
    let mut turns = Vec::new();
    for size in [72_000, 10] {
        let turn: Uuid = o.query_one("INSERT INTO talk.turns (turn_id, agent_id, conversation_id, state, model, reasoning_effort, ended_at)
            SELECT gen_random_uuid(), agent, conversation_id, 'complete', 'test', 'medium', now()
            FROM goals.goals WHERE goal_id = $1 RETURNING turn_id", &[&goal.0]).await.unwrap().get(0);
        turns.push(turn);
        o.execute("INSERT INTO talk.messages (uid, source, agent_id, role, scope, content, content_sha256, ts, turn_id, speaker)
            VALUES ($1::uuid::text, 'agent', 'alpha', 'assistant', 'agent', repeat('a', $2), 'x', now(), $1, 'agent')", &[&turn, &size]).await.unwrap();
        o.execute("INSERT INTO public.model_calls (agent_id, purpose, turn_id, model, usage, started_at, duration_ms, failed)
            VALUES ('alpha','goal_turn',$1,'test','{\"total_tokens\":1,\"cost\":0}',now(),1,false)", &[&turn]).await.unwrap();
    }
    let magpie = Magpie::start(vec![crate::magpie::Reply::Stream(
        vec!["A short summary.".into()],
        Some(json!({"total_tokens":41,"cost":0.14})),
    )]);
    let _core = Core::start(&db, &magpie);
    tokio::time::timeout(std::time::Duration::from_secs(30), async {
        while o
            .query_opt("SELECT 1 FROM memory.summaries LIMIT 1", &[])
            .await
            .unwrap()
            .is_none()
        {
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("the background summary was not stored");
    let summaries = o
        .query(
            "SELECT turn_id, run_id FROM public.model_calls WHERE purpose = 'summary'",
            &[],
        )
        .await
        .unwrap();
    assert_eq!(summaries.len(), 1);
    assert_eq!(summaries[0].get::<_, Option<Uuid>>(0), Some(turns[0]));
    assert_eq!(summaries[0].get::<_, Option<Uuid>>(1), None);
    o.execute("INSERT INTO public.model_calls (agent_id, purpose, model, usage, started_at, duration_ms, failed)
        VALUES ('alpha','summary','test','{\"total_tokens\":999,\"cost\":99}',now(),1,false)", &[]).await.unwrap();
    let result = receipt(&db, goal);
    assert_eq!(result["tokens"], 43);
    assert_eq!(result["cost"], json!(0.14));
    assert_eq!(receipt(&db, other)["tokens"], Value::Null);
}

#[tokio::test]
async fn reassignment_during_receipts_keeps_other_goals_and_their_own_costs() {
    let db = db_init("receipt_move", &["alpha", "beta", "gamma"]);
    let s = store(&db, 3).await;
    let stable = open_goal(&s, "alpha", "unchanged", None).await;
    let moved = open_goal(&s, "beta", "moving", None).await;
    let peer = open_goal(&s, "beta", "also unchanged", None).await;
    let mut o = owner(&db).await;
    let call = "WITH t AS (INSERT INTO talk.turns(turn_id,agent_id,conversation_id,state,model,reasoning_effort,ended_at)
        SELECT gen_random_uuid(),agent,conversation_id,'complete','test','medium',now() FROM goals.goals WHERE goal_id=$1 RETURNING agent_id,turn_id)
        INSERT INTO public.model_calls(agent_id,purpose,turn_id,model,usage,started_at,duration_ms,failed)
        SELECT agent_id,'goal_turn',turn_id,'test',jsonb_build_object('total_tokens',$2::int,'cost',$2::int),now(),1,false FROM t";
    for (goal, cost) in [(stable, 11), (moved, 22), (peer, 33)] {
        assert_eq!(o.execute(call, &[&goal.0, &cost]).await.unwrap(), 1);
    }
    let model = Magpie::start(vec![]);
    let core = Core::start(&db, &model);
    let tx = o.transaction().await.unwrap();
    tx.batch_execute("LOCK TABLE public.model_calls IN ACCESS EXCLUSIVE MODE")
        .await
        .unwrap();
    // The first group waits on the cost table while the second group's keeper changes.
    let change = async {
        let waiting = "SELECT EXISTS(SELECT FROM pg_locks
            WHERE relation = 'public.model_calls'::regclass AND NOT granted
              AND pg_backend_pid() = ANY(pg_blocking_pids(pid)))";
        tokio::time::timeout(std::time::Duration::from_secs(5), async {
            while !tx.query_one(waiting, &[]).await.unwrap().get::<_, bool>(0) {
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
        let reassign = "WITH c AS (
            INSERT INTO talk.conversations (conversation_id, agent_id, kind, system_prompt)
            VALUES (gen_random_uuid(), 'gamma', 'goal', 'Test') RETURNING conversation_id)
            UPDATE goals.goals SET agent = 'gamma', conversation_id = c.conversation_id
            FROM c WHERE goal_id = $1";
        assert_eq!(tx.execute(reassign, &[&moved.0]).await.unwrap(), 1);
        assert_eq!(tx.execute(call, &[&moved.0, &44i32]).await.unwrap(), 1);
        tx.commit().await.unwrap();
    };
    let path = "/goals/items?kind=goal";
    let (first, ()) = tokio::join!(api_get(&core, path), change);
    for (response, after) in [(first, false), (api_get(&core, path).await, true)] {
        assert_eq!(response.status(), 200);
        let list: Value = response.json().await.unwrap();
        let items = list["items"].as_array().unwrap();
        assert_eq!(items.len(), 3);
        let item = |g: GoalId| {
            items
                .iter()
                .find(|row| row["id"] == g.0.to_string())
                .unwrap()
        };
        for (g, cost) in [(stable, 11), (peer, 33)] {
            assert_eq!(
                item(g)["goal"]["receipt"]["cost"].as_f64(),
                Some(f64::from(cost))
            );
        }
        let target = item(moved);
        if after {
            assert_eq!(target["agent"], "gamma");
            assert_eq!(target["goal"]["receipt"]["cost"].as_f64(), Some(44.0));
        } else {
            assert_eq!(target["agent"], "beta");
            assert!(target["goal"].get("receipt").is_none());
        }
    }
}
