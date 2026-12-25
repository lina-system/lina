//! How much of a report a person sees without opening a fold (lina#69).

use std::sync::LazyLock;

use regex::Regex;

/// Five minutes of reading on a phone.
pub(super) const VISIBLE_MAX: usize = 8_000;
/// Quotes and callouts nested deeper than this are taken as plain text.
const DEEPEST: usize = 32;

/// The blocks of `apps/web/src/markdown.tsx`, which decide what a fold really hides.
struct Blocks {
    fence: Regex,
    heading: Regex,
    rule: Regex,
    quote: Regex,
    bullet: Regex,
    number: Regex,
    table_rule: Regex,
}

static BLOCKS: LazyLock<Blocks> = LazyLock::new(|| {
    // JavaScript's `\s` and `.` differ from this crate's.
    let regex = |pattern: &str| {
        let pattern = pattern
            .replace(r"\s", r"[\s\x{FEFF}--\x{85}]")
            .replace(".*", r"[^\n\r\x{2028}\x{2029}]*");
        Regex::new(&pattern).unwrap()
    };
    Blocks {
        fence: regex(r"^ {0,3}(`{3,}|~{3,})(.*)$"),
        heading: regex(r"^ {0,3}#{1,6}\s+.*\s*$"),
        rule: regex(r"^ {0,3}(?:-(?:\s*-){2,}|\*(?:\s*\*){2,}|_(?:\s*_){2,})\s*$"),
        quote: regex(r"^ {0,3}>\s?(.*)$"),
        bullet: regex(r"^\s*[-*+]\s+.*$"),
        number: regex(r"^\s*[0-9]{1,9}[.)]\s+.*$"),
        table_rule: regex(r"^\s*\|?\s*:?-+:?\s*(?:\|\s*:?-+:?\s*)*\|?\s*$"),
    }
});

/// The characters of the markdown outside every fold the app draws, with the titles of folds and callouts, without the
/// other text of fence lines and the marks of quotes.
/// `toolbox/skills/report-document/scripts/check.mjs` counts the same way, held to it by `length-cases.json`.
pub(super) fn visible(body: &str) -> usize {
    let body = body.replace("\r\n", "\n").replace('\r', "\n");
    count(body.split('\n').collect(), 0)
}

fn count(mut src: Vec<&str>, depth: usize) -> usize {
    let blocks = &*BLOCKS;
    let chars = |line: &str| line.chars().count();
    let (mut at, mut sum) = (0, 0);
    while let Some(&line) = src.get(at) {
        if let Some(fence) = blocks.fence.captures(line) {
            let (mark, info) = (
                fence.get(1).unwrap().as_str(),
                fence.get(2).unwrap().as_str(),
            );
            let close = (at + 1..src.len()).find_map(|end| Some((end, closes(mark, src[end])?)));
            let (end, after) = close.unwrap_or((src.len(), ""));
            let inner = &src[at + 1..end];
            sum += match kind(info, inner) {
                Kind::Fold => title(info, false),
                Kind::Callout if depth < DEEPEST => {
                    title(info, true) + count(inner.to_vec(), depth + 1)
                }
                Kind::Callout | Kind::Text => inner.iter().map(|line| chars(line)).sum(),
            };
            at = end + 1;
            if !after.is_empty() {
                src[end] = after;
                at = end;
            }
        } else if blocks.heading.is_match(line) || blocks.rule.is_match(line) {
            sum += chars(line);
            at += 1;
        } else if depth < DEEPEST && blocks.quote.is_match(line) {
            let inner: Vec<&str> = src[at..]
                .iter()
                .map_while(|line| Some(blocks.quote.captures(line)?.get(1).unwrap().as_str()))
                .collect();
            at += inner.len();
            sum += count(inner, depth + 1);
        } else if blocks.bullet.is_match(line) || blocks.number.is_match(line) {
            // An indented line belongs to its item, so a fence there is text.
            let item = if blocks.number.is_match(line) {
                &blocks.number
            } else {
                &blocks.bullet
            };
            while let Some(&line) = src.get(at)
                && (item.is_match(line) || (!trim(line).is_empty() && line.starts_with(space)))
            {
                sum += chars(line);
                at += 1;
            }
        } else if line.contains('|')
            && src.get(at + 1).is_some_and(|rule| {
                rule.contains('|') && rule.contains('-') && blocks.table_rule.is_match(rule)
            })
        {
            sum += chars(line) + chars(src[at + 1]);
            at += 2;
            while let Some(&row) = src.get(at)
                && row.contains('|')
            {
                sum += chars(row);
                at += 1;
            }
        } else {
            sum += chars(line);
            at += 1;
        }
    }
    sum
}

/// The text after the marks of a line that closes the fence: the app reads it as the next line.
fn closes<'a>(mark: &str, line: &'a str) -> Option<&'a str> {
    let text = line.trim_start_matches(' ');
    let after = text.trim_start_matches(&mark[..1]);
    let after_space = after.trim_start_matches(space);
    (line.len() - text.len() <= 3
        && text.len() - after.len() >= mark.len()
        && !after_space.contains(['\u{2028}', '\u{2029}']))
    .then(|| trim(after_space))
}

enum Kind {
    Fold,
    /// Its lines are markdown of their own, so a fold inside it is closed too.
    Callout,
    /// The app shows the lines as they are, or as a block it could not read.
    Text,
}

fn kind(info: &str, body: &[&str]) -> Kind {
    let mut words = info.split(space).filter(|word| !word.is_empty());
    let (name, first) = (words.next(), words.next());
    match name {
        Some("lina:fold") if first.is_some() => Kind::Fold,
        Some("lina:callout") => {
            let known = first.is_some_and(names_callout);
            let unknown = first
                .is_some_and(|word| !known && word.bytes().all(|byte| byte.is_ascii_lowercase()));
            let title = if known { words.next() } else { first };
            let empty = title.is_none() && body.iter().all(|line| trim(line).is_empty());
            if unknown || empty {
                Kind::Text
            } else {
                Kind::Callout
            }
        }
        _ => Kind::Text,
    }
}

/// The characters of the title the app draws from a fence line: the words after the block's name, and after the kind
/// of a callout when it names one.
fn title(info: &str, callout: bool) -> usize {
    let mut words = info
        .split(space)
        .filter(|word| !word.is_empty())
        .skip(1)
        .peekable();
    if callout {
        words.next_if(|word| names_callout(word));
    }
    words.collect::<Vec<_>>().join(" ").chars().count()
}

fn names_callout(word: &str) -> bool {
    ["note", "decision", "warning"].contains(&word.to_lowercase().as_str())
}

/// White space as JavaScript has it.
fn space(c: char) -> bool {
    c == '\u{FEFF}' || (c.is_whitespace() && c != '\u{85}')
}

fn trim(text: &str) -> &str {
    text.trim_matches(space)
}

#[cfg(test)]
mod tests {
    use serde_json::Value;

    use super::visible;

    #[test]
    fn a_fold_hides_its_text_and_every_other_block_shows_it() {
        let cases: Vec<Value> = serde_json::from_str(include_str!(
            "../../../../../toolbox/skills/report-document/scripts/length-cases.json"
        ))
        .unwrap();
        for case in cases {
            let body = case["body"].as_str().unwrap();
            assert_eq!(visible(body) as u64, case["visible"], "{}", case["name"]);
        }
    }
}
