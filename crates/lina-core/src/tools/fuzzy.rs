//! Fuzzy find-and-replace for model-written edits: an ordered chain of ever looser strategies lets whitespace,
//! indentation, escaping and Unicode drift in the arguments still land on the region the model meant.
//!
//! Ported from tools/fuzzy_match.py. Positions are char indices, as in the Python, so a span never splits a character.

use std::collections::{HashMap, HashSet};

/// A `[start, end)` span of char indices in the original content.
type Span = (usize, usize);

type Strategy = fn(&str, &str) -> Vec<Span>;

const IDENTICAL_STRINGS_ERROR: &str = "No edit was applied because old_string and new_string are identical. \
Provide the existing text to replace in old_string and the changed replacement text in new_string.";

/// Precise strategies first, similarity-based last.
const STRATEGIES: &[(&str, Strategy)] = &[
    ("exact", strategy_exact),
    ("line_trimmed", strategy_line_trimmed),
    ("whitespace_normalized", strategy_whitespace_normalized),
    ("indentation_flexible", strategy_indentation_flexible),
    ("escape_normalized", strategy_escape_normalized),
    ("trimmed_boundary", strategy_trimmed_boundary),
    ("unicode_normalized", strategy_unicode_normalized),
    ("block_anchor", strategy_block_anchor),
    ("context_aware", strategy_context_aware),
];

/// Matches from these only approximately resemble old_string: fine for one unique replacement, never safe under
/// replace_all.
const SIMILARITY_STRATEGIES: &[&str] = &["block_anchor", "context_aware"];

/// An edit that landed: the new content, how many places changed and the strategy that found them.
pub struct Replaced {
    pub content: String,
    pub count: usize,
    pub strategy: &'static str,
}

/// Replaces `old` with `new` in `content` through the strategy chain.
/// Err is the message the model reads (with the closest-lines hint when nothing matched).
pub fn find_and_replace(
    content: &str,
    old: &str,
    new: &str,
    replace_all: bool,
) -> Result<Replaced, String> {
    if old.is_empty() {
        // A terse "cannot be empty" leaves the model re-sending the identical call until the loop detector kills the run.
        return Err(
            "old_string is empty — nothing to match. Set old_string to the exact \
existing text the replacement should replace (read the file first if \
unsure). To create a new file or fully rewrite one, use write_file \
instead. Do not re-send this call unchanged."
                .to_owned(),
        );
    }
    if old.trim().is_empty() {
        // Whitespace-only anchors match trivially and mass-replace or ambiguity-error; never meaningful.
        return Err(
            "old_string is only whitespace — provide non-blank text to match. Set it \
to the exact existing text the replacement should replace (read the file \
first if unsure). Do not re-send this call unchanged."
                .to_owned(),
        );
    }
    let (old, new) = correct_escape_drift(old, new, content)?;
    if old == new {
        return Err(IDENTICAL_STRINGS_ERROR.to_owned());
    }

    for &(name, strategy) in STRATEGIES {
        let matches = strategy(content, &old);
        if matches.is_empty() {
            continue;
        }
        if matches.len() > 1 && !replace_all {
            return Err(format!(
                "Found {} matches for old_string. Provide more context to make it unique, or use replace_all=True. \
Matches:\n{}",
                matches.len(),
                format_match_locations(content, &matches)
            ));
        }
        if replace_all && matches.len() > 1 && SIMILARITY_STRATEGIES.contains(&name) {
            return Err(format!(
                "Found {} approximate matches via the '{name}' strategy; replace_all only applies to exact \
matches. Provide the precise text (whitespace included) so an exact/line-trimmed match can be made.",
                matches.len()
            ));
        }
        let chars: Vec<char> = content.chars().collect();
        // Non-exact matches came through some normalization, so new may carry serialization drift the file doesn't have.
        if name != "exact"
            && let Some(error) = detect_escape_drift(&chars, &matches, &old, &new)
        {
            return Err(error);
        }
        let effective_new = maybe_unescape_new_string(&new, &chars, &matches);
        let content = apply_replacements(
            &chars,
            &matches,
            &effective_new,
            (name != "exact").then_some(old.as_str()),
            (name == "unicode_normalized").then(|| unicode_edit_plan(&old, &effective_new)),
        );
        return Ok(Replaced {
            content,
            count: matches.len(),
            strategy: name,
        });
    }

    Err(format!(
        "Could not find a match for old_string in the file{}",
        no_match_hint(&old, content)
    ))
}

// ── Text helpers ─────────────────────────────────────────────────────────

fn slice(chars: &[char], start: usize, end: usize) -> String {
    let start = start.min(chars.len());
    chars[start..end.clamp(start, chars.len())].iter().collect()
}

/// Typographic variants and their ASCII stand-ins. The space-separator family is included, or such files fall to the
/// similarity fallback.
fn unicode_repl(c: char) -> Option<&'static str> {
    Some(match c {
        '\u{201c}' | '\u{201d}' => "\"",
        '\u{2018}' | '\u{2019}' => "'",
        '\u{2014}' => "--",
        '\u{2013}' | '\u{2212}' => "-",
        '\u{2026}' => "...",
        '\u{00a0}' | '\u{2000}'..='\u{200a}' | '\u{202f}' | '\u{205f}' | '\u{3000}' => " ",
        _ => return None,
    })
}

fn unicode_normalize(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        match unicode_repl(c) {
            Some(repl) => out.push_str(repl),
            None => out.push(c),
        }
    }
    out
}

fn is_blank_char(c: char) -> bool {
    c == ' ' || c == '\t'
}

fn leading_whitespace(line: &str) -> &str {
    &line[..line.len() - line.trim_start_matches(is_blank_char).len()]
}

fn ratio(a: &str, b: &str) -> f64 {
    let (a, b): (Vec<char>, Vec<char>) = (a.chars().collect(), b.chars().collect());
    SequenceMatcher::new(&a, &b).ratio()
}

// ── difflib.SequenceMatcher ──────────────────────────────────────────────
// Similarity thresholds were tuned against Python's matcher, so its algorithm (not an LCS) is ported, autojunk included.

#[derive(PartialEq)]
enum Tag {
    Equal,
    Replace,
    Delete,
    Insert,
}

struct Opcode {
    tag: Tag,
    i1: usize,
    i2: usize,
    j1: usize,
    j2: usize,
}

struct SequenceMatcher<'a> {
    a: &'a [char],
    b: &'a [char],
    b2j: HashMap<char, Vec<usize>>,
}

impl<'a> SequenceMatcher<'a> {
    fn new(a: &'a [char], b: &'a [char]) -> Self {
        let mut b2j: HashMap<char, Vec<usize>> = HashMap::new();
        for (j, &c) in b.iter().enumerate() {
            b2j.entry(c).or_default().push(j);
        }
        // Autojunk: in a long b, elements that occur in more than 1% of it are too popular to anchor a match.
        if b.len() >= 200 {
            let popular = b.len() / 100 + 1;
            b2j.retain(|_, indices| indices.len() <= popular);
        }
        Self { a, b, b2j }
    }

    fn longest_match(
        &self,
        alo: usize,
        ahi: usize,
        blo: usize,
        bhi: usize,
    ) -> (usize, usize, usize) {
        let (mut besti, mut bestj, mut bestsize) = (alo, blo, 0);
        let mut j2len: HashMap<usize, usize> = HashMap::new();
        for i in alo..ahi {
            let mut newj2len = HashMap::new();
            for &j in self.b2j.get(&self.a[i]).into_iter().flatten() {
                if j < blo {
                    continue;
                }
                if j >= bhi {
                    break;
                }
                let k = j
                    .checked_sub(1)
                    .and_then(|prev| j2len.get(&prev))
                    .copied()
                    .unwrap_or(0)
                    + 1;
                newj2len.insert(j, k);
                if k > bestsize {
                    (besti, bestj, bestsize) = (i + 1 - k, j + 1 - k, k);
                }
            }
            j2len = newj2len;
        }
        // Extend over the popular elements autojunk left out of b2j.
        while besti > alo && bestj > blo && self.a[besti - 1] == self.b[bestj - 1] {
            (besti, bestj, bestsize) = (besti - 1, bestj - 1, bestsize + 1);
        }
        while besti + bestsize < ahi
            && bestj + bestsize < bhi
            && self.a[besti + bestsize] == self.b[bestj + bestsize]
        {
            bestsize += 1;
        }
        (besti, bestj, bestsize)
    }

    /// `(i, j, size)` blocks in order, adjacent ones merged, ending with the `(len(a), len(b), 0)` sentinel.
    fn matching_blocks(&self) -> Vec<(usize, usize, usize)> {
        let mut queue = vec![(0, self.a.len(), 0, self.b.len())];
        let mut blocks = Vec::new();
        while let Some((alo, ahi, blo, bhi)) = queue.pop() {
            let (i, j, k) = self.longest_match(alo, ahi, blo, bhi);
            if k == 0 {
                continue;
            }
            blocks.push((i, j, k));
            if alo < i && blo < j {
                queue.push((alo, i, blo, j));
            }
            if i + k < ahi && j + k < bhi {
                queue.push((i + k, ahi, j + k, bhi));
            }
        }
        blocks.sort_unstable();
        let mut merged: Vec<(usize, usize, usize)> = Vec::new();
        for (i, j, k) in blocks {
            match merged.last_mut() {
                Some((i1, j1, k1)) if *i1 + *k1 == i && *j1 + *k1 == j => *k1 += k,
                _ => merged.push((i, j, k)),
            }
        }
        merged.push((self.a.len(), self.b.len(), 0));
        merged
    }

    fn ratio(&self) -> f64 {
        let total = self.a.len() + self.b.len();
        if total == 0 {
            return 1.0;
        }
        let matches: usize = self.matching_blocks().iter().map(|block| block.2).sum();
        2.0 * matches as f64 / total as f64
    }

    fn opcodes(&self) -> Vec<Opcode> {
        let (mut i, mut j) = (0, 0);
        let mut ops = Vec::new();
        for (ai, bj, size) in self.matching_blocks() {
            let tag = match (i < ai, j < bj) {
                (true, true) => Some(Tag::Replace),
                (true, false) => Some(Tag::Delete),
                (false, true) => Some(Tag::Insert),
                (false, false) => None,
            };
            if let Some(tag) = tag {
                ops.push(Opcode {
                    tag,
                    i1: i,
                    i2: ai,
                    j1: j,
                    j2: bj,
                });
            }
            (i, j) = (ai + size, bj + size);
            if size > 0 {
                ops.push(Opcode {
                    tag: Tag::Equal,
                    i1: ai,
                    i2: i,
                    j1: bj,
                    j2: j,
                });
            }
        }
        ops
    }
}

// ── Position helpers ─────────────────────────────────────────────────────

/// The lines of a text and where each starts, in chars.
struct Lines<'a> {
    lines: Vec<&'a str>,
    starts: Vec<usize>,
}

impl<'a> Lines<'a> {
    fn new(text: &'a str) -> Self {
        let lines: Vec<&str> = text.split('\n').collect();
        let mut starts = Vec::with_capacity(lines.len() + 1);
        let mut at = 0;
        for line in &lines {
            starts.push(at);
            at += line.chars().count() + 1;
        }
        starts.push(at);
        Self { lines, starts }
    }

    /// The char span covering `lines[start..end]`.
    fn span(&self, start: usize, end: usize) -> Span {
        (self.starts[start], self.starts[end] - 1)
    }
}

/// Spans of every `n`-line window starting at `i` for which `accept(i)`.
fn window_spans(lines: &Lines, n: usize, accept: impl Fn(usize) -> bool) -> Vec<Span> {
    (0..(lines.lines.len() + 1).saturating_sub(n))
        .filter(|&i| accept(i))
        .map(|i| lines.span(i, i + n))
        .collect()
}

/// Matches `pattern` against `content` after `transform` is applied to each block of lines.
fn match_transformed_lines(
    content: &str,
    pattern: &str,
    transform: fn(&[&str]) -> Vec<String>,
) -> Vec<Span> {
    let lines = Lines::new(content);
    let pattern_lines: Vec<&str> = pattern.split('\n').collect();
    let pattern_norm = transform(&pattern_lines);
    let n = pattern_norm.len();
    window_spans(&lines, n, |i| {
        transform(&lines.lines[i..i + n]) == pattern_norm
    })
}

fn trim_each(lines: &[&str]) -> Vec<String> {
    lines.iter().map(|line| line.trim().to_owned()).collect()
}

fn trim_start_each(lines: &[&str]) -> Vec<String> {
    lines
        .iter()
        .map(|line| line.trim_start().to_owned())
        .collect()
}

/// Strips whitespace on the first and last lines only.
fn strip_boundary(lines: &[&str]) -> Vec<String> {
    let mut out: Vec<String> = lines.iter().map(|line| (*line).to_owned()).collect();
    out[0] = out[0].trim().to_owned();
    if out.len() > 1 {
        let last = out.len() - 1;
        out[last] = out[last].trim().to_owned();
    }
    out
}

/// For each char of `original` its index in `unicode_normalize(original)` (replacements can expand one char into
/// several), with a sentinel one past the last char.
fn build_orig_to_norm_map(original: &[char]) -> Vec<usize> {
    let mut map = Vec::with_capacity(original.len() + 1);
    let mut norm_pos = 0;
    for &c in original {
        map.push(norm_pos);
        norm_pos += unicode_repl(c).map_or(1, |repl| repl.len());
    }
    map.push(norm_pos);
    map
}

/// Walks from `orig_start` until the mapped position reaches `norm_end`.
fn norm_end_to_orig(orig_to_norm: &[usize], orig_start: usize, norm_end: usize) -> usize {
    let orig_len = orig_to_norm.len() - 1;
    let mut orig_end = orig_start;
    while orig_end < orig_len && orig_to_norm[orig_end] < norm_end {
        orig_end += 1;
    }
    orig_end
}

/// Converts spans in the normalized string to spans in the original.
fn map_positions_norm_to_orig(orig_to_norm: &[usize], norm_matches: &[Span]) -> Vec<Span> {
    let mut norm_to_orig_start: HashMap<usize, usize> = HashMap::new();
    for (orig_pos, &norm_pos) in orig_to_norm[..orig_to_norm.len() - 1].iter().enumerate() {
        norm_to_orig_start.entry(norm_pos).or_insert(orig_pos);
    }
    norm_matches
        .iter()
        .filter_map(|&(norm_start, norm_end)| {
            let orig_start = *norm_to_orig_start.get(&norm_start)?;
            Some((
                orig_start,
                norm_end_to_orig(orig_to_norm, orig_start, norm_end),
            ))
        })
        .collect()
}

/// Collapses each run of spaces and tabs to one space.
fn collapse_blanks(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut in_run = false;
    for c in text.chars() {
        if is_blank_char(c) {
            if !in_run {
                out.push(' ');
            }
            in_run = true;
        } else {
            out.push(c);
            in_run = false;
        }
    }
    out
}

/// Best-effort span mapping for the `[ \t]+` -> `' '` collapse.
fn map_normalized_positions(
    original: &[char],
    normalized: &[char],
    normalized_matches: &[Span],
) -> Vec<Span> {
    let mut orig_to_norm: Vec<usize> = Vec::with_capacity(original.len());
    let (mut orig_idx, mut norm_idx) = (0, 0);
    while orig_idx < original.len() && norm_idx < normalized.len() {
        if original[orig_idx] == normalized[norm_idx] {
            orig_to_norm.push(norm_idx);
            orig_idx += 1;
            norm_idx += 1;
        } else if is_blank_char(original[orig_idx]) && normalized[norm_idx] == ' ' {
            // A collapsed run: advance norm_idx only once the run is consumed.
            orig_to_norm.push(norm_idx);
            orig_idx += 1;
            if orig_idx < original.len() && !is_blank_char(original[orig_idx]) {
                norm_idx += 1;
            }
        } else {
            // Extra whitespace in the original, or a mismatch normalization never produces: pin to norm_idx.
            orig_to_norm.push(norm_idx);
            orig_idx += 1;
        }
    }
    orig_to_norm.resize(original.len(), normalized.len());

    let mut norm_to_orig_start: HashMap<usize, usize> = HashMap::new();
    let mut norm_to_orig_end: HashMap<usize, usize> = HashMap::new();
    for (orig_pos, &norm_pos) in orig_to_norm.iter().enumerate() {
        norm_to_orig_start.entry(norm_pos).or_insert(orig_pos);
        norm_to_orig_end.insert(norm_pos, orig_pos);
    }

    normalized_matches
        .iter()
        .map(|&(norm_start, norm_end)| {
            let orig_start = norm_to_orig_start
                .get(&norm_start)
                .copied()
                .unwrap_or_else(|| {
                    orig_to_norm
                        .iter()
                        .position(|&n| n >= norm_start)
                        .unwrap_or(original.len())
                });
            let mut orig_end = norm_to_orig_end
                .get(&(norm_end - 1))
                .map_or(orig_start + (norm_end - norm_start), |pos| pos + 1);
            // Absorb trailing collapsed whitespace only when the normalized match itself ended in a space; otherwise
            // the first whitespace after the match is a word boundary that must survive.
            if norm_end < normalized.len() && normalized[norm_end - 1] == ' ' {
                while orig_end < original.len() && is_blank_char(original[orig_end]) {
                    orig_end += 1;
                }
            }
            (orig_start, orig_end.min(original.len()))
        })
        .collect()
}

// ── Strategies ───────────────────────────────────────────────────────────
// Each takes `(content, pattern)` and returns spans in the ORIGINAL content.

/// Exact, non-overlapping occurrences: overlapping spans would corrupt the file under replace_all.
fn strategy_exact(content: &str, pattern: &str) -> Vec<Span> {
    let pattern_len = pattern.chars().count();
    let (mut spans, mut chars_before, mut last_byte) = (Vec::new(), 0, 0);
    for (byte, _) in content.match_indices(pattern) {
        chars_before += content[last_byte..byte].chars().count();
        spans.push((chars_before, chars_before + pattern_len));
        chars_before += pattern_len;
        last_byte = byte + pattern.len();
    }
    spans
}

fn strategy_line_trimmed(content: &str, pattern: &str) -> Vec<Span> {
    match_transformed_lines(content, pattern, trim_each)
}

fn strategy_whitespace_normalized(content: &str, pattern: &str) -> Vec<Span> {
    let content_normalized = collapse_blanks(content);
    let matches = strategy_exact(&content_normalized, &collapse_blanks(pattern));
    if matches.is_empty() {
        return matches;
    }
    let original: Vec<char> = content.chars().collect();
    let normalized: Vec<char> = content_normalized.chars().collect();
    map_normalized_positions(&original, &normalized, &matches)
}

fn strategy_indentation_flexible(content: &str, pattern: &str) -> Vec<Span> {
    match_transformed_lines(content, pattern, trim_start_each)
}

/// Treats literal `\n`, `\t` and `\r` in the pattern as control characters.
fn strategy_escape_normalized(content: &str, pattern: &str) -> Vec<Span> {
    let unescaped = pattern
        .replace("\\n", "\n")
        .replace("\\t", "\t")
        .replace("\\r", "\r");
    if unescaped == pattern {
        return Vec::new();
    }
    strategy_exact(content, &unescaped)
}

fn strategy_trimmed_boundary(content: &str, pattern: &str) -> Vec<Span> {
    match_transformed_lines(content, pattern, strip_boundary)
}

/// Exact or line-trimmed match after Unicode -> ASCII normalization of both sides.
fn strategy_unicode_normalized(content: &str, pattern: &str) -> Vec<Span> {
    let norm_pattern = unicode_normalize(pattern);
    let norm_content = unicode_normalize(content);
    if norm_content == content && norm_pattern == pattern {
        return Vec::new();
    }
    let mut matches = strategy_exact(&norm_content, &norm_pattern);
    if matches.is_empty() {
        matches = strategy_line_trimmed(&norm_content, &norm_pattern);
    }
    if matches.is_empty() {
        return matches;
    }
    let original: Vec<char> = content.chars().collect();
    map_positions_norm_to_orig(&build_orig_to_norm_map(&original), &matches)
}

/// Anchors on the first and last lines and similarity-scores the middle.
fn strategy_block_anchor(content: &str, pattern: &str) -> Vec<Span> {
    let norm_pattern = unicode_normalize(pattern);
    let pattern_lines: Vec<&str> = norm_pattern.split('\n').collect();
    let n = pattern_lines.len();
    if n < 2 {
        return Vec::new();
    }
    let first_line = pattern_lines[0].trim();
    let last_line = pattern_lines[n - 1].trim();

    // Match on normalized lines but take offsets from the original ones, so multi-char expansions (em-dash -> '--')
    // don't shift positions.
    let norm_content = unicode_normalize(content);
    let norm_lines: Vec<&str> = norm_content.split('\n').collect();
    let potential: HashSet<usize> = (0..(norm_lines.len() + 1).saturating_sub(n))
        .filter(|&i| {
            norm_lines[i].trim() == first_line && norm_lines[i + n - 1].trim() == last_line
        })
        .collect();
    // Looser thresholds matched unrelated blocks; these are the safe floor.
    let threshold = if potential.len() == 1 { 0.50 } else { 0.70 };
    let pattern_middle = pattern_lines[1..n - 1].join("\n");

    window_spans(&Lines::new(content), n, |i| {
        if !potential.contains(&i) {
            return false;
        }
        if n <= 2 {
            return true;
        }
        let content_middle = norm_lines[i + 1..i + n - 1].join("\n");
        ratio(&content_middle, &pattern_middle) >= threshold
    })
}

/// Last resort: anchored per-line similarity, every non-blank line >= 0.80. The anchor pre-filter bounds the scan;
/// the all-lines rule stops coincidental matches.
fn strategy_context_aware(content: &str, pattern: &str) -> Vec<Span> {
    let pattern_lines: Vec<&str> = pattern.split('\n').collect();
    let lines = Lines::new(content);
    let n = pattern_lines.len();
    if n > lines.lines.len() {
        return Vec::new();
    }
    let first_pat = pattern_lines[0].trim();
    let last_pat = pattern_lines[n - 1].trim();
    let sim = |a: &str, b: &str| if a == b { 1.0 } else { ratio(a, b) };

    window_spans(&lines, n, |i| {
        let block = &lines.lines[i..i + n];
        if sim(first_pat, block[0].trim()) < 0.80 || sim(last_pat, block[n - 1].trim()) < 0.80 {
            return false;
        }
        pattern_lines
            .iter()
            .zip(block)
            .all(|(p, c)| p.trim().is_empty() || sim(p.trim(), c.trim()) >= 0.80)
    })
}

// ── Escape-drift correction ──────────────────────────────────────────────
// Corrections require the corrected old to appear verbatim in the file. That evidence cannot establish the intended
// escaping of newly added code, so backslash correction halves only old and requires a backslash-free new.

/// Applies the quote or backslash correction the file's content verifies, if any. Err when a verified correction
/// would leave intentional backslashes in new indistinguishable from drift.
fn correct_escape_drift(old: &str, new: &str, content: &str) -> Result<(String, String), String> {
    if let Some(corrected) = correct_quote_escaping(old, new, content)? {
        return Ok(corrected);
    }
    if let Some(corrected) = correct_backslash_doubling(old, new, content)? {
        return Ok(corrected);
    }
    Ok((old.to_owned(), new.to_owned()))
}

/// Replaces every maximal run of backslashes with half its length.
fn halve_backslash_runs(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for (is_run, group) in group_backslashes(s) {
        if is_run {
            out.extend(std::iter::repeat_n('\\', group.chars().count() / 2));
        } else {
            out.push_str(&group);
        }
    }
    out
}

/// `s` split into maximal backslash runs (true) and the text between them (false).
fn group_backslashes(s: &str) -> Vec<(bool, String)> {
    let mut groups: Vec<(bool, String)> = Vec::new();
    for c in s.chars() {
        let is_run = c == '\\';
        match groups.last_mut() {
            Some((kind, text)) if *kind == is_run => text.push(c),
            _ => groups.push((is_run, c.to_string())),
        }
    }
    groups
}

/// Lengths of the maximal backslash runs in `s`, in order.
fn backslash_runs(s: &str) -> Vec<usize> {
    group_backslashes(s)
        .into_iter()
        .filter(|(is_run, _)| *is_run)
        .map(|(_, run)| run.chars().count())
        .collect()
}

/// Halves a verified doubled anchor, only when the replacement has no backslashes: replacement backslashes are
/// ambiguous whatever their run length.
fn correct_backslash_doubling(
    old: &str,
    new: &str,
    content: &str,
) -> Result<Option<(String, String)>, String> {
    if !old.contains('\\')
        || content.contains(old)
        || backslash_runs(old).iter().any(|run| run % 2 != 0)
    {
        return Ok(None);
    }
    let halved = halve_backslash_runs(old);
    if !content.contains(&halved) {
        return Ok(None);
    }
    if new.contains('\\') {
        return Err(
            "Escape-drift detected: halving old_string's backslashes matches the file, \
but correcting new_string could remove intentional backslashes. \
Re-read the file and resend old_string/new_string with their intended escaping."
                .to_owned(),
        );
    }
    Ok(Some((halved, new.to_owned())))
}

fn strip_spurious_quote_escapes(s: &str) -> String {
    s.replace("\\'", "'").replace("\\\"", "\"")
}

/// True when every escaped quote in `strings` is attributable to the wire artifact. The artifact escapes quotes
/// mechanically, so a quote kind it touched is escaped at EVERY occurrence across the call, by exactly one backslash.
/// A backslash the model meant went through the same extra escape and arrives as two or more, never one.
fn quote_escapes_all_spurious(strings: &[&str]) -> bool {
    ['\'', '"'].into_iter().all(|quote| {
        if !strings.iter().any(|s| s.contains(&format!("\\{quote}"))) {
            return true;
        }
        strings.iter().all(|s| {
            let chars: Vec<char> = s.chars().collect();
            (0..chars.len()).filter(|&i| chars[i] == quote).all(|i| {
                let run = chars[..i].iter().rev().take_while(|&&c| c == '\\').count();
                run == 1
            })
        })
    })
}

/// Corrects a spurious backslash-before-quote wire artifact when the stripped old appears verbatim in the file.
/// Err when new escapes a quote kind that old gives no evidence for.
fn correct_quote_escaping(
    old: &str,
    new: &str,
    content: &str,
) -> Result<Option<(String, String)>, String> {
    let has_suspect = (old.contains("\\'") && new.contains("\\'"))
        || (old.contains("\\\"") && new.contains("\\\""));
    if !has_suspect || content.contains(old) || !quote_escapes_all_spurious(&[old, new]) {
        return Ok(None);
    }
    let stripped_old = strip_spurious_quote_escapes(old);
    if !content.contains(&stripped_old) {
        return Ok(None);
    }
    // Only old is checked against the file, so only the quote kinds it escapes are proven drift.
    let unproven: Vec<String> = ['\'', '"']
        .into_iter()
        .map(|quote| format!("\\{quote}"))
        .filter(|escaped| new.contains(escaped.as_str()) && !old.contains(escaped.as_str()))
        .collect();
    if !unproven.is_empty() {
        return Err(format!(
            "Escape-drift detected: removing the spurious quote escapes in old_string matches the file, \
but new_string also contains {}, which old_string gives no evidence for. \
Re-read the file and resend old_string/new_string with their intended escaping.",
            unproven.join(" and ")
        ));
    }
    Ok(Some((stripped_old, strip_spurious_quote_escapes(new))))
}

// ── Escape-drift guards ──────────────────────────────────────────────────

fn matched_regions(chars: &[char], matches: &[Span]) -> String {
    matches
        .iter()
        .map(|&(start, end)| slice(chars, start, end))
        .collect()
}

/// Error when a literal two-character `\n` in the arguments stands in for a real line break in the file (arguments
/// escaped one extra time).
///
/// Fires when a matched region holds a real newline and old has MORE literal `\n` than that region: old is copied
/// from the file, so a genuine edit has equal counts even when the code legitimately contains `"\n"`. Regions are
/// compared one by one because joining them would multiply the file-side count under replace_all. new must carry a
/// literal `\n` too, since that is what gets written in place of a line break.
fn detect_newline_literal_drift(
    chars: &[char],
    matches: &[Span],
    old: &str,
    new: &str,
) -> Option<String> {
    if !new.contains("\\n") {
        return None;
    }
    let old_literals = old.matches("\\n").count();
    let drifted = matches.iter().any(|&(start, end)| {
        let region = slice(chars, start, end);
        region.contains('\n') && old_literals > region.matches("\\n").count()
    });
    drifted.then(|| {
        "Escape-drift detected: old_string contains more literal \
'\\\\n' sequences than the matched region of the file, which \
has real line breaks there instead. This is almost always a \
tool-call serialization artifact where a line break got escaped \
one extra time; new_string would write it as backslash + n. \
Re-read the file with read_file and pass old_string/new_string \
with actual line breaks, keeping only the '\\\\n' sequences \
that appear literally in the file."
            .to_owned()
    })
}

/// Error when new carries tool-call escape artifacts: `\'` or `\"` in both strings but not the matched region,
/// doubled backslash runs, or a literal `\n` standing in for a real line break.
fn detect_escape_drift(chars: &[char], matches: &[Span], old: &str, new: &str) -> Option<String> {
    let has_quote_suspects = new.contains("\\'") || new.contains("\\\"");
    if !has_quote_suspects && !old.contains('\\') {
        return None;
    }
    let regions = matched_regions(chars, matches);
    if has_quote_suspects {
        // The suspect, its Python-style repr as the model saw it, and the plain quote's repr.
        for (suspect, shown, plain) in [("\\'", "\"\\\\'\"", "\"'\""), ("\\\"", "'\\\\\"'", "'\"'")]
        {
            if new.contains(suspect) && old.contains(suspect) && !regions.contains(suspect) {
                return Some(format!(
                    "Escape-drift detected: old_string and new_string contain \
the literal sequence {shown} but the matched region of \
the file does not. This is almost always a tool-call \
serialization artifact where an apostrophe or quote got \
prefixed with a spurious backslash. Re-read the file with \
read_file and pass old_string/new_string without \
backslash-escaping {plain} characters."
                ));
            }
        }
    }
    detect_newline_literal_drift(chars, matches, old, new)
        .or_else(|| detect_backslash_doubling(&regions, old, new))
}

/// Detects an old whose every backslash run is exactly 2x the file's (arguments escaped one extra time). Requires the
/// same run count, a non-trivial signal (a run >= 2 or 2+ runs), and a new not already matching the file's counts.
fn detect_backslash_doubling(regions: &str, old: &str, new: &str) -> Option<String> {
    let old_runs = backslash_runs(old);
    let file_runs = backslash_runs(regions);
    if old_runs.is_empty()
        || file_runs.is_empty()
        || old_runs.len() != file_runs.len()
        || old_runs == file_runs
        || old_runs.iter().zip(&file_runs).any(|(o, f)| *o != f * 2)
        || !(file_runs.iter().any(|f| *f >= 2) || file_runs.len() >= 2)
        || backslash_runs(new) == file_runs
    {
        return None;
    }
    Some(
        "Escape-drift detected: every backslash run in old_string is exactly \
twice as long as in the matched region of the file (e.g. the file \
has `\\\\` where old_string has `\\\\\\\\`). The tool-call arguments \
were JSON-escaped one extra time; applying new_string verbatim would \
double every backslash in the file. Re-read the file with read_file \
and resend old_string/new_string with the backslash counts exactly \
as they appear in the file."
            .to_owned(),
    )
}

/// Converts literal `\t` and `\r` in new to control chars, per sequence, only when the matched region already holds
/// the real control char (so `sep = "\t"` files are left alone). `\n` is excluded: rewriting it would mangle source
/// escape literals.
fn maybe_unescape_new_string(new: &str, chars: &[char], matches: &[Span]) -> String {
    if !new.contains("\\t") && !new.contains("\\r") {
        return new.to_owned();
    }
    let regions = matched_regions(chars, matches);
    let mut new = new.to_owned();
    for (literal, control) in [("\\t", '\t'), ("\\r", '\r')] {
        if new.contains(literal) && regions.contains(control) {
            new = new.replace(literal, &control.to_string());
        }
    }
    new
}

// ── Replacement shaping ──────────────────────────────────────────────────

fn first_meaningful_line(text: &str) -> Option<&str> {
    text.split('\n').find(|line| !line.trim().is_empty())
}

/// Whether text outside the match precedes its first non-blank line. Leading newlines and blank lines do not make an
/// anchor partial-line: the first code line can still be captured in full and need indentation adjustment.
fn match_starts_mid_line(chars: &[char], start: usize, end: usize) -> bool {
    let mut first_line_start = start;
    for line in slice(chars, start, end).split('\n') {
        if !line.trim().is_empty() {
            let upto = first_line_start.min(chars.len());
            let line_start = chars[..upto]
                .iter()
                .rposition(|&c| c == '\n')
                .map_or(0, |at| at + 1);
            return chars[line_start..upto]
                .iter()
                .any(|c| !matches!(c, ' ' | '\t' | '\r'));
        }
        first_line_start += line.chars().count() + 1;
    }
    false
}

/// Re-anchors new's indentation onto the file's actual base indent after a non-exact match: swaps the model's base
/// prefix (first non-blank old line) for the file's, keeping relative nesting; shallower lines anchor to the file base.
///
/// The supplied indentation is kept when non-whitespace text precedes the match's first non-blank line: a partial-line
/// expression has no reliable base indent.
fn reindent_replacement(file_region: &str, old: &str, new: &str, mid_line: bool) -> String {
    if new.is_empty() || mid_line {
        return new.to_owned();
    }
    let (Some(old_first), Some(file_first)) = (
        first_meaningful_line(old),
        first_meaningful_line(file_region),
    ) else {
        return new.to_owned();
    };
    let old_indent = leading_whitespace(old_first);
    let file_indent = leading_whitespace(file_first);
    if old_indent == file_indent {
        return new.to_owned();
    }
    new.split('\n')
        .map(|line| {
            if line.trim().is_empty() {
                line.to_owned()
            } else if let Some(rest) = leading_whitespace(line).strip_prefix(old_indent) {
                format!(
                    "{file_indent}{rest}{}",
                    &line[leading_whitespace(line).len()..]
                )
            } else {
                format!("{file_indent}{}", line.trim_start_matches(is_blank_char))
            }
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// The normalized old and its old -> new opcodes: independent of the file region, so a replace_all computes it once.
struct UnicodePlan {
    norm_old: String,
    new: Vec<char>,
    opcodes: Vec<Opcode>,
}

fn unicode_edit_plan(old: &str, new: &str) -> UnicodePlan {
    let norm_old = unicode_normalize(old);
    let old_chars: Vec<char> = norm_old.chars().collect();
    let new: Vec<char> = new.chars().collect();
    let opcodes = SequenceMatcher::new(&old_chars, &new).opcodes();
    UnicodePlan {
        norm_old,
        new,
        opcodes,
    }
}

fn append_whole_form_or_replacement(
    out: &mut String,
    region: &[char],
    orig_to_norm: &[usize],
    replacement: &[char],
    op: &Opcode,
) {
    let mut norm_at = op.i1;
    let mut new_at = op.j1;
    while norm_at < op.i2 {
        let orig_idx = orig_to_norm.partition_point(|&pos| pos <= norm_at) - 1;
        let form_start = orig_to_norm[orig_idx];
        let form_end = orig_to_norm[orig_idx + 1];
        if form_start == norm_at && form_end <= op.i2 {
            out.push(region[orig_idx]);
            new_at += form_end - form_start;
            norm_at = form_end;
        } else {
            let overlap_end = form_end.min(op.i2);
            let take = overlap_end - norm_at;
            out.extend(&replacement[new_at..new_at + take]);
            new_at += take;
            norm_at = overlap_end;
        }
    }
}

/// Applies only the old -> new edits onto `region`'s original text, so a unicode_normalized match doesn't flatten the
/// file's em-dashes and smart quotes.
fn preserve_unicode_in_replacement(region: &str, new: String, plan: &UnicodePlan) -> String {
    if plan.norm_old != unicode_normalize(region) {
        return new; // the strategy shouldn't have fired; fall back
    }
    let region: Vec<char> = region.chars().collect();
    let orig_to_norm = build_orig_to_norm_map(&region);
    let mut out = String::new();
    for op in &plan.opcodes {
        match op.tag {
            Tag::Equal => {
                append_whole_form_or_replacement(&mut out, &region, &orig_to_norm, &plan.new, op)
            }
            Tag::Replace | Tag::Insert => out.extend(&plan.new[op.j1..op.j2]),
            Tag::Delete => {}
        }
    }
    out
}

/// Splices `new` over each span, end to start so offsets stay valid. A non-exact match (`old` given) re-indents it per
/// region, and `plan` (unicode_normalized match) keeps each region's typography.
fn apply_replacements(
    chars: &[char],
    matches: &[Span],
    new: &str,
    old: Option<&str>,
    plan: Option<UnicodePlan>,
) -> String {
    let mut result = chars.to_vec();
    let mut ordered = matches.to_vec();
    ordered.sort_by_key(|span| std::cmp::Reverse(span.0));
    for (start, end) in ordered {
        let mut adjusted = new.to_owned();
        if let Some(old) = old {
            let region = slice(chars, start, end);
            if let Some(plan) = &plan {
                // Each occurrence may use different typographic characters though all normalize to the same old.
                adjusted = preserve_unicode_in_replacement(&region, adjusted, plan);
            }
            adjusted = reindent_replacement(
                &region,
                old,
                &adjusted,
                match_starts_mid_line(chars, start, end),
            );
        }
        let start = start.min(result.len());
        let end = end.clamp(start, result.len());
        result.splice(start..end, adjusted.chars());
    }
    result.into_iter().collect()
}

// ── Diagnostics ──────────────────────────────────────────────────────────

/// Up to five match positions as `L<line>: <snippet>` rows.
fn format_match_locations(content: &str, matches: &[Span]) -> String {
    const CAP: usize = 5;
    let chars: Vec<char> = content.chars().collect();
    let mut rows: Vec<String> = matches
        .iter()
        .take(CAP)
        .map(|&(start, _)| {
            let line_no = chars[..start].iter().filter(|&&c| c == '\n').count() + 1;
            let line_start = chars[..start]
                .iter()
                .rposition(|&c| c == '\n')
                .map_or(0, |at| at + 1);
            let line_end = chars[line_start..]
                .iter()
                .position(|&c| c == '\n')
                .map_or(chars.len(), |at| line_start + at);
            let line = slice(&chars, line_start, line_end);
            let snippet = line.trim();
            let snippet = if snippet.chars().count() > 80 {
                format!("{}...", snippet.chars().take(77).collect::<String>())
            } else {
                snippet.to_owned()
            };
            format!("  L{line_no}: {snippet}")
        })
        .collect();
    if matches.len() > CAP {
        rows.push(format!("  ... and {} more", matches.len() - CAP));
    }
    rows.join("\n")
}

/// Renders the leading whitespace run visibly (→ = tab, · = space).
fn visualize_whitespace(line: &str) -> String {
    let stripped = line.trim_start_matches(is_blank_char);
    let prefix = &line[..line.len() - stripped.len()];
    format!("{}{stripped}", prefix.replace('\t', "→").replace(' ', "·"))
}

/// Numbered snippets of the lines most similar to old's anchor line, or "".
fn find_closest_lines(old: &str, content: &str) -> String {
    const CONTEXT_LINES: usize = 2;
    const MAX_RESULTS: usize = 3;
    let old_lines: Vec<&str> = old.lines().collect();
    let content_lines: Vec<&str> = content.lines().collect();
    if old_lines.is_empty() || content_lines.is_empty() {
        return String::new();
    }
    let first = old_lines[0].trim();
    let anchor = if first.is_empty() {
        old_lines
            .iter()
            .map(|line| line.trim())
            .find(|line| !line.is_empty())
            .unwrap_or("")
    } else {
        first
    };
    if anchor.is_empty() {
        return String::new();
    }

    let mut scored: Vec<(f64, usize)> = content_lines
        .iter()
        .enumerate()
        .filter(|(_, line)| !line.trim().is_empty())
        .map(|(i, line)| (ratio(anchor, line.trim()), i))
        .collect();
    scored.sort_by(|a, b| b.0.total_cmp(&a.0));
    let top: Vec<usize> = scored
        .into_iter()
        .filter(|s| s.0 > 0.3)
        .take(MAX_RESULTS)
        .map(|s| s.1)
        .collect();
    let Some(&best) = top.first() else {
        return String::new();
    };

    let mut seen: HashSet<(usize, usize)> = HashSet::new();
    let mut parts = Vec::new();
    for line_idx in top {
        let start = line_idx.saturating_sub(CONTEXT_LINES);
        let end = content_lines
            .len()
            .min(line_idx + old_lines.len() + CONTEXT_LINES);
        if !seen.insert((start, end)) {
            continue;
        }
        let numbered: Vec<String> = (start..end)
            .map(|at| format!("{:4}| {}", at + 1, content_lines[at]))
            .collect();
        parts.push(numbered.join("\n"));
    }
    let mut result = parts.join("\n---\n");

    // A whitespace-shaped miss: the best line equals the anchor once stripped. Show both with visible leading
    // whitespace so the model copies the file's.
    let best_line = content_lines[best];
    if best_line.trim() == anchor && best_line != old_lines[0] {
        result.push_str(&format!(
            "\n\nWhitespace difference detected (→ = tab, · = space):\n  file has: {}\n  you sent: {}\n\
Use the exact whitespace shown in 'file has'.",
            visualize_whitespace(best_line),
            visualize_whitespace(old_lines[0])
        ));
    }
    result
}

/// The "Did you mean" snippet appended to a plain no-match error. Other errors (ambiguous, escape drift, identical)
/// never get one: a hint would mislead.
fn no_match_hint(old: &str, content: &str) -> String {
    let hint = find_closest_lines(old, content);
    if hint.is_empty() {
        hint
    } else {
        format!("\n\nDid you mean one of these sections?\n{hint}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn replace(content: &str, old: &str, new: &str) -> Replaced {
        find_and_replace(content, old, new, false)
            .unwrap_or_else(|error| panic!("unexpected error: {error}"))
    }

    fn replace_all(content: &str, old: &str, new: &str) -> Replaced {
        find_and_replace(content, old, new, true)
            .unwrap_or_else(|error| panic!("unexpected error: {error}"))
    }

    fn refuse(content: &str, old: &str, new: &str, replace_all: bool) -> String {
        match find_and_replace(content, old, new, replace_all) {
            Ok(done) => panic!(
                "expected an error, got {:?} via {}",
                done.content, done.strategy
            ),
            Err(error) => error,
        }
    }

    fn indent_of(text: &str, marker: &str) -> usize {
        let line = text.split('\n').find(|line| line.contains(marker)).unwrap();
        line.len() - line.trim_start().len()
    }

    // exact match

    #[test]
    fn a_single_exact_match_is_replaced() {
        let done = replace("hello world", "hello", "hi");
        assert_eq!(
            (done.content.as_str(), done.count, done.strategy),
            ("hi world", 1, "exact")
        );
    }

    #[test]
    fn a_whitespace_only_old_string_is_refused() {
        let error = refuse("alpha\n   \nbeta\n", "   ", "XXX", false);
        assert!(error.contains("whitespace"), "{error}");
    }

    #[test]
    fn an_empty_old_string_is_refused_with_a_way_forward() {
        let error = refuse("abc", "", "x", false);
        assert!(
            error.contains("read the file") && error.contains("write_file"),
            "{error}"
        );
    }

    #[test]
    fn identical_strings_are_refused() {
        assert_eq!(refuse("abc", "abc", "abc", false), IDENTICAL_STRINGS_ERROR);
    }

    #[test]
    fn a_multiline_exact_match_is_replaced() {
        let done = replace("line1\nline2\nline3", "line1\nline2", "replaced");
        assert_eq!((done.content.as_str(), done.count), ("replaced\nline3", 1));
    }

    // whitespace differences

    #[test]
    fn extra_spaces_still_match() {
        let done = replace("def  foo(  x,  y  ):", "def foo( x, y ):", "def bar(x, y):");
        assert_eq!(done.count, 1);
        assert!(done.content.contains("bar"));
    }

    #[test]
    fn the_boundary_space_after_a_whitespace_normalized_match_survives() {
        let done = replace("foo   bar baz", "foo bar", "XY");
        assert_eq!(
            (done.content.as_str(), done.count, done.strategy),
            ("XY baz", 1, "whitespace_normalized")
        );
    }

    #[test]
    fn the_space_before_the_next_operator_survives_a_code_edit() {
        let done = replace(
            "result = compute(a,  b) + tail",
            "compute(a, b)",
            "compute(a, b, c)",
        );
        assert_eq!(
            (done.content.as_str(), done.count, done.strategy),
            (
                "result = compute(a, b, c) + tail",
                1,
                "whitespace_normalized"
            )
        );
    }

    #[test]
    fn trailing_whitespace_is_consumed_when_the_match_ends_with_a_space() {
        let done = replace("a = foo   + bar", "foo +", "XY");
        assert_eq!(done.count, 1);
        assert!(
            done.content.contains("XY") && done.content.contains("bar"),
            "{}",
            done.content
        );
    }

    #[test]
    fn different_indentation_still_matches() {
        let done = replace(
            "    def foo():\n        pass",
            "def foo():\n    pass",
            "def bar():\n    return 1",
        );
        assert_eq!(done.count, 1);
        assert!(done.content.contains("bar"));
    }

    // indentation preservation

    #[test]
    fn unindented_input_is_reindented_to_the_file() {
        let content = "class Calculator:\n    def add(self, a, b):\n        result = a + b\n        return result\n";
        let done = replace(
            content,
            "result = a + b\nreturn result",
            "result = a + b\nresult *= 2\nreturn result",
        );
        assert_eq!(done.count, 1);
        assert_ne!(done.strategy, "exact");
        for marker in ["result = a + b", "result *= 2", "return result"] {
            assert_eq!(
                indent_of(&done.content, marker),
                8,
                "{marker}: {:?}",
                done.content
            );
        }
    }

    #[test]
    fn blank_lines_in_the_replacement_are_left_alone() {
        let done = replace("    a = 1\n    b = 2\n", "a = 1\nb = 2", "a = 1\n\nb = 99");
        let lines: Vec<&str> = done.content.split('\n').collect();
        assert_eq!(done.count, 1);
        assert_eq!(&lines[..3], &["    a = 1", "", "    b = 99"]);
    }

    #[test]
    fn a_mid_line_anchor_keeps_the_replacements_indentation() {
        // Whitespace-bearing anchors match the separator after '='; re-anchoring would shift continuation lines.
        for anchor_indent in ["", "    ", "\t"] {
            let content = "def f():\n        total = compute(a,  b)\n";
            let old = format!("{anchor_indent}compute(a, b)");
            let new = format!("{anchor_indent}compute(\n            a, b)");
            let done = replace(content, &old, &new);
            assert_eq!(done.count, 1);
            assert_ne!(done.strategy, "exact");
            assert_eq!(
                done.content.lines().last(),
                new.lines().last(),
                "anchor {anchor_indent:?}"
            );
        }
    }

    #[test]
    fn a_match_starting_with_a_line_break_is_reindented() {
        // old starts with the line break that ends the previous line, but every code line in it is whole.
        for leading_breaks in ["\n", "\n\n", "\n \t\n", "\r\n", "\r\n\r\n"] {
            for anchor_indent in ["    ", "\t"] {
                let line_break = if leading_breaks.starts_with("\r\n") {
                    "\r\n"
                } else {
                    "\n"
                };
                let prefix = ["class A:", "    def f(self):", "        x = 1"].join(line_break);
                let content = format!("{prefix}{leading_breaks}        return x{line_break}");
                let old = format!("{leading_breaks}{anchor_indent}return x");
                let new = format!("{leading_breaks}{anchor_indent}return x + 1");
                let done = replace(&content, &old, &new);
                assert_eq!(done.count, 1);
                assert_ne!(done.strategy, "exact");
                assert_eq!(
                    done.content,
                    format!("{prefix}{leading_breaks}        return x + 1{line_break}"),
                    "breaks {leading_breaks:?} indent {anchor_indent:?}"
                );
            }
        }
    }

    // replace_all

    #[test]
    fn several_matches_without_replace_all_are_refused() {
        let error = refuse("aaa bbb aaa", "aaa", "ccc", false);
        assert!(error.contains("Found 2 matches"), "{error}");
    }

    #[test]
    fn several_matches_with_replace_all_are_all_replaced() {
        let done = replace_all("aaa bbb aaa", "aaa", "ccc");
        assert_eq!((done.content.as_str(), done.count), ("ccc bbb ccc", 2));
    }

    #[test]
    fn replace_all_keeps_each_matchs_own_unicode() {
        let content = "Price \u{2018}old\u{2019}\u{2014}ready\nPrice 'old'\u{2014}ready\n";
        let done = replace_all(content, "Price 'old'--ready", "Price 'new'--ready");
        assert_eq!(done.count, 2);
        assert_eq!(done.strategy, "unicode_normalized");
        assert_eq!(
            done.content,
            "Price \u{2018}new\u{2019}\u{2014}ready\nPrice 'new'\u{2014}ready\n"
        );
    }

    #[test]
    fn a_self_overlapping_pattern_matches_without_overlap() {
        let done = replace_all("aaaa", "aa", "b");
        assert_eq!((done.content.as_str(), done.count), ("bb", 2));

        let done = replace_all("aaa", "a", "b");
        assert_eq!((done.content.as_str(), done.count), ("bbb", 3));

        let done = replace_all("prefix aaaa suffix", "aa", "b");
        assert_eq!((done.content.as_str(), done.count), ("prefix bb suffix", 2));

        let error = refuse("aaaa", "aa", "b", false);
        assert!(error.contains("2 matches"), "{error}");
    }

    // unicode_normalized

    #[test]
    fn an_em_dash_in_the_file_matches_ascii_dashes() {
        let done = replace(
            "return value\u{2014}fallback",
            "return value--fallback",
            "return value or fallback",
        );
        assert_eq!(done.strategy, "unicode_normalized");
        assert!(done.content.contains("return value or fallback"));
    }

    #[test]
    fn an_ellipsis_survives_when_the_text_around_it_changes() {
        let done = replace(
            "Wait for it\u{2026}and done",
            "Wait for it...and done",
            "Wait for it...then done",
        );
        assert_eq!(done.content, "Wait for it\u{2026}then done");
    }

    #[test]
    fn several_unicode_kinds_in_a_multiline_block_all_survive() {
        let content = "Line 1 \u{2014} with dash\nLine 2 \u{201c}quoted\u{201d} text\nLine 3 plain";
        let old = "Line 1 -- with dash\nLine 2 \"quoted\" text\nLine 3 plain";
        let new = "Line 1 -- with dash\nLine 2 \"quoted\" text\nLine 3 changed";
        let done = replace(content, old, new);
        assert_eq!(
            done.content,
            "Line 1 \u{2014} with dash\nLine 2 \u{201c}quoted\u{201d} text\nLine 3 changed"
        );
    }

    #[test]
    fn a_split_em_dash_is_replaced() {
        let done = replace("a\u{2014}b\n", "a--b", "a-X-b");
        assert_eq!(done.strategy, "unicode_normalized");
        assert_eq!(done.content, "a-X-b\n");

        let done = replace("value = x\u{2014}y\n", "value = x--y", "value = x-@-y");
        assert_eq!(done.content, "value = x-@-y\n");
    }

    #[test]
    fn a_split_ellipsis_is_replaced() {
        let done = replace("a\u{2026}b\n", "a...b", "a..X.b");
        assert_eq!(done.strategy, "unicode_normalized");
        assert_eq!(done.content, "a..X.b\n");
    }

    #[test]
    fn an_unchanged_em_dash_stays_in_the_file() {
        let done = replace("a\u{2014}b\n", "a--b", "a--c");
        assert_eq!(done.content, "a\u{2014}c\n");
    }

    #[test]
    fn an_edit_of_another_folded_character_uses_the_replacement() {
        let singles = [
            ('\u{201c}', "\""),
            ('\u{201d}', "\""),
            ('\u{2018}', "'"),
            ('\u{2019}', "'"),
            ('\u{2013}', "-"),
            ('\u{2212}', "-"),
            ('\u{00a0}', " "),
            ('\u{202f}', " "),
            ('\u{205f}', " "),
            ('\u{3000}', " "),
        ];
        for (ch, expansion) in singles {
            let content = format!("a{ch}b\n");
            let done = replace(&content, &format!("a{expansion}b"), "aXb");
            assert_eq!(done.content, "aXb\n", "U+{:04X}", ch as u32);
        }
        for ch in '\u{2000}'..='\u{200a}' {
            let content = format!("a{ch}b\n");
            let done = replace(&content, "a b", "aXb");
            assert_eq!(done.content, "aXb\n", "U+{:04X}", ch as u32);
        }
    }

    #[test]
    fn a_unicode_minus_matches_and_is_kept() {
        let done = replace(
            "offset = value \u{2212} 1\nprint(offset)\n",
            "offset = value - 1",
            "offset = delta - 1",
        );
        assert_eq!(done.strategy, "unicode_normalized");
        assert!(
            done.content.contains("delta \u{2212} 1"),
            "{}",
            done.content
        );
    }

    #[test]
    fn an_ideographic_space_in_a_cjk_line_matches_and_is_kept() {
        let done = replace(
            "標題\u{3000}第一章\nbody text\n",
            "標題 第一章",
            "標題 第二章",
        );
        assert_eq!(done.strategy, "unicode_normalized");
        assert!(
            done.content.contains("標題\u{3000}第二章"),
            "{}",
            done.content
        );
    }

    // block_anchor

    #[test]
    fn a_block_with_a_similar_middle_matches() {
        let content = "def foo():\n    x = 1\n    y = 2\n    return x + y\n";
        let pattern = "def foo():\n    x = 1\n    y = 9\n    return x + y";
        assert_eq!(
            replace(content, pattern, "def foo():\n    return 0\n").count,
            1
        );
    }

    #[test]
    fn a_block_with_only_its_first_and_last_lines_alike_does_not_match() {
        let content = "class Foo:\n    completely = 'unrelated'\n    content = 'here'\n    nothing = 'in common'\n    pass\n";
        let pattern = "class Foo:\n    x = 1\n    y = 2\n    z = 3\n    pass";
        let error = refuse(content, pattern, "replaced", false);
        assert!(error.starts_with("Could not find a match"), "{error}");
    }

    // escape-drift guard

    #[test]
    fn a_drifted_apostrophe_is_refused() {
        let error = refuse(
            "line\n    x = 1\nline",
            "line\n  x = \\'a\\'\nline",
            "line\n  x = \\'b\\'\nline",
            false,
        );
        assert!(
            error.contains("Escape-drift") && error.to_lowercase().contains("backslash"),
            "{error}"
        );
    }

    #[test]
    fn a_drifted_double_quote_is_refused() {
        let error = refuse(
            "line\n    x = 1\nline",
            "line\n  x = \\\"a\\\"\nline",
            "line\n  x = \\\"b\\\"\nline",
            false,
        );
        assert!(error.contains("Escape-drift"), "{error}");
    }

    #[test]
    fn backslash_quotes_the_file_really_has_are_kept() {
        let done = replace(
            "line\n  x = \\'a\\'\nline",
            "line\n  x = \\'a\\'\nline",
            "line\n  x = \\'b\\'\nline",
        );
        assert_eq!(done.count, 1);
        assert!(done.content.contains("\\'b\\'"));
    }

    #[test]
    fn an_exact_match_bypasses_the_drift_guard() {
        let done = replace(
            "hello \\'world\\'",
            "hello \\'world\\'",
            "hello \\'there\\'",
        );
        assert_eq!((done.count, done.strategy), (1, "exact"));
    }

    #[test]
    fn a_fuzzy_match_without_backslash_quotes_is_not_checked() {
        let done = replace(
            "def foo():\n    pass",
            "def foo():\n  pass",
            "def bar():\n  return 1",
        );
        assert_eq!(done.count, 1);
    }

    // newline-literal drift

    #[test]
    fn a_drifted_line_break_is_refused() {
        let content = "def greet():\n    print(\"hi\")\n";
        let error = refuse(
            content,
            "def greet():\\n    print(\"hi\")",
            "def greet():\\n    print(\"hello\")",
            false,
        );
        assert!(error.contains("Escape-drift"), "{error}");
    }

    #[test]
    fn a_backslash_n_the_code_really_has_is_applied() {
        let content = "def greet():\n    print(\"hi\\n\")\n    return 1\n";
        let done = replace(
            content,
            "def greet():\n  print(\"hi\\n\")\n  return 1",
            "def greet():\n  print(\"hello\\n\")\n  return 1",
        );
        assert_eq!(done.count, 1);
        assert!(
            done.content.contains("print(\"hello\\n\")"),
            "{}",
            done.content
        );
    }

    #[test]
    fn a_drifted_line_break_beside_a_real_backslash_n_is_refused() {
        let content =
            "def greet():\n    message = build_greeting_message(\"hi\\n\")\n    return message\n";
        let error = refuse(
            content,
            "def greet():\\n    message = build_greeting_message(\"hi\\n\")\n    return message",
            "def greet():\\n    message = build_greeting_message(\"hello\\n\")\n    return message",
            false,
        );
        assert!(error.contains("Escape-drift"), "{error}");
    }

    #[test]
    fn a_drifted_line_break_is_refused_under_replace_all() {
        let error = refuse(
            "x = 1\ny = 2\n\nx = 1\ny = 2\n",
            "x = 1\\ny = 2",
            "x = 1\\ny = 3",
            true,
        );
        assert!(error.contains("Escape-drift"), "{error}");
    }

    // closest lines and the no-match hint

    #[test]
    fn the_closest_lines_include_a_similar_line() {
        let hint = find_closest_lines(
            "def baz():",
            "def foo():\n    pass\ndef bar():\n    return 1\n",
        );
        assert!(
            hint.contains("def foo") || hint.contains("def bar"),
            "{hint}"
        );
    }

    #[test]
    fn a_whitespace_shaped_miss_shows_both_indentations() {
        let hint = find_closest_lines("x = 1", "def f():\n\tx = 1\n");
        assert!(
            hint.contains("file has: →x = 1") && hint.contains("you sent: x = 1"),
            "{hint}"
        );
    }

    #[test]
    fn a_no_match_error_carries_a_did_you_mean_hint() {
        let error = refuse(
            "def foo():\n    pass\ndef bar():\n    pass\n",
            "def run_everything(a, b):",
            "x",
            false,
        );
        assert!(error.starts_with("Could not find a match"), "{error}");
        assert!(
            error.contains("Did you mean") && (error.contains("foo") || error.contains("bar")),
            "{error}"
        );
    }

    #[test]
    fn a_no_match_error_has_no_hint_when_nothing_is_similar() {
        let error = refuse("abc\nxyz\n", "totally_unique_xyzzy_qux", "x", false);
        assert_eq!(error, "Could not find a match for old_string in the file");
    }

    #[test]
    fn an_escape_drift_error_has_no_hint() {
        let error = refuse(
            "line\n    x = 1\nline",
            "line\n  x = \\'a\\'\nline",
            "line\n  x = \\'b\\'\nline",
            false,
        );
        assert!(
            error.contains("Escape-drift") && !error.contains("Did you mean"),
            "{error}"
        );
    }

    #[test]
    fn an_identical_strings_error_has_no_hint() {
        assert!(!refuse("foo bar\n", "foo", "foo", false).contains("Did you mean"));
    }

    // unescaping new_string

    #[test]
    fn a_literal_backslash_t_becomes_a_tab_under_escape_normalized() {
        let done = replace(
            "def hello():\n\tprint(\"before\")\n",
            "def hello():\n\\tprint(\"before\")\n",
            "def hello():\n\\tprint(\"after\")\n",
        );
        assert_eq!(done.strategy, "escape_normalized");
        assert!(
            done.content.contains("\tprint(\"after\")") && !done.content.contains("\\t"),
            "{}",
            done.content
        );
    }

    #[test]
    fn a_literal_backslash_t_becomes_a_tab_under_an_exact_match() {
        let done = replace(
            "def hello():\n\tprint(\"before\")\n",
            "\tprint(\"before\")",
            "\\tprint(\"after\")",
        );
        assert_eq!(done.strategy, "exact");
        assert!(
            done.content.contains("\tprint(\"after\")") && !done.content.contains("\\t"),
            "{}",
            done.content
        );
    }

    #[test]
    fn a_literal_backslash_r_becomes_a_carriage_return() {
        let done = replace(
            "line1\r\nline2\r\n",
            "line1\\r\nline2\\r\n",
            "replaced\\r\n",
        );
        assert_eq!(done.strategy, "escape_normalized");
        assert!(done.content.contains("replaced\r\n"), "{:?}", done.content);
    }

    #[test]
    fn a_literal_backslash_n_is_never_unescaped() {
        let done = replace("line1\nline2\n", "line1\nline2", "alpha\\nbeta");
        assert!(
            done.content.contains("alpha\\nbeta") && !done.content.contains("alpha\nbeta"),
            "{}",
            done.content
        );
    }

    #[test]
    fn only_the_tab_is_unescaped_beside_a_backslash_n() {
        let done = replace(
            "def foo():\n\tpass\n",
            "def foo():\n\tpass\n",
            "def bar():\\n\\treturn 1\\n",
        );
        assert!(
            done.content.contains("\treturn 1") && !done.content.contains("\\t"),
            "{}",
            done.content
        );
        assert!(done.content.contains("\\n"));
    }

    #[test]
    fn a_backslash_t_in_a_string_literal_is_kept_when_the_region_has_no_tab() {
        let done = replace("sep = \"\\t\"\n", "sep = \"\\t\"\n", "sep = \"\\tab\"\n");
        assert_eq!(done.strategy, "exact");
        assert!(
            done.content.contains("sep = \"\\tab\"") && !done.content.contains('\t'),
            "{}",
            done.content
        );
    }

    #[test]
    fn a_new_string_without_escapes_passes_through() {
        let done = replace(
            "def foo():\n    return 1\n",
            "def foo():\n    return 1\n",
            "def foo():\n    return 2\n",
        );
        assert!(done.content.contains("return 2"));
    }

    // context_aware

    #[test]
    fn a_half_garbage_block_does_not_match() {
        let content = "config_value = 100\nthreshold = 200\n";
        let error = refuse(
            content,
            "config_value = 999\ntotally_unrelated_line_here",
            "config_value = 42\ntotally_unrelated_line_here",
            false,
        );
        assert!(error.starts_with("Could not find a match"), "{error}");
    }

    #[test]
    fn replace_all_refuses_a_similarity_match() {
        // 'aX\nbZ' never appears exactly; only approximately (bY != bZ).
        refuse("aX\nbY\naX\nbY\naX\nbY\n", "aX\nbZ", "QQ\nRR", true);
    }

    #[test]
    fn a_block_where_every_line_is_close_still_replaces() {
        let content = "alpha one\nbeta two\ngamma three\n";
        let done = replace(
            content,
            "alpha one\nbeta 2\ngamma three",
            "alpha one\nbeta TWO\ngamma three",
        );
        assert_eq!(done.count, 1);
        assert!(done.content.contains("beta TWO"));
    }

    // backslash doubling

    fn doubling_case(n_file: usize, n_args: usize) -> (String, String) {
        let (file, args) = ("\\".repeat(n_file), "\\".repeat(n_args));
        let content = format!(
            "    \"native `C:{file}Users{file}<user>{file}...` paths. X \"\n    \"next line\"\n"
        );
        let old = format!(
            "    \"native `C:{args}Users{args}<user>{args}...` paths. X \"\n    \"next line\""
        );
        (content, old)
    }

    #[test]
    fn doubled_backslash_runs_are_refused() {
        let (content, old) = doubling_case(2, 4);
        let error = refuse(&content, &old, &format!("{old} # touched"), false);
        assert!(error.contains("intentional backslashes"), "{error}");
    }

    #[test]
    fn matching_backslash_runs_apply() {
        let (content, old) = doubling_case(2, 2);
        let done = replace(
            &content,
            &old,
            &old.replace("next line", "next line edited"),
        );
        assert!(done.content.contains("next line edited"));
    }

    #[test]
    fn halving_backslashes_through_an_exact_match_is_a_real_edit() {
        let content = format!("x = \"a{}b\"\ny = 1\n", "\\".repeat(4));
        let done = replace(
            &content,
            &format!("x = \"a{}b\"", "\\".repeat(4)),
            &format!("x = \"a{}b\"", "\\".repeat(2)),
        );
        assert_eq!(done.strategy, "exact");
    }

    #[test]
    fn a_corrected_replacement_beside_a_doubled_anchor_is_refused() {
        let (content, old) = doubling_case(2, 4);
        let new = old
            .replace(&"\\".repeat(4), &"\\".repeat(2))
            .replace("next line", "corrected");
        let error = refuse(&content, &old, &new, false);
        assert!(error.contains("intentional backslashes"), "{error}");
    }

    #[test]
    fn a_single_prose_backslash_is_not_blocked() {
        let content = "text with one \\ backslash here\nanother line\n";
        let old = "text with one \\\\ backslash here\nanother line";
        if let Err(error) = find_and_replace(content, old, &format!("{old} more"), false) {
            assert!(!error.contains("twice"), "{error}");
        }
    }

    #[test]
    fn verified_quote_drift_is_corrected() {
        let content = "print('hello world')\nrest = 1\n";
        let old = "print(\\'hello world\\')\nrest = 1";
        let new = "print(\\'hello there\\')\nrest = 1";
        let done = replace(content, old, new);
        assert_eq!(done.content, "print('hello there')\nrest = 1\n");
    }
}
