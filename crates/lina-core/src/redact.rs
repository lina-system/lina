//! Redaction of text read from a file before the model sees it. Every mask is a sentinel that
//! holds no character of the secret, so a model that writes it back cannot store half a key.

use std::sync::LazyLock;

use regex::{Captures, Regex};

const SECRET: &str = "«redacted-secret»";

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
        (
            r"-----BEGIN[A-Z ]*PRIVATE KEY-----[\s\S]*?-----END[A-Z ]*PRIVATE KEY-----",
            "[REDACTED PRIVATE KEY]".to_owned(),
        ),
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
/// carry secrets, such as a shell rc, so their values are masked too.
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

fn prefixed(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut last = 0;
    for found in PREFIX.find_iter(text) {
        let before = text[..found.start()].chars().next_back();
        let after = text[found.end()..].chars().next();
        if before.is_some_and(token_char) || after.is_some_and(token_char) {
            continue;
        }
        let label = PREFIXES
            .iter()
            .find(|(prefix, _)| found.as_str().starts_with(prefix))
            .map_or("", |(prefix, _)| prefix);
        out.push_str(&text[last..found.start()]);
        out.push_str(&format!("«redacted:{label}…»"));
        last = found.end();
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
