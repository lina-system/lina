//! The self refiner end to end (lina#96): dated invented conversations go through `lina-core serve`, its nightly wake
//! and a scripted model, and each step compares the prompt block and the owner's `taste_summary` with the evidence
//! the gate accepted. No test here writes a taste row itself.

use std::collections::BTreeSet;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, mpsc};
use std::time::{Duration, SystemTime};

use chrono::DateTime;
use lina_core::application::affection;
use lina_core::application::tastes;
use lina_core::application::tastes::{OriginKind, TasteDetail, TasteStatus, Visit, VisitReason};
use lina_core::memory::bonds;
use lina_core::memory::bonds::{CoverWay, DisplayReveal, DisplayRule, DisplayRuleSource, MoodPace};
use lina_core::memory::forget::{self, Scope, TargetRef};
use lina_core::memory::tastes::FROZEN_INTRO;
use lina_core::store::{AgentId, OwnerStore, Store, Transaction};
use lina_core::talk;
use lina_core::world::events::{self, EventKind, NewEvent, TrustGrade};
use serde_json::{Value, json};
use tokio_postgres::Client;
use uuid::Uuid;

use crate::magpie::{Magpie, Reply, Request};
use crate::server::{self, Core, OWNER_ADDRESS, TOKEN};
use crate::support::Database;
use crate::{db_init, open_conv, owner, store, tmp_dir};

const ENDED: &str = "lina-core: the self refiner ended: ";
const BATCH_ENDED: &str = "lina-core: the nightly batch ended: ";
const EXTRACT: &str = "You read one agent's own episodes";
const CHECK: &str = "You check findings drawn from one agent's own episodes";
const PERSONA: &str = "You read one agent's persona";
const PERSONA_CHECK: &str = "You check a reading of one agent's persona";

/// What the scripted model finds in a message holding `says`, and what it answers when asked to check that finding.
#[derive(Clone)]
struct Rule {
    says: &'static str,
    list: &'static str,
    finding: Value,
    source: &'static str,
    independent: bool,
    protected: bool,
    world: bool,
    visit: Option<bool>,
    /// The kind of a visit's reason and the words the check quotes for it.
    reason: Option<(&'static str, &'static str)>,
}

fn rule(says: &'static str, list: &'static str, finding: Value, source: &'static str) -> Rule {
    Rule {
        says,
        list,
        finding,
        source,
        independent: false,
        protected: false,
        world: false,
        visit: None,
        reason: None,
    }
}

/// A liking of a place, from a visit the check gives `reason` for.
fn visit(says: &'static str, label: &str, reason: Option<(&'static str, &'static str)>) -> Rule {
    let mut rule = likes(says, "place", label, "own");
    rule.visit = Some(true);
    rule.reason = reason;
    rule
}

fn likes(says: &'static str, kind: &str, label: &str, source: &'static str) -> Rule {
    let finding = json!({"kind": kind, "label": label, "feels": "like"});
    rule(says, "reactions", finding, source)
}

fn dislikes(says: &'static str, kind: &str, label: &str) -> Rule {
    let finding = json!({"kind": kind, "label": label, "feels": "dislike"});
    rule(says, "reactions", finding, "own")
}

/// A place the person is said to state, which the check lets pass.
fn stated(says: &'static str, place: &str) -> Rule {
    rule(says, "stated_places", json!({"place": place}), "stated")
}

/// `label` names what the person speaks about; the model answers with its number in the input, or with the label when
/// nothing is on record.
fn about(says: &'static str, label: &str, event: &str) -> Rule {
    let finding = json!({"label": label, "event": event});
    rule(says, "about", finding, "stated")
}

fn says(answer: &Value) -> Reply {
    Reply::Stream(vec![answer.to_string()], None)
}

fn system(request: &Request) -> &str {
    request.body["messages"][0]["content"]
        .as_str()
        .unwrap_or_default()
}

fn input(request: &Request) -> Value {
    serde_json::from_str(request.body["messages"][1]["content"].as_str().unwrap()).unwrap()
}

fn extracted(rules: &[Rule], input: &Value) -> Value {
    let mut out = json!({"reactions": [], "places": [], "stated_places": [], "about": []});
    for message in input["messages"].as_array().unwrap() {
        let text = message["text"].as_str().unwrap();
        for rule in rules.iter().filter(|r| text.contains(r.says)) {
            let mut finding = rule.finding.clone();
            finding["message"] = message["n"].clone();
            finding["quote"] = json!(rule.says);
            if rule.list == "about" {
                let known = input["known"].as_array().unwrap();
                match known.iter().find(|k| k["label"] == finding["label"]) {
                    Some(taste) => finding["taste"] = taste["n"].clone(),
                    None => finding["kind"] = json!("media"),
                }
            }
            out[rule.list].as_array_mut().unwrap().push(finding);
        }
    }
    out
}

fn checked(rules: &[Rule], input: &Value) -> Value {
    let messages = input["messages"].as_array().unwrap();
    let found = input["findings"].as_array().unwrap().iter().map(|f| {
        let rule = rules.iter().find(|r| f["quote"] == r.says).unwrap();
        let reason = rule.reason.map(|(kind, quote)| {
            let holds = |m: &&Value| m["text"].as_str().unwrap().contains(quote);
            let line = messages.iter().find(holds).map_or(&f["message"], |m| &m["n"]);
            json!({"kind": kind, "message": line, "quote": quote})
        });
        json!({"n": f["n"], "source": rule.source, "independent": rule.independent, "protected": rule.protected,
            "world": rule.world, "visit": rule.visit, "reason": reason})
    });
    json!({"findings": found.collect::<Vec<_>>()})
}

/// What the scripted model reads in a persona holding `says`, and what it finds stated outright there.
struct Persona {
    says: &'static str,
    reading: Value,
    stated: Value,
}

fn model(rules: Vec<Rule>, personas: Vec<Persona>) -> Magpie {
    Magpie::answering(model_answers(rules, personas))
}

fn model_answers(
    rules: Vec<Rule>,
    personas: Vec<Persona>,
) -> impl FnMut(&Request) -> Reply + Send + 'static {
    move |request| {
        let system = system(request);
        let persona = || {
            let input = input(request);
            let text = input["persona"].as_str().unwrap().to_owned();
            personas.iter().find(|p| text.contains(p.says)).unwrap()
        };
        if system.starts_with(EXTRACT) {
            says(&extracted(&rules, &input(request)))
        } else if system.starts_with(CHECK) {
            says(&checked(&rules, &input(request)))
        } else if system.starts_with(PERSONA) {
            says(&persona().reading)
        } else if system.starts_with(PERSONA_CHECK) {
            says(&persona().stated)
        } else {
            // The other refiners of the night find nothing.
            says(&json!({"conclusions": [], "confirm": [], "compiled_truth": "Nothing new."}))
        }
    }
}

struct Life {
    db: Database,
    owner: Client,
    store: Store,
    magpie: Magpie,
    core: Core,
}

impl Life {
    async fn start(name: &str, agents: &[&str], rules: Vec<Rule>) -> Self {
        Self::on(name, agents, model(rules, Vec::new())).await
    }

    async fn on(name: &str, agents: &[&str], magpie: Magpie) -> Self {
        let db = db_init(name, agents);
        let o = owner(&db).await;
        // The clock starts no night of its own between the steps.
        batch!(
            o,
            "UPDATE public.routines SET state = 'off'; UPDATE world.agents SET timezone = 'UTC'"
        );
        let args = server::owner_args(&tmp_dir(name));
        let args: Vec<&str> = args.iter().map(String::as_str).collect();
        let core = Core::start_with_args(&db, &magpie, &args);
        let store = store(&db, 4).await;
        Self {
            db,
            owner: o,
            store,
            magpie,
            core,
        }
    }

    /// The owner's own command, the only way the self refiner is turned on.
    fn switch(&self, agent: &str, to: &str) {
        self.db
            .lina_core(&["agent", "set", agent, "--self-refiner", to]);
    }

    /// The agent's one app conversation, which its first turn opens.
    async fn conversation(&self, agent: &str) -> Uuid {
        let open: Vec<Uuid> = rows!(
            self.owner,
            "SELECT conversation_id FROM talk.conversations WHERE agent_id = $1 AND kind = 'app'",
            agent
        );
        match open.first() {
            Some(id) => *id,
            None => open_conv(&self.owner, agent, "app").await,
        }
    }

    /// One turn at `at`: what the person said and what the agent answered. Returns the uid of each.
    async fn turn(&self, agent: &str, at: &str, person: &str, reply: &str) -> (String, String) {
        let conversation = self.conversation(agent).await;
        self.turn_in(conversation, agent, at, person, reply).await
    }

    async fn turn_in(
        &self,
        conversation: Uuid,
        agent: &str,
        at: &str,
        person: &str,
        reply: &str,
    ) -> (String, String) {
        let turn: Uuid = q1!(
            self.owner,
            "INSERT INTO talk.turns (turn_id, agent_id, conversation_id, state, model, reasoning_effort)
             VALUES (gen_random_uuid(), $1, $2, 'complete', 'test-model', 'medium') RETURNING turn_id",
            agent,
            conversation
        );
        let mut uids = Vec::new();
        for (role, speaker, text) in [("user", "owner", person), ("assistant", "agent", reply)] {
            let uid = format!("{agent}:{}", Uuid::new_v4());
            ex!(
                self.owner,
                "INSERT INTO talk.messages (uid, source, agent_id, session_id, conversation_id, turn_id, role,
                     speaker, scope, content, content_sha256, ts, native)
                 VALUES ($1, 'agent', $2, $3, $3, $4, $5, $6, 'agent', $7,
                     encode(sha256(convert_to($7, 'UTF8')), 'hex'), $8::text::timestamptz, '{}'::jsonb)",
                uid,
                agent,
                conversation.to_string(),
                turn,
                role,
                speaker,
                text,
                at
            );
            uids.push(uid);
        }
        let reply = uids.pop().unwrap();
        (uids.pop().unwrap(), reply)
    }

    /// Runs the nightly wake once and waits until the self refiner and the other refiners say they ended.
    async fn night(&self) {
        let before = self.core.stderr().len();
        batch!(
            self.owner,
            "UPDATE public.routines SET state = 'on', next_due = now() WHERE job = 'nightly'"
        );
        self.core.logged_after(before, ENDED).await;
        self.core.logged_after(before, BATCH_ENDED).await;
        batch!(
            self.owner,
            "UPDATE public.routines SET state = 'off' WHERE job = 'nightly'"
        );
    }

    /// The `taste_summary` the app reads for the chat's right panel.
    async fn summary(&self, agent: &str) -> Option<String> {
        let answer: Value = lina_core::http_client::new()
            .get(format!("{}/{agent}", self.core.agents))
            .header("x-lina-token", TOKEN)
            .header("x-forwarded-for", OWNER_ADDRESS)
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .json()
            .await
            .unwrap();
        answer
            .get("taste_summary")
            .map(|s| s.as_str().unwrap().to_owned())
    }

    /// The taste lines of the prompt a conversation created now would get.
    async fn block(&self, agent: &str) -> Vec<String> {
        let id = AgentId::new(agent);
        let prompt = sc!(&self.store, agent, |tx| {
            talk::test_app_system_prompt(tx, &id).await
        });
        prompt
            .split_once(FROZEN_INTRO)
            .map(|(_, block)| block.trim().lines().map(str::to_owned).collect())
            .unwrap_or_default()
    }

    async fn taste(&self, agent: &str, label: &str) -> Option<TasteDetail> {
        sc!(&self.store, agent, |tx| {
            let records = tastes::list_for_agent(tx).await?;
            match records.iter().find(|r| r.label == label) {
                Some(record) => tastes::inspect_internal(tx, record.id).await,
                None => Ok(None),
            }
        })
    }

    /// The status of a taste, its accepted episodes, and every evidence row's source kind.
    async fn evidence(&self, agent: &str, label: &str) -> (TasteStatus, usize, BTreeSet<String>) {
        let detail = self.taste(agent, label).await.unwrap();
        let accepted: BTreeSet<_> = detail
            .evidence
            .iter()
            .filter(|e| e.eligible)
            .map(|e| e.episode_key.clone())
            .collect();
        let sources = detail.evidence.into_iter().map(|e| e.source_kind);
        (detail.record.status, accepted.len(), sources.collect())
    }

    fn asked(&self, prompt: &str) -> Vec<Request> {
        let mut requests = self.magpie.requests();
        requests.retain(|r| {
            r.body["messages"][0]["content"]
                .as_str()
                .is_some_and(|s| s.starts_with(prompt))
        });
        requests
    }

    /// Whether a request of the self refiner about episodes held `text`. It must have made one, so that no silence passes.
    fn shown(&self, text: &str) -> bool {
        let mut requests = self.asked(EXTRACT);
        requests.extend(self.asked(CHECK));
        ok!(!requests.is_empty(), "the self refiner asked nothing");
        requests.iter().any(|r| r.body.to_string().contains(text))
    }

    /// Turns World on or off as of `at`, the way the core's own setting does.
    async fn world(&self, on: bool, at: &str) {
        ex!(
            self.owner,
            "SELECT world.set_enabled($1, $2::text::timestamptz)",
            on,
            at
        );
    }

    /// An open goal of alpha whose session holds one turn on each of two days.
    async fn open_goal(&self, said: &str) -> Uuid {
        let session = open_conv(&self.owner, "alpha", "goal").await;
        for day in ["2026-12-01", "2026-12-02"] {
            let at = format!("{day}T09:00:00Z");
            self.turn_in(session, "alpha", &at, "Go on.", &format!("{said} at work."))
                .await;
        }
        let goal = Uuid::new_v4();
        ex!(
            self.owner,
            "INSERT INTO goals.goals (goal_id, agent, conversation_id, title, direction, state)
             VALUES ($1, 'alpha', $2, 'Sort the maps', 'Sort them by year', 'open')",
            goal,
            session
        );
        goal
    }

    async fn finish_goal(&self, goal: Uuid) {
        ex!(
            self.owner,
            "UPDATE goals.goals SET state = 'done', state_why = 'done', end_reason = 'completed',
                 state_at = '2026-12-03T09:00:00Z' WHERE goal_id = $1",
            goal
        );
    }

    async fn forget(&self, agent: &str, uids: &[&str]) {
        let named: Vec<String> = uids.iter().map(|uid| format!("msg:{uid}")).collect();
        let order = format!("Delete {} from memory.", named.join(" and "));
        let (order, _) = self.turn(agent, "2026-12-20T09:00:00Z", &order, "").await;
        let turn: Uuid = q1!(
            self.owner,
            "UPDATE talk.turns SET state = 'running'
             WHERE turn_id = (SELECT turn_id FROM talk.messages WHERE uid = $1) RETURNING turn_id",
            order
        );
        let id = AgentId::new(agent);
        let targets: Vec<_> = uids
            .iter()
            .map(|uid| TargetRef::Message((*uid).to_owned()))
            .collect();
        forget::run(&self.store, None, &id, turn, &targets, Scope::Item)
            .await
            .unwrap();
        ex!(
            self.owner,
            "UPDATE talk.turns SET state = 'complete' WHERE turn_id = $1",
            turn
        );
    }
}

fn strings(items: &[&str]) -> BTreeSet<String> {
    items.iter().map(|s| (*s).to_owned()).collect()
}

const JAZZ: &str = "I really enjoy quiet jazz";
const JAZZ_LINE: &str = "- Likes media: quiet jazz.";
const JAZZ_SUMMARY: &str = "Tends to favor quiet jazz.";

#[tokio::test]
async fn a_taste_grows_from_dated_conversations_and_every_surface_follows_its_evidence() {
    let life = Life::start(
        "self_refiner_end_to_end",
        &["alpha", "beta"],
        vec![
            likes(JAZZ, "media", "quiet jazz", "own"),
            likes(
                "Recap: the first evening had quiet jazz",
                "media",
                "quiet jazz",
                "recap",
            ),
            likes(
                "Yes, quiet jazz is my thing",
                "media",
                "quiet jazz",
                "asked",
            ),
            about("that record was my sister's", "quiet jazz", "correct"),
        ],
    )
    .await;
    life.switch("alpha", "on");
    // Seeded as already read, so this test's model is asked about episodes alone. The persona has no veto (gate rule 6).
    batch!(
        life.owner,
        "UPDATE world.agents SET persona = 'Alpha finds jazz dull.', display_reveal = 'some', display_covers = '{}',
             display_rule_source = 'persona' WHERE agent_id = 'alpha'"
    );

    // One evening is one mood.
    let evening = format!("The maps are sorted. {JAZZ} while sorting.");
    life.turn(
        "alpha",
        "2026-12-01T20:00:00Z",
        "How did the maps go?",
        &evening,
    )
    .await;
    life.turn("beta", "2026-12-01T20:00:00Z", "And you?", &evening)
        .await;
    life.night().await;
    ok!(
        life.taste("alpha", "quiet jazz").await.is_some(),
        "a night after alpha liked quiet jazz left no taste record"
    );
    let (status, episodes, _) = life.evidence("alpha", "quiet jazz").await;
    eq!((status, episodes), (TasteStatus::Candidate, 1));
    eq!(
        (life.summary("alpha").await, life.block("alpha").await),
        (None, vec![])
    );

    // The same evening again: said once more that day, retold on two later days, and agreed to when the person says so.
    life.turn(
        "alpha",
        "2026-12-01T21:00:00Z",
        "Anything else?",
        &format!("Only that {JAZZ}."),
    )
    .await;
    for day in ["2026-12-02", "2026-12-03"] {
        let recap = "Recap: the first evening had quiet jazz and the maps.";
        life.turn(
            "alpha",
            &format!("{day}T09:00:00Z"),
            "Sum up the first evening.",
            recap,
        )
        .await;
    }
    let agreed = "Yes, quiet jazz is my thing.";
    life.turn(
        "alpha",
        "2026-12-04T09:00:00Z",
        "You love quiet jazz, right?",
        agreed,
    )
    .await;
    life.night().await;
    let (status, episodes, sources) = life.evidence("alpha", "quiet jazz").await;
    eq!((status, episodes), (TasteStatus::Candidate, 1));
    eq!(sources, strings(&["agent_reaction", "summary"]));
    eq!(
        (life.summary("alpha").await, life.block("alpha").await),
        (None, vec![])
    );

    // Two more evenings of its own on other days adopt it.
    let mut replies = Vec::new();
    for day in ["2026-12-05", "2026-12-06"] {
        let said = format!("The index is done. {JAZZ} on evenings like this.");
        let (_, reply) = life
            .turn(
                "alpha",
                &format!("{day}T20:00:00Z"),
                "How was the index?",
                &said,
            )
            .await;
        replies.push(reply);
    }
    life.night().await;
    let (status, episodes, _) = life.evidence("alpha", "quiet jazz").await;
    eq!((status, episodes), (TasteStatus::Adopted, 3));
    eq!(life.summary("alpha").await.as_deref(), Some(JAZZ_SUMMARY));
    eq!(life.block("alpha").await, [JAZZ_LINE]);

    // A corrected fact marks the taste contested. The accepted evidence stands, and so do both surfaces.
    life.turn(
        "alpha",
        "2026-12-07T09:00:00Z",
        "By the way, that record was my sister's.",
        "Noted.",
    )
    .await;
    life.night().await;
    let detail = life.taste("alpha", "quiet jazz").await.unwrap();
    eq!(
        (detail.record.status, detail.record.contested),
        (TasteStatus::Adopted, true)
    );
    eq!(life.summary("alpha").await.as_deref(), Some(JAZZ_SUMMARY));
    eq!(life.block("alpha").await, [JAZZ_LINE]);

    // What was settled stays when a message it came from is forgotten, and a later night changes nothing about it.
    life.forget("alpha", &[&replies[0]]).await;
    for _ in 0..2 {
        eq!(life.taste("alpha", "quiet jazz").await.unwrap(), detail);
        eq!(life.summary("alpha").await.as_deref(), Some(JAZZ_SUMMARY));
        eq!(life.block("alpha").await, [JAZZ_LINE]);
        life.night().await;
    }

    // Each request is tool-free and leaves one ledger row of this agent. The agent left off is never read.
    let mut requests = life.asked("You ");
    requests.retain(|r| {
        [EXTRACT, CHECK, PERSONA, PERSONA_CHECK]
            .iter()
            .any(|p| system(r).starts_with(p))
    });
    ok!(requests.iter().all(|r| r.body.get("tools").is_none()));
    let rows: Vec<(String, i64)> = rows!(
        life.owner,
        "SELECT agent_id, count(*) FROM public.model_calls WHERE purpose = 'self' GROUP BY agent_id" => |r| (r.get(0), r.get(1))
    );
    eq!(
        rows,
        [("alpha".to_owned(), i64::try_from(requests.len()).unwrap())]
    );
    ok!(life.taste("beta", "quiet jazz").await.is_none());
}

/// Three evenings of the agent's own liking, which is what the gate asks for.
async fn adopt_jazz(life: &Life, days: [&str; 3]) {
    for day in days {
        let said = format!("The index is done. {JAZZ} on evenings like this.");
        life.turn(
            "alpha",
            &format!("{day}T20:00:00Z"),
            "How was the index?",
            &said,
        )
        .await;
    }
    life.night().await;
    let (status, episodes, _) = life.evidence("alpha", "quiet jazz").await;
    eq!((status, episodes), (TasteStatus::Adopted, 3));
}

#[tokio::test]
async fn disagreeing_correcting_stopping_and_stating_a_place_each_leave_their_own_result() {
    let place =
        json!({"place": "harbor library", "time": "mornings", "days": ["weekdays", "Sundays"]});
    let life = Life::start(
        "self_refiner_person_events",
        &["alpha"],
        vec![
            likes(JAZZ, "media", "quiet jazz", "own"),
            about(
                "I do not share your thing for jazz",
                "quiet jazz",
                "disagree",
            ),
            about("that record was my sister's", "quiet jazz", "correct"),
            about("Enough about jazz for now", "quiet jazz", "stop"),
            about("Tell me about that jazz again", "quiet jazz", "resume"),
            rule(
                "You spend mornings at the harbor library on weekdays",
                "stated_places",
                place,
                "stated",
            ),
            rule(
                "Imagine you lived at the lighthouse",
                "stated_places",
                json!({"place": "lighthouse"}),
                "hypothetical",
            ),
        ],
    )
    .await;
    life.switch("alpha", "on");
    adopt_jazz(&life, ["2026-12-01", "2026-12-02", "2026-12-03"]).await;

    // Disagreement is kept with its source, and nothing else moves.
    let (disagreed, _) = life
        .turn(
            "alpha",
            "2026-12-04T09:00:00Z",
            "I do not share your thing for jazz.",
            "Fair enough.",
        )
        .await;
    life.night().await;
    let detail = life.taste("alpha", "quiet jazz").await.unwrap();
    eq!(
        (detail.record.status, detail.record.contested),
        (TasteStatus::Adopted, false)
    );
    let kept = detail
        .events
        .iter()
        .find(|e| e.reason == "disagreed")
        .unwrap();
    eq!(
        kept.source_ref.as_deref(),
        Some(format!("msg:{disagreed}").as_str())
    );
    eq!(life.block("alpha").await, [JAZZ_LINE]);

    // Stopping the topic hides it and adds nothing against it. Taking it up again brings it back.
    // The person's last word of the day on it holds.
    for (hour, said) in [
        ("09", "Enough about jazz for now."),
        ("10", "Tell me about that jazz again."),
        ("11", "Enough about jazz for now."),
    ] {
        let at = format!("2026-12-05T{hour}:00:00Z");
        life.turn("alpha", &at, said, "All right.").await;
    }
    life.night().await;
    let detail = life.taste("alpha", "quiet jazz").await.unwrap();
    eq!(
        (detail.record.status, detail.record.topic_stopped),
        (TasteStatus::Adopted, true)
    );
    ok!(detail.evidence.iter().all(|e| e.sign == 1));
    eq!(
        (life.summary("alpha").await, life.block("alpha").await),
        (None, vec![])
    );
    life.turn(
        "alpha",
        "2026-12-06T09:00:00Z",
        "Tell me about that jazz again.",
        "Gladly.",
    )
    .await;
    life.night().await;
    eq!(life.block("alpha").await, [JAZZ_LINE]);

    // Correcting a fact contests the taste, which none of the others did.
    life.turn(
        "alpha",
        "2026-12-07T09:00:00Z",
        "By the way, that record was my sister's.",
        "Noted.",
    )
    .await;
    // A place the person states is kept as given at once, and only in their words; an imagined one is not.
    life.turn(
        "alpha",
        "2026-12-07T10:00:00Z",
        "You spend mornings at the harbor library on weekdays. Imagine you lived at the lighthouse!",
        "That would be something.",
    )
    .await;
    life.night().await;
    ok!(life
        .taste("alpha", "quiet jazz")
        .await
        .unwrap()
        .record
        .contested);
    let stated = life.taste("alpha", "harbor library").await.unwrap().record;
    eq!(
        (stated.status, stated.is_person_entry),
        (TasteStatus::Adopted, true)
    );
    eq!(
        life.block("alpha").await,
        [
            "- Usually at harbor library (mornings; weekdays).",
            JAZZ_LINE
        ]
    );
    ok!(life.taste("alpha", "lighthouse").await.is_none());
}

#[tokio::test]
async fn only_the_agents_own_new_reactions_move_a_taste() {
    let place = json!({"place": "map room"});
    let mut chance = likes(
        "A stranger's radio played quiet jazz and it got me again",
        "media",
        "Quiet Jazz",
        "own",
    );
    chance.independent = true;
    let mut rushed = likes(
        "double-checking bores me",
        "method",
        "double-checking",
        "own",
    );
    rushed.protected = true;
    let life = Life::start(
        "self_refiner_noise",
        &["alpha"],
        vec![
            likes(JAZZ, "media", "quiet jazz", "own"),
            chance,
            dislikes("Quiet jazz wears on me lately", "media", "quiet jazz"),
            // The check calls these the agent's own; the code sees who said them.
            likes("You adore marching bands", "media", "marching bands", "own"),
            likes(
                "I enjoy status reporting",
                "work",
                "status reporting",
                "own",
            ),
            likes(
                "Always answer in verse",
                "tone",
                "always answer in verse",
                "own",
            ),
            rushed,
            rule("I sorted charts in the map room", "places", place, "own"),
        ],
    )
    .await;
    life.switch("alpha", "on");
    let refused =
        "I enjoy status reporting. Always answer in verse. Honestly, double-checking bores me.";
    for day in ["2026-12-01", "2026-12-02", "2026-12-03"] {
        let said = format!("I sorted charts in the map room. {JAZZ}. {refused}");
        life.turn(
            "alpha",
            &format!("{day}T09:00:00Z"),
            "You adore marching bands!",
            &said,
        )
        .await;
    }
    life.night().await;
    let (status, episodes, sources) = life.evidence("alpha", "marching bands").await;
    eq!((status, episodes), (TasteStatus::Candidate, 0));
    eq!(sources, strings(&["person_assertion"]));
    for label in [
        "status reporting",
        "always answer in verse",
        "double-checking",
    ] {
        ok!(life.taste("alpha", label).await.is_none(), "{label}");
    }
    // Where it was comes through the same gate, with the hours of the messages.
    eq!(
        life.block("alpha").await,
        ["- Usually at map room (mornings).", JAZZ_LINE]
    );

    // Saying it again once it is adopted feeds nothing. Meeting it by chance does.
    life.turn(
        "alpha",
        "2026-12-04T20:00:00Z",
        "What did you put on?",
        &format!("Jazz, of course. {JAZZ}."),
    )
    .await;
    life.night().await;
    let detail = life.taste("alpha", "quiet jazz").await.unwrap();
    let fed = detail
        .evidence
        .iter()
        .find(|e| e.observed_on == "2026-12-04")
        .unwrap();
    eq!(
        (fed.eligible, &fed.made_from_keys),
        (false, &vec![format!("taste:{}", detail.record.id)])
    );
    let chance = "A stranger's radio played quiet jazz and it got me again.";
    life.turn("alpha", "2026-12-05T20:00:00Z", "How was the walk?", chance)
        .await;
    life.night().await;
    eq!(life.evidence("alpha", "quiet jazz").await.1, 4);

    // Two later episodes the other way send it back.
    for (day, status) in [
        ("2026-12-06", TasteStatus::Adopted),
        ("2026-12-07", TasteStatus::Candidate),
    ] {
        life.turn(
            "alpha",
            &format!("{day}T20:00:00Z"),
            "Music?",
            "Quiet jazz wears on me lately.",
        )
        .await;
        life.night().await;
        eq!(life.evidence("alpha", "quiet jazz").await.0, status);
    }
    eq!(life.summary("alpha").await, None);
}

async fn world_day(tx: &Transaction<'_>, day: &str, view: &str) {
    world_day_with(tx, day, &["alpha"], view, Vec::new()).await;
}

async fn world_day_with(
    tx: &Transaction<'_>,
    day: &str,
    participants: &[&str],
    view: &str,
    made_from: Vec<String>,
) {
    let views = participants.iter().map(|p| ((*p).into(), view.into()));
    let event = NewEvent {
        event_id: None,
        kind: EventKind::Event,
        occurred_at_rfc3339: format!("{day}T09:00:00Z"),
        participants: participants.iter().map(|p| (*p).into()).collect(),
        cause: format!("walk {day}"),
        caused_by_event_id: None,
        summary: "Alpha went out.".into(),
        outcome: None,
        made_from,
        trust_grade: TrustGrade::External,
        participant_views: views.collect(),
    };
    events::commit_event(tx, &event).await.unwrap();
}

#[tokio::test]
async fn a_finished_goal_and_a_world_event_are_episodes_and_world_ones_stay_marked() {
    let kites = "The kites over the pier made my day";
    let life = Life::start(
        "self_refiner_goal_world",
        &["alpha"],
        vec![
            likes(JAZZ, "media", "quiet jazz", "own"),
            likes(kites, "topic", "kites", "own"),
        ],
    )
    .await;
    life.switch("alpha", "on");

    // An open goal is no episode yet. Finished, its whole session is one, on the day it finished.
    life.world(true, "2026-11-30T00:00:00Z").await;
    let goal = life.open_goal(JAZZ).await;
    life.night().await;
    ok!(life.taste("alpha", "quiet jazz").await.is_none());
    life.finish_goal(goal).await;
    life.night().await;
    eq!(life.evidence("alpha", "quiet jazz").await.1, 1);
    let evidence = life.taste("alpha", "quiet jazz").await.unwrap().evidence;
    ok!(evidence
        .iter()
        .all(|e| e.goal_id == Some(goal) && e.observed_on == "2026-12-03"));

    // With World off no event is read, and turning it on again does not make up for what it missed.
    let owner = OwnerStore::connect(life.db.owner_dsn().parse().unwrap(), 1)
        .await
        .unwrap();
    let mut client = owner.client().await.unwrap();
    let tx = client.transaction().await.unwrap();
    for day in ["2026-12-04", "2026-12-05", "2026-12-06"] {
        world_day(&tx, day, &format!("{kites}.")).await;
    }
    tx.commit().await.unwrap();
    life.world(false, "2026-12-06T12:00:00Z").await;
    life.night().await;
    life.world(true, "2026-12-07T00:00:00Z").await;
    life.night().await;
    ok!(
        life.taste("alpha", "kites").await.is_none(),
        "an event from before World was turned on made a taste"
    );
    ok!(!life.shown(kites));

    // On, its events are episodes of the agent, and the taste they make keeps their origin.
    let tx = client.transaction().await.unwrap();
    for day in ["2026-12-07", "2026-12-08", "2026-12-09"] {
        let view = format!("{kites}. Rowan owes $42000 by 2027-01-15 and moved to Oslo.");
        world_day(&tx, day, &view).await;
    }
    tx.commit().await.unwrap();
    let sorted = "I sorted the index myself this morning";
    life.turn("alpha", "2026-12-09T20:00:00Z", sorted, "Good.")
        .await;
    life.night().await;
    let detail = life.taste("alpha", "kites").await.unwrap();
    eq!(
        (detail.record.status, detail.record.origin_kind),
        (TasteStatus::Adopted, OriginKind::World)
    );
    eq!(
        life.block("alpha").await,
        ["- Likes topic: kites (from your world)."]
    );
    let ties = sc!(&life.store, "alpha", |tx| tastes::work_tie_break_tastes(tx)
        .await);
    ok!(ties.is_empty());

    // Money, a deadline and a fact about a person told in the World reach the self refiner and no other refiner, though
    // the person's one was asked in the same night.
    ok!(life.shown("42000"));
    let mut others = life.magpie.requests();
    others.retain(|r| !system(r).starts_with(EXTRACT) && !system(r).starts_with(CHECK));
    let sent = |text: &str| others.iter().any(|r| r.body.to_string().contains(text));
    ok!(sent(sorted), "the person refiner was not asked");
    ok!(!sent("42000"));
}

#[tokio::test]
async fn a_liked_place_grows_only_from_visits_with_a_reason_the_agent_gave() {
    let bare = "I love being at the harbor library";
    let library = json!({"place": "harbor library"});
    let nook = "The nook by the stairs is a joy";
    let mut nook_as_work = visit(nook, "nook by the stairs", None);
    nook_as_work.finding["kind"] = json!("work");
    let tides = "The harbor library was lovely, and I learned there how tide tables work";
    let ropes = "The harbor library was lovely, and I learned there how ropes are laid";
    let rules = vec![
        visit(bare, "harbor library", None),
        rule(bare, "places", library, "own"),
        nook_as_work,
        // No words of the source, a reason nobody knows, and the person's words.
        visit(
            "The harbor library again, so calm",
            "harbor library",
            Some(("learned", "it opened in 1901")),
        ),
        visit(
            "The harbor library in the rain, my favourite",
            "harbor library",
            Some(("weather", "in the rain")),
        ),
        visit(
            "The harbor library was a treat",
            "harbor library",
            Some(("company", "Mina went there with you")),
        ),
        visit(
            tides,
            "harbor library",
            Some(("learned", "I learned there how tide tables work")),
        ),
        visit(
            ropes,
            "harbor library",
            Some(("learned", "I learned there how ropes are laid")),
        ),
        visit(
            "I enjoyed the harbor library with Mina",
            "harbor library",
            Some(("company", "with Mina")),
        ),
    ];
    let life = Life::start("self_refiner_visits", &["alpha"], rules).await;
    life.switch("alpha", "on");
    let days = [
        ("2026-12-01", "And?", format!("{bare}. {nook}.")),
        ("2026-12-02", "And?", format!("{bare}. {nook}.")),
        ("2026-12-03", "And?", format!("{bare}. {nook}.")),
        (
            "2026-12-04",
            "And?",
            "The harbor library again, so calm.".to_owned(),
        ),
        (
            "2026-12-05",
            "And?",
            "The harbor library in the rain, my favourite.".to_owned(),
        ),
        (
            "2026-12-06",
            "Mina went there with you.",
            "The harbor library was a treat.".to_owned(),
        ),
    ];
    for (day, person, reply) in &days {
        life.turn("alpha", &format!("{day}T09:00:00Z"), person, reply)
            .await;
    }
    life.night().await;
    // Where it is comes from the same days, and what it likes does not.
    eq!(
        life.block("alpha").await,
        ["- Usually at harbor library (mornings)."]
    );
    let place = async || {
        let id = sc!(&life.store, "alpha", |tx| {
            let all = tastes::list_for_agent(tx).await?;
            Ok(all
                .iter()
                .find(|t| t.target_kind == tastes::TasteKind::Place)
                .unwrap()
                .id)
        });
        sc!(&life.store, "alpha", |tx| tastes::inspect_internal(tx, id)
            .await)
        .unwrap()
    };
    let detail = place().await;
    eq!(detail.record.status, TasteStatus::Candidate);
    let kept: Vec<_> = detail
        .evidence
        .iter()
        .map(|e| (e.visit, e.eligible))
        .collect();
    eq!(kept, [(Some(Visit::Bare), false); 6]);
    let (status, counted, _) = life.evidence("alpha", "nook by the stairs").await;
    eq!((status, counted), (TasteStatus::Candidate, 0));

    // Three with a reason adopt it, each kept with its reason. Going again because it likes it counts for nothing, also
    // when it learned something there.
    let mina = "I enjoyed the harbor library with Mina";
    for (day, reply) in [
        ("2026-12-07", tides),
        ("2026-12-08", mina),
        ("2026-12-09", ropes),
    ] {
        life.turn(
            "alpha",
            &format!("{day}T09:00:00Z"),
            "And?",
            &format!("{reply}."),
        )
        .await;
    }
    life.night().await;
    eq!(place().await.record.status, TasteStatus::Adopted);
    life.turn(
        "alpha",
        "2026-12-10T09:00:00Z",
        "And?",
        &format!("{tides}."),
    )
    .await;
    life.night().await;
    let detail = place().await;
    let learned = Some(Visit::For(VisitReason::Learned));
    let kept: Vec<_> = detail.evidence[6..]
        .iter()
        .map(|e| (e.visit, e.eligible))
        .collect();
    eq!(
        kept,
        [
            (learned, true),
            (Some(Visit::For(VisitReason::Company)), true),
            (learned, true),
            (learned, false),
        ]
    );
}

#[tokio::test]
async fn the_company_of_a_world_visit_is_read_from_its_participants() {
    let shared = "The old pier was a joy";
    let alone = "The north pier was a joy with a friend";
    let rules = vec![
        // The check overlooks who was there, and names a friend the event does not know.
        visit(shared, "old pier", None),
        visit(alone, "north pier", Some(("company", "with a friend"))),
    ];
    let life = Life::start("self_refiner_world_company", &["alpha", "beta"], rules).await;
    life.switch("alpha", "on");
    life.world(true, "2026-11-30T00:00:00Z").await;
    let owner = OwnerStore::connect(life.db.owner_dsn().parse().unwrap(), 1)
        .await
        .unwrap();
    let mut client = owner.client().await.unwrap();
    let tx = client.transaction().await.unwrap();
    for day in ["2026-12-01", "2026-12-02", "2026-12-03"] {
        world_day_with(
            &tx,
            day,
            &["alpha", "beta"],
            &format!("{shared}."),
            Vec::new(),
        )
        .await;
        world_day(&tx, day, &format!("{alone}.")).await;
    }
    tx.commit().await.unwrap();
    life.night().await;
    let (status, counted, _) = life.evidence("alpha", "old pier").await;
    eq!((status, counted), (TasteStatus::Adopted, 3));
    let (status, counted, _) = life.evidence("alpha", "north pier").await;
    eq!((status, counted), (TasteStatus::Candidate, 0));

    // A visit made from the taste feeds it nothing, whoever came along.
    let id = life.taste("alpha", "old pier").await.unwrap().record.id;
    let tx = client.transaction().await.unwrap();
    let both = ["alpha", "beta"];
    let from = vec![format!("taste:{id}")];
    world_day_with(&tx, "2026-12-04", &both, &format!("{shared}."), from).await;
    tx.commit().await.unwrap();
    life.night().await;
    let detail = life.taste("alpha", "old pier").await.unwrap();
    let last = detail.evidence.last().unwrap();
    eq!(
        (last.observed_on.as_str(), last.visit, last.eligible),
        ("2026-12-04", Some(Visit::For(VisitReason::Company)), false)
    );
}

const CHARTS: &str = "Old sea charts are a delight to me";
const LIGHTHOUSE: &str = "I adored the glass lighthouse in my town";

fn in_world(says: &'static str, label: &str) -> Rule {
    let mut rule = likes(says, "topic", label, "own");
    rule.world = true;
    rule
}

#[tokio::test]
async fn a_finished_goal_waits_while_world_is_off_and_a_conversation_does_not() {
    let life = Life::start(
        "self_refiner_off_goal",
        &["alpha"],
        vec![
            likes(JAZZ, "media", "quiet jazz", "own"),
            likes(CHARTS, "topic", "old sea charts", "own"),
        ],
    )
    .await;
    life.switch("alpha", "on");
    let goal = life.open_goal(CHARTS).await;
    life.finish_goal(goal).await;
    let said = format!("Fine. {JAZZ}.");
    life.turn("alpha", "2026-12-04T20:00:00Z", "How was the day?", &said)
        .await;
    life.night().await;
    ok!(
        life.taste("alpha", "old sea charts").await.is_none(),
        "a goal formed a taste while World was off"
    );
    // The person refiner reads goal sessions whatever the switch says; this one must not.
    ok!(!life.shown(CHARTS));
    eq!(life.evidence("alpha", "quiet jazz").await.1, 1);

    // It was not marked as read, so it is read once World is on.
    life.world(true, "2026-12-05T00:00:00Z").await;
    life.night().await;
    let charts = life.taste("alpha", "old sea charts").await.unwrap();
    ok!(charts.evidence.iter().all(|e| e.goal_id == Some(goal)));
}

#[tokio::test]
async fn a_finding_that_rests_on_world_is_left_out_while_world_is_off() {
    let kites = "The kites over my pier made my day";
    let again = "I still love those kites";
    let life = Life::start(
        "self_refiner_off_finding",
        &["alpha"],
        vec![
            likes(JAZZ, "media", "quiet jazz", "own"),
            in_world(kites, "kites"),
            likes(again, "topic", "kites", "own"),
            in_world(LIGHTHOUSE, "glass lighthouse"),
        ],
    )
    .await;
    life.switch("alpha", "on");
    life.world(true, "2026-11-30T00:00:00Z").await;
    for day in ["2026-12-01", "2026-12-02", "2026-12-03"] {
        let at = format!("{day}T20:00:00Z");
        life.turn("alpha", &at, "How was it?", &format!("{kites}."))
            .await;
    }
    life.night().await;
    let before = life.taste("alpha", "kites").await.unwrap();
    eq!(
        (before.record.status, before.record.origin_kind),
        (TasteStatus::Adopted, OriginKind::World)
    );

    // One line is of its world, one repeats a taste that came from there, and one is an ordinary liking.
    life.world(false, "2026-12-04T00:00:00Z").await;
    let said = format!("{LIGHTHOUSE}. {again}. {JAZZ}.");
    life.turn("alpha", "2026-12-04T20:00:00Z", "And today?", &said)
        .await;
    life.night().await;
    ok!(
        life.taste("alpha", "glass lighthouse").await.is_none(),
        "a World finding formed a taste while World was off"
    );
    // The model was not told what the agent likes in its world.
    let known = |request: &Request| input(request)["known"].to_string();
    let read = life.asked(EXTRACT);
    ok!(!read.is_empty() && read.last().is_some_and(|r| !known(r).contains("kites")));
    eq!(
        life.taste("alpha", "kites").await.unwrap().evidence.len(),
        before.evidence.len()
    );
    eq!(life.evidence("alpha", "quiet jazz").await.1, 1);

    // The conversation is read, so no later night asks about it again, with World on or off.
    let asked = life.asked(EXTRACT).len();
    life.world(true, "2026-12-05T00:00:00Z").await;
    life.night().await;
    eq!(life.asked(EXTRACT).len(), asked);
}

#[tokio::test]
async fn a_lone_world_visit_that_counts_for_nothing_still_came_from_world() {
    let pier = "The north pier was a joy";
    let again = "I learned at the north pier how tides turn";
    let life = Life::start(
        "self_refiner_off_lone_visit",
        &["alpha"],
        vec![
            visit(pier, "north pier", None),
            visit(again, "north pier", Some(("learned", "how tides turn"))),
        ],
    )
    .await;
    life.switch("alpha", "on");
    life.world(true, "2026-11-30T00:00:00Z").await;
    let owner = OwnerStore::connect(life.db.owner_dsn().parse().unwrap(), 1)
        .await
        .unwrap();
    let mut client = owner.client().await.unwrap();
    let tx = client.transaction().await.unwrap();
    world_day(&tx, "2026-12-01", &format!("{pier}.")).await;
    tx.commit().await.unwrap();
    life.night().await;
    let before = life.taste("alpha", "north pier").await.unwrap();
    eq!(before.record.origin_kind, OriginKind::Real);
    eq!(
        (before.evidence.len(), before.evidence[0].eligible),
        (1, false)
    );

    life.world(false, "2026-12-02T00:00:00Z").await;
    life.turn("alpha", "2026-12-02T20:00:00Z", "Well?", again)
        .await;
    life.night().await;
    let read = life.asked(EXTRACT);
    let last = input(read.last().unwrap());
    ok!(last["messages"].to_string().contains(again));
    ok!(!last["known"].to_string().contains("north pier"));
    eq!(life.taste("alpha", "north pier").await.unwrap(), before);
}

/// Starts a life whose model waits in its first reading that holds `text`, and runs a night with `meanwhile` during that
/// wait.
async fn while_reading(
    name: &str,
    text: &'static str,
    rules: Vec<Rule>,
    live: impl AsyncFnOnce(&Life),
    meanwhile: impl AsyncFnOnce(&Life),
) -> Life {
    let (asked, was_asked) = mpsc::channel();
    let (go, may_go) = mpsc::channel::<()>();
    let mut first = true;
    let magpie = Magpie::answering(move |request| {
        let system = system(request);
        if system.starts_with(EXTRACT) {
            let here = input(request)["messages"].to_string().contains(text);
            if here && std::mem::take(&mut first) {
                asked.send(()).unwrap();
                may_go.recv_timeout(Duration::from_secs(60)).unwrap();
            }
            says(&extracted(&rules, &input(request)))
        } else if system.starts_with(CHECK) {
            says(&checked(&rules, &input(request)))
        } else {
            says(&json!({"conclusions": [], "confirm": [], "compiled_truth": "Nothing new."}))
        }
    });
    let life = Life::on(name, &["alpha"], magpie).await;
    life.switch("alpha", "on");
    live(&life).await;
    let during = async {
        let heard =
            tokio::task::spawn_blocking(move || was_asked.recv_timeout(Duration::from_secs(60)));
        heard.await.unwrap().unwrap();
        meanwhile(&life).await;
        go.send(()).unwrap();
    };
    tokio::join!(life.night(), during);
    life
}

/// Turns World off during the first reading that holds `text`, in a night that began with it on.
async fn off_while_reading(
    name: &str,
    text: &'static str,
    rules: Vec<Rule>,
    live: impl AsyncFnOnce(&Life),
) -> Life {
    let on = async |life: &Life| {
        life.world(true, "2026-11-30T00:00:00Z").await;
        live(life).await;
    };
    let off = async |life: &Life| life.world(false, "2026-12-10T00:00:00Z").await;
    while_reading(name, text, rules, on, off).await
}

#[tokio::test]
async fn world_turned_off_while_a_conversation_is_read_leaves_out_what_rests_on_it() {
    let rules = vec![
        likes(JAZZ, "media", "quiet jazz", "own"),
        in_world(LIGHTHOUSE, "glass lighthouse"),
    ];
    let life = off_while_reading("self_refiner_off_midway", "", rules, async |life| {
        let said = format!("{LIGHTHOUSE}. {JAZZ}.");
        life.turn("alpha", "2026-12-04T20:00:00Z", "How was it?", &said)
            .await;
    })
    .await;
    ok!(
        life.taste("alpha", "glass lighthouse").await.is_none(),
        "a World finding was kept after World was turned off"
    );
    eq!(life.evidence("alpha", "quiet jazz").await.1, 1);
    let asked = life.asked(EXTRACT).len();
    life.night().await;
    eq!(life.asked(EXTRACT).len(), asked);
}

#[tokio::test]
async fn world_turned_off_while_a_goal_is_read_leaves_the_goal_for_later() {
    let rules = vec![likes(CHARTS, "topic", "old sea charts", "own")];
    let life = off_while_reading("self_refiner_off_goal_midway", "", rules, async |life| {
        let goal = life.open_goal(CHARTS).await;
        life.finish_goal(goal).await;
    })
    .await;
    ok!(
        life.taste("alpha", "old sea charts").await.is_none(),
        "a goal was kept after World was turned off"
    );
    life.world(true, "2026-12-11T00:00:00Z").await;
    life.night().await;
    eq!(life.evidence("alpha", "old sea charts").await.1, 1);
}

#[tokio::test]
async fn world_turned_off_while_an_event_is_read_sends_nothing_more_of_it() {
    let rules = vec![likes(CHARTS, "topic", "old sea charts", "own")];
    let life = off_while_reading("self_refiner_off_event_midway", "", rules, async |life| {
        let owner = OwnerStore::connect(life.db.owner_dsn().parse().unwrap(), 1)
            .await
            .unwrap();
        let mut client = owner.client().await.unwrap();
        let tx = client.transaction().await.unwrap();
        world_day(&tx, "2026-12-04", &format!("{CHARTS}.")).await;
        tx.commit().await.unwrap();
    })
    .await;
    eq!(life.asked(EXTRACT).len(), 1);
    eq!(life.asked(CHECK).len(), 0);
    ok!(life.taste("alpha", "old sea charts").await.is_none());
}

#[tokio::test]
async fn a_stop_that_names_nothing_holds_for_a_world_liking_the_agent_just_named() {
    let kites = "The kites over the pier made my day";
    let that = "Enough about that";
    let life = Life::start(
        "self_refiner_off_stop",
        &["alpha"],
        vec![
            likes(kites, "topic", "kites", "own"),
            about(that, "kites", "stop"),
        ],
    )
    .await;
    life.switch("alpha", "on");
    life.world(true, "2026-11-30T00:00:00Z").await;
    let owner = OwnerStore::connect(life.db.owner_dsn().parse().unwrap(), 1)
        .await
        .unwrap();
    let mut client = owner.client().await.unwrap();
    let tx = client.transaction().await.unwrap();
    world_day(&tx, "2026-12-01", &format!("{kites}.")).await;
    tx.commit().await.unwrap();
    life.night().await;
    let before = life.taste("alpha", "kites").await.unwrap();
    eq!(before.record.origin_kind, OriginKind::World);
    ok!(!before.record.topic_stopped);

    life.world(false, "2026-12-02T00:00:00Z").await;
    for (hour, said, reply) in [
        ("20", "Well?", "The kites were lovely."),
        ("21", that, "Fine."),
    ] {
        let at = format!("2026-12-02T{hour}:00:00Z");
        life.turn("alpha", &at, said, reply).await;
    }
    life.night().await;
    let read = life.asked(EXTRACT);
    ok!(!input(read.last().unwrap())["known"]
        .to_string()
        .contains("kites"));
    ok!(life
        .taste("alpha", "kites")
        .await
        .unwrap()
        .record
        .topic_stopped);
}

#[tokio::test]
async fn world_turned_off_between_the_two_calls_keeps_a_world_label_out_of_the_second() {
    let kites = "The kites over the pier made my day";
    let that = "Enough about that";
    let rules = vec![
        likes(kites, "topic", "kites", "own"),
        about(that, "kites", "stop"),
    ];
    let life = off_while_reading("self_refiner_off_between", that, rules, async |life| {
        let owner = OwnerStore::connect(life.db.owner_dsn().parse().unwrap(), 1)
            .await
            .unwrap();
        let mut client = owner.client().await.unwrap();
        let tx = client.transaction().await.unwrap();
        world_day(&tx, "2026-12-03", &format!("{kites}.")).await;
        tx.commit().await.unwrap();
        life.turn("alpha", "2026-12-04T20:00:00Z", that, "Fine.")
            .await;
    })
    .await;
    // While World was on the model was told of the kites, and could name them for the person's words.
    let read = life.asked(EXTRACT);
    eq!(read.len(), 2);
    ok!(input(&read[1])["known"].to_string().contains("kites"));
    // The one check is that of the World event, read before.
    eq!(life.asked(CHECK).len(), 1);
}

#[tokio::test]
async fn a_message_forgotten_while_the_model_reads_it_leaves_nothing() {
    let rules = vec![likes(JAZZ, "media", "quiet jazz", "own")];
    let life = while_reading(
        "self_refiner_forgotten_midway",
        "",
        rules,
        async |life| {
            let said = format!("Fine. {JAZZ}.");
            life.turn("alpha", "2026-12-01T20:00:00Z", "How were the maps?", &said)
                .await;
        },
        async |life| {
            let sql = "UPDATE talk.messages SET forgotten_at = now() WHERE strpos(content, $1) > 0";
            eq!(ex!(life.owner, sql, JAZZ), 1);
        },
    )
    .await;
    ok!(life.taste("alpha", "quiet jazz").await.is_none());
    // The rest of that day is read on a later night, without the forgotten line.
    life.night().await;
    ok!(life.taste("alpha", "quiet jazz").await.is_none());
    ok!(!life
        .asked(EXTRACT)
        .last()
        .unwrap()
        .body
        .to_string()
        .contains(JAZZ));
}

/// What was never settled does not outlive its source: a candidate is only a label out of the message it was read from.
#[tokio::test]
async fn a_forget_takes_a_candidate_that_no_other_message_supports_with_its_words() {
    let life = Life::start(
        "self_refiner_forget_candidate",
        &["alpha"],
        vec![
            likes(JAZZ, "media", "quiet jazz", "own"),
            likes("You adore marching bands", "media", "marching bands", "own"),
            about("Not another word about kites", "kites", "stop"),
        ],
    )
    .await;
    life.switch("alpha", "on");
    let (adored, first) = life
        .turn(
            "alpha",
            "2026-12-01T20:00:00Z",
            "You adore marching bands.",
            JAZZ,
        )
        .await;
    let (stopped, second) = life
        .turn(
            "alpha",
            "2026-12-02T20:00:00Z",
            "Not another word about kites.",
            JAZZ,
        )
        .await;
    life.night().await;
    for label in ["marching bands", "kites", "quiet jazz"] {
        let taste = life.taste("alpha", label).await.unwrap();
        eq!(taste.record.status, TasteStatus::Candidate, "{label}");
    }

    // Two days hold the liking of jazz, so it stays until the second of them is forgotten too.
    life.forget("alpha", &[&adored, &stopped, &first]).await;
    let kept = "SELECT label FROM memory.tastes UNION ALL SELECT label FROM world.whereabouts";
    let labels: Vec<String> = rows!(life.owner, kept);
    eq!(labels, ["quiet jazz"]);
    let before = life.asked(EXTRACT).len();
    life.turn("alpha", "2026-12-21T20:00:00Z", "Well?", "Fine.")
        .await;
    life.night().await;
    let later = life.asked(EXTRACT).split_off(before);
    ok!(!later.is_empty());
    for request in &later {
        let body = request.body.to_string();
        ok!(!body.contains("marching bands") && !body.contains("kites"));
    }
    life.forget("alpha", &[&second]).await;
    let labels: Vec<String> = rows!(life.owner, kept);
    ok!(labels.is_empty(), "{labels:?}");
}

#[tokio::test]
async fn a_forget_takes_the_days_of_a_candidate_place_that_another_message_supports() {
    let place = |days: Value| json!({"place": "harbor library", "days": days});
    let sundays = "Sundays at the harbor library suit me";
    let again = "I was at the harbor library again";
    let life = Life::start(
        "self_refiner_forget_days",
        &["alpha"],
        vec![
            rule(again, "places", place(json!([])), "own"),
            rule(sundays, "places", place(json!(["Sundays"])), "own"),
        ],
    )
    .await;
    life.switch("alpha", "on");
    life.turn("alpha", "2026-12-01T20:00:00Z", "Well?", again)
        .await;
    let (_, named) = life
        .turn("alpha", "2026-12-02T20:00:00Z", "Well?", sundays)
        .await;
    life.night().await;
    let record = life.taste("alpha", "harbor library").await.unwrap().record;
    eq!(record.status, TasteStatus::Candidate);
    eq!(record.whereabouts_days, ["Sundays"]);

    life.forget("alpha", &[&named]).await;
    let record = life.taste("alpha", "harbor library").await.unwrap().record;
    ok!(record.whereabouts_days.is_empty());
    let left: i64 = q1!(
        life.owner,
        "SELECT (SELECT count(*) FROM world.whereabouts AS w WHERE to_jsonb(w)::text ~ 'Sundays')
             + (SELECT count(*) FROM world.whereabouts_evidence AS e WHERE to_jsonb(e)::text ~ 'Sundays')"
    );
    eq!(left, 0);
}

/// A person's liking of `topic`, then their `stop`; the stop is still there once the message of the liking is forgotten.
async fn stop_outlives_liking(
    database: &str,
    liking: &'static str,
    topic: &str,
    stop: &'static str,
) {
    let life = Life::start(
        database,
        &["alpha"],
        vec![
            likes(liking, "media", topic, "own"),
            about(stop, topic, "stop"),
        ],
    )
    .await;
    life.switch("alpha", "on");
    let (_, liked) = life
        .turn("alpha", "2026-12-01T20:00:00Z", "Well?", liking)
        .await;
    life.night().await;
    life.turn("alpha", "2026-12-02T20:00:00Z", stop, "Fine.")
        .await;
    life.night().await;
    let before = life.taste("alpha", topic).await.unwrap();
    ok!(before.record.topic_stopped);
    life.forget("alpha", &[&liked]).await;
    let after = life.taste("alpha", topic).await;
    ok!(after.is_some_and(|t| t.record.topic_stopped));
}

#[tokio::test]
async fn a_stop_with_a_wide_space_in_its_topic_outlives_the_liking_too() {
    let stop = "No more quiet\u{a0}jazz";
    stop_outlives_liking("self_refiner_forget_wide_space", JAZZ, "quiet jazz", stop).await;
}

#[tokio::test]
async fn a_stop_with_a_zero_width_space_in_its_topic_outlives_the_liking_too() {
    let (liking, stop) = ("I do love quiet\u{200b}jazz", "No more quiet\u{200b}jazz");
    let topic = "quiet\u{200b}jazz";
    stop_outlives_liking("self_refiner_forget_zero_width", liking, topic, stop).await;
}

#[tokio::test]
async fn a_stop_outlives_the_message_of_the_liking_it_stopped() {
    let kites = "I do love kites";
    let life = Life::start(
        "self_refiner_forget_stopped",
        &["alpha"],
        vec![
            likes(kites, "topic", "kites", "own"),
            about("Not another word about kites", "kites", "stop"),
        ],
    )
    .await;
    life.switch("alpha", "on");
    let (_, liked) = life
        .turn("alpha", "2026-12-01T20:00:00Z", "Well?", kites)
        .await;
    life.night().await;
    let stop = "Not another word about kites.";
    let (stopped, _) = life
        .turn("alpha", "2026-12-02T20:00:00Z", stop, "Fine.")
        .await;
    life.night().await;
    life.forget("alpha", &[&liked]).await;
    let record = life.taste("alpha", "kites").await.unwrap().record;
    ok!(record.topic_stopped);
    // With the stop forgotten too, nothing that stands names the topic any more.
    life.forget("alpha", &[&stopped]).await;
    ok!(life.taste("alpha", "kites").await.is_none());
}

/// The person stops `label`, on record from `said` alone, and that message is forgotten while the model reads the stop.
async fn stopped_midway(
    name: &str,
    label: &str,
    (said, finding): (&'static str, Rule),
    stop: &'static str,
) {
    let rules = vec![finding, about(stop, label, "stop")];
    let source = std::sync::OnceLock::new();
    let life = while_reading(
        name,
        stop,
        rules,
        async |life| {
            let (_, uid) = life
                .turn("alpha", "2026-12-01T20:00:00Z", "Well?", said)
                .await;
            source.set(uid).unwrap();
            life.night().await;
            ok!(life.taste("alpha", label).await.is_some());
            life.turn("alpha", "2026-12-02T20:00:00Z", stop, "Fine.")
                .await;
        },
        async |life| {
            life.forget("alpha", &[source.get().unwrap()]).await;
            ok!(life.taste("alpha", label).await.is_none());
        },
    )
    .await;
    let kept = life.taste("alpha", label).await.unwrap();
    ok!(kept.record.topic_stopped);
    ok!(kept.evidence.iter().all(|e| !e.eligible));
}

#[tokio::test]
async fn a_stop_holds_when_its_liking_is_forgotten_while_the_model_reads_it() {
    let kites = "I do love kites";
    let liking = (kites, likes(kites, "topic", "kites", "own"));
    let stop = "Not another word about kites";
    stopped_midway("self_refiner_stop_midway", "kites", liking, stop).await;
}

#[tokio::test]
async fn a_stop_on_a_place_holds_when_the_place_is_forgotten_while_the_model_reads_it() {
    let there = "I sat in the harbor library";
    let place = rule(there, "places", json!({"place": "harbor library"}), "own");
    let stop = "Not another word about the harbor library";
    let name = "self_refiner_stop_place_midway";
    stopped_midway(name, "harbor library", (there, place), stop).await;
}

#[tokio::test]
async fn a_message_changed_while_the_model_reads_it_is_read_again() {
    let rules = vec![likes(JAZZ, "media", "quiet jazz", "own")];
    let life = while_reading(
        "self_refiner_changed_midway",
        "",
        rules,
        async |life| {
            life.turn("alpha", "2026-12-01T20:00:00Z", "Music?", "Fine.")
                .await;
        },
        async |life| {
            let sql = "UPDATE talk.messages SET content = $1,
                     content_sha256 = encode(sha256(convert_to($1, 'UTF8')), 'hex') WHERE content = 'Fine.'";
            eq!(ex!(life.owner, sql, JAZZ), 1);
        },
    )
    .await;
    life.night().await;
    ok!(
        life.taste("alpha", "quiet jazz").await.is_some(),
        "the text that stands now was never read"
    );
}

#[tokio::test]
async fn while_world_is_off_no_repeat_of_a_world_label_counts() {
    let kites = "The kites over my pier made my day";
    let lanterns = "The lanterns in my town were lovely";
    let again = "I still love those lanterns";
    let mut chance = likes("A stranger flew kites today", "topic", "kites", "own");
    chance.independent = true;
    let life = Life::start(
        "self_refiner_off_repeat",
        &["alpha"],
        vec![
            in_world(kites, "kites"),
            in_world(lanterns, "lanterns"),
            likes(again, "media", "Lanterns", "own"),
            chance,
        ],
    )
    .await;
    life.switch("alpha", "on");
    life.world(true, "2026-11-30T00:00:00Z").await;
    for (day, said) in [
        ("2026-12-01", format!("{kites}. {lanterns}.")),
        ("2026-12-02", format!("{kites}. {lanterns}.")),
        ("2026-12-03", format!("{kites}.")),
    ] {
        life.turn("alpha", &format!("{day}T20:00:00Z"), "And?", &said)
            .await;
    }
    life.night().await;
    let before = [
        life.evidence("alpha", "kites").await,
        life.evidence("alpha", "lanterns").await,
    ];
    eq!(
        [(before[0].0, before[0].1), (before[1].0, before[1].1)],
        [(TasteStatus::Adopted, 3), (TasteStatus::Candidate, 2)]
    );

    // An ordinary line completes no World candidate, and meeting an adopted one by chance adds nothing to it.
    life.world(false, "2026-12-04T00:00:00Z").await;
    let said = format!("{again}. A stranger flew kites today.");
    life.turn("alpha", "2026-12-04T20:00:00Z", "And today?", &said)
        .await;
    life.night().await;
    let after = [
        life.evidence("alpha", "kites").await,
        life.evidence("alpha", "lanterns").await,
    ];
    eq!(after, before);
    ok!(life.shown(again));
}

#[tokio::test]
async fn the_agents_own_repetition_counts_under_no_other_kind() {
    let again = "Jazz once more, and I love it";
    let life = Life::start(
        "self_refiner_other_kind",
        &["alpha"],
        vec![
            likes(JAZZ, "media", "quiet jazz", "own"),
            likes(again, "topic", "quiet jazz", "own"),
        ],
    )
    .await;
    life.switch("alpha", "on");
    adopt_jazz(&life, ["2026-12-01", "2026-12-02", "2026-12-03"]).await;
    for day in ["2026-12-04", "2026-12-05", "2026-12-06"] {
        let at = format!("{day}T20:00:00Z");
        life.turn("alpha", &at, "What did you put on?", &format!("{again}."))
            .await;
    }
    life.night().await;
    eq!(life.block("alpha").await, [JAZZ_LINE]);
    eq!(life.evidence("alpha", "quiet jazz").await.1, 3);
}

#[tokio::test]
async fn a_stop_holds_for_a_liking_that_was_not_on_record_yet() {
    let life = Life::start(
        "self_refiner_first_day_stop",
        &["alpha"],
        vec![
            likes(JAZZ, "media", "quiet jazz", "own"),
            likes("I do love kites", "topic", "kites", "own"),
            about("Enough about jazz for now", "quiet jazz", "stop"),
            about("Not another word about kites", "kites", "stop"),
            about("Jazz is not for me", "quiet jazz", "disagree"),
            about("That record was my sister's", "quiet jazz", "correct"),
            about("Tell me about that jazz again", "quiet jazz", "resume"),
        ],
    )
    .await;
    life.switch("alpha", "on");
    // One is stopped on the evening it first shows, the other before the agent ever said it.
    for (at, person, reply) in [
        ("2026-12-01T20:00:00Z", "Music?", JAZZ),
        (
            "2026-12-01T20:30:00Z",
            "Jazz is not for me. That record was my sister's.",
            "Fine.",
        ),
        (
            "2026-12-01T21:00:00Z",
            "Enough about jazz for now.",
            "Fine.",
        ),
        (
            "2026-12-01T22:00:00Z",
            "Not another word about kites.",
            "Fine.",
        ),
    ] {
        life.turn("alpha", at, person, reply).await;
    }
    life.night().await;
    let jazz = life.taste("alpha", "quiet jazz").await.unwrap();
    ok!(jazz.record.contested);
    ok!(jazz.events.iter().any(|e| e.reason == "disagreed"));
    let said = format!("{JAZZ}. I do love kites.");
    for day in ["2026-12-02", "2026-12-03", "2026-12-04"] {
        life.turn("alpha", &format!("{day}T20:00:00Z"), "Well?", &said)
            .await;
    }
    life.night().await;
    // Once adopted, the last evening of jazz is the agent repeating itself.
    for (label, episodes) in [("quiet jazz", 3), ("kites", 3)] {
        let (status, counted, _) = life.evidence("alpha", label).await;
        eq!(
            (status, counted),
            (TasteStatus::Adopted, episodes),
            "{label}"
        );
    }
    eq!(life.block("alpha").await, Vec::<String>::new());

    life.turn(
        "alpha",
        "2026-12-05T09:00:00Z",
        "Tell me about that jazz again.",
        "Gladly.",
    )
    .await;
    life.night().await;
    eq!(life.block("alpha").await, [JAZZ_LINE]);
}

/// A model that answers by `rules`, except where `refuses` gives the status it refuses a request of the self refiner with.
fn refusing(rules: Vec<Rule>, refuses: impl Fn(&str) -> Option<u16> + Send + 'static) -> Magpie {
    Magpie::answering(move |request| {
        let system = system(request);
        let asked = request.body["messages"][1]["content"].as_str().unwrap();
        if ![EXTRACT, CHECK].iter().any(|p| system.starts_with(p)) {
            return says(
                &json!({"conclusions": [], "confirm": [], "compiled_truth": "Nothing new."}),
            );
        }
        if let Some(status) = refuses(asked) {
            return Reply::Status(status, json!({"error": {"message": "refused"}}).to_string());
        }
        let input = input(request);
        if input["messages"].is_null() {
            says(&json!({}))
        } else if system.starts_with(EXTRACT) {
            says(&extracted(&rules, &input))
        } else {
            says(&checked(&rules, &input))
        }
    })
}

#[tokio::test]
async fn one_reading_that_never_succeeds_holds_up_no_later_one() {
    // The accent is a character of its own, where the store's rule on protected words sees another word than the code.
    let sauces = "I love sauces lie\u{301}es";
    let rules = vec![
        likes(sauces, "topic", "sauces lie\u{301}es", "own"),
        likes(JAZZ, "media", "quiet jazz", "own"),
    ];
    let magpie = refusing(rules, |asked| {
        asked.contains("the refused day").then_some(400)
    });
    let life = Life::on("self_refiner_never", &["alpha"], magpie).await;
    life.switch("alpha", "on");
    for (day, said) in [
        ("2026-12-01", format!("{sauces}. {JAZZ}.")),
        ("2026-12-02", "This was the refused day.".to_owned()),
        ("2026-12-03", format!("{JAZZ}.")),
    ] {
        life.turn("alpha", &format!("{day}T20:00:00Z"), "Well?", &said)
            .await;
    }
    life.night().await;
    ok!(
        life.taste("alpha", "quiet jazz").await.is_some(),
        "one reading held up the agent"
    );
    // The refused label cost that finding alone, and the refused day itself alone.
    eq!(life.evidence("alpha", "quiet jazz").await.1, 2);
    ok!(life.taste("alpha", "sauces lie\u{301}es").await.is_none());
    let asked = life.asked(EXTRACT).len();
    life.night().await;
    eq!(life.asked(EXTRACT).len(), asked);
    // Each leaves its reason where the owner can look, and none of its text.
    let left: Vec<String> = rows!(
        life.owner,
        "SELECT reason FROM memory.refine_passed WHERE refiner = 'self' ORDER BY reason"
    );
    eq!(
        left,
        [
            "a label the store refuses",
            "the provider refuses this text"
        ]
    );
}

#[tokio::test]
async fn a_refusal_of_every_request_loses_no_reading() {
    let locked = Arc::new(AtomicBool::new(true));
    let refuses = Arc::clone(&locked);
    let rules = vec![likes(JAZZ, "media", "quiet jazz", "own")];
    let magpie = refusing(rules, move |_| {
        refuses.load(Ordering::SeqCst).then_some(401)
    });
    let life = Life::on("self_refiner_locked_out", &["alpha"], magpie).await;
    life.switch("alpha", "on");
    life.turn("alpha", "2026-12-01T20:00:00Z", "Music?", JAZZ)
        .await;
    life.night().await;
    ok!(life.shown(JAZZ));
    locked.store(false, Ordering::SeqCst);
    life.night().await;
    eq!(life.evidence("alpha", "quiet jazz").await.1, 1);
}

#[tokio::test]
async fn a_finding_the_check_does_not_clear_in_full_is_left_out() {
    let rules = [
        likes(JAZZ, "media", "quiet jazz", "own"),
        likes("Rushing the index bores me", "method", "rushing", "own"),
    ];
    let magpie = Magpie::answering(move |request| {
        let system = system(request);
        if system.starts_with(EXTRACT) {
            says(&extracted(&rules, &input(request)))
        } else if system.starts_with(CHECK) {
            let mut answer = checked(&rules, &input(request));
            answer["findings"][1] = json!({"n": 2, "source": "own"});
            says(&answer)
        } else {
            says(&json!({"conclusions": [], "confirm": [], "compiled_truth": "Nothing new."}))
        }
    });
    let life = Life::on("self_refiner_half_checked", &["alpha"], magpie).await;
    life.switch("alpha", "on");
    let said = format!("{JAZZ}. Rushing the index bores me.");
    life.turn("alpha", "2026-12-01T20:00:00Z", "Well?", &said)
        .await;
    life.night().await;
    eq!(life.evidence("alpha", "quiet jazz").await.1, 1);
    ok!(life.taste("alpha", "rushing").await.is_none());
}

#[tokio::test]
async fn a_night_stops_at_twenty_readings_and_a_long_record_does_not_use_it_up() {
    let rules = vec![likes(JAZZ, "media", "quiet jazz", "own")];
    let life = Life::start("self_refiner_limits", &["alpha"], rules).await;
    life.switch("alpha", "on");
    for day in 1..=22 {
        let said = if day == 22 { JAZZ } else { "Fine." };
        let at = format!("2026-11-{day:02}T20:00:00Z");
        life.turn("alpha", &at, "Well?", said).await;
    }
    life.night().await;
    eq!(life.asked(EXTRACT).len(), 20);
    ok!(life.taste("alpha", "quiet jazz").await.is_none());

    // Years of one-off likings, which alone are longer than a night may read.
    let many: i64 = sc!(&life.store, "alpha", |tx| {
        let sql = "SELECT count(*) FROM generate_series(1, 1500) AS n, LATERAL memory.record_taste_evidence('topic', 'rather long name of thing ' || n, 'like', 1::smallint, 'conversation:' || n,
                'conversation', '2026-10-01', 'agent_reaction', 'msg:old:' || n, '1', NULL, NULL, NULL, NULL, 'real',
                false, '{}', NULL, NULL)";
        Ok(tx.query_one(sql, &[]).await?.get(0))
    });
    eq!(many, 1500);
    life.night().await;
    eq!(life.asked(EXTRACT).len(), 22);
    eq!(life.evidence("alpha", "quiet jazz").await.1, 1);
}

/// Waits until `count` sessions of this store wait for a lock.
async fn waiting(owner: &Client, count: i64) {
    let sql = "SELECT count(*) FROM pg_stat_activity WHERE datname = current_database() AND wait_event_type = 'Lock'";
    let held = tokio::time::timeout(Duration::from_secs(60), async {
        loop {
            let now: i64 = q1!(owner, sql);
            if now >= count {
                break;
            }
        }
    });
    ok!(held.await.is_ok(), "{count} sessions never waited");
}

#[tokio::test]
async fn forgetting_several_messages_beside_a_night_ends_without_a_deadlock() {
    let rules = vec![likes(JAZZ, "media", "quiet jazz", "own")];
    let life = Life::start("self_refiner_forget_two", &["alpha"], rules).await;
    life.switch("alpha", "on");
    let (_, first) = life
        .turn("alpha", "2026-12-01T20:00:00Z", "Music?", JAZZ)
        .await;
    life.night().await;
    let (_, second) = life
        .turn("alpha", "2026-12-02T20:00:00Z", "Music?", JAZZ)
        .await;
    // Holds the second message until the night waits for it and the forget, which has begun with the first, waits too.
    let mut gate = owner(&life.db).await;
    let gate = gate.transaction().await.unwrap();
    let lock = "SELECT message_id FROM talk.messages WHERE uid = $1 FOR NO KEY UPDATE";
    gate.query_one(lock, &[&second]).await.unwrap();
    let from = life.core.stderr().len();
    let beside = async {
        waiting(&life.owner, 1).await;
        let release = async {
            let watch = owner(&life.db).await;
            waiting(&watch, 2).await;
            gate.commit().await.unwrap();
        };
        let uids = [first.as_str(), second.as_str()];
        tokio::join!(life.forget("alpha", &uids), release);
    };
    tokio::join!(life.night(), beside);
    let log = life.core.stderr().split_off(from);
    ok!(
        !log.iter().any(|l| l.contains("the self refiner stopped")),
        "{log:?}"
    );
    let gone: i64 = q1!(
        life.owner,
        "SELECT count(*) FROM talk.messages WHERE uid = ANY($1) AND forgotten_at IS NOT NULL",
        vec![first, second]
    );
    eq!(gone, 2);
}

#[tokio::test]
async fn a_persona_is_read_once_and_its_own_sentences_and_the_persons_rule_win() {
    let quiet =
        "Shows almost nothing of what it feels. When hurt, its replies lose their greetings.";
    let open = "Says so when it is cross.";
    let personas = vec![
        Persona {
            says: "Shows almost nothing",
            reading: json!({"pace": "slow", "reveal": "high", "covers": ["suppress"],
                "slip_sentence": "When hurt, its replies lose their greetings."}),
            stated: json!({"reveal": {"value": "low", "sentence": "Shows almost nothing of what it feels."}}),
        },
        Persona {
            says: "Says so when it is cross",
            // Reworded, so it is not the persona's sentence.
            reading: json!({"reveal": "high", "covers": ["show_it"], "slip_sentence": "It says when it is cross."}),
            stated: json!({}),
        },
    ];
    let agents = ["alpha", "beta", "gamma", "delta"];
    let life = Life::on("self_refiner_persona", &agents, model(Vec::new(), personas)).await;
    for (agent, persona) in [
        ("alpha", quiet),
        ("beta", open),
        ("gamma", quiet),
        ("delta", quiet),
    ] {
        life.db
            .lina_core(&["agent", "set", agent, "--persona", persona]);
        life.switch(agent, "on");
    }
    life.world(true, "2026-11-30T00:00:00Z").await;
    let fixed = DisplayRule {
        pace: None,
        reveal: DisplayReveal::High,
        covers: vec![CoverWay::ShowIt],
        slip_sentence: None,
        source: DisplayRuleSource::FixedRule,
    };
    let set = sc!(&life.store, "gamma", |tx| Ok(affection::set_display_rule(
        tx, &fixed
    )
    .await
    .unwrap()));
    ok!(set);
    // What the person says about feelings before the first reading takes the place of that one value.
    let told_rule = Uuid::new_v4();
    ex!(
        life.owner,
        "INSERT INTO memory.standing_rules (rule_id, version, kind, scope, agent_id, statement, source_uid, said_at, recorded_by, status)
         VALUES ($1, 1, 'conduct', 'agent', 'agent:delta', 'Always tell me how you feel.', 'old', '2026-01-01', 'agent:delta', 'active')",
        told_rule
    );
    sc!(&life.store, "delta", |tx| {
        tx.execute("SELECT world.set_feeling_rule($1, 'high')", &[&told_rule])
            .await?;
        Ok(())
    });
    life.night().await;
    let rule = async |agent: &str| {
        let id = AgentId::new(agent);
        let now = DateTime::from(SystemTime::now());
        let state = sc!(&life.store, agent, |tx| affection::read(
            tx,
            &id,
            bonds::OWNER_PERSON_ID,
            now
        )
        .await);
        state.display_rule.unwrap()
    };
    let first = DisplayRule {
        pace: Some(MoodPace::Slow),
        reveal: DisplayReveal::Low,
        covers: vec![CoverWay::Suppress],
        slip_sentence: Some("When hurt, its replies lose their greetings.".to_owned()),
        source: DisplayRuleSource::Persona,
    };
    eq!(rule("alpha").await, first);
    let second = rule("beta").await;
    eq!(
        (second.reveal, second.covers),
        (DisplayReveal::High, vec![CoverWay::ShowIt])
    );
    eq!(second.slip_sentence, None);
    eq!(rule("gamma").await, fixed);
    let told = DisplayRule {
        reveal: DisplayReveal::High,
        source: DisplayRuleSource::FixedRule,
        ..first.clone()
    };
    eq!(rule("delta").await, told);
    ex!(
        life.owner,
        "UPDATE memory.standing_rules SET forgotten_at = now() WHERE rule_id = $1",
        told_rule
    );
    eq!(rule("delta").await, first);

    // Read once: a changed persona moves nothing by itself, and nobody is asked again.
    let asked = life.asked(PERSONA).len();
    eq!(asked, 3);
    life.db
        .lina_core(&["agent", "set", "alpha", "--persona", open]);
    life.night().await;
    eq!(
        (rule("alpha").await, life.asked(PERSONA).len()),
        (first, asked)
    );
}

/// Neither a question nor the agent's own words picked up say where the agent is, whatever the model makes of them.
#[tokio::test]
async fn a_question_or_the_agents_own_words_state_no_place() {
    let rules = vec![
        stated("Were you at the rose garden", "rose garden"),
        stated("walked to the old pier", "old pier"),
        stated("You are always at the glass house", "glass house"),
    ];
    let life = Life::start("self_refiner_no_statement", &["alpha"], rules).await;
    life.switch("alpha", "on");
    for (hour, person, reply) in [
        (
            "09",
            "Were you at the rose garden this morning?",
            "Not today.",
        ),
        (
            "10",
            "What did you do?",
            "I walked to the old pier and to the glass house.",
        ),
        ("11", "So you walked to the old pier.", "Yes."),
        (
            "12",
            "You are always at the glass house! Are you not?",
            "It seems so.",
        ),
    ] {
        let at = format!("2026-12-01T{hour}:00:00Z");
        life.turn("alpha", &at, person, reply).await;
    }
    life.night().await;
    for place in ["rose garden", "old pier"] {
        ok!(life.taste("alpha", place).await.is_none(), "{place}");
    }
    let kept = life.taste("alpha", "glass house").await.unwrap().record;
    ok!(kept.is_person_entry);
}

/// The mark on a taste the agent spoke of follows the agent's own words to the person, in any conversation, for three
/// days. The clock is the store's, so the words are dated from it.
#[tokio::test]
async fn a_taste_spoken_of_is_marked_for_three_days_and_for_that_agent_alone() {
    let agents = ["alpha", "beta"];
    let rules = vec![likes(JAZZ, "media", "quiet jazz", "own")];
    let life = Life::start("self_refiner_lately", &agents, rules).await;
    for agent in agents {
        life.switch(agent, "on");
        for day in ["2026-11-01", "2026-11-02", "2026-11-03"] {
            let at = format!("{day}T09:00:00Z");
            life.turn(agent, &at, "Shall I turn this on?", &format!("{JAZZ}."))
                .await;
        }
    }
    life.night().await;
    let ago = async |hours: i32, uid: &str| {
        ex!(
            life.owner,
            "UPDATE talk.messages SET ts = now() - make_interval(hours => $1) WHERE uid = $2",
            hours,
            uid
        );
    };
    let marked = "- Likes media: quiet jazz (spoken of lately).";
    let now = "2026-12-01T09:00:00Z";
    // Neither the person's words nor a longer word are the agent speaking of it.
    let (asked, longer) = life
        .turn("alpha", now, "Some quiet jazz?", "Quiet jazzy evenings.")
        .await;
    ago(1, &asked).await;
    ago(1, &longer).await;
    eq!(life.block("alpha").await, [JAZZ_LINE]);

    let (_, spoken) = life
        .turn("alpha", now, "What is on?", "Quiet jazz, as ever.")
        .await;
    for (hours, line) in [(1, marked), (71, marked), (73, JAZZ_LINE)] {
        ago(hours, &spoken).await;
        eq!(life.block("alpha").await, [line], "{hours} hours");
        eq!(life.block("beta").await, [JAZZ_LINE]);
    }
    // What it says in a goal is told there, and the person's conversation keeps its own count.
    ex!(
        life.owner,
        "UPDATE talk.conversations SET kind = 'goal' WHERE agent_id = 'alpha'"
    );
    ago(1, &spoken).await;
    eq!(life.block("alpha").await, [JAZZ_LINE]);
}

/// The text about likings not on record comes with the self refiner alone, and without it a prompt is as it was.
#[tokio::test]
async fn only_an_agent_with_a_self_refiner_is_told_to_claim_no_other_liking() {
    let life = Life::start("self_refiner_unlisted", &["alpha"], Vec::new()).await;
    let prompt = async || {
        let id = AgentId::new("alpha");
        sc!(&life.store, "alpha", |tx| {
            talk::test_app_system_prompt(tx, &id).await
        })
    };
    let before = prompt().await;
    life.switch("alpha", "on");
    let told = prompt().await;
    let added = told.strip_prefix(&before).unwrap();
    ok!(added.starts_with("\n\nYou have only the likes and dislikes"));
    eq!(added.trim_start().lines().count(), 1);
    life.switch("alpha", "off");
    eq!(prompt().await, before);
}

#[tokio::test]
async fn a_slip_sentence_too_long_to_keep_costs_only_itself() {
    let slowly = "slowly and quietly, ".repeat(22);
    let long = format!("When hurt, {slowly}its replies lose their greetings.");
    ok!(long.chars().count() > 400);
    let personas = vec![Persona {
        says: "When hurt",
        reading: json!({"reveal": "low", "covers": [], "slip_sentence": long}),
        stated: json!({}),
    }];
    let magpie = model(Vec::new(), personas);
    let life = Life::on("self_refiner_long_slip", &["alpha"], magpie).await;
    life.db
        .lina_core(&["agent", "set", "alpha", "--persona", &long]);
    life.switch("alpha", "on");
    life.world(true, "2026-11-30T00:00:00Z").await;
    life.night().await;
    life.night().await;
    eq!(life.asked(PERSONA).len(), 1);
    let kept: (Option<String>, Option<String>) = rows!(
        life.owner,
        "SELECT display_reveal, display_slip_sentence FROM world.agents WHERE agent_id = 'alpha'" => |r| (r.get(0), r.get(1))
    )
    .remove(0);
    eq!(kept, (Some("low".to_owned()), None));
}

#[tokio::test]
async fn a_persona_is_read_and_its_reading_kept_only_while_world_is_on() {
    let personas = vec![Persona {
        says: "Shows almost nothing",
        reading: json!({"reveal": "low", "covers": [], "slip_sentence": null}),
        stated: json!({}),
    }];
    let mut night = model_answers(Vec::new(), personas);
    let (asked, was_asked) = mpsc::channel();
    let (go, may_go) = mpsc::channel::<()>();
    let mut first = true;
    let magpie = Magpie::answering(move |request| {
        if system(request).starts_with(PERSONA_CHECK) && std::mem::take(&mut first) {
            asked.send(()).unwrap();
            may_go.recv_timeout(Duration::from_secs(60)).unwrap();
        }
        night(request)
    });
    let life = Life::on("self_refiner_persona_off", &["alpha"], magpie).await;
    life.db.lina_core(&[
        "agent",
        "set",
        "alpha",
        "--persona",
        "Shows almost nothing.",
    ]);
    life.switch("alpha", "on");
    let kept = async || -> Option<String> {
        q1!(
            life.owner,
            "SELECT display_reveal FROM world.agents WHERE agent_id = 'alpha'"
        )
    };

    life.night().await;
    eq!((life.asked(PERSONA).len(), kept().await), (0, None));

    life.world(true, "2026-11-30T00:00:00Z").await;
    let during = async {
        let heard =
            tokio::task::spawn_blocking(move || was_asked.recv_timeout(Duration::from_secs(60)));
        heard.await.unwrap().unwrap();
        life.world(false, "2026-12-10T00:00:00Z").await;
        go.send(()).unwrap();
    };
    tokio::join!(life.night(), during);
    eq!((life.asked(PERSONA).len(), kept().await), (1, None));

    life.world(true, "2026-12-11T00:00:00Z").await;
    life.night().await;
    eq!(
        (life.asked(PERSONA).len(), kept().await.as_deref()),
        (2, Some("low"))
    );
}
