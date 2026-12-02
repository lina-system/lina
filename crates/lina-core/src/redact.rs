//! Redaction of text read from a file before the model sees it. Every mask is a sentinel that
//! holds no character of the secret, so a model that writes it back cannot store half a key.

use std::sync::LazyLock;

use regex::{Captures, Regex, bytes};

const SECRET: &str = "«redacted-secret»";

/// What every line a private key block touches shows after its `N|` gutter.
pub const KEY_MASK: &str = "[REDACTED PRIVATE KEY]";

/// A marker never holds a newline, so it is found within one line. Its label is bounded, far above
/// the longest real one (`ENCRYPTED`), so a marker that straddles two reads fits in the tail.
static KEY_MARKER: LazyLock<bytes::Regex> =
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

/// `NAME=value` at the start of a line, behind the `12|` gutter read_file renders.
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

/// The redaction of `text` read from a file. `secret_file` marks a source whose assignments
/// carry secrets, such as a shell rc, so their values are masked too. Private key blocks are not
/// masked here: a page may hold part of one, so [`KeyBlocks`] masks them while the file is read.
pub fn file_content(text: &str, secret_file: bool) -> String {
    let mut text = prefixed(text);
    for (pattern, mask) in PATTERNS.iter() {
        text = pattern.replace_all(&text, mask.as_str()).into_owned();
    }
    if secret_file {
        text = ASSIGNMENT
            .replace_all(&text, |caps: &Captures| {
                format!("{}{}", &caps[1], assigned(&caps[2], &caps[3]))
            })
            .into_owned();
    }
    text
}

/// Whether `text` holds a credential that one of the known prefixes marks.
pub fn holds_secret(text: &str) -> bool {
    prefixed(text) != text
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
    let (quote, inner, rest) = match value.chars().next() {
        Some(q @ ('"' | '\'')) if value[1..].contains(q) => {
            let end = 1 + value[1..].find(q).unwrap();
            (&value[..1], &value[1..end], &value[end..])
        }
        _ => {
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
