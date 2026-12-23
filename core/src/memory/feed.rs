//! News items agents propose for the person's information feed (lina#814). The store checks every citation; this names
//! its answers. A contribution is no fact and no rule: nothing here writes a line, a notice, a goal or a World row.

pub mod preferences;

use chrono::NaiveDate;
use serde::{Deserialize, Serialize};
use url::{Host, Url};
use uuid::Uuid;

use crate::permissions::{policy, redact};
use crate::store::{StoreError, Transaction};

const CONTRIBUTE: &str = "SELECT outcome, contribution_id, detail
    FROM memory.feed_contribute($1, $2, $3, $4, $5, $6, $7, $8::text::date, $9, $10)";
/// Names `policy::private_host` leaves to DNS: a tailnet, where LINA serves its own screens, and those a home or office
/// network gives out.
const INSIDE: [&str; 6] = [
    ".ts.net",
    ".localdomain",
    ".intranet",
    ".lan",
    ".home",
    ".corp",
];
const UNPLACED: &str = "SELECT contribution_id, addresses FROM memory.feed_unplaced()";
const PLACE: &str = "SELECT memory.feed_place($1, $2)";
const OWNER_LIST: &str =
    "SELECT contribution_id, agent_id, holder, turn_id, source_id, span_id, passage, link, title,
        event, change, summary, reason, event_on::text, published_on::text,
        to_char(read_at AT TIME ZONE 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"') AS read_at,
        to_char(created_at AT TIME ZONE 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"') AS created_at
    FROM memory.feed_owner_contributions($1, $2)";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Change {
    Announced,
    Changed,
    Postponed,
    Cancelled,
}

impl Change {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Announced => "announced",
            Self::Changed => "changed",
            Self::Postponed => "postponed",
            Self::Cancelled => "cancelled",
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub struct Proposal<'a> {
    pub passage: &'a str,
    /// Unset, the page's own address.
    pub link: Option<&'a str>,
    pub title: &'a str,
    pub event: &'a str,
    pub change: Change,
    pub event_on: Option<NaiveDate>,
    pub summary: &'a str,
    pub reason: &'a str,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Contributed {
    Added(i64),
    /// The agent proposed this announcement before, in this turn or an earlier one.
    Repeated(i64),
}

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("no page with this address was read in this turn")]
    UnknownSource,
    #[error(
        "only a public web page can be proposed, not a file, a chat, a message, a tool's result or one of LINA's own screens"
    )]
    NotOutside,
    #[error("the page was forgotten")]
    SourceGone,
    #[error("the page was too large to keep, so its passage cannot be checked")]
    NotHeld,
    #[error("the kept page no longer matches its digest")]
    SourceChanged,
    #[error("the passage is not on the page; copy it exactly as it was read")]
    PassageMissing,
    #[error("the passage was forgotten")]
    PassageForgotten,
    #[error("the link is neither the page's address nor a public link written out on the page")]
    UnsupportedLink,
    #[error(
        "neither the passage nor a heading above it names the event; write its name as the page does, or quote a passage that names it"
    )]
    UnsupportedEvent,
    #[error(
        "the passage does not name this day, or the page does not name its year; leave event_on out if it is not stated"
    )]
    UnsupportedEventDate,
    #[error("the passage does not support this in the title or summary: {0}")]
    UnsupportedText(String),
    #[error("this item was taken back and stays so")]
    Withdrawn,
    #[error("a field is empty, too short or too long")]
    Invalid,
    #[error("a field holds a credential")]
    Secret,
    #[error(transparent)]
    Store(#[from] StoreError),
}

impl From<tokio_postgres::Error> for Error {
    fn from(error: tokio_postgres::Error) -> Self {
        Self::Store(error.into())
    }
}

/// The web address *text* is, as a reader parses it.
fn web(text: &str) -> Option<Url> {
    Url::parse(text)
        .ok()
        .filter(|url| matches!(url.scheme(), "http" | "https"))
}

/// Where a web address leads, in one spelling for all that lead there: `//host`, `:port` unless it is 80 or 443, then
/// the path and the query. The scheme, a leading `www.`, the fragment and slashes at the end are left out.
fn place(url: &Url) -> Option<String> {
    let host = url.host_str()?.trim_end_matches('.');
    let host = host.strip_prefix("www.").unwrap_or(host);
    if host.is_empty() {
        return None;
    }
    let mut place = format!("//{host}");
    if let Some(port) = url.port().filter(|port| !matches!(port, 80 | 443)) {
        place.push_str(&format!(":{port}"));
    }
    place.push_str(redact::form_decoded(url.path()).trim_end_matches('/'));
    if let Some(query) = url.query() {
        place.push('?');
        place.push_str(&redact::form_decoded(query));
    }
    // The store's text holds no NUL.
    Some(place.replace('\0', "%00"))
}

/// Keeps where the contributions of this scope come from, for those that do not say so yet.
async fn place_contributions(tx: &Transaction<'_>) -> Result<(), StoreError> {
    for row in tx.query(UNPLACED, &[]).await? {
        let addresses: Vec<String> = row.get(1);
        let places: Vec<String> = addresses
            .iter()
            .filter_map(|address| place(&web(address)?))
            .collect();
        tx.execute(PLACE, &[&row.get::<_, i64>(0), &places]).await?;
    }
    Ok(())
}

/// Whether *address* is one page on a public host name. It is judged as a reader parses it, so another spelling of an
/// inside address is inside too.
fn outside(address: &str) -> bool {
    !address.contains(char::is_whitespace)
        && web(address).is_some_and(|url| {
            url.username().is_empty()
                && url.password().is_none()
                && url.host().is_some_and(|host| {
                    !policy::private_host(&host)
                        && matches!(host, Host::Domain(name)
                            if !INSIDE.iter().any(|end| name.trim_end_matches('.').ends_with(end)))
                })
        })
}

/// The source the calling agent's *turn* read at the address *page*: the one it asked for, or the one a redirect led to.
pub async fn page_read(
    tx: &Transaction<'_>,
    turn: Uuid,
    page: &str,
    passage: &str,
) -> Result<i64, Error> {
    tx.query_one(
        "SELECT memory.feed_page_read($1, $2, $3)",
        &[&turn, &page, &passage],
    )
    .await?
    .get::<_, Option<i64>>(0)
    .ok_or(Error::UnknownSource)
}

pub async fn contribute(
    tx: &Transaction<'_>,
    turn: Uuid,
    source: i64,
    proposal: &Proposal<'_>,
) -> Result<Contributed, Error> {
    let words = [
        proposal.title,
        proposal.event,
        proposal.summary,
        proposal.reason,
    ];
    if words
        .into_iter()
        .chain(proposal.link)
        .any(|text| redact::stored(text) != text)
    {
        return Err(Error::Secret);
    }
    let addresses: Option<Vec<String>> = tx
        .query_one(
            "SELECT memory.feed_page_addresses($1, $2)",
            &[&turn, &source],
        )
        .await?
        .get(0);
    if !addresses
        .ok_or(Error::UnknownSource)?
        .iter()
        .all(|address| outside(address))
    {
        return Err(Error::NotOutside);
    }
    if proposal.link.is_some_and(|link| !outside(link)) {
        return Err(Error::UnsupportedLink);
    }
    let row = tx
        .query_one(
            CONTRIBUTE,
            &[
                &turn,
                &source,
                &proposal.passage,
                &proposal.link,
                &proposal.title,
                &proposal.event,
                &proposal.change.as_str(),
                &proposal.event_on.map(|day| day.to_string()),
                &proposal.summary,
                &proposal.reason,
            ],
        )
        .await?;
    Err(match row.get::<_, &str>("outcome") {
        "added" => {
            place_contributions(tx).await?;
            return Ok(Contributed::Added(row.get("contribution_id")));
        }
        "repeated" => return Ok(Contributed::Repeated(row.get("contribution_id"))),
        "unknown_source" => Error::UnknownSource,
        "not_outside" => Error::NotOutside,
        "source_gone" => Error::SourceGone,
        "not_held" => Error::NotHeld,
        "source_changed" => Error::SourceChanged,
        "passage_missing" => Error::PassageMissing,
        "passage_forgotten" => Error::PassageForgotten,
        "unsupported_link" => Error::UnsupportedLink,
        "unsupported_event" => Error::UnsupportedEvent,
        "unsupported_event_date" => Error::UnsupportedEventDate,
        "unsupported_text" => Error::UnsupportedText(row.get("detail")),
        "withdrawn" => Error::Withdrawn,
        "invalid" => Error::Invalid,
        other => unreachable!("memory.feed_contribute answered {other}"),
    })
}

/// Takes a contribution back: in an agent scope the agent's own, outside one any of the person's.
pub async fn withdraw(tx: &Transaction<'_>, contribution: i64) -> Result<bool, StoreError> {
    Ok(tx
        .query_one("SELECT memory.feed_withdraw($1)", &[&contribution])
        .await?
        .get(0))
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Contribution {
    pub id: i64,
    pub agent: String,
    pub holder: String,
    pub turn_id: Uuid,
    pub source_id: i64,
    pub span_id: i64,
    pub passage: String,
    pub link: String,
    pub title: String,
    pub event: String,
    pub change: String,
    pub summary: String,
    pub reason: String,
    pub event_on: Option<String>,
    /// None when the source states no date. It is never filled from `read_at`.
    pub published_on: Option<String>,
    pub read_at: String,
    pub created_at: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Listed {
    pub contributions: Vec<Contribution>,
    /// The `before` of the next page. None at the end.
    pub next: Option<i64>,
}

/// The person's contributions from every agent, newest first. The store refuses it in an agent scope.
pub async fn owner_contributions(
    tx: &Transaction<'_>,
    before: Option<i64>,
    limit: u16,
) -> Result<Listed, StoreError> {
    let limit = usize::from(limit);
    let rows = tx
        .query(OWNER_LIST, &[&before, &(limit as i32 + 1)])
        .await?;
    let contributions: Vec<_> = rows
        .iter()
        .take(limit)
        .map(|row| Contribution {
            id: row.get("contribution_id"),
            agent: row.get("agent_id"),
            holder: row.get("holder"),
            turn_id: row.get("turn_id"),
            source_id: row.get("source_id"),
            span_id: row.get("span_id"),
            passage: row.get("passage"),
            link: row.get("link"),
            title: row.get("title"),
            event: row.get("event"),
            change: row.get("change"),
            summary: row.get("summary"),
            reason: row.get("reason"),
            event_on: row.get("event_on"),
            published_on: row.get("published_on"),
            read_at: row.get("read_at"),
            created_at: row.get("created_at"),
        })
        .collect();
    let next = (rows.len() > limit)
        .then(|| contributions.last().map(|c| c.id))
        .flatten();
    Ok(Listed {
        contributions,
        next,
    })
}
