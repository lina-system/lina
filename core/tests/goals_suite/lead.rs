//! A change of lead over the real store and routes: what follows the new lead, and what stays (lina#1634).

use std::fs;
use std::os::unix::fs::PermissionsExt as _;
use std::path::Path;
use std::time::SystemTime;

use chrono::{DateTime, Days, NaiveDate, NaiveTime, TimeDelta, Utc};
use chrono_tz::Tz;
use lina_core::goals::deadline::{self, DeadlineSpec};
use lina_core::goals::{self, GoalId, NewTodo, OpenedBy, TodoId};
use lina_core::memory::milestones::Due;
use lina_core::store::{AgentId, Store};
use reqwest::Method;
use serde_json::{Value, json};
use uuid::Uuid;

use super::deadline::{plan_bound_tasks, seed_milestone};
use super::settings::conforms_world;
use crate::magpie::Magpie;
use crate::server::{Core, OTHER_ADDRESS, OWNER_ADDRESS, TOKEN, owner_args};
use crate::support::Database;
use crate::{
    api_json, api_req, db_init, events_after, new_todo, open_goal, open_todo, owner, start_gated,
    store, tmp_dir,
};

const PATH: &str = "/person/assignments";

struct Team {
    name: String,
    db: Database,
    s: Store,
    gateway: Magpie,
    core: Core,
}

impl Team {
    /// `agents` served on a listed model, the first of them the lead.
    async fn new(name: &str, agents: &[&str]) -> Self {
        let db = db_init(name, agents);
        db.lina_core(&["person", "set", "--lina-agent", agents[0]]);
        Self::on(name, db).await
    }

    async fn on(name: &str, db: Database) -> Self {
        let (s, gateway) = (store(&db, 2).await, Magpie::start(Vec::new()));
        gateway.models(["test-model"]);
        let (core, _) = start_gated(&db, &gateway, name);
        Self {
            name: name.to_owned(),
            db,
            s,
            gateway,
            core,
        }
    }

    /// Starts the core again with the stand-in engine, whose record goes in `dir`.
    fn with_engine(&mut self, dir: &Path) {
        self.core.terminate();
        let args = stand_in(dir);
        let args: Vec<&str> = args.iter().map(String::as_str).collect();
        self.core = Core::start_with_args(&self.db, &self.gateway, &args);
    }

    /// The person's `words` to `agent` in its own chat, once its turn is over.
    async fn told(&self, agent: &str, words: &str) {
        let turn = api_req(
            Method::POST,
            &self.core,
            &format!("/agents/{agent}/talk"),
            Some(TOKEN),
            Some(OWNER_ADDRESS),
        )
        .json(&json!({"parts": [{"type": "text", "text": words}]}))
        .send()
        .await
        .unwrap();
        let events = turn.text().await.unwrap();
        ok! { events.contains("event: done"), "{events}" };
    }

    /// Starts the core again on the same store, with `gateway` behind it.
    fn restart(&mut self, gateway: Magpie) {
        self.core.terminate();
        self.gateway = gateway;
        self.core = start_gated(&self.db, &self.gateway, &self.name).0;
    }

    async fn send(&self, method: Method, path: &str, body: Option<&Value>) -> (u16, Value) {
        api_json(&self.core, method, path, Some(OWNER_ADDRESS), body).await
    }

    async fn read(&self) -> Value {
        let (status, body) = self.send(Method::GET, PATH, None).await;
        eq! { status, 200, "{body}" };
        conforms_world("GET /person/assignments", 200, &body);
        body
    }

    async fn change(&self, body: Value) -> (u16, Value) {
        let (status, read) = self.send(Method::PATCH, PATH, Some(&body)).await;
        conforms_world("PATCH /person/assignments", status, &read);
        (status, read)
    }

    async fn changed(&self, body: Value) -> Value {
        let (status, read) = self.change(body).await;
        eq! { status, 200, "{read}" };
        read
    }

    /// The person's words through the receiving place; with `more` naming no `agent` they are unaddressed.
    async fn said(&self, text: &str, more: Value) -> Value {
        let mut body =
            json!({"request_key": Uuid::new_v4(), "agent": "", "source": "owner", "text": text});
        body.as_object_mut()
            .unwrap()
            .extend(more.as_object().unwrap().clone());
        let (status, read) = self.send(Method::POST, "/intake", Some(&body)).await;
        eq! { status, 200, "{read}" };
        read
    }

    /// The conversation of `agent` that holds the person's `words`.
    async fn heard(&self, agent: &str, words: &str) -> Vec<Uuid> {
        sc! { &self.s, agent, |tx| Ok(tx.query("SELECT conversation_id::uuid FROM talk.messages WHERE speaker = 'owner' AND content LIKE '%' || $1", &[&words]).await?.iter().map(|r| r.get(0)).collect()) }
    }

    async fn item(&self, id: Uuid) -> Value {
        let (status, item) = self
            .send(Method::GET, &format!("/goals/items/{id}"), None)
            .await;
        eq! { status, 200, "{item}" };
        item
    }

    /// A to-do the person adds on the board without naming an agent.
    async fn added(&self, text: &str) -> Value {
        let (status, item) = self
            .send(Method::POST, "/goals/items", Some(&json!({"text": text})))
            .await;
        eq! { status, 201, "{item}" };
        item
    }

    /// Every goal and to-do as the store holds it.
    async fn work(&self) -> Value {
        let sql = "SELECT jsonb_build_object(
            'goals', (SELECT jsonb_agg(to_jsonb(g) ORDER BY g.goal_id) FROM goals.goals AS g),
            'todos', (SELECT jsonb_agg(to_jsonb(t) ORDER BY t.todo_id) FROM goals.todos AS t))";
        q1! { &self.s, sql }
    }
}

fn question(goal: Option<GoalId>, what: &str) -> NewTodo<'_> {
    NewTodo {
        judgement: true,
        opened_by: OpenedBy::Agent,
        ..new_todo(goal, None, what)
    }
}

async fn asked(s: &Store, agent: &str, goal: Option<GoalId>, what: &str) -> TodoId {
    open_todo(s, agent, question(goal, what)).await.unwrap()
}

async fn conversation_of(s: &Store, goal: GoalId) -> Uuid {
    q1! { s, "SELECT conversation_id FROM goals.goals WHERE goal_id = $1", goal.0 }
}

#[tokio::test]
async fn the_next_unaddressed_chat_reaches_a_saved_lead_that_restarts_and_outages_keep() {
    let mut team = Team::new("lead_next_chat", &["alpha", "beta", "gamma"]).await;
    eq! { team.said("Plan my morning", json!({})).await["agent"], "alpha" };

    let before = events_after(&team.s, 0).await.len();
    eq! { team.changed(json!({"lead": "beta"})).await["lead"], "beta" };
    let mut events = events_after(&team.s, 0).await.split_off(before);
    // Alpha's turn runs on beside the change, and its message and its end are announced whenever they are stored.
    events.retain(|e| *e != ("talk".into(), "message".into(), "alpha".into()));
    eq! { events, [("agents".into(), "responsibilities".into(), "owner".into())] };

    let agree = async |team: &Team, words: &str| {
        eq! { team.said(words, json!({})).await["agent"], "beta" };
        eq! { team.heard("beta", words).await.len(), 1 };
        // Another client reads the default contact from the settings.
        let (_, settings) = api_json(
            &team.core,
            Method::GET,
            "/settings",
            Some(OTHER_ADDRESS),
            None,
        )
        .await;
        eq! { (&settings["lina_agent"], &team.read().await["lead"]), (&json!("beta"), &json!("beta")) };
    };
    agree(&team, "Plan my afternoon").await;

    // The gateway lists nothing after the restart: no agent can be reached, and the saved lead stands.
    team.restart(Magpie::start(Vec::new()));
    agree(&team, "Plan my evening").await;
    let (status, refused) = team.change(json!({"lead": "gamma"})).await;
    eq! { (status, &refused["error"]["code"]), (503, &json!("models_unreachable")) };
    agree(&team, "Plan my night").await;
}

#[tokio::test]
async fn a_refused_or_failed_change_leaves_every_assignment_as_it_was() {
    let db = db_init("lead_refused", &["alpha", "beta"]);
    db.lina_core(&["agent", "set", "ghost"]);
    db.lina_core(&["agent", "set", "far", "--model", "unlisted-model"]);
    db.lina_core(&["person", "set", "--lina-agent", "alpha"]);
    let team = Team::on("lead_refused", db).await;
    let row = async || -> Value {
        q1! { &team.s, "SELECT to_jsonb(p) FROM world.person AS p" }
    };
    let (saved, read, events) = (
        row().await,
        team.read().await,
        events_after(&team.s, 0).await,
    );

    for (change, status, code) in [
        (json!({"lead": "ghost"}), 404, "unknown_agent"),
        (json!({"lead": "nobody"}), 404, "unknown_agent"),
        (json!({"lead": "far"}), 409, "agent_unreachable"),
        (json!({"lead": null}), 400, "invalid_assignments"),
        (json!({}), 400, "invalid_assignments"),
        (
            json!({"lead": "beta", "todo_agent": "ghost"}),
            404,
            "unknown_agent",
        ),
        (
            json!({"lead": "beta", "timezone": "Mars/Olympus"}),
            400,
            "invalid_assignments",
        ),
        (
            json!({"lead": "beta", "name": "Ada"}),
            400,
            "invalid_assignments",
        ),
    ] {
        let (got, body) = team.change(change.clone()).await;
        eq! { (got, &body["error"]["code"]), (status, &json!(code)), "{change}" };
    }
    let change = json!({"lead": "beta"});
    let (status, _) = api_json(
        &team.core,
        Method::PATCH,
        PATH,
        Some(OTHER_ADDRESS),
        Some(&change),
    )
    .await;
    eq! { status, 403 };

    // The store fails after the row is written.
    let o = owner(&team.db).await;
    o.batch_execute(
        "CREATE FUNCTION public.refuse_event() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN RAISE 'the disk is full'; END $$;
         CREATE TRIGGER refuse_event BEFORE INSERT ON public.events FOR EACH ROW WHEN (NEW.kind = 'responsibilities') EXECUTE FUNCTION public.refuse_event()",
    )
    .await
    .unwrap();
    let (status, failed) = team.change(change.clone()).await;
    eq! { (status, &failed["error"]["code"]), (500, &json!("store_error")) };
    eq! { (row().await, team.read().await, events_after(&team.s, 0).await), (saved, read, events) };
    eq! { team.said("Plan my day", json!({})).await["agent"], "alpha" };

    o.batch_execute("DROP TRIGGER refuse_event ON public.events")
        .await
        .unwrap();
    eq! { team.changed(change).await["lead"], "beta" };
}

#[tokio::test]
async fn words_that_answer_follow_a_thread_or_name_an_agent_pass_the_new_lead_by() {
    let team = Team::new("lead_replies", &["alpha", "beta", "gamma"]).await;
    let colour = asked(&team.s, "alpha", None, "Which colour is the door?").await;
    let trip = open_goal(&team.s, "gamma", "Plan the trip", None).await;
    let day = asked(&team.s, "gamma", Some(trip), "Which day do we leave?").await;
    let tickets = asked(&team.s, "gamma", Some(trip), "Who keeps the tickets?").await;
    let trip_conversation = conversation_of(&team.s, trip).await;
    let skis = open_goal(&team.s, "gamma", "Wax the skis", None).await;
    for (key, goal) in [("trip", trip), ("skis", skis)] {
        ex! { &team.s, "INSERT INTO public.intake_thread_links (thread_key, goal_id, agent) VALUES ($1, $2, 'gamma')", key, goal.0 };
    }
    team.changed(json!({"lead": "beta"})).await;

    let door = team
        .said("The green one", json!({"reply_to": colour.0}))
        .await;
    eq! { (&door["agent"], &door["target_id"]), (&json!("alpha"), &json!(colour.0)) };
    eq! { team.heard("alpha", "The green one").await.len(), 1 };
    for (words, more) in [
        ("On Friday then", json!({"reply_to": day.0})),
        ("Make it two nights", json!({"thread_key": "trip"})),
        // The name of another agent can be the answer itself.
        ("Beta, as always", json!({"reply_to": tickets.0})),
        ("Beta, then the train", json!({"thread_key": "trip"})),
    ] {
        eq! { team.said(words, more).await["agent"], "gamma", "{words}" };
        eq! { team.heard("gamma", words).await, [trip_conversation] };
    }
    // A message posted to the goal itself, as an open thread and its draft are sent.
    let sent = api_req(
        Method::POST,
        &team.core,
        &format!("/goals/items/{}/talk", trip.0),
        Some(TOKEN),
        Some(OWNER_ADDRESS),
    )
    .json(&json!({"parts": [{"type": "text", "text": "Leave the skis at home"}]}))
    .send()
    .await
    .unwrap();
    eq! { sent.status(), 200 };
    sent.bytes().await.unwrap();
    eq! { team.heard("gamma", "Leave the skis at home").await, [trip_conversation] };

    // A correction after the goal ended still reaches the agent that kept it.
    let ended = sc! { &team.s, "gamma", |tx| goals::goal_done(tx, trip, Some("It is booked."), &[], &[]).await };
    ok! { ended };
    let late = team
        .said(
            "That was two nights too many",
            json!({"thread_key": "trip"}),
        )
        .await;
    eq! { late["agent"], "gamma", "{late}" };
    eq! { team.heard("gamma", "That was two nights too many").await.len(), 1 };
    // Once a goal is done or stopped, an agent called on its thread hears the words itself.
    ok! { sc! { &team.s, "gamma", |tx| goals::goal_stop(tx, skis, "There is no snow.").await } };
    eq! { team.said("Those were my old skis", json!({"thread_key": "skis"})).await["agent"], "gamma" };
    for (words, key) in [
        ("@beta which trip comes next?", "trip"),
        ("Beta, whose skis are these?", "skis"),
    ] {
        eq! { team.said(words, json!({"thread_key": key})).await["agent"], "beta", "{words}" };
        eq! { team.heard("beta", words).await.len(), 1 };
    }

    eq! { team.said("Gamma, what is left to pack?", json!({})).await["agent"], "gamma" };
    eq! { team.said("What is left today?", json!({})).await["agent"], "beta" };
    ok! { team.heard("beta", "The green one").await.is_empty() };
    let owner: String = q1! { &team.s, "SELECT agent FROM goals.goals WHERE goal_id = $1", trip.0 };
    eq! { owner, "gamma" };
}

#[tokio::test]
async fn one_assignment_changes_at_a_time_and_to_dos_keep_who_asked_and_who_prepares() {
    let team = Team::new("lead_one_at_a_time", &["alpha", "beta", "gamma", "delta"]).await;
    // More to-dos than a day prepares by default.
    let (by, day) = (
        json!({"kind": "cli", "principal": "owner", "device": "local"}),
        json!({"intake": {"daily_preparations": 20}}),
    );
    ex! { &team.s, "INSERT INTO public.settings (rev, by, base, settings) VALUES (1, $1, 0, $2)", by, day };
    let goal = open_goal(&team.s, "delta", "Repaint the hall", None).await;
    asked(&team.s, "delta", Some(goal), "Which paint do we buy?").await;

    // (kept by, prepared by) of a to-do added by hand, and of one said in chat.
    let new_todos = async |n: &str| {
        let who = |item: &Value| {
            (
                item["agent"].as_str().unwrap().to_owned(),
                item["todo"]["assignedAgent"].as_str().unwrap().to_owned(),
            )
        };
        let by_hand = team.added(&format!("Buy stamps {n}")).await;
        let told = team
            .said(
                &format!("remind me to renew the parking pass {n}"),
                json!({}),
            )
            .await;
        eq! { told["route"], "owner_todo" };
        let said = team
            .item(told["target_id"].as_str().unwrap().parse().unwrap())
            .await;
        let prepares: String = q1! { &team.s, "SELECT agent FROM goals.goals WHERE goal_id = $1::text::uuid", told["linked_goal_id"].as_str().unwrap() };
        eq! { prepares, who(&said).1 };
        (who(&by_hand), who(&said))
    };
    let of = |kept: &str, prepared: &str| (kept.to_owned(), prepared.to_owned());

    eq! { new_todos("one").await, (of("alpha", "alpha"), of("alpha", "alpha")) };
    let mut now = team.read().await;
    eq! { now, json!({"lead": "alpha", "todo_agent": "alpha", "watch_agent": null, "timezone": "UTC"}) };

    for (key, agent, todos) in [
        ("lead", "beta", (of("alpha", "alpha"), of("beta", "alpha"))),
        (
            "todo_agent",
            "gamma",
            (of("gamma", "gamma"), of("beta", "gamma")),
        ),
        (
            "watch_agent",
            "alpha",
            (of("gamma", "gamma"), of("beta", "gamma")),
        ),
        (
            "lead",
            "alpha",
            (of("gamma", "gamma"), of("alpha", "gamma")),
        ),
    ] {
        let work = team.work().await;
        now[key] = json!(agent);
        eq! { team.changed(json!({key: agent})).await, now };
        eq! { team.work().await, work, "{key} moved work" };
        eq! { new_todos(&format!("{key} {agent}")).await, todos, "{key} {agent}" };
    }

    // Without a choice the built-in `operations` agent still prepares what is said in chat, whoever leads.
    team.db
        .lina_core(&["agent", "set", "operations", "--model", "test-model"]);
    now["todo_agent"] = json!("alpha");
    eq! { team.changed(json!({"todo_agent": null})).await, now };
    team.changed(json!({"lead": "beta"})).await;
    eq! { new_todos("unchosen").await, (of("alpha", "alpha"), of("beta", "operations")) };
    team.changed(json!({"todo_agent": "gamma"})).await;
    eq! { new_todos("chosen").await, (of("gamma", "gamma"), of("beta", "gamma")) };
}

/// An import that names no agent chooses who prepares the to-do once; what the person moved since stays (lina#1138).
#[tokio::test]
async fn a_newer_import_without_an_agent_keeps_who_prepares_the_to_do() {
    let team = Team::new("lead_import_again", &["alpha", "beta"]).await;
    let delivered = async |revision: i64| {
        let body = json!({"text": format!("Fix the gate, revision {revision}"),
            "once_key": "github:conn-1:issue:9001", "external_revision": revision});
        team.send(Method::POST, "/goals/items", Some(&body)).await
    };
    let (status, first) = delivered(1).await;
    eq! { (status, &first["agent"], &first["todo"]["assignedAgent"]), (201, &json!("alpha"), &json!("alpha")) };

    let todo = TodoId(first["id"].as_str().unwrap().parse().unwrap());
    let beta = AgentId::new("beta");
    let moved = team
        .s
        .shared(async |tx| goals::todo_assign(tx, todo, &beta).await)
        .await
        .unwrap();
    ok! { moved };

    let (status, again) = delivered(2).await;
    eq! { (status, &again["id"], &again["title"]), (200, &first["id"], &json!("Fix the gate, revision 2")) };
    eq! { again["todo"]["assignedAgent"], "beta" };

    // An import that names its agent chooses nobody to prepare it.
    let body =
        json!({"text": "Oil the hinge", "agent": "beta", "once_key": "github:conn-1:issue:9002"});
    let (status, named) = team.send(Method::POST, "/goals/items", Some(&body)).await;
    eq! { (status, &named["agent"], &named["todo"]["assignedAgent"]), (201, &json!("beta"), &Value::Null) };
}

/// The arguments of a core whose engine is the stand-in with its record in `dir`.
fn stand_in(dir: &Path) -> Vec<String> {
    let engine = dir.join("engine");
    let script = format!(
        "#!/bin/sh\nexec '{}' '{d}/env' '{d}/pids' hello '{d}/record'\n",
        env!("CARGO_BIN_EXE_engine-stand-in"),
        d = dir.display()
    );
    fs::write(&engine, script).unwrap();
    fs::set_permissions(&engine, fs::Permissions::from_mode(0o755)).unwrap();
    let mut args = owner_args(dir);
    args.extend(["--engine".to_owned(), engine.to_str().unwrap().to_owned()]);
    args
}

/// Words that state `fact` and have the stand-in keep it with `remember` under the topic `trip`.
fn kept_by_stand_in(fact: &str) -> String {
    let answer = json!({"type": "message", "id": "noted", "message": {"role": "assistant", "content": [{"type": "text", "text": "Noted."}]}});
    let frames = json!([
        {"type": "tool_call", "id": "keep", "call": "keep", "tool": "remember", "arguments": {"text": fact, "subject_key": "trip"}},
        {"type": "line", "line": answer.to_string()},
    ]);
    format!("await:{frames}")
}

const EAST: &str = "Pacific/Kiritimati";
const WEST: &str = "Pacific/Pago_Pago";

/// The person's calendar as the core reads it: whether what was due yesterday in [`EAST`] is overdue, when the day of
/// a new question's due date ends, the zone and wall-clock time of a new schedule, and a new reminder.
async fn calendar(team: &Team, overdue: GoalId, n: &str) -> Value {
    let paint = NewTodo {
        due: NaiveDate::from_ymd_opt(2030, 1, 16),
        ..question(None, "Which paint do we buy?")
    };
    let paint = open_todo(&team.s, "gamma", paint).await.unwrap();
    let due_at: String = q1! { &team.s, "SELECT to_char(due_at AT TIME ZONE 'UTC', 'YYYY-MM-DD HH24:MI:SS') FROM public.outgoing WHERE item_id = $1", paint.0.to_string() };

    let told = team
        .said(
            &format!("check the {n} deploy status every morning"),
            json!({"agent": "gamma"}),
        )
        .await;
    eq! { told["target_kind"], "routine_proposal" };
    let card = told["target_id"].as_str().unwrap();
    let (status, answered) = team
        .send(
            Method::POST,
            &format!("/goals/items/{card}/answer"),
            Some(&json!({"option": "approve"})),
        )
        .await;
    eq! { status, 200, "{answered}" };
    let schedule: Value = q1! { &team.s, "SELECT jsonb_build_array(zone, to_char(next_due AT TIME ZONE $1, 'HH24:MI')) FROM public.routines WHERE kind = 'routine' AND strpos(prompt, $2) > 0", EAST, format!("the {n} deploy status") };

    let goal = open_goal(&team.s, "alpha", &format!("Album {n}"), None).await;
    let release = Some(Due::Date("2030-01-18".into()));
    let (milestone, _) = seed_milestone(&team.db, &team.s, n, "release", release).await;
    let spec = DeadlineSpec {
        milestone,
        lead: TimeDelta::days(2),
        reminder_lead: TimeDelta::days(1),
        reminder_at: NaiveTime::from_hms_opt(9, 0, 0),
    };
    let task = plan_bound_tasks(&team.s, goal, &[("Prepare", spec)]).await[0];
    let bound = sc! { &team.s, "alpha", |tx| deadline::read(tx, task).await }.unwrap();
    let reminder = bound.reminder.unwrap();

    json!({
        "zone": team.read().await["timezone"],
        "flag": team.item(overdue.0).await["goal"]["flag"],
        "due_at": due_at,
        "schedule": schedule,
        "reminder": [reminder.zone, reminder.due_at.unwrap().to_rfc3339()],
    })
}

/// The two zones are 25 hours apart, so whenever this runs the agents stand on two dates, a local midnight between them.
#[tokio::test]
async fn a_change_across_a_local_midnight_keeps_the_persons_days_and_every_schedule() {
    let db = db_init("lead_midnight", &["alpha", "beta", "gamma"]);
    db.lina_core(&["agent", "set", "alpha", "--timezone", EAST]);
    db.lina_core(&["agent", "set", "beta", "--timezone", WEST]);
    db.lina_core(&["person", "set", "--lina-agent", "alpha"]);
    let mut team = Team::on("lead_midnight", db).await;
    let today = |zone: &str| {
        DateTime::<Utc>::from(SystemTime::now())
            .with_timezone(&zone.parse::<Tz>().unwrap())
            .date_naive()
    };
    ne! { today(EAST), today(WEST) };

    let (friday, saturday) = ("The trip starts on Friday.", "The trip starts on Saturday.");
    team.with_engine(&tmp_dir("lead_midnight_first"));
    team.told("alpha", &kept_by_stand_in(friday)).await;
    let gateway = Magpie::start(Vec::new());
    gateway.models(["test-model"]);
    team.restart(gateway);

    let lease = open_goal(&team.s, "gamma", "Renew the lease", None).await;
    let sign = NewTodo {
        due: today(EAST).checked_sub_days(Days::new(1)),
        ..question(Some(lease), "Sign the lease?")
    };
    open_todo(&team.s, "gamma", sign).await.unwrap();

    let before = calendar(&team, lease, "first").await;
    eq! { before, json!({
        "zone": EAST, "flag": "overdue", "due_at": "2030-01-16 09:59:59",
        "schedule": [EAST, "09:00"], "reminder": [EAST, "2030-01-14T19:00:00+00:00"],
    }) };
    let saved = async |team: &Team| -> Value {
        q1! { &team.s, "SELECT jsonb_agg(jsonb_build_array(routine_id, keeper, zone, cron, next_due) ORDER BY routine_id) FROM public.routines WHERE next_due > '2030-01-01'" }
    };
    let reminders = saved(&team).await;

    eq! { team.changed(json!({"lead": "beta"})).await["timezone"], EAST };
    eq! { saved(&team).await, reminders };
    eq! { calendar(&team, lease, "second").await, before };

    // The new lead is told the person's day and hour, not those of its own zone.
    let dir = tmp_dir("lead_midnight_engine");
    team.with_engine(&dir);
    let day = today(EAST);
    team.told("beta", &kept_by_stand_in(saturday)).await;
    let days = [day, today(EAST)];
    let sent = fs::read_to_string(dir.join("record.sent")).unwrap();
    ok! { days.iter().any(|d| sent.contains(&format!("Today is {} ({EAST})", d.format("%A %Y-%m-%d")))), "{sent}" };
    let first: String = sc! { &team.s, "beta", |tx| Ok(tx.query_one("SELECT split_part(content, E'\\n', 1) FROM talk.messages WHERE speaker = 'owner' AND content LIKE '%starts on Saturday%'", &[]).await?.get(0)) };
    ok! { first.ends_with(EAST) && days.iter().any(|d| first.contains(&d.to_string())), "{first}" };

    // That correction is kept under the person's day too, so it stands beside what the earlier lead kept.
    let sql =
        "SELECT l.text, l.at::text, to_char(m.ts AT TIME ZONE $1::text, 'YYYY-MM-DD'), l.state
        FROM memory.lines AS l JOIN memory.line_sources AS s ON s.line_id = l.line_id
        JOIN talk.messages AS m ON m.message_id = s.message_id
        WHERE l.subject_key = 'trip' ORDER BY l.line_id";
    let kept: Vec<[String; 4]> = owner(&team.db)
        .await
        .query(sql, &[&EAST])
        .await
        .unwrap()
        .iter()
        .map(|r| [r.get(0), r.get(1), r.get(2), r.get(3)])
        .collect();
    eq! { kept.len(), 2, "{kept:?}" };
    let (first, second) = (kept[0][2].as_str(), kept[1][2].as_str());
    // Only a midnight of the person's between the two turns may end the earlier line.
    let states = if first == second {
        ["contested", "contested"]
    } else {
        ["ended", "current"]
    };
    eq! { kept, [[friday, first, first, states[0]], [saturday, second, second, states[1]]] };

    let reminders = saved(&team).await;
    let gateway = Magpie::start(Vec::new());
    gateway.models(["test-model"]);
    team.restart(gateway);
    eq! { saved(&team).await, reminders };
    eq! { calendar(&team, lease, "third").await, before };

    // The zone is the person's now: neither lead's own setting moves it, and only a change of it does.
    team.db
        .lina_core(&["agent", "set", "alpha", "--timezone", "Asia/Seoul"]);
    eq! { team.read().await["timezone"], EAST };
    let moved = team.changed(json!({"timezone": WEST})).await;
    eq! { (&moved["timezone"], &moved["lead"]), (&json!(WEST), &json!("beta")) };
    eq! { team.item(lease.0).await["goal"]["flag"], Value::Null };
}

#[tokio::test]
async fn a_lead_reads_two_conflicting_goals_and_gains_no_say_over_them() {
    let mut team = Team::new("lead_conflict", &["alpha", "beta", "gamma", "delta"]).await;
    let dir = tmp_dir("lead_conflict_engine");
    let args = stand_in(&dir);
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    team.core.terminate();
    team.core = Core::start_with_args(&team.db, &team.gateway, &args);

    let secret = "zanzibar-lantern-7731";
    let private = format!("The glasshouse code is {secret}.");
    let mut held = Vec::new();
    for (agent, title) in [
        ("gamma", "Record the album at three"),
        ("delta", "Film the album at three"),
    ] {
        let goal = open_goal(&team.s, agent, title, None).await;
        let hold = asked(&team.s, agent, Some(goal), "Who gets the studio at three?").await;
        let conversation = conversation_of(&team.s, goal).await.to_string();
        sc! { &team.s, agent, |tx| {
            tx.execute("INSERT INTO talk.messages (uid, source, agent_id, conversation_id, role, speaker, scope, content, content_sha256, ts) VALUES ($1, 'agent', $2, $3, 'user', 'owner', 'agent', $4, 'x', now())",
                &[&format!("{agent}:private"), &agent, &conversation, &private]).await?;
            Ok(())
        } };
        held.push((goal, hold));
    }
    let o = owner(&team.db).await;
    let access = async || -> Value {
        o.query_one(
            "SELECT jsonb_build_array(
                (SELECT jsonb_agg(to_jsonb(a) ORDER BY agent_id) FROM world.agents AS a),
                (SELECT jsonb_agg(to_jsonb(g)) FROM permissions.call_grants AS g),
                (SELECT jsonb_agg(to_jsonb(r)) FROM world.responsibilities AS r))",
            &[],
        )
        .await
        .unwrap()
        .get(0)
    };
    let (work, granted) = (team.work().await, access().await);
    team.changed(json!({"lead": "beta"})).await;
    eq! { (team.work().await, access().await), (work.clone(), granted.clone()) };

    let call = |id: &str, tool: &str, arguments: Value| json!({"type": "tool_call", "id": id, "call": id, "tool": tool, "arguments": arguments});
    let answer = json!({"type": "message", "id": "r1", "message": {"role": "assistant", "content": [{"type": "text", "text": "Both want the studio at three."}]}});
    let mut frames = vec![
        call("read", "search", json!({"query": "album at three"})),
        call("private", "search", json!({"query": "glasshouse"})),
        call("every", "work_list", json!({"every": true})),
    ];
    for (n, (goal, hold)) in held.iter().enumerate() {
        frames.push(call(
            &format!("tell-{n}"),
            "goal_tell",
            json!({"goal": goal.0}),
        ));
        frames.push(call(
            &format!("release-{n}"),
            "todo_close",
            json!({"todo": hold.0, "answer": "The film crew.", "source": "evidence"}),
        ));
        frames.push(call(
            &format!("prepare-{n}"),
            "todo_prepare",
            json!({"todo": hold.0, "line": "The film crew takes it."}),
        ));
    }
    frames.push(json!({"type": "line", "line": answer.to_string()}));
    let watched = vec![
        call("watched", "work_list", json!({"every": true})),
        call("take-over", "goal_tell", json!({"goal": held[0].0.0})),
        frames.last().unwrap().clone(),
    ];
    // The lead's turn, then one of the agent that watches progress.
    team.changed(json!({"watch_agent": "alpha"})).await;
    for (agent, frames) in [("beta", frames), ("alpha", watched)] {
        fs::write(dir.join("record.next"), Value::Array(frames).to_string()).unwrap();
        let turn = api_req(
            Method::POST,
            &team.core,
            &format!("/agents/{agent}/talk"),
            Some(TOKEN),
            Some(OWNER_ADDRESS),
        )
        .json(&json!({"parts": [{"type": "text", "text": "Can the album have the studio twice at three?"}]}))
        .send()
        .await
        .unwrap();
        let events = turn.text().await.unwrap();
        ok! { events.contains("event: done"), "{events}" };
    }

    let sent = fs::read_to_string(dir.join("record.sent")).unwrap();
    let result = |id: &str| {
        sent.lines()
            .map(|line| serde_json::from_str::<Value>(line).unwrap())
            .find(|frame| frame["type"] == "tool_result" && frame["id"] == id)
            .unwrap_or_else(|| panic!("no result of {id}: {sent}"))
            .to_string()
    };
    let read = result("read");
    ok! { read.contains("Record the album at three") && read.contains("Film the album at three"), "{read}" };
    ok! { !result("private").contains(secret), "{}", result("private") };
    ok! { result("every").contains("Only the agent that watches all goals"), "{}", result("every") };
    let watched = result("watched");
    ok! { watched.contains("Record the album at three") && watched.contains("Film the album at three"), "{watched}" };
    ok! { result("take-over").contains("You have no open or stopped goal"), "{}", result("take-over") };
    for n in 0..held.len() {
        for (tool, refusal) in [
            ("tell", "You have no open or stopped goal"),
            ("release", "no open to-do you keep has that id"),
            ("prepare", "error"),
        ] {
            let refused = result(&format!("{tool}-{n}"));
            ok! { refused.contains(refusal), "{refused}" };
        }
    }
    eq! { (team.work().await, access().await), (work, granted) };
}
