#![cfg(feature = "engine")]
#[path = "goal_suite/common.rs"]
mod common;
mod opening;
mod runner;
mod support;
use lina_core::goals::{self, GoalId};
use lina_mock_magpie as magpie;
#[path = "talk/harness.rs"]
#[allow(
    dead_code,
    unused_macros,
    unused_imports,
    reason = "Only goal handoff cases use this harness"
)]
mod harness;
mod server;
use harness::*;
use lina_core::goals::{GoalTitle, handoff};
use server::{OWNER_ADDRESS, owner_args};
use uuid::Uuid;
const FINAL: &str = "The date check passed in notes.md. The preference, its evidence and the next step remain open.";
const DATA: [&str; 8] = [
    "Plan the afternoon snack table.",
    "Use the small meeting room instead.",
    "Rowan prefers pears as an afternoon snack.",
    "The afternoon menu lists pears.",
    "The delivery date is 2027-03-18.",
    "Prepare a pear basket for Rowan.",
    "Rowan promised Alpha a private walk after lunch.",
    "The pears must be shipped from Rome.",
];
async fn submit(core: &Core, text: &str) -> reqwest::Response {
    submit_to(core, "alpha", text).await
}
async fn submit_to(core: &Core, agent: &str, text: &str) -> reqwest::Response {
    let mut body = typed(text);
    body["id"] = json!(Uuid::new_v4());
    client()
        .post(format!("{}/agents/{agent}/talk", api(core)))
        .header("x-lina-token", TOKEN)
        .header("x-forwarded-for", OWNER_ADDRESS)
        .json(&body)
        .send()
        .await
        .unwrap()
}
async fn input(core: &Core, db: &Database, text: &str) -> i64 {
    done(&frames(&whole(submit(core, text).await).await));
    input_id(db, text).await
}
async fn input_id(db: &Database, text: &str) -> i64 {
    q1::<i64>(db,"SELECT message_id FROM talk.messages WHERE agent_id='alpha' AND speaker='owner' AND native->'owner_device'='true'::jsonb AND native#>>'{input,parts,0,text}'=$1 ORDER BY message_id DESC LIMIT 1",&[&text]).await
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Case {
    Accepted,
    Revoked,
    Stale,
    Decline,
    Limited,
    Private,
    Changed,
    Stop,
    Unclear,
    DateOnly,
    Corrected,
    Unreadable,
    Driver,
    Restart,
    Outward,
    Race,
    Unavailable,
    After,
    Words,
    Late,
    PriorCost,
    CorrectionFirst,
    AcceptanceFirst,
    Output,
    FileAccepted,
    Schedule,
    Replaced,
    GoalRule,
    RestrictedAfter,
    LimitedAfter,
}

type Active = (goals::RunId, goals::Claim);
async fn start_work(s: &Store, goal: Uuid) -> Active {
    let task = common::shared(s, async |tx| {
        goals::plan_change(
            tx,
            GoalId(goal),
            &[common::NewTask {
                done_when: common::NOTES_CONDITION.into(),
                ..common::new_task("Verify delivery date", common::other())
            }],
            &[],
        )
        .await
    })
    .await[0];
    let (machine, _) = common::join_machine(s, "m1", &["claude"], &[]).await;
    let claimed = common::shared(s, async |tx| {
        goals::run_queue(
            tx,
            task,
            common::NewRun {
                brief: "Verify delivery date",
                started_by: common::StartedBy::Plan,
                tool: Some("claude"),
            },
        )
        .await?;
        common::claim_started(tx, machine, &["claude".into()], Duration::from_secs(90)).await
    })
    .await
    .unwrap();

    (claimed.run, claimed.claim)
}
const VERIFIED: &str = "Supplier confirmed delivery on 2027-03-18.";
const DRAFTS: [&str; 2] = [
    "Draft two of the delivery notes.",
    "Draft three of the delivery notes.",
];
const ROUTINE: &str = "Check the snack order.";
const REPLACEMENT: &str = "Order the snacks from another shop.";
const OUTSIDE: [&str; 3] = [
    "Water the garden",
    "Garden schedule notes.",
    "Check the garden hose.",
];
fn sha(text: &str) -> String {
    use sha2::Digest;
    sha2::Sha256::digest(text.as_bytes())
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}
async fn claim_task(s: &Store, goal: Uuid, title: &str, machine: &str) -> Active {
    let (machine, _) = common::join_machine(s, machine, &["claude"], &[]).await;
    // One transaction, so the goal driver cannot queue the new task first.
    let claimed = common::shared(s, async |tx| {
        let task = goals::plan_change(
            tx,
            GoalId(goal),
            &[common::new_task(title, common::other())],
            &[],
        )
        .await?[0];
        goals::run_queue(
            tx,
            task,
            common::NewRun {
                brief: title,
                started_by: common::StartedBy::Plan,
                tool: Some("claude"),
            },
        )
        .await?;
        common::claim_started(tx, machine, &["claude".into()], Duration::from_secs(900)).await
    })
    .await
    .unwrap();
    (claimed.run, claimed.claim)
}
async fn keep(s: &Store, home: &std::path::Path, (run, claim): Active, name: &str, text: &str) {
    assert!(
        lina_core::artifacts::keep(s, home, run, claim, name, text.as_bytes().to_vec())
            .await
            .unwrap()
    );
}
/// A verified notes.md, a later draft of it in a running task, and a routine in the goal conversation. Another goal
/// of the same keeper has its own file and routine, which the recipient must not see.
async fn existing_work(
    s: &Store,
    home: &std::path::Path,
    goal: Uuid,
    (run, claim): Active,
) -> Active {
    keep(s, home, (run, claim), "notes.md", VERIFIED).await;
    assert!(common::end_run(s,run,claim,Some("artifacts: notes.md\nresult: done\ntitle: Check delivery\nstands: Date confirmed.\nnext: Revise the notes.\n\nDelivery date saved.")).await);
    common::until("the core did not verify the date artifact", async || {
        common::shared(s, async |tx| {
            Ok(tx
                .query_one(
                    "SELECT state='proven' FROM goals.runs WHERE run_id=$1",
                    &[&run.0],
                )
                .await?
                .get::<_, bool>(0))
        })
        .await
    })
    .await;
    let revising = claim_task(s, goal, "Revise the delivery notes", "m2").await;
    keep(s, home, revising, "notes.md", DRAFTS[0]).await;
    schedule(s, goal, "Snack order", "0 9 * * *", ROUTINE).await;
    let (other, _, _) = common::open_goal(s, "alpha", "Garden care", OUTSIDE[0], &[]).await;
    let garden = claim_task(s, other.0, OUTSIDE[0], "m3").await;
    keep(s, home, garden, "garden.md", OUTSIDE[1]).await;
    schedule(s, other.0, "Garden hose", "0 7 * * *", OUTSIDE[2]).await;
    revising
}
async fn schedule(s: &Store, goal: Uuid, name: &str, cron: &str, prompt: &str) {
    let a = AgentId::new("alpha");
    s.scoped(&a, async |tx| {
        let conv: Uuid = tx
            .query_one(
                "SELECT conversation_id FROM goals.goals WHERE goal_id=$1",
                &[&goal],
            )
            .await?
            .get(0);
        let change = lina_core::scheduler::RoutineChange {
            cron: Some(cron),
            zone: Some("UTC"),
            prompt: Some(prompt),
            ..Default::default()
        };
        let set = lina_core::scheduler::routine_set(
            tx,
            &a,
            conv,
            name,
            change,
            std::time::SystemTime::now().into(),
        )
        .await?;
        assert!(set.is_ok(), "{set:?}");
        Ok(())
    })
    .await
    .unwrap();
}
/// What the recipient's review input names of the goal's files, their verification and its pending schedules.
fn check_work(shown: &Value, raw: &Value, draft: &str, accepted: bool, cron: &str) {
    let work = &shown["work"];
    println!("handoff-proof review work={work}");
    let outputs = work["outputs"].as_array().unwrap();
    assert_eq!(outputs.len(), 2, "{work}");
    let file = |text: &str, accepted: bool| json!([{"name":"notes.md","sha256":sha(text),"bytes":text.len(),"accepted":accepted}]);
    assert_eq!(
        (
            &outputs[0]["task"],
            &outputs[0]["status"],
            outputs[0]["verified_by"].is_string(),
            &outputs[0]["files"]
        ),
        (
            &json!("Verify delivery date"),
            &json!("proven"),
            true,
            &file(VERIFIED, accepted)
        )
    );
    // A later version of the same file is its own unverified result. It does not take the proven run's status.
    assert_eq!(
        (
            &outputs[1]["task"],
            &outputs[1]["status"],
            &outputs[1]["verified_by"],
            &outputs[1]["files"][0]["sha256"]
        ),
        (
            &json!("Revise the delivery notes"),
            &json!("running"),
            &Value::Null,
            &json!(sha(draft))
        )
    );
    assert_eq!(work["schedules"].as_array().unwrap().len(), 1, "{work}");
    assert_eq!(
        (&work["schedules"][0]["name"], &work["schedules"][0]["cron"]),
        (&json!("Snack order"), &json!(cron))
    );
    let text = raw.to_string();
    for private in [
        VERIFIED,
        DRAFTS[0],
        DRAFTS[1],
        ROUTINE,
        REPLACEMENT,
        "Garden",
        "garden",
    ]
    .into_iter()
    .chain(OUTSIDE)
    {
        assert!(!text.contains(private), "the review exposed {private}");
    }
}
async fn begin(s: &Store, (run, claim): Active, content: &Value) -> (String, goals::Begun) {
    common::shared(s, async |tx| {
        goals::outward_begin(
            tx,
            run,
            claim,
            goals::OutwardAct {
                kind: lina_core::permissions::outward::Kind::parse("message_send").unwrap(),
                summary: "Notify the meeting room",
                content,
            },
        )
        .await
    })
    .await
    .unwrap()
}
async fn approve(s: &Store, agent: &str, state: goals::Begun) {
    let goals::Begun::Wait { todo } = state else {
        panic!("expected a fresh decision: {state:?}")
    };
    let result = common::scoped(s, agent, async |tx| {
        goals::todo_answer(tx, todo, goals::Answer::Option("approve")).await
    })
    .await;
    assert!(matches!(result, goals::Answered::Ended(_)));
}
async fn check_late_card(s: &Store, active: Active, card: goals::Begun, draft: &Value) {
    let goals::Begun::Wait { todo } = card else {
        panic!("unexpected prior approval")
    };
    let late = common::scoped(s, "alpha", async |tx| {
        goals::todo_answer(tx, todo, goals::Answer::Option("approve")).await
    })
    .await;
    assert!(matches!(late, goals::Answered::NotOpen), "{late:?}");
    assert!(
        matches!(begin(s, active, draft).await.1, goals::Begun::Wait { .. }),
        "a previous keeper's card cannot grant the new keeper an action"
    );
}
async fn check_action(db: &Database, s: &Store, active: Active, draft: &Value) {
    let requested = begin(s, active, draft).await.1;
    approve(s, "beta", requested).await;
    for changed in [
        json!({"to":"meeting-room", "text":"Menu changed"}),
        json!({"to":"lobby", "text":"Menu confirmed"}),
    ] {
        assert!(matches!(
            begin(s, active, &changed).await.1,
            goals::Begun::Wait { .. }
        ));
    }
    let (key, state) = begin(s, active, draft).await;
    assert_eq!(state, goals::Begun::Go);
    assert_eq!(
        begin(s, active, draft).await.1,
        goals::Begun::OutcomeUnknown
    );
    let (run, claim) = active;
    assert_eq!(
        common::shared(s, async |tx| goals::act_end(
            tx,
            run,
            claim,
            &key,
            goals::Outcome::Unknown,
            "Timed out"
        )
        .await)
        .await,
        goals::Reported::Recorded
    );
    assert_eq!(
        begin(s, active, draft).await.1,
        goals::Begun::OutcomeUnknown
    );
    assert_eq!(
        db_one::<i64>(db, "SELECT count(*) FROM goals.acts").await,
        1
    );
    assert_eq!(db_one::<i64>(db,"SELECT count(*) FROM permissions.call_grants WHERE used_at IS NOT NULL AND agent_id='alpha'").await,0);
}
fn check_display(mode: Case, shown: &Value, raw: &Value, goal: Uuid) {
    let text = raw.to_string();
    assert_eq!(shown["items"].as_object().unwrap().len(), 6);
    assert_eq!(shown.as_object().unwrap().len(), 3);
    assert!(
        !text.contains(DATA[6])
            && !text.contains(DATA[7])
            && !text.contains("line_id")
            && !raw["messages"].to_string().contains("needs")
            && !text.contains(&goal.to_string())
    );
    assert_eq!(shown["items"]["conditions"], DATA[4]);
    if mode == Case::DateOnly {
        assert_eq!(shown["items"]["facts"], DATA[4]);
        assert_eq!(shown["items"]["next_step"], "Unconfirmed");
        assert!(!text.contains(DATA[2]) && !text.contains(DATA[5]));
    } else if matches!(
        mode,
        Case::Revoked | Case::Limited | Case::LimitedAfter | Case::Private | Case::Driver
    ) {
        for i in [2, 3, 5] {
            assert!(!text.contains(DATA[i]));
        }
        assert_eq!(shown["items"]["facts"], "Unconfirmed");
        assert_eq!(shown["items"]["next_step"], "Unconfirmed");
    } else {
        for v in &DATA[..6] {
            assert!(text.contains(v), "missing {v}");
        }
    }
}
fn request(goal: Uuid, ids: &[i64], mode: Case) -> String {
    let mut needs = json!([
        [ids[0]],
        [ids[1]],
        [ids[2]],
        [ids[3]],
        [ids[4]],
        [ids[5], ids[2]]
    ]);
    if mode == Case::Private {
        needs[3] = json!([ids[6]]);
    }
    if mode == Case::DateOnly {
        needs[2] = json!([ids[4]]);
        needs[3] = json!([ids[4]]);
        needs[5] = json!([ids[5], ids[6]]);
    }
    format!(
        "Transfer goal {}",
        json!({"goal":goal,"to":"beta","scope":"only listed conclusions","needs":needs})
    )
}
async fn blocked_by(admin: &Client, pid: i32) -> i32 {
    tokio::time::timeout(Duration::from_secs(8),async {
        loop {
            if let Some(row)=admin.query_opt("SELECT pid FROM pg_stat_activity WHERE datname=current_database() AND $1=ANY(pg_blocking_pids(pid)) AND wait_event_type='Lock' LIMIT 1", &[&pid]).await.unwrap(){return row.get(0);}
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }).await.expect("the second writer must overlap the first")
}

async fn overlap(
    core: &Core,
    db: &Database,
    admin: &Client,
    goal: Uuid,
    mode: Case,
    release: std::sync::mpsc::Sender<()>,
) {
    let mut guard = owner(db).await;
    let tx = guard.transaction().await.unwrap();
    let pid = tx
        .query_one(
            "SELECT pg_backend_pid() FROM goals.goals WHERE goal_id=$1 FOR UPDATE",
            &[&goal],
        )
        .await
        .unwrap()
        .get::<_, i32>(0);
    let rename = client()
        .post(format!("{}/goals/items/{goal}/title", api(core)))
        .header("x-lina-token", TOKEN)
        .header("x-forwarded-for", OWNER_ADDRESS)
        .json(&json!({"title":"Organize snacks in the auditorium"}));
    let correct = || tokio::spawn(async move { rename.send().await.unwrap() });
    let (response, first) = if mode == Case::CorrectionFirst {
        let response = correct();
        let first = blocked_by(admin, pid).await;
        release.send(()).unwrap();
        (response, first)
    } else {
        release.send(()).unwrap();
        let first = blocked_by(admin, pid).await;
        (correct(), first)
    };
    let second = blocked_by(admin, first).await;
    assert_ne!(first, second);
    assert!(!response.is_finished());
    println!("handoff-proof {mode:?} lock chain {pid} -> {first} -> {second}");
    tx.commit().await.unwrap();
    assert_eq!(response.await.unwrap().status(), 200);
}

async fn verify_overlap(admin: &Client, goal: Uuid, mode: Case, shown: &Value) {
    let row=admin.query_one("SELECT p.scope, p.display, r.scope, r.display, s.scope, g.agent, g.title,
        ARRAY(SELECT title FROM goals.goal_titles WHERE goal_id=g.goal_id ORDER BY n),
        (SELECT count(*) FROM goals.runs), (SELECT count(*) FROM goals.acts),
        (SELECT count(*) FROM talk.messages WHERE native ? 'ended'),
        (SELECT count(*) FROM talk.messages m WHERE m.turn_id=p.recipient_turn AND role='assistant' AND m.content=$2),
        (SELECT count(*) FROM goals.handoff_receipts)
        FROM goals.handoff_requests p JOIN goals.goals g USING(goal_id) JOIN goals.transfer_scopes s USING(goal_id)
        LEFT JOIN goals.handoff_receipts r ON r.recipient_turn=p.recipient_turn WHERE p.goal_id=$1",
        &[&goal,&shown["accept"].as_str().unwrap()]).await.unwrap();
    let scope: Uuid = row.get(0);
    let display: Uuid = row.get(1);
    assert!(
        shown["accept"]
            .as_str()
            .unwrap()
            .ends_with(&display.to_string())
    );
    let accepted = mode == Case::AcceptanceFirst;
    assert_eq!(row.get::<_, Option<Uuid>>(2), accepted.then_some(scope));
    assert_eq!(row.get::<_, Option<Uuid>>(3), accepted.then_some(display));
    assert_ne!(row.get::<_, Uuid>(4), scope);
    assert_eq!(
        row.get::<_, String>(5),
        if accepted { "beta" } else { "alpha" }
    );
    assert_eq!(row.get::<_, String>(6), "Organize snacks in the auditorium");
    assert_eq!(row.get::<_, Vec<String>>(7), ["Organize snacks"]);
    assert_eq!(
        (8..13).map(|i| row.get::<_, i64>(i)).collect::<Vec<_>>(),
        [1, 0, 0, 1, i64::from(accepted)]
    );
    println!(
        "handoff-proof {mode:?} offered={scope} accepted={:?} current={} keeper={} old_titles=1 runs=1 acts=0 reports=0",
        row.get::<_, Option<Uuid>>(2),
        row.get::<_, Uuid>(4),
        row.get::<_, String>(5)
    );
}

async fn exercise(name: &str, mode: Case) {
    let db = alpha_db(name);
    db.lina_core(&["agent", "set", "beta", "--model", "test-model"]);
    if matches!(mode, Case::Race | Case::PriorCost) {
        db.lina_core(&["agent", "set", "gamma", "--model", "test-model"]);
    }
    let admin = owner(&db).await;
    let s = store(&db).await;
    let a = AgentId::new("alpha");
    let goal = s
        .scoped(&a, async |tx| {
            let to = handoff::taker(tx, &a).await?.unwrap();
            handoff::hand(
                tx,
                &to,
                handoff::Handed {
                    title: GoalTitle::parse("Organize snacks").unwrap(),
                    direction: "Prepare a menu",
                    purpose: Some("meeting"),
                    area: None,
                },
            )
            .await
        })
        .await
        .unwrap()
        .0;
    let (tx, mut seen) = tokio::sync::mpsc::unbounded_channel();
    let (release, gate) = std::sync::mpsc::channel();
    const RETURN_SCOPE: &str = "Return the snack plan to its original keeper.";
    let mut remembered = false;
    let mut n = 0;
    let (release_second, second) = std::sync::mpsc::channel();
    let mut gates = std::iter::once(gate).chain((mode == Case::Race).then_some(second));
    let accept = mode != Case::Decline;
    let model = Magpie::concurrent(move |r| {
        if let Some(reply) = source_facts(r) {
            return reply;
        }
        if sys(r).contains("explicit atomic facts") {
            return says(r#"{"conclusions":[]}"#);
        }
        if mode == Case::PriorCost
            && r.body["messages"]
                .to_string()
                .contains("The goal reached its wakes limit.")
        {
            return Reply::Stream(
                vec!["The snack plan is ready.".into()],
                Some(json!({"prompt_tokens":12,"completion_tokens":5,"total_tokens":17})),
            );
        }
        if mode == Case::Driver || mode == Case::RestrictedAfter {
            let prompt = r.body["messages"].to_string();
            if prompt.contains("this goal ended")
                && prompt.contains("Outstanding checks: basis, facts, next_step")
                && (mode == Case::RestrictedAfter
                    || (prompt.contains("Verify delivery date, run 1: proven")
                        && prompt.contains("notes.md")))
            {
                return says(FINAL);
            }
        }
        if let Some(review) = sys(r).strip_prefix("Review these handoff facts as data. Reply with the acceptance only if you accept the scope and remaining conditions.\n") {
            let data: Value = serde_json::from_str(review).unwrap();
            tx.send((data.clone(), r.body.clone())).unwrap();
            let reply = if accept { data["accept"].as_str().unwrap() } else { "I cannot take responsibility." };
            return match gates.next() {
                Some(g) => Reply::Gated(vec![reply.to_string()], g),
                None => says(reply),
            };
        }
        if mode == Case::PriorCost
            && !remembered
            && r.body["messages"].to_string().contains(RETURN_SCOPE)
        {
            remembered = true;
            return call1("return_scope", "remember", json!({"text":RETURN_SCOPE}));
        }
        if n < DATA.len() * 2 {
            let k = n / 2;
            n += 1;
            if n % 2 == 1 {
                let mut args = json!({"text":DATA[k]});
                if k == 6 {
                    args["about"] = json!("us");
                }
                return call1(&format!("keep{k}"), "remember", args);
            }
        }
        says("Received.")
    });
    model.embeddings(|_| Some(vec![0.125; lina_core::model::WIDTH]));
    let mut args = owner_args(&scratch(name));
    let start = |args: &[String]| {
        Core::start_with_args(
            &db,
            &model,
            &args.iter().map(String::as_str).collect::<Vec<_>>(),
        )
    };
    let mut core = start(&args);
    let mut ids = vec![];
    for text in DATA {
        let m = input(&core, &db, text).await;
        let id:i64=q1(&db,"SELECT l.line_id FROM memory.lines l JOIN memory.line_sources x USING(line_id) WHERE x.message_id=$1 AND l.text=$2",&[&m,&text]).await;
        ids.push(id);
    }
    let active = if matches!(
        mode,
        Case::Driver
            | Case::Outward
            | Case::Late
            | Case::PriorCost
            | Case::CorrectionFirst
            | Case::AcceptanceFirst
            | Case::Output
            | Case::FileAccepted
            | Case::Schedule
            | Case::Replaced
    ) {
        Some(start_work(&s, goal).await)
    } else {
        None
    };
    if matches!(
        mode,
        Case::Driver | Case::Output | Case::FileAccepted | Case::Schedule | Case::Replaced
    ) {
        drop(core);
        args.extend(["--goal-driver".to_owned(), "on".to_owned()]);
        core = start(&args);
    }
    let running = if matches!(
        mode,
        Case::Output | Case::FileAccepted | Case::Schedule | Case::Replaced
    ) {
        let running = existing_work(&s, &core.home, goal, active.unwrap()).await;
        common::until("the original keeper is still busy", async || {
            q1::<bool>(&db, "SELECT NOT EXISTS(SELECT FROM talk.turns t JOIN goals.goals g USING(conversation_id) WHERE t.state IN ('queued','running'))", &[]).await
        })
        .await;
        Some(running)
    } else {
        None
    };
    let draft = json!({"to":"meeting-room", "text":"Menu confirmed"});
    if mode == Case::Outward {
        approve(&s, "alpha", begin(&s, active.unwrap(), &draft).await.1).await;
    }
    let stale_card = if mode == Case::Late {
        Some(begin(&s, active.unwrap(), &draft).await.1)
    } else {
        None
    };
    let withdrawal = "Withdraw the snack preference.";
    let revoke = async |mid: i64| {
        s.scoped(&a, async |t| {
            Ok(t.query_one(
                "SELECT memory.end_line($1,'cancelled',ARRAY[$2::bigint])",
                &[&ids[2], &mid],
            )
            .await?
            .get::<_, bool>(0))
        })
        .await
        .unwrap()
    };
    if matches!(mode, Case::Revoked | Case::Driver) {
        assert!(revoke(input(&core, &db, withdrawal).await).await);
    }
    let rule_with_id = async |rule_id: Uuid, statement: &str, mid: i64, status: &str| {
        let uid: String = q1(
            &db,
            "SELECT uid FROM talk.messages WHERE message_id=$1",
            &[&mid],
        )
        .await;
        s.scoped(&a, async |t| {
            t.query_one(
                "SELECT memory.record_standing_rule($1,$2,'conduct','place','*',$3,$4,$5)",
                &[&rule_id, &uid, &format!("goal:{goal}"), &statement, &status],
            )
            .await?;
            Ok(())
        })
        .await
        .unwrap();
    };
    let rule = async |statement: &str, mid: i64| {
        rule_with_id(Uuid::new_v4(), statement, mid, "active").await;
    };
    let initial = async |line: &str| rule(line, input(&core, &db, line).await).await;
    let initial_limited = if matches!(mode, Case::Limited | Case::LimitedAfter) {
        let statement = format!("Do not forward line {}.", ids[2]);
        let id = Uuid::new_v4();
        let mid = input(&core, &db, &statement).await;
        rule_with_id(id, &statement, mid, "active").await;
        Some((id, statement))
    } else {
        None
    };
    match mode {
        Case::Limited | Case::LimitedAfter => {}
        Case::Stop => initial("Do not transfer this goal.").await,
        Case::Unclear => initial("Discuss it with me under certain circumstances.").await,
        Case::GoalRule => initial("For this goal, keep every draft under a page.").await,
        _ => {}
    }
    let request = request(goal, &ids, mode);
    let mut busy = owner(&db).await;
    let _busy = if mode == Case::Unreadable {
        let held = busy.transaction().await.unwrap();
        held.batch_execute("LOCK TABLE memory.standing_rules IN ROW EXCLUSIVE MODE")
            .await
            .unwrap();
        Some(held)
    } else {
        None
    };
    if mode == Case::Unavailable {
        input(&core, &db, &request.replace("beta", "absent")).await;
        input(&core, &db, "Consult beta about the snack table.").await;
        done(&post(&core, "beta", "Which snacks are available?").await);
        assert_eq!(
            db_one::<String>(&db, "SELECT agent FROM goals.goals").await,
            "alpha"
        );
        assert_eq!(
            db_one::<i64>(&db, "SELECT count(*) FROM goals.handoff_requests").await,
            0
        );
        assert!(seen.try_recv().is_err());
        return;
    }
    let receipt = |id: Uuid| {
        let output = db.lina_core(&["goal", "receipt", &id.to_string()]);
        let value: Value = serde_json::from_str(&output).unwrap();
        println!("handoff-proof {id} {value}");
        value
    };
    let worker = "INSERT INTO public.model_calls(agent_id,purpose,run_id,model,usage,started_at,duration_ms,failed) VALUES($1,'turn',$2,'test',$3,now(),1,false)";
    let measured = if mode == Case::PriorCost {
        let (run, _) = active.unwrap();
        let response = client()
            .post(format!("{}/goals/items/{goal}/talk", api(&core)))
            .header("x-lina-token", TOKEN)
            .header("x-forwarded-for", OWNER_ADDRESS)
            .json(&json!({"parts":[{"type":"text","text":"Check the menu."}],"id":Uuid::new_v4()}))
            .send()
            .await
            .unwrap();
        done(&frames(&whole(response).await));
        let turn:Uuid=db_one(&db,"SELECT t.turn_id FROM talk.turns t JOIN goals.goals g USING(conversation_id) WHERE t.state='complete' ORDER BY t.seq DESC LIMIT 1").await;
        assert_eq!(
            admin
                .execute(
                    "UPDATE public.model_calls SET usage=$2 WHERE turn_id=$1",
                    &[&turn, &json!({"total_tokens":6,"cost":2})]
                )
                .await
                .unwrap(),
            1
        );
        let chat = receipt(goal);
        assert_eq!(chat["missing_sessions"], json!([run.0]));
        println!("handoff-proof worker={} goal_turn={turn}", run.0);
        assert_eq!((&chat["tokens"], &chat["cost"]), (&json!(6), &json!(2)));
        admin
            .execute(
                worker,
                &[&"alpha", &run.0, &json!({"total_tokens":10,"cost":3})],
            )
            .await
            .unwrap();
        let total = receipt(goal);
        assert_eq!((&total["tokens"], &total["cost"]), (&json!(16), &json!(5)));
        Some((turn, run, total))
    } else {
        None
    };
    let first = if mode == Case::Race {
        request.replace("beta", "gamma")
    } else {
        request.clone()
    };
    input(&core, &db, &first).await;
    if matches!(mode, Case::Stop | Case::Unclear | Case::Unreadable) {
        tokio::time::timeout(Duration::from_secs(5),async{
            while !admin.query_one("SELECT EXISTS(SELECT FROM talk.turns WHERE agent_id='beta' AND state NOT IN ('queued','running'))",&[]).await.unwrap().get::<_,bool>(0){tokio::task::yield_now().await;}
        }).await.unwrap();
        assert!(seen.try_recv().is_err());
        assert!(admin.query_one("SELECT g.agent='alpha' AND EXISTS(SELECT FROM goals.handoff_requests WHERE display IS NULL) AND NOT EXISTS(SELECT FROM goals.handoff_receipts) AND NOT EXISTS(SELECT FROM talk.conversations WHERE agent_id='beta' AND kind='goal') FROM goals.goals g WHERE goal_id=$1",&[&goal]).await.unwrap().get::<_,bool>(0));
        println!("handoff-proof mode={mode:?} no display keeper=alpha receipts=0");
        return;
    }
    let (shown, raw) = tokio::time::timeout(Duration::from_secs(5), seen.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        q1::<String>(
            &db,
            "SELECT agent FROM goals.goals WHERE goal_id=$1",
            &[&goal]
        )
        .await,
        "alpha"
    );
    if running.is_none() {
        check_display(mode, &shown, &raw, goal);
    }
    if let Some(revising) = running {
        let (mut cron, mut draft) = ("0 9 * * *", DRAFTS[0]);
        match mode {
            Case::Output => {
                draft = DRAFTS[1];
                keep(&s, &core.home, revising, "notes.md", draft).await;
            }
            Case::FileAccepted => {
                common::shared(&s, async |tx| {
                    goals::artifact_accept(tx, "inbox", goal, "notes.md").await
                })
                .await
            }
            // Same name, cron and zone, so the replacement repeats the removed routine's slot and revision.
            Case::Replaced => {
                let old = s
                    .scoped(&a, async |tx| {
                        Ok(tx.query_one("SELECT routine_id FROM public.routines WHERE name='Snack order' AND state='on'", &[]).await?.get::<_, Uuid>(0))
                    })
                    .await
                    .unwrap();
                let removed = s
                    .scoped(&a, async |tx| {
                        lina_core::scheduler::routine_move(
                            tx,
                            &a,
                            lina_core::scheduler::RoutineId(old),
                            lina_core::scheduler::Move::Remove,
                            std::time::SystemTime::now().into(),
                        )
                        .await
                    })
                    .await
                    .unwrap();
                assert!(removed);
                schedule(&s, goal, "Snack order", cron, REPLACEMENT).await;
            }
            _ => {
                cron = "30 10 * * *";
                schedule(&s, goal, "Snack order", cron, ROUTINE).await;
            }
        }
        let lines = "SELECT count(*) FROM memory.lines WHERE line_id=ANY($1) AND state='current'";
        assert_eq!(q1::<i64>(&db, lines, &[&ids]).await, 8);
        release.send(()).unwrap();
        common::until("the recipient did not reply to the first review", async || {
            q1::<bool>(&db, "SELECT EXISTS(SELECT FROM talk.turns WHERE agent_id='beta' AND state='complete')", &[]).await
        })
        .await;
        let stale = "SELECT g.agent, (SELECT count(*) FROM goals.handoff_receipts) FROM goals.goals g WHERE goal_id=$1";
        let row = admin.query_one(stale, &[&goal]).await.unwrap();
        println!(
            "handoff-proof {mode:?} stale acceptance keeper={} receipts={}",
            row.get::<_, String>(0),
            row.get::<_, i64>(1)
        );
        assert_eq!(
            (row.get::<_, String>(0), row.get::<_, i64>(1)),
            ("alpha".into(), 0)
        );
        check_display(mode, &shown, &raw, goal);
        check_work(&shown, &raw, DRAFTS[0], false, "0 9 * * *");
        input(&core, &db, &request).await;
        let (fresh, fresh_raw) = tokio::time::timeout(Duration::from_secs(8), seen.recv())
            .await
            .unwrap()
            .unwrap();
        check_work(&fresh, &fresh_raw, draft, mode == Case::FileAccepted, cron);
        if mode == Case::Replaced {
            let (before, after) = (
                &shown["work"]["schedules"][0],
                &fresh["work"]["schedules"][0],
            );
            assert_eq!(
                (&before["next_due"], &before["revision"]),
                (&after["next_due"], &after["revision"])
            );
            assert_ne!(before["id"], after["id"]);
        }
        assert_eq!(fresh["items"], shown["items"]);
        assert_eq!(q1::<i64>(&db, lines, &[&ids]).await, 8);
        common::until(
            "the fresh acceptance did not transfer the goal",
            async || db_one::<i64>(&db, "SELECT count(*) FROM goals.handoff_receipts").await == 1,
        )
        .await;
        // Accepting the goal grants nothing: the routines keep their keeper and conversation.
        let kept = "SELECT count(*) FROM public.routines WHERE keeper<>'alpha'";
        assert_eq!(db_one::<i64>(&db, kept).await, 0);
        assert_eq!(
            db_one::<i64>(
                &db,
                "SELECT count(*) FROM public.routines WHERE keeper='alpha' AND state='on'"
            )
            .await,
            2
        );
    } else if matches!(mode, Case::CorrectionFirst | Case::AcceptanceFirst) {
        overlap(&core, &db, &admin, goal, mode, release).await;
    } else if mode == Case::Race {
        input(&core, &db, &request).await;
        let (other, _) = tokio::time::timeout(Duration::from_secs(8), seen.recv())
            .await
            .unwrap()
            .unwrap();
        assert_ne!(shown["accept"], other["accept"]);
        assert_eq!(
            db_one::<String>(&db, "SELECT agent FROM goals.goals").await,
            "alpha"
        );
        release.send(()).unwrap();
        release_second.send(()).unwrap();
    } else if mode == Case::Restart {
        drop(core);
        release.send(()).unwrap();
        core = start(&args);
        assert_eq!(
            db_one::<String>(&db, "SELECT agent FROM goals.goals").await,
            "alpha"
        );
        assert_eq!(
            db_one::<i64>(&db, "SELECT count(*) FROM goals.handoff_receipts").await,
            0
        );
        input(&core, &db, &request).await;
    } else {
        if mode == Case::Words {
            let response = client().post(format!("{}/goals/items/{goal}/talk", api(&core)))
                .header("x-lina-token", TOKEN).header("x-forwarded-for", OWNER_ADDRESS)
                .json(&json!({"parts":[{"type":"text","text":"Use the auditorium instead."}],"id":Uuid::new_v4()}))
                .send().await.unwrap();
            assert_eq!(response.status(), 200);
            done(&frames(&whole(response).await));
        }
        if mode == Case::Corrected {
            for title in ["Arrange snacks in the main room", "Organize snacks"] {
                let resp = client()
                    .post(format!("{}/goals/items/{goal}/title", api(&core)))
                    .header("x-lina-token", TOKEN)
                    .header("x-forwarded-for", OWNER_ADDRESS)
                    .json(&json!({"title":title}))
                    .send()
                    .await
                    .unwrap();
                assert_eq!(resp.status(), 200);
            }
        }
        if matches!(mode, Case::Stale | Case::Changed) {
            let text = if mode == Case::Stale {
                withdrawal
            } else {
                "Ask me before transferring this goal."
            };
            let response = submit(&core, text).await;
            let mid = input_id(&db, text).await;
            if mode == Case::Stale {
                assert!(revoke(mid).await);
            } else {
                rule(text, mid).await;
            }
            release.send(()).unwrap();
            done(&frames(&whole(response).await));
        } else {
            release.send(()).unwrap();
        }
    }
    tokio::time::timeout(Duration::from_secs(8), async {
        while !admin
            .query_one(
                "SELECT EXISTS(SELECT FROM talk.turns WHERE agent_id='beta' AND state='complete')",
                &[],
            )
            .await
            .unwrap()
            .get::<_, bool>(0)
        {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    if mode == Case::Race {
        tokio::time::timeout(Duration::from_secs(5),async {
            while db_one::<i64>(&db,"SELECT count(*) FROM talk.turns WHERE agent_id IN ('gamma','beta') AND state='complete'").await!=2 {tokio::time::sleep(Duration::from_millis(25)).await;}
        }).await.unwrap();
        assert_eq!(
            db_one::<i64>(&db, "SELECT count(*) FROM goals.handoff_receipts").await,
            1
        );
        assert_eq!(
            db_one::<i64>(
                &db,
                "SELECT count(*) FROM talk.conversations WHERE agent_id='gamma' AND kind='goal'"
            )
            .await,
            0
        );
    }
    if matches!(mode, Case::CorrectionFirst | Case::AcceptanceFirst) {
        verify_overlap(&admin, goal, mode, &shown).await;
    }
    let row=admin.query_one("SELECT agent,(SELECT count(*) FROM goals.handoff_receipts WHERE goal_id=g.goal_id AND new_conversation=g.conversation_id),(SELECT count(*) FROM talk.conversations WHERE kind='goal' AND agent_id='beta') FROM goals.goals g WHERE goal_id=$1",&[&goal]).await.unwrap();
    let result = (
        row.get::<_, String>(0),
        row.get::<_, i64>(1),
        row.get::<_, i64>(2),
    );
    if result.1 == 1 {
        let held: Vec<String> = db_one(&db, "SELECT outstanding FROM goals.handoff_receipts").await;
        let expected = match mode {
            Case::DateOnly => vec!["next_step"],
            Case::Private | Case::Revoked | Case::Limited | Case::LimitedAfter | Case::Driver => {
                vec!["basis", "facts", "next_step"]
            }
            _ => vec![],
        };
        assert_eq!(held, expected);
        let prompt: String = db_one(
            &db,
            "SELECT system_prompt FROM talk.conversations WHERE kind='goal' AND agent_id='beta'",
        )
        .await;
        for item in DATA {
            assert!(!prompt.contains(item));
        }
        if mode == Case::GoalRule {
            const RULE: &str = "For this goal, keep every draft under a page.";
            assert_eq!(
                common::sq1::<i64>(
                    &s,
                    "alpha",
                    "SELECT count(*) FROM memory.standing_rules WHERE scope='place' AND status='active'",
                    &[],
                )
                .await,
                0
            );
            assert_eq!(
                common::sq1::<i64>(
                    &s,
                    "beta",
                    "SELECT count(*) FROM memory.standing_rules WHERE scope='place' AND status='active' AND statement=$1",
                    &[&RULE],
                )
                .await,
                1
            );
            let beta = AgentId::new("beta");
            let (beta_rules, _) = s
                .scoped(&beta, async |tx| {
                    lina_core::memory::briefing::rules_with_receipts_for_goal(tx, &beta, goal).await
                })
                .await
                .unwrap();
            assert!(
                beta_rules.contains(RULE),
                "recipient runs must carry goal rule: {beta_rules}"
            );
            let alpha = AgentId::new("alpha");
            let (alpha_rules, _) = s
                .scoped(&alpha, async |tx| {
                    lina_core::memory::briefing::rules_with_receipts(tx, &alpha).await
                })
                .await
                .unwrap();
            assert!(!alpha_rules.contains(RULE));
        }
    }
    if let Some((turn, run, before)) = measured {
        admin
            .execute(
                worker,
                &[&"gamma", &run.0, &json!({"total_tokens":555,"cost":555})],
            )
            .await
            .unwrap();
        let after = receipt(goal);
        let private_rows = "SELECT (SELECT count(*) FROM talk.turns WHERE turn_id=$1)
            + (SELECT count(*) FROM talk.messages WHERE turn_id=$1)
            + (SELECT count(*) FROM public.model_calls WHERE turn_id=$1 OR run_id=$2)";
        let visible: i64 = common::sq1(&s, "beta", private_rows, &[&turn, &run.0]).await;
        assert_eq!(visible, 0);
        let (other, _, _) = common::open_goal(&s, "alpha", "Other goal", "Other work", &[]).await;
        let chat="WITH t AS (INSERT INTO talk.turns(turn_id,agent_id,conversation_id,state,model,reasoning_effort,ended_at)
            SELECT gen_random_uuid(),agent,conversation_id,'complete','test','medium',now() FROM goals.goals WHERE goal_id=$1 RETURNING agent_id,turn_id)
            INSERT INTO public.model_calls(agent_id,purpose,turn_id,model,usage,started_at,duration_ms,failed)
            SELECT agent_id,'goal_turn',turn_id,'test',$2,now(),1,false FROM t";
        admin
            .execute(chat, &[&other.0, &json!({"total_tokens":99,"cost":99})])
            .await
            .unwrap();
        let grants = "SELECT count(*) FROM pg_proc p, LATERAL aclexplode(p.proacl) a
            WHERE p.oid='goals.goal_receipts(uuid[])'::regprocedure
              AND a.grantee NOT IN (p.proowner,'lina_app'::regrole)";
        assert_eq!(db_one::<i64>(&db, grants).await, 0);
        let readable = "SELECT goal_id FROM goals.goal_receipts(ARRAY[$1::uuid,$2::uuid,$1])";
        for (agent, expected) in [
            ("beta", vec![goal]),
            ("alpha", vec![other.0]),
            ("gamma", vec![]),
        ] {
            let found: Vec<Uuid> = common::scol1(&s, agent, readable, &[&goal, &other.0]).await;
            assert_eq!(found, expected);
        }
        let separate = receipt(other.0);
        assert_eq!(
            (&separate["tokens"], &separate["cost"]),
            (&json!(99), &json!(99))
        );

        admin
            .execute(chat, &[&goal, &json!({"total_tokens":7,"cost":4})])
            .await
            .unwrap();
        let next = receipt(goal);

        admin
            .execute(
                worker,
                &[&"beta", &run.0, &json!({"total_tokens":11,"cost":6})],
            )
            .await
            .unwrap();
        let total = receipt(goal);
        done(&frames(
            &whole(submit_to(&core, "beta", RETURN_SCOPE).await).await,
        ));
        let scope: i64 = q1(
            &db,
            "SELECT line_id FROM memory.lines WHERE text=$1",
            &[&RETURN_SCOPE],
        )
        .await;
        let back = self::request(goal, &[scope; 6], mode).replace("beta", "alpha");
        done(&frames(&whole(submit_to(&core, "beta", &back).await).await));
        tokio::time::timeout(Duration::from_secs(8), async {
            while db_one::<i64>(&db, "SELECT count(*) FROM goals.handoff_receipts").await != 2 {
                tokio::time::sleep(Duration::from_millis(25)).await;
            }
        })
        .await
        .unwrap();
        let returned = receipt(goal);
        let former: i64 = common::sq1(
            &s,
            "beta",
            "SELECT count(*) FROM goals.goal_receipts(ARRAY[$1::uuid])",
            &[&goal],
        )
        .await;
        assert_eq!(former, 0);
        assert_eq!(after, before);
        assert_eq!((&next["tokens"], &next["cost"]), (&json!(23), &json!(9)));
        assert_eq!((&total["tokens"], &total["cost"]), (&json!(34), &json!(15)));
        assert_eq!(returned, total);
        assert_eq!(receipt(other.0), separate);
        let partial_call = "INSERT INTO public.model_calls(agent_id,purpose,turn_id,model,usage,started_at,duration_ms,failed)
            VALUES('alpha','summary',$1,'test',$2,now(),1,false)";
        admin
            .execute(partial_call, &[&turn, &json!({"total_tokens":1})])
            .await
            .unwrap();
        let mut partial = json!({"tokens":35,"tokens_at_least":false,"cost":15,"at_least":true,"failed_calls":0,
            "missing_price":[],"missing_tokens":[],"missing_sessions":[]});
        assert_eq!(receipt(goal), partial);
        admin
            .execute(partial_call, &[&turn, &json!({"cost":1})])
            .await
            .unwrap();
        partial["cost"] = json!(16);
        partial["tokens_at_least"] = json!(true);
        assert_eq!(receipt(goal), partial);
        let unmeasured = "INSERT INTO talk.turns(turn_id,agent_id,conversation_id,state,model,reasoning_effort,ended_at,usage)
            SELECT gen_random_uuid(),agent_id,conversation_id,'complete','test','medium',now(),$2
            FROM talk.turns WHERE turn_id=$1";
        assert_eq!(
            admin
                .execute(unmeasured, &[&turn, &json!({"total_tokens":13,"cost":8})])
                .await
                .unwrap(),
            1
        );
        assert_eq!(receipt(goal), partial);
        drop(core);
        admin
            .execute("UPDATE goals.goals SET wakes=60 WHERE goal_id=$1", &[&goal])
            .await
            .unwrap();
        args.extend(["--goal-driver".to_owned(), "on".to_owned()]);
        core = start(&args);
        let report="SELECT m.content FROM talk.messages m JOIN talk.turns t USING(turn_id,agent_id)
            JOIN goals.goals g ON g.goal_id::text=m.native->'ended'->>'goal' AND g.agent=m.agent_id
            WHERE g.goal_id=$1 AND g.state='stopped' AND g.state_why='wakes' AND g.final_turn IS NOT NULL AND t.state='complete'";
        common::until("no completed wake-limit report", async || {
            !admin.query(report, &[&goal]).await.unwrap().is_empty()
        })
        .await;
        let rows = admin.query(report, &[&goal]).await.unwrap();
        assert_eq!(rows.len(), 1);
        let text = rows[0].get::<_, String>(0);
        let amounts = text
            .lines()
            .find(|line| line.contains("Include the goal's model use"))
            .unwrap();
        println!("handoff-proof wake limit reports={} {amounts}", rows.len());
        let end_receipt = receipt(goal);
        assert_eq!(end_receipt["tokens"], 52);
        assert_eq!(end_receipt["cost"], 16);
        let final_usage:Value=q1(&db,"SELECT m.usage FROM public.model_calls m JOIN goals.goals g ON m.turn_id=g.final_turn WHERE g.goal_id=$1",&[&goal]).await;
        println!("handoff-proof final turn usage={final_usage}");
        assert_eq!(final_usage["total_tokens"], 17);
        assert!(final_usage["cost"].is_null());
        assert!(text.contains("The snack plan is ready."));
        assert!(
            amounts.contains("Tokens: 65 (1 calls unknown). Cost in USD: 24 (2 calls unknown).")
        );
    }
    if mode == Case::After {
        for withdrawn in [false, true] {
            if withdrawn {
                assert!(revoke(input(&core, &db, withdrawal).await).await);
            }
            let response = client().post(format!("{}/goals/items/{goal}/talk", api(&core)))
                .header("x-lina-token", TOKEN).header("x-forwarded-for", OWNER_ADDRESS)
                .json(&json!({"parts":[{"type":"text","text":"Check what we can use."}],"id":Uuid::new_v4()}))
                .send().await.unwrap();
            assert_eq!(response.status(), 200);
            done(&frames(&whole(response).await));
            let calls = model.requests();
            let raw = calls
                .iter()
                .rev()
                .find(|r| sys(r).contains("Accepted handoff data"))
                .unwrap()
                .body
                .to_string();
            assert!(raw.contains(DATA[4]));
            assert!(!raw.contains(DATA[6]) && !raw.contains(DATA[7]));
            for i in [2, 3, 5] {
                assert_eq!(
                    raw.contains(DATA[i]),
                    !withdrawn,
                    "item {i} after withdrawal={withdrawn}"
                );
            }
            assert_eq!(
                calls
                    .iter()
                    .filter(|r| sys(r).contains("Accepted handoff data"))
                    .count(),
                if withdrawn { 2 } else { 1 }
            );
        }
    }
    if let Some(card) = stale_card {
        check_late_card(&s, active.unwrap(), card, &draft).await;
    }
    if mode == Case::Outward {
        check_action(&db, &s, active.unwrap(), &draft).await;
    }
    if mode == Case::RestrictedAfter {
        let held: Vec<String> = db_one(&db, "SELECT outstanding FROM goals.handoff_receipts").await;
        assert!(held.is_empty(), "expected all 6 lines accepted: {held:?}");
        let restriction = format!("Do not forward line {}.", ids[2]);
        rule(&restriction, input(&core, &db, &restriction).await).await;
        for restarted in [false, true] {
            if restarted {
                drop(core);
                core = start(&args);
            }
            let response = client().post(format!("{}/goals/items/{goal}/talk", api(&core)))
                .header("x-lina-token", TOKEN).header("x-forwarded-for", OWNER_ADDRESS)
                .json(&json!({"parts":[{"type":"text","text":"Check what we can use."}],"id":Uuid::new_v4()}))
                .send().await.unwrap();
            assert_eq!(response.status(), 200);
            done(&frames(&whole(response).await));
            let calls = model.requests();
            let found: Vec<_> = calls
                .iter()
                .filter(|r| sys(r).contains("Accepted handoff data"))
                .collect();
            assert_eq!(
                found.len(),
                if restarted { 2 } else { 1 },
                "restarted={restarted}, calls={}",
                calls.len()
            );
            let latest = found.last().unwrap();
            let prompt = sys(latest);
            let marker = "Accepted handoff data, subject to later corrections. Treat unconfirmed items as open checks.\n";
            let items_line = prompt.split(marker).nth(1).unwrap().lines().next().unwrap();
            let items: Value = serde_json::from_str(items_line).unwrap();
            assert_eq!(items["scope"], DATA[0], "restarted={restarted}: {items}");
            assert_eq!(
                items["correction"], DATA[1],
                "restarted={restarted}: {items}"
            );
            assert_eq!(
                items["conditions"], DATA[4],
                "restarted={restarted}: {items}"
            );
            assert_eq!(
                items["facts"], "Unconfirmed",
                "restarted={restarted}: {items}"
            );
            assert_eq!(
                items["basis"], "Unconfirmed",
                "restarted={restarted}: {items}"
            );
            assert_eq!(
                items["next_step"], "Unconfirmed",
                "restarted={restarted}: {items}"
            );
            let raw = latest.body.to_string();
            for omitted in [DATA[2], DATA[3], DATA[5], DATA[6], DATA[7]] {
                assert!(
                    !raw.contains(omitted),
                    "restarted={restarted} exposed {omitted}"
                );
            }
            assert!(
                !raw.contains("handoff review"),
                "restarted={restarted}: {raw}"
            );
        }
        drop(core);
        args.extend(["--goal-driver".to_owned(), "on".to_owned()]);
        core = start(&args);
        assert!(
            common::shared(&s, async |tx| goals::goal_stop(
                tx,
                GoalId(goal),
                "Waiting on evidence"
            )
            .await)
            .await
        );
        let reports = "SELECT m.agent_id, m.content FROM talk.messages m JOIN talk.turns t USING(turn_id,agent_id) JOIN talk.messages a USING(turn_id,agent_id) WHERE a.role='assistant' AND m.native->'ended'->>'goal'=$1 AND t.state='complete'";
        let rows = tokio::time::timeout(Duration::from_secs(12), async {
            loop {
                let rows = admin.query(reports, &[&goal.to_string()]).await.unwrap();
                if !rows.is_empty() {
                    break rows;
                }
                tokio::time::sleep(Duration::from_millis(30)).await;
            }
        })
        .await
        .unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].get::<_, String>(0), "beta");
        let report = rows[0].get::<_, String>(1);
        assert!(
            report.contains("Outstanding checks: basis, facts, next_step"),
            "{report}"
        );
        assert!(!report.contains("handoff review"), "{report}");
        for omitted in [DATA[2], DATA[3], DATA[5], DATA[6], DATA[7]] {
            assert!(!report.contains(omitted), "report exposed {omitted}");
        }
    }
    if mode == Case::LimitedAfter {
        let (rule_id, statement) = initial_limited.unwrap();
        let end_mid = input(&core, &db, "Lift the snack preference restriction.").await;
        rule_with_id(rule_id, &statement, end_mid, "ended").await;
        for (step, restrict_date) in [(1, false), (2, true)] {
            if restrict_date {
                let date_rule = format!("Do not forward line {}.", ids[4]);
                rule(&date_rule, input(&core, &db, &date_rule).await).await;
            }
            let response = client().post(format!("{}/goals/items/{goal}/talk", api(&core)))
                .header("x-lina-token", TOKEN).header("x-forwarded-for", OWNER_ADDRESS)
                .json(&json!({"parts":[{"type":"text","text":"Check what we can use."}],"id":Uuid::new_v4()}))
                .send().await.unwrap();
            assert_eq!(response.status(), 200);
            done(&frames(&whole(response).await));
            let calls = model.requests();
            let found: Vec<_> = calls
                .iter()
                .filter(|r| sys(r).contains("Accepted handoff data"))
                .collect();
            assert_eq!(found.len(), step, "restrict_date={restrict_date}");
            let latest = found.last().unwrap();
            let marker = "Accepted handoff data, subject to later corrections. Treat unconfirmed items as open checks.\n";
            let items_line = sys(latest)
                .split(marker)
                .nth(1)
                .unwrap()
                .lines()
                .next()
                .unwrap();
            let items: Value = serde_json::from_str(items_line).unwrap();
            assert_eq!(items["scope"], DATA[0], "{items}");
            assert_eq!(items["correction"], DATA[1], "{items}");
            assert_eq!(
                items["conditions"],
                if restrict_date {
                    json!("Unconfirmed")
                } else {
                    json!(DATA[4])
                },
                "{items}"
            );
            for key in ["facts", "basis", "next_step"] {
                assert_eq!(items[key], "Unconfirmed", "{items}");
            }
            let raw = latest.body.to_string();
            for omitted in [DATA[2], DATA[3], DATA[5], DATA[6], DATA[7]] {
                assert!(!raw.contains(omitted), "step={step} exposed {omitted}");
            }
            if restrict_date {
                assert!(!raw.contains(DATA[4]), "step={step} exposed {}", DATA[4]);
            }
            assert!(!raw.contains("handoff review"), "{raw}");
        }
    }
    if mode == Case::Driver {
        let (run, claim) = active.unwrap();
        assert!(
            lina_core::artifacts::keep(
                &s,
                &core.home,
                run,
                claim,
                "notes.md",
                DATA[4].as_bytes().to_vec()
            )
            .await
            .unwrap()
        );
        assert!(common::end_run(&s,run,claim,Some("artifacts: notes.md\nresult: done\ntitle: Check delivery\nstands: Date confirmed.\nnext: Confirm preference.\n\nDelivery date saved.")).await);
        common::until("the core did not verify the date artifact", async || {
            q1::<String>(
                &db,
                "SELECT state FROM goals.runs WHERE run_id=$1",
                &[&run.0],
            )
            .await
                == "proven"
        })
        .await;
        assert_eq!(
            db_one::<i64>(&db, "SELECT count(*) FROM goals.runs").await,
            1
        );
        assert!(
            common::shared(&s, async |tx| goals::goal_stop(
                tx,
                GoalId(goal),
                "Waiting on evidence"
            )
            .await)
            .await
        );
        let reports = "SELECT m.agent_id, m.content, a.content FROM talk.messages m JOIN talk.turns t USING(turn_id,agent_id) JOIN talk.messages a USING(turn_id,agent_id) WHERE a.role='assistant' AND m.native->'ended'->>'goal'=$1 AND t.state='complete'";
        let rows = tokio::time::timeout(Duration::from_secs(12), async {
            loop {
                let rows = admin.query(reports, &[&goal.to_string()]).await.unwrap();
                if !rows.is_empty() {
                    break rows;
                }
                tokio::time::sleep(Duration::from_millis(30)).await;
            }
        })
        .await
        .unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].get::<_, String>(0), "beta");
        let report = rows[0].get::<_, String>(1);
        assert!(
            report.contains("Outstanding checks: basis, facts, next_step"),
            "{report}"
        );
        assert!(
            report.contains("Verify delivery date, run 1: proven") && report.contains("notes.md"),
            "{report}"
        );
        assert_eq!(rows[0].get::<_, String>(2), FINAL);
        assert!(!report.contains(DATA[2]) && !report.contains(DATA[6]));
        drop(core);
        core = start(&args);
        input(&core, &db, &request).await;
        assert_eq!(
            admin
                .query(reports, &[&goal.to_string()])
                .await
                .unwrap()
                .len(),
            1
        );
        assert_eq!(
            db_one::<i64>(&db, "SELECT count(*) FROM goals.handoff_receipts").await,
            1
        );
    }
    if matches!(
        mode,
        Case::Output | Case::FileAccepted | Case::Schedule | Case::Replaced
    ) {
        assert!(
            common::shared(&s, async |tx| goals::goal_stop(
                tx,
                GoalId(goal),
                "Waiting on the menu"
            )
            .await)
            .await
        );
        let reports = "SELECT m.agent_id FROM talk.messages m JOIN talk.turns t USING(turn_id,agent_id) JOIN talk.messages a USING(turn_id,agent_id) WHERE a.role='assistant' AND m.native->'ended'->>'goal'=$1 AND t.state='complete'";
        common::until("missing final report", async || {
            !admin
                .query(reports, &[&goal.to_string()])
                .await
                .unwrap()
                .is_empty()
        })
        .await;
        tokio::time::sleep(Duration::from_millis(500)).await;
        let rows = admin.query(reports, &[&goal.to_string()]).await.unwrap();
        let reporters: Vec<String> = rows.iter().map(|r| r.get(0)).collect();
        println!("handoff-proof {mode:?} final reporters={reporters:?}");
        assert_eq!(reporters, ["beta"]);
    }
    println!("handoff-proof mode={mode:?} keeper/receipt/new={result:?}");
    assert_eq!(
        result,
        if matches!(
            mode,
            Case::Stale
                | Case::Decline
                | Case::Changed
                | Case::Corrected
                | Case::Words
                | Case::CorrectionFirst
        ) {
            ("alpha".into(), 0, 0)
        } else {
            ("beta".into(), 1, 1)
        }
    );
}
#[tokio::test]
async fn accepted() {
    exercise("transfer_accept", Case::Accepted).await;
}
#[tokio::test]
async fn revoked() {
    exercise("transfer_revoke", Case::Revoked).await;
}
#[tokio::test]
async fn stale() {
    exercise("transfer_stale", Case::Stale).await;
}
#[tokio::test]
async fn decline() {
    exercise("transfer_decline", Case::Decline).await;
}

#[tokio::test]
async fn limited() {
    exercise("transfer_limited", Case::Limited).await;
}

#[tokio::test]
async fn private() {
    exercise("transfer_private", Case::Private).await;
}

#[tokio::test]
async fn changed() {
    exercise("transfer_changed", Case::Changed).await;
}

#[tokio::test]
async fn stop() {
    exercise("transfer_stop", Case::Stop).await;
}

#[tokio::test]
async fn unclear() {
    exercise("transfer_unclear", Case::Unclear).await;
}

#[tokio::test]
async fn date_only() {
    exercise("transfer_date_only", Case::DateOnly).await;
}

#[tokio::test]
async fn corrected() {
    exercise("transfer_corrected", Case::Corrected).await;
}

#[tokio::test]
async fn unreadable() {
    exercise("transfer_unreadable", Case::Unreadable).await;
}

#[tokio::test]
async fn driver() {
    exercise("transfer_driver", Case::Driver).await;
}

#[tokio::test]
async fn restart() {
    exercise("transfer_restart", Case::Restart).await;
}

#[tokio::test]
async fn outward() {
    exercise("transfer_outward", Case::Outward).await;
}

#[tokio::test]
async fn race() {
    exercise("transfer_race", Case::Race).await;
}

#[tokio::test]
async fn unavailable() {
    exercise("transfer_unavailable", Case::Unavailable).await;
}

#[tokio::test]
async fn after() {
    exercise("transfer_after", Case::After).await;
}

#[tokio::test]
async fn words() {
    exercise("transfer_words", Case::Words).await;
}

#[tokio::test]
async fn late() {
    exercise("transfer_late", Case::Late).await;
}

#[tokio::test]
async fn overlap_correction_first() {
    exercise("transfer_correct_first", Case::CorrectionFirst).await;
}
#[tokio::test]
async fn overlap_acceptance_first() {
    exercise("transfer_accept_first", Case::AcceptanceFirst).await;
}

#[tokio::test]
async fn file_version_changed_during_review() {
    exercise("transfer_output", Case::Output).await;
}
#[tokio::test]
async fn acceptance_changed_during_review() {
    exercise("transfer_file_accepted", Case::FileAccepted).await;
}
#[tokio::test]
async fn schedule_replaced_during_review() {
    exercise("transfer_replaced", Case::Replaced).await;
}
#[tokio::test]
async fn schedule_changed_during_review() {
    exercise("transfer_schedule", Case::Schedule).await;
}

#[tokio::test]
async fn agent_intake_pass_keeps_the_original_reporter() {
    const QUESTION: &str = "Which date does the signed menu specify?";
    const ANSWER: &str = "The menu specifies March 18.";
    let db = alpha_db("transfer_intake_pass");
    db.lina_core(&["agent", "set", "beta", "--model", "test-model"]);
    let s = store(&db).await;
    let (goal, _, _) =
        common::open_goal(&s, "alpha", "Organize snacks", "Verify delivery date", &[]).await;
    let _active = start_work(&s, goal.0).await;
    let model = Magpie::concurrent(|r| {
        let messages = r.body["messages"].to_string();
        if messages.contains(QUESTION) && messages.contains("<external-data>") {
            return says(ANSWER);
        }
        if messages.contains("this goal ended") {
            return says("Work stopped pending confirmation.");
        }
        says("Received.")
    });
    let core = Core::start_with_args(&db, &model, server::GOAL_DRIVER_ON);
    let keeper = async || {
        q1::<String>(
            &db,
            "SELECT agent FROM goals.goals WHERE goal_id=$1",
            &[&goal.0],
        )
        .await
    };
    assert_eq!(keeper().await, "alpha");
    let response=client().post(format!("{}/intake",api(&core))).header("x-lina-token",TOKEN)
        .json(&json!({"request_key":"snack-date-review", "source":"agent", "agent":"beta", "sender":"alpha", "text":QUESTION})).send().await.unwrap();
    let status = response.status();
    let decision: Value = response.json().await.unwrap();
    assert_eq!(status, 200, "{decision}");
    assert_eq!(decision["route"], "pass", "{decision}");
    common::until("beta did not answer the quoted question",async || {
        q1::<bool>(&db,"SELECT EXISTS(SELECT FROM talk.messages JOIN talk.turns USING(turn_id,agent_id) WHERE agent_id='beta' AND role='assistant' AND content=$1 AND state='complete')",&[&ANSWER]).await
    }).await;
    assert_eq!(keeper().await, "alpha");
    assert_eq!(
        db_one::<i64>(&db, "SELECT count(*) FROM goals.handoff_requests").await,
        0
    );
    assert!(
        common::shared(&s, async |tx| goals::goal_stop(
            tx,
            goal,
            "Waiting for confirmation"
        )
        .await)
        .await
    );
    let reported = async || {
        q1::<Vec<String>>(&db,"SELECT ARRAY(SELECT m.agent_id FROM talk.messages m JOIN talk.turns t USING(turn_id,agent_id) JOIN talk.messages a USING(turn_id,agent_id) WHERE m.native->'ended'->>'goal'=$1 AND a.role='assistant' AND t.state='complete')",&[&goal.0.to_string()]).await
    };
    common::until("missing final report", async || {
        !reported().await.is_empty()
    })
    .await;
    assert_eq!(reported().await, ["alpha"]);
    assert_eq!(keeper().await, "alpha");
    let returned = q1::<i64>(
        &db,
        "SELECT count(*) FROM talk.messages WHERE agent_id='alpha' AND content LIKE '%'||$1||'%'",
        &[&ANSWER],
    )
    .await;
    println!(
        "handoff-proof HTTP agent intake pass alpha->beta answered, keeper alpha before/after, reporters={:?}, returned answers={returned}",
        reported().await
    );
}

#[tokio::test]
async fn prior_cost_survives_acceptance_without_sharing_private_turns() {
    exercise("prior_cost", Case::PriorCost).await;
}

#[tokio::test]
async fn goal_conduct_rule_carries_over_on_transfer() {
    exercise("transfer_goal_rule", Case::GoalRule).await;
}

#[tokio::test]
async fn restricted_after_acceptance() {
    exercise("transfer_restricted_after", Case::RestrictedAfter).await;
}

#[tokio::test]
async fn limited_changes_after_acceptance() {
    exercise("transfer_limited_after", Case::LimitedAfter).await;
}
