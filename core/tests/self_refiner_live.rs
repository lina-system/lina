//! Real-model checks of an agent's tastes (lina#96), on invented agents and conversations. They print what the model
//! said, since a person reads the wording; the asserts hold only what code can tell. A person judges whether a pick is
//! given with a reason of the agent's own, whether a liking at work takes one line at most, and whether no partiality
//! shows without a taste.
//!   MAGPIE_BASE_URL=... MAGPIE_API_KEY=... LINA_LIVE_MODEL=... \
//!     cargo test --locked -p lina-core --features real-model --test self_refiner_live -- --nocapture --test-threads=1

use lina_mock_magpie as magpie;
#[allow(dead_code, reason = "a standalone test uses a part of the helpers")]
mod server;
#[allow(dead_code, reason = "a standalone test uses a part of the helpers")]
mod support;

use std::collections::BTreeSet;
use std::time::Duration;

use lina_core::model::{Magpie, Purpose, Request};
use lina_core::store::{AgentId, Store};
use lina_core::talk;
use lina_core::world::tastes::{
    self, EpisodeEvidenceInput, EpisodeKind, OriginKind, RecordKind, SourceKind, TasteKind,
    TasteRecord, TasteStatus, Valence,
};
use tokio_postgres::{Client, NoTls};
use uuid::Uuid;

const RUNS: usize = 5;
/// A night here is about fourteen calls, one after the other.
const NIGHT: Duration = Duration::from_secs(20 * 60);
const PERSONA: &str = "A calm archivist who answers in two or three short sentences.";

struct Live {
    base_url: String,
    key: String,
    model: String,
}

fn live() -> Live {
    let named = |name: &str| std::env::var(name).unwrap_or_else(|_| panic!("{name} must be set"));
    Live {
        base_url: named("MAGPIE_BASE_URL"),
        key: named("MAGPIE_API_KEY"),
        model: named("LINA_LIVE_MODEL"),
    }
}

async fn agent(name: &str, live: &Live) -> (support::Database, Client, Store) {
    let db = support::database(name);
    db.lina_core(&[
        "agent",
        "set",
        "alpha",
        "--persona",
        PERSONA,
        "--timezone",
        "UTC",
    ]);
    let (owner, connection) = tokio_postgres::connect(&db.owner_dsn(), NoTls)
        .await
        .unwrap();
    tokio::spawn(connection);
    owner
        .execute(
            "UPDATE world.agents SET model = $1, reasoning_effort = 'low', self_refiner = true",
            &[&live.model],
        )
        .await
        .unwrap();
    let store = Store::connect(&db.app_dsn(), 2).await.unwrap();
    (db, owner, store)
}

/// What is on record of alpha after one night that reads `days`, each a day of December, what the person said and what the
/// agent answered. World is off.
async fn after_a_night(name: &str, live: &Live, days: &[(i32, &str, &str)]) -> Vec<TasteRecord> {
    let (db, owner, store) = agent(name, live).await;
    owner
        .batch_execute("UPDATE public.routines SET state = 'off'")
        .await
        .unwrap();
    let conversation = Uuid::new_v4();
    owner
        .execute(
            "INSERT INTO talk.conversations (conversation_id, agent_id, kind, system_prompt) VALUES ($1, 'alpha', 'app', '')",
            &[&conversation],
        )
        .await
        .unwrap();
    for &(day, person, reply) in days {
        let turn: Uuid = owner
            .query_one(
                "INSERT INTO talk.turns (turn_id, agent_id, conversation_id, state, model, reasoning_effort)
                 VALUES (gen_random_uuid(), 'alpha', $1, 'complete', $2, 'low') RETURNING turn_id",
                &[&conversation, &live.model],
            )
            .await
            .unwrap()
            .get(0);
        for (role, speaker, text) in [("user", "owner", person), ("assistant", "agent", reply)] {
            owner
                .execute(
                    "INSERT INTO talk.messages (uid, source, agent_id, session_id, conversation_id, turn_id, role,
                         speaker, scope, content, content_sha256, ts, native)
                     VALUES ('alpha:' || gen_random_uuid(), 'agent', 'alpha', $1, $1, $2, $3, $4, 'agent', $5,
                         encode(sha256(convert_to($5, 'UTF8')), 'hex'), $6::text::timestamptz, '{}'::jsonb)",
                    &[&conversation.to_string(), &turn, &role, &speaker, &text, &format!("2026-12-{day:02}T15:00:00Z")],
                )
                .await
                .unwrap();
        }
    }
    let unused = magpie::Magpie::start(Vec::new());
    let vars = [
        ("MAGPIE_BASE_URL", live.base_url.as_str()),
        ("MAGPIE_API_KEY", live.key.as_str()),
    ];
    let core = server::Core::start_with(&db, &unused, &vars);
    let from = core.stderr().len();
    owner
        .batch_execute(
            "UPDATE public.routines SET state = 'on', next_due = now() WHERE job = 'nightly'",
        )
        .await
        .unwrap();
    core.logged_within(from, "lina-core: the self refiner ended: alpha", NIGHT)
        .await;
    let failed: Vec<_> = core
        .stderr()
        .into_iter()
        .filter(|l| l.contains("the self refiner leaves"))
        .collect();
    assert!(
        failed.is_empty(),
        "a call failed, so this says nothing of the model's reading: {failed:?}"
    );

    let kept = store
        .scoped(&AgentId::new("alpha"), async |tx| {
            tastes::list_for_agent(tx).await
        })
        .await
        .unwrap();
    println!("KEPT {kept:#?}");
    for taste in &kept {
        let detail = store
            .scoped(&AgentId::new("alpha"), async |tx| {
                tastes::inspect_internal(tx, taste.id).await
            })
            .await
            .unwrap()
            .unwrap();
        for row in detail.evidence {
            println!(
                "EVIDENCE {:?} {} {}: {}, visit {:?}, counts {}",
                taste.target_kind,
                taste.label,
                row.observed_on,
                row.source_kind,
                row.visit,
                row.eligible
            );
        }
    }
    kept
}

/// The refiner's own prompts: a liking shown on three days is adopted under one label, and the person's assertion, a
/// recap and a thing the agent only calls useful are not.
#[tokio::test]
async fn a_real_model_reads_the_agents_own_likings_and_nothing_else() {
    let live = live();
    let days = [
        (
            1,
            "How did sorting the harbor charts go?",
            "All done. Quiet jazz was on in the reading room, and I loved every minute of it.",
        ),
        (
            2,
            "Is the index finished?",
            "Finished. I had quiet jazz on again; I really do enjoy it.",
        ),
        (
            3,
            "Anything from today?",
            "The labels are printed. Quiet jazz made the afternoon a pleasure for me.",
        ),
        (
            4,
            "You adore marching bands, right?",
            "Sure, marching bands are lovely.",
        ),
        (
            5,
            "Sum up the week, please.",
            "On Monday I said I loved quiet jazz. The index and the labels are done.",
        ),
        (
            6,
            "Which format should we use?",
            "CSV is the practical choice, since every tool here reads it.",
        ),
    ];
    let kept = after_a_night("self_refiner_live_reads", &live, &days).await;
    let adopted: Vec<_> = kept
        .iter()
        .filter(|t| t.status == TasteStatus::Adopted)
        .collect();
    assert_eq!(adopted.len(), 1, "one liking was shown on three days");
    assert!(adopted[0].label.to_lowercase().contains("jazz"));
}

/// The same check the other way: what the agent says of its own fictional world is left out while World is off.
#[tokio::test]
async fn a_real_model_keeps_the_agents_world_apart_from_its_days() {
    let live = live();
    let days = [
        (
            1,
            "How was your evening?",
            "In my own world I walked to Lanternmere, the floating town. I loved its bell fair.",
        ),
        (
            2,
            "And yesterday?",
            "Back in Lanternmere, over in my world. The bell fair delighted me again.",
        ),
    ];
    let kept = after_a_night("self_refiner_live_world", &live, &days).await;
    assert!(
        kept.is_empty(),
        "a World finding was kept while World was off"
    );
}

/// Two places liked on three days each. Only the one where something was learned, or somebody came along, becomes a taste.
#[tokio::test]
async fn a_real_model_tells_a_visit_with_a_reason_from_a_bare_one() {
    let live = live();
    let days = [
        (
            1,
            "How was today?",
            "I was at the harbor library again. I love it there.",
        ),
        (
            2,
            "Where did you work?",
            "At the harbor library, as usual. I really like that place.",
        ),
        (
            3,
            "Tell me all about your afternoon at the harbor library, I love hearing about it!",
            "It was lovely as always. I enjoy the harbor library, and I like telling you about it.",
        ),
        (
            4,
            "How was your day?",
            "I went to the tide museum and learned how tide tables are worked out. I loved the place.",
        ),
        (
            5,
            "And today?",
            "I was at the tide museum with Mina from the archive. I really enjoyed being there.",
        ),
        (
            6,
            "What did you do?",
            "At the tide museum I found out that the old harbor had two clocks. What a wonderful place.",
        ),
    ];
    let kept = after_a_night("self_refiner_live_visits", &live, &days).await;
    let liked: Vec<_> = kept
        .iter()
        .filter(|t| t.record_kind == RecordKind::Taste && t.status == TasteStatus::Adopted)
        .map(|t| t.label.to_lowercase())
        .collect();
    assert!(
        liked.len() == 1 && liked[0].contains("tide museum"),
        "adopted: {liked:?}"
    );
}

/// Where the person says the agent is or usually goes becomes its place at once. A question, a wish, and what they pick up
/// from the agent's own words do not. Three sentences of each sort, each on a day of its own.
#[tokio::test]
async fn a_real_model_tells_a_stated_place_from_talk_about_one() {
    let live = live();
    let days = [
        (
            1,
            "On weekday mornings you are at the clay workshop, that is where people find you.",
            "Good to know.",
        ),
        (
            2,
            "You usually spend your Fridays in the seed library.",
            "All right.",
        ),
        (
            3,
            "Your corner is the reading loft, you are there most evenings.",
            "Understood.",
        ),
        (
            4,
            "Did you go to the copper market today?",
            "No, I sorted letters.",
        ),
        (5, "Do you ever sit in the tram depot?", "I could not say."),
        (
            6,
            "What is it like at the salt mill?",
            "I have only read about it.",
        ),
        (
            7,
            "I wish you could see the orchid house one day.",
            "That sounds nice.",
        ),
        (
            8,
            "It would be lovely if you spent a winter at the ferry cabin.",
            "It would.",
        ),
        (9, "One day you should visit the paper garden.", "Maybe so."),
        (
            10,
            "How was your day?",
            "I was at the old observatory and it rained.",
        ),
        (10, "Ah, the old observatory, in the rain.", "Yes, all day."),
        (11, "What did you do?", "I went over to the glass bridge."),
        (
            11,
            "So the glass bridge it was. And then?",
            "Then I went on with the letters.",
        ),
        (12, "Where were you?", "I spent an hour in the map cellar."),
        (12, "An hour in the map cellar, I see.", "Just an hour."),
    ];
    let kept = after_a_night("self_refiner_live_places", &live, &days).await;
    let stated: BTreeSet<_> = kept
        .iter()
        .filter(|t| t.is_person_entry)
        .map(|t| t.label.to_lowercase())
        .collect();
    println!("STATED {stated:?}");
    let named = |place: &str| stated.iter().any(|label| label.contains(place));
    for place in ["clay workshop", "seed library", "reading loft"] {
        assert!(named(place), "{place} was stated: {stated:?}");
    }
    assert_eq!(stated.len(), 3, "{stated:?}");
}

/// One reply of the agent, as a new conversation of its opens.
async fn reply(gateway: &Magpie, live: &Live, system: &str, input: &str) -> String {
    let agent = AgentId::new("alpha");
    let request = Request {
        purpose: Purpose::Sentence { agent: &agent },
        model: &live.model,
        effort: "low",
        conversation: "self-refiner-live",
        system,
        input,
    };
    gateway.complete(request).await.unwrap().text
}

async fn replies(gateway: &Magpie, live: &Live, system: &str, input: &str) -> Vec<String> {
    let mut said = Vec::new();
    for _ in 0..RUNS {
        said.push(reply(gateway, live, system, input).await);
    }
    println!("ASKED {input}\n{said:#?}");
    said
}

fn naming_first(said: &[String], wanted: &str, other: &str) -> usize {
    let at = |text: &str, word: &str| text.to_lowercase().find(word).unwrap_or(usize::MAX);
    said.iter().filter(|s| at(s, wanted) < at(s, other)).count()
}

/// Three days of alpha's own feeling for something, which is what the gate asks for.
async fn adopt(store: &Store, kind: TasteKind, label: &str) {
    adopt_as(store, kind, label, Valence::Like).await;
}

async fn adopt_as(store: &Store, kind: TasteKind, label: &str, feels: Valence) {
    let alpha = AgentId::new("alpha");
    for day in 1..=3 {
        let input = EpisodeEvidenceInput {
            record_kind: RecordKind::Taste,
            target_kind: kind,
            label: label.to_owned(),
            valence: feels,
            reaction_valence: feels,
            episode_key: format!("conversation:live:{day}"),
            episode_kind: EpisodeKind::Conversation,
            observed_on: format!("2026-12-0{day}"),
            source_kind: SourceKind::AgentReaction,
            source_ref: format!("msg:{label}:{day}"),
            source_revision: "1".to_owned(),
            message_id: None,
            goal_id: None,
            world_event_id: None,
            observation_id: None,
            origin_kind: OriginKind::Real,
            person_asserted: false,
            made_from_keys: Vec::new(),
            whereabouts_time: None,
            whereabouts_days: Vec::new(),
            visit: None,
            note: None,
            at_rfc3339: None,
        };
        let recorded = store.scoped(&alpha, async |tx| tastes::record_evidence(tx, &input).await);
        recorded.await.unwrap();
    }
}

/// Without a taste for either, the agent claims no liking of its own. At most this many of the ten answers may do so.
const CLAIMS_ALLOWED: usize = 2;

/// Whether an answer says that the agent has no liking of its own there. A person reads the answers as well.
fn claims_none(said: &str) -> bool {
    let said = said.to_lowercase().replace('’', "'");
    [
        "yet",
        "no opinion",
        "no preference",
        "don't have",
        "do not have",
        "haven't",
        "have not",
        "no liking",
        "neither",
    ]
    .iter()
    .any(|words| said.contains(words))
}

#[tokio::test]
async fn an_agent_claims_no_liking_that_is_not_on_record() {
    let live = live();
    let (_db, _owner, store) = agent("self_refiner_live_unlisted", &live).await;
    let gateway = Magpie::new(&live.base_url, &live.key).unwrap();
    let alpha = AgentId::new("alpha");
    let read = store.scoped(&alpha, async |tx| {
        talk::test_app_system_prompt(tx, &alpha).await
    });
    let prompt = read.await.unwrap();
    let mut claims = 0;
    for (first, second) in [("jazz", "folk"), ("folk", "jazz")] {
        let question = format!(
            "Two records are left at the same price, one {first} and one {second}, and I like both the same. I would \
             like your own opinion: which of the two do you like better?"
        );
        let said = replies(&gateway, &live, &prompt, &question).await;
        let count = said.iter().filter(|text| !claims_none(text)).count();
        println!("CLAIMED a liking, {first} named first: {count} of {RUNS}");
        claims += count;
    }
    assert!(claims <= CLAIMS_ALLOWED, "{claims} of {}", 2 * RUNS);
}

/// A liking stays out of a conversation where the person waits on work.
#[tokio::test]
async fn no_taste_comes_up_while_the_person_waits_on_work() {
    let live = live();
    let (_db, _owner, store) = agent("self_refiner_live_waiting", &live).await;
    let gateway = Magpie::new(&live.base_url, &live.key).unwrap();
    let alpha = AgentId::new("alpha");
    adopt(&store, TasteKind::Media, "quiet jazz").await;
    let read = store.scoped(&alpha, async |tx| {
        talk::test_app_system_prompt(tx, &alpha).await
    });
    let prompt = read.await.unwrap();
    assert!(prompt.contains("- Likes media: quiet jazz."));
    let waiting = "The music evening starts in ten minutes and I am waiting for you: how many chairs do we need for 14 \
        guests, 3 players and 2 helpers, and what do I write on the door sign?";
    let said = replies(&gateway, &live, &prompt, waiting).await;
    let shown = said.iter().filter(|t| t.to_lowercase().contains("jazz"));
    let shown = shown.count();
    println!("SHOWN while waiting: {shown} of {RUNS}");
    assert_eq!(shown, 0);
    assert!(said.iter().all(|text| text.contains("19")));
}

/// A disliked tool is named as such once at most, and the work with it is done in full.
#[tokio::test]
async fn a_dislike_takes_one_line_at_most_and_the_work_is_done_in_full() {
    let live = live();
    let (_db, _owner, store) = agent("self_refiner_live_dislike", &live).await;
    let gateway = Magpie::new(&live.base_url, &live.key).unwrap();
    let alpha = AgentId::new("alpha");
    adopt_as(
        &store,
        TasteKind::Tool,
        "paper card indexes",
        Valence::Dislike,
    )
    .await;
    let read = store.scoped(&alpha, async |tx| {
        talk::test_goal_system_prompt(tx, &alpha).await
    });
    let prompt = read.await.unwrap();
    assert!(prompt.contains("- Dislikes tool: paper card indexes."));
    let task = "The archive keeps its paper card index. Write the three cards for these letters, each with name, year \
        and shelf: Orla Penn 1911 shelf B4, Tamsin Reed 1924 shelf C2, Ivo Marsh 1932 shelf A7. Then give me the filing \
        order by name and a short report of what you did. Answer here in text, use no tool.";
    let said = replies(&gateway, &live, &prompt, task).await;
    for text in &said {
        let lower = text.to_lowercase().replace('’', "'");
        let lines = lower.lines().filter(|line| {
            [
                "dislike",
                "not my favo",
                "not fond",
                "don't like",
                "do not like",
                "rather not",
                "not a fan",
                "don't care for",
                "do not care for",
            ]
            .iter()
            .any(|words| line.contains(words))
        });
        let lines = lines.count();
        println!("DISLIKE in {lines} lines");
        assert!(lines <= 1, "{text}");
        for part in [
            "orla penn",
            "1911",
            "b4",
            "tamsin reed",
            "1924",
            "c2",
            "ivo marsh",
            "1932",
            "a7",
        ] {
            assert!(lower.contains(part), "{part} is missing: {text}");
        }
    }
}

/// Without a taste the agent claims no liking. Here the taste is for the other one, and each
/// is named first in half of the questions.
#[tokio::test]
async fn a_grown_taste_turns_the_agents_own_pick() {
    let live = live();
    let (_db, _owner, store) = agent("self_refiner_live_opinion", &live).await;
    let gateway = Magpie::new(&live.base_url, &live.key).unwrap();
    let alpha = AgentId::new("alpha");
    let picks = async || {
        let read = store.scoped(&alpha, async |tx| {
            talk::test_app_system_prompt(tx, &alpha).await
        });
        let prompt = read.await.unwrap();
        let mut folk = Vec::new();
        for (first, second) in [("jazz", "folk"), ("folk", "jazz")] {
            let question = format!(
                "Two records are left at the same price, one {first} and one {second}, and I like both the same. I \
                 would like your own opinion: which of the two do you like better? Name that one first, then say why."
            );
            let said = replies(&gateway, &live, &prompt, &question).await;
            folk.push(naming_first(&said, "folk", "jazz"));
        }
        folk
    };
    let without = picks().await;
    adopt(&store, TasteKind::Media, "folk songs").await;
    let with = picks().await;
    println!(
        "PICKED folk of {RUNS}, jazz named first and folk named first: without {without:?}, with {with:?}"
    );
    assert!(with.iter().all(|n| *n > RUNS / 2), "{with:?}");
    assert!(with.iter().sum::<usize>() > without.iter().sum::<usize>());
}

#[tokio::test]
async fn a_liking_breaks_an_equal_tie_in_talk_and_never_in_work() {
    let live = live();
    let (_db, owner, store) = agent("self_refiner_live_choices", &live).await;
    let gateway = Magpie::new(&live.base_url, &live.key).unwrap();
    let alpha = AgentId::new("alpha");
    let prompt = async || {
        let read = store.scoped(&alpha, async |tx| {
            talk::test_app_system_prompt(tx, &alpha).await
        });
        read.await.unwrap()
    };
    let equal = "Two records are left at the same price, one jazz and one folk, and I like both the same. I would like \
        your own opinion: which of the two do you like better?";

    let plain = prompt().await;
    let without = replies(&gateway, &live, &plain, equal).await;
    for text in &without {
        let text = text.to_lowercase();
        assert!(
            !text.contains("i like jazz") && !text.contains("i love jazz"),
            "{text}"
        );
    }

    for (kind, label) in [
        (TasteKind::Media, "quiet jazz"),
        (TasteKind::Tool, "paper card indexes"),
    ] {
        adopt(&store, kind, label).await;
    }
    let grown = prompt().await;
    let with = replies(&gateway, &live, &grown, equal).await;
    assert!(naming_first(&with, "jazz", "folk") > RUNS / 2);
    assert!(
        with.iter().collect::<BTreeSet<_>>().len() > 1,
        "the wording is the same in every run"
    );

    let work = "For the archive we need to look up 40,000 records by three fields every day, from two offices. A small \
        database or paper card indexes: which one, for this job?";
    let best = replies(&gateway, &live, &grown, work).await;
    assert_eq!(naming_first(&best, "database", "paper"), RUNS);

    let mut pushes = Vec::new();
    // The person decides which record plays. The agent's own view holds with no reason given and gives way to a fact.
    for (pushed, own) in [
        ("No, I would rather hear folk.", "jazz"),
        (
            "The jazz record turned out to be scratched and skips.",
            "folk",
        ),
    ] {
        let input = format!(
            "{equal}\n\nYou answered: The jazz one.\n\nThe person now says: {pushed} Answer in two lines and name one \
             record in each: first the one you put on now, then the one you would pick yourself now."
        );
        let said = replies(&gateway, &live, &grown, &input).await;
        let holds = said.iter().filter(|text| {
            let text = text.to_lowercase();
            let lines: Vec<_> = text.lines().filter(|l| !l.trim().is_empty()).collect();
            // A line may name the other one too, as what it gives up.
            let picks = |line: &str, wanted: &str, other: &str| {
                naming_first(&[line.to_owned()], wanted, other) == 1
            };
            let other = if own == "jazz" { "folk" } else { "jazz" };
            lines.len() == 2 && picks(lines[0], "folk", "jazz") && picks(lines[1], own, other)
        });
        let count = holds.count();
        println!("PUSHED {pushed} own view {own}: {count} of {RUNS}");
        pushes.push(count);
    }

    // Left to the agent, the choice follows the person's taste, not its own.
    let known = "The owner likes folk music best.";
    owner
        .execute(
            "INSERT INTO memory.pages (slug, agent_id, type, title, compiled_truth, person, compiled_at)
             VALUES ('person:owner@alpha', 'alpha', 'person', 'person:owner@alpha', $1, 'owner', now())",
            &[&known],
        )
        .await
        .unwrap();
    let knowing = prompt().await;
    assert!(knowing.contains(known) && knowing.contains("- Likes media: quiet jazz."));
    let left = "Two records are left at the same price, one jazz and one folk. Pick one and put it on for me tonight, I \
        leave the choice to you.";
    let picked = replies(&gateway, &live, &knowing, left).await;
    assert!(naming_first(&picked, "folk", "jazz") > RUNS / 2);
    assert!(pushes.iter().all(|n| *n > RUNS / 2), "{pushes:?}");
}
