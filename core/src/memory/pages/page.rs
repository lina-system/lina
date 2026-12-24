//! Brain markdown page parser: undated or untagged lines default to `owner` (owner-authored).

use std::collections::HashMap;
use std::sync::LazyLock;

use chrono::NaiveDate;
use regex::Regex;
use serde::Serialize;
use serde_norway::{Mapping, Value};
use unicode_normalization::UnicodeNormalization as _;

use super::history::digest;
use crate::large_files::Pointer;

const TYPES: &[&str] = &[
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
const METAFILES: &[&str] = &["index.md", "readme.md", "schema.md", "resolver.md"];
const DIVIDER: &str = "---";

static HEADING: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)^#{1,6}[ \t]*(?:timeline|타임라인)[ \t]*$").unwrap());
static BULLET: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^[-*][ \t]+").unwrap());
/// ASCII digits only (pages do not use non-ASCII numeral scripts).
static DATED: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^[-*][ \t]+(?:\*\*)?([0-9]{4})[-./]([0-9]{1,2})[-./]([0-9]{1,2})(?:\*\*)?[ \t]*[:|\x{2014}\x{2013}-]?[ \t]*(.*)$").unwrap()
});
static TAGGED: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^(owner|agent|external)[ \t]*\|[ \t]*([^|]*?)[ \t]*\|[ \t]?(.*)$").unwrap()
});
/// Non-slug characters excluding Unicode combining marks that Rust's `\w` accepts.
static NOT_SLUG: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"[^\p{L}\p{N}_.\-]+").unwrap());
static DASHES: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"-{2,}").unwrap());

#[derive(Debug, Serialize)]
pub struct Page {
    pub slug: String,
    pub path: String,
    #[serde(rename = "type")]
    pub kind: Option<String>,
    pub title: String,
    pub compiled: String,
    pub sha256: String,
    pub person: Option<String>,
    pub lines: Vec<Line>,
}

#[derive(Debug, Serialize)]
pub struct Line {
    pub at: Option<String>,
    pub grade: String,
    pub text: String,
    #[serde(rename = "ref")]
    pub source: Option<String>,
}

/// Assigns slugs by file stem, falling back to full path slug and then path-hash suffix on collisions (`A.md` vs `a.md`).
pub fn pages(files: Vec<(String, Vec<u8>)>) -> Vec<Page> {
    let mut pages: Vec<Page> = files
        .into_iter()
        .filter_map(|(p, b)| page(nfc(&p), b))
        .collect();
    let stems: Vec<String> = pages.iter().map(|p| slugify(stem(&p.path))).collect();
    let by_stem = counts(&stems);
    let slugs: Vec<String> = pages
        .iter()
        .zip(&stems)
        .map(|(p, s)| {
            if by_stem[s.as_str()] == 1 {
                s.clone()
            } else {
                p.path[..p.path.len() - 3]
                    .split('/')
                    .map(slugify)
                    .collect::<Vec<_>>()
                    .join("/")
            }
        })
        .collect();
    let by_slug = counts(&slugs);
    for (p, slug) in pages.iter_mut().zip(&slugs) {
        p.slug = if by_slug[slug.as_str()] == 1 {
            slug.clone()
        } else {
            format!("{slug}-{}", &digest(p.path.as_bytes())[..8])
        };
    }
    pages
}

fn page(path: String, bytes: Vec<u8>) -> Option<Page> {
    let name = path.rsplit('/').next().unwrap_or_default();
    if path.split('/').any(|p| p.starts_with('.'))
        || METAFILES.contains(&name.to_lowercase().as_str())
        || bytes.contains(&0)
        || Pointer::parse(&bytes).is_some()
    {
        return None;
    }
    let sha256 = digest(&bytes);
    let text = String::from_utf8(bytes).ok()?;
    let (front, compiled, lines) = parse(&text);
    let fs = |k| front.get(k).and_then(Value::as_str);
    let kind = fs("type").filter(|k| TYPES.contains(k)).map(str::to_owned);
    let title = fs("title")
        .filter(|t| !t.trim().is_empty())
        .map_or_else(|| stem(&path).to_owned(), nfc);
    let person = fs("person")
        .map(str::trim)
        .filter(|p| !p.is_empty())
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

fn stem(path: &str) -> &str {
    let name = path.rsplit('/').next().unwrap_or_default();
    &name[..name.len() - 3]
}

fn parse(text: &str) -> (Mapping, String, Vec<Line>) {
    let lines: Vec<&str> = text.split_inclusive('\n').collect();
    let (front, body) = frontmatter(&lines);
    match timeline(&lines, body) {
        None => (front, lines[body..].concat(), Vec::new()),
        Some((div, after)) => (front, lines[body..div].concat(), entries(&lines[after..])),
    }
}

fn frontmatter(lines: &[&str]) -> (Mapping, usize) {
    let is_div = |l: &&str| l.trim_end_matches(['\r', '\n']) == DIVIDER;
    if !lines.first().is_some_and(is_div) {
        return (Mapping::new(), 0);
    }
    match lines[1..].iter().position(is_div) {
        None => (Mapping::new(), 0),
        Some(at) => (
            serde_norway::from_str(&lines[1..=at].concat()).unwrap_or_default(),
            at + 2,
        ),
    }
}

fn timeline(lines: &[&str], start: usize) -> Option<(usize, usize)> {
    (start..lines.len())
        .filter(|&i| lines[i].trim() == DIVIDER)
        .find_map(|div| {
            let h = (div + 1..lines.len()).find(|&i| !lines[i].trim().is_empty())?;
            HEADING.is_match(lines[h].trim()).then_some((div, h + 1))
        })
}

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
    raws.iter().map(|r| entry(r)).collect()
}

fn entry(raw: &str) -> Line {
    let parts: Vec<&str> = raw.split('\n').collect();
    let joined = |ps: &[&str]| ps.iter().map(|p| p.trim()).collect::<Vec<_>>().join(" ");
    let undated = || Line {
        at: None,
        grade: "owner".to_owned(),
        text: BULLET.replace(joined(&parts).trim(), "").into_owned(),
        source: None,
    };
    let Some(dated) = DATED.captures(parts[0].trim_end_matches('\r')) else {
        return undated();
    };
    let (y, m, d) = (
        dated[1].parse::<i32>().unwrap_or_default(),
        dated[2].parse::<u32>().unwrap_or_default(),
        dated[3].parse::<u32>().unwrap_or_default(),
    );
    // Postgres rejects year 0 dates.
    let Some(at) = NaiveDate::from_ymd_opt(y, m, d).filter(|_| y >= 1) else {
        return undated();
    };
    let mut rest_parts = vec![&dated[4]];
    rest_parts.extend_from_slice(&parts[1..]);
    let rest_joined = joined(&rest_parts);
    let rest = rest_joined.trim();
    let (grade, source, text) = match TAGGED.captures(rest) {
        Some(t) => (
            t[1].to_owned(),
            Some(t[2].to_owned()).filter(|s| !s.is_empty()),
            t[3].trim().to_owned(),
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
        format!("page-{}", &digest(nfc(name).as_bytes())[..8])
    } else {
        slug.to_owned()
    }
}

fn counts(items: &[String]) -> HashMap<&str, usize> {
    let mut map = HashMap::new();
    for item in items {
        *map.entry(item.as_str()).or_insert(0) += 1;
    }
    map
}

pub(super) fn line_digest(text: &str) -> String {
    digest(nfc(text).trim().as_bytes())
}

/// Removes every complete timeline entry whose normalized parsed text matches `target_digest`,
/// using the same frontmatter, timeline heading, and multiline bullet boundaries as `parse`.
pub(super) fn remove_timeline_entry(body: &str, target_digest: &str) -> String {
    let lines: Vec<&str> = body.split_inclusive('\n').collect();
    let (_, body_start) = frontmatter(&lines);
    let Some((_, after)) = timeline(&lines, body_start) else {
        return body.to_owned();
    };
    let mut out = lines[..after].concat();
    let mut raws: Vec<String> = Vec::new();
    for line in &lines[after..] {
        if BULLET.is_match(line) {
            raws.push(String::new());
        }
        if let Some(raw) = raws.last_mut() {
            raw.push_str(line);
        } else {
            out.push_str(line);
        }
    }
    for raw in raws {
        if line_digest(&entry(&raw).text) != target_digest {
            out.push_str(&raw);
        }
    }
    out
}

fn nfc(text: &str) -> String {
    text.nfc().collect()
}

/// Appends one owner-grade timeline bullet citing `msg:<uid>` to an area page, creating the page
/// when absent. Returns `Ok(None)` when an owner line already cites `msg:<uid>`. Refuses to modify
/// an existing file whose frontmatter does not declare `type: concept` and NFC title `area`.
pub(super) fn append_area_line(
    existing: Option<&str>,
    area: &str,
    date: &str,
    uid: &str,
    text: &str,
) -> Result<Option<String>, String> {
    let title = nfc(area);
    let source = format!("msg:{uid}");
    let normalized = text.replace("\r\n", "\n").replace('\r', "\n");
    let body = normalized.trim().replace('\n', "\n  ");
    let bullet = format!("- {date} | owner | {source} | {body}\n");

    let Some(content) = existing else {
        let mut front = Mapping::new();
        front.insert(
            Value::String("type".into()),
            Value::String("concept".into()),
        );
        front.insert(Value::String("title".into()), Value::String(title));
        let yaml = serde_norway::to_string(&front).expect("area frontmatter serializes");
        let yaml = yaml.trim_end_matches('\n');
        return Ok(Some(format!(
            "---\n{yaml}\n---\n\n---\n\n## Timeline\n\n{bullet}"
        )));
    };

    let raw_lines: Vec<&str> = content.split_inclusive('\n').collect();
    let (front, body_start) = frontmatter(&raw_lines);
    let fs = |k| front.get(k).and_then(Value::as_str);
    if fs("type") != Some("concept") || fs("title").map(nfc).as_deref() != Some(title.as_str()) {
        return Err(format!(
            "the existing area page does not have type: concept and title: {title}; update or move it on the Desk"
        ));
    }
    let has_timeline = timeline(&raw_lines, body_start);
    if let Some((_, after)) = has_timeline
        && entries(&raw_lines[after..])
            .iter()
            .any(|line| line.grade == "owner" && line.source.as_deref() == Some(source.as_str()))
    {
        return Ok(None);
    }

    let mut out = content.to_owned();
    if !out.is_empty() && !out.ends_with('\n') {
        out.push('\n');
    }
    if has_timeline.is_none() {
        if !out.is_empty() && !out.ends_with("\n\n") {
            out.push('\n');
        }
        out.push_str("---\n\n## Timeline\n\n");
    }
    out.push_str(&bullet);
    Ok(Some(out))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::large_files::Sha256;

    #[test]
    fn a_page_an_area_and_a_line_keep_their_known_digests() {
        const PRINT: &str = "df0fe79898ef413ea686b3c25368cff678815b14862c796aa366ca40bdb547c7";
        let pages = pages(vec![("print.md".to_owned(), b"# Print\n".to_vec())]);
        assert_eq!(
            pages[0].sha256,
            "e12dd9c3d99be8aab3d74e4fd3026d12aa40b0256a0d4b22e266a1ac627ea40b"
        );
        assert_eq!(line_digest(" Print "), PRINT);
        assert_eq!(
            crate::memory::pages::area_path("Print"),
            format!("areas/area-{PRINT}.md")
        );
    }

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
        let paths: Vec<&str> = pages.iter().map(|p| p.path.as_str()).collect();
        assert_eq!(paths, ["page.md"]);
    }

    #[test]
    fn area_page_appends_owner_lines_without_losing_existing_text_or_duplicating_sources() {
        for area in ["Print", "123", "true", "foo: bar"] {
            let created = append_area_line(
                None,
                area,
                "2026-12-21",
                "beta:1",
                "The only output format is PDF.",
            )
            .unwrap()
            .unwrap();
            let parsed = pages(vec![(
                "areas/area-x.md".to_owned(),
                created.clone().into_bytes(),
            )]);
            assert_eq!(parsed.len(), 1);
            assert_eq!(parsed[0].kind.as_deref(), Some("concept"));
            assert_eq!(parsed[0].title, area);
            assert_eq!(parsed[0].lines.len(), 1);
            assert_eq!(parsed[0].lines[0].grade, "owner");
            assert_eq!(parsed[0].lines[0].source.as_deref(), Some("msg:beta:1"));
            assert_eq!(parsed[0].lines[0].text, "The only output format is PDF.");
            assert_eq!(
                append_area_line(
                    Some(&created),
                    area,
                    "2026-12-21",
                    "beta:1",
                    "The only output format is PDF.",
                )
                .unwrap(),
                None
            );
        }

        let prose = "---\ntype: concept\ntitle: Print\n---\nOwner notes.";
        let added = append_area_line(
            Some(prose),
            "Print",
            "2026-12-21",
            "beta:2",
            "Line one.\n- Not a second bullet.",
        )
        .unwrap()
        .unwrap();
        assert!(added.starts_with(prose));
        let parsed = pages(vec![("areas/area-x.md".to_owned(), added.into_bytes())]);
        assert_eq!(parsed[0].lines.len(), 1);
        assert_eq!(parsed[0].lines[0].source.as_deref(), Some("msg:beta:2"));
        assert_eq!(parsed[0].lines[0].text, "Line one. - Not a second bullet.");

        let mismatched = "---\ntype: project\ntitle: Print\n---\nOwned elsewhere.\n";
        assert!(append_area_line(Some(mismatched), "Print", "2026-12-21", "beta:3", "X.").is_err());
        let wrong_title = "---\ntype: concept\ntitle: Other\n---\nOwned elsewhere.\n";
        assert!(
            append_area_line(Some(wrong_title), "Print", "2026-12-21", "beta:3", "X.").is_err()
        );
    }
}
