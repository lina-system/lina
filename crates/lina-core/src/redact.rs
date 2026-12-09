//! Redaction of text before the model sees it: text read from a file, and the exact values of secrets the core holds.
//! Every mask is a sentinel that holds no character of the secret, so a model that writes it back cannot store half a
//! key.

use std::cmp::Reverse;
use std::sync::LazyLock;

use regex::{Captures, Regex, bytes};

/// What a secret's value becomes.
pub const SECRET: &str = "«redacted-secret»";

/// `text` with every occurrence of each of `values`, in the order given, as [`SECRET`]; an empty value masks nothing.
pub fn exact(values: &[String], text: &str) -> String {
    let values: Vec<(&str, &str)> = values
        .iter()
        .map(|value| (value.as_str(), SECRET))
        .collect();
    let (masked, _) = masked(&values, text.as_bytes(), true);
    String::from_utf8(masked).expect("whole UTF-8 values replaced in UTF-8 text leave UTF-8")
}

/// What a card shows of `text`: each of `hidden`, longest first, masked as [`exact`] does, then what [`file_content`]
/// finds in a file of secrets. Every card passes through here (crate::ask::Question::asked), and a card that cuts its
/// text masks it here first, so no part of a value is left at the cut.
pub fn card(text: &str, hidden: &[String]) -> String {
    file_content(&exact(hidden, text), true)
}

/// The exact mask for output that arrives in pieces, split at any byte.
#[derive(Default)]
pub struct Exact {
    /// Each value with what it becomes, longest value first, so a value that holds another is masked whole.
    values: Vec<(Vec<u8>, Vec<u8>)>,
    held: Vec<u8>,
}

impl Exact {
    /// A mask for each of these values, each of which becomes [`SECRET`]; an empty one masks nothing.
    pub fn new<'a>(values: impl IntoIterator<Item = &'a str>) -> Self {
        Self::labelled(
            values
                .into_iter()
                .map(|value| (value.as_bytes().to_vec(), SECRET.as_bytes().to_vec())),
        )
    }

    /// A mask for each value that writes the value's own mask in its place; an empty value masks nothing.
    pub fn labelled(values: impl IntoIterator<Item = (Vec<u8>, Vec<u8>)>) -> Self {
        let mut values: Vec<(Vec<u8>, Vec<u8>)> = values
            .into_iter()
            .filter(|(value, _)| !value.is_empty())
            .collect();
        values.sort_by_key(|(value, _)| Reverse(value.len()));
        Self {
            values,
            held: Vec::new(),
        }
    }

    /// The next bytes of the output. Returns what is safe to read: masked, and without a trailing run that may be the
    /// start of a value.
    pub fn push(&mut self, bytes: &[u8]) -> Vec<u8> {
        self.held.extend_from_slice(bytes);
        let (masked, read) = masked(&self.values, &self.held, false);
        self.held.drain(..read);
        masked
    }

    /// The bytes held back: the start of a value the output has not finished, or text that only looks like one.
    pub fn held(&self) -> &[u8] {
        &self.held
    }

    /// The held bytes as they read if the output ended here. They may hold a whole shorter value, so they are masked.
    pub fn end(&self) -> Vec<u8> {
        masked(&self.values, &self.held, true).0
    }
}

/// `text` with each place where a value starts, the first of `values` that does, as that value's mask, and how many
/// bytes of it were read. Unless `end`, more text may follow, so the scan stops where a value may start but the text
/// ends first.
fn masked(
    values: &[(impl AsRef<[u8]>, impl AsRef<[u8]>)],
    text: &[u8],
    end: bool,
) -> (Vec<u8>, usize) {
    let mut out = Vec::with_capacity(text.len());
    let mut at = 0;
    'scan: while at < text.len() {
        let rest = &text[at..];
        for (value, mask) in values
            .iter()
            .map(|(value, mask)| (value.as_ref(), mask.as_ref()))
            .filter(|(value, _)| !value.is_empty())
        {
            if rest.starts_with(value) {
                out.extend_from_slice(mask);
                at += value.len();
                continue 'scan;
            }
            // A value before the one that matches here may still match once more text comes.
            if !end && value.starts_with(rest) {
                break 'scan;
            }
        }
        out.push(text[at]);
        at += 1;
    }
    (out, at)
}

/// What every line a private key block touches shows after its `N|` gutter.
pub const KEY_MASK: &str = "[REDACTED PRIVATE KEY]";

/// A marker never holds a newline, so it is found within one line. Its label is bounded, far above
/// the longest real one (`ENCRYPTED`), so a marker that straddles two reads fits in the tail.
pub(crate) static KEY_MARKER: LazyLock<bytes::Regex> =
    LazyLock::new(|| bytes::Regex::new("-----(BEGIN|END)[A-Z ]{0,48}PRIVATE KEY-----").unwrap());

/// The longest marker: the dashes and END or BEGIN, the label, `PRIVATE KEY-----`.
const MARKER_BYTES: usize = 10 + 48 + 16;

/// How a line stands to the private key blocks of its file.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum KeyLine {
    /// No block touches it.
    #[default]
    Clear,
    /// It is in a block whose END has not been read yet.
    Inside,
    /// A block ends on it, so it and every Inside line before it are masked.
    Closes,
}

/// The private key blocks of a file, followed line by line through the whole file, so a page
/// that holds only part of a block still masks it. A block runs from a BEGIN marker to the next
/// END marker; a BEGIN that no END follows is no block, as source code that names a marker is not.
#[derive(Default)]
pub struct KeyBlocks {
    open: bool,
    line: KeyLine,
    /// The last bytes of the current line, for a marker that straddles two reads.
    tail: Vec<u8>,
}

impl KeyBlocks {
    /// The next bytes of the current line, which may come in several reads.
    pub fn read(&mut self, bytes: &[u8]) {
        let seen = self.tail.len();
        let joined;
        let text = if seen == 0 {
            bytes
        } else {
            joined = [self.tail.as_slice(), bytes].concat();
            &joined
        };
        for marker in KEY_MARKER.captures_iter(text) {
            // A marker that ends in the tail was counted by the read before.
            if marker.get(0).unwrap().end() <= seen {
                continue;
            }
            if &marker[1] == b"BEGIN" {
                self.open = true;
                if self.line == KeyLine::Clear {
                    self.line = KeyLine::Inside;
                }
            } else if self.open {
                self.open = false;
                self.line = KeyLine::Closes;
            }
        }
        // One byte short of a whole marker: a whole one in the tail was counted already.
        self.tail = text[text.len().saturating_sub(MARKER_BYTES - 1)..].to_vec();
    }

    /// How the line just read stands; the next line starts inside a block that is still open.
    pub fn end_line(&mut self) -> KeyLine {
        self.tail.clear();
        let next = if self.open {
            KeyLine::Inside
        } else {
            KeyLine::Clear
        };
        std::mem::replace(&mut self.line, next)
    }
}

/// The whole-text form of [`KeyBlocks`], for a text held in memory: every line a private key block touches becomes
/// [`KEY_MASK`], and every other line stays as it is. Lines are split at and joined by `\n`.
pub fn key_blocks(text: &str) -> String {
    let mut keys = KeyBlocks::default();
    let mut lines = Vec::new();
    // The first line of the block still open, masked only when its END comes.
    let mut start = None;
    for line in text.split('\n') {
        keys.read(line.as_bytes());
        match keys.end_line() {
            KeyLine::Clear => lines.push(line),
            KeyLine::Inside => {
                start.get_or_insert(lines.len());
                lines.push(line);
            }
            KeyLine::Closes => {
                let from = start.take().unwrap_or(lines.len());
                lines[from..].fill(KEY_MASK);
                lines.push(KEY_MASK);
            }
        }
    }
    lines.join("\n")
}

/// [`key_blocks`] for a text that can cut a private key block at either end, such as a tail or a range of lines: the
/// lines before an END with no BEGIN before it, and the lines from a BEGIN with no END after it, are masked as well.
pub(crate) fn cut_key_blocks(text: &str) -> String {
    let mut lines: Vec<&str> = text.split('\n').collect();
    // The first line of a block that may still be open: the text's first line until a marker shows otherwise.
    let mut open = Some(0);
    let mut leading = true;
    for at in 0..lines.len() {
        for marker in KEY_MARKER.captures_iter(lines[at].as_bytes()) {
            let begins = &marker[1] == b"BEGIN";
            match open {
                Some(from) if !begins => {
                    lines[from..=at].fill(KEY_MASK);
                    open = None;
                }
                Some(_) if leading => open = Some(at),
                None if begins => open = Some(at),
                _ => {}
            }
            leading = false;
        }
    }
    if let Some(from) = open.filter(|_| !leading) {
        lines[from..].fill(KEY_MASK);
    }
    lines.join("\n")
}

/// Known credential prefixes and the body each one takes. The prefix is the label a mask keeps.
const PREFIXES: &[(&str, &str)] = &[
    // The body ends on a non-dot character and never spans "..", so sentence punctuation stays.
    ("sk-", r"[A-Za-z0-9_-](?:\.?[A-Za-z0-9_-]){9,}"),
    ("ctx7sk-", "[A-Za-z0-9_-]{10,}"),
    ("ghp_", "[A-Za-z0-9]{10,}"),
    ("github_pat_", "[A-Za-z0-9_]{10,}"),
    ("gho_", "[A-Za-z0-9]{10,}"),
    ("ghu_", "[A-Za-z0-9]{10,}"),
    ("ghs_", "[A-Za-z0-9]{10,}"),
    ("ghr_", "[A-Za-z0-9]{10,}"),
    ("xapp-", r"\d+-[A-Za-z0-9-]{10,}"),
    ("xox", "[baprs]-[A-Za-z0-9-]{10,}"),
    ("AIza", "[A-Za-z0-9_-]{30,}"),
    ("pplx-", "[A-Za-z0-9]{10,}"),
    ("fal_", "[A-Za-z0-9_-]{10,}"),
    ("fc-", "[A-Za-z0-9]{10,}"),
    ("bb_live_", "[A-Za-z0-9_-]{10,}"),
    ("gAAAA", "[A-Za-z0-9_=-]{20,}"),
    ("AKIA", "[A-Z0-9]{16}"),
    ("sk_live_", "[A-Za-z0-9]{10,}"),
    ("sk_test_", "[A-Za-z0-9]{10,}"),
    ("rk_live_", "[A-Za-z0-9]{10,}"),
    ("SG.", "[A-Za-z0-9_-]{10,}"),
    ("hf_", "[A-Za-z0-9]{10,}"),
    ("r8_", "[A-Za-z0-9]{10,}"),
    ("npm_", "[A-Za-z0-9]{10,}"),
    ("pypi-", "[A-Za-z0-9_-]{10,}"),
    ("dop_v1_", "[A-Za-z0-9]{10,}"),
    ("doo_v1_", "[A-Za-z0-9]{10,}"),
    // An opaque body without "_" or "-" is what separates a key from `am_example_identifier`.
    ("am_", "(?:org_)?[A-Za-z0-9]{20,}"),
    ("sk_", "[A-Za-z0-9_]{10,}"),
    ("tvly-", "[A-Za-z0-9]{10,}"),
    ("exa_", "[A-Za-z0-9]{10,}"),
    ("gsk_", "[A-Za-z0-9]{10,}"),
    ("syt_", "[A-Za-z0-9]{10,}"),
    ("retaindb_", "[A-Za-z0-9]{10,}"),
    ("hsk-", "[A-Za-z0-9]{10,}"),
    ("mem0_", "[A-Za-z0-9]{10,}"),
    ("brv_", "[A-Za-z0-9]{10,}"),
    ("xai-", "[A-Za-z0-9]{30,}"),
    ("ntn_", "[A-Za-z0-9]{10,}"),
    ("fw-", "[A-Za-z0-9]{30,}"),
    ("fw_", "[A-Za-z0-9]{30,}"),
    ("fpk_", "[A-Za-z0-9]{30,}"),
    ("glpat-", "[A-Za-z0-9_-]{10,}"),
    ("gloas-", "[A-Za-z0-9_-]{10,}"),
    ("gldt-", "[A-Za-z0-9_-]{10,}"),
    ("glrt-", "[A-Za-z0-9_.-]{10,}"),
    ("glrtr-", "[A-Za-z0-9_.-]{10,}"),
    ("glcbt-", "[A-Za-z0-9_-]{10,}"),
    ("glptt-", "[A-Za-z0-9_-]{10,}"),
    ("glft-", "[A-Za-z0-9_-]{10,}"),
    ("glimt-", "[A-Za-z0-9_-]{10,}"),
    ("glagent-", "[A-Za-z0-9_-]{10,}"),
    ("glsoat-", "[A-Za-z0-9_-]{10,}"),
    ("glffct-", "[A-Za-z0-9_-]{10,}"),
    ("glwt-", "[A-Za-z0-9_-]{10,}"),
    ("GR1348941", "[A-Za-z0-9_-]{10,}"),
    ("pk-lf-", "[A-Za-z0-9-]{8,}"),
];

/// A credential is a whole token: a match glued to one of these characters is part of something else.
fn token_char(ch: char) -> bool {
    ch.is_ascii_alphanumeric() || ch == '_' || ch == '-'
}

static PREFIX: LazyLock<Regex> = LazyLock::new(|| {
    let alternation: Vec<String> = PREFIXES
        .iter()
        .map(|(prefix, body)| format!("{}{body}", regex::escape(prefix)))
        .collect();
    Regex::new(&alternation.join("|")).unwrap()
});

/// The patterns whose match becomes a fixed replacement, in the order they run.
static PATTERNS: LazyLock<Vec<(Regex, String)>> = LazyLock::new(|| {
    let secret_headers =
        "x-api-key|x-goog-api-key|api-key|apikey|x-api-token|x-auth-token|x-access-token";
    let secret_header = format!(r"(?i)((?:{secret_headers})\s*:\s*)\S+");
    [
        // The groups forbid whitespace, so a match never runs on to an "@" on a later line.
        (
            r"(?i)((?:postgres(?:ql)?|mysql|mongodb(?:\+srv)?|redis|amqp)://[^:\s]+:)[^@\s]+(@)",
            "${1}***${2}".to_owned(),
        ),
        // One opaque credential in the userinfo; `user:pass@` web links pass through.
        (
            r"(?i)((?:https?|wss?|git|ssh|ftp|ftps|sftp)://)[^\s:@/]{8,}(@\S+)",
            format!("${{1}}{SECRET}${{2}}"),
        ),
        (
            r"eyJ[A-Za-z0-9_-]{10,}(?:\.[A-Za-z0-9_=-]{4,}){0,2}",
            SECRET.to_owned(),
        ),
        // The credential class excludes quotes: masking a closing quote would break the file's syntax.
        (
            r#"(?i)((?:Proxy-)?Authorization:\s*)([A-Za-z][\w.+-]*\s+)?[^\s"']+"#,
            format!("${{1}}${{2}}{SECRET}"),
        ),
        (secret_header.as_str(), format!("${{1}}{SECRET}")),
        // A Telegram bot token keeps its numeric bot id; the part after the colon is the secret.
        (
            r"(bot)?(\d{8,}):[-A-Za-z0-9_]{30,}",
            format!("${{1}}${{2}}:{SECRET}"),
        ),
    ]
    .into_iter()
    .map(|(pattern, mask)| (Regex::new(pattern).unwrap(), mask))
    .collect()
});

/// `NAME=value` at the start of a line, behind a `12|` line-number gutter, as the stored results of the earlier
/// `read_file` tool hold.
static ASSIGNMENT: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?m)^((?:\d+\|)?[ \t]*(?:export[ \t]+)?([A-Za-z_][A-Za-z0-9_]*)=)([^\n]*)")
        .unwrap()
});

/// A name is secret when one of its "_"-separated parts is one of these; `KEYBOARD` is not.
const SECRET_PARTS: &[&str] = &[
    "APIKEY",
    "KEY",
    "TOKEN",
    "SECRET",
    "PASSWORD",
    "PASSWD",
    "PASS",
    "PW",
    "CREDENTIAL",
    "CREDENTIALS",
    "AUTH",
];

/// Password names mask a path too; other names keep one (`SSH_AUTH_SOCK=/run/agent.sock`).
const PASSWORD_PARTS: &[&str] = &["PASSWORD", "PASSWD", "PASS", "PW"];

/// An identifier, including `api-key`, `api.key` and `accessToken`'s letters.
const FIELD_NAME: &str = r"[A-Za-z_][A-Za-z0-9_.\-]*";

static JSON_FIELD: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(&format!(
        r#"(?i)"(?P<name>{FIELD_NAME})"\s*:\s*"(?P<value>(?:\\.|[^"\\])*)""#
    ))
    .unwrap()
});

static JSON_FIELD_SINGLE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(&format!(
        r"(?i)'(?P<name>{FIELD_NAME})'\s*:\s*'(?P<value>(?:\\.|[^'\\])*)'"
    ))
    .unwrap()
});

static QUOTED_FIELD: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(&format!(
        r#"(?i)(?P<name>{FIELD_NAME})\s*=\s*"(?P<value>(?:\\.|[^"\\])*)""#
    ))
    .unwrap()
});

static QUOTED_FIELD_SINGLE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(&format!(
        r"(?i)(?P<name>{FIELD_NAME})\s*=\s*'(?P<value>(?:\\.|[^'\\])*)'"
    ))
    .unwrap()
});

/// One token after a colon, at the end of the line or before `,`, `;` or `&`. Spaces, tabs and a
/// carriage return after the token stay outside it. A `.`, `!` or `?` stays inside the token.
/// More words after the colon stay, because a space ends the token.
static COLON_FIELD: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(&format!(
        r#"(?im)(?P<name>{FIELD_NAME})\s*:\s*(?P<value>[^\s,;&|"']+)[ \t]*\r?(?:$|[,;&])"#
    ))
    .unwrap()
});

/// The redaction of `text` read from a file. `secret_file` marks a source whose assignments
/// carry secrets, such as a shell rc, so their values are masked too. Every caller also masks a
/// secret-named field in JSON, a quoted value, a form body or after a colon. Private key blocks
/// are not masked here: a page may hold part of one, so [`KeyBlocks`] masks them while the file
/// is read.
pub fn file_content(text: &str, secret_file: bool) -> String {
    let mut text = prefixed(text);
    for (pattern, mask) in PATTERNS.iter() {
        text = pattern.replace_all(&text, mask.as_str()).into_owned();
    }
    // Before the line-start pass, so a form that starts with the secret name keeps the later pairs.
    text = secret_fields(&text);
    if secret_file {
        text = ASSIGNMENT
            .replace_all(&text, |caps: &Captures| {
                format!("{}{}", &caps[1], assigned(&caps[2], &caps[3]))
            })
            .into_owned();
    }
    text
}

/// Masks a secret-named field. The last part of the name is the secret word, so `token_count` and
/// `password_policy` stay. A clock after a colon stays, and so does a sentence with more words
/// after the colon.
fn secret_fields(text: &str) -> String {
    let mut text = mask_fields(text, &JSON_FIELD, false);
    text = mask_fields(&text, &JSON_FIELD_SINGLE, false);
    text = mask_fields(&text, &QUOTED_FIELD, false);
    text = mask_fields(&text, &QUOTED_FIELD_SINGLE, false);
    text = form_fields(&text);
    mask_fields(&text, &COLON_FIELD, true)
}

/// `name=value` pairs joined by an unescaped `&`. The whole name is classified, so `monkey` is
/// not `key` and `accessToken` is. A pair may also start after a newline or the `12|` gutter
/// that the stored results of the earlier `read_file` tool hold. An empty value still
/// makes a pair. A run is only the pairs joined to each other, so one shell assignment stays whole.
fn form_fields(text: &str) -> String {
    if !text.contains('&') {
        return text.to_owned();
    }
    let mut out = String::with_capacity(text.len());
    let bytes = text.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if form_bound(text, i)
            && let Some(end) = form_run(text, i)
        {
            out.push_str(&mask_run(&text[i..end]));
            i = end;
            continue;
        }
        let ch = text[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

/// The end of two or more pairs joined by `&`, starting at `at`. `None` when `at` is not a form.
fn form_run(text: &str, at: usize) -> Option<usize> {
    let bytes = text.as_bytes();
    let mut pairs = 0;
    let mut i = at;
    loop {
        let end = form_pair(text, i)?;
        pairs += 1;
        if end >= bytes.len() || bytes[end] != b'&' {
            return (pairs >= 2).then_some(end);
        }
        let next = end + 1;
        if form_pair(text, next).is_none() {
            return (pairs >= 2).then_some(end);
        }
        i = next;
    }
}

fn mask_run(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let bytes = text.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        let Some(end) = form_pair(text, i) else {
            break;
        };
        let pair = &text[i..end];
        let eq = pair.find('=').unwrap();
        let name = &pair[..eq];
        let value = &pair[eq + 1..];
        out.push_str(name);
        out.push('=');
        if conceal(name, value, false) {
            out.push_str(SECRET);
        } else {
            out.push_str(value);
        }
        i = end;
        if i < bytes.len() && bytes[i] == b'&' {
            out.push('&');
            i += 1;
        }
    }
    out
}

/// A pair starts at the beginning, after an unescaped `&` or a newline, or after a `12|` gutter.
fn form_bound(text: &str, i: usize) -> bool {
    if i == 0 {
        return true;
    }
    let bytes = text.as_bytes();
    match bytes[i - 1] {
        b'&' if i < 2 || bytes[i - 2] != b'\\' => true,
        b'\n' | b'\r' => true,
        // Only the digits touching this bar. A search back to the line start would rescan the prefix at every bar.
        b'|' => {
            let mut at = i - 1;
            while at > 0 && bytes[at - 1].is_ascii_digit() {
                at -= 1;
            }
            at < i - 1 && (at == 0 || bytes[at - 1] == b'\n' || bytes[at - 1] == b'\r')
        }
        _ => false,
    }
}

/// The end of a `name=value` at `at`. The name scan stops at the first byte that cannot be a name,
/// and an escaped `\&` stays inside the value. `None` when `at` is not a pair.
fn form_pair(text: &str, at: usize) -> Option<usize> {
    let bytes = text.as_bytes();
    let mut i = at;
    if i >= bytes.len() || !name_byte(bytes[i]) {
        return None;
    }
    i += 1;
    while i < bytes.len() && name_byte(bytes[i]) {
        i += 1;
    }
    if i >= bytes.len() || bytes[i] != b'=' {
        return None;
    }
    let value_at = i + 1;
    Some(value_stop(bytes, value_at))
}

fn name_byte(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-' | b'.')
}

/// The first unescaped `&`, whitespace or quote at or after `at`, else the end of `bytes`.
/// `\&`, `\"` and `\'` stay inside the value.
fn value_stop(bytes: &[u8], mut i: usize) -> usize {
    while i < bytes.len() {
        match bytes[i] {
            b'\\' if i + 1 < bytes.len() && matches!(bytes[i + 1], b'&' | b'"' | b'\'') => i += 2,
            b'&' | b' ' | b'\t' | b'\n' | b'\r' | b'"' | b'\'' => return i,
            _ => i += 1,
        }
    }
    bytes.len()
}

fn mask_fields(text: &str, pattern: &Regex, reject_clock: bool) -> String {
    pattern
        .replace_all(text, |caps: &Captures| mask_field(caps, reject_clock))
        .into_owned()
}

fn mask_field(caps: &Captures, reject_clock: bool) -> String {
    let whole = caps.get(0).unwrap();
    let value = caps.name("value").unwrap();
    let mut value_str = value.as_str();
    let mut end = value.end();
    // A final `.`, `!` or `?` is sentence punctuation. Dots inside the token stay in the value.
    if reject_clock && matches!(value_str.as_bytes().last(), Some(b'.' | b'!' | b'?')) {
        value_str = &value_str[..value_str.len() - 1];
        end -= 1;
    }
    if !conceal(caps.name("name").unwrap().as_str(), value_str, reject_clock) {
        return whole.as_str().to_owned();
    }
    let start = value.start() - whole.start();
    let end = end - whole.start();
    let text = whole.as_str();
    let mut out = String::with_capacity(text.len() - (end - start) + SECRET.len());
    out.push_str(&text[..start]);
    out.push_str(SECRET);
    out.push_str(&text[end..]);
    out
}

/// Whether the value of a field named `name` is masked. A `$` reference, an existing mask and a
/// path stay. A password name masks a path. A clock stays when `reject_clock` is set.
fn conceal(name: &str, value: &str, reject_clock: bool) -> bool {
    if value.is_empty() || !named(name, SECRET_PARTS) {
        return false;
    }
    if value.starts_with('$')
        || value.starts_with("«redacted")
        || value == "***"
        || (reject_clock && clock(value))
        || (value.starts_with(['/', '~']) && !named(name, PASSWORD_PARTS))
    {
        return false;
    }
    true
}

/// The name's last `_`, `-`, `.` or camelCase part is one of `parts`.
fn named(name: &str, parts: &[&str]) -> bool {
    let last = last_part(name);
    parts.contains(&last.as_str())
}

fn last_part(name: &str) -> String {
    let tail = name.rsplit(['_', '-', '.']).next().unwrap_or(name);
    let bytes = tail.as_bytes();
    let mut at = 0;
    for i in 1..bytes.len() {
        if bytes[i].is_ascii_uppercase() && bytes[i - 1].is_ascii_lowercase() {
            at = i;
        }
    }
    tail[at..].to_ascii_uppercase()
}

/// `H:MM` or `H:MM:SS`. A password that is only a clock stays after a colon.
fn clock(value: &str) -> bool {
    let mut parts = value.split(':');
    let (Some(hour), Some(minute)) = (parts.next(), parts.next()) else {
        return false;
    };
    let second = parts.next();
    if parts.next().is_some() {
        return false;
    }
    let digits =
        |text: &str, len: usize| text.len() == len && text.bytes().all(|b| b.is_ascii_digit());
    (hour.len() == 1 || hour.len() == 2)
        && hour.bytes().all(|b| b.is_ascii_digit())
        && digits(minute, 2)
        && second.is_none_or(|text| digits(text, 2))
}

/// Whether `text` holds a credential that one of the known prefixes marks.
pub fn holds_secret(text: &str) -> bool {
    prefixed(text) != text
}

/// Whether the redactor of file content would mask part of `text`: a token, a key, a credential in a URL or header,
/// or a secret-named field. A line on the person's page reaches every agent's prompt, so the person refiner and
/// `remember` keep none that this finds.
pub fn would_mask(text: &str) -> bool {
    file_content(text, true) != text
}

/// URL parameter names whose value is a credential, matched decoded and lower-cased; `_SENSITIVE_QUERY_PARAMS` of
/// agent/redact.py.
const SENSITIVE_URL_PARAMS: &[&str] = &[
    "access_token",
    "refresh_token",
    "id_token",
    "token",
    "api_key",
    "apikey",
    "client_secret",
    "password",
    "auth",
    "jwt",
    "session",
    "secret",
    "key",
    "code",
    "signature",
    "x-amz-signature",
    "x-goog-signature",
    "sig",
];

/// A parameter: the delimiter, the name, and the value up to the next delimiter, space, quote or angle bracket.
static URL_PARAM: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r#"([?#&;])([A-Za-z0-9_.~+%\-]+)=([^#&;\s"'<>]*)"#).unwrap());

/// The userinfo of an absolute or network-path URL: everything between `//` and the `@` before the host.
static URL_USERINFO: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"//[^/\s?#@]+@").unwrap());

/// `text` with the value of every credential-named URL parameter as `***` and every URL userinfo as `***:***`; the
/// delimiters, names, hosts, paths and other parameters stay byte for byte. This is `_redact_strict_url_credentials`
/// of agent/redact.py with its masks, so a text the Python intake masked reads the same masked here.
pub fn url_credentials(text: &str) -> String {
    let text = URL_PARAM.replace_all(text, |caps: &Captures| {
        if SENSITIVE_URL_PARAMS.contains(&canonical_url_param_name(&caps[2]).as_str()) {
            format!("{}{}=***", &caps[1], &caps[2])
        } else {
            caps[0].to_owned()
        }
    });
    URL_USERINFO.replace_all(&text, "//***:***@").into_owned()
}

/// A parameter name decoded as Python's `unquote_plus` decodes it, up to three rounds until it stops changing, and
/// case-folded; a hyphenated name outside the set is read with `_` for `-`.
fn canonical_url_param_name(name: &str) -> String {
    let mut decoded = name.to_owned();
    for _ in 0..3 {
        // A decoded `&` or `=` is a character of the name, not a separator for the form parser.
        let escaped = decoded.replace('&', "%26").replace('=', "%3D");
        let next: String = url::form_urlencoded::parse(escaped.as_bytes())
            .map(|(name, _)| name.into_owned())
            .collect();
        if next == decoded {
            break;
        }
        decoded = next;
    }
    // Python folds with `casefold`, which also writes `ß` as `ss` and `ſ` as `s`; no other fold reaches a letter of
    // a name in the set.
    let folded = decoded.to_lowercase().replace('ß', "ss").replace('ſ', "s");
    if SENSITIVE_URL_PARAMS.contains(&folded.as_str()) {
        folded
    } else {
        folded.replace('-', "_")
    }
}

fn prefixed(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut last = 0;
    let mut from = 0;
    while let Some(found) = PREFIX.find_at(text, from) {
        let before = text[..found.start()].chars().next_back();
        let after = text[found.end()..].chars().next();
        if before.is_some_and(token_char) || after.is_some_and(token_char) {
            // A match inside a word (`task-a.sk-…`) can run on over a real key, so look again one character on.
            from = found.start()
                + text[found.start()..]
                    .chars()
                    .next()
                    .map_or(1, char::len_utf8);
            continue;
        }
        let label = PREFIXES
            .iter()
            .find(|(prefix, _)| found.as_str().starts_with(prefix))
            .map_or("", |(prefix, _)| prefix);
        out.push_str(&text[last..found.start()]);
        out.push_str(&format!("«redacted:{label}…»"));
        last = found.end();
        from = last;
    }
    out.push_str(&text[last..]);
    out
}

/// The value of an assignment to `name`, masked when the name is secret and the value is not a
/// reference, a path or a mask already.
fn assigned(name: &str, value: &str) -> String {
    let parts: Vec<String> = name.split('_').map(str::to_ascii_uppercase).collect();
    let has = |set: &[&str]| parts.iter().any(|part| set.contains(&part.as_str()));
    let (quote, inner, rest) = match value
        .chars()
        .next()
        .filter(|&q| q == '"' || q == '\'')
        .and_then(|q| closing_quote(value, q))
    {
        Some(end) => (&value[..1], &value[1..end], &value[end..]),
        None => {
            let end = value.find(char::is_whitespace).unwrap_or(value.len());
            ("", &value[..end], &value[end..])
        }
    };
    let keep = inner.is_empty()
        || inner.starts_with('$')
        || inner.starts_with("«redacted")
        || inner == "***"
        || (inner.starts_with(['/', '~']) && !has(PASSWORD_PARTS));
    if keep || !has(SECRET_PARTS) {
        return value.to_owned();
    }
    format!("{quote}{SECRET}{rest}")
}

/// The byte offset of the closing `quote` for a value starting with `quote`, skipping backslash escapes inside
/// double quotes.
fn closing_quote(value: &str, quote: char) -> Option<usize> {
    let mut chars = value.char_indices().skip(1);
    while let Some((i, ch)) = chars.next() {
        if quote == '"' && ch == '\\' {
            chars.next();
        } else if ch == quote {
            return Some(i);
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exact_masks_every_occurrence_of_each_value() {
        let secrets = vec!["Bearer abc".to_owned(), "abc".to_owned()];

        assert_eq!(
            exact(&secrets, "sent Bearer abc and abc"),
            format!("sent {SECRET} and {SECRET}")
        );
        assert_eq!(exact(&[], "abc"), "abc");
        assert_eq!(exact(&[String::new()], "abc"), "abc");
    }

    #[test]
    fn a_value_split_between_two_pushes_is_masked_at_every_split() {
        let output = "id: pässwörd-7 ok".as_bytes();

        for split in 0..=output.len() {
            let mut mask = Exact::new(["pässwörd-7"]);
            let mut read = mask.push(&output[..split]);
            read.extend(mask.push(&output[split..]));
            read.extend(mask.end());
            assert_eq!(
                read,
                format!("id: {SECRET} ok").as_bytes(),
                "split at {split}"
            );
        }
    }

    #[test]
    fn each_value_is_masked_with_its_own_label_at_every_split() {
        let output = b"a=mail-pass-7f3k b=mail-key-90xq";

        for split in 0..=output.len() {
            let mut mask = Exact::labelled([
                (
                    b"mail-pass-7f3k".to_vec(),
                    b"[secret MAIL_PASSWORD]".to_vec(),
                ),
                (b"mail-key-90xq".to_vec(), b"[secret MAIL_KEY]".to_vec()),
            ]);
            let mut read = mask.push(&output[..split]);
            read.extend(mask.push(&output[split..]));
            read.extend(mask.end());
            assert_eq!(
                read, b"a=[secret MAIL_PASSWORD] b=[secret MAIL_KEY]",
                "split at {split}"
            );
        }
    }

    #[test]
    fn a_value_that_holds_another_is_masked_whole() {
        let mut mask = Exact::new(["qjx", "token-qjx-long"]);

        assert_eq!(mask.push(b"id token-qjx"), b"id ");
        assert_eq!(mask.held(), b"token-qjx");
        assert_eq!(mask.end(), format!("token-{SECRET}").as_bytes());
        assert_eq!(
            mask.push(b"-long and qjx"),
            format!("{SECRET} and {SECRET}").as_bytes()
        );
        assert_eq!(
            exact(
                &["token-qjx-long".to_owned(), "qjx".to_owned()],
                "id token-qjx-long and qjx"
            ),
            format!("id {SECRET} and {SECRET}")
        );
    }

    #[test]
    fn a_secret_named_field_is_masked_and_ordinary_text_stays() {
        let mask = |text: &str| text.replace("hunter2", SECRET).replace("abc123xyz", SECRET);
        let masked = [
            r#"{"user":"casey","password":"hunter2"}"#,
            r#"{"accessToken":"abc123xyz"}"#,
            "{'api_key': 'abc123xyz'}",
            r#"login password="hunter2" now"#,
            "set token='abc123xyz' please",
            "a=1&password=hunter2&b=2",
            "password=hunter2&a=1",
            "a=&password=hunter2",
            "password=hunter2&a=",
            "a=1&accessToken=abc123xyz",
            "1|password=hunter2&a=1",
            "note\npassword=hunter2&a=1",
            "user casey password: hunter2",
            "password: hunter2",
            "password: hunter2 ",
            "password: hunter2\r\n",
        ];
        let kept = [
            "I reset the password yesterday",
            "Remember the password: never write it down",
            r#""token_count": 12"#,
            "token_count: 12",
            "password_policy: strict",
            "The meeting is at: 09:15",
            "password: 09:15",
            "Call 415-555-0199 or +82 10 1234 5678 tomorrow",
            "a=1&phone=415-555-0199",
            "a=1&token_count=12",
            "a=1&password_policy=strict",
            "keyboard=clicky&a=1",
            "monkey=banana&a=1",
            "a|password=hunter2&b=1",
            "I set password=hunter2 in prose",
            "a=1&token=/usr/bin",
            "a=1&token=$HOME",
            "a=1&password=$HOME",
            "tokenizer: cl100k",
        ];
        for secret_file in [false, true] {
            for text in masked {
                assert_eq!(
                    file_content(text, secret_file),
                    mask(text),
                    "secret_file={secret_file} {text}"
                );
            }
            for text in kept {
                assert_eq!(
                    file_content(text, secret_file),
                    text,
                    "secret_file={secret_file} {text}"
                );
            }
        }
        let assignments = [
            ("export API_KEY=abc123xyz\n", false, false),
            ("export API_KEY=abc123xyz\n", true, true),
            ("KEYBOARD=clicky\n", true, false),
            ("SSH_AUTH_SOCK=/run/agent.sock\n", true, false),
        ];
        for (text, secret_file, hide) in assignments {
            let expected = if hide { mask(text) } else { text.to_owned() };
            assert_eq!(
                file_content(text, secret_file),
                expected,
                "secret_file={secret_file} {text}"
            );
        }
        assert_eq!(
            file_content("a=1&password=/tmp/hunter2", false),
            format!("a=1&password={SECRET}")
        );
        assert_eq!(
            file_content("password: alpha.beta.gamma", false),
            format!("password: {SECRET}")
        );
        assert_eq!(
            file_content(r#"{"password":"alpha\"beta"}"#, false),
            format!(r#"{{"password":"{SECRET}"}}"#)
        );
        assert_eq!(
            file_content(r#"login password="alpha\"beta" now"#, false),
            format!(r#"login password="{SECRET}" now"#)
        );
        assert_eq!(
            file_content(r"{'api_key': 'alpha\'beta'}", false),
            format!("{{'api_key': '{SECRET}'}}")
        );
        assert_eq!(
            file_content("PASSWORD=alpha\\&beta\n", true),
            format!("PASSWORD={SECRET}\n")
        );
        assert_eq!(
            file_content("PASSWORD=alpha\\&beta\n", false),
            "PASSWORD=alpha\\&beta\n"
        );
        assert_eq!(
            file_content("PASSWORD=alpha\\\"beta\nX=1&Y=2\n", true),
            format!("PASSWORD={SECRET}\nX=1&Y=2\n")
        );
    }

    #[test]
    fn double_quoted_assignment_skips_escaped_quotes_and_keeps_even_backslashes() {
        assert_eq!(
            file_content(r#"MY_PASSWORD_VALUE="a\"secret""#, true),
            format!(r#"MY_PASSWORD_VALUE="{SECRET}""#)
        );
        assert_eq!(
            file_content(r#"MY_PASSWORD_VALUE="a\\" # keep"#, true),
            format!(r#"MY_PASSWORD_VALUE="{SECRET}" # keep"#)
        );
    }

    #[test]
    fn a_mib_line_of_bars_is_read_within_two_seconds() {
        let mut line = String::with_capacity(1024 * 1024 + 1);
        while line.len() < 1024 * 1024 {
            line.push_str("ab|");
        }
        line.push('&');
        let started = std::time::Instant::now();
        let read = file_content(&line, false);
        assert!(
            started.elapsed() < std::time::Duration::from_secs(2),
            "took {:?}",
            started.elapsed()
        );
        assert_eq!(read, line);
    }
}
