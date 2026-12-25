//! A remember or rule call holds the person's words in its arguments: forgetting what they rest on empties them.

use super::*;

const FORGOTTEN: &str = "This item was forgotten.";

/// The arguments of a call as a request carries them, and the result that follows it.
pub(super) fn pair(req: &Request, id: &str) -> (Value, String) {
    let msgs = arr(&req.body["messages"]);
    let (at, call) = msgs
        .iter()
        .enumerate()
        .find_map(|(at, m)| {
            let calls = m["tool_calls"].as_array()?;
            Some((at, calls.iter().find(|c| c["id"] == id)?))
        })
        .unwrap_or_else(|| panic!("no call {id} in {msgs:?}"));
    let result = msgs[at + 1..]
        .iter()
        .take_while(|m| m["role"] == "tool")
        .find(|m| m["tool_call_id"] == id)
        .unwrap_or_else(|| panic!("no result after call {id} in {msgs:?}"));
    let args = serde_json::from_str(vs(&call["function"], "arguments")).unwrap();
    (args, text_of(result))
}

pub(super) fn emptied(req: &Request, id: &str) {
    assert_eq!(pair(req, id), (json!({}), FORGOTTEN.to_owned()), "{id}");
}

/// The words are in no saved session line, in the arguments of no stored call, and nowhere in the request but its system
/// prompt, which names a rule that still stands.
pub(super) async fn gone_from_calls(db: &Database, req: &Request, words: &str) {
    let lines: Vec<String> = db_col(db, "SELECT line FROM talk.session_lines").await;
    lacks! { &lines.join("\n"); words };
    let calls: Vec<String> = db_col(
        db,
        "SELECT tool_calls::text FROM talk.messages WHERE tool_calls IS NOT NULL",
    )
    .await;
    lacks! { &calls.join("\n"); words };
    let sent: Vec<String> = arr(&req.body["messages"])
        .iter()
        .filter(|m| m["role"] != "system")
        .map(Value::to_string)
        .collect();
    lacks! { &sent.join("\n"); words };
}

/// The arguments of a call as the store holds them.
pub(super) async fn stored_args(db: &Database, id: &str) -> Value {
    let args: String = db_one(db, &format!("SELECT c #>> '{{function,arguments}}' FROM talk.messages, jsonb_array_elements(tool_calls) AS c WHERE c ->> 'id' = '{id}'")).await;
    serde_json::from_str(&args).unwrap()
}

/// The two forgets, by the words of the line or of the person's message.
const LINE: &str = "SELECT f.outcome FROM memory.lines AS l, memory.forget_line(l.line_id, $1, 'owner', NULL) AS f WHERE l.text = $2";
const MESSAGE: &str = "SELECT f.outcome FROM talk.messages AS m, talk.forget_message(m.uid, $1, 'owner') AS f WHERE m.speaker = 'owner' AND strpos(m.content, $2) > 0";

/// Forgets from another conversation of `agent`'s, one that has no engine.
async fn forget_as(own: &Client, agent: &str, forget: &str, text: &str) {
    let (conv, turn) = (uuid::Uuid::new_v4(), uuid::Uuid::new_v4());
    own.execute("INSERT INTO talk.conversations (conversation_id, agent_id, kind, system_prompt) VALUES ($1, $2, 'goal', 'x')", &[&conv, &agent]).await.unwrap();
    own.execute("INSERT INTO talk.turns (turn_id, agent_id, conversation_id, state, model, reasoning_effort) VALUES ($1, $3, $2, 'running', 'x', 'low')", &[&turn, &conv, &agent]).await.unwrap();
    let order: i64 = own
        .query_one(
            "INSERT INTO talk.messages (uid, source, agent_id, session_id, conversation_id, turn_id, role, speaker, grade, scope, content, content_sha256, ts)
             VALUES ('order:' || $1::text, 'agent', $3, $1::text, $1::text, $2, 'user', 'owner', 'owner', 'agent', 'Forget it.', 'x', now()) RETURNING message_id",
            &[&conv.to_string(), &turn, &agent],
        )
        .await
        .unwrap()
        .get(0);
    own.batch_execute(&format!(
        "BEGIN; SET LOCAL ROLE lina_app; SELECT set_config('lina.agent_id', '{agent}', true);"
    ))
    .await
    .unwrap();
    let outcome: String = own
        .query_one(forget, &[&order, &text])
        .await
        .unwrap()
        .get(0);
    own.batch_execute("COMMIT").await.unwrap();
    assert_eq!(outcome, "forgotten");
}

#[tokio::test]
async fn forgetting_a_message_empties_the_calls_made_from_it_and_no_other() {
    const GONE: &str = "The person keeps zither strings in the attic.";
    const MOVED: &str = "The person moved the zither strings to the cellar.";
    let (db, _, core) = start_alpha(
        "talk_forget_args_message",
        rs! {
            rcalls! {
                "call_keep" => remember {"text": GONE};
                "call_refused" => remember {"text": GONE, "replaces": "12"};
            },
            says("Kept."),
        },
    );
    say_ok(&core, "I keep zither strings in the attic.").await;
    drop(core);
    let said: String = db_one(
        &db,
        "SELECT 'msg:' || uid FROM talk.messages WHERE role = 'user' AND speaker = 'owner'",
    )
    .await;
    let old: String = db_one(&db, "SELECT 'line:' || line_id FROM memory.lines").await;

    let (m, core) = run(
        &db,
        rs! {
            rcall!("call_moved", remember {"text": MOVED, "replaces": &old}), says("Noted."),
            rcall!("call_forget", forget {"refs": [&said]}), says("Gone."),
        },
    );
    say_ok(&core, "I moved the zither strings to the cellar.").await;
    say_ok(&core, &format!("Forget {said}.")).await;
    let same_turn = m.requests().pop().unwrap();
    gone_from_calls(&db, &same_turn, GONE).await;
    drop(core);
    let (m, core) = run(&db, rs! { says("Still here.") });
    say_ok(&core, "Go on.").await;
    let after_restart = m.requests().pop().unwrap();

    for req in [&same_turn, &after_restart] {
        emptied(req, "call_keep");
        emptied(req, "call_refused");
        let (args, result) = pair(req, "call_moved");
        assert_eq!(args, json!({"text": MOVED, "replaces": &old}));
        has! { &result; "\"kept\"", &old };
        lacks! { &req.body.to_string(); "in the attic" };
    }
}

#[tokio::test]
async fn forgetting_a_line_empties_the_call_in_another_agents_running_conversation() {
    forget_while_running(
        "app",
        "alpha",
        LINE,
        "Rowan keeps coral whistles in the shed.",
    )
    .await;
}

/// No goal is offered remember, so its call keeps no line, but the call and its words stay in the goal's conversation.
#[tokio::test]
async fn forgetting_a_message_empties_the_call_in_a_running_goal() {
    forget_while_running("goal", "beta", MESSAGE, "I keep coral whistles").await;
}

/// A shared line to open.
async fn dock(db: &Database) -> String {
    db_batch(db, "INSERT INTO memory.pages (slug, agent_id, type, title, compiled_truth) VALUES ('dock', '*', 'concept', 'Dock', '')").await;
    db_one(db, "INSERT INTO memory.lines (agent_id, page_slug, at, grade, text) VALUES ('*', 'dock', '2026-11-20', 'agent', 'Birch oars hang by the dock.') RETURNING 'line:' || line_id").await
}

const HOLD_DOCK: &str = "BEGIN; SELECT FROM memory.lines WHERE page_slug = 'dock' FOR UPDATE";

async fn open_waits(db: &Database) {
    until("the open to wait", || async {
        let waiting: i64 = db_cnt(db, "pg_stat_activity WHERE datname = current_database() AND wait_event_type = 'Lock' AND query LIKE '%memory.reads%'").await;
        (waiting > 0).then_some(())
    })
    .await;
}

/// `agent` forgets while an engine of beta's, in the chat or in a goal, holds the call and waits on its next tool.
async fn forget_while_running(holder: &'static str, agent: &str, forget: &str, words: &str) {
    const KEPT: &str = "Rowan keeps coral whistles in the shed.";
    let kind = |r: &Request| match tool_names(&r.body).contains(&"plan") {
        true => "goal",
        false => "app",
    };
    let (db, _, _) = start_agents(
        &format!("talk_forget_args_{holder}"),
        &["alpha", "beta"],
        vec![],
    );
    let own = owner(&db).await;
    let dock = dock(&db).await;
    let mut replies = rs! {
        (holder, rcall!("call_keep", remember {"text": KEPT})),
        (holder, rcall!("call_dock", open {"ref": &dock})),
        (holder, says("Checked.")),
    };
    if holder == "goal" {
        let open = json!({"title": "Check shed", "purpose": "Tidy", "direction": "Look", "expected": "Shed checked.", "how": "proceed"});
        replies.extend(
            rs! { ("app", call1("call_goal", "goal_open", open)), ("app", says("Opened.")) },
        );
    }
    let m = Magpie::keyed(kind, replies);
    let core = Core::start(&db, &m);
    let route = if holder == "goal" {
        done(&post(&core, "beta", "Open the goal.").await);
        let goal: String = db_one(&db, "SELECT goal_id::text FROM goals.goals").await;
        format!("{}/goals/items/{goal}/talk", api(&core))
    } else {
        format!("{}/agents/beta/talk", api(&core))
    };

    // The open waits for this lock, so the forget lands while beta's engine holds the call.
    own.batch_execute(HOLD_DOCK).await.unwrap();
    let turn = async {
        let words = typed("I keep coral whistles in the shed. Keep that, then check the dock.");
        let sent = client()
            .post(route)
            .header("x-lina-token", TOKEN)
            .json(&words);
        sent.send().await.unwrap().text().await.unwrap()
    };
    let forgotten = async {
        open_waits(&db).await;
        forget_as(&owner(&db).await, agent, forget, words).await;
        own.batch_execute("COMMIT").await.unwrap();
    };
    let (body, ()) = tokio::join!(turn, forgotten);
    has! { &body; "event: run.completed" };

    let held: Vec<_> = m
        .requests()
        .into_iter()
        .filter(|r| kind(r) == holder)
        .collect();
    assert_eq!(pair(&held[held.len() - 2], "call_keep").0["text"], KEPT);
    emptied(held.last().unwrap(), "call_keep");
    lacks! { &held.last().unwrap().body.to_string(); KEPT };
    gone_from_calls(&db, held.last().unwrap(), KEPT).await;
    drop(core);
    if holder == "app" {
        let (m, core) = run(&db, rs! { says("Still here.") });
        done(&post(&core, "beta", "Go on.").await);
        emptied(&m.requests()[0], "call_keep");
    }
}

/// Keeps the result of `call_keep` from being stored until the lock is given back.
const HOLD_RESULT: &str = "CREATE FUNCTION talk.hold_result() RETURNS trigger LANGUAGE plpgsql AS $$
     BEGIN IF NEW.tool_call_id = 'call_keep' THEN PERFORM pg_advisory_xact_lock(380); END IF; RETURN NEW; END $$;
     CREATE TRIGGER hold_result BEFORE INSERT ON talk.messages FOR EACH ROW EXECUTE FUNCTION talk.hold_result();
     SELECT pg_advisory_lock(380);";

/// The sessions that wait for the lock `key`, which a test holds. The core waits for locks of its own at any time.
fn waits_for(key: u32) -> String {
    format!(
        "pg_locks JOIN pg_database AS d ON d.oid = database WHERE d.datname = current_database() AND locktype = 'advisory' AND classid = 0 AND objid = {key} AND objsubid = 1 AND NOT granted"
    )
}

/// The sessions that wait for a lock of the forget which itself waits for the lock 381.
const WAITS_FOR_FORGET: &str = "pg_locks AS w JOIN pg_database AS d ON d.oid = w.database WHERE d.datname = current_database() AND w.locktype = 'advisory' AND NOT w.granted
    AND EXISTS (SELECT FROM pg_locks AS f WHERE f.locktype = 'advisory' AND f.classid = 0 AND f.objid = 381 AND f.objsubid = 1 AND NOT f.granted AND f.pid = ANY (pg_blocking_pids(w.pid)))";

#[tokio::test]
async fn a_forget_before_the_result_is_stored_still_empties_the_call() {
    const GONE: &str = "Rowan keeps quartz bells by the door.";
    let (db, m, core) = start_agents(
        "talk_forget_args_late",
        &["alpha", "beta"],
        rs! { rcall!("call_keep", remember {"text": GONE}), says("Kept."), says("Still here.") },
    );
    let own = owner(&db).await;
    own.batch_execute(HOLD_RESULT).await.unwrap();
    let forget = async {
        until("the result to wait", || async {
            (db_cnt(&db, &waits_for(380)).await > 0).then_some(())
        })
        .await;
        forget_as(&owner(&db).await, "alpha", LINE, GONE).await;
        own.batch_execute("SELECT pg_advisory_unlock(380)")
            .await
            .unwrap();
    };
    let (kept, ()) = tokio::join!(
        post(&core, "beta", "I keep quartz bells by the door."),
        forget
    );
    done(&kept);
    done(&post(&core, "beta", "Go on.").await);
    for next in &m.requests()[1..] {
        emptied(next, "call_keep");
        lacks! { &next.body.to_string(); GONE };
        gone_from_calls(&db, next, GONE).await;
    }
}

/// The engine sends no result of a batch before the ones ahead of it, so a slow call widens the time to the next request.
#[tokio::test]
async fn a_forget_beside_a_slower_call_of_the_batch_empties_the_call_in_the_next_request() {
    const KEPT: &str = "Rowan keeps coral whistles in the shed.";
    let (db, _, _) = start_agents("talk_forget_args_batch", &["alpha", "beta"], vec![]);
    let dock = dock(&db).await;
    let (m, core) = run(
        &db,
        rs! {
            rcalls! {
                "call_dock" => open {"ref": &dock};
                "call_keep" => remember {"text": KEPT};
            },
            says("Checked."),
        },
    );
    let own = owner(&db).await;
    own.batch_execute(HOLD_DOCK).await.unwrap();
    let forgotten = async {
        until("the line", || async {
            let kept = "memory.lines WHERE text = 'Rowan keeps coral whistles in the shed.'";
            (db_cnt(&db, kept).await > 0).then_some(())
        })
        .await;
        open_waits(&db).await;
        forget_as(&owner(&db).await, "alpha", LINE, KEPT).await;
        own.batch_execute("COMMIT").await.unwrap();
    };
    let said = "I keep coral whistles in the shed. Keep that and check the dock.";
    let (frames, ()) = tokio::join!(post(&core, "beta", said), forgotten);
    done(&frames);
    let next = &m.requests()[1];
    emptied(next, "call_keep");
    gone_from_calls(&db, next, KEPT).await;
    has! { &pair(next, "call_dock").1; "Birch oars" };
}

/// The core checks the call ahead when the forgotten line is in nothing it can compare yet: the result that names it is
/// not stored. The check of that result must still see the forget.
#[tokio::test]
async fn a_forget_seen_at_the_call_ahead_still_counts_for_a_result_stored_after_it() {
    const KEPT: &str = "Rowan keeps coral whistles in the shed.";
    let (db, _, _) = start_agents("talk_forget_args_ahead", &["alpha", "beta"], vec![]);
    let dock = dock(&db).await;
    let (m, core) = run(
        &db,
        rs! {
            rcalls! {
                "call_dock" => open {"ref": &dock};
                "call_keep" => remember {"text": KEPT};
            },
            says("Checked."),
        },
    );
    let (result, line) = (owner(&db).await, owner(&db).await);
    result.batch_execute(HOLD_RESULT).await.unwrap();
    line.batch_execute(HOLD_DOCK).await.unwrap();
    let said = "I keep coral whistles in the shed. Keep that and check the dock.";
    let (mut resp, mut body) = (send(&core, "beta", said).await, String::new());
    until("the line", || async {
        let kept = "memory.lines WHERE text = 'Rowan keeps coral whistles in the shed.'";
        (db_cnt(&db, kept).await > 0).then_some(())
    })
    .await;
    open_waits(&db).await;
    forget_as(&owner(&db).await, "alpha", LINE, KEPT).await;
    line.batch_execute("COMMIT").await.unwrap();
    // The core streams the end of a call after it checked the call's line.
    read(&mut resp, &mut body, Some("event: tool.completed")).await;
    until("the result to wait", || async {
        (db_cnt(&db, &waits_for(380)).await > 0).then_some(())
    })
    .await;
    result
        .batch_execute("SELECT pg_advisory_unlock(380)")
        .await
        .unwrap();
    read(&mut resp, &mut body, None).await;
    done(&frames(&body));
    let next = &m.requests()[1];
    has! { &pair(next, "call_dock").1; "Birch oars" };
    emptied(next, "call_keep");
    gone_from_calls(&db, next, KEPT).await;
}

/// The turn stores the remember result while its own forget, in the same batch, is unfinished and holds the lock the
/// result waits for. The order can say nothing beside the forget, or forget refuses it, so this remember keeps nothing.
#[tokio::test]
async fn a_forget_of_the_same_batch_finishes_while_the_remember_result_waits_for_it() {
    const KEPT: &str = "Rowan keeps coral whistles in the shed.";
    let db = alpha_db("talk_forget_args_same_turn");
    let dock = dock(&db).await;
    let (m, core) = run(
        &db,
        rs! {
            rcalls! {
                "call_keep" => remember {"text": KEPT};
                "call_forget" => forget {"refs": [&dock]};
            },
            says("Both done."),
        },
    );
    let own = owner(&db).await;
    own.batch_execute(
        "CREATE FUNCTION memory.hold_forget() RETURNS trigger LANGUAGE plpgsql AS $$
         BEGIN PERFORM pg_advisory_xact_lock(381); RETURN NEW; END $$;
         CREATE TRIGGER hold_forget BEFORE INSERT ON memory.forgotten FOR EACH ROW EXECUTE FUNCTION memory.hold_forget();
         SELECT pg_advisory_lock(381);",
    )
    .await
    .unwrap();
    let release = async {
        until("the forget and the result to wait", || async {
            (db_cnt(&db, &waits_for(381)).await > 0 && db_cnt(&db, WAITS_FOR_FORGET).await > 0)
                .then_some(())
        })
        .await;
        own.batch_execute("SELECT pg_advisory_unlock(381)")
            .await
            .unwrap();
    };
    let said = format!("Forget {dock}.");
    let turn = tokio::time::timeout(Duration::from_secs(60), post(&core, "alpha", &said));
    let (frames, ()) = tokio::join!(turn, release);
    done(&frames.expect("the turn hangs"));
    let next = &m.requests()[1];
    assert_eq!(pair(next, "call_keep").0, json!({"text": KEPT}));
    has! { &pair(next, "call_forget").1; "forgotten" };
}

/// Something was forgotten since the engine began, so the core compares what the turn sends when the remember result
/// arrives. Nothing the turn sends changed, so it goes on. It must not wait then for the row of its conversation: a forget of its own can hold it, and only the turn moves that call on. Here the test
/// holds the row, and the other call of the batch shows whether the turn still moves.
#[tokio::test]
async fn a_remember_result_after_a_forget_does_not_wait_for_the_conversation() {
    const KEPT: &str = "Rowan keeps coral whistles in the shed.";
    const OTHER: &str = "Old ropes lie in the boat.";
    let (db, _, _) = start_agents("talk_forget_args_row", &["alpha", "beta"], vec![]);
    let dock = dock(&db).await;
    db_exec(&db, "INSERT INTO memory.lines (agent_id, page_slug, at, grade, text) VALUES ('*', 'dock', '2026-11-20', 'agent', $1)", &[&OTHER]).await;
    let (m, core) = run(
        &db,
        rs! {
            rcalls! {
                "call_keep" => remember {"text": KEPT};
                "call_dock" => open {"ref": &dock};
            },
            says("Checked."),
        },
    );
    let (result, line, row) = (owner(&db).await, owner(&db).await, owner(&db).await);
    result.batch_execute(HOLD_RESULT).await.unwrap();
    line.batch_execute(&format!(
        "BEGIN; SELECT FROM memory.lines WHERE '{dock}' = 'line:' || line_id FOR UPDATE"
    ))
    .await
    .unwrap();
    let steps = async {
        until("the result to wait", || async {
            (db_cnt(&db, &waits_for(380)).await > 0).then_some(())
        })
        .await;
        open_waits(&db).await;
        forget_as(&owner(&db).await, "alpha", LINE, OTHER).await;
        row.batch_execute(
            "BEGIN; SELECT FROM talk.conversations WHERE agent_id = 'beta' FOR NO KEY UPDATE",
        )
        .await
        .unwrap();
        result
            .batch_execute("SELECT pg_advisory_unlock(380)")
            .await
            .unwrap();
        until("the turn to take the result", || async {
            let taken = db_cnt(&db, "talk.tool_calls WHERE call_id = 'call_keep' AND state = 'done'").await;
            let stuck = db_cnt(&db, "pg_stat_activity WHERE datname = current_database() AND wait_event_type = 'Lock' AND query LIKE '%UPDATE talk.conversations%'").await;
            (taken + stuck > 0).then_some(())
        })
        .await;
        line.batch_execute("COMMIT").await.unwrap();
        until("the open to end while the row is held", || async {
            let ended = "talk.messages WHERE role = 'tool' AND tool_call_id = 'call_dock'";
            (db_cnt(&db, ended).await > 0).then_some(())
        })
        .await;
        row.batch_execute("COMMIT").await.unwrap();
    };
    let said = "I keep coral whistles in the shed. Keep that and check the dock.";
    let (frames, ()) = tokio::join!(post(&core, "beta", said), steps);
    done(&frames);
    let next = &m.requests()[1];
    assert_eq!(pair(next, "call_keep").0, json!({"text": KEPT}));
    has! { &pair(next, "call_dock").1; "Birch oars" };
}

/// The newest message of the turn is forgotten before the calls. The one that kept a line from the older message stays;
/// the refused one names no message and is emptied, also in the next request.
#[tokio::test]
async fn a_call_that_kept_a_line_from_an_older_message_stays_when_a_newer_one_is_forgotten() {
    const KEPT: &str = "Rowan keeps bees.";
    let db = alpha_db("talk_forget_args_older");
    let (open, gate) = std::sync::mpsc::channel();
    let calls = vec![
        call("call_keep", "remember", json!({"text": KEPT})),
        call(
            "call_refused",
            "remember",
            json!({"text": "The gate code is plum.", "replaces": "12"}),
        ),
    ];
    let (m, core) = run(&db, rs! { Reply::GatedCalls(calls, gate), says("Kept.") });
    tokio::join!(say(&core, "I keep bees."), async {
        until("the first request", || async {
            (!m.requests().is_empty()).then_some(())
        })
        .await;
        let own = owner(&db).await;
        own.batch_execute(
            "INSERT INTO talk.messages (uid, source, agent_id, session_id, conversation_id, turn_id, role, speaker, grade, scope, content, content_sha256, ts)
             SELECT 'owner:steer', 'agent', agent_id, session_id, conversation_id, turn_id, 'user', 'owner', 'owner', 'agent', 'The gate code is plum.', 'x', now()
             FROM talk.messages WHERE role = 'user' AND speaker = 'owner'",
        )
        .await
        .unwrap();
        forget_as(&own, "alpha", MESSAGE, "The gate code is plum").await;
        open.send(()).unwrap();
    });
    let source: String = db_one(&db, "SELECT split_part(m.content, E'\\n\\n', 2) FROM memory.line_sources JOIN talk.messages AS m USING (message_id)").await;
    assert_eq!(source, "I keep bees.");
    let next = &m.requests()[1];
    let (args, result) = pair(next, "call_keep");
    assert_eq!(args, json!({"text": KEPT}));
    has! { &result; "\"kept\"" };
    assert_eq!(stored_args(&db, "call_keep").await, json!({"text": KEPT}));
    emptied(next, "call_refused");
}

#[tokio::test]
async fn forgetting_a_line_empties_its_call_whose_result_was_never_recorded() {
    forget_after_a_crash(
        "line",
        LINE,
        "Rowan keeps jade lanterns in the loft.",
        false,
    )
    .await;
}

#[tokio::test]
async fn forgetting_a_message_empties_its_call_whose_result_was_never_recorded() {
    forget_after_a_crash("said", MESSAGE, "Jade ones hang", false).await;
}

/// The forget leaves a call that runs, and the core ends before the call does. The next core ends the call.
#[tokio::test]
async fn a_call_forgotten_while_it_ran_is_emptied_after_a_restart() {
    forget_after_a_crash("ran", MESSAGE, "Jade ones hang", true).await;
}

#[tokio::test]
async fn forgetting_a_rule_empties_its_call_whose_result_was_never_recorded() {
    forget_after_a_crash("rule", RULE_ITSELF, LANTERNS, false).await;
}

#[tokio::test]
async fn a_rule_call_whose_rule_was_forgotten_while_it_ran_is_emptied_after_a_restart() {
    forget_after_a_crash("rule_ran", RULE_ITSELF, LANTERNS, true).await;
}

const LANTERNS: &str = "Rowan keeps jade lanterns in the loft.";
/// As the core does it: the calls first, then the rule.
const RULE_ITSELF: &str = "WITH r AS MATERIALIZED (SELECT rule_id, talk.forget_rule_calls(rule_id) AS calls FROM memory.standing_rules WHERE statement = $2)
    SELECT memory.forget_rule(rule_id, $1, 'owner') FROM r";
/// Turns the remember call of the crashed turn into the rule call that made a rule of the same words.
const AS_RULE: &str = "DELETE FROM memory.lines;
    UPDATE talk.messages SET tool_calls = '[{\"id\":\"call_keep\",\"type\":\"function\",\"function\":{\"name\":\"rule\",\"arguments\":\"{\\\"action\\\":\\\"add\\\",\\\"text\\\":\\\"Rowan keeps jade lanterns in the loft.\\\"}\"}}]' WHERE uid = 'agent:made';
    UPDATE talk.tool_calls SET tool_name = 'rule';
    BEGIN;
    SELECT set_config('lina.agent_id', 'alpha', true), memory.record_standing_rule(gen_random_uuid(), 'owner:said', 'conduct', 'agent', 'agent:alpha', NULL, 'Rowan keeps jade lanterns in the loft.', 'active', '{}', NULL);
    COMMIT;";

/// The call kept its line or its rule and the core ended before the result came.
async fn forget_after_a_crash(name: &str, forget: &str, words: &str, while_running: bool) {
    let (db, _, core) = start_alpha(
        &format!("talk_forget_args_unknown_{name}"),
        rs! { says("Hello.") },
    );
    say_ok(&core, "Hello there.").await;
    drop(core);
    let own = owner(&db).await;
    own.batch_execute(
        "INSERT INTO memory.pages (slug, agent_id, type, title, compiled_truth) VALUES ('loft', '*', 'concept', 'Loft', '');
         INSERT INTO talk.turns (turn_id, agent_id, conversation_id, state, model, reasoning_effort)
         SELECT '00000000-0000-4000-8000-000000000003', agent_id, conversation_id, 'running', model, reasoning_effort FROM talk.turns LIMIT 1;
         INSERT INTO talk.messages (uid, source, agent_id, session_id, conversation_id, turn_id, role, speaker, grade, scope, content, content_sha256, ts)
         SELECT 'owner:said', 'agent', agent_id, conversation_id::text, conversation_id::text, turn_id, 'user', 'owner', 'owner', 'agent', 'My lanterns are in the loft. Jade ones hang there.', 'x', now()
         FROM talk.turns WHERE state = 'running';
         INSERT INTO talk.messages (uid, source, agent_id, session_id, conversation_id, turn_id, role, scope, content, content_sha256, ts, tool_calls)
         SELECT 'agent:made', 'agent', agent_id, conversation_id::text, conversation_id::text, turn_id, 'assistant', 'agent', '', 'x', now(),
             '[{\"id\":\"call_keep\",\"type\":\"function\",\"function\":{\"name\":\"remember\",\"arguments\":\"{\\\"text\\\":\\\"Rowan keeps jade lanterns in the loft.\\\"}\"}}]'
         FROM talk.turns WHERE state = 'running';
         INSERT INTO talk.tool_calls (conversation_id, call_id, agent_id, turn_id, state, tool_name, writes, dispatch, request_ref)
         SELECT conversation_id, 'call_keep', agent_id, turn_id, 'staged', 'remember', true, 'unknown', 'call_keep' FROM talk.turns WHERE state = 'running';
         INSERT INTO memory.lines (agent_id, page_slug, at, grade, text) VALUES ('*', 'loft', '2026-11-20', 'agent', 'Rowan keeps jade lanterns in the loft.');
         INSERT INTO memory.line_sources (line_id, message_id, agent_id)
         SELECT l.line_id, m.message_id, '*' FROM memory.lines AS l, talk.messages AS m WHERE m.uid = 'owner:said';",
    )
    .await
    .unwrap();
    if forget == RULE_ITSELF {
        own.batch_execute(AS_RULE).await.unwrap();
    }
    if while_running {
        forget_as(&own, "alpha", forget, words).await;
        let calls: String = db_one(
            &db,
            "SELECT tool_calls::text FROM talk.messages WHERE uid = 'agent:made'",
        )
        .await;
        has! { &calls; "jade lanterns" };
    }
    // The core that starts recovers the turn.
    let (m, core) = run(&db, rs! { says("Still here.") });
    if !while_running {
        let result: String =
            db_one(&db, "SELECT content FROM talk.messages WHERE role = 'tool'").await;
        has! { &result; "outcome_unknown" };
        forget_as(&own, "alpha", forget, words).await;
    }
    own.batch_execute("UPDATE talk.conversations SET stale = true")
        .await
        .unwrap();
    say_ok(&core, "Go on.").await;
    let next = m.requests().pop().unwrap();
    emptied(&next, "call_keep");
    lacks! { &next.body.to_string(); "jade lanterns in the loft" };
    gone_from_calls(&db, &next, "jade lanterns in the loft").await;
}

#[tokio::test]
async fn forgetting_a_line_empties_the_first_try_that_found_a_similar_one() {
    forget_after_a_second_try("turn", false).await;
}

/// The second try rests on the later message, so only its text leads to the first.
#[tokio::test]
async fn forgetting_a_line_empties_the_first_try_of_an_earlier_turn() {
    forget_after_a_second_try("turns", true).await;
}

/// A line close to one already kept is written only by a second call, with `keeps`.
async fn forget_after_a_second_try(name: &str, ask_between: bool) {
    const NEAR: &str = "Rowan keeps bees on the roof terrace.";
    let db = alpha_db(&format!("talk_forget_args_second_{name}"));
    db_batch(&db, "INSERT INTO memory.pages (slug, agent_id, type, title, compiled_truth, person) VALUES ('person:owner', '*', 'person', 'owner', '', 'owner')").await;
    let first: String = db_one(&db, "INSERT INTO memory.lines (agent_id, page_slug, at, grade, text) VALUES ('*', 'person:owner', '2026-11-20', 'agent', 'Rowan keeps bees on the roof.') RETURNING 'line:' || line_id").await;
    let mut replies = rs! {
        rcall!("call_first", remember {"text": NEAR}),
        rcall!("call_second", remember {"text": NEAR, "keeps": &first}),
        says("Both."),
        says("Still here."),
    };
    if ask_between {
        replies.insert(1, says("Do both hold?"));
    }
    let (m, core) = run(&db, replies);
    say_ok(&core, "I keep bees on the roof terrace.").await;
    if ask_between {
        say_ok(&core, "Yes, I keep bees on the roof terrace too.").await;
    }
    has! { &pair(&m.requests()[1], "call_first").1; "\"similar\"", &first };
    forget_as(&owner(&db).await, "alpha", LINE, NEAR).await;
    say_ok(&core, "Go on.").await;
    let next = m.requests().pop().unwrap();
    emptied(&next, "call_second");
    emptied(&next, "call_first");
    gone_from_calls(&db, &next, NEAR).await;
}

const RULE: &str = "Always sign as Cedar.";
const WHY: &str = "the old seal is lost";

/// The rule stays in force, so its result still names it. The rule of another turn goes only when it is forgotten itself.
#[tokio::test]
async fn forgetting_a_message_empties_its_rule_calls_and_keeps_the_rule() {
    const OTHER: &str = "Never use red ink.";
    let (db, _, core) = start_alpha(
        "talk_forget_args_rule",
        rs! {
            rcall!("call_rule", rule {"action": "add", "text": RULE, "reason": WHY}), says("Saved."),
            rcall!("call_other", rule {"action": "add", "text": OTHER}), says("Saved."),
        },
    );
    say_ok(&core, &format!("{RULE} Because {WHY}.")).await;
    say_ok(&core, OTHER).await;
    drop(core);
    let said: String = db_one(&db, "SELECT 'msg:' || uid FROM talk.messages WHERE speaker = 'owner' AND strpos(content, 'Cedar') > 0").await;
    let id = "SELECT rule_id::text FROM memory.standing_rules WHERE statement = ";
    let rule: String = db_one(&db, &format!("{id}'{RULE}'")).await;
    let other: String = db_one(&db, &format!("{id}'{OTHER}'")).await;
    let (m, core) = run(
        &db,
        rs! {
            rcall!("call_forget", forget {"refs": [&said]}), says("Gone."),
            rcall!("call_list", rule {"action": "list"}), says("Listed."),
            rcall!("call_drop", forget {"refs": [format!("rule:{other}")]}), says("Gone."),
        },
    );
    say_ok(&core, &format!("Forget {said}.")).await;
    let next = m.requests().pop().unwrap();
    let (args, result) = pair(&next, "call_rule");
    assert_eq!(args, json!({}));
    let result: Value = serde_json::from_str(&result).unwrap();
    assert_eq!(
        result,
        json!({"id": &rule, "version": 1, "status": "active", "scope": "agent", "words": FORGOTTEN})
    );
    gone_from_calls(&db, &next, RULE).await;
    gone_from_calls(&db, &next, WHY).await;
    assert_eq!(pair(&next, "call_other").0["text"], OTHER);

    say_ok(&core, "Which rules hold?").await;
    let listed = m.requests().pop().unwrap();
    has! { &pair(&listed, "call_list").1; &rule, RULE, OTHER };
    has! { sys(&listed); RULE };

    say_ok(&core, &format!("Forget rule:{other}.")).await;
    emptied(&m.requests().pop().unwrap(), "call_other");
}

/// The message the rule was said in is forgotten first, so only the list still holds its words.
#[tokio::test]
async fn forgetting_a_rule_takes_an_earlier_list_out_and_the_others_can_be_listed_again() {
    const OTHER: &str = "Never use red ink.";
    let (db, _, core) = start_alpha(
        "talk_forget_args_rule_list",
        rs! {
            rcall!("call_rule", rule {"action": "add", "text": RULE}), says("Saved."),
            rcall!("call_other", rule {"action": "add", "text": OTHER}), says("Saved."),
        },
    );
    say_ok(&core, RULE).await;
    say_ok(&core, OTHER).await;
    drop(core);
    let said: String = db_one(&db, "SELECT 'msg:' || uid FROM talk.messages WHERE speaker = 'owner' AND strpos(content, 'Cedar') > 0").await;
    let rule: String = db_one(
        &db,
        &format!("SELECT rule_id::text FROM memory.standing_rules WHERE statement = '{RULE}'"),
    )
    .await;
    let (m, core) = run(
        &db,
        rs! {
            rcall!("call_forget", forget {"refs": [&said]}), says("Gone."),
            rcall!("call_list", rule {"action": "list"}), says("Listed."),
            rcall!("call_drop", forget {"refs": [format!("rule:{rule}")]}), says("Gone."),
            rcall!("call_again", rule {"action": "list"}), says("Listed."),
        },
    );
    say_ok(&core, &format!("Forget {said}.")).await;
    say_ok(&core, "Which rules hold?").await;
    has! { &pair(&m.requests().pop().unwrap(), "call_list").1; RULE, OTHER };

    say_ok(&core, &format!("Forget rule:{rule}.")).await;
    let next = m.requests().pop().unwrap();
    emptied(&next, "call_list");
    lacks! { sys(&next); RULE };
    gone_from_calls(&db, &next, RULE).await;

    say_ok(&core, "Which rules hold now?").await;
    let next = m.requests().pop().unwrap();
    emptied(&next, "call_list");
    let again = pair(&next, "call_again").1;
    has! { &again; OTHER };
    lacks! { &again; RULE };
    gone_from_calls(&db, &next, RULE).await;
}

/// A list saved to a file would leave only a preview, in which a forget cannot find the rule. The person never typed this
/// rule's words, so no other line may hold them: a message that states a rule stays when only the rule is forgotten.
#[tokio::test]
async fn forgetting_a_rule_takes_a_long_list_out() {
    let (db, m, core) = start_alpha(
        "talk_forget_args_rule_list_long",
        rs! {
            says("Hello."),
            rcall!("call_list", rule {"action": "list"}), says("Listed."),
            says("Still here."),
        },
    );
    say_ok(&core, "Hello there.").await;
    let own = owner(&db).await;
    // Newer rules come first in a list, so these fill the preview.
    own.execute(
        "INSERT INTO memory.standing_rules (rule_id, version, kind, scope, agent_id, statement, source_uid, said_at, recorded_by, status)
         SELECT gen_random_uuid(), 1, 'conduct', 'agent', 'agent:alpha',
             CASE n WHEN 0 THEN $1 ELSE 'Rule ' || n || ': ' || repeat('keep the ledger tidy ', 8) END,
             (SELECT uid FROM talk.messages WHERE speaker = 'owner'), now() + n * interval '1 minute', 'agent:alpha', 'active'
         FROM generate_series(0, 30) AS n",
        &[&RULE],
    )
    .await
    .unwrap();
    say_ok(&core, "Which rules hold?").await;
    has! { &pair(&m.requests().pop().unwrap(), "call_list").1; RULE };
    forget_as(&own, "alpha", RULE_ITSELF, RULE).await;
    say_ok(&core, "Go on.").await;
    let next = m.requests().pop().unwrap();
    emptied(&next, "call_list");
    gone_from_calls(&db, &next, RULE).await;
}

/// The engine cuts the middle out of a result above 24 KiB, and a forget cannot find a rule there. So a list comes in pages.
#[tokio::test]
async fn forgetting_a_rule_takes_out_the_page_of_a_very_long_list_that_holds_it() {
    let (db, m, core) = start_alpha(
        "talk_forget_args_rule_list_pages",
        rs! { says("Hello."), rcall!("call_first", rule {"action": "list"}), says("Listed.") },
    );
    say_ok(&core, "Hello there.").await;
    let own = owner(&db).await;
    own.execute(
        "INSERT INTO memory.standing_rules (rule_id, version, kind, scope, agent_id, statement, source_uid, said_at, recorded_by, status)
         SELECT gen_random_uuid(), 1, 'conduct', 'agent', 'agent:alpha',
             CASE n WHEN 0 THEN $1 ELSE 'Rule ' || n || ': ' || repeat('keep the ledger tidy ', 50) END,
             (SELECT uid FROM talk.messages WHERE speaker = 'owner'), now() + n * interval '1 minute', 'agent:alpha', 'active'
         FROM generate_series(0, 30) AS n",
        &[&RULE],
    )
    .await
    .unwrap();
    say_ok(&core, "Which rules hold?").await;
    let page = |id: &str| -> Value {
        let said = pair(&m.requests().pop().unwrap(), id).1;
        serde_json::from_str(&said).unwrap()
    };
    let first = page("call_first");
    drop(core);
    let (m, core) = run(
        &db,
        rs! {
            rcall!("call_second", rule {"action": "list", "next": vs(&first, "next")}), says("Listed."),
            says("Still here."),
        },
    );
    say_ok(&core, "And the others?").await;
    let sent = m.requests().pop().unwrap();
    let second: Value = serde_json::from_str(&pair(&sent, "call_second").1).unwrap();
    assert!(second.get("next").is_none(), "{second}");
    let told: Vec<&str> = [&first, &second]
        .into_iter()
        .flat_map(|page| arr(&page["rules"]))
        .map(|rule| vs(rule, "id"))
        .collect();
    let all: Vec<String> = db_col(
        &db,
        "SELECT rule_id::text FROM memory.standing_rules ORDER BY said_at DESC",
    )
    .await;
    assert_eq!(told, all);
    has! { &second.to_string(); RULE };
    forget_as(&own, "alpha", RULE_ITSELF, RULE).await;
    say_ok(&core, "Go on.").await;
    let next = m.requests().pop().unwrap();
    emptied(&next, "call_second");
    has! { &pair(&next, "call_first").1; "Rule 30:" };
    gone_from_calls(&db, &next, RULE).await;
}

/// The list was read before the rule was forgotten in another conversation, and is stored after it.
#[tokio::test]
async fn a_list_stored_after_its_rule_was_forgotten_does_not_reach_the_next_request() {
    let (db, m, core) = start_alpha(
        "talk_forget_args_rule_list_late",
        rs! {
            rcall!("call_rule", rule {"action": "add", "text": RULE}), says("Saved."),
            rcall!("call_keep", rule {"action": "list"}), says("Listed."),
        },
    );
    say_ok(&core, RULE).await;
    let own = owner(&db).await;
    own.batch_execute(HOLD_RESULT).await.unwrap();
    let forget = async {
        until("the list to wait", || async {
            (db_cnt(&db, &waits_for(380)).await > 0).then_some(())
        })
        .await;
        forget_as(&owner(&db).await, "alpha", RULE_ITSELF, RULE).await;
        own.batch_execute("SELECT pg_advisory_unlock(380)")
            .await
            .unwrap();
    };
    let (frames, ()) = tokio::join!(say(&core, "Which rules hold?"), forget);
    done(&frames);
    emptied(&m.requests().pop().unwrap(), "call_keep");
}

const TOO_LONG: &str = "Too long. Keep it under a page.";
const LONG_AGAIN: &str = "Too long again. One page, please.";
const JOIN_BOTH: &str = "BEGIN; SET LOCAL ROLE lina_app; SELECT set_config('lina.agent_id', 'alpha', true);
    SELECT memory.keep_habit((array_agg(correction_id ORDER BY at DESC))[1], (array_agg(correction_id ORDER BY at))[1]) FROM memory.corrections;
    COMMIT;";

/// The result of the later correction quotes the earlier one, and a list quotes both under their habit. The later message
/// stays, so its call still names its own correction.
#[tokio::test]
async fn forgetting_a_corrected_message_takes_it_out_of_the_earlier_ones_and_of_a_listed_habit() {
    let (db, m, core) = start_alpha(
        "talk_forget_args_habit",
        rs! {
            rcall!("call_first", rule {"action": "correct", "recipient": "Mina"}), says("Noted."),
            rcall!("call_second", rule {"action": "correct"}), says("Noted."),
            rcall!("call_list", rule {"action": "list"}), says("Listed."),
            says("Still here."),
        },
    );
    say_ok(&core, TOO_LONG).await;
    say_ok(&core, LONG_AGAIN).await;
    let own = owner(&db).await;
    own.batch_execute(JOIN_BOTH).await.unwrap();
    say_ok(&core, "Which habits do you have?").await;
    let before = m.requests().pop().unwrap();
    let second: Value = serde_json::from_str(&pair(&before, "call_second").1).unwrap();
    has! { &second["earlier"].to_string(); TOO_LONG, "Mina" };
    let listed: Value = serde_json::from_str(&pair(&before, "call_list").1).unwrap();
    has! { &listed["habits"].to_string(); TOO_LONG, LONG_AGAIN, "Mina" };

    forget_as(&own, "alpha", MESSAGE, TOO_LONG).await;
    say_ok(&core, "Go on.").await;
    let next = m.requests().pop().unwrap();
    emptied(&next, "call_list");
    let (args, result) = pair(&next, "call_second");
    assert_eq!(args, json!({}));
    assert_eq!(
        serde_json::from_str::<Value>(&result).unwrap(),
        json!({"corrected": true, "id": second["id"], "words": FORGOTTEN})
    );
    for words in [TOO_LONG, "Mina"] {
        gone_from_calls(&db, &next, words).await;
    }
    has! { &next.body.to_string(); LONG_AGAIN };
}

/// The list was read before the message behind a habit was forgotten in another conversation, and is stored after it.
#[tokio::test]
async fn a_list_stored_after_the_message_behind_a_habit_was_forgotten_does_not_reach_the_next_request()
 {
    let (db, m, core) = start_alpha(
        "talk_forget_args_habit_late",
        rs! {
            rcall!("call_first", rule {"action": "correct"}), says("Noted."),
            rcall!("call_second", rule {"action": "correct"}), says("Noted."),
            rcall!("call_keep", rule {"action": "list"}), says("Listed."),
        },
    );
    say_ok(&core, TOO_LONG).await;
    say_ok(&core, LONG_AGAIN).await;
    let own = owner(&db).await;
    own.batch_execute(JOIN_BOTH).await.unwrap();
    own.batch_execute(HOLD_RESULT).await.unwrap();
    let forget = async {
        until("the list to wait", || async {
            (db_cnt(&db, &waits_for(380)).await > 0).then_some(())
        })
        .await;
        forget_as(&owner(&db).await, "alpha", MESSAGE, TOO_LONG).await;
        own.batch_execute("SELECT pg_advisory_unlock(380)")
            .await
            .unwrap();
    };
    let (frames, ()) = tokio::join!(say(&core, "Which habits do you have?"), forget);
    done(&frames);
    let next = m.requests().pop().unwrap();
    emptied(&next, "call_keep");
    gone_from_calls(&db, &next, TOO_LONG).await;
}

/// The oldest habit has more corrections than a page can quote, and the others fill more than one page.
#[tokio::test]
async fn habits_come_in_pages_and_a_forget_finds_the_page_that_shows_one() {
    let db = alpha_db("talk_forget_args_habit_pages");
    // So many corrections start a review, which takes no reply of a turn.
    let run = |replies| {
        let m = Magpie::start_with_background(replies, habits::learning);
        let core = Core::start(&db, &m);
        (m, core)
    };
    let (m, core) =
        run(rs! { says("Hello."), rcall!("call_first", rule {"action": "list"}), says("Listed.") });
    say_ok(&core, "Hello there.").await;
    let own = owner(&db).await;
    own.batch_execute(
        "CREATE TEMP TABLE told AS
             SELECT n, CASE WHEN n <= 50 THEN 0 ELSE (n - 49) / 2 END AS habit, 'told:' || n || ':' || repeat('u', 60) AS uid,
                 '수정 ' || n || ': ' || repeat('제목을 짧게 ', 40) AS said, gen_random_uuid() AS correction_id
             FROM generate_series(1, 90) AS n;
         INSERT INTO talk.conversations (conversation_id, agent_id, kind, system_prompt) VALUES ('00000000-0000-4000-8000-000000000007', 'alpha', 'goal', 'x');
         INSERT INTO talk.turns (turn_id, agent_id, conversation_id, state, model, reasoning_effort)
             VALUES ('00000000-0000-4000-8000-000000000008', 'alpha', '00000000-0000-4000-8000-000000000007', 'complete', 'x', 'low');
         CREATE TEMP TABLE kept AS SELECT habit, gen_random_uuid() AS habit_id FROM told GROUP BY habit;
         INSERT INTO talk.messages (uid, source, agent_id, session_id, conversation_id, turn_id, role, speaker, grade, scope, content, content_sha256, ts)
             SELECT told.uid, 'agent', t.agent_id, t.conversation_id::text, t.conversation_id::text, t.turn_id, 'user', 'owner', 'owner', 'agent', told.said, 'x', now()
             FROM told, talk.turns AS t WHERE t.state = 'complete' AND t.model = 'x';
         INSERT INTO memory.corrections (correction_id, agent_id, conversation_id, message_uid, said, about, detail, at, holder)
             SELECT correction_id, t.agent_id, t.conversation_id, uid, said, 'work', '{\"reach\": {\"kind\": \"general\"}}', now() + n * interval '1 minute', 'owner'
             FROM told, talk.turns AS t WHERE t.state = 'complete' AND t.model = 'x';
         INSERT INTO memory.habits (habit_id, agent_id, holder) SELECT habit_id, 'alpha', 'owner' FROM kept;
         INSERT INTO memory.habit_sources (correction_id, habit_id, agent_id, holder)
             SELECT correction_id, habit_id, 'alpha', 'owner' FROM told JOIN kept USING (habit);",
    )
    .await
    .unwrap();
    say_ok(&core, "Which habits do you have?").await;
    let page = |sent: &Request, id: &str| -> Value {
        let said = pair(sent, id).1;
        assert!(said.len() < 24 * 1024, "{} bytes", said.len());
        serde_json::from_str(&said).unwrap()
    };
    let first = page(&m.requests().pop().unwrap(), "call_first");
    drop(core);
    let (m, core) = run(rs! {
        rcall!("call_second", rule {"action": "list", "next": vs(&first, "next")}), says("Listed."),
        says("Still here."),
    });
    say_ok(&core, "And the others?").await;
    let second = page(&m.requests().pop().unwrap(), "call_second");
    assert!(second.get("next").is_none(), "{second}");
    let shown: Vec<&Value> = [&first, &second]
        .into_iter()
        .flat_map(|page| arr(&page["habits"]))
        .collect();
    let told: Vec<&str> = shown.iter().map(|habit| vs(habit, "id")).collect();
    let all: Vec<String> = db_col(&db, "SELECT habit_id::text FROM memory.habit_sources JOIN memory.corrections USING (correction_id) GROUP BY habit_id ORDER BY max(at) DESC").await;
    assert_eq!(told, all);
    // Every correction behind the long habit is named, the older ones without their words.
    let long = arr(&shown.last().unwrap()["sources"]);
    assert_eq!(long.len(), 50);
    has! { &long[0].to_string(); "수정 50:" };
    assert!(long[49].get("said").is_none(), "{}", long[49]);

    forget_as(&own, "alpha", MESSAGE, "수정 50:").await;
    say_ok(&core, "Go on.").await;
    let next = m.requests().pop().unwrap();
    emptied(&next, "call_second");
    has! { &pair(&next, "call_first").1; "수정 90:" };
    gone_from_calls(&db, &next, "수정 50:").await;
}

#[tokio::test]
async fn forgetting_a_message_takes_the_terms_out_of_a_rule_result() {
    let r = rs! {
        rcall!("call_term", rule {"action": "correct", "term": {"avoid": "슬롯", "use": "시간대", "subject": "결제 일정"}}),
        says("Noted."),
    };
    let (db, _, core) = start_alpha("talk_forget_args_term", r);
    say_ok(&core, "결제 일정에서는 '슬롯' 대신 '시간대'라고 불러 줘.").await;
    drop(core);
    let said: String = db_one(
        &db,
        "SELECT 'msg:' || uid FROM talk.messages WHERE speaker = 'owner'",
    )
    .await;
    let (m, core) = run(
        &db,
        rs! { rcall!("call_forget", forget {"refs": [&said]}), says("Gone.") },
    );
    say_ok(&core, &format!("Forget {said}.")).await;
    let before: Value = serde_json::from_str(&pair(&m.requests()[0], "call_term").1).unwrap();
    let next = m.requests().pop().unwrap();
    let (args, result) = pair(&next, "call_term");
    assert_eq!(args, json!({}));
    let result: Value = serde_json::from_str(&result).unwrap();
    let left = json!({"corrected": true, "term_id": before["term_id"], "scope": "person+subject", "words": FORGOTTEN});
    assert_eq!(result, left);
    for word in ["슬롯", "시간대", "결제 일정"] {
        gone_from_calls(&db, &next, word).await;
    }
}

/// The rule call ran and its message was forgotten before its result was stored.
#[tokio::test]
async fn a_forget_before_a_rule_result_is_stored_still_empties_the_call() {
    let r = rs! { rcall!("call_keep", rule {"action": "add", "text": RULE}), says("Saved.") };
    let (db, m, core) = start_alpha("talk_forget_args_rule_late", r);
    let own = owner(&db).await;
    own.batch_execute(HOLD_RESULT).await.unwrap();
    let forget = async {
        until("the result to wait", || async {
            (db_cnt(&db, &waits_for(380)).await > 0).then_some(())
        })
        .await;
        forget_as(&owner(&db).await, "alpha", MESSAGE, RULE).await;
        own.batch_execute("SELECT pg_advisory_unlock(380)")
            .await
            .unwrap();
    };
    let (frames, ()) = tokio::join!(say(&core, RULE), forget);
    done(&frames);
    let (args, result) = pair(&m.requests()[1], "call_keep");
    assert_eq!(args, json!({}));
    has! { &result; "\"active\"", FORGOTTEN };
}

/// Runs in the engine's own shell until the test opens the pipe. The core answers before the command starts and hears
/// of it again only with its result.
fn waiting_bash() -> Reply {
    let wait =
        r#"mkfifo "$TMPDIR/release"; touch "$TMPDIR/running"; cat "$TMPDIR/release"; echo waited"#;
    bash("call_wait", wait)
}

/// Says `said` and does `meanwhile` while the command of [`waiting_bash`] runs.
async fn say_during_bash(
    core: &Core,
    said: &str,
    meanwhile: impl Future<Output = ()>,
) -> Vec<Frame> {
    let steps = async {
        let release = written(&core.home, "running")
            .await
            .with_file_name("release");
        meanwhile.await;
        let opened = tokio::task::spawn_blocking(move || fs::write(release, ""));
        opened.await.unwrap().unwrap();
    };
    tokio::join!(say(core, said), steps).0
}

#[tokio::test]
async fn a_forget_while_the_engine_runs_its_own_tool_reaches_the_next_request() {
    const KEPT: &str = "Rowan keeps coral whistles in the shed.";
    let db = alpha_db("talk_forget_args_engine_tool");
    let dock = dock(&db).await;
    let (m, core) = run(
        &db,
        rs! {
            rcall!("call_keep", remember {"text": KEPT}),
            rcall!("call_dock", open {"ref": &dock}),
            waiting_bash(),
            says("Checked."),
        },
    );
    let said = "I keep coral whistles in the shed. Keep that.";
    let frames = say_during_bash(&core, said, async {
        let own = owner(&db).await;
        forget_as(&own, "alpha", LINE, KEPT).await;
        forget_as(&own, "alpha", LINE, "Birch oars hang by the dock.").await;
    })
    .await;
    done(&frames);
    has! { &pair(&m.requests()[2], "call_dock").1; "Birch oars" };
    assert_eq!(m.requests().len(), 4);
    let next = &m.requests()[3];
    emptied(next, "call_keep");
    gone_from_calls(&db, next, KEPT).await;
    lacks! { &pair(next, "call_dock").1; "Birch oars" };
    has! { &pair(next, "call_wait").1; "waited" };
}

/// A line of the person's card, which every system prompt carries.
async fn on_the_card(db: &Database, words: &str) {
    db_batch(db, "INSERT INTO memory.pages (slug, agent_id, type, title, compiled_truth, person) VALUES ('person:owner', '*', 'person', 'owner', '', 'owner')").await;
    db_exec(db, "INSERT INTO memory.lines (agent_id, page_slug, at, grade, text) VALUES ('*', 'person:owner', '2026-11-20', 'agent', $1)", &[&words]).await;
}

/// No stored result quotes the line, so only the system prompt can still send it. A goal may not run bash, so it waits
/// on an open.
#[tokio::test]
async fn a_forget_while_a_goal_waits_on_a_tool_leaves_its_system_prompt() {
    const CARD_LINE: &str = "Rowan reviews on Mondays.";
    let (db, _, _) = start_agents("talk_forget_args_goal_card", &["alpha", "beta"], vec![]);
    let own = owner(&db).await;
    on_the_card(&db, CARD_LINE).await;
    let dock = dock(&db).await;
    let kind = |r: &Request| match tool_names(&r.body).contains(&"plan") {
        true => "goal",
        false => "app",
    };
    let open = json!({"title": "Check shed", "purpose": "Tidy", "direction": "Look", "expected": "Shed checked.", "how": "proceed"});
    let m = Magpie::keyed(
        kind,
        rs! {
            ("app", call1("call_goal", "goal_open", open)), ("app", says("Opened.")),
            ("goal", rcall!("call_dock", open {"ref": &dock})), ("goal", says("Checked.")),
        },
    );
    let core = Core::start(&db, &m);
    done(&post(&core, "beta", "Open the goal.").await);
    let goal: String = db_one(&db, "SELECT goal_id::text FROM goals.goals").await;
    let route = format!("{}/goals/items/{goal}/talk", api(&core));

    own.batch_execute(HOLD_DOCK).await.unwrap();
    let turn = async {
        let sent = client()
            .post(route)
            .header("x-lina-token", TOKEN)
            .json(&typed("Check the dock."));
        sent.send().await.unwrap().text().await.unwrap()
    };
    let forgotten = async {
        open_waits(&db).await;
        forget_as(&owner(&db).await, "alpha", LINE, CARD_LINE).await;
        own.batch_execute("COMMIT").await.unwrap();
    };
    let (body, ()) = tokio::join!(turn, forgotten);
    has! { &body; "event: run.completed" };

    let sent: Vec<_> = m
        .requests()
        .into_iter()
        .filter(|r| kind(r) == "goal")
        .collect();
    has! { &sent[0].body.to_string(); CARD_LINE };
    let next = sent.last().unwrap();
    has! { &pair(next, "call_dock").1; "Birch oars" };
    lacks! { &next.body.to_string(); CARD_LINE };
}

#[tokio::test]
async fn a_forget_while_the_engine_runs_its_own_tool_leaves_the_system_prompt() {
    const CARD_LINE: &str = "Rowan reviews on Mondays.";
    let db = alpha_db("talk_forget_args_card");
    on_the_card(&db, CARD_LINE).await;
    let (m, core) = run(&db, rs! { waiting_bash(), says("Checked.") });
    let frames = say_during_bash(&core, "Wait for it.", async {
        forget_as(&owner(&db).await, "alpha", LINE, CARD_LINE).await;
    })
    .await;
    done(&frames);
    has! { &m.requests()[0].body.to_string(); CARD_LINE };
    let next = m.requests().pop().unwrap();
    has! { &pair(&next, "call_wait").1; "waited" };
    lacks! { &next.body.to_string(); CARD_LINE };
}

/// The forgotten line is in nothing the turn sends, so its engine goes on, and with it what the engine left running.
#[tokio::test]
async fn an_unrelated_forget_leaves_a_turns_background_command_running() {
    let db = alpha_db("talk_forget_args_unrelated");
    dock(&db).await;
    let serve = r#"mkfifo "$TMPDIR/ask" "$TMPDIR/answer"; nohup sh -c 'cat "$TMPDIR/ask" && echo alive > "$TMPDIR/answer"' > /dev/null 2>&1 &"#;
    let ask = r#"timeout 10 sh -c 'echo hello > "$TMPDIR/ask"; cat "$TMPDIR/answer"'"#;
    let (m, core) = run(
        &db,
        rs! { bash("call_serve", serve), waiting_bash(), bash("call_ask", ask), says("Checked.") },
    );
    let frames = say_during_bash(&core, "Serve, wait, then ask.", async {
        forget_as(
            &owner(&db).await,
            "alpha",
            LINE,
            "Birch oars hang by the dock.",
        )
        .await;
    })
    .await;
    done(&frames);
    let next = m.requests().pop().unwrap();
    has! { &pair(&next, "call_wait").1; "waited" };
    has! { &pair(&next, "call_ask").1; "alive" };
}

/// The request after a call of the engine's own tools waits for the core. It goes out however the calls of a batch end.
#[tokio::test]
async fn every_end_of_an_engine_tool_call_lets_the_next_request_go() {
    let batch = Reply::Calls(vec![
        call("call_ok", "bash", json!({"command": "echo fine"})),
        call("call_fails", "bash", json!({"command": "exit 3"})),
        call(
            "call_late",
            "bash",
            json!({"command": "sleep 60", "timeout": 1}),
        ),
        call(
            "call_refused",
            "bash",
            json!({"command": "git push --force origin main"}),
        ),
        call("call_no_file", "read", json!({"path": "no-such-file"})),
        call("call_no_tool", "no_such_tool", json!({})),
    ]);
    let (_db, m, core) = start_alpha("talk_forget_args_ends", rs! { batch, says("All ended.") });
    say_ok(&core, "Try these.").await;
    assert_eq!(m.requests().len(), 2);
    let next = &m.requests()[1];
    has! { &pair(next, "call_ok").1; "fine" };
    has! { &pair(next, "call_refused").1; CARD };
    for id in ["call_fails", "call_late", "call_no_file", "call_no_tool"] {
        assert!(!pair(next, id).1.is_empty(), "{id}");
    }
}

#[tokio::test]
async fn a_stop_ends_a_turn_whose_engine_tool_still_runs() {
    let (db, m, core) = start_alpha("talk_forget_args_stop", rs! { waiting_bash() });
    tokio::join!(say(&core, "Wait for it."), async {
        written(&core.home, "running").await;
        assert_eq!(stop(&core, "alpha", Some(TOKEN)).await.status(), 204);
    });
    assert_eq!(turns(&db).await, ["interrupted"]);
    assert_eq!(m.requests().len(), 1);
}

/// Without the mark nobody knows whether the engine holds forgotten words, so no request follows and the turn fails.
#[tokio::test]
async fn a_turn_that_cannot_check_for_forgets_fails_instead_of_waiting() {
    let (db, m, core) = start_alpha("talk_forget_args_no_mark", rs! { waiting_bash() });
    say_during_bash(&core, "Wait for it.", async {
        db_batch(
            &db,
            "ALTER FUNCTION memory.forget_mark() RENAME TO forget_mark_away",
        )
        .await;
    })
    .await;
    assert_eq!(turns(&db).await, ["failed"]);
    assert_eq!(m.requests().len(), 1);
}

const ZITHER: &str = "The person keeps zither strings in the attic.";

/// The person says the same again. The second call keeps nothing and names the line of the first.
#[tokio::test]
async fn forgetting_the_message_of_a_duplicate_remember_empties_that_call_alone() {
    let (db, m, core) = start_alpha(
        "talk_forget_args_duplicate",
        rs! {
            rcall!("call_first", remember {"text": ZITHER}), says("Kept."),
            rcall!("call_again", remember {"text": ZITHER}), says("I know."),
            says("Still here."),
        },
    );
    say_ok(&core, "I keep zither strings in the attic.").await;
    say_ok(&core, "Once more, I keep zither strings in the attic.").await;
    has! { &pair(&m.requests()[3], "call_again").1; "\"duplicate\"", "\"kept\"" };
    forget_as(&owner(&db).await, "alpha", MESSAGE, "Once more").await;
    say_ok(&core, "Go on.").await;
    let next = m.requests().pop().unwrap();
    assert_eq!(pair(&next, "call_first").0, json!({"text": ZITHER}));
    assert_eq!(pair(&next, "call_again").0, json!({}), "call_again");
    let lines: Vec<String> = db_col(&db, "SELECT text FROM memory.lines").await;
    assert_eq!(lines, [ZITHER]);
}

/// The line went before the store kept the ids of forgotten lines, so nothing but its absence says so.
#[tokio::test]
async fn forgetting_a_message_empties_a_call_whose_line_is_gone_already() {
    let (db, m, core) = start_alpha(
        "talk_forget_args_line_went",
        rs! { rcall!("call_keep", remember {"text": ZITHER}), says("Kept."), says("Still here.") },
    );
    say_ok(&core, "I keep zither strings in the attic.").await;
    db_batch(&db, "DELETE FROM memory.lines").await;
    forget_as(&owner(&db).await, "alpha", MESSAGE, "I keep zither").await;
    say_ok(&core, "Go on.").await;
    emptied(&m.requests().pop().unwrap(), "call_keep");
}

/// The rule is forgotten from another conversation of the same agent while the batch that made it still runs.
#[tokio::test]
async fn a_rule_forgotten_beside_a_slower_call_of_its_batch_leaves_the_next_request() {
    let db = alpha_db("talk_forget_args_rule_batch");
    let dock = dock(&db).await;
    let (m, core) = run(
        &db,
        rs! {
            rcalls! {
                "call_dock" => open {"ref": &dock};
                "call_keep" => rule {"action": "add", "text": RULE};
            },
            says("Saved."),
        },
    );
    let own = owner(&db).await;
    own.batch_execute(HOLD_DOCK).await.unwrap();
    let forget = async {
        until("the rule", || async {
            let made = "memory.standing_rules WHERE statement = 'Always sign as Cedar.'";
            (db_cnt(&db, made).await > 0).then_some(())
        })
        .await;
        open_waits(&db).await;
        forget_as(&owner(&db).await, "alpha", RULE_ITSELF, RULE).await;
        own.batch_execute("COMMIT").await.unwrap();
    };
    let (frames, ()) = tokio::join!(say(&core, RULE), forget);
    done(&frames);
    emptied(&m.requests()[1], "call_keep");
}

#[tokio::test]
async fn a_running_call_with_the_text_of_a_forgotten_line_is_emptied_when_it_ends() {
    forget_a_line_beside_its_text("end", false).await;
}

#[tokio::test]
async fn a_running_call_with_the_text_of_a_forgotten_line_is_emptied_after_a_restart() {
    forget_a_line_beside_its_text("restart", true).await;
}

/// A later turn's call repeats the text of the call that kept the line and is refused, so its result names no line and
/// its message stays. Only the text leads to it, and the text goes with the line while the call still runs.
async fn forget_a_line_beside_its_text(name: &str, restart: bool) {
    let mut replies = rs! {
        rcall!("call_first", remember {"text": ZITHER}), says("Kept."),
        rcall!("call_keep", remember {"text": ZITHER, "replaces": "12"}),
    };
    if !restart {
        replies.extend(rs! { says("I know."), says("Still here.") });
    }
    let (db, m, core) = start_alpha(&format!("talk_forget_args_text_{name}"), replies);
    say_ok(&core, "I keep zither strings in the attic.").await;
    let own = owner(&db).await;
    own.batch_execute(HOLD_RESULT).await.unwrap();
    let forgotten = async {
        until("the result to wait", || async {
            (db_cnt(&db, &waits_for(380)).await > 0).then_some(())
        })
        .await;
        forget_as(&owner(&db).await, "alpha", LINE, ZITHER).await;
        assert_eq!(stored_args(&db, "call_keep").await["text"], ZITHER);
    };
    let release = "SELECT pg_advisory_unlock(380)";
    let again = "Once more, I keep zither strings in the attic.";
    let (m, core) = if restart {
        tokio::select! {
            _ = say(&core, again) => panic!("the turn ended"),
            () = forgotten => {}
        }
        drop(core);
        own.batch_execute(release).await.unwrap();
        run(&db, rs! { says("Still here.") })
    } else {
        let (frames, ()) = tokio::join!(say(&core, again), async {
            forgotten.await;
            own.batch_execute(release).await.unwrap();
        });
        done(&frames);
        emptied(&m.requests()[3], "call_keep");
        (m, core)
    };
    say_ok(&core, "Go on.").await;
    let next = m.requests().pop().unwrap();
    emptied(&next, "call_first");
    emptied(&next, "call_keep");
    gone_from_calls(&db, &next, ZITHER).await;
}

#[tokio::test]
async fn a_summary_and_an_open_of_it_lose_the_arguments_with_the_line() {
    forget_under_a_summary("line", LINE, ZITHER).await;
}

#[tokio::test]
async fn a_summary_and_an_open_of_it_lose_the_arguments_with_the_message() {
    forget_under_a_summary("msg", MESSAGE, "I keep zither").await;
}

/// A summary covers only the turn that made the call, and open showed it before the forget.
async fn forget_under_a_summary(name: &str, forget: &str, words: &str) {
    let (db, _, core) = start_alpha(
        &format!("talk_forget_args_sum_{name}"),
        rs! { says("Hello."), rcall!("call_keep", remember {"text": ZITHER}), says("Kept.") },
    );
    say_ok(&core, "Good morning.").await;
    say_ok(&core, "I keep zither strings in the attic.").await;
    drop(core);
    let sum: String = db_one(&db, "INSERT INTO memory.summaries (agent_id, conversation_id, depth, from_turn, to_turn, turn_ids, text)
        SELECT 'alpha', conversation_id, 0, seq, seq, ARRAY[turn_id], 'call remember {\"text\":\"The person keeps zither strings in the attic.\"}'
        FROM talk.turns ORDER BY seq DESC LIMIT 1 RETURNING 'sum:' || summary_id").await;
    let (m, core) = run(
        &db,
        rs! { rcall!("call_open", open {"ref": &sum}), says("Read."), says("Still here.") },
    );
    say_ok(&core, "Open the old part.").await;
    has! { &pair(&m.requests()[1], "call_open").1; "call remember", "zither strings" };
    forget_as(&owner(&db).await, "alpha", forget, words).await;
    assert_eq!(db_cnt(&db, "memory.summaries").await, 0);
    say_ok(&core, "Go on.").await;
    let next = m.requests().pop().unwrap();
    emptied(&next, "call_keep");
    lacks! { &pair(&next, "call_open").1; "The person keeps zither" };
}

/// Forgets a line of alpha's while a summary of its first turn is stored: after the forget looked for summaries and before
/// it reaches the conversation's row. Returns the summaries that stay.
async fn summaries_after_a_race(db: &Database, words: &str, text: &str) -> Vec<String> {
    let writer = owner(db).await;
    let turn = writer
        .query_one(
            "SELECT conversation_id, seq FROM talk.turns ORDER BY seq LIMIT 1",
            &[],
        )
        .await
        .unwrap();
    let (conv, seq): (uuid::Uuid, i64) = (turn.get(0), turn.get(1));
    writer
        .batch_execute(
            "BEGIN; SET LOCAL ROLE lina_app; SELECT set_config('lina.agent_id', 'alpha', true);",
        )
        .await
        .unwrap();
    let inputs: Vec<String> = writer.query_one("SELECT array_agg(revision ORDER BY seq, message_id) FROM talk.summary_inputs($1, $2, $2)", &[&conv, &seq]).await.unwrap().get(0);
    // What memory.store_summary does first.
    let locked: bool = writer
        .query_one("SELECT talk.lock_conversation($1)", &[&conv])
        .await
        .unwrap()
        .get(0);
    assert!(locked);
    let own = owner(db).await;
    let store = async {
        until("the forget to wait for the conversation", || async {
            let waits = "pg_stat_activity WHERE datname = current_database() AND wait_event_type = 'Lock' AND query LIKE '%forget_line%'";
            (db_cnt(db, waits).await > 0).then_some(())
        })
        .await;
        writer
            .execute(
                "SELECT memory.store_summary($1, 0, $2, $2, $3, $4)",
                &[&conv, &seq, &inputs, &text],
            )
            .await
            .unwrap();
        let kept: i64 = writer
            .query_one("SELECT count(*) FROM memory.summaries", &[])
            .await
            .unwrap()
            .get(0);
        assert_eq!(kept, 1);
        writer.batch_execute("COMMIT").await.unwrap();
    };
    tokio::join!(forget_as(&own, "alpha", LINE, words), store);
    db_col(db, "SELECT text FROM memory.summaries").await
}

#[tokio::test]
async fn a_summary_stored_while_a_line_is_forgotten_does_not_stay() {
    let (db, _, core) = start_alpha(
        "talk_forget_args_sum_race",
        rs! { rcall!("call_keep", remember {"text": ZITHER}), says("Kept.") },
    );
    say_ok(&core, "I keep zither strings in the attic.").await;
    drop(core);
    let text = "call remember: the person keeps zither strings in the attic";
    let left = summaries_after_a_race(&db, ZITHER, text).await;
    assert_eq!(left, Vec::<String>::new());
}

/// The turn read the line instead of keeping it, so the summary was made from the result.
#[tokio::test]
async fn a_summary_of_a_result_stored_while_its_line_is_forgotten_does_not_stay() {
    const OARS: &str = "Birch oars hang by the dock.";
    for tool in ["open", "search"] {
        let db = alpha_db(&format!("talk_forget_args_sum_race_{tool}"));
        let dock = dock(&db).await;
        let read = match tool {
            "open" => rcall!("call_read", open {"ref": &dock}),
            _ => rcall!("call_read", search {"query": "birch oars dock"}),
        };
        let (m, core) = run(&db, rs! { read, says("Read.") });
        say_ok(&core, "What hangs by the dock?").await;
        has! { &pair(&m.requests()[1], "call_read").1; OARS };
        drop(core);
        let left = summaries_after_a_race(&db, OARS, "It read: birch oars hang by the dock.").await;
        assert_eq!(left, Vec::<String>::new(), "{tool}");
    }
}
