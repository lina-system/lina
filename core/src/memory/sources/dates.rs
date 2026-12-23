use std::sync::LazyLock;

use chrono::{DateTime, Datelike, NaiveDate};
use regex::Regex;

#[derive(Debug, Default, PartialEq, Eq)]
pub(super) struct Dates {
    pub(super) published: Option<NaiveDate>,
    pub(super) period: Option<(NaiveDate, NaiveDate)>,
}

pub(super) fn extract(text: &str) -> Dates {
    let headers = PUBLISHED.captures_iter(text).filter_map(|c| iso(&c[1]));
    let published = unique(
        headers
            .chain(meta_published(text))
            .chain(front_matter_published(text)),
    );
    let period = unique(PERIOD.captures_iter(text).filter_map(|c| {
        let (start, end) = (iso(&c[1])?, iso(&c[2])?);
        (start <= end).then_some((start, end))
    }));
    Dates { published, period }
}

const LEAD: &str = r"(?im)^[ \t*_|#-]*";
const DATE: &str = "([0-9]{4}-[0-9]{2}-[0-9]{2})";
const SEP: &str = r"\**[ \t]*[:|][ \t]*\**[ \t]*";
const END: &str = r"\**[ \t]*\|?[ \t\r]*$";
const JOIN: &str = r"\**[ \t]*(?:\|[ \t]*|[ \t]+(?:to|through|[–—-])[ \t]+)\**[ \t]*";

static PUBLISHED: LazyLock<Regex> = LazyLock::new(|| {
    let label = "(?:filing date|date filed|date of filing|filed(?: on)?|publication date\
        |date of publication|date published|published(?: on| date)?)";
    Regex::new(&[LEAD, label, SEP, DATE, END].concat()).unwrap()
});

static PERIOD: LazyLock<Regex> = LazyLock::new(|| {
    let label = "(?:reporting period|coverage period|period covered|period of report\
        |fiscal period|report period|period|coverage)";
    Regex::new(&[LEAD, label, SEP, DATE, JOIN, DATE, END].concat()).unwrap()
});

static META: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r#"(?is)<meta\s+(?:[^>"'<]|"[^"]*"|'[^']*')*>"#).unwrap());
static ATTR: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"(?is)([a-z][a-z0-9:_-]*)\s*=\s*(?:"([^"]*)"|'([^']*)')"#).unwrap()
});

/// The `published` the page renderer writes above a page. It quotes a value that starts with a digit.
fn front_matter_published(text: &str) -> Option<NaiveDate> {
    let (matter, _) = text.strip_prefix("---\n")?.split_once("\n---\n")?;
    let value = matter
        .lines()
        .find_map(|line| line.strip_prefix("published: "))?;
    stamp_day(value.strip_prefix('"')?.strip_suffix('"')?)
}

const META_KEYS: [&str; 2] = ["article:published_time", "datePublished"];

fn meta_published(text: &str) -> impl Iterator<Item = NaiveDate> + '_ {
    META.find_iter(text).filter_map(|tag| {
        let (mut keyed, mut content) = (false, None);
        for attr in ATTR.captures_iter(tag.as_str()) {
            let value = attr.get(2).or_else(|| attr.get(3))?.as_str();
            match attr[1].to_ascii_lowercase().as_str() {
                "property" | "name" | "itemprop" => {
                    keyed |= META_KEYS
                        .iter()
                        .any(|k| k.eq_ignore_ascii_case(value.trim()));
                }
                "content" if content.is_some() => return None,
                "content" => content = Some(value),
                _ => {}
            }
        }
        stamp_day(content.filter(|_| keyed)?)
    })
}

/// The calendar day of a date or an RFC 3339 time, as written.
fn stamp_day(stamp: &str) -> Option<NaiveDate> {
    let stamp = stamp.trim();
    if stamp.len() > 10 {
        DateTime::parse_from_rfc3339(stamp).ok()?;
    }
    iso(stamp.get(..10)?)
}

pub(super) fn iso(s: &str) -> Option<NaiveDate> {
    // chrono reads the year zero, signed and longer years. PostgreSQL refuses them, which would abort the source insert.
    // It also skips blanks, so `26- 06- 15` would be a day of the year 26.
    if !s.bytes().take(4).all(|b| b.is_ascii_digit()) {
        return None;
    }
    let day = NaiveDate::parse_from_str(s, "%Y-%m-%d").ok()?;
    (1..=9999).contains(&day.year()).then_some(day)
}

fn unique<T: PartialEq>(mut items: impl Iterator<Item = T>) -> Option<T> {
    let first = items.next()?;
    items.all(|item| item == first).then_some(first)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn day(y: i32, m: u32, d: u32) -> NaiveDate {
        NaiveDate::from_ymd_opt(y, m, d).unwrap()
    }

    #[test]
    fn filing_header_and_period_line() {
        let text =
            "# Quarterly report\n\nFiling Date: 2024-05-02\nPeriod: 2024-01-01 to 2024-03-31\n";
        assert_eq!(
            extract(text),
            Dates {
                published: Some(day(2024, 5, 2)),
                period: Some((day(2024, 1, 1), day(2024, 3, 31)))
            }
        );
    }

    #[test]
    fn markdown_forms() {
        let bold =
            extract("**Published:** 2023-11-09\n**Reporting period:** 2023-07-01 – 2023-09-30");
        assert_eq!(bold.published, Some(day(2023, 11, 9)));
        assert_eq!(bold.period, Some((day(2023, 7, 1), day(2023, 9, 30))));

        let one_cell =
            extract("| Date filed | 2023-11-09 |\n| Period | 2023-07-01 to 2023-09-30 |\n");
        assert_eq!(one_cell.published, Some(day(2023, 11, 9)));
        assert_eq!(one_cell.period, Some((day(2023, 7, 1), day(2023, 9, 30))));

        let two_cells = extract("| --- | --- | --- |\n| Coverage | 2022-01-01 | 2022-12-31 |\n");
        assert_eq!(two_cells.period, Some((day(2022, 1, 1), day(2022, 12, 31))));
    }

    #[test]
    fn meta_tags_in_any_attribute_order() {
        let a = r#"<meta property="article:published_time" content="2024-03-05T10:00:00Z">"#;
        let b = r#"<META content='2024-03-05' PROPERTY='article:published_time' />"#;
        let c = r#"<meta content="2024-03-05T10:00:00+09:00" itemprop="datePublished">"#;
        for html in [a, b, c] {
            assert_eq!(extract(html).published, Some(day(2024, 3, 5)), "{html}");
        }
    }

    #[test]
    fn front_matter_dates_count_only_above_the_page() {
        let page =
            |date: &str| format!("---\ntitle: Release\npublished: \"{date}\"\n---\n\nIt is out.");
        for date in ["2024-03-05", "2024-03-05T23:30:00-08:00"] {
            assert_eq!(extract(&page(date)).published, Some(day(2024, 3, 5)));
        }
        for text in [
            page("March 5, 2024"),
            page("2024"),
            format!("Quoted below.\n{}", page("2024-03-05T10:00:00Z")),
        ] {
            assert_eq!(extract(&text), Dates::default(), "{text}");
        }
    }

    #[test]
    fn rfc3339_keeps_the_local_calendar_day() {
        let west =
            r#"<meta property="article:published_time" content="2024-03-05T23:30:00-08:00">"#;
        let east =
            r#"<meta property="article:published_time" content="2024-03-05T00:10:00+09:00">"#;
        assert_eq!(extract(west).published, Some(day(2024, 3, 5)));
        assert_eq!(extract(east).published, Some(day(2024, 3, 5)));
    }

    #[test]
    fn unlabeled_or_unrelated_dates_stay_absent() {
        let text = "Meeting notes 2024-03-05\nupdated 2024-03-06\n\
            <meta property=\"og:title\" content=\"2024-03-05\">\n\
            <meta name=\"robots\" content=\"2024-03-05\">\n\
            Filed: 2024-03-05 by counsel\nPeriod: 2024-01-01 and later\n";
        assert_eq!(extract(text), Dates::default());
    }

    #[test]
    fn an_update_time_never_supplies_a_publication_date() {
        for text in [
            "Updated: 2024-03-05T10:00:00Z",
            "<entry><updated>2024-03-05T10:00:00Z</updated></entry>",
            r#"<meta property="article:modified_time" content="2024-03-05T10:00:00Z">"#,
        ] {
            assert_eq!(extract(text), Dates::default());
        }
    }

    #[test]
    fn malformed_values_stay_absent() {
        for text in [
            "Filing Date: 2024-02-30",
            "Published: 0000-01-01",
            r#"<meta property="article:published_time" content="2024-03-05T25:00:00Z">"#,
            "Filing Date: 2024-03",
            "Published: 03/05/2024",
            "Published: 2024-3-5",
            r#"<meta property="article:published_time" content="2024-03-05T25">"#,
            r#"<meta property="article:published_time" content="March 5, 2024">"#,
            r#"<meta property="article:published_time">"#,
            "Period: 2024-01-01 to 2024-13-31",
            "Period: 2024-01 to 2024-03",
        ] {
            assert_eq!(extract(text), Dates::default(), "{text}");
        }
    }

    #[test]
    fn reversed_period_is_absent_and_leaves_published() {
        let dates = extract("Filed: 2024-05-02\nPeriod: 2024-03-31 to 2024-01-01");
        assert_eq!(
            dates,
            Dates {
                published: Some(day(2024, 5, 2)),
                period: None
            }
        );
    }

    #[test]
    fn disagreeing_dates_are_ambiguous() {
        let published = extract(
            "Filed: 2024-05-02\n<meta property=\"article:published_time\" content=\"2024-05-03\">",
        );
        assert_eq!(published.published, None);
        let period = extract("Period: 2024-01-01 to 2024-03-31\nPeriod: 2024-04-01 to 2024-06-30");
        assert_eq!(period.period, None);
    }

    #[test]
    fn agreeing_repeats_are_one_date() {
        let text =
            "Filed: 2024-05-02\n<meta itemprop=\"datePublished\" content=\"2024-05-02T08:00:00Z\">";
        assert_eq!(extract(text).published, Some(day(2024, 5, 2)));
    }
}
