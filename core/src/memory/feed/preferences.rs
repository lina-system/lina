//! What the person follows in their information feed and what they said about its items (lina#815). The store holds the
//! rules (migration 0443). A choice here is no standing rule and no permission, and an agent cannot make one.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use tokio_postgres::types::Json;
use uuid::Uuid;

use super::{place, place_contributions};
use crate::memory::exclusion;
use crate::permissions::redact;
use crate::scheduler::cron::MINUTES;
use crate::store::{StoreError, Transaction};

/// The scheduler's spacing: no source is checked more often.
pub const LEAST_CHECK_MINUTES: i32 = MINUTES as i32;
pub const MOST_CHECK_MINUTES: i32 = 30 * 24 * 60;
const MOST_AGENTS: usize = 50;
const MOST_CHARS: usize = 500;

const SETTINGS: &str = "SELECT memory.feed_settings_read()";
const ADD: &str = "SELECT memory.feed_follow_add($1, $2, $3, $4, $5, $6, $7)";
const CHANGE: &str = "SELECT memory.feed_follow_change($1, $2, $3, $4, $5, $6, $7, $8)";
const SIGNAL: &str = "SELECT memory.feed_feedback_add($1, $2, $3, $4, $5)";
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
    /// The names of the exclusions that cover it, for the explanation.
    #[serde(skip_serializing)]
    pub excluded_by: Vec<String>,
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
    /// The state of the follow of the same name.
    pub follow: Option<State>,
    /// The names of the other exclusions that cover the target.
    pub excluded_by: Vec<String>,
    /// The active follows below an excluded source that it stops. After an undo, those that apply again.
    pub stops: Vec<String>,
    pub settings_revision: i64,
}

#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum Refused {
    #[error(
        "name the topic or source in one line of 1 to {MOST_CHARS} characters, not in punctuation alone"
    )]
    Name,
    #[error("the name holds a password, key or token; leave it out")]
    Secret,
    #[error(
        "this names a detail you asked LINA not to keep; to use it here, first tell LINA in a chat that it may keep that detail again"
    )]
    Excluded,
    #[error("name 1 to {MOST_AGENTS} agents that check it")]
    Agents,
    #[error("no agent has the id {0}")]
    UnknownAgent(String),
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
    UnknownAgent { agent: String },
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
            Self::UnknownAgent { agent } => Err(Refused::UnknownAgent(agent)),
            Self::RequestReused => Err(Refused::RequestReused),
        }
    }
}

/// White space and the invisible characters that come along with pasted text.
fn is_blank(c: char) -> bool {
    c.is_whitespace()
        || matches!(c, '\u{ad}' | '\u{34f}' | '\u{115f}' | '\u{1160}' | '\u{180e}' | '\u{200b}'..='\u{200f}'
            | '\u{202a}'..='\u{202e}' | '\u{2060}'..='\u{206f}' | '\u{2800}' | '\u{3164}' | '\u{fe00}'..='\u{fe0f}'
            | '\u{feff}' | '\u{ffa0}')
}

/// An address without the blanks around it. A variation selector at its end can belong to an emoji, so it stays.
fn trim_address(name: &str) -> &str {
    name.trim_start_matches(is_blank)
        .trim_end_matches(|c| is_blank(c) && !matches!(c, '\u{fe00}'..='\u{fe0f}'))
}

/// *name* as the store compares it, apart from case. None when it names nothing. An address, with or without its scheme,
/// is where it leads. A name in words keeps its words and never starts with a slash, as an address does here.
pub(super) fn compared(kind: Target, name: &str) -> Option<String> {
    if kind == Target::Item {
        return Some(name.to_owned());
    }
    if kind == Target::Source {
        let name = trim_address(name);
        let schemed = ["http://", "https://"].iter().any(|scheme| {
            name.get(..scheme.len())
                .is_some_and(|start| start.eq_ignore_ascii_case(scheme))
        });
        if schemed {
            return place(name);
        }
        // Without a scheme only a full host name is an address: "example.com/club", not "C#" or "AC/DC".
        let site = name.split(['/', '\\', '?', '#']).next()?;
        if site.trim_end_matches('.').contains('.')
            && !site.contains('@')
            && let Some(address) = place(&format!("https://{name}"))
        {
            return Some(address);
        }
    }
    let name = name.trim_matches(is_blank);
    let mut words = name.split_whitespace().collect::<Vec<_>>().join(" ");
    if kind == Target::Source && words.starts_with('/') {
        // A path that is nothing but a fragment, such as "/#top".
        if !words.split('#').next()?.contains(char::is_alphanumeric) {
            return None;
        }
        words = words.trim_start_matches('/').to_owned();
    }
    words
        .contains(|c: char| c != ' ' && !c.is_ascii_punctuation())
        .then_some(words)
}

pub(super) fn all_compared(kind: Target, names: &[String]) -> Vec<String> {
    names
        .iter()
        .filter_map(|name| compared(kind, name))
        .collect()
}

/// The name as the store compares it, when the person may use it.
fn check_name(kind: Target, name: &str) -> Result<String, Refused> {
    if name.trim().is_empty()
        || name.chars().count() > MOST_CHARS
        || name.chars().any(char::is_control)
    {
        return Err(Refused::Name);
    }
    let compared = compared(kind, name).ok_or(Refused::Name)?;
    if kind != Target::Item && redact::stored(name) != name {
        return Err(Refused::Secret);
    }
    Ok(compared)
}

fn check_agents(agents: &[String]) -> Result<(), Refused> {
    let fits = (1..=MOST_AGENTS).contains(&agents.len()) && agents.iter().all(|a| !a.is_empty());
    fits.then_some(()).ok_or(Refused::Agents)
}

pub async fn settings(tx: &Transaction<'_>) -> Result<Settings, StoreError> {
    let Json(found) = tx.query_one(SETTINGS, &[]).await?.get(0);
    Ok(found)
}

/// Follows a topic or source. A retry with the same `request` gets the first answer and adds nothing, also when an agent
/// it names is no longer among `names`, the agents there are. A detail excluded in between is refused all the same.
pub async fn follow(
    tx: &Transaction<'_>,
    request: Uuid,
    kind: Subject,
    subject: &str,
    agents: &[String],
    interval: Interval,
    names: &Names,
) -> Result<Result<FollowChange, Refused>, StoreError> {
    let named = match kind {
        Subject::Topic => Target::Topic,
        Subject::Source => Target::Source,
    };
    let checked = check_name(named, subject).and_then(|compared| {
        check_agents(agents)?;
        Ok((compared, interval.minutes()?))
    });
    let (compared, minutes) = match checked {
        Ok(checked) => checked,
        Err(refused) => return Ok(Err(refused)),
    };
    // No turn's end erases what is stored here.
    if exclusion::gives_value(tx, subject).await? {
        return Ok(Err(Refused::Excluded));
    }
    let known: Vec<&str> = names.keys().map(String::as_str).collect();
    let Json(answer): Json<Answer<FollowChange>> = tx
        .query_one(
            ADD,
            &[
                &request,
                &kind.as_str(),
                &subject,
                &compared,
                &agents,
                &minutes,
                &known,
            ],
        )
        .await?
        .get(0);
    Ok(answer.done())
}

/// Changes a follow still at `revision`. `names` and a retry are as in [`follow`].
pub async fn change(
    tx: &Transaction<'_>,
    request: Uuid,
    follow: Uuid,
    revision: i64,
    action: Action<'_>,
    names: &Names,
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
    let known: Vec<&str> = names.keys().map(String::as_str).collect();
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
                &known,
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
    let compared = match check_name(kind, target) {
        Ok(compared) => compared,
        Err(refused) => return Ok(Err(refused)),
    };
    if kind != Target::Item && exclusion::gives_value(tx, target).await? {
        return Ok(Err(Refused::Excluded));
    }
    let Json(answer): Json<Answer<FeedbackChange>> = tx
        .query_one(
            SIGNAL,
            &[
                &request,
                &signal.as_str(),
                &kind.as_str(),
                &target,
                &compared,
            ],
        )
        .await?
        .get(0);
    if signal == Signal::Exclude && kind == Target::Source {
        place_contributions(tx).await?;
    }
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
    let topics = all_compared(Target::Topic, topics);
    let sources = all_compared(Target::Source, sources);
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
    let topics = all_compared(Target::Topic, topics);
    let sources = all_compared(Target::Source, sources);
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

fn joined<S: AsRef<str>>(names: &[S]) -> String {
    match names {
        [] => String::new(),
        [only] => only.as_ref().to_owned(),
        [rest @ .., last] => {
            let rest: Vec<&str> = rest.iter().map(AsRef::as_ref).collect();
            format!("{} and {}", rest.join(", "), last.as_ref())
        }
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

/// "exclusion of" what *names* name.
fn exclusions(names: &[String]) -> String {
    let quoted: Vec<String> = names.iter().map(|name| format!("\"{name}\"")).collect();
    let plural = if names.len() == 1 { "" } else { "s" };
    format!("exclusion{plural} of {}", joined(&quoted))
}

fn cover(names: &[String]) -> &'static str {
    if names.len() == 1 { "covers" } else { "cover" }
}

/// The pages an excluded *source* keeps out, as its address was understood. None: it is named in words.
fn pages(source: &str) -> Option<String> {
    let address = compared(Target::Source, source)?;
    let address = address.strip_prefix("//")?;
    // An escaped address is hard to read, so the person sees their own spelling.
    let escaped = address.contains('%') || address.contains("xn--");
    let shown = if escaped {
        trim_address(source)
    } else {
        address
    };
    Some(format!("pages at {shown}"))
}

impl Follow {
    /// Who checks it and when, or why nobody does and every step until somebody does. An agent that is not among
    /// `names` checks nothing.
    pub fn explanation(&self, names: &Names) -> String {
        let what = format!("the {} \"{}\"", self.kind.as_str(), self.subject);
        if self.state == State::Removed {
            return format!("You no longer follow {what}. No agent checks it for you.");
        }
        let (who, gone): (Vec<&String>, Vec<&String>) =
            self.agents.iter().partition(|id| names.contains_key(*id));
        let who: Vec<&String> = who.into_iter().map(|id| &names[id]).collect();
        let are = if gone.len() == 1 { "is" } else { "are" };
        let gone = match gone.as_slice() {
            [] => String::new(),
            gone => format!(" {} {are} no longer among your agents.", joined(gone)),
        };
        let when = every(self.check_minutes);

        let mut why = String::new();
        let mut steps = Vec::new();
        if !self.excluded_by.is_empty() {
            let exclusions = exclusions(&self.excluded_by);
            why = format!(" Your {exclusions} {} it.", cover(&self.excluded_by));
            steps.push(format!("undo your {exclusions}"));
        }
        if self.state == State::Paused {
            steps.push("resume it".to_owned());
        }
        if who.is_empty() {
            steps.push("choose another agent".to_owned());
        }
        if steps.is_empty() {
            let checks = if who.len() == 1 { "checks" } else { "check" };
            let default = if self.interval_chosen {
                ""
            } else {
                " This is the default interval."
            };
            return format!(
                "{} {checks} {what} {when}, at any hour.{default}{gone}",
                joined(&who)
            );
        }
        let paused = if self.state == State::Paused {
            "Paused. "
        } else {
            ""
        };
        let goal = if who.is_empty() {
            "have it checked".to_owned()
        } else {
            format!("let {} check it", joined(&who))
        };
        format!(
            "{paused}No agent checks {what}.{why}{gone} To {goal} {when}, {}.",
            joined(&steps)
        )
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
        // An address covers every page below it. A topic or a source named in words covers what agents name so.
        let pages = match target_kind {
            Target::Source => pages(target),
            Target::Item | Target::Topic => None,
        };
        let others = exclusions(&self.excluded_by);
        let mut said = match (signal, self.undone, &pages) {
            (Signal::Read, false, _) => {
                "Marked as read. It changes nothing you follow and gives no permission.".to_owned()
            }
            (Signal::Read, true, _) => "Marked as unread.".to_owned(),
            (Signal::Save, false, _) => "Saved. Nothing else in your feed changes.".to_owned(),
            (Signal::Save, true, _) => "No longer saved.".to_owned(),
            (Signal::Hide, false, _) => {
                "Marked as hidden, also after a refresh and when another agent reports the same. The list of what agents \
                 proposed can still show it. Other items are not affected, so a later change to the event still appears."
                    .to_owned()
            }
            (Signal::Hide, true, _) => "No longer marked as hidden.".to_owned(),
            (Signal::Fewer, false, _) => {
                format!("You asked for fewer items like {what}. That alone blocks none.")
            }
            (Signal::Fewer, true, _) => format!("You no longer ask for fewer items like {what}."),
            (Signal::Exclude, false, Some(pages)) => {
                format!("Nothing from {pages} enters your feed, whichever agent finds it.")
            }
            (Signal::Exclude, false, None) if *target_kind == Target::Source => format!(
                "No agent checks {what}, and what agents report under that name leaves your cards. Items from its pages can \
                 still appear under another name until you exclude its address too."
            ),
            (Signal::Exclude, false, None) => format!(
                "No agent checks {what}, and every event an agent reported under that topic or name leaves your cards. Items \
                 about it that no agent named so can still appear."
            ),
            (Signal::Exclude, true, _) if self.state.excluded => format!(
                "Undone, but your {others} still {} {}.",
                cover(&self.excluded_by),
                pages.as_ref().unwrap_or(&what)
            ),
            (Signal::Exclude, true, Some(pages)) => {
                format!("Items from {pages} can enter your feed again.")
            }
            (Signal::Exclude, true, None) => format!("You no longer exclude {what}."),
        };
        if self.state.hidden && *signal != Signal::Hide {
            said.push_str(" The item stays hidden until you undo hiding it.");
        }
        if self.state.excluded && *signal == Signal::Fewer {
            said.push_str(&format!(" It stays excluded until you undo your {others}."));
        }
        if *signal == Signal::Exclude
            && let Some(follow) = self.follow
        {
            let mut steps = Vec::new();
            if !self.undone {
                steps.push("undo this".to_owned());
            }
            if !self.excluded_by.is_empty() {
                steps.push(format!("undo your {others}"));
            }
            if follow == State::Paused {
                steps.push("resume it".to_owned());
            }
            said.push_str(&if steps.is_empty() {
                " Your follow applies again as you left it.".to_owned()
            } else {
                format!(
                    " You still follow it. No agent checks it before you {}.",
                    joined(&steps)
                )
            });
        }
        if !self.stops.is_empty() {
            let names: Vec<String> = self.stops.iter().map(|s| format!("\"{s}\"")).collect();
            let follows = if names.len() == 1 {
                "follow"
            } else {
                "follows"
            };
            let names = joined(&names);
            said.push_str(&if self.undone {
                format!(" No exclusion covers your {follows} of {names} any more.")
            } else {
                format!(" This also covers your {follows} of {names}, until you undo it.")
            });
        }
        said
    }
}
