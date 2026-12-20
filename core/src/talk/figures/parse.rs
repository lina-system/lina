//! Parsing figures, figure links, and source quantities outside code spans and fenced code blocks.

use crate::talk::calculate::{Quantity, parse_quantity};

/// Korean large-number scale words, longest match first so compound words match before prefixes.
const SCALES: [&str; 11] = [
    "\u{c2ed}\u{b9cc}",
    "\u{bc31}\u{b9cc}",
    "\u{cc9c}\u{b9cc}",
    "\u{c2ed}\u{c5b5}",
    "\u{bc31}\u{c5b5}",
    "\u{cc9c}\u{c5b5}",
    "\u{cc9c}",
    "\u{b9cc}",
    "\u{c5b5}",
    "\u{c870}",
    "\u{acbd}",
];

const TRAILING_CI_UNITS: &[&str] = &[
    "\u{d37c}\u{c13c}\u{d2b8}",
    "percent",
    "ratio",
    "pct",
    "krw",
    "won",
    "usd",
    "eur",
    "gbp",
    "jpy",
    "cny",
    "chf",
    "cad",
    "aud",
    "hkd",
    "sgd",
];

/// Case-sensitive measurement, energy, time, and data units accepted by `calculate::parse_quantity`.
const TRAILING_UNITS: &[&str] = &[
    "tonnes", "tonne", "tons", "ton", "lbs", "lb", "kg", "mg", "ug", "oz", "g", "km", "cm", "mm",
    "um", "nm", "ft", "yd", "mi", "ha", "m", "gal", "mL", "ml", "L", "secs", "sec", "mins", "min",
    "hrs", "hr", "ms", "ns", "GHz", "MHz", "kHz", "Hz", "GWh", "MWh", "kWh", "Wh", "GW", "MW",
    "kW", "W", "Tbps", "Gbps", "Mbps", "kbps", "bps", "KiB", "MiB", "GiB", "TiB", "PB", "TB", "GB",
    "MB", "KB", "bp", "pp",
];

const LEADING_WORDS: &[(&str, &str)] = &[
    ("usd", "USD"),
    ("krw", "\u{c6d0}"),
    ("eur", "EUR"),
    ("gbp", "GBP"),
    ("jpy", "JPY"),
    ("cny", "CNY"),
    ("chf", "CHF"),
    ("cad", "CAD"),
    ("aud", "AUD"),
    ("hkd", "HKD"),
    ("sgd", "SGD"),
];

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Link {
    Span(String),
    Tool(String),
    Data(String),
    Calc(String),
}

impl Link {
    pub fn raw(&self) -> String {
        match self {
            Self::Span(id) => format!("span:{id}"),
            Self::Tool(id) => format!("tool:{id}"),
            Self::Data(id) => format!("data:{id}"),
            Self::Calc(id) => format!("calc:{id}"),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ParsedFigure {
    pub text: String,
    pub quantity: Quantity,
    pub link: Option<Link>,
}

/// Parses a printed figure (including leading currency symbols or codes) into a normalized [`Quantity`].
pub fn parse_printed_quantity(raw: &str) -> Result<Quantity, &'static str> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("Empty figure.");
    }
    let (sign, rest) = strip_sign(trimmed).unwrap_or(("", trimmed));
    let (prefix_unit, after_prefix) = strip_leading_currency(rest.trim_start());
    let (sign, body) = if sign.is_empty() && !prefix_unit.is_empty() {
        strip_sign(after_prefix).unwrap_or(("", after_prefix))
    } else {
        (sign, after_prefix)
    };
    if strip_sign(body).is_some() {
        return Err("Double sign in figure.");
    }
    let value = if sign.is_empty() {
        body.to_owned()
    } else {
        format!("{sign}{body}")
    };
    parse_quantity(&value, prefix_unit)
}

fn strip_sign(text: &str) -> Option<(&'static str, &str)> {
    if let Some(rest) = text.strip_prefix('-') {
        Some(("-", rest))
    } else if let Some(rest) = text.strip_prefix('\u{2212}') {
        Some(("-", rest))
    } else if let Some(rest) = text.strip_prefix('+') {
        Some(("+", rest))
    } else {
        None
    }
}

fn strip_leading_currency(text: &str) -> (&'static str, &str) {
    for (symbol, canonical) in [
        ("$", "USD"),
        ("\u{20a9}", "\u{c6d0}"),
        ("\u{20ac}", "EUR"),
        ("\u{00a3}", "GBP"),
        ("\u{00a5}", "JPY"),
    ] {
        if let Some(rest) = text.strip_prefix(symbol) {
            return (canonical, rest.trim_start_matches([' ', '\t']));
        }
    }
    for &(word, canonical) in LEADING_WORDS {
        if let Some(rest) = strip_ascii_prefix_ci(text, word)
            && rest.starts_with([' ', '\t'])
        {
            let trimmed = rest.trim_start_matches([' ', '\t']);
            if trimmed.starts_with(|c: char| {
                c.is_ascii_digit() || matches!(c, '.' | '-' | '+' | '\u{2212}')
            }) {
                return (canonical, trimmed);
            }
        }
    }
    ("", text)
}

fn strip_ascii_prefix_ci<'a>(text: &'a str, prefix: &str) -> Option<&'a str> {
    if text.len() < prefix.len() || !text.is_char_boundary(prefix.len()) {
        return None;
    }
    text[..prefix.len()]
        .eq_ignore_ascii_case(prefix)
        .then_some(&text[prefix.len()..])
}

/// Extracts all figures and their links from markdown prose outside fenced code blocks, inline code spans, and web URLs.
pub fn extract_figures(text: &str) -> Vec<ParsedFigure> {
    let mut out = Vec::new();
    for (start, end) in prose_ranges(text) {
        scan_prose(text, start, end, &mut out);
    }
    out
}

/// Extracts all quantities from a source passage or tool output text.
pub fn extract_quantities(text: &str) -> Vec<Quantity> {
    let mut out = Vec::new();
    let mut pos = 0;
    while pos < text.len() {
        if valid_before_boundary(text, pos)
            && let Some(skip) = date_or_time_len(&text[pos..])
        {
            pos += skip;
            continue;
        }
        match scan_figure_at(text, pos, text.len()) {
            ScanOutcome::Figure(fig_end, quantity) => {
                out.push(quantity);
                pos = fig_end;
                continue;
            }
            ScanOutcome::Skip(skip_end) => {
                pos = skip_end;
                continue;
            }
            ScanOutcome::None => {}
        }
        pos += next_char_len(text, pos);
    }
    out
}

/// Standard Levenshtein edit distance (insert, delete, substitute = 1).
pub fn levenshtein(a: &str, b: &str) -> usize {
    let a: Vec<char> = a.chars().collect();
    let b: Vec<char> = b.chars().collect();
    let mut prev: Vec<usize> = (0..=b.len()).collect();
    let mut curr = vec![0; b.len() + 1];
    for (i, ca) in a.iter().enumerate() {
        curr[0] = i + 1;
        for (j, cb) in b.iter().enumerate() {
            let cost = usize::from(ca != cb);
            curr[j + 1] = (prev[j + 1] + 1).min(curr[j] + 1).min(prev[j] + cost);
        }
        std::mem::swap(&mut prev, &mut curr);
    }
    prev[b.len()]
}

fn next_char_len(text: &str, pos: usize) -> usize {
    text[pos..].chars().next().map_or(1, char::len_utf8)
}

/// Returns non-overlapping byte ranges of `text` that lie outside fenced code blocks, inline code spans, and URL destinations.
fn prose_ranges(text: &str) -> Vec<(usize, usize)> {
    let mut ranges = Vec::new();
    let mut fence: Option<(u8, usize)> = None;
    let mut offset = 0;
    let mut non_fenced: Vec<(usize, usize)> = Vec::new();

    for line in text.split_inclusive('\n') {
        let line_start = offset;
        let line_end = offset + line.len();
        offset = line_end;

        let trimmed = line.trim_end_matches(['\r', '\n']);
        if let Some((ch, count)) = fence {
            if is_closing_fence(trimmed, ch, count) {
                fence = None;
            }
            continue;
        }
        if let Some(opened) = opening_fence(trimmed) {
            fence = Some(opened);
            continue;
        }
        if let Some(last) = non_fenced.last_mut()
            && last.1 == line_start
        {
            last.1 = line_end;
        } else {
            non_fenced.push((line_start, line_end));
        }
    }

    for (seg_start, seg_end) in non_fenced {
        split_inline_code_and_urls(text, seg_start, seg_end, &mut ranges);
    }
    ranges
}

fn opening_fence(line: &str) -> Option<(u8, usize)> {
    let bytes = line.as_bytes();
    let indent = bytes.iter().take_while(|&&b| b == b' ').count();
    if indent > 3 {
        return None;
    }
    let rest = &bytes[indent..];
    let first = *rest.first()?;
    if first != b'`' && first != b'~' {
        return None;
    }
    let count = rest.iter().take_while(|&&b| b == first).count();
    if count < 3 {
        return None;
    }
    // Backtick fences cannot contain backticks in their info string (CommonMark).
    if first == b'`' && rest[count..].contains(&b'`') {
        return None;
    }
    Some((first, count))
}

fn is_closing_fence(line: &str, ch: u8, min_count: usize) -> bool {
    let bytes = line.as_bytes();
    let indent = bytes.iter().take_while(|&&b| b == b' ').count();
    if indent > 3 {
        return false;
    }
    let rest = &bytes[indent..];
    let count = rest.iter().take_while(|&&b| b == ch).count();
    count >= min_count && rest[count..].iter().all(|b| matches!(b, b' ' | b'\t'))
}

fn split_inline_code_and_urls(
    text: &str,
    seg_start: usize,
    seg_end: usize,
    out: &mut Vec<(usize, usize)>,
) {
    let bytes = text.as_bytes();
    let mut chunk_start = seg_start;
    let mut i = seg_start;
    while i < seg_end {
        if bytes[i] == b'`' {
            let ticks = bytes[i..seg_end].iter().take_while(|&&b| b == b'`').count();
            if let Some(close_end) = find_closing_backticks(bytes, i + ticks, seg_end, ticks) {
                if chunk_start < i {
                    out.push((chunk_start, i));
                }
                i = close_end;
                chunk_start = i;
                continue;
            }
            i += ticks;
            continue;
        }
        if bytes[i] == b']' && i + 1 < seg_end && bytes[i + 1] == b'(' {
            let dest_start = i + 2;
            if let Some(dest_end) = find_url_destination_end(text, dest_start, seg_end) {
                if chunk_start < dest_start {
                    out.push((chunk_start, dest_start));
                }
                i = dest_end;
                chunk_start = i;
                continue;
            }
        }
        i += 1;
    }
    if chunk_start < seg_end {
        out.push((chunk_start, seg_end));
    }
}

fn find_closing_backticks(bytes: &[u8], mut i: usize, end: usize, ticks: usize) -> Option<usize> {
    while i < end {
        if bytes[i] == b'`' {
            let run = bytes[i..end].iter().take_while(|&&b| b == b'`').count();
            if run == ticks {
                return Some(i + run);
            }
            i += run;
        } else {
            i += 1;
        }
    }
    None
}

fn find_url_destination_end(text: &str, start: usize, end: usize) -> Option<usize> {
    let rest = &text[start..end];
    if !(rest.starts_with("http://")
        || rest.starts_with("https://")
        || rest.starts_with("mailto:")
        || rest.starts_with("file://"))
    {
        return None;
    }
    let mut depth = 1usize;
    for (idx, ch) in rest.char_indices() {
        match ch {
            '(' => depth += 1,
            ')' => {
                depth -= 1;
                if depth == 0 {
                    return Some(start + idx);
                }
            }
            '\n' | '\r' => return None,
            _ => {}
        }
    }
    None
}

fn scan_prose(text: &str, start: usize, end: usize, out: &mut Vec<ParsedFigure>) {
    let bytes = text.as_bytes();
    let mut pos = start;
    while pos < end {
        if bytes[pos] == b'[' {
            if let Some((next_pos, figure)) = scan_markdown_linked_figure(text, pos, end) {
                out.push(figure);
                pos = next_pos;
                continue;
            }
            if let Some((next_pos, _)) = scan_bracket_link(text, pos, end) {
                pos = next_pos;
                continue;
            }
        }
        if valid_before_boundary(text, pos)
            && let Some(skip) = date_or_time_len(&text[pos..end])
        {
            pos += skip;
            continue;
        }
        match scan_figure_at(text, pos, end) {
            ScanOutcome::Figure(fig_end, quantity) => {
                let raw_text = text[pos..fig_end].to_owned();
                let (next_pos, link) = scan_trailing_link(text, fig_end, end);
                out.push(ParsedFigure {
                    text: raw_text,
                    quantity,
                    link,
                });
                pos = next_pos;
                continue;
            }
            ScanOutcome::Skip(skip_end) => {
                pos = skip_end;
                continue;
            }
            ScanOutcome::None => {}
        }
        pos += next_char_len(text, pos);
    }
}

/// Parses `[10%](calc:1)` or `[1.2eok](span:5)` markdown-style figure links.
fn scan_markdown_linked_figure(
    text: &str,
    start: usize,
    end: usize,
) -> Option<(usize, ParsedFigure)> {
    let slice = &text[start..end];
    let inner_start = start + 1;
    let close_bracket = slice[1..].find(']')? + inner_start;
    let label = &text[inner_start..close_bracket];
    if label.contains(['\n', '\r', '[']) {
        return None;
    }
    let after = &text[close_bracket + 1..end];
    if !after.starts_with('(') {
        return None;
    }
    let close_paren = after[1..].find(')')? + close_bracket + 2;
    let target = &text[close_bracket + 2..close_paren];
    let link = parse_link_body(target)?;
    let clean_label = strip_markdown_emphasis(label);
    let quantity = parse_printed_quantity(clean_label).ok()?;
    Some((
        close_paren + 1,
        ParsedFigure {
            text: clean_label.to_owned(),
            quantity,
            link: Some(link),
        },
    ))
}

fn strip_markdown_emphasis(text: &str) -> &str {
    let mut s = text.trim();
    loop {
        let next = ["***", "**", "*", "___", "__", "_", "~~"]
            .into_iter()
            .find_map(|d| s.strip_prefix(d).and_then(|r| r.strip_suffix(d)));
        match next {
            Some(inner) if !inner.is_empty() => s = inner.trim(),
            _ => return s,
        }
    }
}

fn scan_trailing_link(text: &str, start: usize, end: usize) -> (usize, Option<Link>) {
    let mut i = start;
    while i < end && matches!(text.as_bytes()[i], b' ' | b'\t') {
        i += 1;
    }
    // Skip closing Markdown emphasis delimiters (*, _, ~) between a figure and its citation.
    let mut j = i;
    while j < end && matches!(text.as_bytes()[j], b'*' | b'_' | b'~') {
        j += 1;
    }
    if j > i {
        while j < end && matches!(text.as_bytes()[j], b' ' | b'\t') {
            j += 1;
        }
        i = j;
    }
    if i < end && text.as_bytes()[i] == b'(' {
        let mut inner = i + 1;
        while inner < end && matches!(text.as_bytes()[inner], b' ' | b'\t') {
            inner += 1;
        }
        if let Some((after_bracket, link)) = scan_bracket_link(text, inner, end) {
            let mut close = after_bracket;
            while close < end && matches!(text.as_bytes()[close], b' ' | b'\t') {
                close += 1;
            }
            if close < end && text.as_bytes()[close] == b')' {
                return (close + 1, Some(link));
            }
        }
    }
    if let Some((after_bracket, link)) = scan_bracket_link(text, i, end) {
        return (after_bracket, Some(link));
    }
    (start, None)
}

fn scan_bracket_link(text: &str, start: usize, end: usize) -> Option<(usize, Link)> {
    if start >= end || text.as_bytes()[start] != b'[' {
        return None;
    }
    let rest = &text[start + 1..end];
    let close = rest.find(']')?;
    let body = &rest[..close];
    if body.contains(['\n', '\r', '[']) {
        return None;
    }
    let link = parse_link_body(body)?;
    Some((start + 1 + close + 1, link))
}

fn parse_link_body(body: &str) -> Option<Link> {
    let body = body.trim();
    let (prefix, id) = body.split_once(':')?;
    let id = id.trim();
    if id.is_empty() {
        return None;
    }
    match prefix {
        "span" => Some(Link::Span(id.to_owned())),
        "tool" => Some(Link::Tool(id.to_owned())),
        "data" => Some(Link::Data(id.to_owned())),
        "calc" => Some(Link::Calc(id.to_owned())),
        _ => None,
    }
}

enum ScanOutcome {
    None,
    Skip(usize),
    Figure(usize, Quantity),
}

fn scan_figure_at(text: &str, start: usize, end: usize) -> ScanOutcome {
    if !valid_before_boundary(text, start) {
        return ScanOutcome::None;
    }
    let slice = &text[start..end];
    if is_list_marker(text, start, end) || date_or_time_len(slice).is_some() {
        return ScanOutcome::None;
    }

    let mut pos = start;
    // Optional leading sign (no space before currency/number so markdown `- 15` stays positive).
    let has_sign = if let Some((_, after_sign)) = strip_sign(&text[pos..end]) {
        pos = end - after_sign.len();
        if pos >= end {
            return ScanOutcome::None;
        }
        true
    } else {
        false
    };

    // Optional leading currency symbol or code (shared with `parse_printed_quantity`).
    let (prefix_unit, after_currency) = strip_leading_currency(&text[pos..end]);
    let has_leading_currency = !prefix_unit.is_empty();
    if has_leading_currency {
        pos = end - after_currency.len();
    }

    // Optional sign after a leading currency prefix (`USD -15`, `$-15`); skip malformed double-signed tokens (`-USD -15`, `--15`).
    if let Some((_, after_sign)) = strip_sign(&text[pos..end]) {
        if has_sign {
            let after_pos = end - after_sign.len();
            if starts_number(&text[after_pos..end])
                && let Some(num_end) = scan_number_token(text, after_pos, end)
            {
                let skip_end = scan_trailing_unit(text, num_end, end, false);
                return ScanOutcome::Skip(skip_end);
            }
            return ScanOutcome::None;
        }
        if has_leading_currency {
            pos = end - after_sign.len();
            if let Some((_, after_second)) = strip_sign(&text[pos..end]) {
                let after_pos = end - after_second.len();
                if starts_number(&text[after_pos..end])
                    && let Some(num_end) = scan_number_token(text, after_pos, end)
                {
                    let skip_end = scan_trailing_unit(text, num_end, end, false);
                    return ScanOutcome::Skip(skip_end);
                }
                return ScanOutcome::None;
            }
        }
    }

    // Must start with a digit or `.digit`.
    let body_start = pos;
    if !starts_number(&text[pos..end]) {
        return ScanOutcome::None;
    }

    // Scan one or more number (+ optional Korean scale) segments.
    let mut had_scale = false;
    let last_end = loop {
        let Some(num_end) = scan_number_token(text, pos, end) else {
            return ScanOutcome::None;
        };
        pos = num_end;
        let has_dot = text[body_start..num_end].contains('.');

        // Check for a Korean scale word after optional single space.
        let scale_probe = skip_inline_spaces(text, pos, end);
        if let Some(scale_word) = match_scale(&text[scale_probe..end]) {
            pos = scale_probe + scale_word.len();
            had_scale = true;

            // Compound Korean amount continuation (e.g., 3jo 2,000eok or 1eok 3cheonman or 1eok 0.25won).
            if !has_dot {
                let next_probe = skip_inline_spaces(text, pos, end);
                if next_probe < end
                    && starts_number(&text[next_probe..end])
                    && date_or_time_len(&text[next_probe..end]).is_none()
                    && let Some(next_num_end) = scan_number_token(text, next_probe, end)
                {
                    // Only continue if the next number is followed by a scale or won.
                    let after_next = skip_inline_spaces(text, next_num_end, end);
                    let continues = match_scale(&text[after_next..end]).is_some()
                        || text[after_next..end].starts_with('\u{c6d0}');
                    if continues {
                        pos = next_probe;
                        continue;
                    }
                }
            }
            break pos;
        }
        break pos;
    };

    // Optional trailing unit (attached or space-separated known unit).
    let fig_end = {
        let candidate = scan_trailing_unit(text, last_end, end, had_scale);
        if has_leading_currency
            && candidate > last_end
            && parse_printed_quantity(&text[start..candidate]).is_err()
        {
            last_end
        } else {
            candidate
        }
    };

    // Reject if jammed directly against an unrecognized ASCII letter/digit/underscore (e.g., "10px", "3rd", "1e5").
    if !valid_after_boundary(text, fig_end, end) {
        return ScanOutcome::None;
    }

    let raw = &text[start..fig_end];
    match parse_printed_quantity(raw) {
        Ok(quantity) => ScanOutcome::Figure(fig_end, quantity),
        Err(_) => ScanOutcome::None,
    }
}

fn valid_before_boundary(text: &str, start: usize) -> bool {
    let before = text[..start].trim_end_matches('_');
    let Some(prev) = before.chars().next_back() else {
        return true;
    };
    if prev.is_ascii_alphanumeric() || matches!(prev, '#' | '/' | '.') {
        return false;
    }
    if prev == ':' {
        let before_colon = before[..before.len() - 1].chars().next_back();
        if before_colon.is_some_and(|c| c.is_ascii_alphanumeric()) {
            return false;
        }
    }
    true
}

fn valid_after_boundary(text: &str, fig_end: usize, end: usize) -> bool {
    if fig_end >= end {
        return true;
    }
    let rest = &text[fig_end..end];
    let after_underscores = rest.trim_start_matches('_');
    if after_underscores.len() < rest.len() {
        return after_underscores
            .chars()
            .next()
            .is_none_or(|c| !c.is_ascii_alphanumeric());
    }
    let next = rest.chars().next().unwrap();
    if next.is_ascii_alphanumeric() {
        return false;
    }
    // Reject `1.2.3` or `2024-02-29` tails.
    if next == '.' && text[fig_end + 1..end].starts_with(|c: char| c.is_ascii_digit()) {
        return false;
    }
    true
}

fn is_list_marker(text: &str, start: usize, end: usize) -> bool {
    let line_start = text[..start].rfind('\n').map_or(0, |i| i + 1);
    if !text[line_start..start]
        .bytes()
        .all(|b| matches!(b, b' ' | b'\t'))
    {
        return false;
    }
    let rest = &text[start..end];
    let digits = rest.bytes().take_while(u8::is_ascii_digit).count();
    if digits == 0 || digits > 4 {
        return false;
    }
    let after = &rest[digits..];
    (after.starts_with('.') || after.starts_with(')'))
        && after[1..].starts_with([' ', '\t', '\n', '\r'])
}

fn date_or_time_len(slice: &str) -> Option<usize> {
    let b = slice.as_bytes();
    // YYYY-MM-DD, YYYY/MM/DD, YYYY.MM.DD
    if b.len() >= 10
        && b[0..4].iter().all(u8::is_ascii_digit)
        && matches!(b[4], b'-' | b'/' | b'.')
        && b[5..7].iter().all(u8::is_ascii_digit)
        && b[7] == b[4]
        && b[8..10].iter().all(u8::is_ascii_digit)
        && !b.get(10).is_some_and(u8::is_ascii_digit)
    {
        return Some(10);
    }
    // YYYY-MM (not followed by digit)
    if b.len() >= 7
        && b[0..4].iter().all(u8::is_ascii_digit)
        && b[4] == b'-'
        && b[5..7].iter().all(u8::is_ascii_digit)
        && !b.get(7).is_some_and(u8::is_ascii_digit)
    {
        return Some(7);
    }
    let h = b.iter().take_while(|c| c.is_ascii_digit()).count();
    // A month anchors a calendar date. A day or short year alone can be a duration.
    if (1..=4).contains(&h) {
        static CALENDAR: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
            regex::Regex::new(concat!(
                r"^(?:(?:[0-9]{1,4}[\t\p{Zs}]*\u{b144}[\t\p{Zs}]*)?",
                r"[0-9]{1,2}[\t\p{Zs}]*\u{c6d4}",
                r"(?:[\t\p{Zs}]*[0-9]{1,2}[\t\p{Zs}]*\u{c77c})?",
                r"|[0-9]{4}[\t\p{Zs}]*\u{b144})",
            ))
            .unwrap()
        });
        if let Some(date) = CALENDAR.find(slice) {
            return Some(date.end());
        }
    }
    // HH:MM or HH:MM:SS
    if (1..=2).contains(&h)
        && b.get(h) == Some(&b':')
        && b.len() >= h + 3
        && b[h + 1..h + 3].iter().all(u8::is_ascii_digit)
    {
        if b.get(h + 3) == Some(&b':')
            && b.len() >= h + 6
            && b[h + 4..h + 6].iter().all(u8::is_ascii_digit)
        {
            return Some(h + 6);
        }
        return Some(h + 3);
    }
    None
}

fn starts_number(slice: &str) -> bool {
    let b = slice.as_bytes();
    b.first().is_some_and(u8::is_ascii_digit)
        || (b.first() == Some(&b'.') && b.get(1).is_some_and(u8::is_ascii_digit))
}

fn scan_number_token(text: &str, start: usize, end: usize) -> Option<usize> {
    let b = text.as_bytes();
    let mut i = start;
    let mut seen_digit = false;
    while i < end && b[i].is_ascii_digit() {
        seen_digit = true;
        i += 1;
    }
    // Comma-separated thousands groups: `,ddd`
    while seen_digit
        && i + 4 <= end
        && b[i] == b','
        && b[i + 1..i + 4].iter().all(u8::is_ascii_digit)
        && !b.get(i + 4).is_some_and(u8::is_ascii_digit)
    {
        i += 4;
    }
    // Optional decimal fraction `.digits` (only if at least one digit follows `.`).
    if i + 1 < end && b[i] == b'.' && b[i + 1].is_ascii_digit() {
        i += 1;
        while i < end && b[i].is_ascii_digit() {
            seen_digit = true;
            i += 1;
        }
    }
    seen_digit.then_some(i)
}

fn skip_inline_spaces(text: &str, mut pos: usize, end: usize) -> usize {
    while let Some(ch) = text[pos..end].chars().next() {
        if matches!(ch, ' ' | '\t' | '\u{00a0}') {
            pos += ch.len_utf8();
        } else {
            break;
        }
    }
    pos
}

fn match_scale(slice: &str) -> Option<&'static str> {
    SCALES.iter().copied().find(|word| slice.starts_with(word))
}

fn scan_trailing_unit(text: &str, num_end: usize, end: usize, had_scale: bool) -> usize {
    let spaced = skip_inline_spaces(text, num_end, end);
    let rest = &text[spaced..end];
    if !had_scale && rest.starts_with('%') {
        return spaced + 1;
    }
    if let Some(unit @ ('\u{c6d0}' | '\u{c77c}' | '\u{b144}')) = rest.chars().next() {
        return spaced + unit.len_utf8();
    }
    for symbol in ["$", "\u{20a9}"] {
        if let Some(after) = rest.strip_prefix(symbol) {
            let attached = spaced == num_end;
            let followed_by_amount =
                starts_number(after) || strip_sign(after).is_some_and(|(_, s)| starts_number(s));
            if attached || !followed_by_amount {
                return spaced + symbol.len();
            }
        }
    }
    for &word in TRAILING_CI_UNITS {
        if had_scale && matches!(word, "\u{d37c}\u{c13c}\u{d2b8}" | "percent" | "pct") {
            continue;
        }
        if let Some(after) = strip_ascii_prefix_ci(rest, word)
            && unit_boundary(after)
        {
            return spaced + word.len();
        }
    }
    for &unit in TRAILING_UNITS {
        if let Some(after) = rest.strip_prefix(unit)
            && unit_boundary(after)
        {
            return spaced + unit.len();
        }
    }
    num_end
}

fn unit_boundary(after: &str) -> bool {
    let trimmed = after.trim_start_matches('_');
    if trimmed.len() < after.len() {
        return trimmed
            .chars()
            .next()
            .is_none_or(|c| !c.is_ascii_alphanumeric());
    }
    after
        .chars()
        .next()
        .is_none_or(|c| !c.is_ascii_alphanumeric() && c != '\'')
}
