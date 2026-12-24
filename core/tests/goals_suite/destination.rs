use crate::{
    db_init,
    magpie::Magpie,
    open_goal, owner,
    server::{Core, TOKEN},
    store, tmp_dir,
};
use lina_core::permissions::floor::POST_PUBLISH;
use serde_json::json;
use std::{fs, os::unix::fs::PermissionsExt};
use uuid::Uuid;

const CLOSE: &str = "UPDATE goals.goals SET state='done',state_why='person',state_at=now(),changed_at=now() WHERE goal_id=$1";
const MOVE: &str = "WITH c AS (INSERT INTO talk.conversations(conversation_id,agent_id,kind,system_prompt) VALUES(gen_random_uuid(),'beta','goal','Test') RETURNING conversation_id) UPDATE goals.goals SET agent='beta',conversation_id=c.conversation_id FROM c WHERE goal_id=$1";

#[tokio::test]
async fn fresh_delivery_and_lost_ack_follow_the_original_goal() {
    let db = db_init("goal_delivery", &["alpha", "beta"]);
    let s = store(&db, 3).await;
    let mut o = owner(&db).await;
    let goal = open_goal(&s, "alpha", "Check delivery", None).await.0;
    let other = open_goal(&s, "alpha", "Check address", None).await.0;
    let other_goal = lina_core::goals::GoalId(other);
    let conversation: Uuid = o
        .query_one(
            "SELECT conversation_id FROM goals.goals WHERE goal_id=$1",
            &[&other],
        )
        .await
        .unwrap()
        .get(0);
    let key = format!("question:{conversation}:clarify:address");
    let mut question = crate::new_todo(Some(other_goal), None, "Which address?");
    question.opened_by = lina_core::goals::OpenedBy::Agent;
    question.once_key = Some(&key);
    crate::open_todo(&s, "alpha", question).await.unwrap();
    let mut request = crate::new_todo(Some(other_goal), None, "Approve publication?");
    request.opened_by = lina_core::goals::OpenedBy::Agent;
    request.judgement = true;
    let options = ["approve".into(), "reject".into()];
    request.options = &options;
    let approval = crate::open_todo(&s, "alpha", request).await.unwrap();
    s.scoped(&lina_core::store::AgentId::new("alpha"), async |tx| {
        lina_core::goals::todo_approval(tx, approval, POST_PUBLISH, &json!({"target":"address"}))
            .await
    })
    .await
    .unwrap();
    let snapshot = async |client: &tokio_postgres::Client| -> serde_json::Value {
        client.query_one("SELECT jsonb_build_array(to_jsonb(g), (SELECT jsonb_agg(t ORDER BY t.todo_id) FROM goals.todos t WHERE t.goal_id=g.goal_id)) FROM goals.goals g WHERE goal_id=$1", &[&other]).await.unwrap().get(0)
    };
    let before = snapshot(&o).await;
    assert_eq!(before[1].as_array().unwrap().len(), 2);
    let dir = tmp_dir("goal_delivery");
    let script = dir.join("engine");
    fs::write(
        &script,
        format!(
            "#!/bin/sh\nexec '{}' '{d}/env' '{d}/pids' hello '{d}/record'\n",
            env!("CARGO_BIN_EXE_engine-stand-in"),
            d = dir.display()
        ),
    )
    .unwrap();
    fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).unwrap();
    let m = Magpie::start(vec![]);
    let core = Core::start_with_args(&db, &m, &["--engine", script.to_str().unwrap()]);
    let origin = core.agents.strip_suffix("/agents").unwrap();
    let post = |target: Uuid, id: Uuid| {
        lina_core::http_client::new().post(format!("{origin}/goals/items/{target}/talk")).header("x-lina-token",TOKEN).header("x-lina-client","web").json(&json!({"id":id,"expected_agent":"alpha","parts":[{"type":"text","text":"probe1491"}]}))
    };
    let check = |req: reqwest::RequestBuilder, code: u16, word: &'static str| async move {
        let r = req.send().await.unwrap();
        let status = r.status().as_u16();
        let body = r.text().await.unwrap();
        assert_eq!(status, code, "{body}");
        assert!(body.contains(word), "{body}");
        body
    };
    let used = Uuid::new_v4();
    o.execute("INSERT INTO talk.turns(turn_id,agent_id,conversation_id,state,model,reasoning_effort) SELECT $1,agent,conversation_id,'complete','test-model','medium' FROM goals.goals WHERE goal_id=$2",&[&used,&goal]).await.unwrap();
    check(post(goal, used), 409, "id_in_use").await;
    let id = Uuid::new_v4();
    let conv: Uuid = o
        .query_one(
            "SELECT conversation_id FROM goals.goals WHERE goal_id=$1",
            &[&goal],
        )
        .await
        .unwrap()
        .get(0);
    check(post(goal, id), 200, "event: done").await;
    check(post(other, id), 409, "id_in_use").await;
    check(post(goal, id), 200, "duplicate").await;
    assert_eq!(snapshot(&o).await, before);
    let tx = o.transaction().await.unwrap();
    tx.execute(CLOSE, &[&other]).await.unwrap();
    let pending = tokio::spawn(check(post(other, Uuid::new_v4()), 409, "goal_unavailable"));
    tokio::time::timeout(std::time::Duration::from_secs(5),async {while !tx.query_one("SELECT EXISTS(SELECT FROM pg_stat_activity WHERE pg_backend_pid()=ANY(pg_blocking_pids(pid)))",&[]).await.unwrap().get::<_,bool>(0){tokio::task::yield_now().await;}}).await.unwrap();
    tx.commit().await.unwrap();
    pending.await.unwrap();
    check(post(other, Uuid::new_v4()), 409, "goal_unavailable").await;
    o.execute(MOVE, &[&goal]).await.unwrap();
    check(post(goal, Uuid::new_v4()), 409, "goal_unavailable").await;
    for _ in 0..2 {
        let reply = check(post(goal, id), 200, "duplicate").await;
        assert!(reply.contains(&conv.to_string()));
        o.execute(CLOSE, &[&goal]).await.unwrap();
    }
    let agents:Vec<String>=o.query("SELECT agent_id FROM talk.messages WHERE speaker='owner' AND content::text LIKE '%probe1491%'",&[]).await.unwrap().iter().map(|r|r.get(0)).collect();
    let engine = fs::read_to_string(dir.join("record.sent")).unwrap();
    let count = engine.lines().filter(|l| l.contains("probe1491")).count();
    println!(
        "goal-proof owner_rows={agents:?} engine={count} closed=409 locked_close=409 moved=409 wrong_target=409 duplicates=3 other_cards=unchanged"
    );
    assert_eq!(agents, ["alpha"]);
    assert_eq!(count, 1);
}
