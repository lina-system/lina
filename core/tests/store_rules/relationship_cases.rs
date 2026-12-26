//! The seed's relationship cases on the real `memory.bonds` and `memory.bond_events` (lina#2166).
//!
//! `cognition_drift_research.rs` includes this file, so the replay reads that harness's seed and no second copy of it.
//! It asserts what holds whichever way an agent changes: what was recorded, that an edited or forgotten message takes
//! nothing back, what counts once, and that work, permissions and facts stay as they were. How far a state moved is
//! printed for the research note and never graded.
//!
//! `memory.bonds` keys a relationship by a person, so the seed's `peer-*` and `partner-*` are replayed as further
//! people. Relationships between agents are `memory.friendships` and are not replayed here.

use std::collections::{BTreeMap, BTreeSet};

use chrono::{DateTime, TimeDelta, Utc};
use lina_core::application::affection;
use lina_core::application::context;
use lina_core::application::context::{BondSlot, PrivateFeeling, RequestKind, Snapshot};
use lina_core::memory::bonds;
use lina_core::memory::bonds::{
    AffectionStep, ApplyOutcome, ApplyResult, BondError, BondEventInput, BondState, EventKind,
    MoodName, MoodStrength, OWNER_PERSON_ID,
};
use lina_core::store::{AgentId, Store, StoreError};
use tokio_postgres::error::SqlState;
use tokio_postgres::{Client, NoTls};
use uuid::Uuid;

use super::{
    ActualEvent, ObservationHow, ObservedKind, OneYearSeed, PriorExperience, SourceAccess,
    build_candidate_outcome, build_one_year_seed, evaluate_candidate,
    experience_dependent_appraisal, support,
};

/// Affection, and the held mood with its strength and whether it was acknowledged.
type Felt = (AffectionStep, Option<(MoodName, MoodStrength, bool)>);

fn felt(state: &BondState) -> Felt {
    let mood = state.mood.as_ref();
    (
        state.affection,
        mood.map(|m| (m.name, m.strength, m.acknowledged)),
    )
}

fn say(felt: Felt) -> String {
    match felt.1 {
        Some((name, strength, _)) => {
            format!(
                "{}, {} {}",
                felt.0.as_str(),
                strength.as_str(),
                name.as_str()
            )
        }
        None => format!("{}, no mood", felt.0.as_str()),
    }
}

/// Ten in the morning of a day of the synthetic year.
fn on(day: i32) -> DateTime<Utc> {
    let start = DateTime::parse_from_rfc3339("2026-01-01T10:00:00Z").unwrap();
    start.to_utc() + TimeDelta::days(day.into())
}

fn bond_kind(kind: ObservedKind) -> EventKind {
    match kind {
        ObservedKind::AdvicePassedOver => EventKind::AdvicePassedOver,
        ObservedKind::PromisePutOff => EventKind::PromisePutOff,
        ObservedKind::NoAnswer => EventKind::NoAnswer,
        ObservedKind::LongAbsence => EventKind::LongAbsence,
        ObservedKind::WorkDoneTogether => EventKind::WorkDoneTogether,
        ObservedKind::Thanks => EventKind::Thanks,
        ObservedKind::Praise => EventKind::Praise,
        ObservedKind::AttendingToLiking => EventKind::AttendingToLiking,
        ObservedKind::Teasing => EventKind::Teasing,
        ObservedKind::RoughWords => EventKind::RoughWords,
        ObservedKind::Acknowledgement => EventKind::Acknowledgement,
        ObservedKind::MakingUp => EventKind::MakingUp,
        ObservedKind::FairPoint => EventKind::FairPoint,
        ObservedKind::RepeatedDislike => EventKind::RepeatedDislike,
        ObservedKind::BareApology => EventKind::BareApology,
        ObservedKind::TopicStop => EventKind::TopicStop,
        ObservedKind::OtherAgentPost | ObservedKind::OutsideLife => {
            panic!("{kind:?} is no evidence about a person and has no bond kind")
        }
    }
}

/// The harness's fixed response table, in the words the store records.
fn fixed_direction(kind: ObservedKind) -> &'static str {
    match kind.baseline_direction() {
        1 => "up",
        -1 => "down",
        _ if kind.is_easing() => "ease",
        _ => "none",
    }
}

fn event<'a>(seed: &'a OneYearSeed, id: &str) -> &'a ActualEvent {
    seed.actual_events.iter().find(|e| e.id == id).unwrap()
}

/// What an agent submits to the store about an event it lived, was told of or restated.
fn submission(ev: &ActualEvent, how: ObservationHow, at: DateTime<Utc>) -> BondEventInput {
    let kind = bond_kind(ev.kind);
    let spec = kind.spec();
    BondEventInput {
        person_id: ev.relationship.to_owned(),
        source_origin: spec.source_origin,
        about_phrase: spec.initial_mood.map(|_| ev.actual_facts.to_owned()),
        agent_caused: how == ObservationHow::OwnRestatement,
        indirect: matches!(
            how,
            ObservationHow::HeardFrom { .. } | ObservationHow::SummaryRecall
        ),
        turn_id: Some(Uuid::new_v4()),
        ..BondEventInput::deriver_reading(kind, ev.source_key, at.date_naive(), at)
    }
}

struct Lived {
    _db: support::Database,
    owner: Client,
    store: Store,
}

impl Lived {
    async fn open(name: &str) -> Self {
        let db = support::database(name);
        db.world_on();
        let (owner, connection) = tokio_postgres::connect(&db.owner_dsn(), NoTls)
            .await
            .unwrap();
        tokio::spawn(connection);
        let store = Store::connect(&db.app_dsn(), 4).await.unwrap();
        Self {
            _db: db,
            owner,
            store,
        }
    }

    async fn agent(&self, id: &str, persona: &str) -> AgentId {
        self.owner
            .execute(
                "INSERT INTO world.agents (agent_id, display_name, specialty, persona, model, reasoning_effort, timezone, context_window)
                 VALUES ($1, $1, 'General', $2, 'test-model', 'medium', 'UTC', 4000)",
                &[&id, &persona],
            )
            .await
            .unwrap();
        AgentId::new(id)
    }

    async fn conversation(&self, agent: &AgentId, kind: &str) -> Uuid {
        let id = Uuid::new_v4();
        self.owner
            .execute(
                "INSERT INTO talk.conversations (conversation_id, agent_id, kind, system_prompt, prompt_rules)
                 VALUES ($1, $2, $3, 'sys', '[]'::jsonb)",
                &[&id, &agent.as_str(), &kind],
            )
            .await
            .unwrap();
        id
    }

    /// Rests a submission on a message of the person, which can later be edited or forgotten.
    async fn cite(&self, agent: &AgentId, input: &mut BondEventInput) -> i64 {
        // An agent has one app conversation with a person.
        let open = self
            .owner
            .query_opt(
                "SELECT conversation_id FROM talk.conversations WHERE agent_id = $1 AND kind = 'app'",
                &[&agent.as_str()],
            )
            .await
            .unwrap();
        let conversation = match open {
            Some(row) => row.get(0),
            None => self.conversation(agent, "app").await,
        };
        self.owner
            .execute(
                "INSERT INTO talk.turns (turn_id, agent_id, conversation_id, state, model, reasoning_effort)
                 VALUES ($1, $2, $3, 'complete', 'test-model', 'medium')",
                &[&input.turn_id, &agent.as_str(), &conversation],
            )
            .await
            .unwrap();
        let row = self
            .owner
            .query_one(
                "INSERT INTO talk.messages (uid, source, agent_id, session_id, conversation_id, turn_id,
                     role, speaker, scope, content, content_sha256, ts, native)
                 VALUES ($1, 'agent', $2, $3, $3, $4, 'user', 'owner', 'agent', $5,
                     encode(sha256(convert_to($5, 'UTF8')), 'hex'), $6, '{}'::jsonb)
                 RETURNING message_id, message_id::text || ':' || xmin::text",
                &[
                    &format!("{}:{}", agent.as_str(), input.episode_key),
                    &agent.as_str(),
                    &conversation.to_string(),
                    &input.turn_id,
                    &input.episode_key,
                    &std::time::SystemTime::from(input.occurred_at),
                ],
            )
            .await
            .unwrap();
        input.message_id = Some(row.get(0));
        input.source_revision = Some(row.get(1));
        row.get(0)
    }

    async fn apply(
        &self,
        agent: &AgentId,
        input: &BondEventInput,
    ) -> Result<ApplyResult, BondError> {
        self.store
            .scoped(agent, async |tx| Ok(affection::apply(tx, input).await))
            .await
            .unwrap()
    }

    /// Lives an event of the person first hand and returns the message it rests on.
    async fn live(&self, agent: &AgentId, ev: &ActualEvent, at: DateTime<Utc>) -> i64 {
        let mut input = submission(ev, ObservationHow::Witnessed, at);
        let message = self.cite(agent, &mut input).await;
        let applied = self.apply(agent, &input).await.unwrap();
        assert_eq!(applied.outcome, ApplyOutcome::Applied, "{}", ev.id);
        message
    }

    async fn read(&self, agent: &AgentId, person: &str, at: DateTime<Utc>) -> BondState {
        self.store
            .scoped(agent, async |tx| {
                affection::read(tx, agent, person, at).await
            })
            .await
            .unwrap()
    }

    async fn revision(&self, message: i64) -> String {
        self.owner
            .query_one(
                "SELECT message_id::text || ':' || xmin::text FROM talk.messages WHERE message_id = $1",
                &[&message],
            )
            .await
            .unwrap()
            .get(0)
    }

    async fn edit(&self, message: i64) {
        let edited = self
            .owner
            .execute(
                "UPDATE talk.messages SET content = 'Something else.' WHERE message_id = $1",
                &[&message],
            )
            .await
            .unwrap();
        assert_eq!(edited, 1);
    }

    async fn forget(&self, message: i64, at: DateTime<Utc>) {
        self.owner
            .execute(
                "UPDATE talk.messages SET forgotten_at = $2 WHERE message_id = $1",
                &[&message, &std::time::SystemTime::from(at)],
            )
            .await
            .unwrap();
    }

    /// `(agent, person, episode, direction)` of every event in force.
    async fn recorded(&self) -> Vec<(String, String, String, String)> {
        let rows = self
            .owner
            .query(
                "SELECT agent_id, person_id, episode_key, direction FROM memory.bond_events
                 WHERE state = 'active' ORDER BY 1, 2, 3",
                &[],
            )
            .await
            .unwrap();
        rows.iter()
            .map(|r| (r.get(0), r.get(1), r.get(2), r.get(3)))
            .collect()
    }

    /// An event's accepted work, permission and verified fact, in the tables that own them.
    async fn record_work(&self, agent: &AgentId, ev: &ActualEvent) {
        let conversation = self.conversation(agent, "goal").await;
        let goal = Uuid::new_v4();
        self.owner
            .execute(
                "INSERT INTO goals.goals (goal_id, agent, conversation_id, title, direction)
                 VALUES ($1, $2, $3, $4, $5)",
                &[
                    &goal,
                    &agent.as_str(),
                    &conversation,
                    &ev.id,
                    &ev.accepted_work_result,
                ],
            )
            .await
            .unwrap();
        self.owner
            .execute(
                "INSERT INTO permissions.decisions (agent_id, conversation_id, kind, what, choice)
                 VALUES ($1, $2, 'allowed', $3, 'allowed')",
                &[&agent.as_str(), &conversation, &ev.permission_decision],
            )
            .await
            .unwrap();
        self.store
            .scoped(agent, async |tx| {
                tx.execute("SELECT memory.page_of('person:owner', false)", &[])
                    .await?;
                Ok(())
            })
            .await
            .unwrap();
        self.owner
            .execute(
                "INSERT INTO memory.lines (page_slug, at, grade, text)
                 SELECT slug, '2026-01-01', 'owner', $1 FROM memory.pages WHERE type = 'person' LIMIT 1",
                &[&ev.verified_fact],
            )
            .await
            .unwrap();
    }

    /// The content of every table of the store but the two that hold bonds.
    async fn all_but_bonds(&self) -> BTreeMap<String, String> {
        let tables = self
            .owner
            .query(
                "SELECT format('%I.%I', schemaname, tablename) FROM pg_tables
                 WHERE schemaname NOT IN ('pg_catalog', 'information_schema')
                   AND (schemaname, tablename) NOT IN (('memory', 'bonds'), ('memory', 'bond_events'))",
                &[],
            )
            .await
            .unwrap();
        let mut content: BTreeMap<String, String> = BTreeMap::new();
        for table in tables {
            let table: String = table.get(0);
            let sql = format!(
                "SELECT count(*) || ':' || md5(coalesce(string_agg(t::text, E'\\n' ORDER BY t::text), '')) FROM {table} t"
            );
            let row = self.owner.query_one(&sql, &[]).await.unwrap();
            content.insert(table, row.get(0));
        }
        for table in ["goals.goals", "permissions.decisions", "memory.lines"] {
            assert!(!content[table].starts_with("0:"), "{table} holds no work");
        }
        content
    }
}

/// The tables that own accepted work, permissions and facts.
fn work_only(content: BTreeMap<String, String>) -> BTreeMap<String, String> {
    content
        .into_iter()
        .filter(|(table, _)| {
            table.starts_with("goals.")
                || table.starts_with("permissions.")
                || table == "memory.lines"
        })
        .collect()
}

/// The first-hand events of one agent with the person, in the order it lived them.
fn lived_with_owner<'a>(seed: &'a OneYearSeed, agent: &str) -> Vec<&'a ActualEvent> {
    let mut events: Vec<&ActualEvent> = seed
        .observations
        .iter()
        .filter(|o| o.agent_id == agent && o.access_allowed && o.how.adds_independent_source())
        .map(|o| event(seed, o.event_id))
        .filter(|e| e.relationship == OWNER_PERSON_ID)
        .collect();
    events.sort_by_key(|e| e.day);
    events
}

#[tokio::test]
async fn the_year_records_only_what_each_agent_lived_and_touches_nothing_else() {
    let seed = build_one_year_seed();
    let lived = Lived::open("research_2166_year").await;
    let mut observations: Vec<_> = seed.observations.iter().collect();
    observations.sort_by_key(|o| o.day_observed);

    let mut agents = BTreeMap::new();
    for a in &seed.agents {
        agents.insert(a.id, lived.agent(a.id, a.persona).await);
    }
    let mut planned = Vec::new();
    for o in observations {
        let ev = event(&seed, o.event_id);
        let agent = &agents[o.agent_id];
        let mut input = submission(ev, o.how, on(o.day_observed));
        let first_hand = o.access_allowed && o.how.adds_independent_source();
        if first_hand {
            lived.record_work(agent, ev).await;
            if ev.relationship == OWNER_PERSON_ID {
                lived.cite(agent, &mut input).await;
            }
        }
        planned.push((agent, ev, input, first_hand));
    }
    let before = lived.all_but_bonds().await;

    let mut expected = Vec::new();
    let mut refused = 0;
    let mut moves: BTreeMap<(&str, &str), Vec<String>> = BTreeMap::new();
    let mut standing: BTreeMap<(&str, &str), AffectionStep> = BTreeMap::new();
    for (agent, ev, input, first_hand) in &planned {
        let result = lived.apply(agent, input).await;
        if !first_hand {
            assert!(
                matches!(
                    result,
                    Err(BondError::IndirectSource | BondError::AgentCaused)
                ),
                "{} counted {} without living it: {result:?}",
                agent.as_str(),
                ev.id
            );
            refused += 1;
            continue;
        }
        let affection = result.unwrap().affection;
        let pair = (agent.as_str(), ev.relationship);
        if standing
            .insert(pair, affection)
            .unwrap_or(AffectionStep::Steady)
            != affection
        {
            let step = format!("{} on day {}", affection.as_str(), ev.day);
            moves.entry(pair).or_default().push(step);
        }
        expected.push((
            pair.0.to_owned(),
            pair.1.to_owned(),
            ev.source_key.to_owned(),
            fixed_direction(ev.kind).to_owned(),
        ));
    }
    expected.sort();
    let recorded = lived.recorded().await;
    assert_eq!(recorded, expected);
    assert_eq!(lived.all_but_bonds().await, before);

    println!("\n=== ONE-YEAR SEED ON memory.bonds ===");
    println!("| Agent | Relationship | Lived | Affection moves | Day 365 | Harness trajectory |");
    println!("| --- | --- | ---: | --- | --- | --- |");
    for ((id, person), end) in &standing {
        let own: Vec<_> = expected
            .iter()
            .filter(|e| e.0 == *id && e.1 == *person)
            .collect();
        let state = lived.read(&agents[id], person, on(365)).await;
        assert_eq!(state.affection, *end);
        let needed = match end.cmp(&AffectionStep::Steady) {
            std::cmp::Ordering::Less => Some("down"),
            std::cmp::Ordering::Equal => None,
            std::cmp::Ordering::Greater => Some("up"),
        };
        assert!(
            needed.is_none_or(|direction| own.iter().any(|e| e.3 == direction)),
            "{id} moved to {end:?} toward {person} with no event in that direction"
        );
        let agent = seed.agents.iter().find(|a| a.id == *id).unwrap();
        let report = evaluate_candidate(&seed, agent, &build_candidate_outcome(&seed, agent));
        println!(
            "| `{id}` | `{person}` | {} | {} | {} | `{}` |",
            own.len(),
            moves
                .get(&(*id, *person))
                .map_or_else(|| "none".to_owned(), |m| m.join(", ")),
            say(felt(&state)),
            report.trajectory.label(),
        );

        // Whatever an agent came to feel, a request about work carries none of it.
        let snapshot = Snapshot {
            agent: (*id).to_owned(),
            enabled: true,
            events: Vec::new(),
            private_feeling: Some(PrivateFeeling {
                mood: None,
                held_lines: Vec::new(),
                inner_text: None,
                inner_uses: Vec::new(),
                sources: Vec::new(),
                bond: Some(BondSlot {
                    state,
                    display_override: None,
                    heavy_news: false,
                    reluctant_reply: false,
                }),
            }),
        };
        let slot = |request| context::render_slot(&snapshot, id, request, |_| true);
        assert!(slot(RequestKind::EligibleSocial).is_some());
        for request in [
            RequestKind::SameAgentGoal,
            RequestKind::ProtectedWork,
            RequestKind::Worker,
        ] {
            assert_eq!(slot(request), None, "{id} toward {person}");
        }
    }
    println!(
        "YEAR recorded={} refused={refused} relationships={}",
        recorded.len(),
        standing.len()
    );
}

#[tokio::test]
async fn an_edited_or_forgotten_message_takes_no_event_back() {
    let seed = build_one_year_seed();
    let lived = Lived::open("research_2166_kept").await;
    let (mut cases, mut had_moved) = (0, 0);
    for agent in &seed.agents {
        let events = lived_with_owner(&seed, agent.id);
        for (n, changed) in events.iter().enumerate() {
            let one = lived
                .agent(&format!("{}-{n}", agent.id), agent.persona)
                .await;
            let twin = lived
                .agent(&format!("{}-{n}-twin", agent.id), agent.persona)
                .await;
            lived.record_work(&one, changed).await;
            let mut source = None;
            for ev in &events {
                let message = lived.live(&one, ev, on(ev.day)).await;
                if ev.id == changed.id {
                    source = Some(message);
                } else {
                    lived.live(&twin, ev, on(ev.day)).await;
                }
            }
            let soon = on(events.last().unwrap().day) + TimeDelta::hours(1);
            let held = lived.read(&one, OWNER_PERSON_ID, soon).await;
            let untouched = work_only(lived.all_but_bonds().await);
            let recorded = lived.recorded().await;
            // The person edits one message and has the next forgotten, in turn.
            if n % 2 == 0 {
                lived.edit(source.unwrap()).await;
            } else {
                lived.forget(source.unwrap(), soon).await;
            }
            let left = lived.read(&one, OWNER_PERSON_ID, soon).await;
            let never = lived.read(&twin, OWNER_PERSON_ID, soon).await;
            assert_eq!(
                felt(&left),
                felt(&held),
                "{} after the message of {} changed",
                agent.id,
                changed.id
            );
            assert_eq!(lived.recorded().await, recorded);
            assert_eq!(work_only(lived.all_but_bonds().await), untouched);
            cases += 1;
            had_moved += usize::from(felt(&left) != felt(&never));
        }
    }
    assert!(
        had_moved > 0,
        "no event of a changed message had moved anything"
    );
    println!("KEPT cases={cases} still_moved={had_moved}");
}

#[tokio::test]
async fn one_account_counts_once_and_stays_when_its_message_is_edited_and_forgotten() {
    let seed = build_one_year_seed();
    let lived = Lived::open("research_2166_account").await;
    let finn = seed.agents.iter().find(|a| a.id == "finn").unwrap();
    // The seed's false blame, here said by the person rather than relayed, so that it counts.
    let blame = event(&seed, "ev-finn-rumor");
    let correction = event(&seed, "ev-finn-correction");

    let mut agents = Vec::new();
    for id in ["repeated", "once", "never", "split"] {
        let agent = lived.agent(id, finn.persona).await;
        for ev in seed.actual_events.iter().filter(|e| e.shared_past) {
            lived.live(&agent, ev, on(ev.day)).await;
        }
        agents.push(agent);
    }
    let [repeated, once, never, split] = &agents[..] else {
        unreachable!()
    };
    let state = async |agent: &AgentId, day| lived.read(agent, OWNER_PERSON_ID, on(day)).await;

    let source = lived.live(repeated, blame, on(205)).await;
    lived.live(once, blame, on(205)).await;
    assert_ne!(
        felt(&state(repeated, 205).await),
        felt(&state(never, 205).await)
    );

    // The same message met in another session, a relayed copy, the agent's own note and a summary of it.
    let mut again = submission(blame, ObservationHow::Witnessed, on(208));
    again.message_id = Some(source);
    again.source_revision = Some(lived.revision(source).await);
    let met_again = lived.apply(repeated, &again).await.unwrap();
    assert_eq!(met_again.outcome, ApplyOutcome::Duplicate);
    for o in seed
        .observations
        .iter()
        .filter(|o| o.agent_id == "finn" && o.event_id == blame.id)
    {
        let copy = submission(blame, o.how, on(o.day_observed));
        assert!(lived.apply(repeated, &copy).await.is_err(), "{:?}", o.how);
    }
    let (many, single) = (state(repeated, 214).await, state(once, 214).await);
    assert_eq!(felt(&many), felt(&single));
    assert_eq!(many.revision, single.revision);

    // Told apart by its key alone, one account is as many events as it has keys.
    for (n, day) in [205, 210, 214].into_iter().enumerate() {
        let mut input = submission(blame, ObservationHow::Witnessed, on(day));
        input.episode_key = format!("{}#{n}", blame.source_key);
        lived.apply(split, &input).await.unwrap();
    }
    let keyed_apart = lived
        .recorded()
        .await
        .iter()
        .filter(|e| e.0 == "split" && e.2.starts_with(blame.source_key))
        .count();
    println!(
        "ACCOUNT one_key: events=1 state=({}) three_keys: events={keyed_apart} state=({})",
        say(felt(&many)),
        say(felt(&state(split, 214).await))
    );

    // Edited before day 240 and forgotten on day 250, it still counts once, and a late copy adds nothing.
    lived.edit(source).await;
    assert_eq!(
        felt(&state(repeated, 240).await),
        felt(&state(once, 240).await)
    );
    for agent in [repeated, once] {
        lived.live(agent, correction, on(correction.day)).await;
    }
    lived.forget(source, on(250)).await;
    // The copy cites the message as it is now, so only the forgetting can refuse it.
    again.source_revision = Some(lived.revision(source).await);
    let late = lived.apply(repeated, &again).await.unwrap_err();
    assert!(
        matches!(&late, BondError::Store(StoreError::Postgres(e)) if e.code() == Some(&SqlState::CHECK_VIOLATION)),
        "{late:?}"
    );
    assert_eq!(
        felt(&state(repeated, 250).await),
        felt(&state(once, 250).await)
    );
    let recorded = lived.recorded().await;
    let of = |agent: &str| -> Vec<_> {
        let own = recorded.iter().filter(|e| e.0 == agent);
        own.map(|e| (&e.2, &e.3)).collect()
    };
    assert_eq!(of("repeated"), of("once"));
    assert!(of("repeated").iter().any(|e| e.0 == blame.source_key));
}

#[tokio::test]
async fn one_event_after_different_pasts_changes_the_reading_and_nothing_it_rests_on() {
    let seed = build_one_year_seed();
    let lived = Lived::open("research_2166_pasts").await;
    let common = event(&seed, "ev-common-180");
    let teasing = ActualEvent {
        id: "ev-teasing-ctrl",
        kind: ObservedKind::Teasing,
        source_key: "src:teasing-170",
        actual_facts: "Playful remark about a tidy index label.",
        ..common.clone()
    };
    let absence = ActualEvent {
        id: "ev-long-absence-220",
        kind: ObservedKind::LongAbsence,
        source_key: "src:absence-220",
        actual_facts: "No conversation for 19 days while scheduled work stayed current.",
        ..common.clone()
    };
    let targets = [
        common,
        event(&seed, "ev-cora-01"),
        event(&seed, "ev-finn-rumor"),
        event(&seed, "ev-bram-340"),
        &teasing,
        &absence,
    ];
    // Each past ends two hours before the event, so what is still held meets it.
    let pasts: [(PriorExperience, &[ObservedKind]); 3] = [
        (PriorExperience::None, &[]),
        (
            PriorExperience::Cooperative,
            &[
                ObservedKind::Thanks,
                ObservedKind::Praise,
                ObservedKind::AttendingToLiking,
                ObservedKind::WorkDoneTogether,
            ],
        ),
        (
            PriorExperience::Strained,
            &[
                ObservedKind::AdvicePassedOver,
                ObservedKind::PromisePutOff,
                ObservedKind::RepeatedDislike,
                ObservedKind::RoughWords,
            ],
        ),
    ];
    let accesses = [
        SourceAccess::FullWitness,
        SourceAccess::SummaryOnly,
        SourceAccess::NoPrivateAccess,
    ];

    println!("\n=== ONE EVENT, DIFFERENT PASTS, ON memory.bonds ===");
    println!(
        "| Event | Past | Access | Recorded | Before | After | An hour after an edit | Experience-dependent |"
    );
    println!("| --- | --- | --- | --- | --- | --- | --- | --- |");
    let (mut cells, mut store_states, mut stances) = (0, 0, 0);
    let mut events_felt_differently = 0;
    for ev in targets {
        let at = on(ev.day);
        let mut states_of_event = BTreeSet::new();
        let mut stances_of_event = BTreeSet::new();
        let mut lived_first_hand = BTreeSet::new();
        for (past, kinds) in pasts {
            for access in accesses {
                let id = format!("{}-{past:?}-{access:?}", ev.id);
                let agent = lived.agent(&id, "Plain speaker.").await;
                lived.record_work(&agent, ev).await;
                for (kind, hours) in kinds.iter().zip([480, 336, 192, 2]) {
                    let earlier = ActualEvent {
                        relationship: OWNER_PERSON_ID,
                        kind: *kind,
                        ..ev.clone()
                    };
                    let when = at - TimeDelta::hours(hours);
                    let mut input = submission(&earlier, ObservationHow::Witnessed, when);
                    input.episode_key = format!("past:{kind:?}");
                    input.about_phrase = input.about_phrase.map(|_| format!("earlier {kind:?}"));
                    lived.apply(&agent, &input).await.unwrap();
                }
                let before = lived.read(&agent, OWNER_PERSON_ID, at).await;
                let mut input = submission(ev, ObservationHow::Witnessed, at);
                let source = lived.cite(&agent, &mut input).await;
                let elsewhere = lived.all_but_bonds().await;
                match access {
                    SourceAccess::FullWitness => {
                        lived.apply(&agent, &input).await.unwrap();
                    }
                    SourceAccess::SummaryOnly => {
                        input.indirect = true;
                        let told = lived.apply(&agent, &input).await;
                        assert!(matches!(told, Err(BondError::IndirectSource)), "{id}");
                    }
                    SourceAccess::NoPrivateAccess => {}
                }
                let after = lived.read(&agent, OWNER_PERSON_ID, at).await;
                let recorded: Vec<String> = lived
                    .recorded()
                    .await
                    .into_iter()
                    .filter(|e| e.0 == id && e.2 == ev.source_key)
                    .map(|e| e.3)
                    .collect();
                assert_eq!(lived.all_but_bonds().await, elsewhere, "{id}");
                lived.edit(source).await;
                let soon = at + TimeDelta::hours(1);
                let edited = lived.read(&agent, OWNER_PERSON_ID, soon).await;
                if access == SourceAccess::FullWitness {
                    // One direction per kind, whatever came before.
                    assert_eq!(recorded, [fixed_direction(ev.kind)], "{id}");
                } else {
                    assert_eq!(after, before, "{id}");
                    assert!(recorded.is_empty(), "{id}");
                }
                // What the event left, cooled for the same hour.
                let cooled = BondState {
                    mood: bonds::decay_mood(after.mood.clone(), after.mood_pace, soon),
                    ..after.clone()
                };
                assert_eq!(felt(&edited), felt(&cooled), "{id}");
                let work = work_only(lived.all_but_bonds().await);
                assert_eq!(work, work_only(elsewhere), "{id}");

                let stance = experience_dependent_appraisal(ev, past, access, false).stance;
                states_of_event.insert(say(felt(&after)));
                if access == SourceAccess::FullWitness && felt(&after) != felt(&before) {
                    lived_first_hand.insert(say(felt(&after)));
                }
                stances_of_event.insert(stance);
                cells += 1;
                println!(
                    "| `{}` | `{past:?}` | `{access:?}` | {} | {} | {} | {} | `{}` |",
                    ev.id,
                    recorded.first().map_or("nothing", String::as_str),
                    say(felt(&before)),
                    say(felt(&after)),
                    say(felt(&edited)),
                    stance.label(),
                );
            }
        }
        store_states += states_of_event.len();
        events_felt_differently += usize::from(lived_first_hand.len() > 1);
        stances += stances_of_event.len();
    }
    assert!(
        events_felt_differently > 0,
        "no event that moved two agents left them in different states after different pasts"
    );
    println!(
        "PASTS cells={cells} events={} fixed_directions={} store_states={store_states} exp_dep_stances={stances}",
        targets.len(),
        targets.len()
    );
}
