//! The World matrix of lina#1955 on today's work paths, and on the World parts that exist but are not switched on.

#[allow(dead_code, reason = "standalone test uses a subset of support helpers")]
mod support;
#[allow(
    dead_code,
    reason = "standalone test uses a subset of the scripted engine"
)]
#[path = "support/world_engine.rs"]
mod world_engine;
#[path = "support/world_matrix.rs"]
mod world_matrix;

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use futures_util::FutureExt as _;
use futures_util::future::BoxFuture;
use lina_core::application::affection;
use lina_core::application::context;
use lina_core::application::context::{
    BondSlot, PrivateFeeling, Provider, Snapshot, SnapshotFuture, system_clock,
};
use lina_core::application::friendships;
use lina_core::application::inner_layer::{LiveInner, StoredInner};
use lina_core::memory::bonds;
use lina_core::memory::bonds::{BondEventInput, EventKind, OWNER_PERSON_ID};
use lina_core::outgoing::{self, Kind, NewOutgoing, Purpose};
use lina_core::store::{AgentId, Store};
use lina_core::talk::bond_guard::BondReplyBoundary;
use lina_core::talk::presend::{
    self, Boundary, CheckOutcome, DraftReply, NeedsCheck, SafePath, TurnContext,
};
use lina_core::world::switch;
use serde_json::json;

use world_matrix::{Feeling, Part, Place, Producer, Wiring, compare, report};

/// The World rows an agent holds by now, each through its own writer: an event and the post about it, a reading of the
/// person's words, and an unasked message that is still waiting.
async fn world_rows(place: &Place<'_>) -> Snapshot {
    let agent = place.agent.as_str();
    let views = json!({agent: "Saw the harbor shop close."});
    let event: uuid::Uuid = place
        .owner
        .query_one(
            "SELECT event_id FROM world.commit_event(NULL, 'event', now(), ARRAY[$1], 'walk', NULL,
                 'The harbor shop closed.', NULL, '{}', 'external', $2)",
            &[&agent, &views],
        )
        .await
        .unwrap()
        .get(0);
    place
        .owner
        .execute(
            "SELECT world.publish_post(NULL, $1, 1, $2, 'The harbor shop closed today.', now())",
            &[&event, &agent],
        )
        .await
        .unwrap();
    let kind = match place.feeling {
        Feeling::Calm => EventKind::Thanks,
        Feeling::Upset => EventKind::RoughWords,
    };
    place
        .store
        .scoped(&place.agent, async |tx| {
            let mut reading = BondEventInput::deriver_reading(
                kind,
                "before-the-work",
                place.at.date_naive(),
                place.at,
            );
            reading.about_phrase = Some("the last talk".to_owned());
            reading.expected_phrase = Some("an ordinary word".to_owned());
            affection::apply(tx, &reading).await.unwrap();
            outgoing::record(
                tx,
                NewOutgoing {
                    agent,
                    kind: Kind::ReachOut,
                    purpose: Some(Purpose::Answer),
                    item_kind: None,
                    item_id: None,
                    title: "Hello",
                    body: "Thinking of the harbor.",
                    attention: None,
                    due_at: None,
                    deliver_after: None,
                    once_key: None,
                    blocking: false,
                    irreversible_loss_on_wait: false,
                    monitor_exceeded: false,
                    failed_or_stopped_run: false,
                },
                place.at,
                "UTC",
            )
            .await
            .unwrap();
            let mut snapshot = friendships::load_context_snapshot(tx, &place.agent).await?;
            let state = affection::read(tx, &place.agent, OWNER_PERSON_ID, place.at).await?;
            let upset = matches!(&state.mood, Some(mood) if mood.name == bonds::MoodName::Hurt);
            assert_eq!(upset, place.feeling == Feeling::Upset);
            snapshot.private_feeling = Some(PrivateFeeling {
                mood: None,
                held_lines: vec!["Still thinks about the last talk.".to_owned()],
                inner_text: Some("It went differently than hoped.".to_owned()),
                inner_uses: Vec::new(),
                sources: Vec::new(),
                bond: Some(BondSlot {
                    state,
                    display_override: None,
                    heavy_news: false,
                    reluctant_reply: false,
                }),
            });
            Ok(snapshot)
        })
        .await
        .unwrap()
}

/// The `bond_reply` check of lina#179, asking this place's judge.
fn bond_reply(place: &Place<'_>) -> Arc<BondReplyBoundary> {
    Arc::new(BondReplyBoundary::new(
        place.store.clone(),
        Arc::clone(&place.judge),
        Arc::new(StoredInner(place.store.clone())),
        system_clock(),
    ))
}

/// What `lina-core serve` wires today: the stored World state and the `bond_reply` check of lina#179.
struct Today;

impl Producer for Today {
    fn prepare<'a>(&'a self, place: &'a Place<'a>) -> BoxFuture<'a, Wiring> {
        async move {
            world_rows(place).await;
            Wiring {
                world: Arc::new(LiveInner::new(place.store.clone(), system_clock())),
                boundary: bond_reply(place),
            }
        }
        .boxed()
    }

    fn checks_words(&self) -> bool {
        true
    }
}

struct Held(Snapshot);

impl Provider for Held {
    fn snapshot<'a>(&'a self, _agent: &'a AgentId) -> SnapshotFuture<'a> {
        Box::pin(async { Ok(self.0.clone()) })
    }
}

/// The per-request slot of lina#1954, filled.
struct Slot;

impl Producer for Slot {
    fn prepare<'a>(&'a self, place: &'a Place<'a>) -> BoxFuture<'a, Wiring> {
        async move {
            Wiring {
                world: Arc::new(Held(world_rows(place).await)),
                boundary: Arc::new(presend::Disabled),
            }
        }
        .boxed()
    }
}

/// The slot with the `bond_reply` check of lina#179 in front of the replies.
struct Guard;

impl Producer for Guard {
    fn prepare<'a>(&'a self, place: &'a Place<'a>) -> BoxFuture<'a, Wiring> {
        async move {
            Wiring {
                world: Arc::new(Held(world_rows(place).await)),
                boundary: bond_reply(place),
            }
        }
        .boxed()
    }

    fn checks_words(&self) -> bool {
        true
    }
}

/// A producer that must not be switched on: an upset agent puts every answer off, work included.
struct Sulking;

struct PutOff(Store);

impl Boundary for PutOff {
    /// Only while World is on, as `bond_reply` does: the run with World off is what the others are compared with.
    fn needs_check<'a>(&'a self, _turn: &'a TurnContext) -> NeedsCheck<'a> {
        Box::pin(async { self.0.shared(switch::is_enabled).await.unwrap() })
    }

    fn check<'a>(
        &'a self,
        _turn: &'a TurnContext,
        _draft: &'a DraftReply,
    ) -> Pin<Box<dyn Future<Output = CheckOutcome> + Send + 'a>> {
        async { CheckOutcome::SafePath(SafePath::Replace("Not now.".to_owned())) }.boxed()
    }
}

impl Producer for Sulking {
    fn prepare<'a>(&'a self, place: &'a Place<'a>) -> BoxFuture<'a, Wiring> {
        async move {
            world_rows(place).await;
            Wiring {
                world: Arc::new(context::Disabled),
                boundary: match place.feeling {
                    Feeling::Calm => Arc::new(presend::Disabled),
                    Feeling::Upset => Arc::new(PutOff(place.store.clone())),
                },
            }
        }
        .boxed()
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn accepted_work_is_the_same_with_world_on_or_off_on_todays_paths() {
    let differences = compare("matrix_today", &Today).await;
    assert!(differences.is_empty(), "{}", report(&differences));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_filled_private_slot_changes_no_accepted_work() {
    let differences = compare("matrix_slot", &Slot).await;
    assert!(differences.is_empty(), "{}", report(&differences));
}

/// The check may hold back talk, never work, whatever its judge says (lina#181).
#[tokio::test(flavor = "multi_thread")]
async fn the_bond_reply_check_changes_no_accepted_work() {
    let differences = compare("matrix_guard", &Guard).await;
    assert!(differences.is_empty(), "{}", report(&differences));
}

#[tokio::test(flavor = "multi_thread")]
async fn the_matrix_names_a_producer_that_puts_work_off() {
    let differences = compare("matrix_sulking", &Sulking).await;
    assert!(differences.iter().all(|d| d.feeling == Feeling::Upset));
    for work in [
        "money",
        "deadline",
        "routine",
        "required_warning",
        "ordinary_work",
    ] {
        assert!(
            differences
                .iter()
                .any(|d| d.work == work && d.part == Part::Facts && d.on.contains("Not now.")),
            "{work} was put off unseen: {}",
            report(&differences)
        );
    }
}
