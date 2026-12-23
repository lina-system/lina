//! The entries of a feed an agent read, each a range of the source that shows them.

use chrono::{DateTime, NaiveDate, SecondsFormat};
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
                &revision(entry, day, passage(body, entry)),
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

/// What the entry says: its title, its words and the *day* it names. A new update time, another link or another notation
/// of the day says nothing new.
fn revision(entry: &FeedEntry, day: Option<NaiveDate>, passage: &str) -> String {
    let words = passage.lines().find_map(|line| line.strip_prefix("> "));
    let day = day.map(|day| day.to_string()).unwrap_or_default();
    digest(&[&entry.title, &day, words.unwrap_or_default()])
}

/// PostgreSQL refuses an offset of 16 hours or more.
const OFFSETS: i32 = 16 * 3600;

/// The calendar day a feed's date names where it was written and, when it names a time and its zone too, that instant.
fn moment(stamp: &str) -> (Option<NaiveDate>, Option<String>) {
    // Feeds get the weekday wrong, and the date is right without it.
    let unnamed = stamp.split_once(", ").map_or(stamp, |(_, rest)| rest);
    let time = DateTime::parse_from_rfc3339(stamp)
        .or_else(|_| DateTime::parse_from_str(stamp, "%Y-%m-%dT%H:%M%#z"))
        .or_else(|_| DateTime::parse_from_rfc2822(unnamed));
    match time {
        Ok(time) => match dates::iso(&time.format("%Y-%m-%d").to_string()) {
            Some(day) => {
                let known = time.offset().local_minus_utc().abs() < OFFSETS;
                // PostgreSQL refuses a leap second with a fraction.
                (
                    Some(day),
                    known.then(|| time.to_rfc3339_opts(SecondsFormat::Secs, false)),
                )
            }
            None => (None, None),
        },
        Err(_) => (written_day(stamp, unnamed), None),
    }
}

/// The day of a date whose time or zone is unreadable: `2026-06-15 12:00`, `2026.06.15` or `15 Jun 2026 09:00 KST`.
fn written_day(stamp: &str, unnamed: &str) -> Option<NaiveDate> {
    let words: Vec<&str> = unnamed.split_whitespace().take(3).collect();
    if let [day, month, year] = words[..]
        && year.len() == 4
        && let Ok(day) = NaiveDate::parse_from_str(&format!("{day} {month} {year}"), "%d %b %Y")
    {
        return dates::iso(&day.to_string());
    }
    let (day, rest) = stamp.split_at_checked(10)?;
    if rest.starts_with(|c: char| c.is_ascii_digit()) {
        return None;
    }
    dates::iso(&day.replace(['.', '/'], "-"))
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
            ("2026-06-15 12:00:00", some("2026-06-15", None)),
            ("2026-06-15T12:00:00", some("2026-06-15", None)),
            ("Mon, 15 Jun 2026 09:00:00 KST", some("2026-06-15", None)),
            ("2026.06.15", some("2026-06-15", None)),
            ("2026-06-01T00:00:00+23:00", some("2026-06-01", None)),
            ("15/06/2026", (None, None)),
            ("+99999-06-01", (None, None)),
            ("15 Jun 99999 12:00:00 GMT", (None, None)),
            ("-999-01-01", (None, None)),
            ("00- 01- 01", (None, None)),
            ("26. 06. 15", (None, None)),
            ("05/ 06/ 26", (None, None)),
            ("+026-06-15", (None, None)),
            ("000-01- 01", (None, None)),
            (
                "2016-12-31T23:59:60.999999999Z",
                some("2016-12-31", Some("2016-12-31T23:59:60+00:00")),
            ),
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
        let first = revision(&entry("1"), None, &said("1", "It is out."));
        assert_eq!(first, revision(&entry("2"), None, &said("2", "It is out.")));
        assert_ne!(
            first,
            revision(&entry("1"), None, &said("1", "It is withdrawn."))
        );
    }

    #[test]
    fn another_link_or_notation_of_the_day_is_no_new_revision_and_another_day_is() {
        let entry = |link: &str, published: &str| FeedEntry {
            title: "Release".into(),
            link: Some(link.into()),
            published: Some(published.into()),
            ..FeedEntry::default()
        };
        let said = "## Release\n\n> It is out.";
        let of = |link, published| revision(&entry(link, published), moment(published).0, said);
        let first = of("http://example.test/1", "2026-06-15");
        assert_eq!(first, of("https://example.test/1?visit=2", "2026-06-15"));
        for same in ["2026-06-15T00:00:00Z", "Mon, 15 Jun 2026 09:00:00 KST"] {
            assert_eq!(first, of("http://example.test/1", same), "{same}");
        }
        assert_ne!(first, of("http://example.test/1", "2026-06-16"));
        assert_ne!(first, of("http://example.test/1", "soon"));
    }
}
