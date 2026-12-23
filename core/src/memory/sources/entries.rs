//! The entries of a feed an agent read, each a range of the source that shows them.

use chrono::{DateTime, NaiveDate};
use sha2::{Digest, Sha256};

use super::dates;
use crate::store::{StoreError, Transaction};
use crate::wire::frame::{Feed, FeedEntry};

const KEEP: &str = "INSERT INTO memory.source_entries (source_id, n, agent_id, entry_key, revision, title, link,
        published_on, published_at, updated_at, start_char, end_char)
    VALUES ($1, $2, $3, $4, $5, $6, $7, $8::text::date, $9::text::timestamptz, $10::text::timestamptz, $11, $12)";

/// Keeps the entries `body` shows, whose ranges are those of the masked body.
pub(super) async fn keep(
    tx: &Transaction<'_>,
    agent: &str,
    source_id: i64,
    feed: &Feed,
    body: &str,
) -> Result<(), StoreError> {
    for (n, entry) in feed.entries.iter().enumerate() {
        let title = storable(&entry.title);
        let link = entry.link.as_deref().map(storable);
        let (day, published) = entry.published.as_deref().map_or((None, None), moment);
        let updated = entry.updated.as_deref().and_then(|stamp| moment(stamp).1);
        tx.execute(
            KEEP,
            &[
                &source_id,
                &(n as i32),
                &agent,
                &key(entry, link.as_deref()),
                &revision(entry, passage(body, entry)),
                &title,
                &link,
                &day.map(|day| day.to_string()),
                &published,
                &updated,
                &(entry.start as i32),
                &(entry.end as i32),
            ],
        )
        .await?;
    }
    Ok(())
}

/// PostgreSQL text holds no NUL.
fn storable(text: &str) -> String {
    text.replace('\0', "\u{fffd}")
}

fn passage<'a>(body: &'a str, entry: &FeedEntry) -> &'a str {
    let at = |count: u32| {
        let mut ends = body.char_indices().map(|(at, _)| at);
        ends.nth(count as usize).unwrap_or(body.len())
    };
    &body[at(entry.start)..at(entry.end)]
}

fn digest(parts: &[&str]) -> String {
    base16ct::lower::encode_string(&Sha256::digest(parts.join("\n").as_bytes()))
}

/// What the entry is called from one read to the next: the feed's own identifier, else its address, else its title.
fn key(entry: &FeedEntry, link: Option<&str>) -> String {
    let own = entry.key.as_deref().map(storable);
    own.or_else(|| link.map(str::to_owned))
        .unwrap_or_else(|| format!("title:{}", digest(&[&entry.title])))
}

/// What the entry says. A new update time alone says nothing new, so it is left out.
fn revision(entry: &FeedEntry, passage: &str) -> String {
    let words = passage.lines().find_map(|line| line.strip_prefix("> "));
    let or_empty = |fact: &Option<String>| fact.clone().unwrap_or_default();
    digest(&[
        &entry.title,
        &or_empty(&entry.link),
        &or_empty(&entry.published),
        words.unwrap_or_default(),
    ])
}

/// The calendar day a feed's date names where it was written and, when it names a time too, that instant.
fn moment(stamp: &str) -> (Option<NaiveDate>, Option<String>) {
    // Feeds get the weekday wrong, and the date is right without it.
    let unnamed = stamp.split_once(", ").map_or(stamp, |(_, rest)| rest);
    let time = DateTime::parse_from_rfc3339(stamp)
        .or_else(|_| DateTime::parse_from_str(stamp, "%Y-%m-%dT%H:%M%#z"))
        .or_else(|_| DateTime::parse_from_rfc2822(unnamed));
    match time {
        Ok(time) => match dates::iso(&time.format("%Y-%m-%d").to_string()) {
            Some(day) => (Some(day), Some(time.to_rfc3339())),
            None => (None, None),
        },
        Err(_) => (dates::iso(stamp), None),
    }
}

/// Why a quote names no passage of an entry.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NoPassage {
    /// The calling agent holds no such live entry.
    NoEntry,
    /// The entry does not say it.
    NoMatch,
    /// The entry says it more than once.
    Ambiguous,
}

/// The characters of `source_id` where its entry `n` says `quote` exactly, as `memory.add_span` takes them. Only that
/// entry is searched: another one may say the same.
pub async fn passage_in_entry(
    tx: &Transaction<'_>,
    source_id: i64,
    n: i32,
    quote: &str,
) -> Result<Result<(i32, i32), NoPassage>, StoreError> {
    let sql = "SELECT e.start_char, substr(s.body, e.start_char + 1, e.end_char - e.start_char)
        FROM memory.source_entries AS e JOIN memory.sources AS s USING (source_id)
        WHERE e.source_id = $1 AND e.n = $2 AND s.agent_id = public.lina_current_agent()
            AND memory.source_is_live(s.source_id)";
    let Some(row) = tx.query_opt(sql, &[&source_id, &n]).await? else {
        return Ok(Err(NoPassage::NoEntry));
    };
    let (start, said): (i32, String) = (row.get(0), row.get(1));
    let quote = quote.trim();
    let Some(at) = said.find(quote).filter(|_| !quote.is_empty()) else {
        return Ok(Err(NoPassage::NoMatch));
    };
    if said.rfind(quote) != Some(at) {
        return Ok(Err(NoPassage::Ambiguous));
    }
    let from = start + said[..at].chars().count() as i32;
    Ok(Ok((from, from + quote.chars().count() as i32)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_feeds_dates_keep_the_day_as_written_and_an_unreadable_one_is_unknown() {
        let read = |stamp| {
            let (day, time) = moment(stamp);
            (day.map(|day| day.to_string()), time)
        };
        let some = |day: &str, time: Option<&str>| (Some(day.to_owned()), time.map(str::to_owned));
        for (stamp, kept) in [
            (
                "Wed, 23 Dec 2026 00:10:00 +0900",
                some("2026-12-23", Some("2026-12-23T00:10:00+09:00")),
            ),
            (
                "Mon, 23 Dec 2026 10:00:00 GMT",
                some("2026-12-23", Some("2026-12-23T10:00:00+00:00")),
            ),
            (
                "2026-12-18T00:00:00Z",
                some("2026-12-18", Some("2026-12-18T00:00:00+00:00")),
            ),
            (
                "2026-12-18T09:30Z",
                some("2026-12-18", Some("2026-12-18T09:30:00+00:00")),
            ),
            ("2026-12-18", some("2026-12-18", None)),
            ("yesterday", (None, None)),
            ("0000-01-01T00:00:00Z", (None, None)),
        ] {
            assert_eq!(read(stamp), kept, "{stamp}");
        }
    }

    #[test]
    fn a_changed_entry_is_a_new_revision_and_a_new_timestamp_is_not() {
        let entry = |updated: &str| FeedEntry {
            title: "Release".into(),
            updated: Some(updated.into()),
            ..FeedEntry::default()
        };
        let said =
            |updated: &str, words: &str| format!("## Release\nUpdated: {updated}\n\n> {words}");
        let first = revision(&entry("1"), &said("1", "It is out."));
        assert_eq!(first, revision(&entry("2"), &said("2", "It is out.")));
        assert_ne!(first, revision(&entry("1"), &said("1", "It is withdrawn.")));
    }
}
