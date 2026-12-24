//! A turn's loop is all that polls the turn's own tool calls. So it must go on with them while it waits for the events
//! lock itself, which one of them can hold.

use std::pin::pin;
use std::time::Duration;

use tokio_postgres::NoTls;

use crate::common::*;

const WORDS: &str = "Only chairs that ship to Berlin.";
const SCRUBBED: &str = "Memory changed while reading; try again.";
/// Bounds the end of a turn whose plan goes on.
const WAIT: Duration = Duration::from_secs(30);
/// A stop ends a turn within this (docs/core/engine.md).
const STOPPED: Duration = Duration::from_secs(5);

/// The advisory lock each held insert waits for.
#[derive(Clone, Copy)]
enum Hold {
    /// The plan has not begun its work.
    Plan = 1,
    /// The plan saves its step, under the events lock.
    Step = 2,
    /// The engine reported the search's result, and the core stores it.
    Found = 3,
}

impl Hold {
    const ALL: [Self; 3] = [Self::Plan, Self::Step, Self::Found];

    fn insert(self) -> (&'static str, &'static str) {
        match self {
            Self::Plan => ("talk.tool_calls", "NEW.tool_name = 'plan'"),
            Self::Step => ("goals.tasks", "true"),
            Self::Found => (
                "talk.messages",
                "NEW.role = 'tool' AND NEW.tool_name = 'search'",
            ),
        }
    }
}

/// A goal whose session answers its first message with `calls`, on a core without the goal driver.
struct Scene {
    owner: tokio_postgres::Client,
    _db: Database,
    s: Store,
    goal: GoalId,
    conv: Uuid,
    m: Magpie,
    core: Core,
}

impl Scene {
    async fn start(name: &str, calls: Vec<(String, String, Value)>) -> Self {
        let (db, s) = store(name).await;
        let (goal, conv, _) = open_goal(&s, "alpha", "Order chairs", "Order them.", &[]).await;
        let (owner, connected) = tokio_postgres::connect(&db.owner_dsn(), NoTls)
            .await
            .unwrap();
        tokio::spawn(connected);
        owner
            .batch_execute(
                "CREATE FUNCTION talk.hold() RETURNS trigger LANGUAGE plpgsql AS $$
                    BEGIN PERFORM pg_advisory_xact_lock(TG_ARGV[0]::bigint); RETURN NEW; END $$",
            )
            .await
            .unwrap();
        // The core names the agent of a transaction with set_config. This one shows the name in pg_stat_activity too.
        owner
            .batch_execute(
                "CREATE SCHEMA seen;
                GRANT USAGE ON SCHEMA seen TO lina_app;
                CREATE FUNCTION seen.set_config(setting text, value text, here boolean) RETURNS text LANGUAGE sql AS $$
                    SELECT pg_catalog.set_config('application_name', value, here);
                    SELECT pg_catalog.set_config(setting, value, here) $$;
                DO $$ BEGIN EXECUTE format('ALTER ROLE lina_app IN DATABASE %I SET search_path = seen, pg_catalog, public',
                    current_database()); END $$",
            )
            .await
            .unwrap();
        for hold in Hold::ALL {
            let (key, (table, when)) = (hold as i64, hold.insert());
            owner
                .batch_execute(&format!(
                    "CREATE TRIGGER hold_{key} BEFORE INSERT ON {table}
                        FOR EACH ROW WHEN ({when}) EXECUTE FUNCTION talk.hold({key});
                    SELECT pg_advisory_lock({key});"
                ))
                .await
                .unwrap();
        }
        let m = keyed(vec![
            ("goal", Reply::Calls(calls)),
            ("goal", text("The step is planned.")),
        ]);
        let core = Core::start(&db, &m);
        Self {
            owner,
            _db: db,
            s,
            goal,
            conv,
            m,
            core,
        }
    }

    /// Sends `words` to the goal and reads the answer's stream to its end.
    async fn say(&self, words: &str) -> String {
        let url = format!("{}/goals/items/{}/talk", api(&self.core), self.goal.0);
        let body = json!({"parts": [{"type": "text", "text": words}]});
        let sent = http().post(url).header("x-lina-token", TOKEN).json(&body);
        let answer = sent.send().await.unwrap();
        let status = answer.status().as_u16();
        let stream = answer.text().await.unwrap();
        assert_eq!(status, 200, "{stream}");
        stream
    }

    async fn stop(&self) {
        let url = format!("{}/alpha/talk/stop", self.core.agents);
        let sent = http().post(url).header("x-lina-token", TOKEN).send();
        assert_eq!(sent.await.unwrap().status().as_u16(), 204);
    }

    async fn go_on(&self, hold: Hold) {
        let sql = format!("SELECT pg_advisory_unlock({})", hold as i64);
        self.owner.batch_execute(&sql).await.unwrap();
    }

    /// Waits until a session waits at `hold`.
    async fn reached(&self, hold: Hold) {
        let what = format!("nothing is held at {}", hold.insert().0);
        let sql = format!(
            "SELECT count(*) > 0 FROM pg_locks JOIN pg_database ON pg_database.oid = pg_locks.database
                WHERE datname = current_database() AND locktype = 'advisory' AND NOT granted
                    AND ((classid::bigint << 32) | objid::bigint) = {}",
            hold as i64
        );
        until(&what, async || self.holds(&sql).await).await;
    }

    async fn holds(&self, sql: &str) -> bool {
        self.owner.query_one(sql, &[]).await.unwrap().get(0)
    }

    /// Waits until the core waits for the events lock to store the message. The loop that tells of run activity waits
    /// for it too, but in no agent's name. The plan is in the agent's name, but it has the lock.
    async fn message_waits(&self) {
        let sql = "SELECT count(*) > 0 FROM pg_stat_activity
            WHERE datname = current_database() AND wait_event_type = 'Lock' AND wait_event = 'advisory'
                AND application_name = 'alpha' AND query LIKE '%public.events%'";
        let late = "the message does not wait for the plan";
        until(late, async || self.holds(sql).await).await;
    }

    /// Waits until the core waits for the events lock to scrub the search's stored result.
    async fn scrub_waits(&self) {
        let sql = "SELECT count(*) > 0 FROM pg_stat_activity
            WHERE datname = current_database() AND wait_event_type = 'Lock' AND wait_event = 'advisory'
                AND query LIKE 'UPDATE talk.messages%SET content = $2%'";
        let late = "the scrub does not wait for the plan";
        until(late, async || self.holds(sql).await).await;
    }

    /// The search has its result, something is forgotten, the plan takes the events lock, and only then does the
    /// search's stored result reach the turn's loop.
    async fn forget_before_the_result_arrives(&self) {
        self.reached(Hold::Found).await;
        self.reached(Hold::Plan).await;
        // What a forget of something every agent reads leaves for the reads under way.
        self.owner
            .batch_execute("INSERT INTO memory.shared_forget_marks DEFAULT VALUES")
            .await
            .unwrap();
        self.go_on(Hold::Plan).await;
        self.reached(Hold::Step).await;
        self.go_on(Hold::Found).await;
        self.scrub_waits().await;
    }

    async fn turns(&self) -> Vec<String> {
        let sql = "SELECT state FROM talk.turns WHERE conversation_id = $1 ORDER BY seq";
        scol1(&self.s, "alpha", sql, &[&self.conv]).await
    }

    /// How many rows keep the message sent while the plan was saved.
    async fn kept(&self) -> i64 {
        let sql = "SELECT count(*) FROM talk.messages WHERE speaker = 'owner' AND strpos(content, $1) > 0";
        sq1(&self.s, "alpha", sql, &[&WORDS]).await
    }

    async fn found(&self) -> Vec<String> {
        let sql =
            "SELECT content FROM talk.messages WHERE role = 'tool' AND tool_call_id = 'search'";
        scol1(&self.s, "alpha", sql, &[]).await
    }

    /// What the record of the plan says of its end and of whether it acted.
    async fn plan_record(&self) -> Vec<String> {
        let sql = "SELECT state || ', ' || dispatch FROM talk.tool_calls WHERE call_id = 'plan'";
        scol1(&self.s, "alpha", sql, &[]).await
    }

    async fn steps(&self) -> i64 {
        let sql = "SELECT count(*) FROM goals.tasks WHERE goal_id = $1";
        q1(&self.s, sql, &[&self.goal.0]).await
    }
}

fn plan() -> (String, String, Value) {
    let step = json!({"title": "Order the chairs", "purpose": "Order the chairs", "done_when": "RESULT.md names notes.md",
        "proof": [{"kind": "file", "what": "notes.md"}], "kind": "other", "brief": "Order the chairs, and upload notes.md."});
    ("plan".into(), "plan".into(), json!({"add": [step]}))
}

fn search() -> (String, String, Value) {
    let query = json!({"query": "chairs"});
    ("search".into(), "search".into(), query)
}

/// The message was taken into the running turn, and its sender was told so once.
fn assert_steered(stream: &str) {
    assert_eq!(stream.matches("event: talk.started").count(), 1, "{stream}");
    assert!(stream.contains("steered"), "{stream}");
    assert!(!stream.contains("event: run.cancelled"), "{stream}");
}

#[tokio::test]
async fn a_message_sent_while_a_plan_of_the_turn_is_saved_is_delivered_once_and_the_turn_ends() {
    let t = Scene::start("turn_waits_message", vec![plan()]).await;
    t.go_on(Hold::Plan).await;
    let mut turn = pin!(t.say("Go on."));
    let mut message = pin!(t.say(WORDS));
    tokio::select! {
        _ = &mut turn => panic!("the turn ends while its plan is held"),
        () = t.reached(Hold::Step) => {}
    }
    tokio::select! {
        _ = &mut turn => panic!("the turn ends while its plan is held"),
        _ = &mut message => panic!("the message is taken while the plan holds the lock"),
        () = t.message_waits() => {}
    }
    t.go_on(Hold::Step).await;
    let (turn, message) = tokio::time::timeout(WAIT, async { tokio::join!(turn, message) })
        .await
        .expect("the turn ends once its plan goes on");

    assert!(turn.contains("event: run.completed"), "{turn}");
    assert_steered(&message);
    assert_eq!((t.kept().await, t.steps().await), (1, 1));
    assert_eq!(t.turns().await, ["complete"]);
    let asked = asked(&t.m, "goal");
    assert_eq!(asked.len(), 2);
    assert_eq!(joined(&asked[1]).matches(WORDS).count(), 1);
}

#[tokio::test]
async fn a_stop_ends_a_turn_whose_message_waits_for_the_turns_own_plan() {
    let t = Scene::start("turn_waits_message_stop", vec![plan()]).await;
    t.go_on(Hold::Plan).await;
    let mut turn = pin!(t.say("Go on."));
    let mut message = pin!(t.say(WORDS));
    tokio::select! {
        _ = &mut turn => panic!("the turn ends while its plan is held"),
        () = t.reached(Hold::Step) => {}
    }
    tokio::select! {
        _ = &mut turn => panic!("the turn ends while its plan is held"),
        _ = &mut message => panic!("the message is taken while the plan holds the lock"),
        () = t.message_waits() => {}
    }
    t.stop().await;
    let (turn, message) = tokio::time::timeout(STOPPED, async { tokio::join!(turn, message) })
        .await
        .expect("the stop ends the turn within its bound");

    // The plan never went on, so the turn ended without it. The message was taken before the stop.
    assert!(turn.contains("event: run.cancelled"), "{turn}");
    assert_steered(&message);
    assert_eq!((t.kept().await, t.steps().await), (1, 0));
    assert_eq!(asked(&t.m, "goal").len(), 1);
    // A call that began its work may have acted, so its record says neither that it ran nor that it did not.
    assert_eq!(t.plan_record().await, ["unknown, unknown"]);

    // No later turn takes it again.
    talk_item(&t.core, t.goal.0, "What now?").await;
    assert_eq!(t.kept().await, 1);
    assert_eq!(t.turns().await, ["interrupted", "complete"]);
}

#[tokio::test]
async fn a_result_scrubbed_after_a_forget_does_not_block_the_turn_that_saves_a_plan() {
    let t = Scene::start("turn_waits_scrub", vec![search(), plan()]).await;
    let mut turn = pin!(t.say("Go on."));
    tokio::select! {
        _ = &mut turn => panic!("the turn ends while its plan is held"),
        () = t.forget_before_the_result_arrives() => {}
    }
    t.go_on(Hold::Step).await;
    let turn = tokio::time::timeout(WAIT, turn)
        .await
        .expect("the turn ends once its plan goes on");

    assert!(turn.contains("event: run.completed"), "{turn}");
    assert_eq!(t.found().await, [SCRUBBED]);
    assert_eq!(t.steps().await, 1);
    let last = asked(&t.m, "goal").pop().unwrap();
    assert_eq!(tool_result_text(&last, "search"), SCRUBBED);
}

#[tokio::test]
async fn a_stop_ends_a_turn_whose_scrub_waits_for_the_turns_own_plan() {
    let t = Scene::start("turn_waits_scrub_stop", vec![search(), plan()]).await;
    let mut turn = pin!(t.say("Go on."));
    tokio::select! {
        _ = &mut turn => panic!("the turn ends while its plan is held"),
        () = t.forget_before_the_result_arrives() => {}
    }
    t.stop().await;
    let turn = tokio::time::timeout(STOPPED, turn)
        .await
        .expect("the stop ends the turn within its bound");

    // The plan never went on, and what the search read before the forget is gone all the same.
    assert!(turn.contains("event: run.cancelled"), "{turn}");
    assert_eq!(t.found().await, [SCRUBBED]);
    assert_eq!(t.steps().await, 0);
    assert_eq!(asked(&t.m, "goal").len(), 1);
}
