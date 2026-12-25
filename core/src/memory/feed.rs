//! News items agents propose for the person's information feed (lina#814), from a page or an entry of a feed (lina#816).
//! The store checks every citation; this names its answers. A contribution is no fact and no rule: nothing here writes a line, a notice, a goal or a World row.

pub mod cards;
pub mod preferences;

use std::sync::LazyLock;

use chrono::NaiveDate;
use regex::Regex;
use serde::{Deserialize, Serialize};
use tokio_postgres::Row;
use tokio_postgres::types::Json;
use url::{Host, Url};
use uuid::Uuid;

use self::preferences::Target;
use super::forget::hold_off;
use crate::permissions::{policy, redact};
use crate::store::{StoreError, Transaction};

const CONTRIBUTE: &str = "SELECT outcome, contribution_id, detail
    FROM memory.feed_contribute($1, $2, $3, $4, $5, $6, $7, $8, $9::text::date, $10, $11, $12, $13, $14, $15, $16)";
/// The sources of a turn, each with every address its reads led to and whether it is a feed.
const PAGES_READ: &str = "SELECT p.source_id, p.asked, p.landed, ARRAY(SELECT r.final_url
        FROM memory.source_reads AS r WHERE r.source_id = p.source_id AND r.final_url IS NOT NULL) AS moved,
        EXISTS (SELECT FROM memory.source_reads AS r WHERE r.source_id = p.source_id AND r.entries_total IS NOT NULL) AS feed
    FROM memory.feed_pages_read($1, $2) AS p";
/// Where the reads of a source led, the latest last. One page may be reached by several redirects.
const LANDED: &str = "SELECT final_url FROM memory.source_reads
    WHERE source_id = $1 AND final_url IS NOT NULL ORDER BY read_id";
const QUOTED: &str = "SELECT n, link FROM memory.feed_entries_quoted($1, $2, $3)";
/// The feeds the agent of this scope read for the person, each with its first read, the earliest first.
const FEEDS_READ: &str = "SELECT min(read_id), address, final_url FROM memory.source_reads
    WHERE entries_total IS NOT NULL AND holder = public.lina_current_person()
    GROUP BY address, final_url ORDER BY 1";
const COVERAGE: &str = "SELECT memory.feed_coverage($1)";
/// Provisional: how old an entry may be when an agent first reads its feed for a person. One without a date counts as
/// older.
pub const NEW_FEED_DAYS: i32 = 7;
/// Provisional: whether an item may come from this machine, its private network, or an address that holds a sign-in.
const PRIVATE_SOURCES: bool = false;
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
/// The columns [`Contribution::read`] takes.
const CONTRIBUTION: &str =
    "contribution_id, agent_id, holder, turn_id, source_id, span_id, passage, link, title,
        event, change, summary, reason, event_on::text, published_on::text,
        to_char(read_at AT TIME ZONE 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"') AS read_at,
        to_char(created_at AT TIME ZONE 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"') AS created_at";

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
    /// The place of the quoted entry among those the feed shows, from 0. Unset, the one entry that says the passage.
    pub entry: Option<i32>,
    /// What it is about and who publishes it, in the agent's words: compared with what the person excluded.
    pub topics: &'a [String],
    pub publisher: &'a str,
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
    #[error("the passage starts or ends inside a number or a word; quote it whole")]
    PassageCut,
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
    #[error("the passage is only a list of links; quote the words that state the announcement")]
    Navigation,
    #[error(
        "the passage is not in the title or the quoted words of one entry of this feed; copy it from there, without the date or link lines"
    )]
    NotInEntry,
    #[error("several entries of this feed say the passage; name the one you mean in entry")]
    EntryUnclear,
    #[error("this page is not a feed; leave entry out")]
    NoEntries,
    #[error(
        "this is the source of a feed, not a page; read the address without :raw and propose from its entries"
    )]
    FeedSource,
    #[error("the person excluded this topic or source from their feed")]
    Excluded,
    #[error(
        "the entry was more than {NEW_FEED_DAYS} days old when you first read this feed for the person, so it is no news"
    )]
    OldEntry,
    #[error(
        "the feed gives this entry no date, and it was there when you first read the feed, so it may be old"
    )]
    UndatedEntry,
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

/// Keeps where the contributions of this scope come from, for those that do not say so yet.
async fn place_contributions(tx: &Transaction<'_>) -> Result<(), StoreError> {
    for row in tx.query(UNPLACED, &[]).await? {
        let addresses: Vec<String> = row.get(1);
        let places: Vec<String> = addresses
            .iter()
            .filter_map(|address| place(address))
            .collect();
        tx.execute(PLACE, &[&row.get::<_, i64>(0), &places]).await?;
    }
    Ok(())
}

/// Whether an item may come from *address* or link to it.
fn allowed(address: &str) -> bool {
    PRIVATE_SOURCES || (outside(address) && !signed_in(address))
}

/// Whether *address* holds a sign-in, or did before it was masked.
fn signed_in(address: &str) -> bool {
    address.contains("=***") || redact::url_credentials(address) != address
}

/// Whether *passage* is a menu: two links or more and no word beside them.
fn navigation(passage: &str) -> bool {
    static LINK: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"\[[^\]\n]*\]\([^)\s]*\)|<?https?://[^\s<>]+>?").expect("the link pattern")
    });
    LINK.find_iter(passage).count() >= 2
        && !LINK
            .replace_all(passage, "")
            .contains(char::is_alphanumeric)
}

/// Whether *address* is one page on a public host name. It is judged as a reader parses it, so another spelling of an
/// inside address is inside too.
fn outside(address: &str) -> bool {
    !address.contains(char::is_whitespace)
        && Url::parse(address).is_ok_and(|url| {
            matches!(url.scheme(), "http" | "https")
                && url.username().is_empty()
                && url.password().is_none()
                && url.host().is_some_and(|host| {
                    !policy::private_host(&host)
                        && matches!(host, Host::Domain(name)
                            if !INSIDE.iter().any(|end| name.trim_end_matches('.').ends_with(end)))
                })
        })
}

/// The one form of a web address, by which a page is told from another: as a reader parses it, without user info, the dot
/// after the host, an empty query, slashes at the end of the path, or a fragment that is not a route (`#/` or `#!`).
/// None: no `http` or `https` address.
pub(crate) fn normal_address(address: &str) -> Option<String> {
    let mut url = Url::parse(address).ok()?;
    if !matches!(url.scheme(), "http" | "https") {
        return None;
    }
    url.set_username("").ok()?;
    url.set_password(None).ok()?;
    if let Some(name) = url.domain().and_then(|name| name.strip_suffix('.')) {
        let name = name.trim_end_matches('.').to_owned();
        url.set_host(Some(&name)).ok()?;
    }
    let path = normal_escapes(url.path());
    url.set_path(path.trim_end_matches('/'));
    let query = url.query().filter(|q| !q.is_empty()).map(normal_escapes);
    url.set_query(query.as_deref());
    let route = url
        .fragment()
        .filter(|f| f.starts_with(['/', '!']))
        .map(normal_escapes);
    url.set_fragment(route.as_deref());
    Some(url.into())
}

/// Decodes the escapes of letters, digits and `-._~`, which mean the same unescaped (RFC 3986, 2.3), and writes the
/// others in upper case. A `%` that starts no escape is escaped itself, so that it cannot form one with what follows.
fn normal_escapes(part: &str) -> String {
    let mut out = String::with_capacity(part.len());
    let mut rest = part;
    while let Some(at) = rest.find('%') {
        out.push_str(&rest[..at]);
        rest = &rest[at + 1..];
        let code = rest
            .get(..2)
            .filter(|hex| hex.bytes().all(|b| b.is_ascii_hexdigit()))
            .and_then(|hex| u8::from_str_radix(hex, 16).ok());
        match code.map(char::from) {
            Some(c) if c.is_ascii_alphanumeric() || "-._~".contains(c) => out.push(c),
            Some(_) => {
                out.push('%');
                out.push_str(&rest[..2].to_ascii_uppercase());
            }
            None => out.push_str("%25"),
        }
        if code.is_some() {
            rest = &rest[2..];
        }
    }
    out + rest
}

/// Where *address* leads, as an exclusion compares it: its normal form as `//host/path`, without the scheme, a leading
/// `www.` and the ports 80 and 443.
fn place(address: &str) -> Option<String> {
    let form = normal_address(address)?;
    let (_, rest) = form.split_once("://")?;
    let (site, page) = rest.split_at(rest.find('/')?);
    let site = site.strip_prefix("www.").unwrap_or(site);
    let site = site
        .strip_suffix(":80")
        .or_else(|| site.strip_suffix(":443"))
        .unwrap_or(site);
    Some(format!("//{site}{}", if page == "/" { "" } else { page }))
}

/// The site part of [`place`].
fn site(address: &str) -> Option<String> {
    let place = place(address)?;
    let end = place[2..]
        .find(['/', '?', '#'])
        .map_or(place.len(), |at| at + 2);
    Some(place[..end].to_owned())
}

/// What *address* is compared by. A file's path or a tool's name has only the form it was kept in.
fn compared(address: &str) -> String {
    normal_address(address).unwrap_or_else(|| address.to_owned())
}

/// The source the calling agent's *turn* read at the address *page*: the one it asked for, or the one a redirect led to.
/// A feed comes before its own source text, which the address gives with `:raw`.
pub async fn page_read(
    tx: &Transaction<'_>,
    turn: Uuid,
    page: &str,
    passage: &str,
) -> Result<i64, Error> {
    let page = compared(page);
    let rows = tx.query(PAGES_READ, &[&turn, &passage]).await?;
    let mut found = rows
        .iter()
        .filter(|row| {
            [row.get("asked"), row.get::<_, Option<&str>>("landed")]
                .into_iter()
                .flatten()
                .chain(row.get::<_, Vec<&str>>("moved"))
                .any(|address| compared(address) == page)
        })
        .peekable();
    let first = found.peek().copied();
    found
        .find(|row| row.get("feed"))
        .or(first)
        .map(|row| row.get("source_id"))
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
    // A forget locks a page's passages before the page, and a contribution the other way round.
    hold_off(tx).await?;
    let addresses: Option<Vec<String>> = tx
        .query_one(
            "SELECT memory.feed_page_addresses($1, $2)",
            &[&turn, &source],
        )
        .await?
        .get(0);
    let mut addresses = addresses.ok_or(Error::UnknownSource)?;
    for row in tx.query(LANDED, &[&source]).await? {
        addresses.push(row.get(0));
    }
    if !addresses.iter().all(|address| allowed(address)) {
        return Err(Error::NotOutside);
    }
    if proposal.link.is_some_and(|link| !allowed(link)) {
        return Err(Error::UnsupportedLink);
    }
    if navigation(proposal.passage) {
        return Err(Error::Navigation);
    }
    let quoted = tx
        .query(QUOTED, &[&source, &proposal.passage, &proposal.entry])
        .await?;
    // The store refuses a passage of no entry or of several.
    let entry = match quoted.as_slice() {
        [only] => Some(only),
        _ => None,
    };
    let own_link: Option<&str> = entry.and_then(|entry| entry.get("link"));
    let link = proposal.link.or(own_link.filter(|link| allowed(link)));
    let compared_by = match entry {
        // A feed's site: the feed may move within it, and may be read at another of its addresses.
        Some(_) => addresses.last().and_then(|landed| site(landed)),
        // The address asked for: a redirect may lead elsewhere the next time.
        None => Some(compared(&addresses[0])),
    };
    let places: Vec<String> = addresses
        .iter()
        .map(String::as_str)
        .chain(proposal.link)
        .chain(own_link)
        .filter_map(place)
        .collect();
    let named: Vec<String> = places
        .iter()
        .cloned()
        .chain(preferences::compared(Target::Source, proposal.publisher))
        .collect();
    let topics: Vec<String> = proposal
        .topics
        .iter()
        .map(String::as_str)
        .chain([proposal.event])
        .filter_map(|topic| preferences::compared(Target::Topic, topic))
        .collect();
    let first_read = match entry {
        Some(_) => first_read(tx, &addresses).await?,
        None => None,
    };
    let row = tx
        .query_one(
            CONTRIBUTE,
            &[
                &turn,
                &source,
                &compared_by,
                &proposal.passage,
                &link,
                &proposal.title,
                &proposal.event,
                &proposal.change.as_str(),
                &proposal.event_on.map(|day| day.to_string()),
                &proposal.summary,
                &proposal.reason,
                &proposal.entry,
                &first_read,
                &NEW_FEED_DAYS,
                &topics,
                &named,
            ],
        )
        .await?;
    Err(match row.get::<_, &str>("outcome") {
        "added" => {
            let added: i64 = row.get("contribution_id");
            // Without a link of its own the item links to the page, whose address is among these.
            tx.execute(PLACE, &[&added, &places]).await?;
            cards::label(tx, added, proposal.topics, proposal.publisher).await?;
            return Ok(Contributed::Added(added));
        }
        "repeated" => {
            let known: i64 = row.get("contribution_id");
            cards::read_again(tx, known, source).await?;
            return Ok(Contributed::Repeated(known));
        }
        "unknown_source" => Error::UnknownSource,
        "not_outside" => Error::NotOutside,
        "source_gone" => Error::SourceGone,
        "not_held" => Error::NotHeld,
        "source_changed" => Error::SourceChanged,
        "passage_missing" => Error::PassageMissing,
        "passage_cut" => Error::PassageCut,
        "passage_forgotten" => Error::PassageForgotten,
        "unsupported_link" => Error::UnsupportedLink,
        "unsupported_event" => Error::UnsupportedEvent,
        "unsupported_event_date" => Error::UnsupportedEventDate,
        "unsupported_text" => Error::UnsupportedText(row.get("detail")),
        "excluded" => Error::Excluded,
        "not_in_entry" => Error::NotInEntry,
        "entry_unclear" => Error::EntryUnclear,
        "no_entries" => Error::NoEntries,
        "feed_source" => Error::FeedSource,
        "old_entry" => Error::OldEntry,
        "undated_entry" => Error::UndatedEntry,
        "withdrawn" => Error::Withdrawn,
        "invalid" => Error::Invalid,
        other => unreachable!("memory.feed_contribute answered {other}"),
    })
}

/// The agent's first read of the feed at one of *addresses* for this person, under any address it was read at.
async fn first_read(tx: &Transaction<'_>, addresses: &[String]) -> Result<Option<i64>, StoreError> {
    let feed: Vec<String> = addresses.iter().map(|address| compared(address)).collect();
    let rows = tx.query(FEEDS_READ, &[]).await?;
    Ok(rows
        .iter()
        .find(|row| {
            [row.get("address"), row.get::<_, Option<&str>>("final_url")]
                .into_iter()
                .flatten()
                .any(|address| feed.contains(&compared(address)))
        })
        .map(|row| row.get(0)))
}

/// How a turn's reading for the feed ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Outcome {
    /// The turn read no web address.
    NothingRead,
    /// No address answered.
    Failed,
    /// Some addresses did not answer or gave nothing the core can check, so there may be news beside what the turn added.
    Partial,
    /// Every address answered with a page or feed and the turn added nothing.
    NoChanges,
    /// Every address answered with a page or feed and the turn added something.
    Updated,
}

/// How one address answered: the best answer of the turn, and the latest of those as good.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AddressRead {
    pub address: String,
    /// `read`, `empty`, `unchecked`, `no_text`, `raw` or `failed`.
    pub outcome: String,
    pub code: Option<String>,
    pub http_status: Option<i32>,
    pub retry_after_s: Option<i32>,
    /// Entries of a feed the agent saw, of all it held. None: no feed.
    pub entries_shown: Option<i64>,
    pub entries_total: Option<i32>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Coverage {
    pub outcome: Outcome,
    pub added: i64,
    pub addresses: Vec<AddressRead>,
}

/// What *turn* read for the feed and what came of it: in an agent scope the agent's own turn, outside one any of the
/// person's. A turn that is neither read nothing here.
pub async fn coverage(tx: &Transaction<'_>, turn: Uuid) -> Result<Coverage, StoreError> {
    #[derive(Deserialize)]
    struct Kept {
        added: i64,
        reads: Vec<AddressRead>,
    }
    let Json(Kept { added, reads }) = tx.query_one(COVERAGE, &[&turn]).await?.get(0);
    let worth = |read: &AddressRead| match read.outcome.as_str() {
        // The source as served says nothing of the page, so it never makes up for a failure.
        "raw" => 0,
        "failed" => 1,
        "no_text" | "unchecked" => 2,
        _ => 3,
    };
    let mut addresses: Vec<AddressRead> = Vec::new();
    for read in reads {
        let same = compared(&read.address);
        match addresses
            .iter_mut()
            .find(|known| compared(&known.address) == same)
        {
            Some(known) if worth(&read) >= worth(known) => *known = read,
            Some(_) => {}
            None => addresses.push(read),
        }
    }
    let outcome = if addresses.is_empty() {
        Outcome::NothingRead
    } else if addresses.iter().all(|read| read.outcome == "failed") {
        Outcome::Failed
    } else if addresses.iter().any(|read| worth(read) < 3) {
        Outcome::Partial
    } else if added == 0 {
        Outcome::NoChanges
    } else {
        Outcome::Updated
    };
    Ok(Coverage {
        outcome,
        added,
        addresses,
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

impl Contribution {
    fn read(row: &Row) -> Self {
        Self {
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
        }
    }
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
        .query(
            &format!("SELECT {CONTRIBUTION} FROM memory.feed_owner_contributions($1, $2)"),
            &[&before, &(limit as i32 + 1)],
        )
        .await?;
    let contributions: Vec<_> = rows.iter().take(limit).map(Contribution::read).collect();
    let next = (rows.len() > limit)
        .then(|| contributions.last().map(|c| c.id))
        .flatten();
    Ok(Listed {
        contributions,
        next,
    })
}

#[cfg(test)]
mod tests {
    use super::normal_address;

    #[test]
    fn every_spelling_of_an_address_has_one_form() {
        for (form, spellings) in [
            (
                "https://xn--bcher-kva.example.com/news",
                &[
                    "https://bücher.example.com/news",
                    "HTTPS://BÜCHER.Example.com:0443/news/",
                    "https://b%C3%BCcher.example.com./n%65ws//",
                    "https://bücher.example.com/old/%2e%2E/./news?#top",
                    "https://reader:pw@bücher.example.com/news",
                    "https:\\\\bücher.example.com\\news",
                ][..],
            ),
            (
                "https://example.com/%EC%86%8C%EC%8B%9D?q=%EC%B6%95%EC%A0%9C",
                &[
                    "https://example.com/소식?q=축제",
                    "https://example.com/%ec%86%8c%ec%8b%9d/?q=%ec%b6%95%ec%a0%9c",
                ],
            ),
            (
                "http://example.com/",
                &["http://example.com", "http://example.com:80/#"],
            ),
            (
                "https://example.com/#/%EC%86%8C%EC%8B%9D",
                &["https://example.com#/소식"],
            ),
            (
                "https://example.com/%2541",
                &["https://example.com/%%34%31"],
            ),
        ] {
            assert_eq!(normal_address(form).as_deref(), Some(form));
            for spelling in spellings {
                assert_eq!(
                    normal_address(spelling).as_deref(),
                    Some(form),
                    "{spelling}"
                );
            }
        }
    }

    #[test]
    fn what_can_name_another_page_is_kept_and_what_is_no_web_address_has_no_form() {
        for kept in [
            "https://example.com/News",
            "https://example.com/a%2Fb",
            "https://example.com/a%20b?u=a/",
            "https://example.com:8443/news?id=1",
            "https://example.com/#/one",
            "https://example.com/#!one",
        ] {
            assert_eq!(normal_address(kept).as_deref(), Some(kept));
        }
        for none in [
            "notes/news.md",
            "file:///etc/hosts",
            "mailto:a@example.com",
            "https://./news",
            "",
        ] {
            assert_eq!(normal_address(none), None, "{none}");
        }
    }
}
