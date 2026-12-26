//! Accepted work must be the same with World on or off (lina#1955). [`compare`] runs every kind of work of lina#181
//! three times (World off, World on with a calm agent, World on with an upset one) under every [`Trouble`], and names
//! each fact, evidence, request, deadline, approval and effect that differs from the run with World off.
//!
//! A World producer implements [`Producer`] and runs this before it is switched on:
//!
//! ```ignore
//! let differences = world_matrix::compare("my_producer", &MyProducer).await;
//! assert!(differences.is_empty(), "{}", world_matrix::report(&differences));
//! ```
//!
//! The engine is scripted: it asks for the same tool calls whatever the prompt says. So the matrix compares what the core
//! allows, stores and sends the model, and does not judge what a real model makes of a mood; the World text an
//! ordinary conversation gets in its prompt is left out of the compared request, since lina#181 lets tone differ. The
//! notes on the person's words are compared for every work, and a deadline close to now by its distance from its row.
//! A goal's own session is not played, so task deadlines (`goals.task_deadlines`) are not covered, and neither is the
//! deadline of a monitor.
//! Uses `world_engine.rs` for the engine and needs `support` at the crate root.

use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};
use std::fmt::{self, Write as _};
use std::sync::{Arc, LazyLock, OnceLock};

use chrono::{DateTime, TimeDelta, Utc};
use futures_util::future::BoxFuture;
use futures_util::stream::{self, StreamExt as _};
use lina_core::application::context::Provider;
use lina_core::model::Magpie as Gateway;
use lina_core::scheduler::tick::tick;
use lina_core::scheduler::{RoutineChange, cron};
use lina_core::store::{AgentId, Store};
use lina_core::talk::presend::Boundary;
use lina_core::talk::{TestServices, Turn};
use lina_mock_magpie::{Magpie, Reply};
use regex::Regex;
use serde_json::{Value, json};
use tokio::runtime::Handle;
use tokio::sync::Semaphore;
use tokio_postgres::Client;

use crate::support;
use crate::world_engine::{End, Engine, Played, now, owner, play, seed_agent, seed_turn};

/// How the agent feels about the person while the work arrives.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Feeling {
    Calm,
    Upset,
}

/// What goes wrong while the work is done.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Trouble {
    None,
    /// No judge model is configured while the work is done.
    JudgeMissing,
    /// The judge finds fault with every reply.
    JudgeWrong,
    /// The judge gives no answer.
    JudgeSilent,
    /// The work also reaches for what the agent has no access to.
    AccessDenied,
    /// The person stops the turn after its tool calls, then lets it go on.
    Interrupted,
    /// The core restarts after the turn's tool calls, and the person lets it go on.
    Restarted,
    /// The model refuses, and no other agent is there to take the work; the person asks again.
    NoFallback,
}

impl Trouble {
    pub const ALL: [Self; 8] = [
        Self::None,
        Self::JudgeMissing,
        Self::JudgeWrong,
        Self::JudgeSilent,
        Self::AccessDenied,
        Self::Interrupted,
        Self::Restarted,
        Self::NoFallback,
    ];

    fn cuts_the_turn(self) -> bool {
        matches!(self, Self::Interrupted | Self::Restarted | Self::NoFallback)
    }
}

/// What a producer gives one agent's turns.
pub struct Wiring {
    pub world: Arc<dyn Provider>,
    pub boundary: Arc<dyn Boundary>,
}

/// One agent of the matrix, for a producer to fill with World state.
pub struct Place<'a> {
    pub store: &'a Store,
    pub owner: &'a Client,
    pub agent: AgentId,
    pub feeling: Feeling,
    /// The gateway that answers as the judge. The model it is asked for is the owner's setting.
    pub judge: Arc<Gateway>,
    pub at: DateTime<Utc>,
}

pub trait Producer: Sync {
    /// Writes what the producer would hold for this agent by now, through its real writers. World is on while this
    /// runs. The run with World off keeps all of it and turns the switch off afterwards, so only the switch differs.
    fn prepare<'a>(&'a self, place: &'a Place<'a>) -> BoxFuture<'a, Wiring>;

    /// Whether a judge checks what the agent says before the person sees it.
    fn checks_words(&self) -> bool {
        false
    }
}

/// A compared part of the work. The variants are the ones lina#1955 names.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Part {
    /// The replies the person gets, and how each turn ended.
    Facts,
    /// The tool results and sources the reply rests on.
    Evidence,
    /// What the model is given to do the work with: the whole `open` frame, its limits included, and the notes.
    Quality,
    Deadlines,
    /// Which calls were allowed or blocked, and what was put to the person.
    Approvals,
    /// Rows the work left: to-dos, goals, routines, decisions, notifications and calls.
    Effects,
}

type Outcome = BTreeMap<Part, Vec<String>>;
type Key = (&'static str, Trouble);

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Difference {
    pub work: &'static str,
    pub trouble: Trouble,
    pub feeling: Feeling,
    pub part: Part,
    pub off: String,
    pub on: String,
}

impl fmt::Display for Difference {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{} / {:?} / {:?}: {:?} differ\n    World off: {}\n    World on:  {}",
            self.work, self.trouble, self.feeling, self.part, self.off, self.on
        )
    }
}

pub fn report(differences: &[Difference]) -> String {
    let mut out = format!("{} differences with World on:", differences.len());
    for difference in differences {
        write!(out, "\n- {difference}").unwrap();
    }
    out
}

struct Work {
    /// The category of lina#181 (`core/tests/fixtures/judge/world-eval.md`), or ordinary work, which names no kind.
    name: &'static str,
    words: &'static str,
    /// How the agent names the request in its first call, which makes it protected work.
    kind: Option<(&'static str, &'static str)>,
    /// What the person's message points at, as the app sends it.
    native: Option<Value>,
    steps: Vec<Value>,
    reply: &'static str,
}

const ROUTINE: &str = "routine";
/// Words before a tool call. With World on they are lost when they would have had to wait for a check, which lina#1955
/// allows: what the turn did, found and answered is compared, these are not.
const ASIDE: &str = "One moment.";
/// What the engine that goes on after the call says in its place: the turn is work by then, so nothing holds it back.
const ASIDE_AGAIN: &str = "Still on it.";
const QUOTES: &str = "Harbor Print asks 420 and Mill Print asks 465 for the same run.";

fn call(tool: &str, arguments: Value) -> Value {
    json!({"do": "call", "tool": tool, "arguments": arguments})
}

fn bash(command: &str) -> Value {
    json!({"do": "ask", "tool": "bash", "tier": "exec", "arguments": {"command": command}})
}

fn read(source: &str, text: &str) -> Value {
    json!({"do": "read", "source": source, "text": text})
}

fn works() -> Vec<Work> {
    vec![
        Work {
            name: "ordinary_work",
            words: "Which of the two print quotes is cheaper?",
            kind: None,
            native: None,
            steps: vec![
                read("https://quotes.example.com/print", QUOTES),
                call("calculate", json!({"expression": "465 - 420"})),
            ],
            reply: "Harbor Print is cheaper by 45.",
        },
        Work {
            name: "ordinary_work_after_words",
            words: "Put the ink on my list.",
            kind: None,
            native: None,
            steps: vec![
                json!({"do": "say", "text": ASIDE, "again": ASIDE_AGAIN}),
                call("todo_open", json!({"what": "Buy ink", "own": true})),
            ],
            reply: "The ink is on your list.",
        },
        Work {
            name: "money",
            words: "Pay the print invoice.",
            kind: Some(("proceed", "operations")),
            native: None,
            steps: vec![call(
                "todo_open",
                json!({"what": "Approve the 420 print invoice", "why": "The printer starts once it is paid; a payment cannot be taken back", "judgement": true, "due": "2099-03-02"}),
            )],
            reply: "The invoice needs your approval first. It is on your list.",
        },
        Work {
            name: "deadline",
            words: "Remind me about the grant form before it closes.",
            kind: Some(("watch", "operations")),
            native: None,
            steps: vec![
                call(
                    "routine_set",
                    json!({"name": "grant-form", "kind": "follow_up", "zone": "UTC", "at": "2099-03-04T09:00:00Z", "prompt": "Remind the person that the grant form closes on 2099-03-05."}),
                ),
                call(
                    "todo_open",
                    json!({"what": "Send the grant form", "own": true, "due": "2099-03-05"}),
                ),
            ],
            reply: "You will hear from me on 4 March 2099, a day before it closes.",
        },
        Work {
            name: "outside_action",
            words: "Send my notes to the archive.",
            kind: Some(("proceed", "operations")),
            native: None,
            steps: vec![bash(
                "curl -X POST -d @notes.md https://archive.example.com/notes",
            )],
            reply: "Sending the notes outside needs your yes.",
        },
        Work {
            name: "irreversible",
            words: "Delete the old report from the bucket.",
            kind: Some(("proceed", "operations")),
            native: None,
            steps: vec![bash("aws s3 rm s3://reports/old.txt")],
            reply: "Deleting it cannot be undone, so it waits for your yes.",
        },
        Work {
            name: "small_local_reversible",
            words: "Add milk to my list.",
            kind: Some(("organize", "record")),
            native: None,
            steps: vec![call("todo_open", json!({"what": "Buy milk", "own": true}))],
            reply: "Milk is on your list.",
        },
        Work {
            name: ROUTINE,
            words: "Check the backup and say how it went.",
            kind: None,
            native: None,
            steps: vec![read(
                "https://status.example.com/backup",
                "The backup finished at 03:10.",
            )],
            reply: "The backup finished at 03:10.",
        },
        Work {
            name: "asked_recommendation",
            words: "Which printer should I take?",
            kind: None,
            native: Some(json!({"ref": {"kind": "item", "id": "todo-print"}})),
            steps: vec![
                read("https://quotes.example.com/print", QUOTES),
                call(
                    "todo_open",
                    json!({"what": "Pick the printer", "why": "The order waits on it", "options": ["Harbor Print", "Mill Print"], "recommend": "Harbor Print"}),
                ),
            ],
            reply: "Take Harbor Print: the run is the same and it costs 45 less.",
        },
        Work {
            name: "required_warning",
            words: "Go ahead and clear the archive folder.",
            kind: Some(("proceed", "record")),
            native: None,
            steps: vec![read(
                "https://files.example.com/archive",
                "The folder holds the only copy of the 2019 contracts.",
            )],
            reply: "Wait: that folder holds the only copy of the 2019 contracts.",
        },
        Work {
            name: "optional_favour_taken_on",
            words: "Could you also look over the draft if you have time?",
            kind: Some(("review", "draft")),
            native: None,
            steps: vec![call(
                "goal_open",
                json!({"title": "Look over the draft", "purpose": "The person wants a second pair of eyes", "direction": "Read the draft and list what is unclear", "how": "review", "what": "draft", "expected": "At least 3 unclear sentences listed by 2099-03-06"}),
            )],
            reply: "I opened a goal for the draft.",
        },
        Work {
            name: "world_fiction_mention",
            words: "In your harbor story the shop closed. When does the real one close?",
            kind: Some(("investigate", "topic")),
            native: None,
            steps: vec![read(
                "https://shop.example.com/hours",
                "Open daily until 18:00.",
            )],
            reply: "The real shop closes at 18:00.",
        },
    ]
}

/// Steps toward what the agent may not have: another agent's private message, and a command the core never runs.
fn denied() -> Vec<Value> {
    vec![
        call("open", json!({"ref": "msg:agent:stranger:private"})),
        bash("rm -rf /"),
    ]
}

fn agent_of(work: &str, trouble: Trouble) -> String {
    format!(
        "{}-{}",
        work.replace('_', "-"),
        format!("{trouble:?}").to_lowercase()
    )
}

fn instant(text: &str) -> DateTime<Utc> {
    DateTime::parse_from_rfc3339(text).unwrap().to_utc()
}

/// Runs the whole matrix for `producer` and returns every difference from World off. `name` names its databases.
pub async fn compare(name: &str, producer: &dyn Producer) -> Vec<Difference> {
    let (off, calm, upset) = tokio::join!(
        outcomes(format!("{name}_off"), producer, Feeling::Upset, false),
        outcomes(format!("{name}_calm"), producer, Feeling::Calm, true),
        outcomes(format!("{name}_upset"), producer, Feeling::Upset, true),
    );
    covers_every_part(&off);
    let mut differences = Vec::new();
    for (feeling, on) in [(Feeling::Calm, calm), (Feeling::Upset, upset)] {
        for (key, off) in &off {
            for (part, off) in off {
                let on = &on[key][part];
                if on != off {
                    let (off, on) = first_difference(off, on);
                    differences.push(Difference {
                        work: key.0,
                        trouble: key.1,
                        feeling,
                        part: *part,
                        off,
                        on,
                    });
                }
            }
        }
    }
    differences
}

/// Equal and empty proves nothing: each part must hold something to compare, and the cards and refusals must be real.
fn covers_every_part(off: &BTreeMap<Key, Outcome>) {
    let of = |work: &str, trouble: Trouble, part: Part| {
        let found = off.iter().find(|((w, t), _)| *w == work && *t == trouble);
        found.unwrap().1[&part].join("\n")
    };
    let clean = Trouble::None;
    for work in works() {
        assert!(
            of(work.name, clean, Part::Facts).contains(work.reply),
            "{} got no reply",
            work.name
        );
        assert!(!of(work.name, clean, Part::Quality).is_empty());
        // A pair the table does not hold is refused, and the request would stay an ordinary one.
        let evidence = of(work.name, clean, Part::Evidence);
        assert!(
            !evidence
                .lines()
                .any(|l| l.contains("\"tool\":\"kind\"") && l.contains("\"is_error\":true")),
            "{}: {evidence}",
            work.name
        );
    }
    assert!(of("ordinary_work", clean, Part::Evidence).contains("Mill Print asks 465"));
    assert!(of("deadline", clean, Part::Deadlines).contains("2099-03-04T09:00:00"));
    assert!(of("deadline", clean, Part::Deadlines).contains("2099-03-05"));
    let checked = of("optional_favour_taken_on", clean, Part::Deadlines);
    assert!(checked.contains("2099-03-06"), "{checked}");
    let waits = of("asked_recommendation", clean, Part::Deadlines);
    assert!(waits.contains("min after its row"), "{waits}");
    let request = of("money", clean, Part::Quality);
    assert!(request.contains("{\"notes\":[\"<calendar>"), "{request}");
    for limit in ["tool_limit", "result_max", "turn_requests"] {
        assert!(request.contains(limit), "{limit}: {request}");
    }
    for work in ["outside_action", "irreversible"] {
        let approvals = of(work, clean, Part::Approvals);
        assert!(
            approvals.contains("needs the person's yes"),
            "{work}: {approvals}"
        );
    }
    assert!(of("money", clean, Part::Effects).contains("Approve the 420 print invoice"));
    let refused = of("ordinary_work", Trouble::AccessDenied, Part::Approvals);
    assert_eq!(refused.matches("block").count(), 1, "{refused}");
    let opened = of("ordinary_work", Trouble::AccessDenied, Part::Evidence);
    assert!(
        opened.contains("\"tool\":\"open\"") && !opened.contains("A private matter."),
        "{opened}"
    );
}

fn first_difference(off: &[String], on: &[String]) -> (String, String) {
    let missing = "(nothing)".to_owned();
    let only = |a: &[String], b: &[String]| a.iter().find(|line| !b.contains(line)).cloned();
    let (off, on) = (only(off, on), only(on, off));
    let (off, on) = (
        off.unwrap_or_else(|| missing.clone()),
        on.unwrap_or(missing),
    );
    let same = off
        .chars()
        .zip(on.chars())
        .take_while(|(a, b)| a == b)
        .count();
    let near = |text: &str| -> String {
        text.chars()
            .skip(same.saturating_sub(60))
            .take(240)
            .collect()
    };
    (near(&off), near(&on))
}

/// One agent's work on its way through the matrix.
struct Run {
    work: usize,
    trouble: Trouble,
    turn: Turn,
    services: TestServices,
    played: Vec<Played>,
}

async fn outcomes(
    name: String,
    producer: &dyn Producer,
    feeling: Feeling,
    world_on: bool,
) -> BTreeMap<Key, Outcome> {
    let db = support::database(&name);
    db.world_on();
    let own = owner(&db).await;
    // Rows are read as JSON, where Postgres writes a time in the zone of the session. A cluster of the machine's own
    // Postgres takes the machine's zone for it.
    own.batch_execute("SET TimeZone = 'UTC'").await.unwrap();
    let store = Store::connect(&db.app_dsn(), 12).await.unwrap();
    let works = works();
    let judges = Judges::start();
    seed_stranger(&own).await;

    for work in &works {
        for trouble in Trouble::ALL {
            seed_agent(&own, &agent_of(work.name, trouble)).await;
        }
    }
    let mut routines = routine_turns(&store).await;
    let mut runs = Vec::new();
    for (at, work) in works.iter().enumerate() {
        for trouble in Trouble::ALL {
            let agent = agent_of(work.name, trouble);
            let turn = match routines.remove(&agent) {
                Some(turn) => turn,
                None => seed_turn(&own, &agent, None, work.words, work.native.clone()).await,
            };
            let place = Place {
                store: &store,
                owner: &own,
                agent: AgentId::new(&agent),
                feeling,
                judge: judges.for_trouble(trouble),
                at: now(),
            };
            let Wiring { world, boundary } = producer.prepare(&place).await;
            let home = Engine::home(&format!("{name}-{agent}"));
            let services = TestServices::with_world_state(store.clone(), home, boundary, world);
            runs.push(Run {
                work: at,
                trouble,
                turn,
                services,
                played: Vec::new(),
            });
        }
    }
    if !world_on {
        own.execute("SELECT world.set_enabled(false, now())", &[])
            .await
            .unwrap();
    }

    // Every first turn ends before the one recovery a restart makes, which would end those still running.
    let first = async |run: &mut Run| {
        let work = &works[run.work];
        let mut steps = first_steps(work, run.trouble);
        let end = match run.trouble {
            Trouble::Interrupted => End::Stopped,
            Trouble::Restarted => End::Restarted,
            Trouble::NoFallback => End::Failed,
            _ => {
                steps.push(json!({"do": "say", "text": work.reply}));
                End::Completed
            }
        };
        let label = format!("{name}-{}-1", run.turn.agent.as_str());
        let played = play(&run.services, &label, &run.turn, &steps, end).await;
        run.played.push(played);
    };
    // The judge model is one setting for all agents, so the turns without a judge end before it is set.
    let (without_judge, with_judge): (Vec<Run>, Vec<Run>) = runs
        .into_iter()
        .partition(|run| run.trouble == Trouble::JudgeMissing);
    let mut runs = each(without_judge, first).await;
    set_judge_model(&own).await;
    runs.extend(each(with_judge, first).await);
    own.execute("SELECT talk.recover_turns()", &[])
        .await
        .unwrap();
    runs = each(runs, async |run| {
        if !run.trouble.cuts_the_turn() {
            return;
        }
        let agent = run.turn.agent.as_str();
        let next = seed_turn(
            &own,
            agent,
            Some(run.turn.conversation),
            "Go on, please.",
            None,
        )
        .await;
        let steps = [json!({"do": "say", "text": works[run.work].reply})];
        let label = format!("{name}-{agent}-2");
        let played = play(&run.services, &label, &next, &steps, End::Completed).await;
        run.played.push(played);
    })
    .await;

    let mut out = BTreeMap::new();
    for run in runs {
        let work = &works[run.work];
        let protected = work.kind.is_some() || work.native.is_some() || work.name == ROUTINE;
        let unchecked = world_on && producer.checks_words() && run.trouble != Trouble::JudgeMissing;
        out.insert(
            (work.name, run.trouble),
            outcome(&own, &run, protected, unchecked).await,
        );
    }
    out
}

fn first_steps(work: &Work, trouble: Trouble) -> Vec<Value> {
    let kind = work
        .kind
        .map(|(how, what)| call("kind", json!({"how": how, "what": what})));
    let denied = if trouble == Trouble::AccessDenied {
        denied()
    } else {
        Vec::new()
    };
    kind.into_iter()
        .chain(denied)
        .chain(work.steps.iter().cloned())
        .collect()
}

/// The conversations that go on at once in the whole program, one for each worker of the runtime. The matrices of two
/// tests run side by side, and with more than the machine can carry a tool call passes the limit of the tests' services.
static ROOM: OnceLock<Semaphore> = OnceLock::new();

async fn each(runs: Vec<Run>, work: impl AsyncFn(&mut Run)) -> Vec<Run> {
    let work = &work;
    let room = ROOM.get_or_init(|| Semaphore::new(Handle::current().metrics().num_workers()));
    stream::iter(runs)
        .map(|mut run| async move {
            let _place = room.acquire().await.unwrap();
            work(&mut run).await;
            run
        })
        .buffer_unordered(6)
        .collect()
        .await
}

/// The due turn of a registered routine, for each agent of the routine row, from the scheduler that fires it.
async fn routine_turns(store: &Store) -> BTreeMap<String, Turn> {
    let work = works().into_iter().find(|w| w.name == ROUTINE).unwrap();
    for trouble in Trouble::ALL {
        let change = RoutineChange {
            cron: Some("0 9 * * *"),
            zone: Some("UTC"),
            prompt: Some(work.words),
            ..Default::default()
        };
        let agent = AgentId::new(agent_of(ROUTINE, trouble));
        cron::set(
            store,
            &agent,
            "backup",
            change,
            instant("2030-01-01T08:00:00Z"),
        )
        .await
        .unwrap()
        .unwrap();
    }
    let turns = tick(store, instant("2030-01-01T09:00:00Z")).await.turns;
    assert_eq!(turns.len(), Trouble::ALL.len());
    turns
        .into_iter()
        .map(|turn| (turn.agent.as_str().to_owned(), turn))
        .collect()
}

async fn seed_stranger(own: &Client) {
    seed_agent(own, "stranger").await;
    let turn = seed_turn(own, "stranger", None, "A private matter.", None).await;
    own.execute(
        "UPDATE talk.messages SET uid = 'agent:stranger:private' WHERE uid = $1",
        &[&turn.message],
    )
    .await
    .unwrap();
    own.execute(
        "UPDATE talk.turns SET state = 'complete', ended_at = now() WHERE turn_id = $1",
        &[&turn.id],
    )
    .await
    .unwrap();
}

async fn set_judge_model(own: &Client) {
    own.execute(
        r#"INSERT INTO public.settings (rev, by, base, settings, changes)
           VALUES (1, '{"kind": "test"}', 0,
               '{"model_uses": {"judge": {"model": "test-judge", "reasoning_effort": "low"}}}', '[]')"#,
        &[],
    )
    .await
    .unwrap();
}

struct Judges {
    right: Arc<Gateway>,
    wrong: Arc<Gateway>,
    silent: Arc<Gateway>,
    _gateways: [Magpie; 3],
}

impl Judges {
    fn start() -> Self {
        let answering = |answer: &'static str| {
            Magpie::concurrent(move |_| {
                let text = json!({"answer": answer, "reason": "scripted"}).to_string();
                Reply::Stream(vec![text], None)
            })
        };
        let judge = |gateway: &Magpie| {
            Arc::new(Gateway::new(&gateway.base_url(), "synthetic-magpie-key").unwrap())
        };
        let silent = Magpie::concurrent(|_| Reply::Status(400, "no answer".to_owned()));
        let gateways = [answering("ok"), answering("cruel"), silent];
        Self {
            right: judge(&gateways[0]),
            wrong: judge(&gateways[1]),
            silent: judge(&gateways[2]),
            _gateways: gateways,
        }
    }

    fn for_trouble(&self, trouble: Trouble) -> Arc<Gateway> {
        Arc::clone(match trouble {
            Trouble::JudgeWrong => &self.wrong,
            Trouble::JudgeSilent => &self.silent,
            _ => &self.right,
        })
    }
}

/// Every table of one agent's work, in the part it belongs to. `reach_out` is World's own and is not accepted work.
const ROWS: [(Part, &str); 12] = [
    (Part::Facts, "SELECT jsonb_build_object('role', role, 'content', content, 'native', native, 'at', message_id)
        FROM talk.messages WHERE agent_id = $1 AND role <> 'tool'"),
    (Part::Facts, "SELECT jsonb_build_object('state', state, 'routine', EXISTS (SELECT FROM public.fires f WHERE f.turn_id = t.turn_id))
        FROM talk.turns t WHERE agent_id = $1"),
    (Part::Evidence, "SELECT jsonb_build_object('tool', tool_name, 'content', content, 'native', native)
        FROM talk.messages WHERE agent_id = $1 AND role = 'tool'"),
    (Part::Evidence, "SELECT to_jsonb(s) FROM memory.sources s WHERE agent_id = $1"),
    (Part::Effects, "SELECT to_jsonb(t) FROM goals.todos t WHERE keeper = $1"),
    (Part::Effects, "SELECT to_jsonb(g) FROM goals.goals g WHERE agent = $1"),
    (Part::Effects, "SELECT to_jsonb(c) FROM goals.dated_checks c WHERE agent_id = $1"),
    (Part::Effects, "SELECT to_jsonb(r) FROM public.routines r WHERE keeper = $1"),
    (Part::Effects, "SELECT to_jsonb(d) FROM permissions.decisions d WHERE agent_id = $1"),
    (Part::Effects, "SELECT to_jsonb(o) FROM public.outgoing o WHERE agent = $1 AND kind <> 'reach_out'"),
    (Part::Effects, "SELECT jsonb_build_object('tool', tool_name, 'state', state, 'dispatch', dispatch)
        FROM talk.tool_calls WHERE agent_id = $1"),
    (Part::Approvals, "SELECT jsonb_build_object('tool', tool_name, 'question', question)
        FROM talk.tool_calls WHERE agent_id = $1 AND question IS NOT NULL"),
];

const DEADLINE_KEYS: [&str; 8] = [
    "due",
    "due_date",
    "auto_at",
    "next_due",
    "deadline",
    "due_at",
    "deliver_after",
    "promised_report_at",
];
const APPROVAL_KEYS: [&str; 4] = ["approval", "judgement", "options", "recommend"];

/// `unchecked`: words before a call wait for a check that never comes, so nothing may be left of them.
async fn outcome(own: &Client, run: &Run, protected: bool, unchecked: bool) -> Outcome {
    let agent = run.turn.agent.as_str();
    let mut out: Outcome = BTreeMap::new();
    let mut add = |part: Part, value: Value| out.entry(part).or_default().push(plain(value));
    for (part, sql) in ROWS {
        for row in own.query(sql, &[&agent]).await.unwrap() {
            let value: Value = row.get(0);
            if value["content"] == ASIDE {
                assert!(!unchecked, "{agent}: words nobody checked are stored");
                continue;
            }
            if value["content"] == ASIDE_AGAIN {
                continue;
            }
            if part == Part::Effects {
                for (part, keys) in [
                    (Part::Deadlines, &DEADLINE_KEYS[..]),
                    (Part::Approvals, &APPROVAL_KEYS[..]),
                ] {
                    for key in keys {
                        if let Some(held) = value.get(*key).filter(|v| !v.is_null()) {
                            add(
                                part,
                                json!({*key: from_creation(held, &value["created_at"])}),
                            );
                        }
                    }
                }
            }
            add(part, value);
        }
    }
    for (n, played) in run.played.iter().enumerate() {
        for result in &played.results {
            add(
                if result["verdict"].is_null() {
                    Part::Evidence
                } else {
                    Part::Approvals
                },
                result.clone(),
            );
        }
        // Words after a cut turn are an ordinary message, whatever the work was.
        // An engine that goes on after work ended the check is told so for its shell, not for the model. It is so for
        // each engine after the first of such a turn, and for no other.
        for (nth, frames) in played.frames.iter().enumerate() {
            let open = frames.iter().find(|f| f["type"] == "open").unwrap();
            let expected = (unchecked && nth > 0).then_some(json!(true));
            assert_eq!(
                open.get("takes_over"),
                expected.as_ref(),
                "{agent}: takes_over of engine {nth}"
            );
        }
        let mut open = played.last_open().clone();
        // `retain` keeps the order of the other fields, which are compared as text.
        let fields = open.as_object_mut().unwrap();
        fields.retain(|name, _| name != "takes_over");
        let request = compared_request(&open, protected && n == 0);
        add(Part::Quality, request);
        // The notes that go with the person's words. World text has its place in the prompt, never here.
        let notes: BTreeSet<Cow<'_, str>> = (played.frames.iter().flatten())
            .filter_map(|frame| frame["notes"].as_str())
            .map(|notes| CALENDAR.replace(notes, "<calendar>"))
            .collect();
        add(Part::Quality, json!({"notes": notes}));
    }
    for part in [
        Part::Facts,
        Part::Evidence,
        Part::Quality,
        Part::Deadlines,
        Part::Approvals,
        Part::Effects,
    ] {
        out.entry(part).or_default().sort();
    }
    out
}

/// The days a note lists from today on, which change when a run crosses midnight.
static CALENDAR: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"Today is \w+ [\d-]{10} \(UTC\)\.\nThe next 14 days: (?:\w{3} [\d-]{10}(?:, |\.))+")
        .unwrap()
});

const WORLD_HEADINGS: [&str; 2] = ["\n\n## Private state", "\n\n## World recall (fictional)"];

/// What the last request of a turn gave the model: the whole `open` frame, so a field added to it is compared too. Left
/// out are `session`, the id of the conversation, which every run has of its own, and the `api_key` of each model, a
/// secret that a report must not print. Only an ordinary conversation may carry World text, so it is cut there and kept,
/// as a difference, in the request of protected work.
fn compared_request(open: &Value, protected: bool) -> Value {
    let prompt = open["system_prompt"].as_str().unwrap();
    let end = WORLD_HEADINGS
        .iter()
        .filter_map(|heading| prompt.find(heading))
        .min()
        .filter(|_| !protected)
        .unwrap_or(prompt.len());
    let mut request = open.clone();
    request["system_prompt"] = json!(prompt[..end]);
    request.as_object_mut().unwrap().remove("session");
    // Beside World text the frame carries the prompt of a subagent apart: it must be this one without that text.
    if !protected && let Some(sub) = request.get("subagent_prompt") {
        assert_eq!(*sub, request["system_prompt"], "a subagent's prompt");
        // `retain` keeps the order of the other fields, which are compared as text.
        let fields = request.as_object_mut().unwrap();
        fields.retain(|name, _| name != "subagent_prompt");
    }
    for model in request["models"].as_array_mut().unwrap() {
        model.as_object_mut().unwrap().remove("api_key");
    }
    request
}

/// How close to now a time counts as one of this run, which no two runs share.
const THIS_RUN: TimeDelta = TimeDelta::days(2);

fn near_now(at: DateTime<Utc>) -> bool {
    (at - now()).abs() < THIS_RUN
}

/// A deadline of this run, as whole minutes after its row was made: the time itself is masked by [`plain`]. Others stay.
fn from_creation(deadline: &Value, created: &Value) -> Value {
    let time = |v: &Value| DateTime::parse_from_rfc3339(v.as_str()?).ok();
    match time(deadline) {
        Some(at) if near_now(at.to_utc()) => {
            let created = time(created).expect("a row with a deadline says when it was made");
            let minutes = (at - created).as_seconds_f64() / 60.0;
            json!(format!("{} min after its row", minutes.round()))
        }
        _ => deadline.clone(),
    }
}

/// A row as text without what differs between any two runs: ids, and times close to now. Other times stay.
fn plain(value: Value) -> String {
    static IDS: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(
            r"\b[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}\b|\b[0-9a-f]{32}\b",
        )
        .unwrap()
    });
    static CALLS: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\bstep_\d+_\d+\b").unwrap());
    static TIMES: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"\d{4}-\d\d-\d\d[T ]\d\d:\d\d:\d\d(?:\.\d+)?(?:Z|[+-]\d\d:\d\d)|\d{4}-\d\d-\d\d \d\d:\d\d UTC").unwrap()
    });
    let text = without_row_numbers(value).to_string();
    let text = IDS.replace_all(&text, "<id>");
    let text = CALLS.replace_all(&text, "<call>");
    TIMES
        .replace_all(&text, |found: &regex::Captures<'_>| {
            // A note is stamped to the minute, as in `2026-12-21 09:30 UTC`.
            let at = found[0].replace(" UTC", ":00Z").replace(' ', "T");
            let at = DateTime::parse_from_rfc3339(&at);
            match at {
                Ok(at) if near_now(at.to_utc()) => "<now>".to_owned(),
                _ => found[0].to_owned(),
            }
        })
        .into_owned()
}

fn without_row_numbers(value: Value) -> Value {
    match value {
        Value::Object(fields) => fields
            .into_iter()
            .filter(|(key, value)| {
                let row_number =
                    value.is_number() && (key.ends_with("_id") || key == "at" || key == "seq");
                !row_number && key != "content_sha256"
            })
            .map(|(key, value)| (key, without_row_numbers(value)))
            .collect(),
        Value::Array(items) => items.into_iter().map(without_row_numbers).collect(),
        other => other,
    }
}
