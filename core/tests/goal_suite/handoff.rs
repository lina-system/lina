use std::sync::mpsc::channel;

use crate::common::*;

const PART: &str = "Look up vendors";

fn session(req: &Request) -> &'static str {
    let offered = |n: &str| {
        req.body["tools"]
            .as_array()
            .is_some_and(|t| t.iter().any(|x| x["function"]["name"] == n))
    };
    if !offered("plan") {
        "app"
    } else {
        let opening = content(&req.body["messages"][0]);
        ["alpha", "gamma", "delta"]
            .into_iter()
            .find(|a| opening.contains(&format!("You are {a}, a LINA agent.")))
            .unwrap_or("beta")
    }
}
fn asked_of(m: &Magpie, of: &str) -> Vec<Request> {
    m.requests()
        .into_iter()
        .filter(|r| session(r) == of)
        .collect()
}
fn part() -> Value {
    json!({"title": PART, "purpose": "Find five chair vendors", "done_when": "vendors.md lists five vendors", "proof": [{"kind": "file", "what": "the file the result names"}], "kind": "other", "brief": "Find five chair vendors."})
}
fn handing(agent: &str) -> Value {
    let mut part = part();
    part["agent"] = json!(agent);
    json!({"add": [part]})
}
/// The last agent of a chain plans the part itself: a goal with no task reads running, and the core wakes it again.
fn doing_it() -> Reply {
    call("plan", json!({"add": [part()]}))
}
async fn settled_agent(s: &Store, agent: &str) -> bool {
    let q = "SELECT NOT EXISTS (SELECT FROM talk.turns WHERE state IN ('queued', 'running'))";
    sq1(s, agent, q, &[]).await
}
fn count_cards(history: &[Value], item: Uuid) -> usize {
    let card = json!({"kind": "item", "id": item.to_string()});
    history.iter().filter(|m| m["ref"] == card).count()
}
async fn start_handoff(
    name: &str,
    extra: Vec<(&'static str, Reply)>,
) -> (Database, Store, Magpie, Core) {
    start_chain(name, &["alpha", "beta"], extra).await
}
async fn start_chain(
    name: &str,
    agents: &[&str],
    extra: Vec<(&'static str, Reply)>,
) -> (Database, Store, Magpie, Core) {
    let (db, s) = store_agents(name, agents).await;
    let open = gopen(
        "Buy chairs",
        "Chairs to sit on",
        "Have beta look up five vendors.",
    );
    let mut replies = vec![("app", open), ("app", text("The goal is open."))];
    replies.extend(extra);
    let m = Magpie::keyed(session, replies);
    let core = driver(&db, &m);
    talk(&core, "Buy chairs, and have beta look up five vendors.").await;
    (db, s, m, core)
}

#[tokio::test]
async fn the_first_goal_waits_for_the_handed_part_and_goes_on_when_it_is_done() {
    let own = json!({"add": [{"title": "Read the vendor sites", "purpose": "Read what the vendors publish", "done_when": r#"{"nonempty_files":["vendors.md"]}"#, "proof": [{"kind": "file", "what": "vendors.md"}], "kind": "other", "brief": "Write vendors.md."}]});
    let (beta_plan, gate) = held("plan", own);
    let line = "Five vendors are in vendors.md.";
    let res = "result: done\nstands: Five vendors are listed.\nnext: Pick one.\nartifacts: vendors.md\nproof 1: vendors.md\n\nSee the file.";
    let replies = vec![
        ("alpha", call("plan", handing("beta"))),
        ("alpha", text("I handed the vendor look-up to beta.")),
        ("beta", beta_plan),
        ("beta", text("One look-up is planned.")),
        ("beta", done(line)),
        ("beta", text("My part is done.")),
        ("alpha", done("The vendors are listed.")),
        ("alpha", text("The goal is done.")),
    ];
    let (_db, s, m, core) = start_handoff("handoff_done", replies).await;
    let (_, token) = invite_join(&s, "box").await;
    let runner = Runner::engine(&core, &token);
    assert!(runner.poll().await.is_none());

    let woken = async || {
        asked_of(&m, "beta").len() == 1
            && asked_of(&m, "alpha").len() == 2
            && settled_agent(&s, "alpha").await
    };
    until("alpha's plan turn did not end with beta woken", woken).await;
    let goal: Uuid = sq1(
        &s,
        "alpha",
        "SELECT goal_id FROM goals.goals WHERE agent = 'alpha'",
        &[],
    )
    .await;
    let task: Uuid = sq1(
        &s,
        "alpha",
        "SELECT task_id FROM goals.tasks WHERE doer = 'beta'",
        &[],
    )
    .await;
    let l_sql = "SELECT goal_id FROM goals.goals WHERE agent = 'beta' AND state = 'open'";
    let linked: Uuid = sq1(&s, "beta", l_sql, &[]).await;
    let c_sql = "SELECT task_id FROM goals.goals WHERE agent = 'beta'";
    assert_eq!(sq1::<Uuid>(&s, "beta", c_sql, &[]).await, task);
    let exp_r = [json!({"tasks": [{"n": 1, "title": PART, "goal": linked}]})];
    assert_eq!(tool_results(&asked_of(&m, "alpha")[1]), exp_r);
    let d_beta = content(&asked_of(&m, "beta")[0].body["messages"][1]);
    let exp_b = [
        "Direction: Find five chair vendors.\nHanded by: alpha\nStand: running",
        "Decided:\n- vendors.md lists five vendors",
        "- The result brings as proof: file: the file the result names",
    ];
    assert_contains_all(&d_beta, &exp_b);
    assert_eq!(cards(&core, linked).await, 1);
    let waiting = stand(&s, GoalId(goal)).await;
    assert_eq!(waiting.reading, Reading::Waiting);
    assert_eq!(waiting.detail, [format!("beta: {PART}")]);
    let talked = item_talk(&core, goal).await;
    let handed = "I handed the vendor look-up to beta.";
    assert!(talked.iter().any(|x| content(x) == handed), "{talked:?}");

    let unread = "SELECT count(*) FROM talk.notices WHERE read_at IS NULL";
    let before = sq1::<i64>(&s, "beta", unread, &[]).await;
    gate.send(()).unwrap();
    let given = runner.take().await;
    runner.upload(&given, "vendors.md", b"Five vendors.").await;
    runner.exit(&given, res).await;
    let s_sql = "SELECT state FROM goals.goals WHERE agent = 'alpha'";
    until("alpha did not end its goal", async || {
        sq1::<String>(&s, "alpha", s_sql, &[]).await == "done"
            && asked_of(&m, "alpha").len() == 4
            && settled_agent(&s, "alpha").await
            && settled_agent(&s, "beta").await
    })
    .await;
    let hsql = "SELECT unnest(ARRAY[t.state, t.line, (SELECT count(*) FROM goals.runs r WHERE r.task_id = t.task_id)::text]) FROM goals.tasks t WHERE t.doer = 'beta'";
    assert_eq!(
        scol1::<String>(&s, "alpha", hsql, &[]).await,
        ["done", line, "0"]
    );
    let rsql = "SELECT concat_ws(' ', r.tool, r.state, r.verified_by) FROM goals.runs r JOIN goals.tasks t USING (task_id) JOIN goals.goals g USING (goal_id) WHERE g.agent = 'beta'";
    assert_eq!(
        scol1::<String>(&s, "beta", rsql, &[]).await,
        ["lina-engine proven core"]
    );
    let d_alpha = content(&asked_of(&m, "alpha")[2].body["messages"][1]);
    let w0 = format!("[done] done when: vendors.md lists five vendors; handed to beta: {line}");
    assert_contains_all(&d_alpha, &[&w0, "Why you are woken: decide what is next"]);

    let conv_sql = "SELECT conversation_id::text FROM talk.turns UNION SELECT conversation_id FROM talk.messages ORDER BY 1";
    let own_sql = "SELECT conversation_id::text FROM talk.conversations ORDER BY 1";
    let own: Vec<String> = scol1(&s, "alpha", own_sql, &[]).await;
    assert_eq!(own.len(), 2);
    assert_eq!(scol1::<String>(&s, "alpha", conv_sql, &[]).await, own);
    let b_sql = "SELECT conversation_id::text FROM goals.goals WHERE agent = 'beta'";
    let part: Vec<String> = scol1(&s, "beta", b_sql, &[]).await;
    assert_eq!(scol1::<String>(&s, "beta", conv_sql, &[]).await, part);
    assert!(history(&core, "/agents/beta/talk").await.is_empty());
    assert_eq!(sq1::<i64>(&s, "beta", unread, &[]).await, before);
    let shown = "SELECT last_message_at FROM world.agent_list WHERE id = 'beta'";
    assert_eq!(q1::<Option<f64>>(&s, shown, &[]).await, None);
    assert_eq!(
        q1::<i64>(&s, "SELECT count(*) FROM public.pushes", &[]).await,
        0
    );
    let beta_out = "SELECT count(*) FROM public.outgoing WHERE agent = 'beta'";
    assert_eq!(q1::<i64>(&s, beta_out, &[]).await, 0);
    let app = history(&core, "/agents/alpha/talk").await;
    let is_ans = |x: &Value| x["role"] == "assistant" && !content(x).is_empty();
    let answers: Vec<_> = app.iter().filter(|x| is_ans(x)).map(content).collect();
    assert_eq!(answers, ["The goal is open."]);
    assert_eq!((count_cards(&app, goal), count_cards(&app, linked)), (1, 1));
}

#[tokio::test]
async fn a_part_goes_only_to_another_served_agent_and_dropping_it_stops_the_linked_goal() {
    let why = "The person bought them already.";
    let replies = vec![
        ("alpha", call("plan", handing("alpha"))),
        ("alpha", call("plan", handing("gamma"))),
        ("alpha", call("plan", handing("beta"))),
        ("alpha", ver(1, "retry", "again")),
        (
            "alpha",
            call("plan", json!({"drop": [{"task": 1, "why": why}]})),
        ),
        ("alpha", text("I took the part back.")),
        ("beta", Reply::GatedCalls(Vec::new(), channel().1)),
    ];
    let (_db, s, m, _core) = start_handoff("handoff_dropped", replies).await;

    until("alpha did not drop the part", async || {
        asked_of(&m, "alpha").len() >= 6
    })
    .await;
    let results = tool_results(&asked_of(&m, "alpha")[5]);
    let [own, unknown, handed, retried, _] = results.as_slice() else {
        panic!("five results expected: {results:?}")
    };
    let own_e = "you cannot hand a part to yourself: plan it with no agent";
    assert_eq!(own["error"], own_e);
    let unk_e = "the core serves no agent 'gamma'; it serves: alpha, beta";
    assert_eq!(unknown["error"], unk_e);
    assert_eq!(handed["tasks"][0]["n"], 1);
    assert!(retried["error"].is_string(), "{retried}");
    assert_eq!(
        sq1::<i64>(&s, "alpha", "SELECT count(*) FROM goals.runs", &[]).await,
        0
    );
    let lsql =
        "SELECT concat_ws(' | ', goal_id, state, state_why) FROM goals.goals WHERE agent = 'beta'";
    let linked: Vec<String> = scol1(&s, "beta", lsql, &[]).await;
    let goal = handed["tasks"][0]["goal"].as_str().unwrap();
    assert_eq!(linked, [format!("{goal} | stopped | {why}")]);
}

#[tokio::test]
async fn a_part_titled_with_a_bucket_word_is_flagged_and_opens_no_goal() {
    let mut bucket = handing("beta");
    bucket["add"][0]["title"] = json!("Other tasks");
    let replies = vec![
        ("alpha", call("plan", bucket)),
        ("alpha", text("Nothing was handed.")),
    ];
    let (_db, s, m, _core) = start_handoff("handoff_bucket_part", replies).await;

    until("alpha did not plan", async || {
        asked_of(&m, "alpha").len() >= 2
    })
    .await;
    let results = tool_results(&asked_of(&m, "alpha")[1]);
    let flagged = "'Other tasks' names a bucket for work, not one piece of work: open a goal for each item, titled by what it does";
    assert_eq!(results.len(), 1, "{results:?}");
    assert_eq!(results[0]["error"], flagged, "{results:?}");
    let goals = "SELECT count(*) FROM goals.goals WHERE agent = 'beta'";
    assert_eq!(sq1::<i64>(&s, "beta", goals, &[]).await, 0);
}

#[tokio::test]
async fn a_linked_goal_that_stops_gives_the_first_goal_the_move_with_its_why() {
    let why = "No vendor ships here.";
    let replies = vec![
        ("alpha", call("plan", handing("beta"))),
        ("alpha", text("I handed the vendor look-up to beta.")),
        ("beta", gset("stopped", why)),
        ("beta", text("I stopped my part.")),
        ("alpha", gset("stopped", why)),
        ("alpha", text("The goal is stopped.")),
    ];
    let (_db, s, m, _core) = start_handoff("handoff_part_stopped", replies).await;

    let woke = async || asked_of(&m, "alpha").len() == 4 && settled_agent(&s, "alpha").await;
    until("alpha was not woken for the stopped part", woke).await;
    let d = content(&asked_of(&m, "alpha")[2].body["messages"][1]);
    let w0 = format!("; handed to beta, whose goal stopped: {why}");
    assert_contains_all(&d, &[&w0, "Why you are woken: decide what is next"]);
}

#[tokio::test]
async fn stopping_the_first_goal_stops_every_linked_goal_under_it() {
    let own = json!({"title": "Call the vendors", "purpose": "Ask the vendors for prices", "done_when": "RESULT.md has their prices", "proof": [{"kind": "file", "what": "the file the result names"}], "kind": "other", "brief": "Ask each vendor for a price."});
    let mut both = handing("gamma");
    both["add"].as_array_mut().unwrap().insert(0, own);
    let (beta_plan, gate) = held("plan", both);
    let replies = vec![
        ("alpha", call("plan", handing("beta"))),
        ("alpha", text("I handed the vendor look-up to beta.")),
        ("beta", beta_plan),
        ("beta", text("Both are planned.")),
        ("gamma", Reply::GatedCalls(Vec::new(), channel().1)),
    ];
    let (_db, s, m, _core) =
        start_chain("handoff_stopped", &["alpha", "beta", "gamma"], replies).await;

    let ended = async || asked_of(&m, "alpha").len() == 2 && settled_agent(&s, "alpha").await;
    until("alpha's plan turn did not end", ended).await;
    let asql = "SELECT goal_id FROM goals.goals WHERE agent = 'alpha' AND task_id IS NULL";
    let goal: Uuid = sq1(&s, "alpha", asql, &[]).await;
    gate.send(()).unwrap();
    let rsql = "SELECT state FROM goals.runs";
    until("beta's own task was not queued", async || {
        asked_of(&m, "beta").len() == 2
            && settled_agent(&s, "beta").await
            && scol1::<String>(&s, "beta", rsql, &[]).await == ["queued"]
    })
    .await;

    let why = "The person cancelled the order.";
    let ok = scoped(&s, "alpha", async |tx| {
        goals::goal_stop(tx, GoalId(goal), why).await
    })
    .await;
    assert!(ok);
    let gsql =
        "SELECT concat_ws(' | ', agent, state, state_why) FROM goals.goals ORDER BY created_at";
    let goals: Vec<String> = scol1(&s, "alpha", gsql, &[]).await;
    let exp = ["alpha", "beta", "gamma"].map(|a| format!("{a} | stopped | {why}"));
    assert_eq!(goals, exp);
    assert_eq!(scol1::<String>(&s, "beta", rsql, &[]).await, ["cancelled"]);
    let told = "SELECT agent || ' ' || kind FROM public.outgoing ORDER BY agent";
    assert_eq!(
        scol1::<String>(&s, "alpha", told, &[]).await,
        ["alpha goal_end"]
    );
}

/// No agent of the chain is woken again once every scripted turn has ended.
async fn rests(m: &Magpie, scripted: usize) {
    passes().await;
    let asked = m.requests().iter().filter(|r| session(r) != "app").count();
    assert_eq!(asked, scripted, "an agent of the chain was woken again");
}

const COUNT_GOALS: &str = "SELECT count(*) FROM goals.goals";
const COUNT_TASKS: &str = "SELECT count(*) FROM goals.tasks";

#[tokio::test]
async fn a_part_cannot_go_back_up_the_chain_it_came_down() {
    let replies = vec![
        ("alpha", call("plan", handing("beta"))),
        ("alpha", text("I handed the vendor look-up to beta.")),
        ("beta", call("plan", handing("gamma"))),
        ("beta", text("I handed it on to gamma.")),
        ("gamma", call("plan", handing("beta"))),
        ("gamma", call("plan", handing("alpha"))),
        ("gamma", doing_it()),
        ("gamma", text("I will do it myself.")),
    ];
    let agents = ["alpha", "beta", "gamma"];
    let scripted = replies.len();
    let (_db, s, m, _core) = start_chain("handoff_back_up", &agents, replies).await;

    let ended = async || asked_of(&m, "gamma").len() == 4 && settled_agent(&s, "gamma").await;
    until("gamma's plan turns did not end", ended).await;
    let results = tool_results(&asked_of(&m, "gamma")[2]);
    let back = |a: &str| {
        format!(
            "'{a}' handed this goal's work down to you, directly or through others, so a part cannot go back to it: plan the part with no agent, or hand it to an agent outside this chain"
        )
    };
    let exp = ["beta", "alpha"].map(|a| json!({"error": back(a)}));
    assert_eq!(results, exp);
    assert_eq!(sq1::<i64>(&s, "alpha", COUNT_GOALS, &[]).await, 3);
    assert_eq!(sq1::<i64>(&s, "alpha", COUNT_TASKS, &[]).await, 3);
    rests(&m, scripted).await;
}

#[tokio::test]
async fn a_chain_goes_three_hand_offs_deep_and_no_further() {
    let replies = vec![
        ("alpha", call("plan", handing("beta"))),
        ("alpha", text("I handed the vendor look-up to beta.")),
        ("beta", call("plan", handing("gamma"))),
        ("beta", text("I handed it on to gamma.")),
        ("gamma", call("plan", handing("delta"))),
        ("gamma", text("I handed it on to delta.")),
        ("delta", call("plan", handing("epsilon"))),
        ("delta", doing_it()),
        ("delta", text("I will do it myself.")),
    ];
    let agents = ["alpha", "beta", "gamma", "delta", "epsilon"];
    let scripted = replies.len();
    let (_db, s, m, _core) = start_chain("handoff_deep", &agents, replies).await;

    let ended = async || asked_of(&m, "delta").len() == 3 && settled_agent(&s, "delta").await;
    until("delta's plan turn did not end", ended).await;
    let exp = json!({"error": "this goal is already 3 hand-offs down from the first goal, and a chain goes at most 3: plan the part with no agent"});
    assert_eq!(tool_results(&asked_of(&m, "delta")[1]), [exp]);
    for hand in ["beta", "gamma"] {
        let results = tool_results(&asked_of(&m, hand)[1]);
        assert_eq!(results[0]["tasks"][0]["n"], 1, "{hand}: {results:?}");
    }
    assert_eq!(sq1::<i64>(&s, "alpha", COUNT_GOALS, &[]).await, 4);
    assert_eq!(sq1::<i64>(&s, "alpha", COUNT_TASKS, &[]).await, 4);
    let e_sql = "SELECT count(*) FROM goals.goals WHERE agent = 'epsilon'";
    assert_eq!(sq1::<i64>(&s, "alpha", e_sql, &[]).await, 0);
    rests(&m, scripted).await;
}
