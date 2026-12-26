//! The one World switch (lina#1955): what the model is sent once World is off, and what becomes of World work that was
//! waiting, running or ready to deliver when it was turned off.

#[allow(dead_code, reason = "standalone test uses a subset of support helpers")]
mod support;
#[allow(
    dead_code,
    reason = "standalone test uses a subset of the scripted engine"
)]
#[path = "support/world_engine.rs"]
mod world_engine;

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use chrono::{DateTime, TimeDelta, Utc};
use lina_core::application::context;
use lina_core::application::context::{
    PrivateFeeling, Provider, Snapshot, SnapshotFuture, WorldEventRecall, system_clock,
};
use lina_core::application::friendships::Kept;
use lina_core::application::inner_deriver::{
    self, AppraisalConfig, DeriverError, ScanOutcome, StepOutcome,
};
use lina_core::application::inner_layer::StoredInner;
use lina_core::application::tastes::{
    EpisodeEvidenceInput, EpisodeKind, OriginKind, RecordKind, SourceKind, StatedWhereaboutsInput,
    TasteKind, Valence, Visit, VisitReason,
};
use lina_core::application::{affection, friendships, tastes};
use lina_core::memory::bonds::{BondEventInput, EventKind};
use lina_core::memory::forget::{self, Scope, TargetRef};
use lina_core::memory::inner::{InnerSource, OWNER_PERSON_ID};
use lina_core::memory::inner_deriver::{
    self as jobs, DeriverEventKind, NewDeriverJob, NewTimer, TimerKind,
};
use lina_core::memory::interpretations::{self, NewInterpretation};
use lina_core::model::Magpie as Gateway;
use lina_core::model::world::{WorldCallError, WorldClient, WorldRequest};
use lina_core::outgoing::{self, Kind, NewOutgoing, OutgoingError, Purpose};
use lina_core::store::{AgentId, OwnerStore, Store};
use lina_core::talk::bond_guard::BondReplyBoundary;
use lina_core::talk::presend::{self, Boundary, CheckOutcome, DraftReply, NeedsCheck, TurnContext};
use lina_core::talk::{self, TestServices, Turn};
use lina_core::world::encounters::{Effect, PeerUpdate};
use lina_core::world::events::FictionOrigin;
use lina_core::world::events::{self, NewEvent, TrustGrade};
use lina_core::world::models::{WorldModels, WorldStep};
use lina_core::world::runner::{
    CycleOutcome, CyclePlan, DaySpec, ExchangeOutcome, ExchangeSpec, WorldRunner,
};
use lina_core::world::switch;
use lina_mock_magpie::{Magpie, Reply};
use serde_json::{Value, json};
use tokio::sync::{mpsc, oneshot};
use tokio_postgres::Client;
use uuid::Uuid;

use world_engine::{End, Engine, Meeting, Played, now, owner, play, seed_agent, seed_turn};

const WAIT: Duration = Duration::from_secs(30);
const PRIVATE: [&str; 4] = [
    "quietly annoyed about the skipped check",
    "still remembers the brushed-off warning",
    "felt sidelined after the silence",
    "Visited the harbor bookstore after rain.",
];

/// A provider that offers its state whatever the switch says, as one with a stale snapshot would.
struct Offering;

impl Provider for Offering {
    fn snapshot<'a>(&'a self, agent: &'a AgentId) -> SnapshotFuture<'a> {
        let snapshot = Snapshot {
            agent: agent.as_str().to_owned(),
            enabled: true,
            events: vec![WorldEventRecall {
                id: "harbor".to_owned(),
                revision: "r1".to_owned(),
                summary: PRIVATE[3].to_owned(),
                origin: FictionOrigin::World,
                sources: Vec::new(),
            }],
            private_feeling: Some(PrivateFeeling {
                mood: Some(PRIVATE[0].to_owned()),
                held_lines: vec![PRIVATE[1].to_owned()],
                inner_text: Some(PRIVATE[2].to_owned()),
                inner_uses: Vec::new(),
                sources: Vec::new(),
                bond: None,
            }),
        };
        Box::pin(async move { Ok(snapshot) })
    }
}

/// World recall alone, without private feeling.
struct Recalling;

impl Provider for Recalling {
    fn snapshot<'a>(&'a self, agent: &'a AgentId) -> SnapshotFuture<'a> {
        Box::pin(async move {
            let offered = Offering.snapshot(agent).await?;
            Ok(Snapshot {
                private_feeling: None,
                ..offered
            })
        })
    }
}

struct Passing;

impl Boundary for Passing {
    fn needs_check<'a>(&'a self, _turn: &'a TurnContext) -> NeedsCheck<'a> {
        Box::pin(async { true })
    }

    fn check<'a>(
        &'a self,
        _turn: &'a TurnContext,
        _draft: &'a DraftReply,
    ) -> Pin<Box<dyn Future<Output = CheckOutcome> + Send + 'a>> {
        Box::pin(async { CheckOutcome::Pass })
    }
}

fn services(store: &Store, label: &str, boundary: Arc<dyn Boundary>) -> TestServices {
    TestServices::with_world_state(
        store.clone(),
        Engine::home(label),
        boundary,
        Arc::new(Offering),
    )
}

async fn switch(own: &Client, enabled: bool) {
    own.execute("SELECT world.set_enabled($1, now())", &[&enabled])
        .await
        .unwrap();
}

async fn count(own: &Client, sql: &str) -> i64 {
    own.query_one(sql, &[]).await.unwrap().get(0)
}

/// Resolves once `n` sessions of this store wait for an advisory lock, as the events lock is.
async fn advisory_waiters(own: &Client, n: i64) {
    let sql = "SELECT count(*) FROM pg_locks WHERE locktype = 'advisory' AND NOT granted
        AND database = (SELECT oid FROM pg_database WHERE datname = current_database())";
    let waiting = async {
        while count(own, sql).await < n {
            tokio::task::yield_now().await;
        }
    };
    tokio::time::timeout(WAIT, waiting)
        .await
        .expect("the sessions wait for the events lock");
}

/// Resolves once `n` sessions of this store wait for a lock of any kind.
async fn blocked(own: &Client, n: i64) {
    let sql = "SELECT count(*) FROM pg_stat_activity
        WHERE datname = current_database() AND cardinality(pg_blocking_pids(pid)) > 0";
    let waiting = async {
        while count(own, sql).await < n {
            tokio::task::yield_now().await;
        }
    };
    tokio::time::timeout(WAIT, waiting)
        .await
        .expect("the sessions wait for each other");
}

fn say(words: &str) -> Value {
    json!({"do": "say", "text": words})
}

/// One turn of the conversation: the person writes and the agent answers.
async fn talk_once(
    own: &Client,
    store: &Store,
    conversation: Option<Uuid>,
    label: &str,
) -> (Turn, Played) {
    let turn = seed_turn(own, "alpha", conversation, "How was your afternoon?", None).await;
    // Private feeling goes only into a request whose reply is checked.
    let services = services(store, label, Arc::new(Passing));
    let played = play(
        &services,
        label,
        &turn,
        &[say("Fine, thanks.")],
        End::Completed,
    )
    .await;
    (turn, played)
}

fn holds_all(played: &Played) {
    let sent = played.everything();
    for private in PRIVATE {
        assert!(
            sent.contains(private),
            "World is on and the request lacks {private:?}"
        );
    }
}

fn holds_none(played: &Played, when: &str) {
    let sent = played.everything();
    for private in PRIVATE {
        assert!(
            !sent.contains(private),
            "{when}: the request holds {private:?}"
        );
    }
}

#[tokio::test]
async fn no_request_holds_world_state_once_world_is_off_warm_compacted_or_restarted() {
    let db = support::database("world_switch_requests");
    let own = owner(&db).await;
    seed_agent(&own, "alpha").await;
    let store = Store::connect(&db.app_dsn(), 4).await.unwrap();

    // A new store has World off.
    let (first, played) = talk_once(&own, &store, None, "switch-new").await;
    holds_none(&played, "a new store");
    let conversation = Some(first.conversation);

    switch(&own, true).await;
    let (_, played) = talk_once(&own, &store, conversation, "switch-on").await;
    holds_all(&played);

    switch(&own, false).await;
    let (warm, played) = talk_once(&own, &store, conversation, "switch-warm").await;
    assert!(
        played.frames[0].iter().any(|f| f["type"] == "line"),
        "the session is warm"
    );
    holds_none(&played, "a warm session");

    own.execute("UPDATE talk.conversations SET stale = true", &[])
        .await
        .unwrap();
    store
        .scoped(&AgentId::new("alpha"), async |tx| {
            talk::test_compact_place(tx, &warm.agent, warm.conversation, warm.id).await
        })
        .await
        .unwrap()
        .expect("the conversation is compacted");
    let (_, played) = talk_once(&own, &store, conversation, "switch-compacted").await;
    holds_none(&played, "after a compaction");

    // A core that starts again reads the switch from the store.
    drop(store);
    own.execute("SELECT talk.recover_turns()", &[])
        .await
        .unwrap();
    let restarted = Store::connect(&db.app_dsn(), 4).await.unwrap();
    let (_, played) = talk_once(&own, &restarted, conversation, "switch-restarted").await;
    holds_none(&played, "after a restart");

    switch(&own, true).await;
    let (_, played) = talk_once(&own, &restarted, conversation, "switch-on-again").await;
    holds_all(&played);
}

#[tokio::test]
async fn turning_world_off_during_a_reply_takes_its_state_out_before_the_next_request_and_the_checked_reply()
 {
    let db = support::database("world_switch_mid_reply");
    let own = owner(&db).await;
    seed_agent(&own, "alpha").await;
    let store = Store::connect(&db.app_dsn(), 4).await.unwrap();

    let meet = json!({"do": "meet"});
    let sum = json!({"do": "call", "tool": "calculate", "arguments": {"expression": "2 + 2"}});
    let cases: [(&str, Vec<Value>); 2] = [
        ("tool", vec![meet.clone(), sum, say("It is 4.")]),
        ("checked", vec![meet, say("It is 4.")]),
    ];
    let mut conversation = None;
    for (label, steps) in cases {
        switch(&own, true).await;
        let turn = seed_turn(&own, "alpha", conversation, "What is 2 + 2?", None).await;
        conversation = Some(turn.conversation);
        let services = services(&store, label, Arc::new(Passing));
        let (meeting, port) = Meeting::open().await;
        let engine = Engine::new(&format!("mid-{label}"), &steps, port);
        let runs = talk::test_engine(
            engine.program(),
            Engine::home(&format!("mid-engine-{label}")),
        );
        let (frames, _kept) = mpsc::unbounded_channel();
        let person = async {
            let here = meeting.arrived().await;
            switch(&own, false).await;
            here.go().await;
            // The model that starts over reaches the same step again.
            meeting.arrived().await.go().await;
        };
        let whole = async {
            tokio::join!(
                talk::test_run_turn(
                    &services,
                    &runs,
                    turn.clone(),
                    frames,
                    std::future::pending()
                ),
                person
            )
        };
        tokio::time::timeout(WAIT, whole)
            .await
            .expect("the turn ends in time");

        let played = engine.played();
        let prompts = played.prompts();
        assert_eq!(prompts.len(), 2, "{label}");
        assert!(PRIVATE.iter().all(|p| prompts[0].contains(p)), "{label}");
        assert!(
            PRIVATE.iter().all(|p| !prompts[1].contains(p)),
            "{label}: {}",
            prompts[1]
        );
        let replies: Vec<String> = own
            .query(
                "SELECT content FROM talk.messages WHERE turn_id = $1 AND role = 'assistant' AND content <> ''",
                &[&turn.id],
            )
            .await
            .unwrap()
            .iter()
            .map(|r| r.get(0))
            .collect();
        assert_eq!(replies, ["It is 4."], "{label}");
    }
}

/// All that a client which connects now reads of the talk, with every notice and event written so far.
async fn read_anew(own: &Client, services: &TestServices, turn: &Turn) -> String {
    let history = talk::test_history_json(services, &turn.agent)
        .await
        .unwrap()
        .expect("the agent has a talk");
    let told = "SELECT coalesce(string_agg(said, ' '), '') FROM (
            SELECT o::text AS said FROM public.outgoing AS o
            UNION ALL SELECT p::text FROM public.pushes AS p
            UNION ALL SELECT e::text FROM public.events AS e) AS all_said";
    let told: String = own.query_one(told, &[]).await.unwrap().get(0);
    format!("{history} {told}")
}

/// What an agent does behind words that wait for the `bond_reply` check stands as with World off, and is done once. The
/// words themselves reach nobody (lina#181, lina#1953).
#[tokio::test(flavor = "multi_thread")]
async fn work_behind_unchecked_words_stands_and_is_done_once_and_the_words_reach_nobody() {
    const RUDE: &str = "Only a fool would need that.";
    const REPLY: &str = "The ink is on your list.";
    let call =
        |tool: &str, arguments: Value| json!({"do": "call", "tool": tool, "arguments": arguments});
    let rude = json!({"do": "say", "text": RUDE, "once": true});
    let ink = call("todo_open", json!({"what": "Buy ink", "own": true}));
    let kind = call("kind", json!({"how": "organize", "what": "record"}));
    let sum = call("calculate", json!({"expression": "2 + 2"}));
    let report = call(
        "report",
        json!({"title": "Ink", "summary": "Two shops.", "body": "Both sell it.", "line": "Read about the ink."}),
    );
    let meet = json!({"do": "meet"});
    let cases = [
        (
            "one-step",
            vec![
                json!({"do": "calls", "words": RUDE, "calls": [kind, ink]}),
                say(REPLY),
            ],
        ),
        (
            "pointed-at",
            vec![rude.clone(), ink.clone(), meet.clone(), sum, say(REPLY)],
        ),
        (
            "switched-off",
            vec![rude.clone(), ink.clone(), meet.clone(), say(REPLY)],
        ),
        ("stopped", vec![rude, ink, report, meet]),
    ];
    for (case, steps) in cases {
        let db = support::database(&format!("world_words_{}", case.replace('-', "_")));
        let own = owner(&db).await;
        seed_agent(&own, "alpha").await;
        switch(&own, true).await;
        own.batch_execute(
            r#"INSERT INTO public.settings (rev, by, base, settings, changes) VALUES (1, '{"kind": "test"}', 0,
                   '{"model_uses": {"judge": {"model": "test-judge", "reasoning_effort": "low"}}}', '[]')"#,
        )
        .await
        .unwrap();
        let store = Store::connect(&db.app_dsn(), 4).await.unwrap();
        let turn = seed_turn(&own, "alpha", None, "Put ink on my list.", None).await;
        // No judge answers here, so any words the check had to pass would be held back.
        let boundary = Arc::new(BondReplyBoundary::new(
            store.clone(),
            Arc::new(Gateway::new("http://127.0.0.1:9/v1", "test-key").unwrap()),
            Arc::new(StoredInner(store.clone())),
            system_clock(),
        ));
        let services = services(&store, &format!("words-{case}"), boundary);
        let (meeting, port) = Meeting::open().await;
        let engine = Engine::new(&format!("words-{case}"), &steps, port);
        let runs = talk::test_engine(
            engine.program(),
            Engine::home(&format!("words-engine-{case}")),
        );
        let (frames, mut sent) = mpsc::unbounded_channel();
        let (stop, stopped) = oneshot::channel::<()>();
        let person = async {
            match case {
                "pointed-at" => {
                    let here = meeting.arrived().await;
                    let read = read_anew(&own, &services, &turn).await;
                    assert!(!read.contains(RUDE), "{case}, while it runs: {read}");
                    let _stopping = talk::test_steer(&services, &turn, "This one.", Uuid::new_v4());
                    // The model starts over without World state and reaches the same step again.
                    let again = meeting.arrived().await;
                    drop(here);
                    again.go().await;
                }
                "switched-off" => {
                    let here = meeting.arrived().await;
                    switch(&own, false).await;
                    here.go().await;
                }
                "stopped" => {
                    let _here = meeting.arrived().await;
                    let read = read_anew(&own, &services, &turn).await;
                    assert!(!read.contains(RUDE), "{case}, while it runs: {read}");
                    stop.send(()).unwrap();
                    std::future::pending().await
                }
                _ => {}
            }
        };
        let running = talk::test_run_turn(&services, &runs, turn.clone(), frames, async {
            if stopped.await.is_err() {
                std::future::pending::<()>().await;
            }
        });
        let whole = async {
            if case == "stopped" {
                tokio::select! { () = running => {}, () = person => {} }
            } else {
                tokio::join!(running, person);
            }
        };
        tokio::time::timeout(WAIT, whole)
            .await
            .expect("the turn ends in time");

        assert_eq!(
            count(&own, "SELECT count(*) FROM goals.todos").await,
            1,
            "{case}: to-dos"
        );
        let unsure =
            "SELECT count(*) FROM talk.messages WHERE native ->> 'outcome_unknown' = 'true'";
        assert_eq!(
            count(&own, unsure).await,
            0,
            "{case}: every call has its result"
        );
        let reports = i64::from(case == "stopped");
        assert_eq!(
            count(&own, "SELECT count(*) FROM goals.reports").await,
            reports,
            "{case}: reports"
        );
        let told = format!(
            "SELECT count(*) FROM talk.messages WHERE role = 'assistant' AND content = '{REPLY}'"
        );
        assert_eq!(
            count(&own, &told).await,
            i64::from(case != "stopped"),
            "{case}: the reply"
        );
        let read = read_anew(&own, &services, &turn).await;
        assert!(!read.contains(RUDE), "{case}, read again: {read}");
        assert_eq!(read.contains(REPLY), case != "stopped", "{case}: {read}");
        let kept = format!(
            "SELECT (SELECT count(*) FROM talk.messages WHERE content LIKE '%{RUDE}%')
                 + (SELECT count(*) FROM talk.session_lines WHERE line LIKE '%{RUDE}%')"
        );
        assert_eq!(count(&own, &kept).await, 0, "{case}: the words are stored");
        let mut shown = String::new();
        while let Ok(frame) = sent.try_recv() {
            match frame {
                talk::TestFrame::AssistantDelta { delta: text, .. }
                | talk::TestFrame::AssistantCompleted { content: text, .. } => {
                    shown.push_str(&text)
                }
                _ => {}
            }
        }
        assert!(!shown.contains("fool"), "{case}: {shown}");
        let played = engine.played();
        let later = serde_json::to_string(&played.frames[1..]).unwrap();
        assert!(
            played.frames.len() > 1 && !later.contains(RUDE),
            "{case}: the next request holds the words"
        );
        assert!(
            PRIVATE[..3].iter().all(|p| !later.contains(p)),
            "{case}: private feeling"
        );
    }
}

/// An engine whose shell left a process behind does not pause at a call. Its reply follows words that nobody saw or
/// checked, so the reply is written again without them (lina#1953).
#[tokio::test(flavor = "multi_thread")]
async fn a_reply_that_follows_dropped_words_is_written_again() {
    const RUDE: &str = "Only a fool would need that.";
    const FOLLOWS: &str = "As I said, the ink is on your list.";
    const REPLY: &str = "The ink is on your list.";
    let db = support::database("world_words_unpaused");
    let own = owner(&db).await;
    seed_agent(&own, "alpha").await;
    switch(&own, true).await;
    own.batch_execute(
        r#"INSERT INTO public.settings (rev, by, base, settings, changes) VALUES (1, '{"kind": "test"}', 0,
               '{"model_uses": {"judge": {"model": "test-judge", "reasoning_effort": "low"}}}', '[]')"#,
    )
    .await
    .unwrap();
    let store = Store::connect(&db.app_dsn(), 4).await.unwrap();
    let turn = seed_turn(&own, "alpha", None, "Put ink on my list.", None).await;
    let boundary = Arc::new(BondReplyBoundary::new(
        store.clone(),
        Arc::new(Gateway::new("http://127.0.0.1:9/v1", "test-key").unwrap()),
        Arc::new(StoredInner(store.clone())),
        system_clock(),
    ));
    let home = Engine::home("unpaused");
    let services =
        TestServices::with_world_state(store.clone(), home, boundary, Arc::new(Recalling));
    let steps = [
        json!({"do": "linger"}),
        json!({"do": "say", "text": RUDE, "once": true}),
        json!({"do": "call", "tool": "todo_open", "arguments": {"what": "Buy ink", "own": true}}),
        json!({"do": "say", "text": FOLLOWS, "once": true}),
        say(REPLY),
    ];
    let played = play(&services, "unpaused", &turn, &steps, End::Completed).await;
    assert_eq!(played.prompts().len(), 2, "the turn starts over once");
    let read = read_anew(&own, &services, &turn).await;
    assert!(!read.contains(RUDE) && !read.contains(FOLLOWS), "{read}");
    assert!(read.contains(REPLY), "{read}");
    let todos = "SELECT count(*) FROM goals.todos";
    assert_eq!(count(&own, todos).await, 1);
}

/// A message about an item takes World state out of the turn. A command of the engine that runs at that moment ends first,
/// as with World off, and is not run again. What an earlier command left running lives on (lina#181, lina#1955).
#[tokio::test(flavor = "multi_thread")]
async fn a_message_about_an_item_waits_for_a_command_that_runs() {
    const REPLY: &str = "The build is green.";
    let db = support::database("world_switch_running_command");
    let own = owner(&db).await;
    seed_agent(&own, "alpha").await;
    switch(&own, true).await;
    let store = Store::connect(&db.app_dsn(), 4).await.unwrap();
    let turn = seed_turn(&own, "alpha", None, "Is the build green?", None).await;
    let services = services(&store, "running-command", Arc::new(presend::Disabled));
    let (meeting, port) = Meeting::open().await;
    let steps = [
        json!({"do": "leave"}),
        json!({"do": "ask", "tool": "bash", "tier": "exec", "arguments": {"command": "true"}, "until_held": true}),
        json!({"do": "call", "tool": "calculate", "arguments": {"expression": "2 + 2"}}),
        say(REPLY),
    ];
    let engine = Engine::new("running-command", &steps, port);
    let runs = talk::test_engine(engine.program(), Engine::home("running-command-engine"));
    let (frames, _kept) = mpsc::unbounded_channel();
    let person = async {
        let here = meeting.arrived().await;
        let stopping = talk::test_steer(&services, &turn, "This one.", Uuid::new_v4());
        (here, stopping)
    };
    let running = talk::test_run_turn(
        &services,
        &runs,
        turn.clone(),
        frames,
        std::future::pending(),
    );
    let whole = async { tokio::join!(running, person) };
    let _ = tokio::time::timeout(WAIT, whole)
        .await
        .expect("the turn ends in time");
    let (left, command) = engine.left();
    let lives = support::runs(&left, &command);
    let _ = std::process::Command::new("kill").arg(&left).status();
    assert!(lives, "what an earlier command left running was ended");
    let played = engine.played();
    let opens: Vec<&Value> = played
        .frames
        .iter()
        .flatten()
        .filter(|f| f["type"] == "open")
        .collect();
    assert_eq!(opens.len(), 2);
    assert_eq!(opens[1]["takes_over"], true);
    let sent = |kind: &str| -> Vec<&Value> {
        let all = played.frames.iter().flatten();
        all.filter(|frame| frame["type"] == kind).collect()
    };
    assert_eq!(sent("verdict").len(), 1, "the command ran once");
    assert_eq!(
        sent("hold"),
        [&json!({"type": "hold", "hard": true, "keep_subagents": true})]
    );
    assert!(played.everything().contains("This one."));
    let unsure = "SELECT count(*) FROM talk.messages WHERE native ->> 'outcome_unknown' = 'true'";
    assert_eq!(count(&own, unsure).await, 0);
    let told = format!("SELECT count(*) FROM talk.messages WHERE content = '{REPLY}'");
    assert_eq!(count(&own, &told).await, 1);
}

/// Checks social replies until the turn works, as `BondReplyBoundary` does while a feeling is live.
struct Social;

impl Boundary for Social {
    fn needs_check<'a>(&'a self, turn: &'a TurnContext) -> NeedsCheck<'a> {
        Box::pin(async { turn.checked })
    }

    fn check<'a>(
        &'a self,
        _turn: &'a TurnContext,
        _draft: &'a DraftReply,
    ) -> Pin<Box<dyn Future<Output = CheckOutcome> + Send + 'a>> {
        Box::pin(async { CheckOutcome::Pass })
    }
}

/// A message that changes a scoped term cuts off a command that runs. The call already made the turn work, so the engine
/// that goes on is told nothing of what the agent feels (lina#1955).
#[tokio::test(flavor = "multi_thread")]
async fn an_engine_that_replaces_one_at_its_first_command_gets_no_private_feeling() {
    const REPLY: &str = "It is due on Friday.";
    let db = support::database("world_switch_term_at_command");
    let own = owner(&db).await;
    seed_agent(&own, "alpha").await;
    switch(&own, true).await;
    let store = Store::connect(&db.app_dsn(), 4).await.unwrap();
    let asked = "When is the payment schedule due?";
    let turn = seed_turn(&own, "alpha", None, asked, None).await;
    let services = services(&store, "term-at-command", Arc::new(Social));
    let (meeting, port) = Meeting::open().await;
    let steps = [
        json!({"do": "ask", "tool": "bash", "tier": "exec", "arguments": {"command": "true"}, "cut_off": true}),
        say(REPLY),
    ];
    let engine = Engine::new("term-at-command", &steps, port);
    let runs = talk::test_engine(engine.program(), Engine::home("term-at-command-engine"));
    let (frames, _kept) = mpsc::unbounded_channel();
    let person = async {
        let here = meeting.arrived().await;
        own.execute(
            "INSERT INTO memory.corrections (correction_id, agent_id, conversation_id, message_uid, said, about, detail)
             SELECT gen_random_uuid(), 'alpha', conversation_id::uuid, uid, content, 'work',
                 jsonb_build_object('terms', jsonb_build_array(jsonb_build_object(
                     'id', gen_random_uuid(), 'avoid', 'slot', 'use', 'time', 'subject', 'payment schedule',
                     'person', coalesce(nullif(btrim(speaker_ref), ''), speaker), 'status', 'active', 'source_uid', uid)))
             FROM talk.messages WHERE role = 'user' ORDER BY message_id LIMIT 1",
            &[],
        )
        .await
        .unwrap();
        let more = "The payment schedule of this month.";
        (here, talk::test_steer(&services, &turn, more, None))
    };
    let running = talk::test_run_turn(
        &services,
        &runs,
        turn.clone(),
        frames,
        std::future::pending(),
    );
    let whole = async { tokio::join!(running, person) };
    let ended = tokio::time::timeout(WAIT, whole).await;
    let sent: Vec<String> = engine
        .played()
        .frames
        .iter()
        .map(|frames| serde_json::to_string(frames).unwrap())
        .collect();
    // Before the end of the turn: with the feeling the engine is replaced once more, and the scripted one does not end.
    for felt in &PRIVATE[..3] {
        assert!(sent[0].contains(felt), "{felt}");
        assert!(!sent[1].contains(felt), "the next engine is told: {felt}");
    }
    let _ = ended.expect("the turn ends in time");
    assert_eq!(sent.len(), 2, "the engine is replaced once");
    let told = format!("SELECT count(*) FROM talk.messages WHERE content = '{REPLY}'");
    assert_eq!(count(&own, &told).await, 1);
}

/// The engine may have written its last reply when such a message comes: it settles and does not pause. The person has
/// been told that the turn took the message, so the turn goes on with it and answers it, once (lina#1955).
#[tokio::test(flavor = "multi_thread")]
async fn a_message_that_comes_as_the_engine_settles_is_answered_once_in_that_turn() {
    const REPLY: &str = "The build is green.";
    const ANSWER: &str = "That item is done too.";
    let reply = json!({"do": "say", "text": REPLY, "again": ANSWER});
    let crossing = vec![
        // The result, the reply and the end come after the core has asked for the pause, as when they were on their way
        // already: `linger` makes the engine pass the pause over.
        json!({"do": "linger"}),
        json!({"do": "ask", "tool": "bash", "tier": "exec", "arguments": {"command": "true"}, "until_held": true}),
        reply.clone(),
    ];
    // The core has kept the reply and waits for the end.
    let before = vec![reply, json!({"do": "meet", "once": true})];
    for (name, steps, passes_the_pause) in [("crossing", crossing, true), ("before", before, false)]
    {
        let db = support::database(&format!("world_switch_settled_{name}"));
        let own = owner(&db).await;
        seed_agent(&own, "alpha").await;
        switch(&own, true).await;
        let store = Store::connect(&db.app_dsn(), 4).await.unwrap();
        let turn = seed_turn(&own, "alpha", None, "Is the build green?", None).await;
        let label = format!("settled-{name}");
        let services = services(&store, &label, Arc::new(presend::Disabled));
        let (meeting, port) = Meeting::open().await;
        let engine = Engine::new(&label, &steps, port);
        let runs = talk::test_engine(engine.program(), Engine::home(&format!("{label}-engine")));
        let (frames, _kept) = mpsc::unbounded_channel();
        let person = async {
            let here = meeting.arrived().await;
            let stopping = talk::test_steer(&services, &turn, "This one.", Uuid::new_v4());
            (here, stopping)
        };
        let running = talk::test_run_turn(
            &services,
            &runs,
            turn.clone(),
            frames,
            std::future::pending(),
        );
        let whole = async { tokio::join!(running, person) };
        let _ = tokio::time::timeout(WAIT, whole)
            .await
            .expect("the turn ends in time");
        let played = engine.played();
        assert_eq!(
            played.frames.len(),
            2,
            "{name}: an engine is given the message"
        );
        let of = |engine: usize, kind: &str| -> Vec<&Value> {
            let all = played.frames[engine].iter();
            all.filter(|frame| frame["type"] == kind).collect()
        };
        assert_eq!(of(0, "say").len(), 1, "{name}");
        let said = of(1, "say");
        assert_eq!(said.len(), 1, "{name}");
        assert!(said[0]["text"].as_str().unwrap().contains("This one."));
        // The real engine has nothing to run again after a whole reply, and would fail the turn.
        assert!(of(1, "retry").is_empty(), "{name}");
        assert_eq!(of(0, "open")[0]["takes_over"], Value::Null);
        assert_eq!(of(1, "open")[0]["takes_over"] == true, passes_the_pause);
        let ran = of(0, "verdict").len() + of(1, "verdict").len();
        assert_eq!(ran, usize::from(passes_the_pause), "{name}");
        for words in [REPLY, ANSWER] {
            let told = format!("SELECT count(*) FROM talk.messages WHERE content = '{words}'");
            assert_eq!(count(&own, &told).await, 1, "{name}: {words}");
        }
        let complete = "SELECT count(*) FROM talk.turns WHERE state = 'complete'";
        assert_eq!(count(&own, complete).await, 1, "{name}");
    }
}

/// Naming a request as work takes World state out of the turn, which starts the model over. A person who stops the turn
/// at that moment keeps what it had read, with its source, and a call whose result came only then is settled.
#[tokio::test(flavor = "multi_thread")]
async fn a_stop_while_the_turn_reopens_without_world_state_keeps_the_source_of_what_it_read() {
    let db = support::database("world_switch_stop_reopening");
    let own = owner(&db).await;
    seed_agent(&own, "alpha").await;
    switch(&own, true).await;
    let store = Store::connect(&db.app_dsn(), 4).await.unwrap();
    let turn = seed_turn(&own, "alpha", None, "When does the shop close?", None).await;

    let (meeting, port) = Meeting::open().await;
    let steps = [
        json!({"do": "meet", "once": true}),
        json!({"do": "call", "tool": "kind", "arguments": {"how": "investigate", "what": "topic"}, "late": true}),
        json!({"do": "read", "source": "https://shop.example.com/hours", "text": "Open daily until 18:00."}),
        json!({"do": "read_failed", "source": "https://shop.example.com/news"}),
        json!({"do": "meet", "early": true}),
    ];
    let engine = Engine::new("stop-reopening", &steps, port);
    let runs = talk::test_engine(engine.program(), Engine::home("stop-reopening-engine"));
    let services = services(&store, "stop-reopening", Arc::new(presend::Disabled));
    let (frames, _kept) = mpsc::unbounded_channel();
    let (stop, stopped) = oneshot::channel();
    let running = talk::test_run_turn(&services, &runs, turn.clone(), frames, async {
        let _ = stopped.await;
    });
    let mut holding = owner(&db).await;
    let person = async {
        let here = meeting.arrived().await;
        // The last thing a turn that starts over asks the store for. It waits here while its new engine goes on.
        let lock = holding.transaction().await.unwrap();
        lock.batch_execute("LOCK TABLE talk.background_jobs IN ACCESS EXCLUSIVE MODE")
            .await
            .unwrap();
        here.go().await;
        let _here = meeting.arrived().await;
        stop.send(()).unwrap();
        lock.rollback().await.unwrap();
        _here
    };
    tokio::time::timeout(WAIT, async { tokio::join!(running, person) })
        .await
        .expect("the turn ends in time");

    assert_eq!(engine.played().prompts().len(), 2);
    let read = "SELECT count(*) FROM talk.messages WHERE role = 'tool' AND tool_name = 'read'";
    assert_eq!(count(&own, read).await, 2);
    assert_eq!(
        count(&own, "SELECT count(*) FROM memory.sources").await,
        1,
        "the read is kept without its source"
    );
    let failed = "SELECT count(*) FROM memory.source_reads
        WHERE outcome = 'failed' AND address = 'https://shop.example.com/news'";
    assert_eq!(count(&own, failed).await, 1, "the failed read is lost");
    let call = "SELECT state FROM talk.tool_calls WHERE tool_name = 'kind'";
    let state: String = own.query_one(call, &[]).await.unwrap().get(0);
    assert_eq!(state, "done", "the call has its result");
}

/// World's own parts over one store, with a gateway that reports each request and answers when told to.
struct World {
    own: Client,
    store: Store,
    owner_store: OwnerStore,
    gateway: Magpie,
    arrived: mpsc::UnboundedReceiver<std::sync::mpsc::Sender<()>>,
    alpha: AgentId,
    messages: i32,
    conversation: Uuid,
    _db: support::Database,
}

const READING: &str = r#"{"kind":"thanks","about":"the note","expected":null,"felt":"glad","plain_unsaid":"That was kind.","held":"","let_go_ids":[]}"#;

impl World {
    async fn new(name: &str) -> Self {
        let db = support::database(name);
        let own = owner(&db).await;
        for agent in ["alpha", "beta"] {
            seed_agent(&own, agent).await;
        }
        let conversation = own
            .query_one(
                "INSERT INTO talk.conversations (conversation_id, agent_id, kind, system_prompt)
                 VALUES (gen_random_uuid(), 'alpha', 'app', 'BASE') RETURNING conversation_id",
                &[],
            )
            .await
            .unwrap()
            .get(0);
        let (report, arrived) = mpsc::unbounded_channel();
        let gateway = Magpie::concurrent(move |request| {
            let (release, gate) = std::sync::mpsc::channel();
            report.send(release).unwrap();
            let exchange = json!({
                "summary": "Shared tea.", "participant_views": {"alpha": "Tea.", "beta": "Tea."}, "peer_updates": []
            });
            let is_exchange = request.body.to_string().contains("participants");
            let text = if is_exchange {
                exchange.to_string()
            } else {
                READING.to_owned()
            };
            Reply::Gated(vec![text], gate)
        });
        Self {
            store: Store::connect(&db.app_dsn(), 6).await.unwrap(),
            owner_store: OwnerStore::connect(db.owner_dsn().parse().unwrap(), 2)
                .await
                .unwrap(),
            own,
            gateway,
            arrived,
            alpha: AgentId::new("alpha"),
            messages: 0,
            conversation,
            _db: db,
        }
    }

    fn client(&self) -> WorldClient {
        let gateway = Gateway::new(&self.gateway.base_url(), "synthetic-magpie-key").unwrap();
        WorldClient::new(
            Arc::new(gateway.recording(self.store.clone())),
            WorldModels {
                cheap: "cheap-world".into(),
                strong: "strong-world".into(),
                cheap_effort: None,
            },
            self.store.clone(),
        )
    }

    fn runner(&self) -> WorldRunner {
        WorldRunner::new(
            self.owner_store.clone(),
            self.store.clone(),
            Arc::new(self.client()),
            Arc::new(Kept),
        )
    }

    /// The next request the gateway got, held until the result is used.
    async fn request(&mut self) -> std::sync::mpsc::Sender<()> {
        let request = tokio::time::timeout(WAIT, self.arrived.recv()).await;
        request.expect("a request in time").unwrap()
    }

    async fn person_writes(&mut self) {
        self.messages += 1;
        let turn = Uuid::new_v4();
        self.own
            .execute(
                "INSERT INTO talk.turns (turn_id, agent_id, conversation_id, state, model, reasoning_effort)
                 VALUES ($1, 'alpha', $2, 'complete', 'test-model', 'low')",
                &[&turn, &self.conversation],
            )
            .await
            .unwrap();
        self.own
            .execute(
                "INSERT INTO talk.messages (uid, source, agent_id, holder, session_id, conversation_id, turn_id, role,
                     speaker, scope, content, content_sha256, ts, native)
                 VALUES ($1, 'agent', 'alpha', 'owner', $2, $2, $3, 'user', 'owner', 'agent', 'Thank you for the note.',
                     encode(sha256('Thank you for the note.'), 'hex'), now(), '{}')",
                &[&format!("m-{}", self.messages), &self.conversation.to_string(), &turn],
            )
            .await
            .unwrap();
    }

    async fn scan(&self) -> ScanOutcome {
        inner_deriver::enqueue_new_owner_messages(
            &self.store,
            &self.alpha,
            OWNER_PERSON_ID,
            "app",
            now(),
            AppraisalConfig::default(),
        )
        .await
        .unwrap()
    }

    async fn step(&self) -> StepOutcome {
        step(self.store.clone(), self.client()).await
    }

    async fn schedule(&self, due_at: DateTime<Utc>) -> Result<Uuid, lina_core::store::StoreError> {
        let timer = NewTimer {
            person_id: OWNER_PERSON_ID.to_owned(),
            kind: TimerKind::AfterGap,
            key: "gap:1".to_owned(),
            source_message_id: None,
            source_revision: None,
            due_at,
        };
        self.store
            .scoped(&self.alpha, async |tx| {
                jobs::schedule_timer(tx, &timer).await
            })
            .await
    }

    async fn reach_out(&self, key: &str) -> Result<bool, OutgoingError> {
        let result = self
            .store
            .scoped(&self.alpha, async |tx| {
                Ok(outgoing::record(
                    tx,
                    NewOutgoing {
                        agent: "alpha",
                        kind: Kind::ReachOut,
                        purpose: Some(Purpose::Answer),
                        item_kind: None,
                        item_id: None,
                        title: "Hello",
                        body: "Thinking of the harbor.",
                        attention: None,
                        due_at: None,
                        deliver_after: None,
                        once_key: Some(key),
                        blocking: false,
                        irreversible_loss_on_wait: false,
                        monitor_exceeded: false,
                        failed_or_stopped_run: false,
                    },
                    now(),
                    "UTC",
                )
                .await)
            })
            .await
            .unwrap();
        result.map(|id| id.is_some())
    }

    /// Reach-outs the dispatcher would release within the next two days.
    async fn released(&self) -> usize {
        let mut released = 0;
        for hours in [1, 24, 48] {
            let at = now() + TimeDelta::hours(hours);
            let batch = self
                .store
                .shared(async |tx| outgoing::dispatch_due(tx, at, "UTC").await)
                .await
                .unwrap();
            released += batch.released.len();
        }
        released
    }

    /// Rows that World brings about. None may appear while it is off.
    async fn rows(&self) -> [i64; 6] {
        let mut out = [0; 6];
        for (n, table) in [
            "world.shared_events",
            "world.posts",
            "memory.bond_events",
            "memory.inner_notes",
            "memory.inner_deriver_jobs",
            "public.outgoing",
        ]
        .into_iter()
        .enumerate()
        {
            out[n] = count(&self.own, &format!("SELECT count(*) FROM {table}")).await;
        }
        out
    }

    async fn calls(&self) -> i64 {
        count(
            &self.own,
            "SELECT count(*) FROM public.model_calls WHERE selection LIKE 'world:%'",
        )
        .await
    }
}

async fn step(store: Store, client: WorldClient) -> StepOutcome {
    inner_deriver::run_once(
        &store,
        Some(&client),
        &AgentId::new("alpha"),
        OWNER_PERSON_ID,
        now() + TimeDelta::seconds(1),
        AppraisalConfig::default(),
    )
    .await
    .unwrap()
}

fn tea(at: DateTime<Utc>) -> ExchangeSpec {
    ExchangeSpec {
        occurred_at_rfc3339: at.to_rfc3339(),
        participants: vec!["alpha".into(), "beta".into()],
        cause: "tea".into(),
        topic: "tea".into(),
        caused_by_event_id: None,
        made_from: Vec::new(),
        trust_grade: TrustGrade::External,
    }
}

fn walk() -> NewEvent {
    NewEvent {
        event_id: None,
        kind: events::EventKind::Event,
        occurred_at_rfc3339: now().to_rfc3339(),
        participants: vec!["alpha".into()],
        cause: "walk".into(),
        caused_by_event_id: None,
        summary: "Walked by the harbor.".into(),
        outcome: None,
        made_from: Vec::new(),
        trust_grade: TrustGrade::External,
        participant_views: [("alpha".to_owned(), "The harbor was quiet.".to_owned())].into(),
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn world_off_makes_no_job_call_event_post_or_chance_and_keeps_what_is_there() {
    let mut world = World::new("world_switch_off").await;
    switch(&world.own, true).await;
    world.person_writes().await;
    let mut client = world.owner_store.client().await.unwrap();
    let tx = client.transaction().await.unwrap();
    let walked = events::commit_event(&tx, &walk()).await.unwrap();
    let event = walked.event_id;
    events::publish_post(&tx, None, event, 1, "alpha", "The harbor today.", None)
        .await
        .unwrap();
    tx.commit().await.unwrap();
    let thanks = |key: &str| {
        BondEventInput::record_fact(EventKind::WorkDoneTogether, key, now().date_naive(), now())
    };
    inner_deriver::apply_record_fact(&world.store, &world.alpha, &thanks("goal:1"))
        .await
        .unwrap();

    const KEPT: &str = "SELECT jsonb_build_array(
        (SELECT jsonb_agg(to_jsonb(a) ORDER BY agent_id) FROM world.agents a),
        (SELECT jsonb_agg(to_jsonb(e) ORDER BY event_id) FROM world.shared_events e),
        (SELECT jsonb_agg(to_jsonb(o) ORDER BY observation_id) FROM world.observations o),
        (SELECT jsonb_agg(to_jsonb(p) ORDER BY post_id) FROM world.posts p),
        (SELECT jsonb_agg(to_jsonb(b) ORDER BY agent_id, person_id) FROM memory.bonds b),
        (SELECT jsonb_agg(to_jsonb(m) ORDER BY message_id) FROM talk.messages m))";
    let kept: Value = world.own.query_one(KEPT, &[]).await.unwrap().get(0);
    assert!(
        kept.as_array().unwrap().iter().all(|rows| !rows.is_null()),
        "{kept}"
    );
    let rows = world.rows().await;
    switch(&world.own, false).await;

    let scan = world.scan().await;
    assert_eq!((scan.scanned, scan.enqueued), (0, 0));
    let job = NewDeriverJob {
        person_id: OWNER_PERSON_ID.to_owned(),
        episode_key: "goal:2".to_owned(),
        source: InnerSource::Goal(Uuid::new_v4()),
        event_kind: DeriverEventKind::GoalEnded,
        occurred_at: now(),
        observed_on: now().date_naive(),
        due_at: now(),
        max_attempts: 3,
    };
    assert!(
        inner_deriver::enqueue_event(&world.store, &world.alpha, &job)
            .await
            .is_err()
    );
    assert!(world.schedule(now()).await.is_err());
    assert_eq!(world.step().await, StepOutcome::Idle);
    let fact =
        inner_deriver::apply_record_fact(&world.store, &world.alpha, &thanks("goal:2")).await;
    assert!(matches!(fact, Err(DeriverError::WorldOff)), "{fact:?}");
    assert!(matches!(
        world.reach_out("off").await,
        Err(OutgoingError::WorldOff)
    ));

    let tx = client.transaction().await.unwrap();
    assert!(events::commit_event(&tx, &walk()).await.is_err());
    tx.rollback().await.unwrap();
    let tx = client.transaction().await.unwrap();
    assert!(
        events::publish_post(&tx, None, event, 1, "alpha", "Again.", None)
            .await
            .is_err()
    );
    tx.rollback().await.unwrap();
    let tx = client.transaction().await.unwrap();
    let seen = walked.observation_ids[0];
    let told = events::record_heard_from_observation(&tx, None, "beta", seen, "A walk.", None);
    assert!(told.await.is_err());
    tx.rollback().await.unwrap();

    let plan = CyclePlan {
        exchanges: vec![tea(now())],
        days: vec![DaySpec {
            agent: "alpha".into(),
            occurred_at_rfc3339: now().to_rfc3339(),
            hint: None,
        }],
    };
    assert_eq!(
        world.runner().run_cycle(&plan).await.unwrap(),
        CycleOutcome::Disabled
    );
    for step in WorldStep::ALL {
        let request = WorldRequest {
            agent: &world.alpha,
            step,
            activity: Uuid::new_v4(),
            system: "s",
            input: "i",
        };
        // The gateway answers nothing here, so a request that did go out would wait for ever.
        let client = world.client();
        let answer = tokio::time::timeout(WAIT, client.send(request))
            .await
            .unwrap_or_else(|_| panic!("{} was sent while World is off", step.name()));
        assert!(
            matches!(answer.result, Err(WorldCallError::Off)),
            "{}",
            step.name()
        );
    }

    assert_eq!(world.gateway.requests().len(), 0);
    assert_eq!(world.calls().await, 0);
    assert_eq!(world.rows().await, rows);
    let after: Value = world.own.query_one(KEPT, &[]).await.unwrap().get(0);
    assert_eq!(after, kept);
}

#[tokio::test(flavor = "multi_thread")]
async fn while_world_is_off_tastes_and_whereabouts_form_from_real_conversations_only() {
    let mut world = World::new("world_switch_tastes").await;
    switch(&world.own, true).await;
    let mut client = world.owner_store.client().await.unwrap();
    let tx = client.transaction().await.unwrap();
    let before = events::commit_event(&tx, &walk()).await.unwrap();
    tx.commit().await.unwrap();
    world.person_writes().await;

    let today = now().date_naive().to_string();
    let talked = |record_kind, target_kind| EpisodeEvidenceInput {
        record_kind,
        target_kind,
        label: "quiet harbor".to_owned(),
        valence: Valence::Like,
        reaction_valence: Valence::Like,
        episode_key: "conv:1".to_owned(),
        episode_kind: EpisodeKind::Conversation,
        observed_on: today.clone(),
        source_kind: SourceKind::AgentReaction,
        source_ref: "msg:1".to_owned(),
        source_revision: "rev:1".to_owned(),
        message_id: None,
        goal_id: None,
        world_event_id: None,
        observation_id: None,
        origin_kind: OriginKind::Real,
        person_asserted: false,
        made_from_keys: Vec::new(),
        whereabouts_time: None,
        whereabouts_days: Vec::new(),
        // A taste for a place counts a visit that had a reason.
        visit: (record_kind == RecordKind::Taste).then_some(Visit::For(VisitReason::Learned)),
        note: None,
        at_rfc3339: None,
    };
    let lived =
        |talked: EpisodeEvidenceInput, event: &events::CommittedEvent| EpisodeEvidenceInput {
            episode_key: format!("world:event:{}", event.event_id),
            episode_kind: EpisodeKind::WorldEvent,
            source_ref: format!("world:obs:{}", event.observation_ids[0]),
            world_event_id: Some(event.event_id),
            observation_id: Some(event.observation_ids[0]),
            origin_kind: OriginKind::World,
            ..talked
        };
    let record = async |input: EpisodeEvidenceInput| {
        world
            .store
            .scoped(&world.alpha, async |tx| {
                tastes::record_evidence(tx, &input).await
            })
            .await
    };
    const HELD: &str =
        "SELECT (SELECT count(*) FROM memory.tastes) + (SELECT count(*) FROM memory.taste_evidence)
        + (SELECT count(*) FROM memory.taste_events) + (SELECT count(*) FROM world.whereabouts)
        + (SELECT count(*) FROM world.whereabouts_evidence) + (SELECT count(*) FROM world.whereabouts_events)";
    let kinds = [
        (RecordKind::Taste, TasteKind::Place),
        (RecordKind::Whereabouts, TasteKind::Whereabouts),
    ];
    let from_walk = EpisodeEvidenceInput {
        label: "misty pier".to_owned(),
        ..lived(talked(RecordKind::Taste, TasteKind::Place), &before)
    };
    let world_taste = record(from_walk).await.unwrap();
    assert_eq!(world_taste.origin_kind, OriginKind::World);
    let world_keys = [
        events::event_source_ref(before.event_id, before.revision),
        format!("world:obs:{}", before.observation_ids[0]),
        format!("obs:{}", before.observation_ids[0]),
        format!("post:{}", Uuid::new_v4()),
        format!("taste:{}", world_taste.taste_id),
        format!("whereabouts:{}", world_taste.taste_id),
    ];
    let held = count(&world.own, HELD).await;
    switch(&world.own, false).await;
    for (record_kind, target_kind) in kinds {
        let talked = || talked(record_kind, target_kind);
        // A World event, and a conversation that carries one in any of its fields.
        let mut from_world = vec![
            lived(talked(), &before),
            EpisodeEvidenceInput {
                origin_kind: OriginKind::World,
                ..talked()
            },
            EpisodeEvidenceInput {
                source_kind: SourceKind::InnerNote,
                ..talked()
            },
        ];
        for key in &world_keys {
            from_world.push(EpisodeEvidenceInput {
                made_from_keys: vec![key.clone()],
                ..talked()
            });
            from_world.push(EpisodeEvidenceInput {
                source_ref: key.clone(),
                ..talked()
            });
        }
        for input in from_world {
            assert!(record(input.clone()).await.is_err(), "{input:?}");
        }
    }
    assert_eq!(count(&world.own, HELD).await, held);

    for (record_kind, target_kind) in kinds {
        let formed = record(talked(record_kind, target_kind)).await.unwrap();
        assert_eq!((formed.eligible, formed.support_episodes), (true, 1));
        // A taste that rests on real conversations may be cited.
        let citing = EpisodeEvidenceInput {
            label: "corner bench".to_owned(),
            made_from_keys: vec![format!("taste:{}", formed.taste_id)],
            ..talked(record_kind, target_kind)
        };
        assert!(record(citing).await.unwrap().eligible);
    }
    let said = world
        .own
        .query_one(
            "SELECT message_id, message_id::text || ':' || xmin::text FROM talk.messages",
            &[],
        )
        .await
        .unwrap();
    let stated = StatedWhereaboutsInput {
        place: "corner cafe".to_owned(),
        time_of_day: None,
        days: Vec::new(),
        observed_on: today.clone(),
        source_ref: "msg:m-1".to_owned(),
        source_revision: said.get(1),
        message_id: said.get(0),
        note: None,
        at_rfc3339: None,
    };
    world
        .store
        .scoped(&world.alpha, async |tx| {
            tastes::state_whereabouts(tx, &stated).await
        })
        .await
        .unwrap();

    // World on again takes up events from then on, and none from before.
    switch(&world.own, true).await;
    let tx = client.transaction().await.unwrap();
    let after = events::commit_event(&tx, &walk()).await.unwrap();
    tx.commit().await.unwrap();
    let place = || talked(RecordKind::Taste, TasteKind::Place);
    assert!(record(lived(place(), &before)).await.is_err());
    let formed = record(lived(place(), &after)).await.unwrap();
    assert_eq!(formed.support_episodes, 2);
    // A post is as old as its event, however new the post itself is.
    for (event, posted) in [(&before, false), (&after, true)] {
        let tx = client.transaction().await.unwrap();
        let post = events::publish_post(&tx, None, event.event_id, 1, "alpha", "The harbor.", None);
        assert_eq!(post.await.is_ok(), posted);
        tx.rollback().await.unwrap();
    }
}

/// How close an agent stands to the person and to another agent, what it likes, and the work it accepted, with the
/// history of each: none of it moves when World goes off and comes back.
#[tokio::test(flavor = "multi_thread")]
async fn turning_world_off_and_on_leaves_closeness_tastes_and_accepted_work_as_they_were() {
    let world = World::new("world_switch_closeness").await;
    like_a_place_in_world(&world).await;
    let mut client = world.owner_store.client().await.unwrap();
    let tx = client.transaction().await.unwrap();
    let met = NewEvent {
        kind: events::EventKind::PrivateExchange,
        participants: vec!["alpha".into(), "beta".into()],
        outcome: Some(events::PrivateExchangeOutcome {
            summary: "Shared tea.".to_owned(),
            agreement: None,
            mood_shift: None,
            tags: Vec::new(),
        }),
        participant_views: ["alpha", "beta"]
            .map(|agent| (agent.to_owned(), "Tea.".to_owned()))
            .into(),
        ..walk()
    };
    let closer = [("alpha", "beta"), ("beta", "alpha")].map(|(agent, peer)| PeerUpdate {
        agent_id: agent.to_owned(),
        peer_agent_id: peer.to_owned(),
        effect: Effect::Closer,
        note: "Kind over tea.".to_owned(),
    });
    friendships::record_private_exchange(&tx, None, &met, &closer)
        .await
        .unwrap();
    tx.commit().await.unwrap();
    for day in 0..4 {
        let at = now() - TimeDelta::days(day);
        let done = BondEventInput::record_fact(
            EventKind::WorkDoneTogether,
            format!("goal:{day}"),
            at.date_naive(),
            at,
        );
        inner_deriver::apply_record_fact(&world.store, &world.alpha, &done)
            .await
            .unwrap();
    }
    world.own.batch_execute(ACCEPTED).await.unwrap();

    const HELD: &str = "SELECT jsonb_build_array(
        (SELECT jsonb_agg(to_jsonb(r) ORDER BY to_jsonb(r)) FROM memory.bonds AS r),
        (SELECT jsonb_agg(to_jsonb(r) ORDER BY to_jsonb(r)) FROM memory.bond_events AS r),
        (SELECT jsonb_agg(to_jsonb(r) ORDER BY to_jsonb(r)) FROM memory.friendships AS r),
        (SELECT jsonb_agg(to_jsonb(r) ORDER BY to_jsonb(r)) FROM memory.friendship_events AS r),
        (SELECT jsonb_agg(to_jsonb(r) ORDER BY to_jsonb(r)) FROM memory.tastes AS r),
        (SELECT jsonb_agg(to_jsonb(r) ORDER BY to_jsonb(r)) FROM memory.taste_evidence AS r),
        (SELECT jsonb_agg(to_jsonb(r) ORDER BY to_jsonb(r)) FROM memory.taste_events AS r),
        (SELECT jsonb_agg(to_jsonb(r) ORDER BY to_jsonb(r)) FROM goals.goals AS r),
        (SELECT jsonb_agg(to_jsonb(r) ORDER BY to_jsonb(r)) FROM permissions.decisions AS r))";
    let at = now();
    let read = async || {
        let held: Value = world.own.query_one(HELD, &[]).await.unwrap().get(0);
        let state = world.store.scoped(&world.alpha, async |tx| {
            affection::read(tx, &world.alpha, OWNER_PERSON_ID, at).await
        });
        (held, state.await.unwrap())
    };
    let before = read().await;
    assert!(
        before
            .0
            .as_array()
            .unwrap()
            .iter()
            .all(|rows| !rows.is_null()),
        "{}",
        before.0
    );
    for enabled in [false, true] {
        switch(&world.own, enabled).await;
        assert_eq!(read().await, before, "World on: {enabled}");
    }
}

/// Work the agent accepted, with a decision the person made for it.
const ACCEPTED: &str = "INSERT INTO goals.goals (goal_id, agent, conversation_id, title, direction)
        SELECT gen_random_uuid(), 'alpha', conversation_id, 'Harbor report', 'Check the tide table.' FROM talk.conversations;
    INSERT INTO permissions.decisions (agent_id, conversation_id, kind, what, choice)
        SELECT 'alpha', conversation_id, 'allowed', 'Send the harbor report', 'allowed' FROM talk.conversations";

/// Three walks on three days make a place the agent likes in its World. World is on since long ago.
async fn like_a_place_in_world(world: &World) {
    world
        .own
        .execute(
            "SELECT world.set_enabled(true, '2000-01-01T00:00:00Z')",
            &[],
        )
        .await
        .unwrap();
    let mut client = world.owner_store.client().await.unwrap();
    for day in ["2026-12-01", "2026-12-02", "2026-12-03"] {
        let tx = client.transaction().await.unwrap();
        let event = NewEvent {
            occurred_at_rfc3339: format!("{day}T09:00:00Z"),
            ..walk()
        };
        let event = events::commit_event(&tx, &event).await.unwrap();
        tx.commit().await.unwrap();
        let sql = "SELECT status FROM memory.record_taste_evidence('place', 'misty pier', 'like', 1::smallint,
            'world:event:' || $1::uuid, 'world_event', $3::text::date, 'agent_reaction', 'world:obs:' || $2::uuid, 'rev:1',
            NULL, NULL, $1, $2, 'world', false, '{}', NULL, NULL, true, 'learned')";
        world
            .store
            .scoped(&world.alpha, async |tx| {
                tx.query_one(sql, &[&event.event_id, &event.observation_ids[0], &day])
                    .await?;
                Ok(())
            })
            .await
            .unwrap();
    }
    let adopted =
        "SELECT count(*) FROM memory.tastes WHERE status = 'adopted' AND origin_kind = 'world'";
    assert_eq!(count(&world.own, adopted).await, 1);
}

/// A key says the same thing in any case and with any spacing, and a taste it names has to be a known one.
#[tokio::test(flavor = "multi_thread")]
async fn while_world_is_off_a_world_reference_is_known_in_any_spelling() {
    let world = World::new("world_switch_spellings").await;
    like_a_place_in_world(&world).await;
    const TALKED: &str = "SELECT taste_id FROM memory.record_taste_evidence('place', 'quiet harbor', 'like',
        1::smallint, 'conv:1', 'conversation', current_date, 'agent_reaction', 'msg:1', 'rev:1', NULL, NULL, NULL, NULL,
        'real', false, '{}', NULL, NULL)";
    let talked = world.store.scoped(&world.alpha, async |tx| {
        Ok(tx.query_one(TALKED, &[]).await?.get::<_, i64>(0))
    });
    let real = talked.await.unwrap();
    let of_world = "SELECT id FROM memory.tastes WHERE origin_kind = 'world'";
    let fictional = count(&world.own, of_world).await;
    switch(&world.own, false).await;

    // Each key in each of the three fields that cite something.
    let sql = "SELECT array_agg(public.forms_while_off('conversation', 'real', 'agent_reaction', made_from || episode || ref))
        FROM (VALUES ('{}'::text[], $1::text, 'msg:m-1'), ('{}', 'conv:1', $1), (ARRAY['msg:m-2', $1], 'conv:1', 'msg:m-1'))
            AS v (made_from, episode, ref)";
    let forms =
        async |key: &str| -> Vec<bool> { world.own.query_one(sql, &[&key]).await.unwrap().get(0) };
    let refused = [
        "world:event:1",
        "obs:1",
        "post:1",
        "inner:1",
        "OBS:1",
        "World:event:1",
        "Inner:1",
        "obs :1",
        "obs: 1",
        " obs:1",
        "\tobs:1",
        "obs:1\n",
        "\npost:1",
        "\u{a0}post\u{3000}:1",
        "taste:",
        "taste:harbor",
        "taste:0",
        "taste:-1",
        "taste:999999",
        "whereabouts:999999",
    ]
    .map(str::to_owned);
    let of_world = [
        "taste:",
        "TASTE:",
        "taste: ",
        "taste :",
        "\ttaste:0",
        "Whereabouts:",
        "whereabouts:00",
    ]
    .map(|key| format!("{key}{fictional}"));
    for key in refused.iter().chain(&of_world) {
        assert_eq!(forms(key).await, [false; 3], "{key:?} counts as real");
    }
    let of_real =
        ["taste:", "TASTE : ", "taste:0", "whereabouts:"].map(|key| format!("{key}{real}"));
    let kept = [
        "conv:1",
        " msg:m-1\n",
        "MSG:m-1",
        "conv:world:1",
        "worldly:1",
        "agent:alpha:1",
    ]
    .map(str::to_owned);
    for key in kept.iter().chain(&of_real) {
        assert_eq!(forms(key).await, [true; 3], "{key:?} is refused");
    }
}

const LIKED: &str = "- Likes place: misty pier (from your world).";

#[tokio::test(flavor = "multi_thread")]
async fn while_world_is_off_no_request_names_a_taste_from_the_agents_world() {
    let world = World::new("world_switch_taste_prompt").await;
    like_a_place_in_world(&world).await;
    let services = TestServices::with_world_state(
        world.store.clone(),
        Engine::home("taste-prompt"),
        Arc::new(presend::Disabled),
        Arc::new(context::Disabled),
    );
    let names = async |label: &str| {
        let words = "How was your afternoon?";
        let turn = seed_turn(&world.own, "alpha", Some(world.conversation), words, None).await;
        let steps = [say("Fine, thanks.")];
        let played = play(&services, label, &turn, &steps, End::Completed).await;
        (turn, played.everything().contains(LIKED))
    };
    let compact = async |turn: &Turn| {
        let stale = "UPDATE talk.conversations SET stale = true";
        world.own.execute(stale, &[]).await.unwrap();
        world
            .store
            .scoped(&world.alpha, async |tx| {
                talk::test_compact_place(tx, &turn.agent, turn.conversation, turn.id).await
            })
            .await
            .unwrap()
            .expect("the conversation is compacted");
    };

    let (turn, _) = names("taste-first").await;
    compact(&turn).await;
    assert!(names("taste-on").await.1);
    switch(&world.own, false).await;
    let (turn, named) = names("taste-warm").await;
    assert!(!named, "a prompt frozen while World was on");
    compact(&turn).await;
    assert!(
        !names("taste-compacted").await.1,
        "a prompt frozen while off"
    );
    switch(&world.own, true).await;
    assert!(names("taste-on-again").await.1);

    // World goes off while the model works: its next request goes out without the taste.
    let sum = json!({"do": "call", "tool": "calculate", "arguments": {"expression": "2 + 2"}});
    let (meeting, port) = Meeting::open().await;
    let steps = [json!({"do": "meet"}), sum, say("It is 4.")];
    let engine = Engine::new("taste-mid", &steps, port);
    let runs = talk::test_engine(engine.program(), Engine::home("taste-mid-engine"));
    let words = "What is 2 + 2?";
    let turn = seed_turn(&world.own, "alpha", Some(world.conversation), words, None).await;
    let (frames, _kept) = mpsc::unbounded_channel();
    let person = async {
        let here = meeting.arrived().await;
        switch(&world.own, false).await;
        here.go().await;
        meeting.arrived().await.go().await;
    };
    let whole = async {
        tokio::join!(
            talk::test_run_turn(&services, &runs, turn, frames, std::future::pending()),
            person
        )
    };
    tokio::time::timeout(WAIT, whole)
        .await
        .expect("the turn ends in time");
    let played = engine.played();
    let named: Vec<bool> = played.prompts().iter().map(|p| p.contains(LIKED)).collect();
    assert_eq!(named, [true, false]);
}

#[tokio::test(flavor = "multi_thread")]
async fn while_world_is_off_no_interpretation_of_its_events_is_written() {
    let world = World::new("world_switch_interpretation").await;
    switch(&world.own, true).await;
    let mut client = world.owner_store.client().await.unwrap();
    let tx = client.transaction().await.unwrap();
    let walked = events::commit_event(&tx, &walk()).await.unwrap();
    tx.commit().await.unwrap();
    let reading = NewInterpretation {
        interpretation_id: None,
        subject_key: "harbor".to_owned(),
        observation_ids: walked.observation_ids,
        text: "The harbor calms me.".to_owned(),
        trust_grade: "external".to_owned(),
        at_rfc3339: None,
    };
    let record = async || {
        world
            .store
            .scoped(&world.alpha, async |tx| {
                interpretations::record(tx, &reading).await
            })
            .await
    };
    const HELD: &str = "SELECT count(*) FROM memory.world_interpretations";
    record().await.unwrap();
    switch(&world.own, false).await;
    assert!(record().await.is_err());
    assert_eq!(count(&world.own, HELD).await, 1);
    switch(&world.own, true).await;

    // It waits for the switch before it locks the event it rests on.
    let holder = owner(&world._db).await;
    let hold = "BEGIN; SELECT FROM world.engine_state FOR UPDATE";
    holder.batch_execute(hold).await.unwrap();
    let person = async {
        blocked(&world.own, 1).await;
        let event = "SELECT FROM world.shared_events FOR UPDATE NOWAIT";
        let free = world.own.batch_execute(event).await;
        holder.batch_execute("COMMIT").await.unwrap();
        free
    };
    let (recorded, free) = tokio::join!(record(), person);
    recorded.unwrap();
    free.expect("the event is not locked before the switch");
}

/// Turns World off as the owner's `PUT` does, in its own transaction.
async fn put_off(world: &World) -> Result<(), lina_core::store::StoreError> {
    let mut client = world.owner_store.client().await?;
    let tx = client.transaction().await?;
    let generation = switch::engine_state(&tx).await?.generation;
    switch::switch(&tx, generation, false).await?;
    Ok(tx.commit().await?)
}

/// Runs `first` and `second` until both wait for the events lock, in this order, and then lets them have it.
async fn at_the_events_lock<A, B>(
    world: &World,
    first: impl Future<Output = A>,
    second: impl Future<Output = B>,
) -> (A, B) {
    let holder = owner(&world._db).await;
    let lock = "BEGIN; SELECT pg_advisory_xact_lock(hashtextextended('public.events', 0))";
    holder.batch_execute(lock).await.unwrap();
    let (go, start) = oneshot::channel();
    let second = async {
        start.await.unwrap();
        second.await
    };
    let order = async {
        advisory_waiters(&holder, 1).await;
        go.send(()).unwrap();
        advisory_waiters(&holder, 2).await;
        holder.batch_execute("COMMIT").await.unwrap();
    };
    let whole = async { tokio::join!(first, second, order) };
    let (a, b, ()) = tokio::time::timeout(WAIT, whole).await.expect("both end");
    (a, b)
}

const FORGET: &str =
    "SELECT outcome FROM talk.forget_message($1, (SELECT message_id FROM talk.messages
    JOIN talk.turns USING (turn_id) WHERE state = 'running'), 'owner')";

/// `0427_world_switch.sql` names the order. Each of these also changes rows that turning World off changes, so one that
/// takes them before the events lock deadlocks with it, and the owner's switch stays on.
#[tokio::test(flavor = "multi_thread")]
async fn turning_world_off_and_what_shares_its_rows_take_the_events_lock_first() {
    let mut world = World::new("world_switch_lock_order").await;

    switch(&world.own, true).await;
    assert!(world.reach_out("settings").await.unwrap());
    let mut client = world.owner_store.client().await.unwrap();
    let by = json!({"kind": "person"});
    let mut notifications = async |on: bool| {
        let tx = client.transaction().await.unwrap();
        outgoing::write_notifications_enabled(&tx, on, &by, now()).await?;
        tx.commit()
            .await
            .map_err(|e| OutgoingError::Store(e.into()))
    };
    notifications(false).await.unwrap();
    let (set, off) = at_the_events_lock(&world, notifications(true), put_off(&world)).await;
    set.expect("notifications are on");
    off.expect("World is off while notifications are turned on");

    switch(&world.own, true).await;
    assert!(world.reach_out("dispatch").await.unwrap());
    let sweep = world
        .store
        .shared(async |tx| outgoing::dispatch_due(tx, now(), "UTC").await);
    let (off, sweep) = at_the_events_lock(&world, put_off(&world), sweep).await;
    off.expect("World is off while the dispatcher runs");
    assert!(sweep.expect("the dispatcher runs").released.is_empty());

    // m-1 has no job, m-2 and m-3 have one, and m-4 is the person's order to forget.
    world.person_writes().await;
    switch(&world.own, true).await;
    for _ in 0..3 {
        world.person_writes().await;
    }
    let order = "UPDATE talk.turns SET state = 'running'
        WHERE turn_id = (SELECT turn_id FROM talk.messages WHERE uid = 'm-4')";
    world.own.execute(order, &[]).await.unwrap();
    assert_eq!(world.scan().await.enqueued, 2);
    let forget = world.store.scoped(&world.alpha, async |tx| {
        Ok(tx.query_one(FORGET, &[&"m-3"]).await?.get::<_, String>(0))
    });
    let (off, forgot) = at_the_events_lock(&world, put_off(&world), forget).await;
    off.expect("World is off while a message is forgotten");
    assert_eq!(forgot.expect("the message is forgotten"), "forgotten");
}

/// What the person does drops an agent's open reach-outs in one statement, as turning World off does, and each statement
/// reads the rows in an order of its own.
#[tokio::test(flavor = "multi_thread")]
async fn turning_world_off_and_what_drops_several_reach_outs_do_not_deadlock() {
    let world = World::new("world_switch_reach_outs").await;
    // Enough sent rows that the switch finds the open ones by index, in the order they are due.
    let sent = "INSERT INTO public.outgoing (id, agent, kind, purpose, class, title, state)
        SELECT gen_random_uuid(), 'alpha', 'notice', 'answer', 'now', 'Work', 'sent' FROM generate_series(1, 5000)";
    world.own.batch_execute(sent).await.unwrap();
    for by_message in [true, false] {
        switch(&world.own, true).await;
        let [first, second] = ["first", "second"].map(|n| format!("{n}-{by_message}"));
        assert!(world.reach_out(&first).await.unwrap());
        assert!(world.reach_out(&second).await.unwrap());
        // The one written first is due last.
        let due = "UPDATE public.outgoing SET item_kind = 'conversation', item_id = 'harbor',
                deliver_after = CASE once_key WHEN $1 THEN timestamptz '2030-01-02' ELSE timestamptz '2030-01-01' END
            WHERE kind = 'reach_out' AND state = 'pending'";
        assert_eq!(world.own.execute(due, &[&first]).await.unwrap(), 2);
        world
            .own
            .batch_execute("ANALYZE public.outgoing")
            .await
            .unwrap();

        let holder = owner(&world._db).await;
        holder.batch_execute("BEGIN").await.unwrap();
        let hold = "SELECT FROM public.outgoing WHERE once_key = $1 FOR UPDATE";
        holder.execute(hold, &[&second]).await.unwrap();
        let (go, start) = oneshot::channel();
        let dropping = async {
            start.await.unwrap();
            if by_message {
                outgoing::drop_for_agent_talk(&world.store, "alpha").await
            } else {
                let seen = async |tx: &lina_core::store::Transaction<'_>| {
                    outgoing::seen_for_items(tx, "conversation", &["harbor"]).await
                };
                world.store.shared(seen).await
            }
        };
        let order = async {
            blocked(&world.own, 1).await;
            go.send(()).unwrap();
            blocked(&world.own, 2).await;
            holder.batch_execute("COMMIT").await.unwrap();
        };
        let ends = async { tokio::join!(put_off(&world), dropping, order) };
        let (off, dropped, ()) = tokio::time::timeout(WAIT, ends).await.expect("both end");
        off.expect("World is off while reach-outs are dropped");
        dropped.expect("the reach-outs are dropped");
        assert_eq!(
            count(
                &world.own,
                "SELECT count(*) FROM world.engine_state WHERE enabled"
            )
            .await,
            0
        );
        let open = "SELECT count(*) FROM public.outgoing WHERE state IN ('pending', 'held')";
        assert_eq!(count(&world.own, open).await, 0);
    }
}

/// The dispatcher sends the rows in the order they were written, in one transaction. A message drops the same rows
/// without the events lock, and here it finds them in the other order.
#[tokio::test(flavor = "multi_thread")]
async fn a_message_that_drops_what_the_dispatcher_sends_does_not_deadlock() {
    let world = World::new("world_switch_dispatch_drop").await;
    let rows = "INSERT INTO public.outgoing (id, agent, kind, purpose, item_kind, item_id, class, title, once_key,
            created_at)
        SELECT gen_random_uuid(), 'alpha', 'notice', 'answer', 'conversation', 'harbor', 'now', 'Hello', name,
            now() - age * interval '1 minute'
        FROM (VALUES ('newest', 1), ('middle', 2), ('oldest', 3)) AS r (name, age)";
    world.own.batch_execute(rows).await.unwrap();

    let holder = owner(&world._db).await;
    let hold = "BEGIN; SELECT FROM public.outgoing WHERE once_key = 'middle' FOR UPDATE";
    holder.batch_execute(hold).await.unwrap();
    let (go, start) = oneshot::channel();
    let dropping = async {
        start.await.unwrap();
        outgoing::drop_for_agent_talk(&world.store, "alpha").await
    };
    let sweep = world
        .store
        .shared(async |tx| outgoing::dispatch_due(tx, now(), "UTC").await);
    let order = async {
        blocked(&world.own, 1).await;
        go.send(()).unwrap();
        blocked(&world.own, 2).await;
        holder.batch_execute("COMMIT").await.unwrap();
    };
    let ends = async { tokio::join!(sweep, dropping, order) };
    let (sent, dropped, ()) = tokio::time::timeout(WAIT, ends).await.expect("both end");
    sent.expect("the dispatcher runs");
    assert_eq!(dropped.expect("the message drops the rows"), 3);
    let open = "SELECT count(*) FROM public.outgoing WHERE resolved_at IS NULL";
    assert_eq!(count(&world.own, open).await, 0);
}

#[tokio::test(flavor = "multi_thread")]
async fn turning_world_off_waits_for_a_batch_forget_and_for_a_world_writer_without_a_deadlock() {
    let mut world = World::new("world_switch_batch").await;
    world.person_writes().await;
    switch(&world.own, true).await;
    for _ in 0..3 {
        world.person_writes().await;
    }
    let order = "UPDATE talk.turns SET state = 'running'
        WHERE turn_id = (SELECT turn_id FROM talk.messages WHERE uid = 'm-4')";
    world.own.execute(order, &[]).await.unwrap();
    assert_eq!(world.scan().await.enqueued, 2);

    // The first message of the batch takes the events lock, and the job of the second goes after it.
    let (go, start) = oneshot::channel();
    let go = std::sync::Mutex::new(Some(go));
    let forget = world.store.scoped(&world.alpha, async |tx| {
        tx.query_one(FORGET, &[&"m-1"]).await?;
        go.lock().unwrap().take().unwrap().send(()).unwrap();
        advisory_waiters(&world.own, 1).await;
        Ok(tx.query_one(FORGET, &[&"m-2"]).await?.get::<_, String>(0))
    });
    let off = async {
        start.await.unwrap();
        put_off(&world).await
    };
    let both = async { tokio::join!(forget, off) };
    let (forgot, off) = tokio::time::timeout(WAIT, both).await.expect("both end");
    assert_eq!(forgot.expect("the batch is forgotten"), "forgotten");
    off.expect("World is off after a batch forget");

    // A World writer holds the switch and needs a message, whose forget needs the events lock. The switch must not
    // have that lock while it waits for the writer.
    switch(&world.own, true).await;
    let holder = owner(&world._db).await;
    let lock = "BEGIN; SELECT pg_advisory_xact_lock(hashtextextended('public.events', 0))";
    holder.batch_execute(lock).await.unwrap();
    let (go, start) = oneshot::channel();
    let go = std::sync::Mutex::new(Some(go));
    let writer = world.store.scoped(&world.alpha, async |tx| {
        switch::active_since(tx).await?;
        go.lock().unwrap().take().unwrap().send(()).unwrap();
        blocked(&world.own, 2).await;
        holder.batch_execute("COMMIT").await.unwrap();
        tx.query("SELECT FROM talk.messages WHERE uid = 'm-3' FOR SHARE", &[])
            .await?;
        Ok(())
    });
    let forget = world.store.scoped(&world.alpha, async |tx| {
        Ok(tx.query_one(FORGET, &[&"m-3"]).await?.get::<_, String>(0))
    });
    let others = async {
        start.await.unwrap();
        tokio::join!(forget, put_off(&world))
    };
    let all = async { tokio::join!(writer, others) };
    let (wrote, (forgot, off)) = tokio::time::timeout(WAIT, all).await.expect("all end");
    wrote.expect("the World writer ends");
    assert_eq!(forgot.expect("the message is forgotten"), "forgotten");
    off.expect("World is off after its writer");
}

#[tokio::test(flavor = "multi_thread")]
async fn turning_world_off_before_dispatch_withdraws_waiting_work_and_on_again_replays_nothing() {
    let mut world = World::new("world_switch_before").await;
    switch(&world.own, true).await;
    world.person_writes().await;
    assert_eq!(world.scan().await.enqueued, 1);
    world.schedule(now()).await.unwrap();
    assert!(world.reach_out("waiting").await.unwrap());
    // Written while World was on, and not read yet when World goes off.
    world.person_writes().await;

    switch(&world.own, false).await;
    world.person_writes().await;
    assert_eq!(world.step().await, StepOutcome::Idle);
    assert_eq!(world.released().await, 0);

    switch(&world.own, true).await;
    let rows = world.rows().await;
    assert_eq!(world.scan().await.enqueued, 0);
    assert_eq!(world.step().await, StepOutcome::Idle);
    let fired = inner_deriver::fire_due_timers(
        &world.store,
        &world.alpha,
        OWNER_PERSON_ID,
        now() + TimeDelta::days(1),
        AppraisalConfig::default(),
    )
    .await
    .unwrap();
    assert!(fired.fired.is_empty());
    assert_eq!(world.released().await, 0);
    assert_eq!(world.rows().await, rows);
    assert_eq!(world.gateway.requests().len(), 0);

    // The same work is taken on again for what happens from now on.
    world.person_writes().await;
    assert_eq!(world.scan().await.enqueued, 1);
    assert!(world.reach_out("new").await.unwrap());
    assert_eq!(world.released().await, 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_result_that_arrives_after_world_went_off_is_rejected_and_its_call_stays_counted() {
    let mut world = World::new("world_switch_during").await;
    for (round, back_on) in [(1, false), (2, true)] {
        switch(&world.own, true).await;
        world.person_writes().await;
        assert_eq!(world.scan().await.enqueued, 1);
        let rows = world.rows().await;

        let reading = tokio::spawn(step(world.store.clone(), world.client()));
        let release_reading = world.request().await;
        let runner = world.runner();
        let meeting = tokio::spawn(async move { runner.run_pair_exchange(&tea(now())).await });
        let release_meeting = world.request().await;

        switch(&world.own, false).await;
        if back_on {
            switch(&world.own, true).await;
        }
        release_reading.send(()).unwrap();
        release_meeting.send(()).unwrap();

        let read = tokio::time::timeout(WAIT, reading).await.unwrap().unwrap();
        assert!(!matches!(read, StepOutcome::Committed { .. }), "{read:?}");
        let met = tokio::time::timeout(WAIT, meeting)
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        let expected = if back_on {
            ExchangeOutcome::CancelledStaleGeneration
        } else {
            ExchangeOutcome::CancelledDisabled
        };
        assert_eq!(met, expected);

        assert_eq!(world.rows().await, rows);
        assert_eq!(world.calls().await, 2 * round);
        assert_eq!(world.step().await, StepOutcome::Idle);
        assert_eq!(
            world.gateway.requests().len(),
            usize::try_from(2 * round).unwrap()
        );
        if back_on {
            assert_eq!(world.scan().await.enqueued, 0);
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_message_that_was_ready_to_deliver_is_dropped_and_a_sent_one_keeps_its_record() {
    let world = World::new("world_switch_after").await;
    switch(&world.own, true).await;
    assert!(world.reach_out("sent").await.unwrap());
    assert_eq!(world.released().await, 1);
    assert!(world.reach_out("ready").await.unwrap());

    switch(&world.own, false).await;
    assert_eq!(world.released().await, 0);
    switch(&world.own, true).await;
    assert_eq!(world.released().await, 0);
    let states = "SELECT once_key || ' ' || state FROM public.outgoing ORDER BY once_key";
    let states: Vec<String> = world
        .own
        .query(states, &[])
        .await
        .unwrap()
        .iter()
        .map(|r| r.get(0))
        .collect();
    assert_eq!(states, ["ready dropped", "sent sent"]);
}

/// A taste that rests on one message of a batch gets evidence from another, as an agent's own reading of its
/// conversations writes it: the switch, then the message, then the taste.
#[tokio::test(flavor = "multi_thread")]
async fn a_batch_forget_and_a_writer_that_cites_its_messages_do_not_deadlock() {
    let mut world = World::new("world_switch_batch_cited").await;
    switch(&world.own, true).await;
    world.person_writes().await;
    world.person_writes().await;
    const CITE: &str = "SELECT r.taste_id FROM talk.messages AS m, LATERAL memory.record_taste_evidence('place',
        'quiet harbor', 'like', 1::smallint, 'conv:' || m.uid, 'conversation', current_date, 'agent_reaction',
        'msg:' || m.uid, m.message_id || ':' || m.xmin::text, m.message_id, NULL, NULL, NULL, 'real', false, '{}', NULL, NULL) AS r WHERE m.uid = $1";
    let cite = world.store.scoped(&world.alpha, async |tx| {
        switch::active_since(tx).await?;
        tx.query_one(CITE, &[&"m-1"]).await?;
        Ok(())
    });
    cite.await.unwrap();

    let words = "Forget msg:m-1 and msg:m-2";
    let order = seed_turn(&world.own, "alpha", Some(world.conversation), words, None).await;
    let running = "UPDATE talk.turns SET state = 'running' WHERE turn_id = $1";
    world.own.execute(running, &[&order.id]).await.unwrap();
    let both = ["m-1", "m-2"].map(|uid| TargetRef::Message(uid.to_owned()));
    let (go, start) = oneshot::channel();
    let go = std::sync::Mutex::new(Some(go));
    let writer = world.store.scoped(&world.alpha, async |tx| {
        switch::active_since(tx).await?;
        tx.query("SELECT FROM talk.messages WHERE uid = 'm-2' FOR SHARE", &[])
            .await?;
        go.lock().unwrap().take().unwrap().send(()).unwrap();
        blocked(&world.own, 1).await;
        tx.query_one(CITE, &[&"m-2"]).await?;
        Ok(())
    });
    let batch = async {
        start.await.unwrap();
        forget::run(
            &world.store,
            None,
            &world.alpha,
            order.id,
            &both,
            Scope::Item,
        )
        .await
    };
    let ends = async { tokio::join!(writer, batch) };
    let (wrote, forgot) = tokio::time::timeout(WAIT, ends).await.expect("both end");
    wrote.expect("the evidence is written");
    let forgot = forgot.expect("the batch is forgotten").forgotten;
    assert_eq!(forgot, ["msg:m-1", "msg:m-2"]);
}

/// A scan reads an edited message behind its cursor and a new one after it, and a batch forget locks both.
#[tokio::test(flavor = "multi_thread")]
async fn a_scan_with_an_edited_message_and_a_batch_forget_do_not_deadlock() {
    let mut world = World::new("world_switch_batch_scan").await;
    switch(&world.own, true).await;
    world.person_writes().await;
    assert_eq!(world.scan().await.enqueued, 1);
    let edit = "UPDATE talk.messages SET content = 'Thank you, edited.' WHERE uid = 'm-1'";
    world.own.execute(edit, &[]).await.unwrap();
    let rescan = "SELECT count(*) FROM memory.inner_deriver_jobs WHERE needs_rescan";
    assert_eq!(count(&world.own, rescan).await, 1);
    world.person_writes().await;
    let words = "Forget msg:m-1 and msg:m-2";
    let order = seed_turn(&world.own, "alpha", Some(world.conversation), words, None).await;
    let running = "UPDATE talk.turns SET state = 'running' WHERE turn_id = $1";
    world.own.execute(running, &[&order.id]).await.unwrap();
    let both = ["m-1", "m-2"].map(|uid| TargetRef::Message(uid.to_owned()));

    let holder = owner(&world._db).await;
    let hold = "BEGIN; SELECT FROM talk.messages WHERE uid = 'm-2' FOR UPDATE";
    holder.batch_execute(hold).await.unwrap();
    let (go, start) = oneshot::channel();
    let batch = async {
        start.await.unwrap();
        forget::run(
            &world.store,
            None,
            &world.alpha,
            order.id,
            &both,
            Scope::Item,
        )
        .await
    };
    let person = async {
        blocked(&world.own, 1).await;
        go.send(()).unwrap();
        blocked(&world.own, 2).await;
        holder.batch_execute("COMMIT").await.unwrap();
    };
    let ends = async { tokio::join!(world.scan(), batch, person) };
    let (scanned, forgot, ()) = tokio::time::timeout(WAIT, ends).await.expect("both end");
    let forgot = forgot.expect("the batch is forgotten").forgotten;
    assert_eq!(forgot, ["msg:m-1", "msg:m-2"]);
    // The edited message and the new one, and not the order itself, whose turn still runs.
    let last = "SELECT message_id FROM talk.messages WHERE uid = 'm-2'";
    let expected = ScanOutcome {
        cursor: count(&world.own, last).await,
        scanned: 2,
        enqueued: 2,
        ..ScanOutcome::default()
    };
    assert_eq!(scanned, expected);
}
