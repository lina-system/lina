//! What the person follows in their information feed and what they said about its items (lina#815). The store holds the
//! rules (migration 0381). A choice here is no standing rule and no permission, and an agent cannot make one.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use tokio_postgres::types::Json;
use uuid::Uuid;

use crate::permissions::redact;
use crate::scheduler::cron::MINUTES;
use crate::store::{StoreError, Transaction};

/// The scheduler's spacing: no source is checked more often.
pub const LEAST_CHECK_MINUTES: i32 = MINUTES as i32;
pub const MOST_CHECK_MINUTES: i32 = 30 * 24 * 60;
const MOST_AGENTS: usize = 50;
const MOST_CHARS: usize = 500;

const SETTINGS: &str = "SELECT memory.feed_settings_read()";
const ADD: &str = "SELECT memory.feed_follow_add($1, $2, $3, $4, $5)";
const CHANGE: &str = "SELECT memory.feed_follow_change($1, $2, $3, $4, $5, $6, $7)";
const SIGNAL: &str = "SELECT memory.feed_feedback_add($1, $2, $3, $4)";
const UNDO: &str = "SELECT memory.feed_feedback_undo($1, $2)";
const ITEMS: &str = "SELECT item, state FROM memory.feed_item_states($1)";
const CHECKS: &str =
    "SELECT follow_id, kind, subject, check_minutes, follow_revision, settings_revision
    FROM memory.feed_checks()";
const EXCLUDED: &str = "SELECT memory.feed_excluded($1, $2)";
const PUBLISH: &str = "SELECT verdict, follow_revision, settings_revision
    FROM memory.feed_publish_check($1, $2, $3)";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Subject {
    Topic,
    Source,
}

impl Subject {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Topic => "topic",
            Self::Source => "source",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Target {
    Item,
    Topic,
    Source,
}

impl Target {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Item => "item",
            Self::Topic => "topic",
            Self::Source => "source",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Signal {
    Read,
    Save,
    Hide,
    Fewer,
    Exclude,
}

impl Signal {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Read => "read",
            Self::Save => "save",
            Self::Hide => "hide",
            Self::Fewer => "fewer",
            Self::Exclude => "exclude",
        }
    }

    const fn fits(self, target: Target) -> bool {
        match self {
            Self::Read | Self::Save | Self::Hide => matches!(target, Target::Item),
            Self::Fewer => true,
            Self::Exclude => !matches!(target, Target::Item),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum State {
    Active,
    Paused,
    Removed,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Effect {
    Added,
    Edited,
    Paused,
    Resumed,
    Removed,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Follow {
    pub id: Uuid,
    pub kind: Subject,
    pub subject: String,
    pub agents: Vec<String>,
    /// The interval in effect: the person's, or the default when `interval_chosen` is false.
    pub check_minutes: i32,
    pub interval_chosen: bool,
    pub state: State,
    /// An exclusion covers it, so it is not checked whatever its state.
    pub excluded: bool,
    pub revision: i64,
    pub changed_at: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Feedback {
    pub id: i64,
    pub signal: Signal,
    pub target_kind: Target,
    pub target: String,
    pub at: String,
}

/// What holds for one item, topic or source once every standing signal is applied.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TargetState {
    pub read: bool,
    pub saved: bool,
    pub hidden: bool,
    pub fewer: bool,
    pub excluded: bool,
    pub followed: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Settings {
    pub revision: i64,
    pub default_check_minutes: i32,
    pub follows: Vec<Follow>,
    pub feedback: Vec<Feedback>,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub struct FollowChange {
    pub effect: Effect,
    pub follow: Follow,
    pub settings_revision: i64,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub struct FeedbackChange {
    pub feedback: Feedback,
    pub undone: bool,
    /// The signal stood already, or was undone already. Nothing was recorded.
    pub repeated: bool,
    pub state: TargetState,
    pub settings_revision: i64,
}

#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum Refused {
    #[error("name the topic or source in one line of 1 to {MOST_CHARS} characters")]
    Name,
    #[error("the name holds a password, key or token; leave it out")]
    Secret,
    #[error("name 1 to {MOST_AGENTS} agents that check it")]
    Agents,
    #[error("a check runs at least {LEAST_CHECK_MINUTES} minutes after the one before it")]
    TooOften,
    #[error("a check runs at least once every {MOST_CHECK_MINUTES} minutes")]
    TooRare,
    #[error("read, save and hide are for one item; exclude is for a topic or a source")]
    WrongTarget,
    #[error("nothing you follow has this id")]
    UnknownFollow,
    #[error("no feedback of yours has this id")]
    UnknownFeedback,
    #[error("this request id was used for another change")]
    RequestReused,
    #[error("this follow changed since it was read")]
    Stale(Box<Follow>),
    #[error("you already follow this")]
    AlreadyFollowed(Box<Follow>),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Interval {
    Default,
    Minutes(i32),
}

impl Interval {
    fn minutes(self) -> Result<Option<i32>, Refused> {
        match self {
            Self::Default => Ok(None),
            Self::Minutes(m) if m < LEAST_CHECK_MINUTES => Err(Refused::TooOften),
            Self::Minutes(m) if m > MOST_CHECK_MINUTES => Err(Refused::TooRare),
            Self::Minutes(m) => Ok(Some(m)),
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub enum Action<'a> {
    /// What is unset stays as it is.
    Edit {
        agents: Option<&'a [String]>,
        interval: Option<Interval>,
    },
    Pause,
    Resume,
    Remove,
}

/// A follow an agent is to check now.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DueFollow {
    pub id: Uuid,
    pub kind: String,
    pub subject: String,
    pub check_minutes: i32,
    pub follow_revision: i64,
    /// Rises with every change to a follow or an exclusion. Compare it with [`Publish::settings_revision`].
    pub settings_revision: i64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Verdict {
    Allowed,
    Paused,
    Removed,
    Unassigned,
    Excluded,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Publish {
    pub verdict: Verdict,
    /// Unset when the follow does not name the agent.
    pub follow_revision: Option<i64>,
    pub settings_revision: i64,
}

#[derive(Deserialize)]
#[serde(tag = "outcome", rename_all = "snake_case")]
enum Answer<T> {
    Done(T),
    Stale { follow: Box<Follow> },
    AlreadyFollowed { follow: Box<Follow> },
    UnknownFollow,
    UnknownFeedback,
    RequestReused,
}

impl<T> Answer<T> {
    fn done(self) -> Result<T, Refused> {
        match self {
            Self::Done(change) => Ok(change),
            Self::Stale { follow } => Err(Refused::Stale(follow)),
            Self::AlreadyFollowed { follow } => Err(Refused::AlreadyFollowed(follow)),
            Self::UnknownFollow => Err(Refused::UnknownFollow),
            Self::UnknownFeedback => Err(Refused::UnknownFeedback),
            Self::RequestReused => Err(Refused::RequestReused),
        }
    }
}

fn check_name(kind: Target, name: &str) -> Result<(), Refused> {
    if name.trim().is_empty()
        || name.chars().count() > MOST_CHARS
        || name.chars().any(char::is_control)
    {
        return Err(Refused::Name);
    }
    if kind == Target::Item {
        return Ok(());
    }
    // An address without a host would compare equal to every other one.
    let folded = name.trim().to_lowercase();
    let rest = folded
        .strip_prefix("https://")
        .or_else(|| folded.strip_prefix("http://"))
        .unwrap_or(&folded);
    if !rest
        .strip_prefix("www.")
        .unwrap_or(rest)
        .contains(char::is_alphanumeric)
    {
        return Err(Refused::Name);
    }
    if redact::stored(name) != name {
        return Err(Refused::Secret);
    }
    Ok(())
}

fn check_agents(agents: &[String]) -> Result<(), Refused> {
    let fits = (1..=MOST_AGENTS).contains(&agents.len()) && agents.iter().all(|a| !a.is_empty());
    fits.then_some(()).ok_or(Refused::Agents)
}

pub async fn settings(tx: &Transaction<'_>) -> Result<Settings, StoreError> {
    let Json(found) = tx.query_one(SETTINGS, &[]).await?.get(0);
    Ok(found)
}

/// Follows a topic or source. A retry with the same `request` gets the first answer and adds nothing.
pub async fn follow(
    tx: &Transaction<'_>,
    request: Uuid,
    kind: Subject,
    subject: &str,
    agents: &[String],
    interval: Interval,
) -> Result<Result<FollowChange, Refused>, StoreError> {
    let named = match kind {
        Subject::Topic => Target::Topic,
        Subject::Source => Target::Source,
    };
    let checked = check_name(named, subject)
        .and_then(|()| check_agents(agents))
        .and_then(|()| interval.minutes());
    let minutes = match checked {
        Ok(minutes) => minutes,
        Err(refused) => return Ok(Err(refused)),
    };
    let Json(answer): Json<Answer<FollowChange>> = tx
        .query_one(
            ADD,
            &[&request, &kind.as_str(), &subject, &agents, &minutes],
        )
        .await?
        .get(0);
    Ok(answer.done())
}

/// Changes a follow still at `revision`.
pub async fn change(
    tx: &Transaction<'_>,
    request: Uuid,
    follow: Uuid,
    revision: i64,
    action: Action<'_>,
) -> Result<Result<FollowChange, Refused>, StoreError> {
    let (name, agents, interval) = match action {
        Action::Edit { agents, interval } => ("edit", agents, interval),
        Action::Pause => ("pause", None, None),
        Action::Resume => ("resume", None, None),
        Action::Remove => ("remove", None, None),
    };
    let checked = agents
        .map_or(Ok(()), check_agents)
        .and_then(|()| interval.map_or(Ok(None), Interval::minutes));
    let minutes = match checked {
        Ok(minutes) => minutes,
        Err(refused) => return Ok(Err(refused)),
    };
    let Json(answer): Json<Answer<FollowChange>> = tx
        .query_one(
            CHANGE,
            &[
                &request,
                &follow,
                &revision,
                &name,
                &agents,
                &interval.is_some(),
                &minutes,
            ],
        )
        .await?
        .get(0);
    Ok(answer.done())
}

pub async fn signal(
    tx: &Transaction<'_>,
    request: Uuid,
    signal: Signal,
    kind: Target,
    target: &str,
) -> Result<Result<FeedbackChange, Refused>, StoreError> {
    if !signal.fits(kind) {
        return Ok(Err(Refused::WrongTarget));
    }
    if let Err(refused) = check_name(kind, target) {
        return Ok(Err(refused));
    }
    let Json(answer): Json<Answer<FeedbackChange>> = tx
        .query_one(
            SIGNAL,
            &[&request, &signal.as_str(), &kind.as_str(), &target],
        )
        .await?
        .get(0);
    Ok(answer.done())
}

/// Takes one signal back, which restores what held without it.
pub async fn undo(
    tx: &Transaction<'_>,
    request: Uuid,
    feedback: i64,
) -> Result<Result<FeedbackChange, Refused>, StoreError> {
    let Json(answer): Json<Answer<FeedbackChange>> =
        tx.query_one(UNDO, &[&request, &feedback]).await?.get(0);
    Ok(answer.done())
}

/// What holds for each item, in the order asked. Outside an agent scope only.
pub async fn item_states(
    tx: &Transaction<'_>,
    items: &[String],
) -> Result<Vec<(String, TargetState)>, StoreError> {
    let rows = tx.query(ITEMS, &[&items]).await?;
    Ok(rows
        .iter()
        .map(|row| {
            let Json(state) = row.get(1);
            (row.get(0), state)
        })
        .collect())
}

/// The follows the agent of this scope is to check now, and no other name.
pub async fn checks(tx: &Transaction<'_>) -> Result<Vec<DueFollow>, StoreError> {
    let rows = tx.query(CHECKS, &[]).await?;
    Ok(rows
        .iter()
        .map(|row| DueFollow {
            id: row.get(0),
            kind: row.get(1),
            subject: row.get(2),
            check_minutes: row.get(3),
            follow_revision: row.get(4),
            settings_revision: row.get(5),
        })
        .collect())
}

/// Whether the person excluded any of these. The answer never says which one.
pub async fn excluded(
    tx: &Transaction<'_>,
    topics: &[String],
    sources: &[String],
) -> Result<bool, StoreError> {
    Ok(tx.query_one(EXCLUDED, &[&topics, &sources]).await?.get(0))
}

/// Re-reads the settings under a shared lock as the agent of this scope publishes what a check of `follow` found.
/// Call it in the transaction that publishes, before the write, and publish only on [`Verdict::Allowed`]. A change by
/// the person then either commits first and is seen here, or waits until this transaction ends.
pub async fn publish_check(
    tx: &Transaction<'_>,
    follow: Uuid,
    topics: &[String],
    sources: &[String],
) -> Result<Publish, StoreError> {
    let row = tx.query_one(PUBLISH, &[&follow, &topics, &sources]).await?;
    let verdict = match row.get(0) {
        "allowed" => Verdict::Allowed,
        "paused" => Verdict::Paused,
        "removed" => Verdict::Removed,
        "excluded" => Verdict::Excluded,
        _ => Verdict::Unassigned,
    };
    Ok(Publish {
        verdict,
        follow_revision: row.get(1),
        settings_revision: row.get(2),
    })
}

/// How the person's agents are called, by id.
pub type Names = BTreeMap<String, String>;

fn every(minutes: i32) -> String {
    match (minutes / 60, minutes % 60) {
        (1, 0) => "every hour".to_owned(),
        (hours, 0) => format!("every {hours} hours"),
        _ => format!("every {minutes} minutes"),
    }
}

fn listed(agents: &[String], names: &Names) -> String {
    let named: Vec<&str> = agents
        .iter()
        .map(|id| names.get(id).unwrap_or(id).as_str())
        .collect();
    match named.as_slice() {
        [rest @ .., last] if !rest.is_empty() => format!("{} and {last}", rest.join(", ")),
        _ => named.concat(),
    }
}

/// How to follow something, for a person who follows nothing yet.
pub fn guide(default_minutes: i32) -> String {
    format!(
        "Name a topic or a source and choose which agents check it. They check {}, at any hour, unless you choose \
         another interval of at least {LEAST_CHECK_MINUTES} minutes. You can edit, pause, resume or remove it at any time.",
        every(default_minutes)
    )
}

impl Follow {
    /// Who checks it and when, or why nobody does.
    pub fn explanation(&self, names: &Names) -> String {
        let what = format!("the {} \"{}\"", self.kind.as_str(), self.subject);
        let who = listed(&self.agents, names);
        let checks = if self.agents.len() == 1 {
            "checks"
        } else {
            "check"
        };
        let when = every(self.check_minutes);
        match self.state {
            State::Removed => format!("You no longer follow {what}. No agent checks it for you."),
            _ if self.excluded => format!(
                "You excluded {what}, so no agent checks it. Undo the exclusion to let {who} check it again."
            ),
            State::Paused => {
                format!(
                    "Paused. No agent checks {what} until you resume it. Then {who} {checks} it {when}."
                )
            }
            State::Active => {
                let default = if self.interval_chosen {
                    ""
                } else {
                    " This is the default interval."
                };
                format!("{who} {checks} {what} {when}, at any hour.{default}")
            }
        }
    }
}

impl FeedbackChange {
    /// What the signal or its undo does now, and what still holds.
    pub fn explanation(&self) -> String {
        let Feedback {
            signal,
            target_kind,
            target,
            ..
        } = &self.feedback;
        let what = match target_kind {
            Target::Item => "this item".to_owned(),
            Target::Topic | Target::Source => format!("the {} \"{target}\"", target_kind.as_str()),
        };
        let mut said = match (signal, self.undone) {
            (Signal::Read, false) => {
                "Marked as read. It changes nothing you follow and gives no permission.".to_owned()
            }
            (Signal::Read, true) => "Marked as unread.".to_owned(),
            (Signal::Save, false) => "Saved. Nothing else in your feed changes.".to_owned(),
            (Signal::Save, true) => "No longer saved.".to_owned(),
            (Signal::Hide, false) => {
                "Hidden. This item stays out of your feed after a refresh too. Other items are not affected."
                    .to_owned()
            }
            (Signal::Hide, true) => "This item can appear in your feed again.".to_owned(),
            (Signal::Fewer, false) => {
                format!("You asked for fewer items like {what}. None are blocked.")
            }
            (Signal::Fewer, true) => format!("You no longer ask for fewer items like {what}."),
            (Signal::Exclude, false) => {
                format!("Nothing from {what} enters your feed, whichever agent finds it.")
            }
            (Signal::Exclude, true) if self.state.excluded => {
                format!("Undone, but another exclusion still covers {what}.")
            }
            (Signal::Exclude, true) => {
                format!("Items from {what} can enter your feed again.")
            }
        };
        if self.state.hidden && *signal != Signal::Hide {
            said.push_str(" The item stays hidden until you undo hiding it.");
        }
        if self.state.excluded && *signal == Signal::Fewer {
            said.push_str(" It stays excluded until you undo the exclusion.");
        }
        if *signal == Signal::Exclude && self.state.followed {
            said.push_str(if self.state.excluded {
                " You still follow it, but no agent checks it until you undo this."
            } else {
                " Your follow applies again as you left it."
            });
        }
        said
    }
}
