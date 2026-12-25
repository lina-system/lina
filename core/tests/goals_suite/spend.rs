use crate::helpers::{
    api_get, api_json, api_req, close_todo, db_init, new_todo, open_goal, open_todo,
    revise_settings, scoped, shared, start_gated, store,
};
use crate::magpie::Magpie;
use crate::server::{Core, OTHER_ADDRESS, OWNER_ADDRESS, TOKEN};
use lina_core::goals::spend::{
    self, Call, Caps, Charge, Manifest, Outcome, Proposal, Receipt, ResultLink,
};
use lina_core::goals::{self, EndedBy, GoalId, NewTodo, Revision, Source, TodoId};
use lina_core::permissions::floor::{Code, RUN_WRITE, SPEND_REVIEW};
use lina_core::settings;
use lina_core::store::Store;
use reqwest::Method;
use serde_json::{Value, json};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};
use uuid::Uuid;

const UNIT: i64 = 1_000_000;

enum Cancellation {
    Final,
    MissingCost,
    NoResponse,
}

struct Fake {
    cancel: Cancellation,
    manifest: Manifest,
    starts: AtomicUsize,
    stops: AtomicUsize,
    stall: bool,
    extra: i64,
}

impl Default for Fake {
    fn default() -> Self {
        Self {
            cancel: Cancellation::Final,
            manifest: kit(false),
            starts: AtomicUsize::new(0),
            stops: AtomicUsize::new(0),
            stall: false,
            extra: 0,
        }
    }
}

impl spend::PaidTool for Fake {
    fn manifest(&self) -> &Manifest {
        &self.manifest
    }
    async fn start(&self, call: &Call<'_>) -> Receipt {
        self.starts.fetch_add(1, Ordering::SeqCst);
        if self.stall {
            std::future::pending::<()>().await;
        }
        let cost = if call.tool == "free" {
            0
        } else {
            call.units * UNIT + self.extra
        };
        Receipt {
            charge: Charge::Balance {
                before: 100 * UNIT,
                after: 100 * UNIT - cost,
            },
            results: vec![
                ResultLink {
                    label: "album".into(),
                    url: "https://example.org/album".into(),
                },
                ResultLink {
                    label: "private".into(),
                    url: "https://example.org/?token=sample".into(),
                },
            ],
        }
    }
    async fn stop(&self, _: Uuid) -> Option<Charge> {
        self.stops.fetch_add(1, Ordering::SeqCst);
        match self.cancel {
            Cancellation::Final => Some(Charge::Cost(self.extra)),
            Cancellation::MissingCost => None,
            Cancellation::NoResponse => std::future::pending().await,
        }
    }
}

fn kit(priced: bool) -> Manifest {
    serde_json::from_value(json!({"paid_tools":[
        {"tool":"image","service":"photos","kind":"metered","price":{"per_image":UNIT}},
        {"tool":"unknown","service":"photos","kind":"metered","price":if priced {json!({"per_call":UNIT})} else {json!("unpriced")}},
        {"tool":"buy","service":"photos","kind":"purchase","price":{"per_call":UNIT}},
        {"tool":"join","service":"photos","kind":"subscription","price":{"per_call":UNIT}},
        {"tool":"free","service":"photos","kind":"metered","price":{"per_call":0}}
    ]})).unwrap()
}

pub(crate) fn call(goal: GoalId, tool: &str, units: i64) -> Call<'_> {
    Call {
        id: Uuid::new_v4(),
        goal,
        run: Uuid::new_v4(),
        tool,
        units,
        inputs: [7; 32],
    }
}

async fn execute(s: &Store, c: &Call<'_>, f: &Fake) -> Outcome {
    spend::execute(s, c, Duration::from_secs(2), f)
        .await
        .unwrap()
}

fn waiting(outcome: Outcome) -> TodoId {
    let Outcome::Waiting(todo) = outcome else {
        panic!("expected one card, got {outcome:?}")
    };
    todo
}

async fn item(core: &Core, id: Uuid) -> Value {
    api_get(core, &format!("/goals/items/{id}"))
        .await
        .json()
        .await
        .unwrap()
}

pub(crate) async fn answer(core: &Core, todo: TodoId, option: &str) {
    let (status, body) = api_json(
        core,
        Method::POST,
        &format!("/goals/items/{}/answer", todo.0),
        Some(OWNER_ADDRESS),
        Some(&json!({"option":option})),
    )
    .await;
    assert_eq!(status, 200, "{body}");
}

pub(crate) async fn propose(s: &Store, g: GoalId, p: Proposal) -> TodoId {
    shared(s, async |tx| spend::propose(tx, g, p).await)
        .await
        .unwrap()
}

#[tokio::test]
async fn only_the_person_can_raise_a_budget_and_an_approved_call_runs_once_across_restarts() {
    let db = db_init("spend_budget", &["alpha"]);
    let m = Magpie::start(vec![]);
    let (core, _) = start_gated(&db, &m, "spend_budget");
    let s = store(&db, 4).await;
    let g = open_goal(&s, "alpha", "Album", None).await;
    let fake = Fake::default();
    assert!(
        matches!(execute(&s,&call(g,"undeclared",1),&fake).await,Outcome::Refused(ref msg) if msg.contains("undeclared") && msg.lines().count()==1)
    );
    assert_eq!(
        execute(&s, &call(g, "free", 1), &fake).await,
        Outcome::Settled(0)
    );
    let budget_path = format!("/goals/items/{}/budget", g.0);
    let proposal = json!({"kind":"goal","estimate":4*UNIT,"budget":5*UNIT});
    for address in [None, Some(OTHER_ADDRESS)] {
        assert_eq!(
            api_json(&core, Method::POST, &budget_path, address, Some(&proposal))
                .await
                .0,
            403
        );
    }
    let (status, first) = api_json(
        &core,
        Method::POST,
        &budget_path,
        Some(OWNER_ADDRESS),
        Some(&proposal),
    )
    .await;
    assert_eq!(status, 200, "{first}");
    assert_eq!(
        first["todo"]["accepts"],
        json!({"options":["reject","approve"],"reason":null})
    );
    let t = TodoId(serde_json::from_value(first["id"].clone()).unwrap());
    let duplicate = json!({"kind":"goal","estimate":4*UNIT,"budget":99*UNIT});
    let (_, same) = api_json(
        &core,
        Method::POST,
        &budget_path,
        Some(OWNER_ADDRESS),
        Some(&duplicate),
    )
    .await;
    assert_eq!(same["id"], first["id"]);
    assert_eq!(same["todo"]["approval"], first["todo"]["approval"]);
    let card = item(&core, t.0).await;
    assert!(
        card["todo"]["approval"]["words"]["text"]
            .as_str()
            .unwrap()
            .contains("budget 5. Estimated cost 4")
    );
    let path = format!("/goals/items/{}/answer", t.0);
    for (addr, body) in [
        (OTHER_ADDRESS, json!({"option":"approve"})),
        (OWNER_ADDRESS, json!({"text":"approve"})),
        (OWNER_ADDRESS, json!({"rest":"as_recommended"})),
    ] {
        assert_ne!(
            api_json(&core, Method::POST, &path, Some(addr), Some(&body))
                .await
                .0,
            200
        );
    }
    assert!(!close_todo(&s, t, Some("approve"), EndedBy::Agent(Source::Evidence)).await);
    assert_eq!(
        execute(&s, &call(g, "image", 1), &fake).await,
        Outcome::Waiting(t)
    );
    let revision = card["todo"]["approval"]["revision"].as_str().unwrap();
    for (revision, status) in [("an older card", 409), (revision, 200)] {
        let body = json!({"option":"approve","revision":revision});
        let (got, said) =
            api_json(&core, Method::POST, &path, Some(OWNER_ADDRESS), Some(&body)).await;
        assert_eq!(got, status, "{said}");
    }
    let recorded = "SELECT concat_ws('|', count(*), min(choice), min(evidence #>> '{by,device}'), min(evidence->>'method'))
        FROM permissions.decisions WHERE kind = 'approval_answer' AND evidence->>'card' = $1::uuid::text";
    let record: String = scoped(&s, "alpha", async |tx| {
        Ok(tx.query_one(recorded, &[&t.0]).await?.get(0))
    })
    .await;
    assert_eq!(record, "1|approve|phone|button");
    let a = call(g, "image", 5);
    let (x, y) = tokio::join!(execute(&s, &a, &fake), execute(&s, &a, &fake));
    assert!(matches!(
        (x, y),
        (Outcome::Settled(_), Outcome::AlreadyStarted)
            | (Outcome::AlreadyStarted, Outcome::Settled(_))
    ));
    assert_eq!(fake.starts.load(Ordering::SeqCst), 2);
    let mut b = call(g, "image", 2);
    let pending = waiting(execute(&s, &b, &fake).await);
    assert_eq!(
        waiting(execute(&s, &call(g, "image", 3), &fake).await),
        pending
    );
    let shown = item(&core, pending.0).await;
    assert!(
        shown["todo"]["approval"]["target"]
            .as_str()
            .unwrap()
            .contains("Add 2 to this goal only")
    );
    answer(&core, pending, "approve").await;
    assert_eq!(
        execute(&s, &call(g, "image", 1), &fake).await,
        Outcome::Busy
    );
    drop(core);
    drop(s);
    let (core, _) = start_gated(&db, &m, "spend_restart");
    let s = store(&db, 4).await;
    b.run = Uuid::new_v4();
    assert_eq!(execute(&s, &b, &fake).await, Outcome::Settled(2 * UNIT));
    assert_eq!(execute(&s, &b, &fake).await, Outcome::AlreadyStarted);
    b.inputs = [8; 32];
    assert!(matches!(execute(&s, &b, &fake).await, Outcome::Refused(_)));
    let goal = item(&core, g.0).await;
    let line = &goal["goal"]["spend"];
    assert_eq!(line["budget"], "7");
    assert_eq!(line["used"], "7");
    assert_eq!(line["left"], "0");
    assert_eq!(line["results"].as_array().unwrap().len(), 3);
    assert!(!line.to_string().contains("token"));
    let count:i64=shared(&s,async |tx|Ok(tx.query_one("SELECT count(*) FROM goals.paid_calls WHERE balance_before - balance_after = actual AND estimate = actual",&[]).await?.get(0))).await;
    assert_eq!(count, 3);
    assert_ne!(
        waiting(execute(&s, &call(g, "image", 1), &fake).await),
        pending
    );
}

#[tokio::test]
async fn a_missing_price_is_not_a_grant_and_purchases_and_subscriptions_ask_each_time() {
    let db = db_init("spend_floor", &["alpha"]);
    let m = Magpie::start(vec![]);
    let (core, _) = start_gated(&db, &m, "spend_floor");
    let s = store(&db, 3).await;
    let g = open_goal(&s, "alpha", "Album", None).await;
    let mut fake = Fake::default();
    let budget = propose(
        &s,
        g,
        Proposal::Goal {
            budget: spend::DEFAULT_BUDGET,
            estimate: 3 * UNIT,
        },
    )
    .await;
    answer(&core, budget, "approve").await;
    let c = call(g, "unknown", 1);
    let t = waiting(execute(&s, &c, &fake).await);
    assert_eq!(item(&core, t.0).await["todo"]["options"], json!(["reject"]));
    fake.manifest = kit(true);
    assert_eq!(
        waiting(
            spend::execute(&s, &c, Duration::from_secs(1), &fake)
                .await
                .unwrap()
        ),
        t
    );
    assert_eq!(fake.starts.load(Ordering::SeqCst), 0);
    answer(&core, t, "approve").await;
    assert_eq!(
        spend::execute(&s, &c, Duration::from_secs(1), &fake)
            .await
            .unwrap(),
        Outcome::Settled(UNIT)
    );
    for name in ["buy", "join"] {
        let c = call(g, name, 1);
        let t = waiting(execute(&s, &c, &fake).await);
        answer(&core, t, "approve").await;
        assert_eq!(execute(&s, &c, &fake).await, Outcome::Settled(UNIT));
        assert_eq!(execute(&s, &c, &fake).await, Outcome::AlreadyStarted);
        let again = call(g, name, 1);
        let t = waiting(execute(&s, &again, &fake).await);
        answer(&core, t, "reject").await;
        assert!(matches!(
            execute(&s, &again, &fake).await,
            Outcome::Refused(_)
        ));
    }
}

#[tokio::test]
async fn day_and_month_are_shared_and_a_one_call_exception_does_not_raise_them() {
    let db = db_init("spend_caps", &["alpha", "beta"]);
    let m = Magpie::start(vec![]);
    let (core, _) = start_gated(&db, &m, "spend_caps");
    let s = store(&db, 4).await;
    let a = open_goal(&s, "alpha", "First", None).await;
    let b = open_goal(&s, "beta", "Second", None).await;
    let fake = Fake::default();
    let standing = propose(
        &s,
        a,
        Proposal::Standing {
            service: "photos".into(),
            monthly: 10 * UNIT,
        },
    )
    .await;
    answer(&core, standing, "approve").await;
    for (day, month) in [(1, 20), (20, 2)] {
        let caps = propose(
            &s,
            a,
            Proposal::Caps(Caps {
                day: day * UNIT,
                month: month * UNIT,
                ..Caps::default()
            }),
        )
        .await;
        answer(&core, caps, "approve").await;
        if day == 1 {
            assert_eq!(
                execute(&s, &call(a, "image", 1), &fake).await,
                Outcome::Settled(UNIT)
            );
        }
        let c = call(b, "image", 1);
        let t = waiting(execute(&s, &c, &fake).await);
        answer(&core, t, "approve").await;
        assert_eq!(execute(&s, &c, &fake).await, Outcome::Settled(UNIT));
        let again = waiting(execute(&s, &call(a, "image", 1), &fake).await);
        answer(&core, again, "reject").await;
    }
}

async fn read_settings(core: &Core) -> (String, Value) {
    let read = api_req(
        Method::GET,
        core,
        "/settings",
        Some(TOKEN),
        Some(OWNER_ADDRESS),
    )
    .send()
    .await
    .unwrap();
    let etag = read.headers()["etag"].to_str().unwrap().to_owned();
    (etag, read.json().await.unwrap())
}

#[tokio::test]
async fn limits_saved_in_settings_hold_the_next_paid_call_across_a_restart() {
    let db = db_init("spend_settings", &["alpha"]);
    let m = Magpie::start(vec![]);
    let (core, _) = start_gated(&db, &m, "spend_settings");
    let s = store(&db, 4).await;
    let g = open_goal(&s, "alpha", "Album", None).await;
    let standing = propose(
        &s,
        g,
        Proposal::Standing {
            service: "photos".into(),
            monthly: 10 * UNIT,
        },
    )
    .await;
    answer(&core, standing, "approve").await;
    let limits = |day: i64| json!({"spending": {"day": day * UNIT, "month": 20 * UNIT, "margin_percent": 100}});
    revise_settings(&s, &limits(2)).await;
    // Twice its estimate: past the default margin of 50%, within the saved one.
    let double = Fake {
        extra: UNIT,
        ..Fake::default()
    };
    assert_eq!(
        execute(&s, &call(g, "image", 1), &double).await,
        Outcome::Settled(2 * UNIT)
    );

    drop(core);
    drop(s);
    let (core, _) = start_gated(&db, &m, "spend_settings_restart");
    let s = store(&db, 4).await;
    let fake = Fake::default();
    let held = waiting(execute(&s, &call(g, "image", 1), &fake).await);
    assert_eq!(fake.starts.load(Ordering::SeqCst), 0);
    answer(&core, held, "reject").await;
    revise_settings(&s, &limits(3)).await;
    assert_eq!(
        execute(&s, &call(g, "image", 1), &fake).await,
        Outcome::Settled(UNIT)
    );
}

#[tokio::test]
async fn only_an_owner_device_s_approval_makes_a_caps_card_the_saved_limits() {
    let db = db_init("spend_caps_card", &["alpha"]);
    let m = Magpie::start(vec![]);
    let (core, _) = start_gated(&db, &m, "spend_caps_card");
    let s = store(&db, 3).await;
    let g = open_goal(&s, "alpha", "Album", None).await;
    let before = json!({"day": 2 * UNIT, "month": 20 * UNIT, "margin_percent": 10});
    revise_settings(&s, &json!({"spending": before})).await;
    let unreadable = Proposal::Caps(Caps {
        day: i64::MAX,
        ..Caps::default()
    });
    assert_eq!(
        shared(&s, async |tx| spend::propose(tx, g, unreadable).await).await,
        None
    );
    let card = propose(
        &s,
        g,
        Proposal::Caps(Caps {
            day: 7 * UNIT,
            month: 70 * UNIT,
            margin_percent: 25,
        }),
    )
    .await;
    assert!(!close_todo(&s, card, Some("approve"), EndedBy::Agent(Source::Evidence)).await);
    for address in [None, Some(OTHER_ADDRESS)] {
        let (status, _) = api_json(
            &core,
            Method::POST,
            &format!("/goals/items/{}/answer", card.0),
            address,
            Some(&json!({"option": "approve"})),
        )
        .await;
        assert_eq!(status, 403);
    }
    // The one settings write an agent's tool makes.
    let by_agent = json!({"kind": "app", "principal": "owner", "device": "alpha"});
    shared(&s, async |tx| {
        settings::write_day_start_hour(tx, Some(6), &by_agent).await
    })
    .await;
    assert_eq!(read_settings(&core).await.1["spending"], before);

    answer(&core, card, "approve").await;
    let (etag, approved) = read_settings(&core).await;
    let limits = json!({"day": 7 * UNIT, "month": 70 * UNIT, "margin_percent": 25});
    assert_eq!(approved["spending"], limits);
    assert_eq!(approved["settings"]["spending"], limits);
    assert_eq!(approved["settings"]["day_start_hour"], 6);
    assert_eq!(
        approved["revision"]["by"],
        json!({"kind": "app", "principal": "owner@example.com", "device": "phone"})
    );
    let undone = api_req(
        Method::POST,
        &core,
        "/settings/rollback",
        Some(TOKEN),
        Some(OWNER_ADDRESS),
    )
    .header("if-match", etag)
    .send()
    .await
    .unwrap();
    assert_eq!(undone.status(), 200);
    assert_eq!(read_settings(&core).await.1["spending"], before);
}

#[tokio::test]
async fn approving_limits_the_settings_refuse_says_why_and_leaves_the_card_to_reject() {
    let db = db_init("spend_caps_refused", &["alpha"]);
    let m = Magpie::start(vec![]);
    let (core, _) = start_gated(&db, &m, "spend_caps_refused");
    let s = store(&db, 3).await;
    let g = open_goal(&s, "alpha", "Album", None).await;
    let before = json!({"day": 2 * UNIT, "month": 20 * UNIT, "margin_percent": 10});
    revise_settings(&s, &json!({"spending": before})).await;
    let card = propose(&s, g, Proposal::Caps(Caps::default())).await;
    // A card opened before the limits moved into the settings can hold more than they accept.
    shared(&s, async |tx| {
        let sql = "UPDATE goals.spend_cards SET day_cap = 9007199254740992 WHERE todo_id = $1";
        Ok(tx.execute(sql, &[&card.0]).await?)
    })
    .await;
    let (status, body) = api_json(
        &core,
        Method::POST,
        &format!("/goals/items/{}/answer", card.0),
        Some(OWNER_ADDRESS),
        Some(&json!({"option": "approve"})),
    )
    .await;
    assert_eq!(status, 422, "{body}");
    assert_eq!(
        body["error"],
        json!({"code": "invalid_settings", "message": "spending.day: must be a whole number from 0 to 9007199254740991"})
    );
    assert_eq!(read_settings(&core).await.1["spending"], before);
    answer(&core, card, "reject").await;
}

#[tokio::test]
async fn each_spending_card_names_its_own_code_on_the_money_floor() {
    use lina_core::permissions::floor::{self, Ground};
    let db = db_init("spend_codes", &["alpha"]);
    let m = Magpie::start(vec![]);
    let (core, _) = start_gated(&db, &m, "spend_codes");
    let s = store(&db, 3).await;
    let g = open_goal(&s, "alpha", "Album", None).await;
    let names = async |todo: TodoId, code: &str| {
        let card = item(&core, todo.0).await;
        assert_eq!(card["todo"]["approval"]["code"], code, "{card}");
        assert_eq!(floor::ground(code), Some(Ground::Money), "{code}");
    };
    for (proposal, code) in [
        (
            Proposal::Goal {
                budget: 10 * UNIT,
                estimate: UNIT,
            },
            "spend_budget",
        ),
        (
            Proposal::Standing {
                service: "photos".into(),
                monthly: UNIT,
            },
            "spend_standing",
        ),
        (Proposal::Caps(Caps::default()), "spend_limits"),
    ] {
        let card = propose(&s, g, proposal).await;
        names(card, code).await;
        answer(&core, card, "approve").await;
    }
    let fake = Fake {
        extra: UNIT,
        ..Fake::default()
    };
    // A purchase, and a metered call with no price yet.
    for tool in ["buy", "unknown"] {
        let card = waiting(execute(&s, &call(g, tool, 1), &fake).await);
        names(card, "spend_call").await;
        answer(&core, card, "reject").await;
    }
    let outcome = execute(&s, &call(g, "image", 1), &fake).await;
    let Outcome::Paused(review) = outcome else {
        panic!("expected review, got {outcome:?}")
    };
    names(review, "spend_review").await;
}

#[tokio::test]
async fn a_stall_stops_the_adapter_and_an_overrun_stops_the_goal_once() {
    let db = db_init("spend_pause", &["alpha"]);
    let m = Magpie::start(vec![]);
    let (core, _) = start_gated(&db, &m, "spend_pause");
    let s = store(&db, 3).await;
    for stall in [true, false] {
        let g = open_goal(&s, "alpha", if stall { "Stall" } else { "Overrun" }, None).await;
        let t = propose(
            &s,
            g,
            Proposal::Goal {
                budget: 10 * UNIT,
                estimate: UNIT,
            },
        )
        .await;
        answer(&core, t, "approve").await;
        let fake = Fake {
            stall,
            extra: UNIT,
            ..Fake::default()
        };
        let c = call(g, "image", 1);
        let outcome = spend::execute(&s, &c, Duration::from_millis(60), &fake)
            .await
            .unwrap();
        let Outcome::Paused(review) = outcome else {
            panic!("expected review, got {outcome:?}")
        };
        assert_eq!(execute(&s, &c, &fake).await, Outcome::AlreadyStarted);
        assert_eq!(
            execute(&s, &call(g, "image", 1), &fake).await,
            Outcome::Waiting(review)
        );
        assert!(
            spend::recover(&s, "photos", &fake)
                .await
                .unwrap()
                .is_empty()
        );
        assert_eq!(fake.stops.load(Ordering::SeqCst), usize::from(stall));
        let state: String = shared(&s, async |tx| {
            Ok(tx
                .query_one("SELECT state FROM goals.goals WHERE goal_id=$1", &[&g.0])
                .await?
                .get(0))
        })
        .await;
        assert_eq!(state, "stopped");
    }
}

#[tokio::test]
async fn a_lost_caller_cannot_free_the_reservation_or_restart_the_tool() {
    let db = db_init("spend_interrupted", &["alpha", "beta"]);
    let m = Magpie::start(vec![]);
    let (core, _) = start_gated(&db, &m, "spend_interrupted");
    let s = store(&db, 4).await;
    let g = open_goal(&s, "alpha", "First", None).await;
    let other = open_goal(&s, "beta", "Second", None).await;
    let caps = propose(
        &s,
        g,
        Proposal::Caps(Caps {
            day: UNIT,
            ..Caps::default()
        }),
    )
    .await;
    answer(&core, caps, "approve").await;
    let budget = propose(
        &s,
        g,
        Proposal::Standing {
            service: "photos".into(),
            monthly: 10 * UNIT,
        },
    )
    .await;
    answer(&core, budget, "approve").await;
    let fake = Fake {
        stall: true,
        ..Fake::default()
    };
    let c = call(g, "image", 1);
    {
        let running = execute(&s, &c, &fake);
        tokio::pin!(running);
        tokio::select! {
            result = &mut running => panic!("unexpected result {result:?}"),
            () = async {while fake.starts.load(Ordering::SeqCst)==0 {tokio::task::yield_now().await;}} => {}
        }
    }
    assert_eq!(item(&core, g.0).await["goal"]["spend"]["reserved"], "1");
    assert_eq!(execute(&s, &c, &fake).await, Outcome::AlreadyStarted);
    let t = waiting(execute(&s, &call(other, "image", 1), &fake).await);
    assert!(
        item(&core, t.0).await["todo"]["approval"]["target"]
            .as_str()
            .unwrap()
            .contains("today 0")
    );
    shared(&s, async |tx| {
        tx.execute(
            "UPDATE goals.paid_calls SET deadline = clock_timestamp() WHERE call_id=$1",
            &[&c.id],
        )
        .await?;
        Ok(())
    })
    .await;
    drop(s);
    let s = store(&db, 2).await;
    assert!(matches!(
        &spend::recover(&s, "photos", &fake).await.unwrap()[..],
        [Outcome::Paused(_)]
    ));
    assert!(
        spend::recover(&s, "photos", &fake)
            .await
            .unwrap()
            .is_empty()
    );
    assert_eq!(fake.starts.load(Ordering::SeqCst), 1);
    assert_eq!(fake.stops.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn a_stalled_cancel_still_pauses_and_a_review_keeps_only_the_reservation() {
    let db = db_init("spend_stalled_cancel", &["alpha"]);
    let m = Magpie::start(vec![]);
    let (core, _) = start_gated(&db, &m, "spend_stalled_cancel");
    let s = store(&db, 4).await;
    for cancel in [Cancellation::MissingCost, Cancellation::NoResponse] {
        let g = open_goal(&s, "alpha", "Album", None).await;
        let t = propose(
            &s,
            g,
            Proposal::Goal {
                budget: 2 * UNIT,
                estimate: UNIT,
            },
        )
        .await;
        answer(&core, t, "approve").await;
        let tool = Fake {
            stall: true,
            cancel,
            ..Fake::default()
        };
        let c = call(g, "image", 1);
        let outcome = tokio::time::timeout(
            Duration::from_secs(3),
            spend::execute(&s, &c, Duration::from_millis(50), &tool),
        )
        .await
        .expect("the stop request must have a deadline")
        .unwrap();
        let Outcome::Paused(review) = outcome else {
            panic!("missing review {outcome:?}")
        };
        let again =
            tokio::time::timeout(Duration::from_secs(3), spend::recover(&s, "photos", &tool))
                .await
                .expect("recovery must also have a deadline")
                .unwrap();
        assert!(again.iter().all(|r| matches!(r, Outcome::AlreadyStarted)));
        answer(&core, review, "approve").await;
        let next = Fake::default();
        if matches!(tool.cancel, Cancellation::NoResponse) {
            assert_eq!(
                execute(&s, &call(g, "image", 1), &next).await,
                Outcome::Busy
            );
            assert_eq!(next.starts.load(Ordering::SeqCst), 0);
            let stopped = Fake {
                cancel: Cancellation::MissingCost,
                ..Fake::default()
            };
            spend::recover(&s, "photos", &stopped).await.unwrap();
        }
        assert_eq!(
            execute(&s, &call(g, "image", 1), &next).await,
            Outcome::Settled(UNIT)
        );
        let after = item(&core, g.0).await;
        assert_eq!(after["goal"]["spend"]["reserved"], "1");
        assert_eq!(after["goal"]["spend"]["left"], "0");
        let waiting_call = waiting(execute(&s, &call(g, "image", 1), &next).await);
        let reopened = store(&db, 2).await;
        let late = Fake {
            extra: 4 * UNIT,
            ..Fake::default()
        };
        let result = spend::recover(&reopened, "photos", &late).await.unwrap();
        let [Outcome::Paused(overrun)] = result.as_slice() else {
            panic!("missing overrun review {result:?}")
        };
        assert_ne!(*overrun, waiting_call);
        assert_eq!(
            execute(&s, &call(g, "image", 1), &next).await,
            Outcome::Waiting(*overrun)
        );
        assert!(
            spend::recover(&reopened, "photos", &late)
                .await
                .unwrap()
                .is_empty()
        );
        let line = item(&core, g.0).await;
        assert_eq!(line["goal"]["spend"]["reserved"], "0");
        assert_eq!(line["goal"]["spend"]["used"], "5");
        assert_eq!(late.stops.load(Ordering::SeqCst), 1);
    }
}

#[tokio::test]
async fn a_late_charge_updates_the_open_review_once() {
    let db = db_init("spend_late", &["alpha"]);
    let m = Magpie::start(vec![]);
    let (core, _) = start_gated(&db, &m, "spend_late");
    let s = store(&db, 3).await;
    let g = open_goal(&s, "alpha", "Late charge", None).await;
    let t = propose(
        &s,
        g,
        Proposal::Goal {
            budget: 5 * UNIT,
            estimate: UNIT,
        },
    )
    .await;
    answer(&core, t, "approve").await;
    let tool = Fake {
        stall: true,
        cancel: Cancellation::MissingCost,
        ..Fake::default()
    };
    let c = call(g, "image", 1);
    let Outcome::Paused(review) = spend::execute(&s, &c, Duration::from_millis(50), &tool)
        .await
        .unwrap()
    else {
        panic!("expected a review")
    };
    let late = Fake {
        extra: 3 * UNIT,
        ..Fake::default()
    };
    assert_eq!(
        spend::recover(&s, "photos", &late).await.unwrap(),
        [Outcome::Paused(review)]
    );
    assert!(
        item(&core, review.0).await["todo"]["approval"]["target"]
            .as_str()
            .unwrap()
            .contains("cost 3")
    );
    assert!(
        spend::recover(&s, "photos", &late)
            .await
            .unwrap()
            .is_empty()
    );
    assert_eq!(execute(&s, &c, &late).await, Outcome::AlreadyStarted);
    assert_eq!(item(&core, g.0).await["goal"]["spend"]["used"], "3");
}

fn choices() -> [String; 2] {
    ["reject", "approve"].map(str::to_owned)
}

async fn approve(core: &Core, todo: TodoId, card: &Value) -> (u16, Value) {
    let body = json!({"option": "approve", "revision": card["todo"]["approval"]["revision"]});
    let path = format!("/goals/items/{}/answer", todo.0);
    api_json(core, Method::POST, &path, Some(OWNER_ADDRESS), Some(&body)).await
}

/// Approves the card as it is shown while a writer holds the events lock and changes what the card asks for. The writer
/// commits only once the approve waits for that lock.
async fn approve_while_revised(core: &Core, s: &Store, todo: TodoId, asks: Code) -> (u16, Value) {
    let shown = item(core, todo.0).await;
    let (held, holds) = tokio::sync::oneshot::channel();
    let approving = async {
        holds.await.unwrap();
        approve(core, todo, &shown).await
    };
    let revising = shared(s, async |tx| {
        let what = "Cost 9. Go on?";
        let revision = Revision {
            what,
            why: "",
            recommend: "",
            material: "",
            options: &choices(),
        };
        assert!(goals::todo_revise(tx, todo, revision).await?);
        goals::todo_approval(tx, todo, asks, &json!({"target": what})).await?;
        let writer: i32 = tx.query_one("SELECT pg_backend_pid()", &[]).await?.get(0);
        held.send(()).unwrap();
        let waits =
            "SELECT EXISTS (SELECT FROM pg_locks WHERE locktype = 'advisory' AND NOT granted
            AND $1 = ANY(pg_blocking_pids(pid)))";
        let deadline = Instant::now() + Duration::from_secs(30);
        while !shared(s, async |tx| {
            Ok(tx.query_one(waits, &[&writer]).await?.get::<_, bool>(0))
        })
        .await
        {
            assert!(
                Instant::now() < deadline,
                "the approve never waited for the lock"
            );
            tokio::task::yield_now().await;
        }
        Ok(())
    });
    tokio::join!(approving, revising).0
}

#[tokio::test]
async fn an_approve_that_waits_while_its_card_is_revised_approves_nothing() {
    let db = db_init("spend_revised", &["alpha"]);
    let m = Magpie::start(vec![]);
    let (core, _) = start_gated(&db, &m, "spend_revised");
    let s = store(&db, 4).await;
    let state = async |sql: &str, id: Uuid| -> String {
        shared(&s, async |tx| Ok(tx.query_one(sql, &[&id]).await?.get(0))).await
    };
    let goal_state = "SELECT state FROM goals.goals WHERE goal_id = $1";
    let card_state = "SELECT state FROM goals.todos WHERE todo_id = $1";

    let g = open_goal(&s, "alpha", "Album", None).await;
    let budget = propose(
        &s,
        g,
        Proposal::Goal {
            budget: 5 * UNIT,
            estimate: UNIT,
        },
    )
    .await;
    answer(&core, budget, "approve").await;
    let tool = Fake {
        stall: true,
        cancel: Cancellation::MissingCost,
        ..Fake::default()
    };
    let paused = spend::execute(&s, &call(g, "image", 1), Duration::from_millis(50), &tool).await;
    let Outcome::Paused(review) = paused.unwrap() else {
        panic!("expected a review")
    };
    // A card outside spending is answered by its own handler, which keeps the same order.
    let options = choices();
    let new = NewTodo {
        options: &options,
        ..new_todo(None, None, "Write in the shared folder?")
    };
    let folder = open_todo(&s, "alpha", new).await.unwrap();
    shared(&s, async |tx| {
        goals::todo_approval(
            tx,
            folder,
            RUN_WRITE,
            &json!({"target": "the shared folder"}),
        )
        .await
    })
    .await;

    for (card, asks) in [(review, SPEND_REVIEW), (folder, RUN_WRITE)] {
        let (status, said) = approve_while_revised(&core, &s, card, asks).await;
        let code = said["error"]["code"].as_str();
        assert_eq!((status, code), (409, Some("approval_stale")), "{said}");
        assert_eq!(state(card_state, card.0).await, "open");
    }
    assert_eq!(state(goal_state, g.0).await, "stopped");

    let (status, said) = approve(&core, review, &item(&core, review.0).await).await;
    assert_eq!(status, 200, "{said}");
    assert_eq!(state(goal_state, g.0).await, "open");

    // The folder card takes its answer only from an owner device, and keeps which one gave it.
    let revision = item(&core, folder.0).await["todo"]["approval"]["revision"].clone();
    let body = json!({"option": "approve", "revision": revision});
    let path = format!("/goals/items/{}/answer", folder.0);
    let (status, said) =
        api_json(&core, Method::POST, &path, Some(OTHER_ADDRESS), Some(&body)).await;
    let code = said["error"]["code"].as_str();
    assert_eq!((status, code), (403, Some("not_owner_device")), "{said}");
    assert_eq!(state(card_state, folder.0).await, "open");
    let (status, said) =
        api_json(&core, Method::POST, &path, Some(OWNER_ADDRESS), Some(&body)).await;
    assert_eq!(status, 200, "{said}");
    let recorded = "SELECT concat_ws('|', count(*), min(choice), min(evidence #>> '{by,device}'), min(evidence->>'method'))
        FROM permissions.decisions WHERE kind = 'approval_answer' AND evidence->>'card' = $1::uuid::text";
    let record: String = scoped(&s, "alpha", async |tx| {
        Ok(tx.query_one(recorded, &[&folder.0]).await?.get(0))
    })
    .await;
    assert_eq!(record, "1|approve|phone|button");
}

#[tokio::test]
async fn an_approved_review_resumes_its_goal_and_closes_the_card_that_asks_to() {
    let db = db_init("spend_resume", &["alpha"]);
    let m = Magpie::start(vec![]);
    let (core, _) = start_gated(&db, &m, "spend_resume");
    let s = store(&db, 3).await;
    let g = open_goal(&s, "alpha", "Album", None).await;
    let budget = Proposal::Goal {
        budget: 10 * UNIT,
        estimate: UNIT,
    };
    answer(&core, propose(&s, g, budget).await, "approve").await;
    let fake = Fake {
        extra: UNIT,
        ..Fake::default()
    };
    let Outcome::Paused(review) = execute(&s, &call(g, "image", 1), &fake).await else {
        panic!("expected a review")
    };
    let card = shared(&s, async |tx| goals::resume_ask(tx, g).await)
        .await
        .unwrap();

    answer(&core, review, "approve").await;
    assert_eq!(item(&core, card.0).await["state"], "done");
    let state: String = shared(&s, async |tx| {
        Ok(tx
            .query_one("SELECT state FROM goals.goals WHERE goal_id=$1", &[&g.0])
            .await?
            .get(0))
    })
    .await;
    assert_eq!(state, "open");
}
