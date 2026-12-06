//! A page file of the brain repository, read as the index needs it: the port of what hermes_cli/brain/page.py and
//! scan.py make of the same file, so a slug and a line's text equal the rows the Python import wrote and a line moved
//! from its timeline stays with its page. One change: a line with no grade tag was written by hand, the person's own,
//! so it is the owner's (Python graded it external). Not carried: the sync-conflict and artifact-folder rules, the
//! folder-to-type mapping, aliases, edges, merges and the date of a file name.

use std::collections::HashMap;
use std::sync::LazyLock;

use chrono::NaiveDate;
use regex::Regex;
use serde::Serialize;
use serde_norway::{Mapping, Value};
use sha2::{Digest as _, Sha256};
use unicode_normalization::UnicodeNormalization as _;

use crate::large_files::Pointer;

const TYPES: [&str; 9] = [
    "person",
    "organization",
    "project",
    "program",
    "concept",
    "idea",
    "source",
    "meeting",
    "writing",
];
const METAFILES: [&str; 4] = ["index.md", "readme.md", "schema.md", "resolver.md"];
const DIVIDER: &str = "---";

static HEADING: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)^#{1,6}[ \t]*(?:timeline|타임라인)[ \t]*$").unwrap());
static BULLET: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^[-*][ \t]+").unwrap());
/// Python's `\d` also takes a digit of another script; no date in a page is written so.
static DATED: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"^[-*][ \t]+(?:\*\*)?([0-9]{4})[-./]([0-9]{1,2})[-./]([0-9]{1,2})(?:\*\*)?[ \t]*[:|\x{2014}\x{2013}-]?[ \t]*(.*)$",
    )
    .unwrap()
});
/// The rest of a dated line as the brain writes one: `grade | ref | text`.
static TAGGED: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^(owner|agent|external)[ \t]*\|[ \t]*([^|]*?)[ \t]*\|[ \t]?(.*)$").unwrap()
});
/// Python's `[^\w.\-]`: its `\w` is a letter, a number or `_`, where the regex crate's also takes a mark.
static NOT_SLUG: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"[^\p{L}\p{N}_.\-]+").unwrap());
static DASHES: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"-{2,}").unwrap());

/// One page file as `brain.index` takes it.
#[derive(Debug, Serialize)]
pub struct Page {
    pub slug: String,
    pub path: String,
    /// None when the file names none of the page types.
    #[serde(rename = "type")]
    pub kind: Option<String>,
    pub title: String,
    pub compiled: String,
    pub sha256: String,
    /// The front matter `person` when it is a non-empty string.
    pub person: Option<String>,
    pub lines: Vec<Line>,
}

#[derive(Debug, Serialize)]
pub struct Line {
    /// `YYYY-MM-DD`; None when the line names no date.
    pub at: Option<String>,
    pub grade: String,
    pub text: String,
    /// The ref of the line's tag as written; None when the line has no tag or the ref is empty.
    #[serde(rename = "ref")]
    pub source: Option<String>,
}

/// The pages of a repository's files, each `(path, bytes)`: every file but the skipped ones, with its slug. The file
/// name's slug; when two files share it, each takes its path's slug instead, and a digest of the path when even that
/// is shared (`A.md` beside `a.md`).
pub fn pages(files: Vec<(String, Vec<u8>)>) -> Vec<Page> {
    let mut pages: Vec<Page> = files
        .into_iter()
        .filter_map(|(path, bytes)| page(nfc(&path), bytes))
        .collect();
    let stems: Vec<String> = pages.iter().map(|page| slugify(stem(&page.path))).collect();
    let by_stem = counts(&stems);
    let slugs: Vec<String> = pages
        .iter()
        .zip(&stems)
        .map(|(page, stem)| {
            if by_stem[stem.as_str()] == 1 {
                stem.clone()
            } else {
                let path = &page.path[..page.path.len() - 3];
                path.split('/').map(slugify).collect::<Vec<_>>().join("/")
            }
        })
        .collect();
    let by_slug = counts(&slugs);
    for (page, slug) in pages.iter_mut().zip(&slugs) {
        page.slug = if by_slug[slug.as_str()] == 1 {
            slug.clone()
        } else {
            format!("{slug}-{}", &hex(page.path.as_bytes())[..8])
        };
    }
    pages
}

/// The page of one file, its slug still empty; None for a file the index skips: a hidden one or one in a hidden
/// folder, a metafile, a large file's pointer, and bytes no page holds (not UTF-8, or a NUL, which Postgres text cannot
/// hold).
fn page(path: String, bytes: Vec<u8>) -> Option<Page> {
    let name = path.rsplit('/').next().unwrap_or_default();
    if path.split('/').any(|part| part.starts_with('.'))
        || METAFILES.contains(&name.to_lowercase().as_str())
        || bytes.contains(&0)
        || Pointer::parse(&bytes).is_some()
    {
        return None;
    }
    let sha256 = hex(&bytes);
    let text = String::from_utf8(bytes).ok()?;
    let (front, compiled, lines) = parse(&text);
    let kind = front
        .get("type")
        .and_then(Value::as_str)
        .filter(|kind| TYPES.contains(kind))
        .map(str::to_owned);
    let title = front
        .get("title")
        .and_then(Value::as_str)
        .filter(|title| !title.trim().is_empty())
        .map_or_else(|| stem(&path).to_owned(), nfc);
    let person = front
        .get("person")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|person| !person.is_empty())
        .map(nfc);
    Some(Page {
        slug: String::new(),
        path,
        kind,
        title,
        compiled,
        sha256,
        person,
        lines,
    })
}

/// The file name without its `.md`.
fn stem(path: &str) -> &str {
    let name = path.rsplit('/').next().unwrap_or_default();
    &name[..name.len() - 3]
}

/// The parts of a page's text: its frontmatter (empty when there is none or it does not parse), the compiled text
/// between the frontmatter and the timeline's divider, and the timeline's lines. Only `\n` ends a line, as in an
/// editor.
fn parse(text: &str) -> (Mapping, String, Vec<Line>) {
    let lines: Vec<&str> = text.split_inclusive('\n').collect();
    let (front, body) = frontmatter(&lines);
    match timeline(&lines, body) {
        None => (front, lines[body..].concat(), Vec::new()),
        Some((divider, after)) => (
            front,
            lines[body..divider].concat(),
            entries(&lines[after..]),
        ),
    }
}

/// The frontmatter between a first line `---` and the next one, and the line after it; a frontmatter that does not
/// parse is still skipped.
fn frontmatter(lines: &[&str]) -> (Mapping, usize) {
    let divider = |line: &&str| line.trim_end_matches(['\r', '\n']) == DIVIDER;
    if !lines.first().is_some_and(divider) {
        return (Mapping::new(), 0);
    }
    match lines[1..].iter().position(divider) {
        None => (Mapping::new(), 0),
        Some(at) => {
            let yaml = lines[1..=at].concat();
            (serde_norway::from_str(&yaml).unwrap_or_default(), at + 2)
        }
    }
}

/// The first `---` line from `start` whose next line with text is the timeline heading, and the line after the
/// heading.
fn timeline(lines: &[&str], start: usize) -> Option<(usize, usize)> {
    (start..lines.len())
        .filter(|&at| lines[at].trim() == DIVIDER)
        .find_map(|divider| {
            let heading = (divider + 1..lines.len()).find(|&at| !lines[at].trim().is_empty())?;
            HEADING
                .is_match(lines[heading].trim())
                .then_some((divider, heading + 1))
        })
}

/// One line for each bullet, with the lines that follow it up to the next bullet; the text before the first bullet
/// is none.
fn entries(lines: &[&str]) -> Vec<Line> {
    let mut raws: Vec<String> = Vec::new();
    for line in lines {
        if BULLET.is_match(line) {
            raws.push(String::new());
        }
        if let Some(raw) = raws.last_mut() {
            raw.push_str(line);
        }
    }
    raws.iter().map(|raw| entry(raw)).collect()
}

/// A bullet and its lines, joined with a space: the date its first line starts with, then the grade of a tagged
/// line, else the owner's.
fn entry(raw: &str) -> Line {
    let parts: Vec<&str> = raw.split('\n').collect();
    let joined = |parts: &[&str]| {
        parts
            .iter()
            .map(|part| part.trim())
            .collect::<Vec<_>>()
            .join(" ")
    };
    let body = joined(&parts);
    let undated = || Line {
        at: None,
        grade: "owner".to_owned(),
        text: BULLET.replace(body.trim(), "").into_owned(),
        source: None,
    };
    let Some(dated) = DATED.captures(parts[0].trim_end_matches('\r')) else {
        return undated();
    };
    let year: i32 = dated[1].parse().unwrap_or_default();
    let (month, day): (u32, u32) = (
        dated[2].parse().unwrap_or_default(),
        dated[3].parse().unwrap_or_default(),
    );
    // Python's date has no year 0, and Postgres refuses one.
    let Some(at) = NaiveDate::from_ymd_opt(year, month, day).filter(|_| year >= 1) else {
        return undated();
    };
    let mut rest = vec![&dated[4]];
    rest.extend_from_slice(&parts[1..]);
    let rest = joined(&rest);
    let rest = rest.trim();
    let (grade, source, text) = match TAGGED.captures(rest) {
        Some(tagged) => (
            tagged[1].to_owned(),
            Some(tagged[2].to_owned()).filter(|source| !source.is_empty()),
            tagged[3].trim().to_owned(),
        ),
        None => ("owner".to_owned(), None, rest.to_owned()),
    };
    Line {
        at: Some(at.to_string()),
        grade,
        text,
        source,
    }
}

fn slugify(name: &str) -> String {
    let lowered = nfc(name).trim().to_lowercase();
    let dashed = NOT_SLUG.replace_all(&lowered, "-");
    let slug = DASHES.replace_all(&dashed, "-");
    let slug = slug.trim_matches(['-', '.']);
    if slug.is_empty() {
        format!("page-{}", &hex(nfc(name).as_bytes())[..8])
    } else {
        slug.to_owned()
    }
}

fn counts(slugs: &[String]) -> HashMap<&str, usize> {
    let mut counts = HashMap::new();
    for slug in slugs {
        *counts.entry(slug.as_str()).or_insert(0) += 1;
    }
    counts
}

fn nfc(text: &str) -> String {
    text.nfc().collect()
}

fn hex(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::large_files::Sha256;

    #[test]
    fn a_pointer_is_no_page() {
        let pointer = Pointer {
            sha256: Sha256([0; 32]),
            size: 9_000_000,
        };
        let pages = pages(vec![
            ("large.md".to_owned(), pointer.bytes()),
            ("page.md".to_owned(), b"A page.\n".to_vec()),
        ]);
        let paths: Vec<&str> = pages.iter().map(|page| page.path.as_str()).collect();
        assert_eq!(paths, ["page.md"]);
    }
}
