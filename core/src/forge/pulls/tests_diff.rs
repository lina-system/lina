//! Informational summary of tests that existed on the merge base and were removed, skipped,
//! or had their expectations changed on the branch (lina#1761).

use std::collections::BTreeMap;

use crate::goals::run_result::RunResult;
use crate::goals::{ChangedTest, TestChangeKind};

const REASON_MAX_CHARS: usize = 240;

#[derive(Clone, Debug, PartialEq, Eq)]
struct ParsedTest {
    key: String,
    name: String,
    line: usize,
    skipped: bool,
    skip_conditions: Vec<String>,
    expectations: Vec<String>,
}

#[derive(Clone, Copy)]
enum Lang {
    Rust,
    Js,
    Python,
    Go,
}

pub(super) fn is_test_source(path: &str) -> bool {
    language_of(path).is_some()
}

fn language_of(path: &str) -> Option<Lang> {
    if path.ends_with(".rs") {
        Some(Lang::Rust)
    } else if path.ends_with(".py") {
        Some(Lang::Python)
    } else if path.ends_with(".go") {
        Some(Lang::Go)
    } else if [".js", ".jsx", ".ts", ".tsx", ".mjs", ".cjs"]
        .iter()
        .any(|ext| path.ends_with(ext))
    {
        Some(Lang::Js)
    } else {
        None
    }
}

fn is_identical_test(old: &ParsedTest, new: &ParsedTest) -> bool {
    old.skipped == new.skipped
        && old.skip_conditions == new.skip_conditions
        && old.expectations == new.expectations
}

fn pair_by_key(
    base_tests: Vec<ParsedTest>,
    head_tests: Vec<ParsedTest>,
) -> Vec<(ParsedTest, Option<ParsedTest>)> {
    let mut base_groups: BTreeMap<String, Vec<(usize, ParsedTest)>> = BTreeMap::new();
    for (idx, test) in base_tests.into_iter().enumerate() {
        base_groups
            .entry(test.key.clone())
            .or_default()
            .push((idx, test));
    }
    let mut head_groups: BTreeMap<String, Vec<ParsedTest>> = BTreeMap::new();
    for test in head_tests {
        head_groups.entry(test.key.clone()).or_default().push(test);
    }
    let mut paired: Vec<(usize, ParsedTest, Option<ParsedTest>)> = Vec::new();
    for (key, old_group) in base_groups {
        let mut new_group: Vec<Option<ParsedTest>> = head_groups
            .remove(&key)
            .unwrap_or_default()
            .into_iter()
            .map(Some)
            .collect();
        let mut matched: Vec<Option<ParsedTest>> = vec![None; old_group.len()];
        // Match unchanged occurrences first so deleting or editing one duplicate never shifts siblings.
        for (oi, (_, old)) in old_group.iter().enumerate() {
            if let Some(slot) = new_group
                .iter_mut()
                .find(|cand| cand.as_ref().is_some_and(|n| is_identical_test(old, n)))
            {
                matched[oi] = slot.take();
            }
        }
        let mut remaining_new = new_group.into_iter().flatten();
        for ((idx, old), slot) in old_group.into_iter().zip(matched) {
            paired.push((idx, old, slot.or_else(|| remaining_new.next())));
        }
    }
    paired.sort_by_key(|(idx, _, _)| *idx);
    paired.into_iter().map(|(_, old, new)| (old, new)).collect()
}

/// Compares `base` and `head` contents of `path` and returns tests that existed on `base`
/// and were removed, newly skipped, or had their expectation lines changed.
/// New tests added on `head` are never returned.
pub(super) fn diff_file(
    path: &str,
    base: &str,
    head: &str,
    run_result: Option<&str>,
) -> Vec<ChangedTest> {
    let Some(lang) = language_of(path) else {
        return Vec::new();
    };
    let base_tests = parse_tests(lang, base);
    if base_tests.is_empty() {
        return Vec::new();
    }
    let head_tests = parse_tests(lang, head);
    let mut changes = Vec::new();
    for (old, new_opt) in pair_by_key(base_tests, head_tests) {
        let Some(new) = new_opt else {
            changes.push(ChangedTest {
                change: TestChangeKind::Removed,
                location: format!("{path}:{}", old.line),
                test: old.key.clone(),
                reason: find_reason(run_result, path, &old.name, &old.key),
            });
            continue;
        };
        let skip_condition_changed =
            old.skip_conditions != new.skip_conditions && !new.skip_conditions.is_empty();
        if (!old.skipped && new.skipped) || skip_condition_changed {
            changes.push(ChangedTest {
                change: TestChangeKind::Skipped,
                location: format!("{path}:{}", new.line),
                test: old.key.clone(),
                reason: find_reason(run_result, path, &old.name, &old.key),
            });
        } else if old.expectations != new.expectations {
            changes.push(ChangedTest {
                change: TestChangeKind::ExpectationChanged,
                location: format!("{path}:{}", new.line),
                test: old.key.clone(),
                reason: find_reason(run_result, path, &old.name, &old.key),
            });
        }
    }
    changes
}

fn parse_tests(lang: Lang, source: &str) -> Vec<ParsedTest> {
    match lang {
        Lang::Rust => parse_rust(source),
        Lang::Js => parse_js(source),
        Lang::Python => parse_python(source),
        Lang::Go => parse_go(source),
    }
}

fn normalize_ws(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn needs_space(out: &str, next: char) -> bool {
    !matches!(next, ')' | ']' | ',' | ';' | '.') && !out.ends_with(['(', '[', '.', ',', ';'])
}

fn normalize_statement(text: &str, rust_lifetimes: bool) -> String {
    normalize_statement_impl(text, rust_lifetimes, false)
}

fn normalize_js_statement(text: &str) -> String {
    normalize_statement_impl(text, false, true)
}

fn normalize_statement_impl(text: &str, rust_lifetimes: bool, js_regex: bool) -> String {
    let mut out = String::new();
    let mut prev_space = false;
    let mut quote: Option<u8> = None;
    let mut raw_hashes: Option<usize> = None;
    let mut escaped = false;
    let mut call_parens: Vec<bool> = Vec::new();
    let mut can_start_regex = true;
    let raw = text.as_bytes();
    let mut chars = text.char_indices().peekable();
    while let Some((idx, ch)) = chars.next() {
        if let Some(hashes) = raw_hashes {
            out.push(ch);
            if ch == '"'
                && raw[idx + 1..].len() >= hashes
                && raw[idx + 1..idx + 1 + hashes].iter().all(|&b| b == b'#')
            {
                for _ in 0..hashes {
                    if let Some((_, h)) = chars.next() {
                        out.push(h);
                    }
                }
                raw_hashes = None;
                can_start_regex = false;
            }
            continue;
        }
        if let Some(q) = quote {
            out.push(ch);
            if escaped {
                escaped = false;
            } else if ch == '\\' {
                escaped = true;
            } else if ch as u32 == q as u32 {
                quote = None;
                can_start_regex = false;
            }
            continue;
        }
        if ch.is_whitespace() {
            prev_space = !out.is_empty();
            continue;
        }
        if js_regex
            && ch == '/'
            && can_start_regex
            && let Some(end) = skip_js_regex(raw, idx)
        {
            if prev_space && needs_space(&out, ch) {
                out.push(' ');
            }
            prev_space = false;
            out.push_str(&text[idx..end]);
            while chars.peek().is_some_and(|(next_idx, _)| *next_idx < end) {
                chars.next();
            }
            can_start_regex = false;
            continue;
        }
        if rust_lifetimes && ch == 'r' {
            let mut hashes = 0usize;
            let mut j = idx + 1;
            while j < raw.len() && raw[j] == b'#' {
                hashes += 1;
                j += 1;
            }
            if j < raw.len() && raw[j] == b'"' {
                if prev_space && needs_space(&out, ch) {
                    out.push(' ');
                }
                prev_space = false;
                out.push(ch);
                for _ in 0..=hashes {
                    if let Some((_, next_ch)) = chars.next() {
                        out.push(next_ch);
                    }
                }
                raw_hashes = Some(hashes);
                continue;
            }
        }
        if matches!(ch, '"' | '`') {
            if prev_space && needs_space(&out, ch) {
                out.push(' ');
            }
            prev_space = false;
            quote = Some(ch as u8);
            out.push(ch);
            continue;
        }
        if ch == '\'' {
            let is_string_or_char = if rust_lifetimes {
                let rest = &raw[idx..];
                rest.len() >= 3 && (rest[1] == b'\\' || rest[2] == b'\'')
            } else {
                true
            };
            if is_string_or_char {
                if prev_space && needs_space(&out, ch) {
                    out.push(' ');
                }
                quote = Some(b'\'');
            } else if prev_space && needs_space(&out, ch) {
                out.push(' ');
            }
            prev_space = false;
            out.push(ch);
            continue;
        }
        if js_regex && (ch.is_ascii_alphabetic() || ch == '_' || ch == '$') {
            if prev_space && needs_space(&out, ch) {
                out.push(' ');
            }
            prev_space = false;
            let mut end = idx + ch.len_utf8();
            while let Some((next_idx, next_ch)) = chars.peek().copied() {
                if next_ch.is_ascii_alphanumeric() || next_ch == '_' || next_ch == '$' {
                    end = next_idx + next_ch.len_utf8();
                    chars.next();
                } else {
                    break;
                }
            }
            out.push_str(&text[idx..end]);
            can_start_regex = is_js_regex_keyword(&raw[idx..end]);
            continue;
        }
        if prev_space && needs_space(&out, ch) {
            out.push(' ');
        }
        prev_space = false;
        if ch == '(' {
            let is_call = out
                .chars()
                .next_back()
                .is_some_and(|c| c.is_alphanumeric() || matches!(c, '_' | '!'));
            call_parens.push(is_call);
        } else if ch == ')' {
            if call_parens.pop() == Some(true) && out.ends_with(',') {
                out.pop();
            }
        } else if ch == ']' && out.ends_with(',') {
            out.pop();
        }
        if js_regex {
            can_start_regex = ch.is_ascii() && js_token_allows_regex(ch as u8);
        }
        out.push(ch);
    }
    out
}

fn clip(text: &str) -> String {
    let single = normalize_ws(text);
    if single.chars().count() <= REASON_MAX_CHARS {
        return single;
    }
    let mut end = 0;
    for (count, (idx, ch)) in single.char_indices().enumerate() {
        if count == REASON_MAX_CHARS - 1 {
            end = idx;
            break;
        }
        end = idx + ch.len_utf8();
    }
    format!("{}...", &single[..end])
}

fn mentions_word(line: &str, needle: &str) -> bool {
    if needle.is_empty() {
        return false;
    }
    let is_word = |c: char| c.is_alphanumeric() || c == '_';
    let mut start = 0;
    while let Some(rel) = line[start..].find(needle) {
        let pos = start + rel;
        let end = pos + needle.len();
        let before_ok = line[..pos].chars().next_back().is_none_or(|c| !is_word(c));
        let after_ok = line[end..].chars().next().is_none_or(|c| !is_word(c));
        if before_ok && after_ok {
            return true;
        }
        start = pos + line[pos..].chars().next().map_or(1, char::len_utf8);
    }
    false
}

fn find_reason(
    run_result: Option<&str>,
    path: &str,
    short_name: &str,
    key: &str,
) -> Option<String> {
    let raw = run_result?;
    let mut candidates = Vec::new();
    if let Some(parsed) = RunResult::parse(raw) {
        if !parsed.stands.trim().is_empty() {
            candidates.push(parsed.stands);
        }
        candidates.extend(
            parsed
                .body
                .lines()
                .map(str::trim)
                .filter(|l| !l.is_empty())
                .map(str::to_owned),
        );
    } else {
        candidates.extend(
            raw.lines()
                .map(str::trim)
                .filter(|l| !l.is_empty())
                .map(str::to_owned),
        );
    }
    let basename = path.rsplit('/').next().unwrap_or(path);
    for needle in [key, short_name] {
        if let Some(found) = candidates.iter().find(|line| mentions_word(line, needle)) {
            return Some(clip(found));
        }
    }
    candidates
        .iter()
        .find(|line| line.contains(path) || (basename != path && line.contains(basename)))
        .map(|found| clip(found))
}

fn is_js_regex_keyword(word: &[u8]) -> bool {
    matches!(
        word,
        b"return"
            | b"throw"
            | b"case"
            | b"typeof"
            | b"void"
            | b"delete"
            | b"in"
            | b"instanceof"
            | b"new"
            | b"of"
            | b"await"
            | b"yield"
            | b"else"
            | b"do"
    )
}

fn skip_js_regex(bytes: &[u8], start: usize) -> Option<usize> {
    let mut i = start + 1;
    let mut in_class = false;
    while i < bytes.len() {
        match bytes[i] {
            b'\n' => return None,
            b'\\' => i = (i + 2).min(bytes.len()),
            b'[' => {
                in_class = true;
                i += 1;
            }
            b']' => {
                in_class = false;
                i += 1;
            }
            b'/' if !in_class => {
                i += 1;
                while i < bytes.len() && bytes[i].is_ascii_alphabetic() {
                    i += 1;
                }
                return Some(i);
            }
            _ => i += 1,
        }
    }
    None
}

fn js_token_allows_regex(b: u8) -> bool {
    matches!(
        b,
        b'(' | b'['
            | b'{'
            | b','
            | b';'
            | b':'
            | b'?'
            | b'='
            | b'!'
            | b'&'
            | b'|'
            | b'^'
            | b'~'
            | b'+'
            | b'-'
            | b'*'
            | b'%'
            | b'<'
            | b'>'
            | b'/'
    )
}

/// Scans a C-like source slice starting at `open_brace` (`{`) and returns the byte index right after
/// its matching `}`, skipping strings, chars, raw strings, JS regex literals, and comments.
fn matching_brace(src: &str, open_brace: usize, style: CommentStyle) -> Option<usize> {
    let bytes = src.as_bytes();
    let mut i = open_brace;
    let mut depth = 0usize;
    let mut can_start_regex = true;
    while i < bytes.len() {
        match bytes[i] {
            b'/' if i + 1 < bytes.len() && bytes[i + 1] == b'/' => {
                i += 2;
                while i < bytes.len() && bytes[i] != b'\n' {
                    i += 1;
                }
            }
            b'/' if i + 1 < bytes.len() && bytes[i + 1] == b'*' => {
                let mut cdepth = 1usize;
                i += 2;
                while i < bytes.len() && cdepth > 0 {
                    if style == CommentStyle::Rust
                        && bytes[i] == b'/'
                        && i + 1 < bytes.len()
                        && bytes[i + 1] == b'*'
                    {
                        cdepth += 1;
                        i += 2;
                    } else if bytes[i] == b'*' && i + 1 < bytes.len() && bytes[i + 1] == b'/' {
                        cdepth -= 1;
                        i += 2;
                    } else {
                        i += 1;
                    }
                }
            }
            b'/' if style == CommentStyle::Js && can_start_regex => {
                if let Some(end) = skip_js_regex(bytes, i) {
                    i = end;
                    can_start_regex = false;
                } else {
                    i += 1;
                    can_start_regex = true;
                }
            }
            b'r' if style == CommentStyle::Rust => {
                let mut hashes = 0usize;
                let mut j = i + 1;
                while j < bytes.len() && bytes[j] == b'#' {
                    hashes += 1;
                    j += 1;
                }
                if j < bytes.len() && bytes[j] == b'"' {
                    i = j + 1;
                    while i < bytes.len() {
                        if bytes[i] == b'"'
                            && i + hashes < bytes.len()
                            && bytes[i + 1..i + 1 + hashes].iter().all(|&b| b == b'#')
                        {
                            i += 1 + hashes;
                            break;
                        }
                        i += 1;
                    }
                } else {
                    i += 1;
                }
            }
            b'"' | b'`' => {
                let quote = bytes[i];
                let allows_escape = !(style == CommentStyle::Go && quote == b'`');
                i += 1;
                while i < bytes.len() {
                    if allows_escape && bytes[i] == b'\\' {
                        i = (i + 2).min(bytes.len());
                        continue;
                    }
                    if bytes[i] == quote {
                        i += 1;
                        break;
                    }
                    i += 1;
                }
                can_start_regex = false;
            }
            b'\'' => {
                // Distinguish Rust lifetimes (`'a`) from char literals (`'x'`, `'\n'`).
                if style == CommentStyle::Rust
                    && (i + 2 >= bytes.len() || (bytes[i + 1] != b'\\' && bytes[i + 2] != b'\''))
                {
                    i += 1;
                    continue;
                }
                i += 1;
                while i < bytes.len() {
                    if bytes[i] == b'\\' {
                        i = (i + 2).min(bytes.len());
                        continue;
                    }
                    if bytes[i] == b'\'' {
                        i += 1;
                        break;
                    }
                    i += 1;
                }
                can_start_regex = false;
            }
            b'{' => {
                depth += 1;
                i += 1;
                can_start_regex = true;
            }
            b'}' => {
                depth -= 1;
                i += 1;
                can_start_regex = false;
                if depth == 0 {
                    return Some(i);
                }
            }
            b if style == CommentStyle::Js
                && (b.is_ascii_alphabetic() || b == b'_' || b == b'$') =>
            {
                let start = i;
                i += 1;
                while i < bytes.len()
                    && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_' || bytes[i] == b'$')
                {
                    i += 1;
                }
                can_start_regex = is_js_regex_keyword(&bytes[start..i]);
            }
            b if style == CommentStyle::Js && !b.is_ascii_whitespace() => {
                can_start_regex = js_token_allows_regex(b);
                i += 1;
            }
            _ => i += 1,
        }
    }
    None
}

fn line_number(src: &str, byte_idx: usize) -> usize {
    src[..byte_idx].bytes().filter(|&b| b == b'\n').count() + 1
}

/// Strips `//` comments outside string literals for statement matching.
fn strip_line_comment(line: &str) -> &str {
    let bytes = line.as_bytes();
    let mut quote: Option<u8> = None;
    let mut i = 0;
    while i < bytes.len() {
        let b = bytes[i];
        if let Some(q) = quote {
            if b == b'\\' {
                i += 2;
                continue;
            }
            if b == q {
                quote = None;
            }
        } else if matches!(b, b'"' | b'\'' | b'`') {
            quote = Some(b);
        } else if b == b'/' && i + 1 < bytes.len() && bytes[i + 1] == b'/' {
            return &line[..i];
        }
        i += 1;
    }
    line
}

fn scan_stmt_line(
    line: &str,
    quote: &mut Option<u8>,
    raw_hashes: &mut Option<usize>,
    allow_single_quote: bool,
    js_regex: bool,
    can_start_regex: &mut bool,
) -> i32 {
    let bytes = line.as_bytes();
    let mut delta = 0i32;
    let mut i = 0usize;
    while i < bytes.len() {
        if let Some(hashes) = *raw_hashes {
            if bytes[i] == b'"'
                && i + hashes < bytes.len()
                && bytes[i + 1..i + 1 + hashes].iter().all(|&b| b == b'#')
            {
                *raw_hashes = None;
                *can_start_regex = false;
                i += 1 + hashes;
                continue;
            }
            i += 1;
            continue;
        }
        if let Some(q) = *quote {
            if bytes[i] == b'\\' {
                i = (i + 2).min(bytes.len());
                continue;
            }
            if bytes[i] == q {
                *quote = None;
                *can_start_regex = false;
            }
            i += 1;
            continue;
        }
        match bytes[i] {
            b'/' if i + 1 < bytes.len() && bytes[i + 1] == b'/' => break,
            b'/' if js_regex && *can_start_regex => {
                if let Some(end) = skip_js_regex(bytes, i) {
                    i = end;
                    *can_start_regex = false;
                } else {
                    i += 1;
                    *can_start_regex = true;
                }
            }
            b'r' if !allow_single_quote => {
                let mut hashes = 0usize;
                let mut j = i + 1;
                while j < bytes.len() && bytes[j] == b'#' {
                    hashes += 1;
                    j += 1;
                }
                if j < bytes.len() && bytes[j] == b'"' {
                    *raw_hashes = Some(hashes);
                    i = j + 1;
                } else {
                    i += 1;
                }
            }
            b'"' | b'`' => {
                *quote = Some(bytes[i]);
                i += 1;
            }
            b'\'' => {
                if !allow_single_quote
                    && (i + 2 >= bytes.len() || (bytes[i + 1] != b'\\' && bytes[i + 2] != b'\''))
                {
                    i += 1;
                    continue;
                }
                *quote = Some(b'\'');
                i += 1;
            }
            b'(' | b'[' | b'{' => {
                delta += 1;
                *can_start_regex = true;
                i += 1;
            }
            b')' | b']' | b'}' => {
                delta -= 1;
                *can_start_regex = false;
                i += 1;
            }
            b if js_regex && (b.is_ascii_alphabetic() || b == b'_' || b == b'$') => {
                let start = i;
                i += 1;
                while i < bytes.len()
                    && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_' || bytes[i] == b'$')
                {
                    i += 1;
                }
                *can_start_regex = is_js_regex_keyword(&bytes[start..i]);
            }
            b if js_regex && !b.is_ascii_whitespace() => {
                *can_start_regex = js_token_allows_regex(b);
                i += 1;
            }
            _ => i += 1,
        }
    }
    delta
}

fn collect_statements(
    body: &str,
    rust_lifetimes: bool,
    js_regex: bool,
    is_assertion: impl Fn(&str) -> bool,
) -> Vec<String> {
    let raw_lines: Vec<&str> = body.lines().collect();
    let mut statements = Vec::new();
    let mut current = String::new();
    let mut paren_depth = 0i32;
    let mut active = false;
    let mut in_quote: Option<u8> = None;
    let mut in_raw: Option<usize> = None;
    let mut can_start_regex = true;
    for (idx, raw) in raw_lines.iter().enumerate() {
        let prev_in_literal = in_quote.is_some() || in_raw.is_some();
        if prev_in_literal {
            if active {
                current.push('\n');
                current.push_str(raw);
            }
            paren_depth += scan_stmt_line(
                raw,
                &mut in_quote,
                &mut in_raw,
                !rust_lifetimes,
                js_regex,
                &mut can_start_regex,
            );
            if active && in_quote.is_none() && in_raw.is_none() {
                let next_chains = raw_lines[idx + 1..]
                    .iter()
                    .map(|l| strip_line_comment(l).trim())
                    .find(|l| !l.is_empty())
                    .is_some_and(|next| next.starts_with('.'));
                if paren_depth <= 0 && !next_chains {
                    statements.push(normalize_statement_impl(&current, rust_lifetimes, js_regex));
                    active = false;
                    current.clear();
                    paren_depth = 0;
                }
            }
            continue;
        }
        let clean = strip_line_comment(raw).trim();
        if clean.is_empty() {
            continue;
        }
        if !active {
            if !is_assertion(clean) {
                scan_stmt_line(
                    raw,
                    &mut in_quote,
                    &mut in_raw,
                    !rust_lifetimes,
                    js_regex,
                    &mut can_start_regex,
                );
                continue;
            }
            active = true;
            current.clear();
            paren_depth = 0;
        }
        if !current.is_empty() {
            current.push(' ');
        }
        current.push_str(clean);
        paren_depth += scan_stmt_line(
            clean,
            &mut in_quote,
            &mut in_raw,
            !rust_lifetimes,
            js_regex,
            &mut can_start_regex,
        );
        let next_chains = raw_lines[idx + 1..]
            .iter()
            .map(|l| strip_line_comment(l).trim())
            .find(|l| !l.is_empty())
            .is_some_and(|next| next.starts_with('.'));
        let continues_dot = clean.ends_with('.') || next_chains;
        if in_quote.is_none() && in_raw.is_none() && paren_depth <= 0 && !continues_dot {
            statements.push(normalize_statement_impl(&current, rust_lifetimes, js_regex));
            active = false;
            current.clear();
            paren_depth = 0;
        }
    }
    if active && !current.is_empty() {
        statements.push(normalize_statement_impl(&current, rust_lifetimes, js_regex));
    }
    statements
}

fn is_rust_test_attr(attr: &str) -> bool {
    let inner = attr
        .trim()
        .strip_prefix("#[")
        .and_then(|s| s.strip_suffix(']'))
        .map(str::trim);
    let Some(inner) = inner else {
        return false;
    };
    let head = inner.split('(').next().unwrap_or(inner).trim();
    matches!(head, "test" | "rstest" | "test_case")
        || head.ends_with("::test")
        || head.ends_with("::rstest")
        || head.ends_with("::test_case")
}

fn is_rust_param_attr(attr: &str) -> bool {
    let Some(inner) = attr
        .trim()
        .strip_prefix("#[")
        .and_then(|s| s.trim_end().strip_suffix(']'))
        .map(str::trim)
    else {
        return false;
    };
    let head = inner.split('(').next().unwrap_or(inner).trim();
    head.split("::")
        .any(|seg| matches!(seg.trim(), "test_case" | "case" | "values" | "test_matrix"))
}

fn bracket_delta(masked_line: &str) -> i32 {
    masked_line.bytes().fold(0i32, |acc, b| match b {
        b'[' => acc + 1,
        b']' => acc - 1,
        _ => acc,
    })
}

fn is_rust_ignore_attr(attr: &str) -> bool {
    let inner = attr
        .trim()
        .strip_prefix("#[")
        .and_then(|s| s.strip_suffix(']'))
        .map(str::trim);
    inner.is_some_and(|s| s == "ignore" || s.starts_with("ignore(") || s.starts_with("ignore ="))
}

fn is_rust_should_panic_attr(attr: &str) -> bool {
    let inner = attr
        .trim()
        .strip_prefix("#[")
        .and_then(|s| s.strip_suffix(']'))
        .map(str::trim);
    inner.is_some_and(|s| s == "should_panic" || s.starts_with("should_panic("))
}

fn parse_rust_fn_name(line: &str) -> Option<&str> {
    let mut rest = line.trim();
    loop {
        let stripped = [
            "pub(crate) ",
            "pub(super) ",
            "pub ",
            "async ",
            "unsafe ",
            "const ",
        ]
        .into_iter()
        .find_map(|prefix| rest.strip_prefix(prefix));
        match stripped {
            Some(next) => rest = next.trim_start(),
            None => break,
        }
    }
    let after_fn = rest.strip_prefix("fn ")?.trim_start();
    let end = after_fn
        .find(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
        .unwrap_or(after_fn.len());
    (end > 0).then_some(&after_fn[..end])
}

fn parse_rust_mod_name(line: &str) -> Option<&str> {
    let rest = line.trim();
    let rest = rest
        .strip_prefix("pub(crate) ")
        .or_else(|| rest.strip_prefix("pub(super) "))
        .or_else(|| rest.strip_prefix("pub "))
        .unwrap_or(rest);
    let after = rest.strip_prefix("mod ")?.trim_start();
    if !line.contains('{') {
        return None;
    }
    let end = after
        .find(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
        .unwrap_or(after.len());
    (end > 0).then_some(&after[..end])
}

fn is_rust_assertion(line: &str) -> bool {
    [
        "assert!",
        "assert_eq!",
        "assert_ne!",
        "assert_matches!",
        "debug_assert!",
        "debug_assert_eq!",
        "debug_assert_ne!",
        "panic!",
        ".expect(",
        ".expect_err(",
        ".unwrap_err(",
        "assert_",
    ]
    .iter()
    .any(|token| {
        line.contains(token)
            && (*token != "assert_"
                || line
                    .find("assert_")
                    .is_some_and(|i| line[i..].contains('(')))
    })
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum CommentStyle {
    Rust,
    Js,
    Go,
}

/// Replaces `//` and `/* ... */` comments (and string interiors when `mask_strings` is true)
/// with spaces while keeping newlines, delimiters, and byte offsets intact.
fn mask_comments(source: &str, style: CommentStyle, mask_strings: bool) -> String {
    let mut out = source.as_bytes().to_vec();
    let mut i = 0usize;
    let mut can_start_regex = true;
    while i < out.len() {
        match out[i] {
            b'/' if i + 1 < out.len() && out[i + 1] == b'/' => {
                out[i] = b' ';
                out[i + 1] = b' ';
                i += 2;
                while i < out.len() && out[i] != b'\n' {
                    out[i] = b' ';
                    i += 1;
                }
            }
            b'/' if i + 1 < out.len() && out[i + 1] == b'*' => {
                let mut depth = 1usize;
                out[i] = b' ';
                out[i + 1] = b' ';
                i += 2;
                while i < out.len() && depth > 0 {
                    if style == CommentStyle::Rust
                        && out[i] == b'/'
                        && i + 1 < out.len()
                        && out[i + 1] == b'*'
                    {
                        depth += 1;
                        out[i] = b' ';
                        out[i + 1] = b' ';
                        i += 2;
                    } else if out[i] == b'*' && i + 1 < out.len() && out[i + 1] == b'/' {
                        depth -= 1;
                        out[i] = b' ';
                        out[i + 1] = b' ';
                        i += 2;
                    } else {
                        if out[i] != b'\n' {
                            out[i] = b' ';
                        }
                        i += 1;
                    }
                }
            }
            b'/' if style == CommentStyle::Js && can_start_regex => {
                if let Some(end) = skip_js_regex(&out, i) {
                    i = end;
                    can_start_regex = false;
                } else {
                    i += 1;
                    can_start_regex = true;
                }
            }
            b'r' if style == CommentStyle::Rust => {
                let mut hashes = 0usize;
                let mut j = i + 1;
                while j < out.len() && out[j] == b'#' {
                    hashes += 1;
                    j += 1;
                }
                if j < out.len() && out[j] == b'"' {
                    i = j + 1;
                    while i < out.len() {
                        if out[i] == b'"'
                            && i + hashes < out.len()
                            && out[i + 1..i + 1 + hashes].iter().all(|&b| b == b'#')
                        {
                            i += 1 + hashes;
                            break;
                        }
                        if mask_strings && out[i] != b'\n' {
                            out[i] = b' ';
                        }
                        i += 1;
                    }
                } else {
                    i += 1;
                }
            }
            b'"' => {
                i += 1;
                while i < out.len() {
                    if out[i] == b'\\' {
                        if mask_strings {
                            out[i] = b' ';
                            if i + 1 < out.len() && out[i + 1] != b'\n' {
                                out[i + 1] = b' ';
                            }
                        }
                        i = (i + 2).min(out.len());
                        continue;
                    }
                    if out[i] == b'"' {
                        i += 1;
                        break;
                    }
                    if mask_strings && out[i] != b'\n' {
                        out[i] = b' ';
                    }
                    i += 1;
                }
                can_start_regex = false;
            }
            b'`' if style != CommentStyle::Rust => {
                i += 1;
                while i < out.len() {
                    if style == CommentStyle::Js && out[i] == b'\\' {
                        if mask_strings {
                            out[i] = b' ';
                            if i + 1 < out.len() && out[i + 1] != b'\n' {
                                out[i + 1] = b' ';
                            }
                        }
                        i = (i + 2).min(out.len());
                        continue;
                    }
                    if out[i] == b'`' {
                        i += 1;
                        break;
                    }
                    if mask_strings && out[i] != b'\n' {
                        out[i] = b' ';
                    }
                    i += 1;
                }
                can_start_regex = false;
            }
            b'\'' => {
                if style == CommentStyle::Rust
                    && (i + 2 >= out.len() || (out[i + 1] != b'\\' && out[i + 2] != b'\''))
                {
                    i += 1;
                    continue;
                }
                i += 1;
                while i < out.len() {
                    if out[i] == b'\\' {
                        if mask_strings {
                            out[i] = b' ';
                            if i + 1 < out.len() && out[i + 1] != b'\n' {
                                out[i + 1] = b' ';
                            }
                        }
                        i = (i + 2).min(out.len());
                        continue;
                    }
                    if out[i] == b'\'' {
                        i += 1;
                        break;
                    }
                    if mask_strings && out[i] != b'\n' {
                        out[i] = b' ';
                    }
                    i += 1;
                }
                can_start_regex = false;
            }
            b if style == CommentStyle::Js
                && (b.is_ascii_alphabetic() || b == b'_' || b == b'$') =>
            {
                let start = i;
                i += 1;
                while i < out.len()
                    && (out[i].is_ascii_alphanumeric() || out[i] == b'_' || out[i] == b'$')
                {
                    i += 1;
                }
                can_start_regex = is_js_regex_keyword(&out[start..i]);
            }
            b if style == CommentStyle::Js && !b.is_ascii_whitespace() => {
                can_start_regex = js_token_allows_regex(b);
                i += 1;
            }
            _ => i += 1,
        }
    }
    String::from_utf8(out).expect("masking ASCII bytes preserves UTF-8")
}

fn is_rust_cfg_attr(attr: &str) -> bool {
    let trimmed = attr.trim();
    let Some(inner) = trimmed
        .strip_prefix("#![")
        .or_else(|| trimmed.strip_prefix("#["))
        .and_then(|s| s.trim_end().strip_suffix(']'))
    else {
        return false;
    };
    let inner = inner.trim();
    inner.starts_with("cfg(") || inner.starts_with("cfg_attr(")
}

fn push_rust_inner_cfg(
    attr: &str,
    crate_cfgs: &mut Vec<String>,
    mods: &mut [(String, usize, Vec<String>)],
) {
    if !is_rust_cfg_attr(attr) {
        return;
    }
    let norm = normalize_statement(attr, true);
    if let Some((_, _, mod_cfgs)) = mods.last_mut() {
        mod_cfgs.push(norm);
    } else {
        crate_cfgs.push(norm);
    }
}

fn parse_rust(source: &str) -> Vec<ParsedTest> {
    let source = mask_comments(source, CommentStyle::Rust, false);
    let source = source.as_str();
    let decl_source = mask_comments(source, CommentStyle::Rust, true);
    let mut tests = Vec::new();
    let mut attrs: Vec<String> = Vec::new();
    let mut active_attr: Option<(String, i32, bool)> = None;
    let mut crate_cfgs: Vec<String> = Vec::new();
    let mut mods: Vec<(String, usize, Vec<String>)> = Vec::new();
    let mut offset = 0usize;
    for (line_idx, raw) in decl_source.split_inclusive('\n').enumerate() {
        let cur_line = line_idx + 1;
        let line_start = offset;
        offset += raw.len();
        if let Some((mut acc, mut depth, is_inner)) = active_attr.take() {
            let piece = source[line_start..offset].trim();
            if !piece.is_empty() {
                if !acc.is_empty() {
                    acc.push(' ');
                }
                acc.push_str(piece);
            }
            depth += bracket_delta(raw);
            if depth <= 0 {
                if is_inner {
                    push_rust_inner_cfg(&acc, &mut crate_cfgs, &mut mods);
                } else {
                    attrs.push(acc);
                }
            } else {
                active_attr = Some((acc, depth, is_inner));
            }
            continue;
        }
        let trimmed = raw.trim();
        while mods.last().is_some_and(|(_, end, _)| line_start >= *end) {
            mods.pop();
        }
        if let Some(mod_name) = parse_rust_mod_name(trimmed)
            && let Some(rel_brace) = raw.find('{')
            && let Some(end) = matching_brace(source, line_start + rel_brace, CommentStyle::Rust)
        {
            let mod_cfgs = attrs
                .iter()
                .filter(|a| is_rust_cfg_attr(a))
                .map(|a| normalize_statement(a, true))
                .collect();
            mods.push((mod_name.to_owned(), end, mod_cfgs));
            attrs.clear();
            continue;
        }
        if trimmed.starts_with("#![") {
            let text = source[line_start..offset].trim().to_owned();
            let depth = bracket_delta(raw);
            if depth > 0 {
                active_attr = Some((text, depth, true));
            } else {
                push_rust_inner_cfg(&text, &mut crate_cfgs, &mut mods);
            }
            continue;
        }
        if trimmed.starts_with("#[") {
            let text = source[line_start..offset].trim().to_owned();
            let depth = bracket_delta(raw);
            if depth > 0 {
                active_attr = Some((text, depth, false));
            } else {
                attrs.push(text);
            }
            continue;
        }
        if trimmed.is_empty() {
            continue;
        }
        if let Some(name) = parse_rust_fn_name(trimmed) {
            if attrs.iter().any(|a| is_rust_test_attr(a)) {
                let skipped = attrs.iter().any(|a| is_rust_ignore_attr(a));
                let mut skip_conditions: Vec<String> = crate_cfgs.clone();
                skip_conditions.extend(mods.iter().flat_map(|(_, _, cfgs)| cfgs.iter().cloned()));
                skip_conditions.extend(
                    attrs
                        .iter()
                        .filter(|a| is_rust_cfg_attr(a))
                        .map(|a| normalize_statement(a, true)),
                );
                let mut expectations: Vec<String> = attrs
                    .iter()
                    .filter(|a| is_rust_should_panic_attr(a) || is_rust_param_attr(a))
                    .map(|a| normalize_statement(a, true))
                    .collect();
                if let Some(rel_brace) = source[line_start..].find('{')
                    && let Some(end) =
                        matching_brace(source, line_start + rel_brace, CommentStyle::Rust)
                {
                    let body = &source[line_start + rel_brace + 1..end - 1];
                    expectations.extend(collect_statements(body, true, false, is_rust_assertion));
                }
                let key = if mods.is_empty() {
                    name.to_owned()
                } else {
                    let prefix = mods
                        .iter()
                        .map(|(m, _, _)| m.as_str())
                        .collect::<Vec<_>>()
                        .join("::");
                    format!("{prefix}::{name}")
                };
                tests.push(ParsedTest {
                    key,
                    name: name.to_owned(),
                    line: cur_line,
                    skipped,
                    skip_conditions,
                    expectations,
                });
            }
            attrs.clear();
        } else if !trimmed.starts_with("//") {
            attrs.clear();
        }
    }
    tests
}

fn skip_ws_and_comments(source: &str, mut i: usize) -> usize {
    let bytes = source.as_bytes();
    while i < bytes.len() {
        if bytes[i].is_ascii_whitespace() {
            i += 1;
        } else if bytes[i] == b'/' && i + 1 < bytes.len() && bytes[i + 1] == b'/' {
            i += 2;
            while i < bytes.len() && bytes[i] != b'\n' {
                i += 1;
            }
        } else if bytes[i] == b'/' && i + 1 < bytes.len() && bytes[i + 1] == b'*' {
            i += 2;
            while i + 1 < bytes.len() && !(bytes[i] == b'*' && bytes[i + 1] == b'/') {
                i += 1;
            }
            i = (i + 2).min(bytes.len());
        } else {
            break;
        }
    }
    i
}

enum JsBody {
    Block(usize),
    Expr(usize, usize),
}

fn matching_paren(source: &str, open_paren: usize) -> Option<usize> {
    let bytes = source.as_bytes();
    let mut i = open_paren;
    let mut depth = 0i32;
    let mut quote: Option<u8> = None;
    let mut can_start_regex = true;
    while i < bytes.len() {
        let b = bytes[i];
        if let Some(q) = quote {
            if b == b'\\' {
                i = (i + 2).min(bytes.len());
                continue;
            }
            if b == q {
                quote = None;
                can_start_regex = false;
            }
            i += 1;
            continue;
        }
        match b {
            b'/' if i + 1 < bytes.len() && bytes[i + 1] == b'/' => {
                i += 2;
                while i < bytes.len() && bytes[i] != b'\n' {
                    i += 1;
                }
            }
            b'/' if i + 1 < bytes.len() && bytes[i + 1] == b'*' => {
                i += 2;
                while i + 1 < bytes.len() && !(bytes[i] == b'*' && bytes[i + 1] == b'/') {
                    i += 1;
                }
                i = (i + 2).min(bytes.len());
            }
            b'/' if can_start_regex => {
                if let Some(end) = skip_js_regex(bytes, i) {
                    i = end;
                    can_start_regex = false;
                } else {
                    i += 1;
                    can_start_regex = true;
                }
            }
            b'"' | b'\'' | b'`' => {
                quote = Some(b);
                i += 1;
            }
            b'(' => {
                depth += 1;
                i += 1;
                can_start_regex = true;
            }
            b')' => {
                depth -= 1;
                i += 1;
                can_start_regex = false;
                if depth == 0 {
                    return Some(i);
                }
            }
            b if b.is_ascii_alphabetic() || b == b'_' || b == b'$' => {
                let start = i;
                i += 1;
                while i < bytes.len()
                    && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_' || bytes[i] == b'$')
                {
                    i += 1;
                }
                can_start_regex = is_js_regex_keyword(&bytes[start..i]);
            }
            b if !b.is_ascii_whitespace() => {
                can_start_regex = js_token_allows_regex(b);
                i += 1;
            }
            _ => i += 1,
        }
    }
    None
}

fn find_js_callback_body(source: &str, start: usize) -> Option<JsBody> {
    let bytes = source.as_bytes();
    let mut i = start;
    let mut depth = 1i32;
    let mut quote: Option<u8> = None;
    let mut arrow_start: Option<usize> = None;
    let mut saw_function = false;
    let mut can_start_regex = false;
    while i < bytes.len() {
        let b = bytes[i];
        if let Some(q) = quote {
            if b == b'\\' {
                i = (i + 2).min(bytes.len());
                continue;
            }
            if b == q {
                quote = None;
                can_start_regex = false;
            }
            i += 1;
            continue;
        }
        match b {
            b'/' if i + 1 < bytes.len() && bytes[i + 1] == b'/' => {
                i += 2;
                while i < bytes.len() && bytes[i] != b'\n' {
                    i += 1;
                }
            }
            b'/' if i + 1 < bytes.len() && bytes[i + 1] == b'*' => {
                i += 2;
                while i + 1 < bytes.len() && !(bytes[i] == b'*' && bytes[i + 1] == b'/') {
                    i += 1;
                }
                i = (i + 2).min(bytes.len());
            }
            b'/' if can_start_regex => {
                if let Some(end) = skip_js_regex(bytes, i) {
                    i = end;
                    can_start_regex = false;
                } else {
                    i += 1;
                    can_start_regex = true;
                }
            }
            b'"' | b'\'' | b'`' => {
                quote = Some(b);
                i += 1;
            }
            b'=' if depth == 1
                && arrow_start.is_none()
                && i + 1 < bytes.len()
                && bytes[i + 1] == b'>' =>
            {
                arrow_start = Some(i + 2);
                i += 2;
                can_start_regex = true;
            }
            b'f' if depth == 1
                && arrow_start.is_none()
                && source[i..].starts_with("function")
                && !bytes
                    .get(i + 8)
                    .is_some_and(|c| c.is_ascii_alphanumeric() || *c == b'_') =>
            {
                saw_function = true;
                i += 8;
                can_start_regex = false;
            }
            b'(' => {
                depth += 1;
                i += 1;
                can_start_regex = true;
            }
            b')' => {
                depth -= 1;
                can_start_regex = false;
                if depth == 0 {
                    return arrow_start.map(|expr_start| JsBody::Expr(expr_start, i));
                }
                i += 1;
            }
            b'{' if depth == 1 => {
                if arrow_start.is_some() || saw_function {
                    return Some(JsBody::Block(i));
                }
                // Skip test options objects before the callback.
                i = matching_brace(source, i, CommentStyle::Js)?;
                can_start_regex = false;
            }
            b if b.is_ascii_alphabetic() || b == b'_' || b == b'$' => {
                let word_start = i;
                i += 1;
                while i < bytes.len()
                    && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_' || bytes[i] == b'$')
                {
                    i += 1;
                }
                can_start_regex = is_js_regex_keyword(&bytes[word_start..i]);
            }
            b if !b.is_ascii_whitespace() => {
                can_start_regex = js_token_allows_regex(b);
                i += 1;
            }
            _ => i += 1,
        }
    }
    None
}

struct JsCall {
    kind: &'static str,
    name: String,
    skipped: bool,
    only: bool,
    table: Option<String>,
    body: Option<JsBody>,
}

struct JsSuite {
    id: usize,
    name: String,
    skipped: bool,
    only: bool,
    table: Option<String>,
    end: usize,
}

fn parse_js_call(source: &str, line_start: usize, raw: &str) -> Option<JsCall> {
    let trimmed = strip_line_comment(raw).trim();
    const FORMS: &[(&str, &str, bool, bool, bool)] = &[
        ("test.describe.skip.each(", "describe", true, true, false),
        ("test.describe.only.each(", "describe", false, true, true),
        ("test.describe.each(", "describe", false, true, false),
        ("test.describe.serial.skip(", "describe", true, false, false),
        ("test.describe.serial.only(", "describe", false, false, true),
        ("test.describe.serial(", "describe", false, false, false),
        (
            "test.describe.parallel.skip(",
            "describe",
            true,
            false,
            false,
        ),
        (
            "test.describe.parallel.only(",
            "describe",
            false,
            false,
            true,
        ),
        ("test.describe.parallel(", "describe", false, false, false),
        ("test.describe.skip(", "describe", true, false, false),
        ("test.describe.only(", "describe", false, false, true),
        ("test.describe(", "describe", false, false, false),
        ("describe.skip.each(", "describe", true, true, false),
        ("describe.only.each(", "describe", false, true, true),
        ("xdescribe.each(", "describe", true, true, false),
        ("describe.each(", "describe", false, true, false),
        ("describe.skip(", "describe", true, false, false),
        ("describe.only(", "describe", false, false, true),
        ("xdescribe(", "describe", true, false, false),
        ("describe(", "describe", false, false, false),
        ("test.skip.each(", "test", true, true, false),
        ("test.only.each(", "test", false, true, true),
        ("it.skip.each(", "test", true, true, false),
        ("it.only.each(", "test", false, true, true),
        ("xtest.each(", "test", true, true, false),
        ("xit.each(", "test", true, true, false),
        ("test.each(", "test", false, true, false),
        ("it.each(", "test", false, true, false),
        ("test.skip(", "test", true, false, false),
        ("test.todo(", "test", true, false, false),
        ("it.skip(", "test", true, false, false),
        ("it.todo(", "test", true, false, false),
        ("xtest(", "test", true, false, false),
        ("xit(", "test", true, false, false),
        ("test.only(", "test", false, false, true),
        ("it.only(", "test", false, false, true),
        ("test(", "test", false, false, false),
        ("it(", "test", false, false, false),
    ];
    for (prefix, kind, skipped, is_each, only) in FORMS {
        if trimmed.starts_with(prefix) {
            let prefix_pos = raw.find(prefix)?;
            let mut after_open = line_start + prefix_pos + prefix.len();
            let mut table = None;
            if *is_each {
                let table_open = after_open - 1;
                let table_end = matching_paren(source, table_open)?;
                table = Some(normalize_js_statement(&source[table_open..table_end]));
                let call_open = skip_ws_and_comments(source, table_end);
                if source.as_bytes().get(call_open).copied() != Some(b'(') {
                    return None;
                }
                after_open = call_open + 1;
            }
            let name_start = skip_ws_and_comments(source, after_open);
            let bytes = source.as_bytes();
            let quote = bytes.get(name_start).copied()?;
            if !matches!(quote, b'"' | b'\'' | b'`') {
                return None;
            }
            let mut end = name_start + 1;
            while end < bytes.len() {
                if bytes[end] == b'\\' {
                    end = (end + 2).min(bytes.len());
                    continue;
                }
                if bytes[end] == quote {
                    break;
                }
                end += 1;
            }
            if end >= bytes.len() {
                return None;
            }
            let name = source[name_start + 1..end].to_owned();
            let body = find_js_callback_body(source, end + 1);
            return Some(JsCall {
                kind,
                name,
                skipped: *skipped,
                only: *only,
                table,
                body,
            });
        }
    }
    None
}

fn is_js_assertion(line: &str) -> bool {
    [
        "expect(",
        "expect.soft(",
        "expect.poll(",
        "assert(",
        "assert.",
        "assert_",
        ".should",
        "rejects",
        "resolves",
    ]
    .iter()
    .any(|token| line.contains(token))
}

fn js_next_stmt_end(body: &str, start: usize) -> usize {
    let bytes = body.as_bytes();
    let mut i = start;
    let mut depth = 0i32;
    let mut quote: Option<u8> = None;
    while i < bytes.len() {
        let b = bytes[i];
        if let Some(q) = quote {
            if b == b'\\' {
                i = (i + 2).min(bytes.len());
                continue;
            }
            if b == q {
                quote = None;
            }
            i += 1;
            continue;
        }
        match b {
            b'"' | b'\'' | b'`' => quote = Some(b),
            b'(' | b'[' | b'{' => depth += 1,
            b')' | b']' | b'}' if depth > 0 => depth -= 1,
            b';' | b'\n' if depth == 0 => return i + 1,
            _ => {}
        }
        i += 1;
    }
    bytes.len()
}

fn push_js_skip(
    guards: &[(String, usize)],
    raw_call: &str,
    unconditional: &mut bool,
    conditions: &mut Vec<String>,
    is_always_conditional: bool,
) {
    let norm = normalize_js_statement(raw_call);
    if !guards.is_empty() {
        let prefix = guards
            .iter()
            .map(|(c, _)| c.as_str())
            .collect::<Vec<_>>()
            .join(" && ");
        conditions.push(format!("{prefix} => {norm}"));
    } else if is_always_conditional {
        conditions.push(norm);
    } else {
        *unconditional = true;
    }
}

fn collect_js_skips(body: &str) -> (bool, Vec<String>) {
    let bytes = body.as_bytes();
    let mut i = 0usize;
    let mut unconditional = false;
    let mut conditions = Vec::new();
    let mut guards: Vec<(String, usize)> = Vec::new();
    let mut branch_preds: BTreeMap<usize, Vec<String>> = BTreeMap::new();
    let mut pending_else_if = false;
    let mut can_start_regex = true;
    while i < bytes.len() {
        while guards.last().is_some_and(|(_, end)| i >= *end) {
            guards.pop();
        }
        match bytes[i] {
            b'/' if can_start_regex => {
                if let Some(end) = skip_js_regex(bytes, i) {
                    i = end;
                    can_start_regex = false;
                } else {
                    i += 1;
                    can_start_regex = true;
                }
            }
            b'"' | b'\'' | b'`' => {
                let q = bytes[i];
                i += 1;
                while i < bytes.len() {
                    if bytes[i] == b'\\' {
                        i = (i + 2).min(bytes.len());
                        continue;
                    }
                    if bytes[i] == q {
                        i += 1;
                        break;
                    }
                    i += 1;
                }
                can_start_regex = false;
            }
            b if b.is_ascii_alphabetic() || b == b'_' || b == b'$' => {
                let prev_word = i > 0
                    && (bytes[i - 1].is_ascii_alphanumeric()
                        || bytes[i - 1] == b'_'
                        || bytes[i - 1] == b'$');
                if !prev_word {
                    if body[i..].starts_with("test.skip(") {
                        let open = i + "test.skip".len();
                        if let Some(end) = matching_paren(body, open) {
                            let args = body[open + 1..end - 1].trim();
                            push_js_skip(
                                &guards,
                                &body[i..end],
                                &mut unconditional,
                                &mut conditions,
                                !args.is_empty(),
                            );
                            branch_preds.remove(&guards.len());
                            i = end;
                            can_start_regex = false;
                            continue;
                        }
                    } else if body[i..].starts_with("t.skip(")
                        || body[i..].starts_with("this.skip(")
                    {
                        let open = i + body[i..].find('(').unwrap();
                        let end = matching_paren(body, open).unwrap_or(open + 1);
                        push_js_skip(
                            &guards,
                            &body[i..end],
                            &mut unconditional,
                            &mut conditions,
                            false,
                        );
                        branch_preds.remove(&guards.len());
                        i = end;
                        can_start_regex = false;
                        continue;
                    }
                }
                let start = i;
                i += 1;
                while i < bytes.len()
                    && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_' || bytes[i] == b'$')
                {
                    i += 1;
                }
                let word = &bytes[start..i];
                if !prev_word && word == b"if" {
                    let open = skip_ws_and_comments(body, i);
                    if bytes.get(open).copied() == Some(b'(')
                        && let Some(paren_end) = matching_paren(body, open)
                    {
                        let depth = guards.len();
                        branch_preds.retain(|&d, _| d <= depth);
                        let raw_cond =
                            format!("if {}", normalize_js_statement(&body[open..paren_end]));
                        let label = if pending_else_if {
                            pending_else_if = false;
                            let prev = branch_preds.entry(depth).or_default();
                            let out = if prev.is_empty() {
                                raw_cond.clone()
                            } else {
                                format!("not ({}) && {raw_cond}", prev.join(" || "))
                            };
                            prev.push(raw_cond);
                            out
                        } else {
                            branch_preds.insert(depth, vec![raw_cond.clone()]);
                            raw_cond
                        };
                        let after = skip_ws_and_comments(body, paren_end);
                        if bytes.get(after).copied() == Some(b'{')
                            && let Some(block_end) = matching_brace(body, after, CommentStyle::Js)
                        {
                            guards.push((label, block_end));
                            i = after + 1;
                        } else {
                            guards.push((label, js_next_stmt_end(body, after)));
                            i = after;
                        }
                        can_start_regex = true;
                        continue;
                    }
                } else if !prev_word && word == b"else" {
                    let after = skip_ws_and_comments(body, i);
                    if body[after..].starts_with("if")
                        && bytes
                            .get(after + 2)
                            .is_some_and(|c| c.is_ascii_whitespace() || *c == b'(')
                    {
                        pending_else_if = true;
                        i = after;
                        can_start_regex = true;
                        continue;
                    }
                    let depth = guards.len();
                    let prev = branch_preds.remove(&depth).unwrap_or_default();
                    let label = if prev.is_empty() {
                        "else".to_owned()
                    } else {
                        format!("not ({})", prev.join(" || "))
                    };
                    if bytes.get(after).copied() == Some(b'{')
                        && let Some(block_end) = matching_brace(body, after, CommentStyle::Js)
                    {
                        guards.push((label, block_end));
                        i = after + 1;
                    } else {
                        guards.push((label, js_next_stmt_end(body, after)));
                        i = after;
                    }
                    can_start_regex = true;
                    continue;
                }
                pending_else_if = false;
                if word != b"else" {
                    branch_preds.remove(&guards.len());
                }
                can_start_regex = is_js_regex_keyword(word);
            }
            b if !b.is_ascii_whitespace() => {
                if !matches!(b, b'}' | b';') {
                    pending_else_if = false;
                }
                can_start_regex = js_token_allows_regex(b);
                i += 1;
            }
            _ => i += 1,
        }
    }
    (unconditional, conditions)
}

fn parse_js(source: &str) -> Vec<ParsedTest> {
    let source = mask_comments(source, CommentStyle::Js, false);
    let source = source.as_str();
    let decl_source = mask_comments(source, CommentStyle::Js, true);
    let mut tests: Vec<(ParsedTest, bool, Vec<usize>)> = Vec::new();
    let mut suites: Vec<JsSuite> = Vec::new();
    let mut suite_skips: BTreeMap<usize, (bool, Vec<String>)> = BTreeMap::new();
    let mut next_suite_id = 0usize;
    let mut any_only = false;
    let mut module_skipped = false;
    let mut module_skip_conditions: Vec<String> = Vec::new();
    let mut in_test_end: Option<usize> = None;
    let mut offset = 0usize;
    for raw in decl_source.split_inclusive('\n') {
        let line_start = offset;
        offset += raw.len();
        if in_test_end.is_some_and(|end| line_start < end) {
            continue;
        }
        in_test_end = None;
        while suites.last().is_some_and(|s| line_start >= s.end) {
            suites.pop();
        }
        let Some(call) = parse_js_call(source, line_start, raw) else {
            let trimmed = strip_line_comment(raw).trim();
            if trimmed.starts_with("test.skip(")
                && let Some(prefix_pos) = raw.find("test.skip(")
            {
                let open = line_start + prefix_pos + "test.skip".len();
                if let Some(end) = matching_paren(source, open) {
                    let args = source[open + 1..end - 1].trim();
                    if args.is_empty() {
                        if let Some(suite) = suites.last() {
                            suite_skips.entry(suite.id).or_default().0 = true;
                        } else {
                            module_skipped = true;
                        }
                    } else {
                        let cond = normalize_js_statement(&source[line_start + prefix_pos..end]);
                        if let Some(suite) = suites.last() {
                            suite_skips.entry(suite.id).or_default().1.push(cond);
                        } else {
                            module_skip_conditions.push(cond);
                        }
                    }
                }
            }
            continue;
        };
        if call.only {
            any_only = true;
        }
        let parent_skipped = suites.iter().any(|s| s.skipped);
        let parent_only = suites.iter().any(|s| s.only);
        if call.kind == "describe" {
            if let Some(JsBody::Block(brace_pos)) = call.body
                && let Some(end) = matching_brace(source, brace_pos, CommentStyle::Js)
            {
                let id = next_suite_id;
                next_suite_id += 1;
                suites.push(JsSuite {
                    id,
                    name: call.name,
                    skipped: parent_skipped || call.skipped,
                    only: parent_only || call.only,
                    table: call.table,
                    end,
                });
            }
            continue;
        }
        let mut expectations: Vec<String> = suites.iter().filter_map(|s| s.table.clone()).collect();
        if let Some(table) = call.table {
            expectations.push(table);
        }
        let mut skip_conditions: Vec<String> = Vec::new();
        let mut body_skip = false;
        match call.body {
            Some(JsBody::Block(brace_pos)) => {
                if let Some(end) = matching_brace(source, brace_pos, CommentStyle::Js) {
                    in_test_end = Some(end);
                    let body = &source[brace_pos + 1..end - 1];
                    let (s, conds) = collect_js_skips(body);
                    body_skip = s;
                    skip_conditions.extend(conds);
                    expectations.extend(collect_statements(body, false, true, is_js_assertion));
                }
            }
            Some(JsBody::Expr(expr_start, expr_end)) => {
                in_test_end = Some(expr_end);
                let body = &source[expr_start..expr_end];
                let (s, conds) = collect_js_skips(body);
                body_skip = s;
                skip_conditions.extend(conds);
                expectations.extend(collect_statements(body, false, true, is_js_assertion));
            }
            None => {}
        }
        let key = if suites.is_empty() {
            call.name.clone()
        } else {
            let prefix = suites
                .iter()
                .map(|s| s.name.as_str())
                .collect::<Vec<_>>()
                .join("::");
            format!("{prefix}::{}", call.name)
        };
        let suite_ids: Vec<usize> = suites.iter().map(|s| s.id).collect();
        tests.push((
            ParsedTest {
                key,
                name: call.name,
                line: line_number(source, line_start),
                skipped: parent_skipped || call.skipped || body_skip,
                skip_conditions,
                expectations,
            },
            parent_only || call.only,
            suite_ids,
        ));
    }
    tests
        .into_iter()
        .map(|(mut test, only, suite_ids)| {
            let suite_skipped = suite_ids
                .iter()
                .any(|id| suite_skips.get(id).is_some_and(|(s, _)| *s));
            if module_skipped || suite_skipped || (any_only && !only) {
                test.skipped = true;
            }
            let mut merged = module_skip_conditions.clone();
            for id in suite_ids {
                if let Some((_, conds)) = suite_skips.get(&id) {
                    merged.extend(conds.iter().cloned());
                }
            }
            if !merged.is_empty() {
                merged.append(&mut test.skip_conditions);
                test.skip_conditions = merged;
            }
            test
        })
        .collect()
}

fn decorator_matches(line: &str, prefixes: &[&str]) -> bool {
    let trimmed = line.trim();
    prefixes.iter().any(|prefix| {
        trimmed
            .strip_prefix(prefix)
            .is_some_and(|rest| rest.is_empty() || rest.starts_with('(') || rest.starts_with(' '))
    })
}

fn is_python_skip_decorator(line: &str) -> bool {
    decorator_matches(line, &["@pytest.mark.skip", "@unittest.skip"])
}

fn is_python_conditional_skip_decorator(line: &str) -> bool {
    decorator_matches(
        line,
        &[
            "@pytest.mark.skipif",
            "@unittest.skipIf",
            "@unittest.skipUnless",
        ],
    )
}

fn is_python_parametrize_decorator(line: &str) -> bool {
    decorator_matches(line, &["@pytest.mark.parametrize"])
}

fn is_python_assertion(line: &str) -> bool {
    [
        "assert ",
        "assert(",
        "self.assert",
        "pytest.raises",
        "assertRaises",
    ]
    .iter()
    .any(|token| line.contains(token))
}

fn indent_of(line: &str) -> usize {
    line.bytes()
        .take_while(|b| matches!(b, b' ' | b'\t'))
        .count()
}

fn parse_python_fn_name(trimmed: &str) -> Option<&str> {
    let after = trimmed
        .strip_prefix("async def ")
        .or_else(|| trimmed.strip_prefix("def "))?
        .trim_start();
    let end = after.find('(')?;
    let name = after[..end].trim();
    name.starts_with("test_").then_some(name)
}

fn parse_python_class_name(trimmed: &str) -> Option<&str> {
    let after = trimmed.strip_prefix("class ")?.trim_start();
    let end = after
        .find(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
        .unwrap_or(after.len());
    (end > 0).then_some(&after[..end])
}

fn strip_hash_comment(line: &str) -> &str {
    let bytes = line.as_bytes();
    let mut quote: Option<u8> = None;
    let mut i = 0;
    while i < bytes.len() {
        let b = bytes[i];
        if let Some(q) = quote {
            if b == b'\\' {
                i += 2;
                continue;
            }
            if b == q {
                quote = None;
            }
        } else if matches!(b, b'"' | b'\'') {
            quote = Some(b);
        } else if b == b'#' {
            return &line[..i];
        }
        i += 1;
    }
    line
}

fn paren_delta(line: &str) -> i32 {
    let bytes = line.as_bytes();
    let mut quote: Option<u8> = None;
    let mut delta = 0i32;
    let mut i = 0;
    while i < bytes.len() {
        let b = bytes[i];
        if let Some(q) = quote {
            if b == b'\\' {
                i += 2;
                continue;
            }
            if b == q {
                quote = None;
            }
        } else if matches!(b, b'"' | b'\'') {
            quote = Some(b);
        } else if matches!(b, b'(' | b'[' | b'{') {
            delta += 1;
        } else if matches!(b, b')' | b']' | b'}') {
            delta -= 1;
        }
        i += 1;
    }
    delta
}

fn strip_python_strings(line: &str) -> String {
    let bytes = line.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'#' {
            break;
        }
        if matches!(bytes[i], b'"' | b'\'') {
            let q = bytes[i];
            if i + 2 < bytes.len() && bytes[i + 1] == q && bytes[i + 2] == q {
                i += 3;
                while i < bytes.len() {
                    if bytes[i] == b'\\' {
                        i = (i + 2).min(bytes.len());
                        continue;
                    }
                    if bytes[i] == q
                        && i + 2 < bytes.len()
                        && bytes[i + 1] == q
                        && bytes[i + 2] == q
                    {
                        i += 3;
                        break;
                    }
                    i += 1;
                }
            } else {
                i += 1;
                while i < bytes.len() {
                    if bytes[i] == b'\\' {
                        i = (i + 2).min(bytes.len());
                        continue;
                    }
                    if bytes[i] == q {
                        i += 1;
                        break;
                    }
                    i += 1;
                }
            }
            out.push(b' ');
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8(out).unwrap_or_default()
}

fn is_python_skip_call(code_only: &str) -> bool {
    code_only.contains("pytest.skip(")
        || code_only.contains("self.skipTest(")
        || code_only.contains("unittest.SkipTest")
}

fn find_python_colon(line: &str) -> Option<usize> {
    find_python_colon_at(line, 0)
}

fn find_python_colon_at(line: &str, start_depth: i32) -> Option<usize> {
    let bytes = line.as_bytes();
    let mut i = 0usize;
    let mut depth = start_depth;
    let mut quote: Option<u8> = None;
    while i < bytes.len() {
        let b = bytes[i];
        if let Some(q) = quote {
            if b == b'\\' {
                i = (i + 2).min(bytes.len());
                continue;
            }
            if b == q {
                quote = None;
            }
            i += 1;
            continue;
        }
        match b {
            b'"' | b'\'' => quote = Some(b),
            b'(' | b'[' | b'{' => depth += 1,
            b')' | b']' | b'}' => depth -= 1,
            b':' if depth == 0 => return Some(i),
            _ => {}
        }
        i += 1;
    }
    None
}

fn collect_python_body(body_lines: &[&str]) -> (bool, Vec<String>, Vec<String>) {
    let mut body_skip = false;
    let mut skip_conditions = Vec::new();
    let mut guards: Vec<(usize, String)> = Vec::new();
    let mut branch_preds: BTreeMap<usize, Vec<String>> = BTreeMap::new();
    let mut statements = Vec::new();
    let mut current = String::new();
    let mut depth = 0i32;
    let mut active = false;
    let mut in_triple: Option<u8> = None;
    for raw in body_lines {
        let prev_triple = in_triple;
        scan_triple_quote_delta(raw, &mut in_triple);
        if prev_triple.is_some() {
            if active {
                current.push('\n');
                current.push_str(raw);
                if in_triple.is_none() && depth <= 0 {
                    statements.push(normalize_statement(&current, false));
                    active = false;
                    current.clear();
                    depth = 0;
                }
            }
            continue;
        }
        let clean = strip_hash_comment(raw).trim();
        if clean.is_empty() {
            continue;
        }
        if !active {
            let line_indent = indent_of(raw);
            while guards.last().is_some_and(|(gi, _)| line_indent <= *gi) {
                guards.pop();
            }
            branch_preds.retain(|&gi, _| gi <= line_indent);
            let code_only = strip_python_strings(clean);
            let is_if = code_only.starts_with("if ");
            let is_elif = code_only.starts_with("elif ");
            let is_else = code_only.starts_with("else:") || code_only.starts_with("else ");
            if (is_if || is_elif || is_else)
                && let Some(code_colon) = find_python_colon(&code_only)
            {
                let raw_colon = find_python_colon(clean);
                let head_raw = raw_colon.map_or(clean, |pos| clean[..pos].trim());
                let raw_cond = normalize_statement(head_raw, false);
                let cond = if is_if {
                    branch_preds.insert(line_indent, vec![raw_cond.clone()]);
                    raw_cond
                } else if is_elif {
                    let prev = branch_preds.entry(line_indent).or_default();
                    let label = if prev.is_empty() {
                        raw_cond.clone()
                    } else {
                        format!("not ({}) && {raw_cond}", prev.join(" || "))
                    };
                    prev.push(raw_cond);
                    label
                } else {
                    let prev = branch_preds.remove(&line_indent).unwrap_or_default();
                    if prev.is_empty() {
                        "else".to_owned()
                    } else {
                        format!("not ({})", prev.join(" || "))
                    }
                };
                let tail_code = code_only[code_colon + 1..].trim();
                if tail_code.is_empty() {
                    guards.push((line_indent, cond));
                    continue;
                }
                if is_python_skip_call(tail_code) {
                    let mut parts: Vec<&str> = guards.iter().map(|(_, c)| c.as_str()).collect();
                    parts.push(&cond);
                    let tail_raw = raw_colon.map_or("", |pos| clean[pos + 1..].trim());
                    skip_conditions.push(format!(
                        "{} => {}",
                        parts.join(" && "),
                        normalize_statement(tail_raw, false)
                    ));
                }
                if !is_python_assertion(tail_code) {
                    continue;
                }
            } else {
                branch_preds.remove(&line_indent);
                if is_python_skip_call(&code_only) {
                    if guards.is_empty() {
                        body_skip = true;
                    } else {
                        let prefix = guards
                            .iter()
                            .map(|(_, c)| c.as_str())
                            .collect::<Vec<_>>()
                            .join(" && ");
                        skip_conditions
                            .push(format!("{prefix} => {}", normalize_statement(clean, false)));
                    }
                }
            }
            if !is_python_assertion(&code_only) {
                continue;
            }
            active = true;
            current.clear();
            depth = 0;
        }
        let continued = in_triple.is_none() && clean.ends_with('\\');
        let piece = if in_triple.is_none() {
            clean.strip_suffix('\\').unwrap_or(clean).trim()
        } else {
            clean
        };
        if !current.is_empty() && !piece.is_empty() {
            current.push(' ');
        }
        current.push_str(piece);
        if in_triple.is_none() {
            depth += paren_delta(piece);
        }
        if in_triple.is_none() && depth <= 0 && !continued {
            statements.push(normalize_statement(&current, false));
            active = false;
            current.clear();
            depth = 0;
        }
    }
    if active && !current.is_empty() {
        statements.push(normalize_statement(&current, false));
    }
    (body_skip, skip_conditions, statements)
}

fn scan_triple_quote_delta(line: &str, state: &mut Option<u8>) {
    let bytes = line.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        if let Some(q) = *state {
            if bytes[i] == b'\\' {
                i = (i + 2).min(bytes.len());
                continue;
            }
            if bytes[i] == q && i + 2 < bytes.len() && bytes[i + 1] == q && bytes[i + 2] == q {
                *state = None;
                i += 3;
                continue;
            }
            i += 1;
            continue;
        }
        match bytes[i] {
            b'#' => break,
            b'"' | b'\'' => {
                let q = bytes[i];
                if i + 2 < bytes.len() && bytes[i + 1] == q && bytes[i + 2] == q {
                    *state = Some(q);
                    i += 3;
                } else {
                    i += 1;
                    while i < bytes.len() {
                        if bytes[i] == b'\\' {
                            i = (i + 2).min(bytes.len());
                            continue;
                        }
                        if bytes[i] == q {
                            i += 1;
                            break;
                        }
                        i += 1;
                    }
                }
            }
            _ => i += 1,
        }
    }
}

struct PyClass {
    indent: usize,
    name: String,
    skipped: bool,
    skip_conditions: Vec<String>,
    expectations: Vec<String>,
}

fn apply_pytestmark(
    mark: &str,
    module_skipped: &mut bool,
    module_skip_conditions: &mut Vec<String>,
) {
    let norm = normalize_statement(mark, false);
    if norm.contains("pytest.mark.skip(")
        || norm.contains("pytest.mark.skip,")
        || norm.contains("pytest.mark.skip]")
        || norm.ends_with("pytest.mark.skip")
    {
        *module_skipped = true;
    }
    if norm.contains("pytest.mark.skipif") {
        module_skip_conditions.push(norm);
    }
}

fn split_python_semicolons(suite: &str) -> Vec<&str> {
    let bytes = suite.as_bytes();
    let mut out = Vec::new();
    let mut start = 0usize;
    let mut i = 0usize;
    let mut quote: Option<u8> = None;
    while i < bytes.len() {
        let b = bytes[i];
        if let Some(q) = quote {
            if b == b'\\' {
                i = (i + 2).min(bytes.len());
                continue;
            }
            if b == q {
                quote = None;
            }
            i += 1;
            continue;
        }
        match b {
            b'"' | b'\'' => quote = Some(b),
            b';' => {
                let piece = suite[start..i].trim();
                if !piece.is_empty() {
                    out.push(piece);
                }
                start = i + 1;
            }
            _ => {}
        }
        i += 1;
    }
    let tail = suite[start..].trim();
    if !tail.is_empty() {
        out.push(tail);
    }
    out
}

fn parse_python(source: &str) -> Vec<ParsedTest> {
    let lines: Vec<&str> = source.lines().collect();
    let mut tests = Vec::new();
    let mut decorators: Vec<String> = Vec::new();
    let mut active_decorator: Option<(String, i32)> = None;
    let mut active_pytestmark: Option<(String, i32)> = None;
    let mut module_skipped = false;
    let mut module_skip_conditions: Vec<String> = Vec::new();
    let mut classes: Vec<PyClass> = Vec::new();
    let mut in_triple: Option<u8> = None;
    for (idx, raw) in lines.iter().enumerate() {
        let prev_triple = in_triple;
        scan_triple_quote_delta(raw, &mut in_triple);
        if let Some((mut mark, mut depth)) = active_pytestmark.take() {
            let piece = if prev_triple.is_some() {
                raw.trim()
            } else {
                strip_hash_comment(raw).trim()
            };
            let continued = in_triple.is_none() && piece.ends_with('\\');
            let piece = if in_triple.is_none() {
                piece.strip_suffix('\\').unwrap_or(piece).trim()
            } else {
                piece
            };
            if !piece.is_empty() {
                if !mark.is_empty() {
                    mark.push(' ');
                }
                mark.push_str(piece);
                if prev_triple.is_none() && in_triple.is_none() {
                    depth += paren_delta(piece);
                }
            }
            if depth <= 0 && !continued && in_triple.is_none() {
                apply_pytestmark(&mark, &mut module_skipped, &mut module_skip_conditions);
            } else {
                active_pytestmark = Some((mark, depth));
            }
            continue;
        }
        if let Some((mut dec, mut depth)) = active_decorator.take() {
            let piece = if prev_triple.is_some() {
                raw.trim()
            } else {
                strip_hash_comment(raw).trim()
            };
            let continued = in_triple.is_none() && piece.ends_with('\\');
            let piece = if in_triple.is_none() {
                piece.strip_suffix('\\').unwrap_or(piece).trim()
            } else {
                piece
            };
            if !piece.is_empty() {
                if !dec.is_empty() {
                    dec.push(' ');
                }
                dec.push_str(piece);
                if prev_triple.is_none() && in_triple.is_none() {
                    depth += paren_delta(piece);
                }
            }
            if depth <= 0 && !continued && in_triple.is_none() {
                decorators.push(dec);
            } else {
                active_decorator = Some((dec, depth));
            }
            continue;
        }
        if prev_triple.is_some() {
            continue;
        }
        let trimmed = raw.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let indent = indent_of(raw);
        while classes.last().is_some_and(|c| indent <= c.indent) {
            classes.pop();
        }
        if indent == 0
            && classes.is_empty()
            && let Some(after) = trimmed.strip_prefix("pytestmark")
            && after.trim_start().starts_with('=')
        {
            let piece = strip_hash_comment(trimmed).trim();
            let continued = in_triple.is_none() && piece.ends_with('\\');
            let piece = if in_triple.is_none() {
                piece.strip_suffix('\\').unwrap_or(piece).trim()
            } else {
                piece
            };
            let depth = if in_triple.is_none() {
                paren_delta(piece)
            } else {
                0
            };
            if depth > 0 || continued || in_triple.is_some() {
                active_pytestmark = Some((piece.to_owned(), depth));
            } else {
                apply_pytestmark(piece, &mut module_skipped, &mut module_skip_conditions);
            }
            decorators.clear();
            continue;
        }
        if trimmed.starts_with('@') {
            let piece = strip_hash_comment(trimmed).trim();
            let continued = in_triple.is_none() && piece.ends_with('\\');
            let piece = if in_triple.is_none() {
                piece.strip_suffix('\\').unwrap_or(piece).trim()
            } else {
                piece
            };
            let depth = if in_triple.is_none() {
                paren_delta(piece)
            } else {
                0
            };
            if depth > 0 || continued || in_triple.is_some() {
                active_decorator = Some((piece.to_owned(), depth));
            } else {
                decorators.push(piece.to_owned());
            }
            continue;
        }
        if let Some(cls) = parse_python_class_name(trimmed) {
            let class_skipped = decorators.iter().any(|d| is_python_skip_decorator(d));
            let class_conditions: Vec<String> = decorators
                .iter()
                .filter(|d| is_python_conditional_skip_decorator(d))
                .map(|d| normalize_statement(d, false))
                .collect();
            let class_expectations: Vec<String> = decorators
                .iter()
                .filter(|d| is_python_parametrize_decorator(d))
                .map(|d| normalize_statement(d, false))
                .collect();
            classes.push(PyClass {
                indent,
                name: cls.to_owned(),
                skipped: class_skipped,
                skip_conditions: class_conditions,
                expectations: class_expectations,
            });
            decorators.clear();
            continue;
        }
        if let Some(name) = parse_python_fn_name(trimmed) {
            let skipped_dec = decorators.iter().any(|d| is_python_skip_decorator(d));
            let parent_skipped = classes.iter().any(|c| c.skipped);
            let mut skip_conditions: Vec<String> = classes
                .iter()
                .flat_map(|c| c.skip_conditions.iter().cloned())
                .collect();
            skip_conditions.extend(
                decorators
                    .iter()
                    .filter(|d| is_python_conditional_skip_decorator(d))
                    .map(|d| normalize_statement(d, false)),
            );
            let mut expectations: Vec<String> = classes
                .iter()
                .flat_map(|c| c.expectations.iter().cloned())
                .collect();
            expectations.extend(
                decorators
                    .iter()
                    .filter(|d| is_python_parametrize_decorator(d))
                    .map(|d| normalize_statement(d, false)),
            );
            let mut sig_idx = idx;
            let mut sig_clean = strip_hash_comment(trimmed);
            let mut prev_sig_depth = 0i32;
            let mut sig_depth = paren_delta(sig_clean);
            let mut sig_triple: Option<u8> = None;
            scan_triple_quote_delta(trimmed, &mut sig_triple);
            while (sig_depth > 0
                || sig_triple.is_some()
                || find_python_colon_at(sig_clean, prev_sig_depth).is_none())
                && sig_idx + 1 < lines.len()
            {
                sig_idx += 1;
                let sig_raw = lines[sig_idx];
                let prev_sig_triple = sig_triple;
                scan_triple_quote_delta(sig_raw, &mut sig_triple);
                if prev_sig_triple.is_some() {
                    sig_clean = "";
                    continue;
                }
                prev_sig_depth = sig_depth;
                sig_clean = strip_hash_comment(sig_raw).trim();
                sig_depth += paren_delta(sig_clean);
            }
            let mut body_lines = Vec::new();
            let inline_suite = find_python_colon_at(sig_clean, prev_sig_depth)
                .map(|pos| sig_clean[pos + 1..].trim())
                .unwrap_or("");
            if !inline_suite.is_empty() {
                body_lines.extend(split_python_semicolons(inline_suite));
            } else {
                let mut body_triple: Option<u8> = None;
                for next in &lines[sig_idx + 1..] {
                    let prev_body_triple = body_triple;
                    scan_triple_quote_delta(next, &mut body_triple);
                    if prev_body_triple.is_some() {
                        body_lines.push(*next);
                        continue;
                    }
                    let nt = next.trim();
                    if nt.is_empty() || nt.starts_with('#') {
                        continue;
                    }
                    if indent_of(next) <= indent {
                        break;
                    }
                    body_lines.push(*next);
                }
            }
            let (body_skip, body_skip_conditions, body_expectations) =
                collect_python_body(&body_lines);
            skip_conditions.extend(body_skip_conditions);
            expectations.extend(body_expectations);
            let key = if classes.is_empty() {
                name.to_owned()
            } else {
                let prefix = classes
                    .iter()
                    .map(|c| c.name.as_str())
                    .collect::<Vec<_>>()
                    .join("::");
                format!("{prefix}::{name}")
            };
            tests.push(ParsedTest {
                key,
                name: name.to_owned(),
                line: idx + 1,
                skipped: parent_skipped || skipped_dec || body_skip,
                skip_conditions,
                expectations,
            });
        }
        decorators.clear();
    }
    if module_skipped || !module_skip_conditions.is_empty() {
        for test in &mut tests {
            if module_skipped {
                test.skipped = true;
            }
            if !module_skip_conditions.is_empty() {
                let mut merged = module_skip_conditions.clone();
                merged.append(&mut test.skip_conditions);
                test.skip_conditions = merged;
            }
        }
    }
    tests
}

fn parse_go_fn_name(trimmed: &str) -> Option<&str> {
    let after = trimmed.strip_prefix("func ")?.trim_start();
    let end = after.find('(')?;
    let name = after[..end].trim();
    name.starts_with("Test").then_some(name)
}

fn is_go_assertion(line: &str) -> bool {
    ["t.Error", "t.Fatal", "t.Fail", "assert.", "require."]
        .iter()
        .any(|token| line.contains(token))
}

fn push_go_expectation(out: &mut Vec<String>, guards: &[(String, usize)], raw_stmt: &str) {
    let stmt = normalize_statement(raw_stmt, false);
    if guards.is_empty() {
        out.push(stmt);
    } else {
        let prefix = guards
            .iter()
            .map(|(c, _)| c.as_str())
            .collect::<Vec<_>>()
            .join(" && ");
        out.push(format!("{prefix} => {stmt}"));
    }
}

fn is_go_skip(line: &str) -> bool {
    ["t.Skip(", "t.Skipf(", "t.SkipNow()"]
        .iter()
        .any(|token| line.contains(token))
}

fn scan_go_backtick(line: &str, in_backtick: &mut bool) {
    let bytes = line.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        if *in_backtick {
            if bytes[i] == b'`' {
                *in_backtick = false;
            }
            i += 1;
            continue;
        }
        match bytes[i] {
            b'`' => {
                *in_backtick = true;
                i += 1;
            }
            b'"' | b'\'' => {
                let q = bytes[i];
                i += 1;
                while i < bytes.len() {
                    if bytes[i] == b'\\' {
                        i = (i + 2).min(bytes.len());
                        continue;
                    }
                    if bytes[i] == q {
                        i += 1;
                        break;
                    }
                    i += 1;
                }
            }
            _ => i += 1,
        }
    }
}

fn matching_bracket(src: &str, open: usize) -> Option<usize> {
    let bytes = src.as_bytes();
    if bytes.get(open) != Some(&b'[') {
        return None;
    }
    let mut depth = 0i32;
    for (i, &b) in bytes[open..].iter().enumerate() {
        match b {
            b'[' => depth += 1,
            b']' => {
                depth -= 1;
                if depth == 0 {
                    return Some(open + i + 1);
                }
            }
            _ => {}
        }
    }
    None
}

fn find_go_table_span(
    decl_body: &str,
    body: &str,
    raw: &str,
    line_start: usize,
) -> Option<(usize, usize)> {
    let clean = strip_line_comment(raw).trim();
    if clean.starts_with("return ") || clean.starts_with("switch ") || clean.starts_with("select ")
    {
        return None;
    }
    let lead = raw.len() - raw.trim_start().len();
    let (stmt_rel, rhs_rel) = if clean.starts_with("for ") {
        let pos = raw.find(" range ")?;
        let after = pos + " range ".len();
        let ws = raw[after..].len() - raw[after..].trim_start().len();
        (after + ws, after + ws)
    } else {
        let bytes = raw.as_bytes();
        let mut eq_end = None;
        for i in 0..bytes.len() {
            if bytes[i] == b':' && bytes.get(i + 1) == Some(&b'=') {
                eq_end = Some(i + 2);
                break;
            }
            if bytes[i] == b'='
                && bytes.get(i + 1) != Some(&b'=')
                && (i == 0 || !matches!(bytes[i - 1], b'!' | b'<' | b'>' | b'='))
            {
                eq_end = Some(i + 1);
                break;
            }
        }
        let after = eq_end?;
        let ws = raw[after..].len() - raw[after..].trim_start().len();
        (lead, after + ws)
    };
    let abs_rhs = line_start + rhs_rel;
    let end = go_composite_literal_end(decl_body, body, abs_rhs)?;
    Some((line_start + stmt_rel, end))
}

fn go_composite_literal_end(decl_body: &str, body: &str, rhs_start: usize) -> Option<usize> {
    let bytes = decl_body.as_bytes();
    let mut i = rhs_start;
    if bytes.get(i) == Some(&b'[') {
        i = matching_bracket(decl_body, i)?;
    } else if bytes.get(i..).is_some_and(|s| s.starts_with(b"map[")) {
        i = matching_bracket(decl_body, i + 3)?;
    } else {
        return None;
    }
    loop {
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if bytes.get(i) == Some(&b'[') {
            i = matching_bracket(decl_body, i)?;
        } else if bytes.get(i) == Some(&b'*') {
            i += 1;
        } else if bytes.get(i..).is_some_and(|s| s.starts_with(b"map[")) {
            i = matching_bracket(decl_body, i + 3)?;
        } else if (bytes.get(i..).is_some_and(|s| s.starts_with(b"struct"))
            && bytes
                .get(i + 6)
                .is_none_or(|b| !b.is_ascii_alphanumeric() && *b != b'_'))
            || (bytes.get(i..).is_some_and(|s| s.starts_with(b"interface"))
                && bytes
                    .get(i + 9)
                    .is_none_or(|b| !b.is_ascii_alphanumeric() && *b != b'_'))
        {
            let kw_len = if bytes[i] == b's' { 6 } else { 9 };
            i += kw_len;
            while i < bytes.len() && bytes[i].is_ascii_whitespace() {
                i += 1;
            }
            if bytes.get(i) != Some(&b'{') {
                return None;
            }
            i = matching_brace(body, i, CommentStyle::Go)?;
            break;
        } else {
            while i < bytes.len()
                && (bytes[i].is_ascii_alphanumeric() || matches!(bytes[i], b'_' | b'.'))
            {
                i += 1;
            }
            break;
        }
    }
    while i < bytes.len() && bytes[i].is_ascii_whitespace() {
        i += 1;
    }
    if bytes.get(i) != Some(&b'{') {
        return None;
    }
    matching_brace(body, i, CommentStyle::Go)
}

fn collect_go_body(body: &str) -> (bool, Vec<String>, Vec<String>) {
    let decl_body = mask_comments(body, CommentStyle::Go, true);
    let mut unconditional_skip = false;
    let mut skip_conditions = Vec::new();
    let mut expectations = Vec::new();
    let mut guards: Vec<(String, usize)> = Vec::new();
    let mut branch_preds: BTreeMap<usize, Vec<String>> = BTreeMap::new();
    let mut pending_if: Option<(String, bool, bool)> = None;
    let mut active_stmt: Option<(String, bool)> = None;
    let mut skip_table_until: Option<usize> = None;
    let mut paren_depth = 0i32;
    let mut in_backtick = false;
    let mut offset = 0usize;
    for raw in decl_body.split_inclusive('\n') {
        let line_start = offset;
        offset += raw.len();
        let orig_raw = &body[line_start..offset];
        let prev_backtick = in_backtick;
        scan_go_backtick(orig_raw, &mut in_backtick);
        while guards.last().is_some_and(|(_, end)| line_start >= *end) {
            guards.pop();
        }
        if let Some(end) = skip_table_until {
            if line_start < end {
                if offset > end {
                    skip_table_until = None;
                }
                continue;
            }
            skip_table_until = None;
        }
        let orig_line = orig_raw.strip_suffix('\n').unwrap_or(orig_raw);
        let orig_clean = strip_line_comment(orig_line).trim();
        let clean = strip_line_comment(raw).trim();
        if let Some((mut stmt, is_skip)) = active_stmt.take() {
            if prev_backtick {
                stmt.push('\n');
                stmt.push_str(orig_line);
            } else if !orig_clean.is_empty() {
                if !stmt.is_empty() {
                    stmt.push(' ');
                }
                stmt.push_str(orig_clean);
            }
            if !in_backtick {
                paren_depth += paren_delta(clean);
            }
            if !in_backtick && paren_depth <= 0 {
                if is_skip {
                    if guards.is_empty() {
                        unconditional_skip = true;
                    } else {
                        push_go_expectation(&mut skip_conditions, &guards, &stmt);
                    }
                } else {
                    push_go_expectation(&mut expectations, &guards, &stmt);
                }
                paren_depth = 0;
            } else {
                active_stmt = Some((stmt, is_skip));
            }
            continue;
        }
        if prev_backtick || clean.is_empty() {
            continue;
        }
        let after_close = clean
            .strip_prefix('}')
            .map(str::trim_start)
            .unwrap_or(clean);
        let orig_after_close = orig_clean
            .strip_prefix('}')
            .map(str::trim_start)
            .unwrap_or(orig_clean);
        let close_end = line_start + (raw.len() - raw.trim_start().len()) + 1;
        if clean.starts_with('}') && guards.last().is_some_and(|(_, end)| close_end == *end) {
            guards.pop();
        }
        let is_if_head = after_close.starts_with("if ");
        let is_else_if_head = after_close.starts_with("else if ");
        let is_else_head = !is_else_if_head
            && (after_close == "else"
                || after_close.starts_with("else ")
                || after_close.starts_with("else{"));
        let is_if_start = is_if_head || is_else_if_head || is_else_head || pending_if.is_some();
        if is_if_start {
            let (mut combined, cur_else_if, cur_else) = pending_if
                .take()
                .unwrap_or_else(|| (String::new(), is_else_if_head, is_else_head));
            if !combined.is_empty() {
                combined.push(' ');
            }
            let head = after_close.strip_prefix("else ").unwrap_or(after_close);
            let orig_head = orig_after_close
                .strip_prefix("else ")
                .unwrap_or(orig_after_close);
            if let Some(brace_pos) = head.find('{') {
                let raw_part = if cur_else {
                    ""
                } else {
                    orig_head[..brace_pos].trim()
                };
                if !raw_part.is_empty() {
                    combined.push_str(raw_part);
                }
                let depth = guards.len();
                branch_preds.retain(|&d, _| d <= depth);
                let cond = if cur_else {
                    let prev = branch_preds.remove(&depth).unwrap_or_default();
                    if prev.is_empty() {
                        "else".to_owned()
                    } else {
                        format!("not ({})", prev.join(" || "))
                    }
                } else if cur_else_if {
                    let raw_cond = normalize_statement(&combined, false);
                    let prev = branch_preds.entry(depth).or_default();
                    let label = if prev.is_empty() {
                        raw_cond.clone()
                    } else {
                        format!("not ({}) && {raw_cond}", prev.join(" || "))
                    };
                    prev.push(raw_cond);
                    label
                } else {
                    let raw_cond = normalize_statement(&combined, false);
                    branch_preds.insert(depth, vec![raw_cond.clone()]);
                    raw_cond
                };
                let after_brace = head[brace_pos + 1..].trim();
                let is_single_line = after_brace.ends_with('}');
                if is_single_line {
                    let inner = after_brace.trim_end_matches('}').trim();
                    let orig_inner = orig_head[brace_pos + 1..]
                        .trim()
                        .trim_end_matches('}')
                        .trim();
                    let mut parts: Vec<&str> = guards.iter().map(|(c, _)| c.as_str()).collect();
                    parts.push(&cond);
                    if is_go_skip(inner) {
                        skip_conditions.push(format!(
                            "{} => {}",
                            parts.join(" && "),
                            normalize_statement(orig_inner, false)
                        ));
                    }
                    if is_go_assertion(inner) {
                        expectations.push(format!(
                            "{} => {}",
                            parts.join(" && "),
                            normalize_statement(orig_inner, false)
                        ));
                    }
                } else if let Some(rel_brace) = raw.find('{')
                    && let Some(end) =
                        matching_brace(body, line_start + rel_brace, CommentStyle::Go)
                {
                    guards.push((cond, end));
                }
            } else {
                combined.push_str(orig_head);
                pending_if = Some((combined, cur_else_if, cur_else));
            }
            continue;
        }
        branch_preds.remove(&guards.len());
        if is_go_skip(clean) {
            let delta = paren_delta(clean);
            if delta > 0 || in_backtick {
                active_stmt = Some((orig_clean.to_owned(), true));
                paren_depth = delta;
            } else if guards.is_empty() {
                unconditional_skip = true;
            } else {
                push_go_expectation(&mut skip_conditions, &guards, orig_clean);
            }
        } else if is_go_assertion(clean) {
            let delta = paren_delta(clean);
            if delta > 0 || in_backtick {
                active_stmt = Some((orig_clean.to_owned(), false));
                paren_depth = delta;
            } else {
                push_go_expectation(&mut expectations, &guards, orig_clean);
            }
        } else if let Some((tbl_start, tbl_end)) =
            find_go_table_span(&decl_body, body, raw, line_start)
        {
            push_go_expectation(&mut expectations, &guards, &body[tbl_start..tbl_end]);
            if tbl_end > offset {
                skip_table_until = Some(tbl_end);
            }
        }
    }
    if let Some((stmt, is_skip)) = active_stmt {
        if is_skip {
            if guards.is_empty() {
                unconditional_skip = true;
            } else {
                push_go_expectation(&mut skip_conditions, &guards, &stmt);
            }
        } else {
            push_go_expectation(&mut expectations, &guards, &stmt);
        }
    }
    (unconditional_skip, skip_conditions, expectations)
}

fn parse_go(source: &str) -> Vec<ParsedTest> {
    let source = mask_comments(source, CommentStyle::Go, false);
    let source = source.as_str();
    let decl_source = mask_comments(source, CommentStyle::Go, true);
    let mut tests = Vec::new();
    let mut offset = 0usize;
    for raw in decl_source.split_inclusive('\n') {
        let line_start = offset;
        offset += raw.len();
        let trimmed = strip_line_comment(raw).trim();
        let Some(name) = parse_go_fn_name(trimmed) else {
            continue;
        };
        let mut skipped = false;
        let mut skip_conditions = Vec::new();
        let mut expectations = Vec::new();
        if let Some(rel_brace) = raw.find('{')
            && let Some(end) = matching_brace(source, line_start + rel_brace, CommentStyle::Go)
        {
            let body = &source[line_start + rel_brace + 1..end - 1];
            (skipped, skip_conditions, expectations) = collect_go_body(body);
        }
        tests.push(ParsedTest {
            key: name.to_owned(),
            name: name.to_owned(),
            line: line_number(source, line_start),
            skipped,
            skip_conditions,
            expectations,
        });
    }
    tests
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rust_reports_removed_skipped_and_changed_tests_but_not_new_ones() {
        let base = r#"
#[cfg(test)]
mod tests {
    #[test]
    fn kept() {
        assert_eq!(1 + 1, 2);
    }

    #[test]
    fn removed_case() {
        assert_eq!(2 + 2, 4);
    }

    #[test]
    fn skipped_case() {
        assert!(true);
    }

    #[test]
    fn changed_case() {
        assert_eq!(sum(1, 2), 3);
    }
}
"#;
        let head = r#"
#[cfg(test)]
mod tests {
    #[test]
    fn kept() {
        assert_eq!(
            1 + 1,
            2
        );
    }

    #[test]
    #[ignore = "flaky on ci"]
    fn skipped_case() {
        assert!(true);
    }

    #[test]
    fn changed_case() {
        assert_eq!(sum(1, 2), 4);
    }

    #[test]
    fn new_case() {
        assert_eq!(3 + 3, 6);
    }
}
"#;
        let memo = "result: done\nstands: Updated math tests.\nnext: Review.\n\n\
            removed_case: replaced by integration suite.\n\
            skipped_case: waiting for fixture update.\n\
            changed_case: rounding changed from 3 to 4.\n";
        let got = diff_file("src/math.rs", base, head, Some(memo));
        assert_eq!(
            got,
            vec![
                ChangedTest {
                    change: TestChangeKind::Removed,
                    location: "src/math.rs:10".into(),
                    test: "tests::removed_case".into(),
                    reason: Some("removed_case: replaced by integration suite.".into()),
                },
                ChangedTest {
                    change: TestChangeKind::Skipped,
                    location: "src/math.rs:14".into(),
                    test: "tests::skipped_case".into(),
                    reason: Some("skipped_case: waiting for fixture update.".into()),
                },
                ChangedTest {
                    change: TestChangeKind::ExpectationChanged,
                    location: "src/math.rs:19".into(),
                    test: "tests::changed_case".into(),
                    reason: Some("changed_case: rounding changed from 3 to 4.".into()),
                },
            ]
        );
        let serialized = serde_json::to_string(&got).unwrap();
        assert!(!serialized.contains("weak"), "{serialized}");
    }

    #[test]
    fn js_python_and_go_skip_new_tests_and_catch_edits() {
        let js_base = "describe('suite', () => {\n  it('old', () => {\n    expect(1).toBe(1);\n  });\n  it('keep', () => {\n    expect(2).toBe(2);\n  });\n});\n";
        let js_head = "describe('suite', () => {\n  it.skip('old', () => {\n    expect(1).toBe(1);\n  });\n  it('keep', () => {\n    expect(2).toBe(2);\n  });\n  it('added', () => {\n    expect(3).toBe(3);\n  });\n});\n";
        let js = diff_file("app.test.ts", js_base, js_head, None);
        assert_eq!(js.len(), 1);
        assert_eq!(js[0].change, TestChangeKind::Skipped);
        assert_eq!(js[0].test, "suite::old");

        let py_base =
            "def test_old():\n    assert total == 1\n\ndef test_gone():\n    assert True\n";
        let py_head =
            "def test_old():\n    assert total == 2\n\ndef test_new():\n    assert True\n";
        let py = diff_file("test_math.py", py_base, py_head, None);
        assert_eq!(py.len(), 2);
        assert_eq!(py[0].change, TestChangeKind::ExpectationChanged);
        assert_eq!(py[1].change, TestChangeKind::Removed);

        let go_base = "func TestOld(t *testing.T) {\n\tt.Fatal(\"boom\")\n}\n";
        let go_head = "func TestOld(t *testing.T) {\n\tt.Skip(\"later\")\n\tt.Fatal(\"boom\")\n}\nfunc TestNew(t *testing.T) {\n\tt.Fatal(\"x\")\n}\n";
        let go = diff_file("math_test.go", go_base, go_head, None);
        assert_eq!(go.len(), 1);
        assert_eq!(go[0].change, TestChangeKind::Skipped);
        assert_eq!(go[0].test, "TestOld");

        let life_base = "#[test]\nfn life() {\n    assert_eq!(x as &'a str, \"a  b\");\n}\n";
        let life_head = "#[test]\nfn life() {\n    assert_eq!(\n        x as &'a str,\n        \"a  b\"\n    );\n}\n";
        assert!(diff_file("life.rs", life_base, life_head, None).is_empty());
    }

    #[test]
    fn adjacent_rust_mods_multiline_python_and_go_predicates_are_tracked() {
        let mods_base = "mod first {\n    #[test]\n    fn a() { assert_eq!(1, 1); }\n}\nmod second {\n    #[test]\n    fn b() { assert_eq!(2, 2); }\n}\n";
        let mods_head = "mod second {\n    #[test]\n    fn b() { assert_eq!(2, 2); }\n}\n";
        let mods = diff_file("mods.rs", mods_base, mods_head, None);
        assert_eq!(mods.len(), 1);
        assert_eq!(mods[0].change, TestChangeKind::Removed);
        assert_eq!(mods[0].test, "first::a");

        let py_base = "def test_multi():\n    assert value == (\n        1\n    )\n";
        let py_head = "def test_multi():\n    assert value == (\n        2\n    )\n";
        let py = diff_file("test_multi.py", py_base, py_head, None);
        assert_eq!(py.len(), 1);
        assert_eq!(py[0].change, TestChangeKind::ExpectationChanged);

        let go_base = "func TestPred(t *testing.T) {\n\tif got != 1 {\n\t\tt.Fatal(got)\n\t}\n\tif single != 1 { t.Fatal(single) }\n}\n";
        let go_head = "func TestPred(t *testing.T) {\n\tif got != 2 {\n\t\tt.Fatal(got)\n\t}\n\tif single != 1 { t.Fatal(single) }\n}\n";
        let go = diff_file("pred_test.go", go_base, go_head, None);
        assert_eq!(go.len(), 1);
        assert_eq!(go[0].change, TestChangeKind::ExpectationChanged);
        let go_single_head = "func TestPred(t *testing.T) {\n\tif got != 1 {\n\t\tt.Fatal(got)\n\t}\n\tif single != 2 { t.Fatal(single) }\n}\n";
        let go_single = diff_file("pred_test.go", go_base, go_single_head, None);
        assert_eq!(go_single.len(), 1);
        assert_eq!(go_single[0].change, TestChangeKind::ExpectationChanged);
    }

    #[test]
    fn multiline_go_assertions_multiline_js_calls_and_python_class_skip_are_tracked() {
        let go_base =
            "func TestMulti(t *testing.T) {\n\trequire.Equal(t,\n\t\t1,\n\t\tgot,\n\t)\n}\n";
        let go_head =
            "func TestMulti(t *testing.T) {\n\trequire.Equal(t,\n\t\t2,\n\t\tgot,\n\t)\n}\n";
        let go = diff_file("multi_test.go", go_base, go_head, None);
        assert_eq!(go.len(), 1);
        assert_eq!(go[0].change, TestChangeKind::ExpectationChanged);

        let js_base = "test('one', () => {\n  expect(1).toBe(1);\n});\n";
        let js_reformatted = "test(\n  'one',\n  () => {\n    expect(1).toBe(1);\n  }\n);\n";
        assert!(diff_file("app.test.ts", js_base, js_reformatted, None).is_empty());
        let js_changed = "test(\n  'one',\n  () => {\n    expect(1).toBe(2);\n  }\n);\n";
        let js = diff_file("app.test.ts", js_reformatted, js_changed, None);
        assert_eq!(js.len(), 1);
        assert_eq!(js[0].change, TestChangeKind::ExpectationChanged);
        assert_eq!(js[0].test, "one");

        let py_base = "class TestSuite:\n    def test_one(self):\n        assert 1 == 1\n";
        let py_head = "@pytest.mark.skip(reason='later')\nclass TestSuite:\n    def test_one(self):\n        assert 1 == 1\n";
        let py = diff_file("test_suite.py", py_base, py_head, None);
        assert_eq!(py.len(), 1);
        assert_eq!(py[0].change, TestChangeKind::Skipped);
        assert_eq!(py[0].test, "TestSuite::test_one");
    }

    #[test]
    fn utf8_reasons_chained_js_matchers_and_single_quoted_whitespace_are_safe() {
        let base = "test('é', () => {\n  expect(actual).toBe('hello  world');\n});\n";
        let head = "test('é', () => {\n  expect(actual).toBe('hello world');\n});\n";
        let got = diff_file("utf8.test.ts", base, head, Some("café changed"));
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].change, TestChangeKind::ExpectationChanged);
        assert_eq!(got[0].reason, None);

        let chain_base = "test('chain', () => {\n  expect(actual)\n    .toBe(1);\n});\n";
        let chain_head = "test('chain', () => {\n  expect(actual)\n    .toBe(2);\n});\n";
        let chained = diff_file("chain.test.ts", chain_base, chain_head, None);
        assert_eq!(chained.len(), 1);
        assert_eq!(chained[0].change, TestChangeKind::ExpectationChanged);

        let py_base = "def test_ws():\n    assert actual == 'hello  world'\n";
        let py_head = "def test_ws():\n    assert actual == 'hello world'\n";
        let py = diff_file("test_ws.py", py_base, py_head, None);
        assert_eq!(py.len(), 1);
        assert_eq!(py[0].change, TestChangeKind::ExpectationChanged);
    }

    #[test]
    fn js_each_and_expression_callbacks_are_tracked() {
        let each_base = "test.each([1, 2])('case %s', (n) => {\n  expect(n).toBe(1);\n});\n";
        let each_changed = "test.each([1, 2])('case %s', (n) => {\n  expect(n).toBe(2);\n});\n";
        let changed = diff_file("each.test.ts", each_base, each_changed, None);
        assert_eq!(changed.len(), 1);
        assert_eq!(changed[0].change, TestChangeKind::ExpectationChanged);
        let removed = diff_file("each.test.ts", each_base, "", None);
        assert_eq!(removed.len(), 1);
        assert_eq!(removed[0].change, TestChangeKind::Removed);
        let skipped = diff_file(
            "each.test.ts",
            each_base,
            "test.skip.each([1, 2])('case %s', (n) => {\n  expect(n).toBe(1);\n});\n",
            None,
        );
        assert_eq!(skipped.len(), 1);
        assert_eq!(skipped[0].change, TestChangeKind::Skipped);

        let expr_base = "test('one', () => expect(actual).toBe(1));\n";
        let expr_head = "test('one', () => expect(actual).toBe(2));\n";
        let expr = diff_file("expr.test.ts", expr_base, expr_head, None);
        assert_eq!(expr.len(), 1);
        assert_eq!(expr[0].change, TestChangeKind::ExpectationChanged);
        assert_eq!(expr[0].test, "one");
    }

    #[test]
    fn block_commented_rust_tests_and_python_skipif_changes_are_tracked() {
        let rs_base = "#[test]\nfn commented_out() {\n    assert_eq!(1, 1);\n}\n";
        let rs_head = "/*\n#[test]\nfn commented_out() {\n    assert_eq!(1, 1);\n}\n*/\n";
        let rs = diff_file("blocked.rs", rs_base, rs_head, None);
        assert_eq!(rs.len(), 1);
        assert_eq!(rs[0].change, TestChangeKind::Removed);
        assert_eq!(rs[0].test, "commented_out");

        let py_base =
            "@pytest.mark.skipif(False, reason='later')\ndef test_cond():\n    assert 1 == 1\n";
        let py_head =
            "@pytest.mark.skipif(True, reason='later')\ndef test_cond():\n    assert 1 == 1\n";
        let py = diff_file("test_cond.py", py_base, py_head, None);
        assert_eq!(py.len(), 1);
        assert_eq!(py[0].change, TestChangeKind::Skipped);
        assert_eq!(py[0].test, "test_cond");
        assert!(
            diff_file(
                "test_cond.py",
                py_head,
                "def test_cond():\n    assert 1 == 1\n",
                None
            )
            .is_empty()
        );
    }

    #[test]
    fn block_commented_js_go_tests_only_exclusion_and_trailing_commas() {
        let js_base = "test('kept', () => {\n  expect(1).toBe(1);\n});\ntest('gone', () => {\n  expect(2).toBe(2);\n});\n";
        let js_commented = "test('kept', () => {\n  expect(1).toBe(1);\n});\n/*\ntest('gone', () => {\n  expect(2).toBe(2);\n});\n*/\n";
        let js = diff_file("comment.test.ts", js_base, js_commented, None);
        assert_eq!(js.len(), 1);
        assert_eq!(js[0].change, TestChangeKind::Removed);
        assert_eq!(js[0].test, "gone");

        let go_base = "func TestGone(t *testing.T) {\n\tt.Fatal(\"boom\")\n}\n";
        let go_commented = "/*\nfunc TestGone(t *testing.T) {\n\tt.Fatal(\"boom\")\n}\n*/\n";
        let go = diff_file("comment_test.go", go_base, go_commented, None);
        assert_eq!(go.len(), 1);
        assert_eq!(go[0].change, TestChangeKind::Removed);
        assert_eq!(go[0].test, "TestGone");

        let go_raw_base = "func TestRaw(t *testing.T) {\n\tassert.Equal(t, `\\`, got)\n}\nfunc TestAfter(t *testing.T) {\n\tt.Fatal(\"boom\")\n}\n";
        let go_raw_head = "func TestRaw(t *testing.T) {\n\tassert.Equal(t, `\\`, got)\n}\n/*\nfunc TestAfter(t *testing.T) {\n\tt.Fatal(\"boom\")\n}\n*/\n";
        let go_raw = diff_file("raw_test.go", go_raw_base, go_raw_head, None);
        assert_eq!(go_raw.len(), 1);
        assert_eq!(go_raw[0].change, TestChangeKind::Removed);
        assert_eq!(go_raw[0].test, "TestAfter");

        let only_head = "test.only('kept', () => {\n  expect(1).toBe(1);\n});\ntest('gone', () => {\n  expect(2).toBe(2);\n});\n";
        let only = diff_file("only.test.ts", js_base, only_head, None);
        assert_eq!(only.len(), 1);
        assert_eq!(only[0].change, TestChangeKind::Skipped);
        assert_eq!(only[0].test, "gone");

        let suite_base = "describe('a', () => {\n  it('one', () => {\n    expect(1).toBe(1);\n  });\n});\ndescribe('b', () => {\n  it('two', () => {\n    expect(2).toBe(2);\n  });\n});\n";
        let suite_head = "describe.only('a', () => {\n  it('one', () => {\n    expect(1).toBe(1);\n  });\n});\ndescribe('b', () => {\n  it('two', () => {\n    expect(2).toBe(2);\n  });\n});\n";
        let suite = diff_file("suite.test.ts", suite_base, suite_head, None);
        assert_eq!(suite.len(), 1);
        assert_eq!(suite[0].change, TestChangeKind::Skipped);
        assert_eq!(suite[0].test, "b::two");

        let comma_base = "#[test]\nfn comma() {\n    assert_eq!(actual, expected);\n}\n";
        let comma_head = "#[test]\nfn comma() {\n    assert_eq!(\n        actual,\n        expected,\n    );\n}\n";
        assert!(diff_file("comma.rs", comma_base, comma_head, None).is_empty());

        let str_base = "#[test]\nfn quoted() {\n    assert_eq!(actual, \"a,)\");\n}\n";
        let str_head = "#[test]\nfn quoted() {\n    assert_eq!(actual, \"a)\");\n}\n";
        let str_diff = diff_file("quoted.rs", str_base, str_head, None);
        assert_eq!(str_diff.len(), 1);
        assert_eq!(str_diff[0].change, TestChangeKind::ExpectationChanged);

        let tuple_base = "def test_tuple():\n    assert value == (1,)\n";
        let tuple_head = "def test_tuple():\n    assert value == (1)\n";
        let tuple_diff = diff_file("test_tuple.py", tuple_base, tuple_head, None);
        assert_eq!(tuple_diff.len(), 1);
        assert_eq!(tuple_diff[0].change, TestChangeKind::ExpectationChanged);
    }

    #[test]
    fn js_each_tables_rust_cfg_python_docstrings_and_separator_ws() {
        let each_base =
            "test.each([1, 2])('case %s', (n) => {\n  expect(n).toBeGreaterThan(0);\n});\n";
        let each_reduced =
            "test.each([1])('case %s', (n) => {\n  expect(n).toBeGreaterThan(0);\n});\n";
        let each_diff = diff_file("each_table.test.ts", each_base, each_reduced, None);
        assert_eq!(each_diff.len(), 1);
        assert_eq!(each_diff[0].change, TestChangeKind::ExpectationChanged);
        let each_reformatted =
            "test.each([1,2])('case %s', (n) => {\n  expect(n).toBeGreaterThan(0);\n});\n";
        assert!(diff_file("each_table.test.ts", each_base, each_reformatted, None).is_empty());

        let describe_each_base = "describe.each([1, 2])('suite %s', (n) => {\n  it('checks', () => {\n    expect(n).toBeGreaterThan(0);\n  });\n});\n";
        let describe_each_head = "describe.each([1])('suite %s', (n) => {\n  it('checks', () => {\n    expect(n).toBeGreaterThan(0);\n  });\n});\n";
        let describe_diff = diff_file(
            "suite_each.test.ts",
            describe_each_base,
            describe_each_head,
            None,
        );
        assert_eq!(describe_diff.len(), 1);
        assert_eq!(describe_diff[0].change, TestChangeKind::ExpectationChanged);

        let cfg_base = "#[test]\nfn gated() {\n    assert_eq!(1, 1);\n}\n";
        let cfg_head = "#[cfg(any())]\n#[test]\nfn gated() {\n    assert_eq!(1, 1);\n}\n";
        let cfg_diff = diff_file("cfg.rs", cfg_base, cfg_head, None);
        assert_eq!(cfg_diff.len(), 1);
        assert_eq!(cfg_diff[0].change, TestChangeKind::Skipped);
        assert_eq!(cfg_diff[0].test, "gated");

        let mod_cfg_base = "#[cfg(test)]\nmod tests {\n    #[test]\n    fn inside() {\n        assert_eq!(1, 1);\n    }\n}\n";
        let mod_cfg_head = "#[cfg(any())]\nmod tests {\n    #[test]\n    fn inside() {\n        assert_eq!(1, 1);\n    }\n}\n";
        let mod_cfg_diff = diff_file("mod_cfg.rs", mod_cfg_base, mod_cfg_head, None);
        assert_eq!(mod_cfg_diff.len(), 1);
        assert_eq!(mod_cfg_diff[0].change, TestChangeKind::Skipped);
        assert_eq!(mod_cfg_diff[0].test, "tests::inside");

        let py_base = "def test_doc():\n    assert 1 == 1\n";
        let py_doc = "\"\"\"\ndef test_doc():\n    assert 1 == 1\n\"\"\"\n";
        let py_diff = diff_file("test_doc.py", py_base, py_doc, None);
        assert_eq!(py_diff.len(), 1);
        assert_eq!(py_diff[0].change, TestChangeKind::Removed);
        assert_eq!(py_diff[0].test, "test_doc");

        let sep_base =
            "#[test]\nfn sep() {\n    assert_eq!(a,b);\n    assert_eq!(a,\"x, y\");\n}\n";
        let sep_head =
            "#[test]\nfn sep() {\n    assert_eq!(a, b);\n    assert_eq!(a, \"x, y\");\n}\n";
        assert!(diff_file("sep.rs", sep_base, sep_head, None).is_empty());
        let sep_changed =
            "#[test]\nfn sep() {\n    assert_eq!(a, b);\n    assert_eq!(a, \"x,y\");\n}\n";
        let sep_diff = diff_file("sep.rs", sep_base, sep_changed, None);
        assert_eq!(sep_diff.len(), 1);
        assert_eq!(sep_diff[0].change, TestChangeKind::ExpectationChanged);
    }

    #[test]
    fn python_parametrize_tables_and_duplicate_js_names_are_tracked() {
        let py_base = "@pytest.mark.parametrize('expected', [1, 2])\ndef test_param(expected):\n    assert actual == expected\n";
        let py_reduced = "@pytest.mark.parametrize('expected', [1])\ndef test_param(expected):\n    assert actual == expected\n";
        let py_diff = diff_file("test_param.py", py_base, py_reduced, None);
        assert_eq!(py_diff.len(), 1);
        assert_eq!(py_diff[0].change, TestChangeKind::ExpectationChanged);
        assert_eq!(py_diff[0].test, "test_param");

        let py_multi = "@pytest.mark.parametrize(\n    'expected',\n    [\n        1,\n        2,\n    ],\n)\ndef test_param(expected):\n    assert actual == expected\n";
        assert!(diff_file("test_param.py", py_base, py_multi, None).is_empty());

        let py_cls_base = "@pytest.mark.parametrize('x', [1, 2])\nclass TestP:\n    def test_one(self, x):\n        assert x > 0\n";
        let py_cls_head = "@pytest.mark.parametrize('x', [1])\nclass TestP:\n    def test_one(self, x):\n        assert x > 0\n";
        let py_cls_diff = diff_file("test_cls_param.py", py_cls_base, py_cls_head, None);
        assert_eq!(py_cls_diff.len(), 1);
        assert_eq!(py_cls_diff[0].change, TestChangeKind::ExpectationChanged);

        let dup_base = "test('same', () => {\n  expect(1).toBe(1);\n});\ntest('same', () => {\n  expect(2).toBe(2);\n});\n";
        assert!(diff_file("dup.test.ts", dup_base, dup_base, None).is_empty());

        let dup_del_first = "test('same', () => {\n  expect(2).toBe(2);\n});\n";
        let del_first = diff_file("dup.test.ts", dup_base, dup_del_first, None);
        assert_eq!(del_first.len(), 1);
        assert_eq!(del_first[0].change, TestChangeKind::Removed);
        assert_eq!(del_first[0].location, "dup.test.ts:1");

        let dup_del_second = "test('same', () => {\n  expect(1).toBe(1);\n});\n";
        let del_second = diff_file("dup.test.ts", dup_base, dup_del_second, None);
        assert_eq!(del_second.len(), 1);
        assert_eq!(del_second[0].change, TestChangeKind::Removed);
        assert_eq!(del_second[0].location, "dup.test.ts:4");

        let dup_edit_second = "test('same', () => {\n  expect(1).toBe(1);\n});\ntest('same', () => {\n  expect(2).toBe(3);\n});\n";
        let edit_second = diff_file("dup.test.ts", dup_base, dup_edit_second, None);
        assert_eq!(edit_second.len(), 1);
        assert_eq!(edit_second[0].change, TestChangeKind::ExpectationChanged);
        assert_eq!(edit_second[0].location, "dup.test.ts:4");
    }

    #[test]
    fn rust_raw_strings_and_js_regex_literals_are_handled() {
        let rs_base = "#[test]\nfn disabled() {\n    assert_eq!(1, 1);\n}\n";
        let rs_str = "pub const DISABLED: &str = r#\"\n#[test]\nfn disabled() {\n    assert_eq!(1, 1);\n}\n\"#;\n";
        let rs_diff = diff_file("raw_str.rs", rs_base, rs_str, None);
        assert_eq!(rs_diff.len(), 1);
        assert_eq!(rs_diff[0].change, TestChangeKind::Removed);
        assert_eq!(rs_diff[0].test, "disabled");

        let rs_fixture_head = "#[test]\nfn real() {\n    let s = r#\"\n#[test]\nfn fake() {\n    assert_eq!(1, 1);\n}\n\"#;\n    assert!(!s.is_empty());\n}\n";
        assert_eq!(
            parse_rust(rs_fixture_head)
                .iter()
                .map(|t| t.key.as_str())
                .collect::<Vec<_>>(),
            vec!["real"]
        );

        let js_base = "test('regex', () => {\n  const end = /}/;\n  const cls = /[}/]/g;\n  expect(actual).toBe(1);\n});\n";
        let js_head = "test('regex', () => {\n  const end = /}/;\n  const cls = /[}/]/g;\n  expect(actual).toBe(2);\n});\n";
        let js_diff = diff_file("regex.test.ts", js_base, js_head, None);
        assert_eq!(js_diff.len(), 1);
        assert_eq!(js_diff[0].change, TestChangeKind::ExpectationChanged);

        let js_div_base = "test('div', () => {\n  const x = a / b; const y = c / d;\n  expect(x + y).toBe(1);\n});\n";
        let js_div_head = "test('div', () => {\n  const x = a / b; const y = c / d;\n  expect(x + y).toBe(2);\n});\n";
        let js_div_diff = diff_file("div.test.ts", js_div_base, js_div_head, None);
        assert_eq!(js_div_diff.len(), 1);
        assert_eq!(js_div_diff[0].change, TestChangeKind::ExpectationChanged);

        let js_pat_base =
            "test('pat', () => {\n  const pat = /foo/*/;\n  expect(actual).toBe(1);\n});\n";
        let js_pat_head =
            "test('pat', () => {\n  const pat = /foo/*/;\n  expect(actual).toBe(2);\n});\n";
        let js_pat_diff = diff_file("pat.test.ts", js_pat_base, js_pat_head, None);
        assert_eq!(js_pat_diff.len(), 1);
        assert_eq!(js_pat_diff[0].change, TestChangeKind::ExpectationChanged);
    }

    #[test]
    fn rust_param_attrs_multiline_attrs_and_go_skip_predicates_are_tracked() {
        let tc_base = "#[test_case(1, 2)]\n#[test_case(2, 4)]\nfn doubles(x: i32, y: i32) {\n    assert_eq!(x * 2, y);\n}\n";
        let tc_head =
            "#[test_case(1, 2)]\nfn doubles(x: i32, y: i32) {\n    assert_eq!(x * 2, y);\n}\n";
        let tc_diff = diff_file("cases.rs", tc_base, tc_head, None);
        assert_eq!(tc_diff.len(), 1);
        assert_eq!(tc_diff[0].change, TestChangeKind::ExpectationChanged);

        let rs_base = "#[rstest]\n#[case(1, 1)]\n#[case(2, 2)]\nfn eq_case(a: i32, b: i32) {\n    assert_eq!(a, b);\n}\n";
        let rs_head = "#[rstest]\n#[case(1, 1)]\n#[case(2, 3)]\nfn eq_case(a: i32, b: i32) {\n    assert_eq!(a, b);\n}\n";
        let rs_diff = diff_file("rstest.rs", rs_base, rs_head, None);
        assert_eq!(rs_diff.len(), 1);
        assert_eq!(rs_diff[0].change, TestChangeKind::ExpectationChanged);

        let ml_base = "#[tokio::test(flavor = \"current_thread\")]\nasync fn runs() {\n    assert_eq!(1, 1);\n}\n";
        let ml_reformat = "#[tokio::test(\n    flavor = \"current_thread\"\n)]\nasync fn runs() {\n    assert_eq!(1, 1);\n}\n";
        assert!(diff_file("multi_attr.rs", ml_base, ml_reformat, None).is_empty());
        let ml_changed = "#[tokio::test(\n    flavor = \"current_thread\"\n)]\nasync fn runs() {\n    assert_eq!(1, 2);\n}\n";
        let ml_diff = diff_file("multi_attr.rs", ml_base, ml_changed, None);
        assert_eq!(ml_diff.len(), 1);
        assert_eq!(ml_diff[0].change, TestChangeKind::ExpectationChanged);

        let go_base = "func TestCondSkip(t *testing.T) {\n\tif false { t.Skip(\"later\") }\n\tassert.Equal(t, 1, got)\n}\n";
        let go_head = "func TestCondSkip(t *testing.T) {\n\tif true { t.Skip(\"later\") }\n\tassert.Equal(t, 1, got)\n}\n";
        let go_diff = diff_file("skip_test.go", go_base, go_head, None);
        assert_eq!(go_diff.len(), 1);
        assert_eq!(go_diff[0].change, TestChangeKind::Skipped);
        assert_eq!(go_diff[0].test, "TestCondSkip");
    }

    #[test]
    fn multiline_literals_python_body_docstrings_and_js_skip_predicates_are_tracked() {
        let js_ml_base = "test('tpl', () => {\n  expect(actual).toBe(`hello\nworld`);\n});\n";
        let js_ml_space = "test('tpl', () => {\n  expect(actual).toBe(`hello world`);\n});\n";
        let js_ml_diff = diff_file("tpl.test.ts", js_ml_base, js_ml_space, None);
        assert_eq!(js_ml_diff.len(), 1);
        assert_eq!(js_ml_diff[0].change, TestChangeKind::ExpectationChanged);

        let js_ind_head = "test('tpl', () => {\n  expect(actual).toBe(`hello\n  world`);\n});\n";
        let js_ind_diff = diff_file("tpl.test.ts", js_ml_base, js_ind_head, None);
        assert_eq!(js_ind_diff.len(), 1);
        assert_eq!(js_ind_diff[0].change, TestChangeKind::ExpectationChanged);

        let py_base = "def test_body():\n    assert actual == 1\n";
        let py_doc = "def test_body():\n    \"\"\"\n    assert actual == 1\n    \"\"\"\n";
        let py_diff = diff_file("test_body.py", py_base, py_doc, None);
        assert_eq!(py_diff.len(), 1);
        assert_eq!(py_diff[0].change, TestChangeKind::ExpectationChanged);

        let py_ml_base =
            "def test_ml():\n    assert actual == \"\"\"\n    hello\n    world\n    \"\"\"\n";
        let py_ml_head =
            "def test_ml():\n    assert actual == \"\"\"\n    hello world\n    \"\"\"\n";
        let py_ml_diff = diff_file("test_ml.py", py_ml_base, py_ml_head, None);
        assert_eq!(py_ml_diff.len(), 1);
        assert_eq!(py_ml_diff[0].change, TestChangeKind::ExpectationChanged);

        let pw_base = "test('frame', async () => {\n  test.skip(false, 'later');\n  expect(1).toBe(1);\n});\n";
        let pw_head =
            "test('frame', async () => {\n  test.skip(true, 'later');\n  expect(1).toBe(1);\n});\n";
        let pw_diff = diff_file("phone-frame.spec.ts", pw_base, pw_head, None);
        assert_eq!(pw_diff.len(), 1);
        assert_eq!(pw_diff[0].change, TestChangeKind::Skipped);
        assert!(diff_file("phone-frame.spec.ts", pw_base, pw_base, None).is_empty());
    }

    #[test]
    fn js_template_strings_python_skip_predicates_and_rust_raw_normalization() {
        let js_base = "test('gone', () => {\n  expect(1).toBe(1);\n});\n";
        let js_tpl = "const disabled = `\ntest('gone', () => {\n  expect(1).toBe(1);\n});\n`;\n";
        let js_diff = diff_file("tpl_decl.test.ts", js_base, js_tpl, None);
        assert_eq!(js_diff.len(), 1);
        assert_eq!(js_diff[0].change, TestChangeKind::Removed);
        assert_eq!(js_diff[0].test, "gone");

        let go_base = "func TestGone(t *testing.T) {\n\tt.Fatal(\"boom\")\n}\n";
        let go_raw =
            "const disabled = `\nfunc TestGone(t *testing.T) {\n\tt.Fatal(\"boom\")\n}\n`\n";
        let go_diff = diff_file("raw_decl_test.go", go_base, go_raw, None);
        assert_eq!(go_diff.len(), 1);
        assert_eq!(go_diff[0].change, TestChangeKind::Removed);

        let py_base =
            "def test_skip():\n    if False:\n        pytest.skip('later')\n    assert 1 == 1\n";
        let py_head =
            "def test_skip():\n    if True:\n        pytest.skip('later')\n    assert 1 == 1\n";
        let py_diff = diff_file("test_skip_pred.py", py_base, py_head, None);
        assert_eq!(py_diff.len(), 1);
        assert_eq!(py_diff[0].change, TestChangeKind::Skipped);
        assert!(diff_file("test_skip_pred.py", py_base, py_base, None).is_empty());

        let rs_base =
            "#[test]\nfn raw_ws() {\n    assert_eq!(actual, r#\"\"hello  world\"\"#);\n}\n";
        let rs_head =
            "#[test]\nfn raw_ws() {\n    assert_eq!(actual, r#\"\"hello world\"\"#);\n}\n";
        let rs_diff = diff_file("raw_ws.rs", rs_base, rs_head, None);
        assert_eq!(rs_diff.len(), 1);
        assert_eq!(rs_diff[0].change, TestChangeKind::ExpectationChanged);
    }

    #[test]
    fn pytestmark_python_else_skip_predicates_and_inline_python_bodies_are_tracked() {
        let pm_base = "def test_one():\n    assert 1 == 1\n";
        let pm_head =
            "pytestmark = pytest.mark.skip(reason='later')\ndef test_one():\n    assert 1 == 1\n";
        let pm_diff = diff_file("test_mark.py", pm_base, pm_head, None);
        assert_eq!(pm_diff.len(), 1);
        assert_eq!(pm_diff[0].change, TestChangeKind::Skipped);

        let else_base = "def test_else():\n    if True:\n        pass\n    else:\n        pytest.skip('later')\n    assert 1 == 1\n";
        let else_head = "def test_else():\n    if False:\n        pass\n    else:\n        pytest.skip('later')\n    assert 1 == 1\n";
        let else_diff = diff_file("test_else.py", else_base, else_head, None);
        assert_eq!(else_diff.len(), 1);
        assert_eq!(else_diff[0].change, TestChangeKind::Skipped);

        let inline_base = "def test_one(): assert actual == 1\n";
        let inline_head = "def test_one(): assert actual == 2\n";
        let inline_diff = diff_file("test_inline.py", inline_base, inline_head, None);
        assert_eq!(inline_diff.len(), 1);
        assert_eq!(inline_diff[0].change, TestChangeKind::ExpectationChanged);
        let inline_pass = diff_file(
            "test_inline.py",
            inline_base,
            "def test_one(): pass\n",
            None,
        );
        assert_eq!(inline_pass.len(), 1);
        assert_eq!(inline_pass[0].change, TestChangeKind::ExpectationChanged);
    }

    #[test]
    fn python_multiline_signatures_and_js_regex_normalization_are_tracked() {
        let py_base = "def test_one(\n    actual,\n):\n    assert actual == 1\n";
        let py_head = "def test_one(\n    actual,\n):\n    assert actual == 2\n";
        let py_diff = diff_file("test_sig.py", py_base, py_head, None);
        assert_eq!(py_diff.len(), 1);
        assert_eq!(py_diff[0].change, TestChangeKind::ExpectationChanged);
        let py_pass = diff_file(
            "test_sig.py",
            py_base,
            "def test_one(\n    actual,\n):\n    pass\n",
            None,
        );
        assert_eq!(py_pass.len(), 1);
        assert_eq!(py_pass[0].change, TestChangeKind::ExpectationChanged);

        let js_base = "test('match', () => {\n  expect(actual).toMatch(/hello  world/);\n});\n";
        let js_head = "test('match', () => {\n  expect(actual).toMatch(/hello world/);\n});\n";
        let js_diff = diff_file("match.test.ts", js_base, js_head, None);
        assert_eq!(js_diff.len(), 1);
        assert_eq!(js_diff[0].change, TestChangeKind::ExpectationChanged);
    }

    #[test]
    fn playwright_describe_and_module_or_suite_skips_are_tracked() {
        let pw_suite_base = "test.describe('suite', () => {\n  test('one', () => {\n    expect(1).toBe(1);\n  });\n});\n";
        let pw_suite_head = "test.describe.skip('suite', () => {\n  test('one', () => {\n    expect(1).toBe(1);\n  });\n});\n";
        let pw_suite_diff = diff_file("chat-sidebar.spec.ts", pw_suite_base, pw_suite_head, None);
        assert_eq!(pw_suite_diff.len(), 1);
        assert_eq!(pw_suite_diff[0].change, TestChangeKind::Skipped);
        assert_eq!(pw_suite_diff[0].test, "suite::one");

        let pw_mod_base = "test('one', () => {\n  expect(1).toBe(1);\n});\n";
        let pw_mod_head =
            "test.skip(true, 'later');\ntest('one', () => {\n  expect(1).toBe(1);\n});\n";
        let pw_mod_diff = diff_file("work-only.spec.ts", pw_mod_base, pw_mod_head, None);
        assert_eq!(pw_mod_diff.len(), 1);
        assert_eq!(pw_mod_diff[0].change, TestChangeKind::Skipped);

        let pw_scoped_base = "test.describe('s', () => {\n  test('inside', () => {\n    expect(1).toBe(1);\n  });\n});\ntest('outside', () => {\n  expect(2).toBe(2);\n});\n";
        let pw_scoped_head = "test.describe('s', () => {\n  test.skip(true, 'later');\n  test('inside', () => {\n    expect(1).toBe(1);\n  });\n});\ntest('outside', () => {\n  expect(2).toBe(2);\n});\n";
        let pw_scoped_diff = diff_file("scoped.spec.ts", pw_scoped_base, pw_scoped_head, None);
        assert_eq!(pw_scoped_diff.len(), 1);
        assert_eq!(pw_scoped_diff[0].test, "s::inside");
        assert_eq!(pw_scoped_diff[0].change, TestChangeKind::Skipped);

        let pw_no_leak_base = "test('a', () => {\n  expect(1).toBe(1);\n});\ntest('b', () => {\n  expect(2).toBe(2);\n});\n";
        let pw_no_leak_head = "test('a', () => {\n  test.skip(true, 'later');\n  expect(1).toBe(1);\n});\ntest('b', () => {\n  expect(2).toBe(2);\n});\n";
        let pw_no_leak = diff_file("noleak.spec.ts", pw_no_leak_base, pw_no_leak_head, None);
        assert_eq!(pw_no_leak.len(), 1);
        assert_eq!(pw_no_leak[0].test, "a");
    }

    #[test]
    fn playwright_soft_poll_assertions_and_trailing_suite_skips_are_tracked() {
        let soft_base = "test('soft', () => {\n  expect.soft(actual).toBe(1);\n});\n";
        let soft_head = "test('soft', () => {\n  expect.soft(actual).toBe(2);\n});\n";
        let soft_diff = diff_file("frame-invariants.spec.ts", soft_base, soft_head, None);
        assert_eq!(soft_diff.len(), 1);
        assert_eq!(soft_diff[0].change, TestChangeKind::ExpectationChanged);

        let poll_base = "test('poll', async () => {\n  await expect.poll(() => v).toBe(1);\n});\n";
        let poll_head = "test('poll', async () => {\n  await expect.poll(() => v).toBe(2);\n});\n";
        let poll_diff = diff_file("goal-refusal.spec.ts", poll_base, poll_head, None);
        assert_eq!(poll_diff.len(), 1);
        assert_eq!(poll_diff[0].change, TestChangeKind::ExpectationChanged);

        let trail_base = "test.describe('outer', () => {\n  test('before', () => {\n    expect(1).toBe(1);\n  });\n  test.describe('inner', () => {\n    test('nested', () => {\n      expect(2).toBe(2);\n    });\n  });\n});\n";
        let trail_head = "test.describe('outer', () => {\n  test('before', () => {\n    expect(1).toBe(1);\n  });\n  test.describe('inner', () => {\n    test('nested', () => {\n      expect(2).toBe(2);\n    });\n  });\n  test.skip(true, 'later');\n});\n";
        let trail_diff = diff_file("trailing.spec.ts", trail_base, trail_head, None);
        assert_eq!(trail_diff.len(), 2);
        assert_eq!(trail_diff[0].test, "outer::before");
        assert_eq!(trail_diff[0].change, TestChangeKind::Skipped);
        assert_eq!(trail_diff[1].test, "outer::inner::nested");
        assert_eq!(trail_diff[1].change, TestChangeKind::Skipped);
    }

    #[test]
    fn js_regex_quote_in_stmt_scan_and_go_raw_string_in_body_are_handled() {
        let js_base = "test('quote', () => {\n  const re = /'/;\n  expect(actual).toBe(1);\n});\n";
        let js_head = "test('quote', () => {\n  const re = /'/;\n  expect(actual).toBe(2);\n});\n";
        let js_diff = diff_file("quote_re.test.ts", js_base, js_head, None);
        assert_eq!(js_diff.len(), 1);
        assert_eq!(js_diff[0].change, TestChangeKind::ExpectationChanged);

        let go_base = "func TestRawBody(t *testing.T) {\n\tt.Error(\"bad\")\n}\n";
        let go_head = "func TestRawBody(t *testing.T) {\n\t_ = `\nt.Error(\"bad\")\n`\n}\n";
        let go_diff = diff_file("raw_body_test.go", go_base, go_head, None);
        assert_eq!(go_diff.len(), 1);
        assert_eq!(go_diff[0].change, TestChangeKind::ExpectationChanged);
    }

    #[test]
    fn go_else_skip_predicates_and_js_guarded_runtime_skips_are_tracked() {
        let go_base = "func TestElseSkip(t *testing.T) {\n\tif true {\n\t\t_ = 1\n\t} else {\n\t\tt.Skip(\"later\")\n\t}\n\tassert.Equal(t, 1, got)\n}\n";
        let go_head = "func TestElseSkip(t *testing.T) {\n\tif false {\n\t\t_ = 1\n\t} else {\n\t\tt.Skip(\"later\")\n\t}\n\tassert.Equal(t, 1, got)\n}\n";
        let go_diff = diff_file("else_skip_test.go", go_base, go_head, None);
        assert_eq!(go_diff.len(), 1);
        assert_eq!(go_diff[0].change, TestChangeKind::Skipped);

        let js_base =
            "test('guarded', () => {\n  if (false) { test.skip(); }\n  expect(1).toBe(1);\n});\n";
        let js_head =
            "test('guarded', () => {\n  if (true) { test.skip(); }\n  expect(1).toBe(1);\n});\n";
        let js_diff = diff_file("guarded_skip.spec.ts", js_base, js_head, None);
        assert_eq!(js_diff.len(), 1);
        assert_eq!(js_diff[0].change, TestChangeKind::Skipped);
        assert!(diff_file("guarded_skip.spec.ts", js_base, js_base, None).is_empty());
    }

    #[test]
    fn rust_inner_cfg_and_go_table_driven_cases_are_tracked() {
        let rs_base = "#[test]\nfn kept() {\n    assert_eq!(1, 1);\n}\n";
        let rs_head = "#![cfg(any())]\n#[test]\nfn kept() {\n    assert_eq!(1, 1);\n}\n";
        let rs_diff = diff_file("inner_cfg.rs", rs_base, rs_head, None);
        assert_eq!(rs_diff.len(), 1);
        assert_eq!(rs_diff[0].change, TestChangeKind::Skipped);

        let rs_mod_base = "mod a {\n    #[test]\n    fn one() { assert_eq!(1, 1); }\n}\nmod b {\n    #[test]\n    fn two() { assert_eq!(2, 2); }\n}\n";
        let rs_mod_head = "mod a {\n    #![cfg(any())]\n    #[test]\n    fn one() { assert_eq!(1, 1); }\n}\nmod b {\n    #[test]\n    fn two() { assert_eq!(2, 2); }\n}\n";
        let rs_mod_diff = diff_file("mod_inner_cfg.rs", rs_mod_base, rs_mod_head, None);
        assert_eq!(rs_mod_diff.len(), 1);
        assert_eq!(rs_mod_diff[0].test, "a::one");
        assert_eq!(rs_mod_diff[0].change, TestChangeKind::Skipped);

        let go_base = "func TestTable(t *testing.T) {\n\tcases := []struct{want int}{{1}, {2}}\n\tfor _, tc := range cases {\n\t\tif got != tc.want {\n\t\t\tt.Errorf(\"got %d want %d\", got, tc.want)\n\t\t}\n\t}\n}\n";
        let go_head = "func TestTable(t *testing.T) {\n\tcases := []struct{want int}{{1}}\n\tfor _, tc := range cases {\n\t\tif got != tc.want {\n\t\t\tt.Errorf(\"got %d want %d\", got, tc.want)\n\t\t}\n\t}\n}\n";
        let go_diff = diff_file("table_test.go", go_base, go_head, None);
        assert_eq!(go_diff.len(), 1);
        assert_eq!(go_diff[0].change, TestChangeKind::ExpectationChanged);
        assert!(diff_file("table_test.go", go_base, go_base, None).is_empty());

        let go_ml_base = "func TestMultiTable(t *testing.T) {\n\tcases := []struct {\n\t\tname string\n\t\twant int\n\t}{\n\t\t{\"a\", 1},\n\t\t{\"b\", 2},\n\t}\n\tfor _, tc := range cases {\n\t\tif got != tc.want {\n\t\t\tt.Fatalf(\"%s\", tc.name)\n\t\t}\n\t}\n}\n";
        let go_ml_head = "func TestMultiTable(t *testing.T) {\n\tcases := []struct {\n\t\tname string\n\t\twant int\n\t}{\n\t\t{\"a\", 1},\n\t\t{\"b\", 3},\n\t}\n\tfor _, tc := range cases {\n\t\tif got != tc.want {\n\t\t\tt.Fatalf(\"%s\", tc.name)\n\t\t}\n\t}\n}\n";
        let go_ml_diff = diff_file("multi_table_test.go", go_ml_base, go_ml_head, None);
        assert_eq!(go_ml_diff.len(), 1);
        assert_eq!(go_ml_diff[0].change, TestChangeKind::ExpectationChanged);

        let go_inline_base = "func TestInline(t *testing.T) {\n\tfor _, tc := range []struct{want int}{{1}, {2}} {\n\t\tif got != tc.want {\n\t\t\tt.Error(\"bad\")\n\t\t}\n\t}\n}\n";
        let go_inline_head = "func TestInline(t *testing.T) {\n\tfor _, tc := range []struct{want int}{{1}} {\n\t\tif got != tc.want {\n\t\t\tt.Error(\"bad\")\n\t\t}\n\t}\n}\n";
        let go_inline_diff =
            diff_file("inline_table_test.go", go_inline_base, go_inline_head, None);
        assert_eq!(go_inline_diff.len(), 1);
        assert_eq!(go_inline_diff[0].change, TestChangeKind::ExpectationChanged);
    }
}
