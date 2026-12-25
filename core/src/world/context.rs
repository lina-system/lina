// SPDX-License-Identifier: LicenseRef-LINA-Module-1.0
//! Per-request World context slot (`docs/core/world.md`, `docs/core/pages.md`).
//!
//! Assembles an agent's fictional World event recall and private feeling state right before a turn
//! is launched. Nothing rendered here is persisted into `talk.messages`, `talk.conversations.system_prompt`,
//! `talk.session_lines`, or summary inputs.

use std::fmt::Write as _;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use chrono::{DateTime, Utc};

use crate::store::{AgentId, Store, StoreError, Transaction};
use crate::world::{bonds, friendships};

/// Server-set marker identifying fictional World records separately from trust grades.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FictionOrigin {
    World,
}

/// Identity and revision of an original record a World entry depends on.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SourceRef {
    pub message_id: i64,
    pub revision: String,
}

/// A fictional event the owning agent may recall as labelled context.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WorldEventRecall {
    pub id: String,
    pub revision: String,
    pub summary: String,
    pub origin: FictionOrigin,
    pub sources: Vec<SourceRef>,
}

/// Bond state and ephemeral per-turn situational facts restricted to eligible social requests.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BondSlot {
    pub state: crate::world::bonds::BondState,
    pub display_override: Option<crate::world::bonds::DisplayRule>,
    pub heavy_news: bool,
    pub reluctant_reply: bool,
}

/// An inner note whose words `PrivateFeeling::inner_text` carries, kept for the turn's receipt.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InnerUse {
    pub note_id: String,
    pub words: String,
    pub source_message: Option<i64>,
}

/// Private feeling state restricted to eligible social requests of the owning agent.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PrivateFeeling {
    pub mood: Option<String>,
    pub held_lines: Vec<String>,
    pub inner_text: Option<String>,
    pub inner_uses: Vec<InnerUse>,
    pub sources: Vec<SourceRef>,
    pub bond: Option<BondSlot>,
}

/// World state snapshot supplied for one agent at request assembly time.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Snapshot {
    pub agent: String,
    pub enabled: bool,
    pub events: Vec<WorldEventRecall>,
    pub private_feeling: Option<PrivateFeeling>,
}

impl Snapshot {
    pub fn disabled(agent: impl Into<String>) -> Self {
        Self {
            agent: agent.into(),
            enabled: false,
            events: Vec::new(),
            private_feeling: None,
        }
    }

    pub fn has_candidates(&self) -> bool {
        self.enabled && (!self.events.is_empty() || self.private_feeling.is_some())
    }
}

/// Eligibility classification decided by request and reader, never by surface.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RequestKind {
    EligibleSocial,
    ProtectedWork,
    SameAgentGoal,
    Worker,
    OtherAgent,
}

/// Classifies a conversation or goal turn for per-request World context assembly.
#[expect(
    clippy::too_many_arguments,
    reason = "each flag represents an independent eligibility gate on the turn"
)]
pub fn request_kind(
    is_goal: bool,
    owner_talk: bool,
    routine: bool,
    reset_reply: bool,
    awaiting: bool,
    final_record: bool,
    handoff_review: bool,
    protected_work: bool,
) -> RequestKind {
    if handoff_review || final_record {
        RequestKind::ProtectedWork
    } else if is_goal {
        RequestKind::SameAgentGoal
    } else if protected_work || !owner_talk || routine || reset_reply || awaiting {
        RequestKind::ProtectedWork
    } else {
        RequestKind::EligibleSocial
    }
}

/// Whether `bond_reply` must read the reply of this turn before it is sent. An extra turn (`awaiting`) speaks to the
/// person too, so its reply is checked although its request carries no private feeling. A turn that has used a tool, or
/// was given the findings of a background job, did work (`worked`), and accepted work is delivered whatever the judge
/// says (lina#181).
#[expect(
    clippy::too_many_arguments,
    reason = "takes the same independent gates as request_kind"
)]
pub fn reply_is_checked(
    is_goal: bool,
    owner_talk: bool,
    routine: bool,
    reset_reply: bool,
    awaiting: bool,
    final_record: bool,
    handoff_review: bool,
    protected_work: bool,
    worked: bool,
) -> bool {
    !worked
        && request_kind(
            is_goal,
            owner_talk || awaiting,
            routine,
            reset_reply,
            false,
            final_record,
            handoff_review,
            protected_work,
        ) == RequestKind::EligibleSocial
}

pub type SnapshotFuture<'a> =
    Pin<Box<dyn Future<Output = Result<Snapshot, StoreError>> + Send + 'a>>;

/// Supplies the current World snapshot for an agent on demand.
pub trait Provider: Send + Sync {
    fn snapshot<'a>(&'a self, agent: &'a AgentId) -> SnapshotFuture<'a>;
}

/// Whether private feeling may reach a social request: World is on and a judge model can check the
/// reply before it is sent. Without a judge the guard could only hold every reply back.
pub async fn feeling_is_live(tx: &Transaction<'_>) -> Result<bool, StoreError> {
    Ok(friendships::is_enabled(tx).await?
        && crate::platform::settings::judge_model(tx).await?.is_some())
}

/// Clock hook for deterministic mood decay in tests.
pub type Clock = Arc<dyn Fn() -> DateTime<Utc> + Send + Sync>;

pub fn system_clock() -> Clock {
    Arc::new(|| DateTime::<Utc>::from(std::time::SystemTime::now()))
}

/// Reads the snapshot from the store on every request, so turning World off, a correction or a
/// forgotten source takes effect on the next one.
pub struct Live {
    store: Store,
    clock: Clock,
}

impl Live {
    pub fn new(store: Store, clock: Clock) -> Self {
        Self { store, clock }
    }
}

impl Provider for Live {
    fn snapshot<'a>(&'a self, agent: &'a AgentId) -> SnapshotFuture<'a> {
        Box::pin(async move {
            let now = (self.clock)();
            self.store
                .scoped(agent, async |tx| {
                    let mut snapshot = friendships::load_context_snapshot(tx, agent).await?;
                    if !feeling_is_live(tx).await? {
                        snapshot.private_feeling = None;
                        return Ok(snapshot);
                    }
                    let state = bonds::read(tx, agent, bonds::OWNER_PERSON_ID, now).await?;
                    snapshot
                        .private_feeling
                        .get_or_insert_with(PrivateFeeling::default)
                        .bond = Some(BondSlot {
                        state,
                        display_override: None,
                        heavy_news: false,
                        reluctant_reply: false,
                    });
                    Ok(snapshot)
                })
                .await
        })
    }
}

/// Default provider used when World simulation is off or unconfigured.
pub struct Disabled;

impl Provider for Disabled {
    fn snapshot<'a>(&'a self, agent: &'a AgentId) -> SnapshotFuture<'a> {
        Box::pin(async move { Ok(Snapshot::disabled(agent.as_str())) })
    }
}

/// Collects every `talk.messages` ID referenced by `snapshot` for live revision verification.
pub fn source_message_ids(snapshot: &Snapshot) -> Vec<i64> {
    let mut ids = Vec::new();
    for event in &snapshot.events {
        ids.extend(event.sources.iter().map(|s| s.message_id));
    }
    if let Some(feeling) = &snapshot.private_feeling {
        ids.extend(feeling.sources.iter().map(|s| s.message_id));
    }
    ids.sort_unstable();
    ids.dedup();
    ids
}

/// How much private feeling an eligible social request carries.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FeelingScope {
    Full,
    /// The one retry after the guard refused a reply: neither the mood nor the inner layer.
    WithoutMood,
    /// The reply is not held for a check, so nothing private may shape it.
    Unchecked,
}

/// The slot one request carries.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Slot {
    pub text: String,
    /// The held and inner lines in `text`, so the reply check knows exactly what this request was given.
    pub held_lines: Vec<String>,
    /// The inner notes whose words `text` carries.
    pub inner: Vec<InnerUse>,
}

/// Renders the ephemeral World slot for `reader` and `request`.
///
/// `is_current` verifies that each referenced original is still live (not forgotten) and matches
/// the recorded revision. Returns `None` when World is off, `reader` does not own `snapshot`, the
/// request is ineligible, or no live entry survives.
pub fn render_slot(
    snapshot: &Snapshot,
    reader: &str,
    request: RequestKind,
    is_current: impl Fn(&SourceRef) -> bool,
) -> Option<String> {
    render_slot_scoped(snapshot, reader, request, FeelingScope::Full, is_current).map(|s| s.text)
}

/// Renders the ephemeral World slot with the private feeling `scope` allows.
pub fn render_slot_scoped(
    snapshot: &Snapshot,
    reader: &str,
    request: RequestKind,
    scope: FeelingScope,
    is_current: impl Fn(&SourceRef) -> bool,
) -> Option<Slot> {
    if !snapshot.enabled || snapshot.agent != reader {
        return None;
    }
    let include_feeling = match request {
        RequestKind::EligibleSocial => scope != FeelingScope::Unchecked,
        RequestKind::SameAgentGoal => false,
        RequestKind::ProtectedWork | RequestKind::Worker | RequestKind::OtherAgent => return None,
    };

    let (mut sections, mut held_lines, mut inner) = (Vec::new(), Vec::new(), Vec::new());
    if include_feeling
        && let Some(feeling) = &snapshot.private_feeling
        && feeling.sources.iter().all(&is_current)
        && let Some(block) = render_feeling(feeling, scope == FeelingScope::WithoutMood)
    {
        sections.push(block);
        held_lines = held(feeling).map(str::to_owned).collect();
        if scope == FeelingScope::Full {
            inner.clone_from(&feeling.inner_uses);
            held_lines.extend(
                inner
                    .iter()
                    .flat_map(|note| note.words.lines().map(str::to_owned)),
            );
        }
    }

    let recall: Vec<&WorldEventRecall> = snapshot
        .events
        .iter()
        .filter(|e| {
            e.origin == FictionOrigin::World
                && !e.summary.trim().is_empty()
                && e.sources.iter().all(&is_current)
        })
        .collect();
    if !recall.is_empty() {
        sections.push(render_recall(&recall));
    }

    (!sections.is_empty()).then(|| Slot {
        text: sections.join("\n\n"),
        held_lines,
        inner,
    })
}

/// Appends a rendered ephemeral slot at the end of a prompt so the frozen prefix stays intact.
pub fn append_slot(base_prompt: &str, slot: Option<&str>) -> String {
    match slot {
        Some(slot) if !slot.is_empty() => format!("{base_prompt}\n\n{slot}"),
        _ => base_prompt.to_owned(),
    }
}

fn held(feeling: &PrivateFeeling) -> impl Iterator<Item = &str> {
    feeling
        .held_lines
        .iter()
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
}

fn render_feeling(feeling: &PrivateFeeling, omit_mood: bool) -> Option<String> {
    let mut lines = Vec::new();
    if let Some(bond) = &feeling.bond
        && let Some(rendered) = crate::world::bonds::render_bond_state(
            &bond.state,
            bond.display_override.as_ref(),
            bond.heavy_news,
            bond.reluctant_reply,
            omit_mood,
        )
    {
        lines.push(rendered);
    }
    if !omit_mood
        && let Some(mood) = feeling
            .mood
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
    {
        lines.push(format!("Mood: {mood}"));
    }
    if held(feeling).next().is_some() {
        lines.push("Held:".to_owned());
        lines.extend(held(feeling).map(|line| format!("- {line}")));
    }
    if !omit_mood
        && let Some(inner) = feeling
            .inner_text
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
    {
        lines.push(format!("Inner: {inner}"));
    }
    (!lines.is_empty()).then(|| format!("## Private state\n{}", lines.join("\n")))
}

fn render_recall(events: &[&WorldEventRecall]) -> String {
    let mut out = String::from(
        "## World recall (fictional)\n\
         Fictional experience from this agent's own world. Not a real fact, deadline, intent, or permission.",
    );
    for event in events {
        let _ = write!(
            out,
            "\n- [world:{}@{}] {}",
            event.id.trim(),
            event.revision.trim(),
            event.summary.trim()
        );
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn src(id: i64, rev: &str) -> SourceRef {
        SourceRef {
            message_id: id,
            revision: rev.to_owned(),
        }
    }

    fn planted(enabled: bool) -> Snapshot {
        Snapshot {
            agent: "alpha".to_owned(),
            enabled,
            events: vec![WorldEventRecall {
                id: "ev-1".to_owned(),
                revision: "r1".to_owned(),
                summary: "Visited the lantern cafe after the drizzle.".to_owned(),
                origin: FictionOrigin::World,
                sources: vec![src(1, "1:10")],
            }],
            private_feeling: Some(PrivateFeeling {
                mood: Some("quietly annoyed".to_owned()),
                held_lines: vec!["Did not mention the brushed-off warning.".to_owned()],
                inner_text: Some("Felt sidelined when the note went unread.".to_owned()),
                inner_uses: Vec::new(),
                sources: vec![src(1, "1:10")],
                bond: None,
            }),
        }
    }

    #[test]
    fn social_gets_both_and_goal_gets_only_labelled_recall() {
        let snap = planted(true);
        let social = render_slot(&snap, "alpha", RequestKind::EligibleSocial, |_| true).unwrap();
        assert!(social.contains("quietly annoyed"));
        assert!(social.contains("Did not mention the brushed-off warning."));
        assert!(social.contains("Felt sidelined when the note went unread."));
        assert!(social.contains("[world:ev-1@r1] Visited the lantern cafe after the drizzle."));

        let goal = render_slot(&snap, "alpha", RequestKind::SameAgentGoal, |_| true).unwrap();
        assert!(goal.contains("World recall (fictional)"));
        assert!(goal.contains("[world:ev-1@r1] Visited the lantern cafe after the drizzle."));
        assert!(!goal.contains("quietly annoyed"));
        assert!(!goal.contains("Did not mention the brushed-off warning."));
        assert!(!goal.contains("Felt sidelined when the note went unread."));
    }

    #[test]
    fn ineligible_requests_other_agents_disabled_and_stale_sources_get_none() {
        let snap = planted(true);
        for req in [
            RequestKind::ProtectedWork,
            RequestKind::Worker,
            RequestKind::OtherAgent,
        ] {
            assert_eq!(render_slot(&snap, "alpha", req, |_| true), None);
        }
        assert_eq!(
            render_slot(&snap, "beta", RequestKind::EligibleSocial, |_| true),
            None
        );
        assert_eq!(
            render_slot(
                &planted(false),
                "alpha",
                RequestKind::EligibleSocial,
                |_| true
            ),
            None
        );
        assert_eq!(
            render_slot(&snap, "alpha", RequestKind::EligibleSocial, |s| {
                s.revision == "1:11"
            }),
            None
        );
    }

    #[test]
    fn a_reply_that_is_not_checked_gets_recall_and_nothing_private() {
        let snap = planted(true);
        let slot = |scope| {
            render_slot_scoped(&snap, "alpha", RequestKind::EligibleSocial, scope, |_| true)
                .unwrap()
        };
        let unchecked = slot(FeelingScope::Unchecked);
        assert!(unchecked.text.starts_with("## World recall (fictional)"));
        assert!(!unchecked.text.contains("Private state"));
        assert_eq!(unchecked.held_lines, [""; 0]);

        // The one retry drops the mood and still carries, and names, the held line.
        let retry = slot(FeelingScope::WithoutMood);
        assert!(!retry.text.contains("quietly annoyed"));
        assert_eq!(
            retry.held_lines,
            ["Did not mention the brushed-off warning."]
        );
        assert!(retry.text.contains(&retry.held_lines[0]));
    }

    #[test]
    fn append_slot_preserves_prefix_and_omits_empty_slot() {
        assert_eq!(append_slot("BASE\n\nPERSONA", None), "BASE\n\nPERSONA");
        assert_eq!(
            append_slot("BASE\n\nPERSONA", Some("## Private state\nMood: calm")),
            "BASE\n\nPERSONA\n\n## Private state\nMood: calm"
        );
    }
}
