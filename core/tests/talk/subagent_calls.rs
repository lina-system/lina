//! A subagent's model requests on the real engine are recorded in `public.model_calls` on the turn that started
//! them, and only there: they are not the turn's own usage and do not count toward the conversation's length (lina#458).
//! Their rows say `subagent`, so the session's own requests are the `turn` rows (lina#632).

use std::sync::{Arc, Mutex};

use super::*;

const LEAD_FIRST: (u64, u64) = (1_000, 10);
const LEAD_LAST: (u64, u64) = (2_000, 20);
const WINDOW: i32 = 4_000;
const SUMMARISING: &str = "You summarise one part of a conversation";

/// Enough older text that a compaction has something to summarise.
fn earlier_answer() -> String {
    let words: Vec<String> = (1..700_u64)
        .map(|n| format!("w{:06x}", n * 2_654_435_761 % 0xff_ffff))
        .collect();
    format!("I will remember the plum dumpling. {}", words.join(" "))
}

/// The lead answers `earlier` plain requests, then asks for `names` as subagents and answers. A subagent answers at
/// once, or runs `steps` `bash` commands first.
fn gateway(
    names: &'static [&'static str],
    steps: usize,
    subagent_prompt: u64,
    mut earlier: usize,
) -> Magpie {
    Magpie::answering(move |req| {
        if sys(req).starts_with(SUMMARISING) {
            return says("The person asked the agent to remember a snack.");
        }
        let first = results(&req.body).is_empty();
        if subagent(req) {
            return if results(&req.body).len() < steps {
                Reply::Asked(
                    vec![call("call_step", "bash", json!({"command": "true"}))],
                    usage(subagent_prompt, 1),
                )
            } else {
                Reply::Stream(vec!["Looked.".into()], Some(usage(subagent_prompt, 1)))
            };
        }
        if earlier > 0 {
            earlier -= 1;
            return Reply::Stream(vec![earlier_answer()], Some(usage(500, 3)));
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

/// Checks the rows of the last turn against the requests the gateway got after the `before` of earlier turns: the
/// lead's two requests as `turn` rows, every other as a `subagent` row. Returns the sum of their `total_tokens`.
async fn recorded(db: &Database, m: &Magpie, before: usize, model: &str) -> i64 {
    let turn = db_row(
        db,
        "SELECT turn_id, usage FROM talk.turns ORDER BY seq DESC LIMIT 1",
    )
    .await;
    let (turn_id, turn_usage): (uuid::Uuid, Value) = (turn.get(0), turn.get(1));
    let rows = db_rows(
        db,
        &format!("SELECT purpose, turn_id, model, usage, failed FROM public.model_calls WHERE turn_id = '{turn_id}'"),
    )
    .await;
    let requests = m.requests().len() - before;
    assert!(
        rows.len() == requests,
        "{} rows for {requests} requests",
        rows.len()
    );
    for r in &rows {
        assert!(
            r.get::<_, Option<uuid::Uuid>>(1) == Some(turn_id)
                && r.get::<_, String>(2) == model
                && !r.get::<_, bool>(4)
        );
    }
    let purposes: Vec<String> = rows.iter().map(|r| r.get(0)).collect();
    let lead = purposes.iter().filter(|p| *p == "turn").count();
    let subagents = purposes.iter().filter(|p| *p == "subagent").count();
    assert!(
        lead == 2 && subagents == requests - 2,
        "{purposes:?} for {requests} requests"
    );
    // What the next turn's compaction trigger reads is the lead's own last call.
    assert!(turn_usage == counted(LEAD_LAST.0, LEAD_LAST.1));
    rows.iter()
        .map(|r| r.get::<_, Value>(3)["total_tokens"].as_i64().unwrap())
        .sum()
}

fn lead_total() -> i64 {
    i64::try_from(LEAD_FIRST.0 + LEAD_FIRST.1 + LEAD_LAST.0 + LEAD_LAST.1).unwrap()
}

fn delegate(id: &str) -> Reply {
    call1(
        id,
        "task",
        json!({"context": "Check the build.", "tasks": [
            {"task": format!("Look at {id}."), "solutionSpace": "one look", "name": id}
        ]}),
    )
}

#[tokio::test]
async fn one_subagent_budget_across_retry_and_reopen() {
    let db = alpha_db("subagent_turn_budget");
    db_exec(
        &db,
        "UPDATE world.agents SET context_window = $1 WHERE agent_id = 'alpha'",
        &[&WINDOW],
    )
    .await;
    let mut lead = 0;
    let mut spent = 0;
    let m = Magpie::answering(move |req| {
        if sys(req).starts_with(SUMMARISING) {
            return says("The person asked the agent to remember a snack.");
        }
        if subagent(req) {
            spent += 1;
            // Four helpers spend 30 + 30 + 30 + 29. The next wants two requests.
            return match spent {
                30 | 60 | 90 | 119 | 121.. => says("Looked."),
                _ => call1(
                    &format!("step_{spent}"),
                    "bash",
                    json!({"command": format!("echo {spent}")}),
                ),
            };
        }
        lead += 1;
        match lead {
            1 => Reply::Stream(vec![earlier_answer()], Some(usage(500, 3))),
            2 => says("Second answer."),
            3..=6 => delegate(&format!("helper{lead}")),
            7 => Reply::Cut,
            8 => delegate("last"),
            // Cross the window threshold on a tool round to hold and reopen.
            9 => Reply::Asked(
                vec![call("lookup", "search", json!({"query": "zzqxvk"}))],
                usage(3_500, 3),
            ),
            10 => delegate("reopened"),
            12 => delegate("fresh"),
            _ => says("Done."),
        }
    });
    let core = Core::start(&db, &m);
    for msg in ["Remember the snack.", "A second request.", "Delegate."] {
        say_ok(&core, msg).await;
    }
    let sent = m.requests();
    let leads: Vec<_> = sent
        .iter()
        .filter(|r| !subagent(r) && !sys(r).starts_with(SUMMARISING))
        .collect();
    assert_eq!(leads.len(), 11);
    assert!(
        leads[9].body["messages"]
            .to_string()
            .contains("Earlier in this conversation")
    );
    let count = |id: &str| {
        sent.iter()
            .take_while(|r| !results(&r.body).iter().any(|(call, _)| call == id))
            .filter(|r| subagent(r))
            .count()
    };
    assert_eq!(
        (count("helper6"), count("last"), count("reopened")),
        (119, 120, 120)
    );
    assert!(result(&m, "last").contains("are used up"));
    assert!(result(&m, "reopened").contains("no more can start in this turn"));
    let rows = "SELECT count(*) FROM public.model_calls WHERE purpose = 'subagent' AND turn_id = (SELECT turn_id FROM talk.turns ORDER BY seq DESC LIMIT 1)";
    assert_eq!(db_one::<i64>(&db, rows).await, 120);
    say_ok(&core, "Delegate again.").await;
    assert_eq!(
        m.requests()[sent.len()..]
            .iter()
            .filter(|r| subagent(r))
            .count(),
        1
    );
    assert_eq!(db_one::<i64>(&db, rows).await, 1);
}

#[tokio::test]
async fn a_subagent_that_answers_at_once_leaves_a_row() {
    let db = alpha_db("subagent_calls_at_once");
    let m = gateway(&["Looker"], 0, 7, 0);
    let core = Core::start(&db, &m);
    done(&say(&core, "Have a helper look.").await);
    assert!(m.requests().len() == 3);
    assert!(recorded(&db, &m, 0, "test-model").await == lead_total() + 8);
}

#[tokio::test]
async fn a_subagent_that_runs_a_command_leaves_a_row_for_each_request() {
    let db = alpha_db("subagent_calls_with_step");
    let m = gateway(&["Looker"], 1, 7, 0);
    let core = Core::start(&db, &m);
    done(&say(&core, "Have a helper look.").await);
    assert!(m.requests().len() == 4);
    assert!(recorded(&db, &m, 0, "test-model").await == lead_total() + 16);
}

#[tokio::test]
async fn two_subagents_in_one_call_leave_a_row_for_each_request() {
    let db = alpha_db("subagent_calls_two");
    let m = gateway(&["First", "Second"], 0, 7, 0);
    let core = Core::start_with_args(&db, &m, &["--engine-limit", "1"]);
    done(&say(&core, "Have two helpers look.").await);
    assert!(m.requests().len() == 4);
    assert!(recorded(&db, &m, 0, "test-model").await == lead_total() + 16);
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
    let m = gateway(&["Looker"], 0, 7, 0);
    let core = Core::start(&db, &m);
    done(&say(&core, "Have a helper look.").await);
    assert!(
        m.requests()
            .iter()
            .all(|r| r.body["model"] == "hub/route/test:model"
                && r.body["reasoning_effort"] == "high")
    );
    recorded(&db, &m, 0, "hub/route/test:model").await;
}

#[tokio::test]
async fn a_subagent_with_a_long_prompt_does_not_compact_the_conversation() {
    let db = alpha_db("subagent_calls_long");
    db_exec(
        &db,
        "UPDATE world.agents SET context_window = $1 WHERE agent_id = 'alpha'",
        &[&WINDOW],
    )
    .await;
    // Over three quarters of the window: the length of the subagent's own conversation, not of this one.
    let m = gateway(&["Looker"], 2, 3_500, 2);
    let core = Core::start(&db, &m);
    for msg in ["Please remember the plum dumpling.", "A second request."] {
        done(&say(&core, msg).await);
    }
    done(&say(&core, "Have a helper look.").await);
    let sent = m.requests();
    assert!(sent.len() == 7 && sent.iter().all(|r| !sys(r).starts_with(SUMMARISING)));
    assert!(recorded(&db, &m, 2, "test-model").await == lead_total() + 3 * 3_501);
}

/// A subagent runs on the agent's own model unless a size is chosen, so its result would tell the agent which one it has.
#[tokio::test]
async fn a_subagents_result_names_neither_the_model_nor_the_effort() {
    is_told_without_its_model("engine_task_unnamed", false, "Looked.").await;
}

#[tokio::test]
async fn a_failed_subagents_result_names_neither_the_model_nor_the_effort() {
    is_told_without_its_model(
        "engine_task_unnamed_failure",
        true,
        "the request is refused",
    )
    .await;
}

async fn is_told_without_its_model(db_name: &str, fails: bool, said: &str) {
    let db = alpha_db(db_name);
    db.lina_core(&[
        "agent",
        "set",
        "alpha",
        "--model",
        "hub/route/test:model",
        "--reasoning-effort",
        "high",
    ]);
    let m = Magpie::answering(move |req| {
        if subagent(req) && fails {
            Reply::Status(400, "the request is refused".into())
        } else if subagent(req) {
            says("Looked.")
        } else if results(&req.body).is_empty() {
            rcall!("call_task", task {"context": "Check the build.", "tasks": [{"task": "Look.", "solutionSpace": "one look", "name": "Looker"}]})
        } else {
            says("Done.")
        }
    });
    let core = Core::start(&db, &m);
    say_ok(&core, "Have a helper look.").await;
    let told = results(&last_body(&m));
    let [(_, told)] = told.as_slice() else {
        panic!("{told:?}")
    };
    has! { told; "<task-result", said };
    lacks! { told; "test:model", "lina-0", "high" };
}

/// World on with a judge set, so what the agent says in a social turn is checked before the person sees it.
async fn with_world_and_judge(name: &str) -> Database {
    let db = alpha_db(name);
    db.world_on();
    owner(&db)
        .await
        .batch_execute(
            r#"INSERT INTO public.settings (rev, by, base, settings, changes) VALUES (1, '{"kind": "test"}', 0,
                   '{"model_uses": {"judge": {"model": "judge-small", "reasoning_effort": "low"}}}', '[]')"#,
        )
        .await
        .unwrap();
    db
}

/// The first tool call of such a turn starts the model over from what is stored. What the turn delegated is work, so it
/// ends whole first, as with World off (lina#181).
#[tokio::test]
async fn work_that_ends_the_check_of_a_reply_leaves_its_subagents_running() {
    for beside in [false, true] {
        let db = with_world_and_judge(&format!("subagent_reply_check_{beside}")).await;
        let m = Magpie::answering(move |req| {
            if req.body["tools"].is_null() {
                return says("");
            }
            let first = results(&req.body).is_empty();
            if subagent(req) {
                return if first {
                    bash("call_step", "true")
                } else {
                    says("Looked at the whole build.")
                };
            }
            if !first {
                return says("The build is fine.");
            }
            let task = json!({"context": "Check the build.", "tasks": [
                {"task": "Look.", "solutionSpace": "one look", "name": "Looker"}
            ]});
            let mut made = vec![("call_task", "task", task)];
            if beside {
                made.insert(
                    0,
                    (
                        "call_ink",
                        "todo_open",
                        json!({"what": "Buy ink", "own": true}),
                    ),
                );
            }
            calls(&made)
        });
        let core = Core::start(&db, &m);
        say_ok(&core, "How was your morning?").await;
        let asked = m.requests();
        let helper = asked.iter().filter(|req| subagent(req)).count();
        assert_eq!(helper, 2, "beside={beside}: the subagent's requests");
        let last = asked
            .iter()
            .rfind(|req| !subagent(req) && !req.body["tools"].is_null())
            .unwrap();
        let told = results(&last.body);
        let (_, told) = told.iter().find(|(id, _)| id == "call_task").unwrap();
        has! { told; "Looked at the whole build." };
        lacks! { told; "was paused" };
    }
}

/// What a turn leaves running lives until the next turn of the conversation ends, with World on as with World off, also
/// when work starts the model over on a new engine (lina#181, lina#1955).
#[tokio::test]
async fn a_process_a_turn_leaves_running_lives_as_long_with_world_on() {
    for start in ["nohup", "setsid"] {
        for world in [false, true] {
            // A command line no other process has.
            let command = format!("sleep 300.{}{}", std::process::id(), usize::from(world));
            let name = format!("left_running_{start}_{world}");
            let db = if world {
                with_world_and_judge(&name).await
            } else {
                alpha_db(&name)
            };
            let serve = format!(
                r#"{start} sh -c 'echo $$ >> "$TMPDIR/pid"; exec {command}' >/dev/null 2>&1 &"#
            );
            // The process, and whether it still lived when the next turn asked the model: its first turn has ended whole then.
            let left: Arc<Mutex<(String, Option<bool>)>> = Arc::default();
            let seen = left.clone();
            let served = command.clone();
            let m = Magpie::answering(move |req| {
                if req.body["tools"].is_null() {
                    return says("");
                }
                if results(&req.body).is_empty() {
                    return bash("call_serve", &serve);
                }
                if req.body.to_string().contains("And now?") {
                    let mut left = seen.lock().unwrap();
                    let alive = support::runs(&left.0, &command);
                    left.1.get_or_insert(alive);
                }
                says("It is running.")
            });
            let core = Core::start(&db, &m);
            say_ok(&core, "How was your morning?").await;
            let lead = m
                .requests()
                .iter()
                .filter(|req| !req.body["tools"].is_null())
                .count();
            // A process of `nohup` keeps the engine from pausing, so the reply behind the call is written twice.
            let again = usize::from(world && start == "nohup");
            assert_eq!(lead, 2 + again, "{name}");
            let said = "SELECT count(*) FROM talk.messages WHERE role = 'assistant' AND content = 'It is running.'";
            assert_eq!(db_one::<i64>(&db, said).await, 1, "{name}");
            let pid = fs::read_to_string(written(&core.home, "pid").await).unwrap();
            assert_eq!(pid.lines().count(), 1, "{name}: started once");
            left.lock().unwrap().0 = pid.trim().to_owned();
            // Its shell writes the number before it becomes the command.
            until(&format!("{name}: {served}"), || async {
                support::runs(pid.trim(), &served).then_some(())
            })
            .await;
            say_ok(&core, "And now?").await;
            assert_eq!(left.lock().unwrap().1, Some(true), "{name}");
            gone(pid.trim()).await;
        }
    }
}
