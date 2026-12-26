//! Redacts text before the model sees it: file content and exact secret values.
//! Masks hold no secret characters so a model writing them back cannot leak partial keys.

use std::borrow::Cow;
use std::cmp::Reverse;
use std::sync::LazyLock;

use regex::{Captures, Match, Regex, bytes};
use serde_json::Value;

mod numbers;

pub use numbers::luhn;

pub const SECRET: &str = "«redacted-secret»";

/// `text` with every occurrence of each of `values`, in the order given, as [`SECRET`]; an empty value masks nothing.
pub fn exact(values: &[String], text: &str) -> String {
    let pairs: Vec<(&str, &str)> = values.iter().map(|v| (v.as_str(), SECRET)).collect();
    let (out, _) = masked(&pairs, text.as_bytes(), true);
    String::from_utf8(out).expect("whole UTF-8 values replaced in UTF-8 text leave UTF-8")
}

/// Removes control characters other than line ends and tabs so dropped bytes cannot split a secret before masking.
pub fn strip_dropped_controls(text: &str) -> String {
    text.chars()
        .filter(|&c| !c.is_control() || matches!(c, '\r' | '\n' | '\t'))
        .collect()
}

/// Masks `hidden` (longest first) then [`file_content`] in secret-file mode, before any card cut so no secret leaks at the cut.
pub fn card(text: &str, hidden: &[String]) -> String {
    file_content(&exact(hidden, text), true)
}

#[derive(Default)]
pub struct Exact {
    /// Longest value first so a value containing another is masked whole.
    values: Vec<(Vec<u8>, Vec<u8>)>,
    held: Vec<u8>,
}

impl Exact {
    pub fn new<'a>(values: impl IntoIterator<Item = &'a str>) -> Self {
        let mask = SECRET.as_bytes();
        Self::labelled(values.into_iter().map(|v| (v.into(), mask.into())))
    }

    pub fn labelled(values: impl IntoIterator<Item = (Vec<u8>, Vec<u8>)>) -> Self {
        let mut values: Vec<_> = values.into_iter().filter(|(v, _)| !v.is_empty()).collect();
        values.sort_by_key(|(v, _)| Reverse(v.len()));
        Self {
            values,
            held: Vec::new(),
        }
    }

    pub fn push(&mut self, bytes: &[u8]) -> Vec<u8> {
        self.held.extend_from_slice(bytes);
        let (out, read) = masked(&self.values, &self.held, false);
        self.held.drain(..read);
        out
    }

    pub fn held(&self) -> &[u8] {
        &self.held
    }
    pub fn end(&self) -> Vec<u8> {
        masked(&self.values, &self.held, true).0
    }
}

fn masked(
    values: &[(impl AsRef<[u8]>, impl AsRef<[u8]>)],
    text: &[u8],
    end: bool,
) -> (Vec<u8>, usize) {
    let mut out = Vec::with_capacity(text.len());
    let mut at = 0;
    'scan: while at < text.len() {
        let rest = &text[at..];
        for (val, mask) in values
            .iter()
            .map(|(v, m)| (v.as_ref(), m.as_ref()))
            .filter(|(v, _)| !v.is_empty())
        {
            if rest.starts_with(val) {
                out.extend_from_slice(mask);
                at += val.len();
                continue 'scan;
            }
            // Hold back a prefix in case more bytes complete a longer secret before a shorter one matches.
            if !end && val.starts_with(rest) {
                break 'scan;
            }
        }
        out.push(text[at]);
        at += 1;
    }
    (out, at)
}

pub const KEY_MASK: &str = "[REDACTED PRIVATE KEY]";

/// Bounded label (`ENCRYPTED`, etc.) so a marker straddling two reads fits in `MARKER_BYTES`.
pub static KEY_MARKER: LazyLock<bytes::Regex> =
    LazyLock::new(|| bytes::Regex::new("-----(BEGIN|END)[A-Z ]{0,48}PRIVATE KEY-----").unwrap());

const MARKER_BYTES: usize = 10 + 48 + 16;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum KeyLine {
    #[default]
    Clear,
    Inside,
    Closes,
}

/// Tracks private key blocks across chunked reads of a file; an unclosed BEGIN is not a block.
#[derive(Default)]
pub struct KeyBlocks {
    open: bool,
    line: KeyLine,
    tail: Vec<u8>,
}

impl KeyBlocks {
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
            // Skip markers that already ended inside `self.tail` on the prior read.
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
        self.tail = text[text.len().saturating_sub(MARKER_BYTES - 1)..].to_vec();
    }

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

fn mask_key_blocks(text: &str, cut: bool) -> String {
    let mut lines: Vec<&str> = text.split('\n').collect();
    // When `cut`, line 0 may already be inside a block until a marker shows otherwise.
    let (mut open, mut leading) = (cut.then_some(0), cut);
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
    if cut
        && !leading
        && let Some(from) = open
    {
        lines[from..].fill(KEY_MASK);
    }
    lines.join("\n")
}

pub fn key_blocks(text: &str) -> String {
    mask_key_blocks(text, false)
}
pub fn cut_key_blocks(text: &str) -> String {
    mask_key_blocks(text, true)
}

const A10: &str = "[A-Za-z0-9]{10,}";
const A30: &str = "[A-Za-z0-9]{30,}";
const W10: &str = "[A-Za-z0-9_-]{10,}";
const U10: &str = "[A-Za-z0-9_]{10,}";
const D10: &str = "[A-Za-z0-9_.-]{10,}";

#[rustfmt::skip]
const PREFIX_GROUPS: &[(&str, &str)] = &[
    // Ends on a non-dot character and never spans "..", so sentence punctuation stays.
    ("sk-", r"[A-Za-z0-9_-](?:\.?[A-Za-z0-9_-]){9,}"),
    ("ctx7sk- fal_ bb_live_ SG. pypi- glpat- gloas- gldt- glcbt- glptt- glft- glimt- glagent- glsoat- glffct- glwt- GR1348941", W10),
    ("ghp_ gho_ ghu_ ghs_ ghr_ pplx- fc- sk_live_ sk_test_ rk_live_ hf_ r8_ npm_ dop_v1_ doo_v1_ tvly- exa_ gsk_ syt_ retaindb_ hsk- mem0_ brv_ ntn_", A10),
    ("github_pat_ sk_", U10),
    ("xapp-", r"\d+-[A-Za-z0-9-]{10,}"),
    ("xox", "[baprs]-[A-Za-z0-9-]{10,}"),
    ("AIza", "[A-Za-z0-9_-]{30,}"),
    ("gAAAA", "[A-Za-z0-9_=-]{20,}"),
    ("AKIA", "[A-Z0-9]{16}"),
    // Opaque body without "_" or "-" separates a key from `am_example_identifier`.
    ("am_", "(?:org_)?[A-Za-z0-9]{20,}"),
    ("xai- fw- fw_ fpk_", A30),
    ("glrt- glrtr-", D10),
    ("pk-lf-", "[A-Za-z0-9-]{8,}"),
];

/// Prefixes that are looked for last, as [`masked_last`] says: in `ASIA…:secret` a field's rule hides both parts, and a
/// mask on the first would leave it the second.
#[rustfmt::skip]
const LATE_PREFIX_GROUPS: &[(&str, &str)] = &[
    ("rk_test_ whsec_", A10),
    // With its second part, which [`masked_last`] adds to a key that stands by itself.
    ("SG.", r"[A-Za-z0-9_-]{10,}(?:\.[A-Za-z0-9_-]{20,})?"),
    ("ASIA", "[A-Z0-9]{16}"),
    // Capitals head names too (`GITHUB_PAT_FOR_RELEASES`), so only the length of a real key counts.
    ("GHP_ GHO_ GHU_ GHS_ GHR_", "[A-Za-z0-9]{36,}"),
    ("GITHUB_PAT_", "[A-Za-z0-9_]{36,}"),
];

fn token_char(ch: char) -> bool {
    ch.is_ascii_alphanumeric() || ch == '_' || ch == '-'
}

struct PrefixMatcher {
    starts: Box<[[u8; 128]; 128]>,
    buckets: Vec<Vec<usize>>,
    /// The prefix, its body and whether it is one of [`LATE_PREFIX_GROUPS`].
    rules: Vec<(&'static str, usize, bool)>,
    bodies: Vec<Regex>,
}

/// Indexes literal prefixes by their first two ASCII bytes so text without any candidate pair
/// skips regex matching (the combined alternation triggers false-positive fallbacks on `a`/`b`).
static PREFIX: LazyLock<PrefixMatcher> = LazyLock::new(|| {
    let mut starts = Box::new([[0u8; 128]; 128]);
    let mut buckets: Vec<Vec<usize>> = Vec::new();
    let mut rules = Vec::new();
    let mut bodies = Vec::new();
    let groups = PREFIX_GROUPS.iter().map(|group| (group, false));
    let late_groups = LATE_PREFIX_GROUPS.iter().map(|group| (group, true));
    // The late rules first, so that the late pass reads a prefix of both lists by its longer body.
    for (&(group, body), late) in late_groups.chain(groups) {
        let body_idx = bodies.len();
        bodies.push(Regex::new(&format!(r"\A{body}")).unwrap());
        for prefix in group.split_ascii_whitespace() {
            let pb = prefix.as_bytes();
            assert!(prefix.is_ascii() && pb.len() >= 2);
            let slot = &mut starts[pb[0] as usize][pb[1] as usize];
            if *slot == 0 {
                buckets.push(Vec::new());
                *slot = u8::try_from(buckets.len()).expect("prefix bucket count fits in u8");
            }
            let rule_idx = rules.len();
            rules.push((prefix, body_idx, late));
            buckets[usize::from(*slot - 1)].push(rule_idx);
        }
    }
    PrefixMatcher {
        starts,
        buckets,
        rules,
        bodies,
    }
});

static PATTERNS: LazyLock<Vec<(Regex, String)>> = LazyLock::new(|| {
    let hdr = "x-api-key|x-goog-api-key|api-key|apikey|x-api-token|x-auth-token|x-access-token";
    let hdr_pat = format!(r#"(?i)((?:{hdr})\s*:\s*"?)(?:[^\s"\\]|\\[^\srnt])+"#);
    // Groups forbid whitespace/quotes where matching across lines or closing quotes would break syntax.
    let specs: &[(&str, &str)] = &[
        (
            r"(?i)((?:postgres(?:ql)?|mysql|mongodb(?:\+srv)?|redis|amqp)://[^:\s]+:)[^@\s]+(@)",
            "${1}***${2}",
        ),
        (
            r"(?i)((?:https?|wss?|git|ssh|ftp|ftps|sftp)://)[^\s:@/]{8,}(@\S+)",
            "${1}{S}${2}",
        ),
        (r"eyJ[A-Za-z0-9_-]{10,}(?:\.[A-Za-z0-9_=-]{4,}){0,2}", "{S}"),
        (
            r#"(?i)((?:Proxy-)?Authorization:\s*)([A-Za-z][\w.+-]*\s+)?[^\s"']+"#,
            "${1}${2}{S}",
        ),
        (&hdr_pat, "${1}{S}"),
    ];
    specs
        .iter()
        .map(|(p, m)| (Regex::new(p).unwrap(), m.replace("{S}", SECRET)))
        .collect()
});

static BOT_TOKEN: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"((?:bot)?\d{8,}):([-A-Za-z0-9_]{30,})").unwrap());

/// Keeps Telegram's numeric bot id while masking the secret after the colon. A key the core joins from its own ids
/// (`<run>:<claim>:<digest>`) has the same form when a UUID ends in eight digits, and stays.
fn bot_tokens(text: &str) -> Cow<'_, str> {
    BOT_TOKEN.replace_all(text, |c: &Captures| {
        let id_end = c.get(1).unwrap().end();
        if ends_in_uuid(&text[..id_end]) && (is_uuid(&c[2]) || is_digest(&c[2])) {
            c[0].to_owned()
        } else {
            format!("{}:{SECRET}", &c[1])
        }
    })
}

fn ends_in_uuid(text: &str) -> bool {
    let Some((before, id)) = text
        .len()
        .checked_sub(36)
        .and_then(|at| text.split_at_checked(at))
    else {
        return false;
    };
    is_uuid(id) && !before.chars().next_back().is_some_and(token_char)
}

fn is_uuid(text: &str) -> bool {
    text.len() == 36 && uuid::Uuid::try_parse(text).is_ok()
}

fn is_digest(text: &str) -> bool {
    text.len() == 64 && text.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

static ASSIGNMENT: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?m)^((?:\d+\|)?[ \t]*(?:export[ \t]+)?([A-Za-z_][A-Za-z0-9_]*)=)([^\n]*)")
        .unwrap()
});

/// Names that mean a secret whatever the value after them: `pw: 0000` is one.
const SECRET_NAMES: &str = "APIKEY PASSWORD PASSWD PW PIN TOKEN PASSCODE";
/// Names of a short-lived sign-in code. A booking's `confirmation code` is work text, so it is not one.
const CODE_NAMES: &str = "OTP TOTP HOTP";
/// A word before `CODE` that makes it a sign-in code (`verification_code`, `mfaCode`, `one-time code`).
const CODE_OWNERS: &str = "OTP TOTP VERIFICATION VERIFY SECURITY AUTH AUTHENTICATION LOGIN SIGNIN ACCESS MFA 2FA TFA TWOFACTOR PIN ONETIME";
/// Names that also head plain text (`Pass: 12`, `The key: simplicity`), so the value must look like a secret too.
const HINT_NAMES: &str = "KEY SECRET PASS AUTH CREDENTIAL CREDENTIALS";
/// A word before a hint name that says what it unlocks, which makes the whole name a secret one (`client_secret`, `db_pass`).
const NAME_OWNERS: &str =
    "API CLIENT APP AWS ACCESS PRIVATE AUTH SIGNING ENCRYPTION MASTER JWT DB SMTP ADMIN ROOT";
/// Password names mask a path too; other names keep one (`SSH_AUTH_SOCK=/run/agent.sock`).
const PASSWORD_PARTS: &str = "PASSWORD PASSWD PASS PW";

#[derive(Clone, Copy, PartialEq, Eq)]
enum Label {
    Secret,
    Hint,
    /// A sign-in code: masked when the value holds a digit, so `otp: enabled` and `인증번호 6자리` stay.
    Code,
}

/// The strength of the label in `words` (upper case): all of them when `whole_name`, else the last one and the word before it.
fn label(words: &[String], whole_name: bool) -> Option<Label> {
    let from = if whole_name { 0 } else { words.len() - 1 };
    let has = |set: &str| words[from..].iter().any(|w| has_part(set, w));
    let owned = words[from.saturating_sub(1)..]
        .windows(2)
        .any(|p| has_part(HINT_NAMES, &p[1]) && has_part(NAME_OWNERS, &p[0]));
    if has(SECRET_NAMES) || owned {
        Some(Label::Secret)
    } else if code_name(words) {
        Some(Label::Code)
    } else if has(HINT_NAMES) {
        Some(Label::Hint)
    } else {
        None
    }
}

/// Whether `words` (upper case) end in a sign-in code's name.
fn code_name(words: &[String]) -> bool {
    let Some((last, before)) = words.split_last() else {
        return false;
    };
    let owner =
        |n: usize| before.len() >= n && has_part(CODE_OWNERS, &before[before.len() - n..].concat());
    has_part(CODE_NAMES, last) || (last == "CODE" && (owner(1) || owner(2)))
}

fn convicts(label: Label, value: &str) -> bool {
    match label {
        Label::Secret => true,
        Label::Hint => looks_secret(value),
        Label::Code => value.chars().count() >= 4 && value.chars().any(|c| c.is_ascii_digit()),
    }
}

/// A value a hint label cannot vouch for must look random: a word, a country code or a count is not a secret.
fn looks_secret(value: &str) -> bool {
    let (mut letters, mut digits, mut flips, mut lower) = (false, false, 0, false);
    for ch in value.chars() {
        letters |= ch.is_alphabetic();
        digits |= ch.is_ascii_digit();
        flips += usize::from(lower && ch.is_uppercase());
        lower = ch.is_lowercase();
    }
    let len = value.chars().count();
    // Random base62 with no digit still flips case often; a camel-cased word flips once or twice.
    (len >= 8 && letters && digits) || (len >= 16 && flips >= 3)
}
const FIELD_NAME: &str = r"[A-Za-z_][A-Za-z0-9_.\-]*";
/// A field name in quotes that holds Korean.
const KOREAN_NAME: &str = r"[A-Za-z0-9_. \-\p{Hangul}]*\p{Hangul}[A-Za-z0-9_.\-]*";
/// The anchor and the tag YAML allows before a value: `&name`, `!!str`. A value without quotes is not looked for behind
/// them: `!secret name` and `&str` are no secrets.
const YAML_MARK: &str = r"(?:[&!][A-Za-z0-9_./!-]*|!<[^\s<>]*>)";

/// A field with its value in quotes: the pattern of a closed value, and of one no quote closes before the text ends.
struct Quoted {
    /// The quote around the value.
    quote: char,
    closed: Regex,
    open: Regex,
    /// A name without quotes before a colon, as in YAML: sentences and code hold it too, so [`plain_value`] judges it.
    plain: bool,
    /// The value stands in other quotes than its name. In code such a quote can also close a text: `'"token":' + t`.
    mixed: bool,
}

static FIELD_PATTERNS: LazyLock<(Vec<Quoted>, Regex)> = LazyLock::new(|| {
    let f = FIELD_NAME;
    let bare = format!(
        r"{f}|\p{{Hangul}}*(?:{KOREAN_PASSWORD}|{KOREAN_SECRET})|{KOREAN_CODE}|{KOREAN_HINT}"
    );
    // The next line can begin with its number, as in `13|`.
    let plain = format!(
        r"(?P<name>{bare})[ \t]*:(?:(?:[ \t]*{YAML_MARK}){{0,2}}[ \t]*\r?\n(?:\d+\|)?)?[ \t]*(?:{YAML_MARK}[ \t]+){{0,2}}"
    );
    let after =
        format!(r"\s*:(?:(?:\s*{YAML_MARK}){{0,2}}\s*\n\d+\|)?\s*(?:{YAML_MARK}\s+){{0,2}}");
    let double = format!(r#""(?P<name>{f}|{KOREAN_NAME})"{after}"#);
    let single = format!(r"'(?P<name>{f}|{KOREAN_NAME})'{after}");
    let quoted = [
        (double.clone(), '"', false, false),
        (single.clone(), '\'', false, false),
        (format!(r"(?P<name>{bare})\s*=\s*"), '"', false, false),
        (format!(r"(?P<name>{bare})\s*=\s*"), '\'', false, false),
        (plain.clone(), '"', true, false),
        (plain, '\'', true, false),
        (double, '\'', false, true),
        (single, '"', false, true),
    ];
    let colon = format!(r#"(?im)(?P<name>{f})\s*:\s*(?P<value>[^\s,;&|"']+)[ \t]*\r?(?:$|[,;&])"#);
    let quoted = quoted.into_iter().map(|(field, q, plain, mixed)| Quoted {
        quote: q,
        plain,
        mixed,
        closed: Regex::new(&format!(r"(?i){field}{q}(?P<value>(?:\\.|[^{q}\\])*){q}")).unwrap(),
        open: Regex::new(&format!(
            r"(?i){field}{q}(?P<value>(?s:\\.|[^{q}\\])*\\?)\z"
        ))
        .unwrap(),
    });
    (quoted.collect(), Regex::new(&colon).unwrap())
});

/// Redacts `text` read from a file. `secret_file` also masks shell assignments (e.g. rc files).
pub fn file_content(text: &str, secret_file: bool) -> String {
    masked_last(unjoined(text, secret_file))
}

/// The rules that every caller runs last: a mask inside a longer secret would hide that one from the other rules and leave
/// its rest readable.
fn masked_last(text: String) -> String {
    let text = match bearer_tokens(&text) {
        Cow::Owned(masked) => masked,
        Cow::Borrowed(_) => text,
    };
    let text = match prefixed(&text, true) {
        Cow::Owned(masked) => masked,
        Cow::Borrowed(_) => text,
    };
    match SENDGRID_REST.replace_all(&text, "$1") {
        Cow::Owned(masked) => masked,
        Cow::Borrowed(_) => text,
    }
}

/// The second part of a SendGrid key behind the mask of its first.
static SENDGRID_REST: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(«redacted:SG\.…»)\.[A-Za-z0-9_-]{20,}").unwrap());

/// Masks the token after `Bearer` outside of a header too. Text can go on there as well (`bearer authentication`), so what
/// reads as names stays.
fn bearer_tokens(text: &str) -> Cow<'_, str> {
    static BEARER: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?i)(?-u:\b)(bearer[ \t]+)([A-Za-z0-9._~+/=-]{19,}[A-Za-z0-9_~+/=-])").unwrap()
    });
    BEARER.replace_all(text, |c: &Captures| {
        if reads_as_name(&c[2]) {
            c[0].to_owned()
        } else {
            format!("{}{SECRET}", &c[1])
        }
    })
}

/// [`file_content`] without [`masked_last`].
fn unjoined(text: &str, secret_file: bool) -> String {
    let mut text = prefixed(text, false);
    for (pattern, mask) in PATTERNS.iter() {
        if let Cow::Owned(next) = pattern.replace_all(&text, mask.as_str()) {
            text = Cow::Owned(next);
        }
    }
    if let Cow::Owned(next) = bot_tokens(&text) {
        text = Cow::Owned(next);
    }
    // Before the line-start pass so a form starting with a secret name keeps the later pairs.
    if let Cow::Owned(next) = secret_fields(&text) {
        text = Cow::Owned(next);
    }
    if secret_file
        && let Cow::Owned(next) = ASSIGNMENT.replace_all(&text, |c: &Captures| {
            format!("{}{}", &c[1], assigned(&c[2], &c[3]))
        })
    {
        text = Cow::Owned(next);
    }
    text.into_owned()
}

fn secret_fields(text: &str) -> Cow<'_, str> {
    let (quoted, colon) = &*FIELD_PATTERNS;
    let mut out = quoted_fields(text, quoted);
    if let Cow::Owned(next) = form_fields(&out) {
        out = Cow::Owned(next);
    }
    if let Cow::Owned(next) = mask_fields(&out, colon, true) {
        out = Cow::Owned(next);
    }
    if let Cow::Owned(next) = korean_labels(&out) {
        out = Cow::Owned(next);
    }
    if let Cow::Owned(next) = code_phrases(&out) {
        out = Cow::Owned(next);
    }
    out
}

/// A sign-in code's name of words apart (`verification code`), which a field name cannot hold, then `:`, `=` or `is`.
/// Its word bounds are ASCII ones: a Unicode `\b` makes a text with any letter beyond ASCII search tens of times
/// slower (lina#1164), and the name and value are ASCII anyway.
static CODE_PHRASE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r#"(?i)(?-u:\b)(?P<name>(?:[A-Za-z0-9]+[ \t-]){1,3}code)(?:\s*[:=：]\s*|\s+is\s+)["'“‘]?(?P<value>[A-Za-z0-9-]+)(?-u:\b)"#,
    )
    .unwrap()
});

fn code_phrases(text: &str) -> Cow<'_, str> {
    CODE_PHRASE.replace_all(text, |caps: &Captures| {
        let whole = caps.get(0).unwrap();
        let words: Vec<String> = caps["name"]
            .split([' ', '\t', '-'])
            .filter(|w| !w.is_empty())
            .map(str::to_ascii_uppercase)
            .collect();
        let value = caps.name("value").unwrap();
        if !(code_name(&words) && convicts(Label::Code, value.as_str())) {
            return whole.as_str().to_owned();
        }
        let (start, end) = (value.start() - whole.start(), value.end() - whole.start());
        let w = whole.as_str();
        format!("{}{SECRET}{}", &w[..start], &w[end..])
    })
}

// A leading Hangul syllable is allowed before the password words (`임시비밀번호`) but not before the bare `키`, which ends `스키`.
// 토큰 is a hint: in Korean AI talk it also counts model tokens (`토큰 3000개`).
const KOREAN_PASSWORD: &str = r"비밀\s?번호|비번|암호|패스워드";
const KOREAN_SECRET: &str = r"패스코드|(?:핀|pin)\s?(?:번호|코드)|api\s?키";
const KOREAN_HINT: &str = r"토큰|인증\s?키|비밀\s?키|시크릿(?:\s?키)?|(?:^|[^\p{Hangul}])키";
// A sign-in code; a booking's 확인번호 and a card payment's 승인번호 are work text. ASCII bound as in CODE_PHRASE.
const KOREAN_CODE: &str =
    r"인증\s?(?:번호|코드)|보안\s?코드|일회용\s?(?:번호|코드)|(?-u:\b)otp(?:\s?(?:번호|코드))?";

static KOREAN_LABEL: LazyLock<Regex> = LazyLock::new(|| {
    // The value is an ASCII run so a particle after it (`hunter2야`) stays outside.
    Regex::new(&format!(
        r#"(?i)(?:(?P<secret>{KOREAN_PASSWORD}|{KOREAN_SECRET})|(?P<code>{KOREAN_CODE})|(?P<hint>{KOREAN_HINT}))(?:은|는|이|가)?(?:\s*[:=：]\s*|\s+)["'“‘]?(?P<value>[^\s\p{{Hangul}},;&|"'”’]+)"#
    ))
    .unwrap()
});

/// Masks the value after a Korean password, PIN or key label; the English labels go through [`FIELD_PATTERNS`].
fn korean_labels(text: &str) -> Cow<'_, str> {
    KOREAN_LABEL.replace_all(text, |caps: &Captures| {
        let whole = caps.get(0).unwrap();
        let value = caps.name("value").unwrap();
        let val = value.as_str().trim_end_matches(['.', '!', '?']);
        let label = if caps.name("secret").is_some() {
            Label::Secret
        } else if caps.name("code").is_some() {
            Label::Code
        } else {
            Label::Hint
        };
        if !masks(Some(label), val, false) || clock(val) {
            return whole.as_str().to_owned();
        }
        let (start, end) = (
            value.start() - whole.start(),
            value.start() + val.len() - whole.start(),
        );
        format!(
            "{}{SECRET}{}",
            &whole.as_str()[..start],
            &whole.as_str()[end..]
        )
    })
}

fn form_fields(text: &str) -> Cow<'_, str> {
    if !text.contains('&') {
        return Cow::Borrowed(text);
    }
    let bytes = text.as_bytes();
    let mut out: Option<String> = None;
    let (mut copy_from, mut i) = (0, 0);
    while i < bytes.len() {
        let can_start = i == 0 || matches!(bytes[i - 1], b'&' | b'\n' | b'\r' | b'|');
        if can_start
            && form_bound(text, i)
            && let Some((end, masked)) = form_run(text, i)
        {
            if masked != text[i..end] {
                let buf = out.get_or_insert_with(|| String::with_capacity(text.len()));
                buf.push_str(&text[copy_from..i]);
                buf.push_str(&masked);
                copy_from = end;
            }
            i = end;
            continue;
        }
        i += 1;
    }
    match out {
        None => Cow::Borrowed(text),
        Some(mut buf) => {
            buf.push_str(&text[copy_from..]);
            Cow::Owned(buf)
        }
    }
}

fn form_run(text: &str, at: usize) -> Option<(usize, String)> {
    let bytes = text.as_bytes();
    let first = form_pair(text, at)?;
    if bytes.get(first) != Some(&b'&') || form_pair(text, first + 1).is_none() {
        return None;
    }
    let (mut out, mut i) = (String::new(), at);
    while let Some(end) = form_pair(text, i) {
        let (name, val) = text[i..end].split_once('=').unwrap();
        out.push_str(name);
        out.push('=');
        let masked = if conceal(name, val, false) {
            SECRET
        } else {
            val
        };
        out.push_str(masked);
        i = end;
        if bytes.get(i) != Some(&b'&') || form_pair(text, i + 1).is_none() {
            return Some((i, out));
        }
        out.push('&');
        i += 1;
    }
    Some((i, out))
}

fn form_bound(text: &str, i: usize) -> bool {
    if i == 0 {
        return true;
    }
    let bytes = text.as_bytes();
    match bytes[i - 1] {
        b'&' if i < 2 || bytes[i - 2] != b'\\' => true,
        b'\n' | b'\r' => true,
        // Scan only digits touching this bar so long lines of bars stay O(n).
        b'|' => {
            let mut at = i - 1;
            while at > 0 && bytes[at - 1].is_ascii_digit() {
                at -= 1;
            }
            at < i - 1 && (at == 0 || matches!(bytes[at - 1], b'\n' | b'\r'))
        }
        _ => false,
    }
}

fn form_pair(text: &str, at: usize) -> Option<usize> {
    let bytes = text.as_bytes();
    let name_byte = |b: u8| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.');
    let mut i = at;
    while i < bytes.len() && name_byte(bytes[i]) {
        i += 1;
    }
    if i == at || bytes.get(i) != Some(&b'=') {
        return None;
    }
    let mut j = i + 1;
    while j < bytes.len() {
        match bytes[j] {
            b'\\' if matches!(bytes.get(j + 1), Some(b'&' | b'"' | b'\'')) => j += 2,
            b'&' | b' ' | b'\t' | b'\n' | b'\r' | b'"' | b'\'' => return Some(j),
            _ => j += 1,
        }
    }
    Some(bytes.len())
}

/// Masks the values of quoted fields. A value may hold line ends, but one cut before its end quote takes the quote that
/// opens the next field for it. Where the two cannot be told apart, the text is read both ways and what either reading
/// finds is masked. The end quote of a value can be taken for an opening one too, so what stands after it is read again.
fn quoted_fields<'a>(text: &'a str, patterns: &[Quoted]) -> Cow<'a, str> {
    let mut found = Vec::new();
    let mut again = false;
    for (cut, inside) in [(false, false), (true, false), (false, true), (true, true)] {
        if inside && !again {
            break;
        }
        // Only a value over several lines can be cut.
        if cut && !text.contains('\n') {
            continue;
        }
        let mut read = Cow::Borrowed(text);
        for pattern in patterns {
            // Without this, each pattern searches a long text to its end several times.
            if !read.contains(pattern.quote) {
                continue;
            }
            let values = quoted_values(&read, pattern, cut, inside, &mut again);
            if values.is_empty() {
                continue;
            }
            // The next pattern sees no name inside a value found here, and every place stays the same.
            let mut bytes = read.into_owned().into_bytes();
            for &(start, end) in &values {
                bytes[start..end].fill(b'*');
            }
            read = Cow::Owned(String::from_utf8(bytes).expect("whole values are replaced"));
            found.extend(values);
        }
    }
    if found.is_empty() {
        return Cow::Borrowed(text);
    }
    found.sort_unstable();
    let mut out = String::with_capacity(text.len());
    let mut at = 0;
    for (start, end) in found {
        if start >= at {
            out.push_str(&text[at..start]);
            out.push_str(SECRET);
        }
        at = at.max(end);
    }
    out.push_str(&text[at..]);
    Cow::Owned(out)
}

/// Where the secret values of quoted fields stand. `cut` takes a value over several lines for one cut at a line end when
/// its end quote can also open a value. A value that ends in `=` can be the text before the next field, which sets `again`;
/// `inside` then looks for fields within the values that are not masked.
fn quoted_values(
    text: &str,
    pattern: &Quoted,
    cut: bool,
    inside: bool,
    again: &mut bool,
) -> Vec<(usize, usize)> {
    let (mut found, mut at) = (Vec::new(), 0);
    while let Some(caps) = pattern.closed.captures_at(text, at) {
        let value = caps.name("value").unwrap();
        let name = caps.name("name").unwrap();
        // What a colon follows on the line below a name is a field of its own.
        if !pattern.plain
            && text[name.end()..value.start()].contains('\n')
            && text[value.end() + 1..]
                .trim_start_matches([' ', '\t'])
                .starts_with(':')
        {
            at = value.start() - 1;
            continue;
        }
        if pattern.mixed && between(value.as_str()) && closes_pair(text, value.start() - 1) {
            at = value.start();
            continue;
        }
        let mut end = value.end();
        at = caps.get(0).unwrap().end();
        if let Some(line_end) = value.as_str().rfind('\n') {
            let line_end = value.start() + line_end;
            if opens_field(&text[line_end + 1..], end - line_end - 1)
                || (pattern.plain && ends_in_name(&text[line_end + 1..end]))
                || (cut && opens_value(text, end))
            {
                at = line_end;
                end = value.start() + text[value.start()..line_end].trim_end_matches('\r').len();
            }
        }
        *again |= value.as_str().trim_end().ends_with('=');
        if conceal(name.as_str(), &text[value.start()..end], pattern.plain)
            && !(inside && between(value.as_str()))
            && (!pattern.plain || plain_value(text, name, value.start(), end))
        {
            found.push((value.start(), end));
        } else if inside || pattern.plain {
            at = value.start();
        }
    }
    if inside {
        return found;
    }
    if let Some(caps) = pattern.open.captures(text) {
        let (name, value) = (&caps["name"], caps.name("value").unwrap());
        // Text after the cut value is not told from it, so a name that needs a likely value is judged by its line.
        let line = value.as_str().lines().next().unwrap_or("");
        let judged = if line.is_empty() {
            value.as_str()
        } else {
            line
        };
        let from = caps.name("name").unwrap();
        if !closes(text, value.start() - 1, at)
            && conceal(name, judged, pattern.plain)
            && (!pattern.plain
                || plain_value(text, from, value.start(), value.start() + judged.len()))
        {
            found.push((value.start(), text.len()));
        }
    }
    found
}

/// Whether `text`, from one quote to the next, stands between two quoted texts and is no value: it begins with a space, a
/// closing sign, a quote mark or a sign that joins texts, as in `"token="+value`, or it ends in the sign it begins with.
fn between(text: &str) -> bool {
    let joins = |c: char| !c.is_alphanumeric() && text.len() > 1 && text.ends_with(c);
    text.starts_with(|c: char| c.is_whitespace() || ")]}>,;/<\\`'\"+.".contains(c) || joins(c))
}

/// Whether the last quote of `text`, at `at`, closes a text and opens none: it ends a value read up to `read`, it is the
/// second of a pair on its line, another quote mark follows, as in `grep '"token":"' app.log`, or after `name=` a space
/// or a closing sign, as in `grep "TOKEN=" .env`. A quote right before a word opens one all the same.
fn closes(text: &str, at: usize, read: usize) -> bool {
    let after = &text[at + 1..];
    if after.starts_with(char::is_alphanumeric) {
        return false;
    }
    let ends = |c: char| c.is_whitespace() || ")]}>,;/<\\".contains(c);
    if after.starts_with(['`', '\'', '"'])
        || (text[..at].trim_end().ends_with('=') && after.starts_with(ends))
    {
        return true;
    }
    at < read || second_of_pair(&text.as_bytes()[..=at])
}

/// Whether the quote at the end of `text` follows an odd number of the same quotes on its line. An apostrophe in a word
/// is none.
fn second_of_pair(text: &[u8]) -> bool {
    let (&quote, before) = text.split_last().expect("ends in a quote");
    let line = &before[before
        .iter()
        .rposition(|&b| b == b'\n')
        .map_or(0, |end| end + 1)..];
    let word = |i: usize| line.get(i).is_some_and(u8::is_ascii_alphanumeric);
    let quotes = (0..line.len()).filter(|&i| {
        let escaped = i > 0 && line[i - 1] == b'\\';
        let apostrophe = quote == b'\'' && i > 0 && word(i - 1) && word(i + 1);
        line[i] == quote && !escaped && !apostrophe
    });
    quotes.count() % 2 == 1
}

/// [`second_of_pair`] for the quote at `at`. Looks back a bounded way, so a long line of fields stays O(n).
fn closes_pair(text: &str, at: usize) -> bool {
    second_of_pair(&text.as_bytes()[at.saturating_sub(1024)..=at])
}

/// Whether the text in quotes from `start` to `end` is the value of the plain name at `name`. A field ends after its
/// value: at the line's end, a comment, a closing sign or the next field. Before other text the value must look like a
/// secret, or be a password that holds a digit or ends its sentence. After a word of a sentence, or where the quote can
/// close a text of code, a value also holds no space and is no text between two quoted ones. Only a password can hold
/// words or letters beyond ASCII: `appToken: "App token"` is a label.
fn plain_value(text: &str, name: Match, start: usize, end: usize) -> bool {
    // A word of a field's name, and one that holds Korean, as in `새 이름` or `회원 ID`.
    const WORD: &str = r"[A-Za-z0-9_.\-\p{Hangul}]+";
    const KOREAN: &str = r"[A-Za-z0-9_.\-]*\p{Hangul}[A-Za-z0-9_.\-\p{Hangul}]*";
    static AFTER: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(&format!(
            r#"(?i)\A(?:[ \t]*(?:\r?\n|\r?\z|[,;&)\]}}"'`\\]|#|//)|[ \t]+(?:{FIELD_NAME}|(?:{WORD} )?{KOREAN}(?: {WORD})?|(?:one[ -]time|verification|security|login|access|auth)[ -]code)[ \t]*[:=])"#
        ))
        .unwrap()
    });
    let value = &text[start..end];
    // A cut value can run on into other lines, so its first line tells what it is.
    let first = value.trim_start().lines().next().unwrap_or("");
    let spaced = first.trim_end().contains(char::is_whitespace);
    let sentence = || {
        let blank = [' ', '\t'];
        let before = text[..name.start()].trim_end_matches(blank);
        // The number of a line, as `cat -n` shows it, is no word.
        let line = before
            .trim_end_matches(|c: char| c.is_ascii_digit())
            .trim_end_matches(blank);
        before.ends_with(char::is_alphanumeric) && !(line.is_empty() || line.ends_with('\n'))
    };
    if (spaced || between(value)) && (sentence() || closes_pair(text, start - 1)) {
        return false;
    }
    let called = in_english(name.as_str()).unwrap_or(name.as_str());
    if (spaced || !first.is_ascii()) && !named(called, "PASSWORD PASSWD PASS PW PASSCODE") {
        return false;
    }
    if readable_key(name.as_str(), value) {
        return false;
    }
    let after = text[end..].trim_start_matches(['"', '\'']);
    if text[name.end()..start].contains('\n') && !next_line(text, name.start(), start - 1, after) {
        return false;
    }
    let password = named(called, "PASSWORD PASSWD PASS PW PASSCODE PIN");
    let ends = after.starts_with(['.', '!', '?', '<', '*'])
        || value.contains(|c: char| c.is_ascii_digit());
    AFTER.is_match(after) || (!spaced && (looks_secret(value) || (password && ends)))
}

/// Whether the quote at `quote` opens the value of the name at `name` on the line before, as in YAML: the name stands alone
/// on its line, the value stands deeper, and it is no name of its own, which a colon in `after` would follow.
fn next_line(text: &str, name: usize, quote: usize, after: &str) -> bool {
    let before = |at: usize| {
        let line = &text[text[..at].rfind('\n').map_or(0, |end| end + 1)..at];
        let unnumbered = line.trim_start_matches(|c: char| c.is_ascii_digit());
        unnumbered.strip_prefix('|').unwrap_or(line)
    };
    let blanks = |line: &str| line.len() - line.trim_start_matches([' ', '\t']).len();
    let field = before(name);
    field.trim_matches([' ', '\t', '-']).is_empty()
        && blanks(before(quote)) > blanks(field)
        && !after.trim_start_matches([' ', '\t']).starts_with(':')
}

/// Whether `value` is a name of something under a field called key, as in `request_key: "open-1"` or `key: "toolName"`:
/// words and short numbers. A name with another secret word in it, as `secret_key`, holds none.
fn readable_key(name: &str, value: &str) -> bool {
    static NAMES: LazyLock<Regex> = LazyLock::new(|| {
        let part = r"(?:[A-Za-z]+\d{0,2}|\d{1,6}[A-Za-z]?)";
        Regex::new(&format!(r"\A(?:[A-Za-z]+|{part}(?:[-_:.]{part})+)\z")).unwrap()
    });
    let words = name_words(name);
    let secret = |w: &String| has_part(SECRET_NAMES, w) || has_part(HINT_NAMES, w);
    if !named(name, "KEY")
        || label(&words, false) != Some(Label::Hint)
        || words[..words.len() - 1].iter().any(secret)
    {
        return false;
    }
    NAMES.is_match(value)
        && value.len() >= 4 * (case_flips(value) + 1)
        && value
            .split(|c: char| !c.is_ascii_lowercase())
            .any(|w| w.len() >= 3)
}

/// How often `text` goes from a small to a capital letter. Random letters do so every few letters, words do not.
fn case_flips(text: &str) -> usize {
    text.as_bytes()
        .windows(2)
        .filter(|w| w[0].is_ascii_lowercase() && w[1].is_ascii_uppercase())
        .count()
}

/// Whether `line` ends in what stands before a value: a plain field name alone, or a label of [`korean_labels`] or
/// [`code_phrases`]. A quote after it opens a value.
fn ends_in_name(line: &str) -> bool {
    static NAME: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(&format!(
            r"(?i)\A(?:(?:\d+\|)?[ \t{{\[(,-]*{FIELD_NAME}[ \t]*:|.*(?:{KOREAN_PASSWORD}|{KOREAN_SECRET}|{KOREAN_CODE}|{KOREAN_HINT})(?:은|는|이|가)?[ \t]*[:=：]?|.*[a-z0-9][ \t-]code(?:[ \t]*[:=：]|[ \t]+is))[ \t]*\z"
        ))
        .unwrap()
    });
    NAME.is_match(line)
}

/// Whether the quote at `at` of `line` opens the first field name of the line, as in `{"name":`.
fn opens_field(line: &str, at: usize) -> bool {
    static FIELD: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(&format!(
            r#"\A(?:\d+\|)?[ \t{{\[(,]*(?:"(?:{FIELD_NAME}|{KOREAN_NAME})"|'(?:{FIELD_NAME}|{KOREAN_NAME})')\s*:"#
        ))
        .unwrap()
    });
    let lead = line[..at].trim_start_matches(|c: char| c.is_ascii_digit() || c == '|');
    lead.chars().all(|c| " \t{[(,".contains(c)) && FIELD.is_match(line)
}

/// Whether the quote at `at` can open a value or a field name: right before a name with its end quote and a colon, or
/// after a space or a sign that leads to a value and right before text.
fn opens_value(text: &str, at: usize) -> bool {
    static NAME: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(&format!(r#"\A(?:{FIELD_NAME}|{KOREAN_NAME})["']\s*:"#)).unwrap()
    });
    if NAME.is_match(&text[at + 1..]) {
        return true;
    }
    let before = text[..at].chars().next_back();
    let after = text[at + 1..].chars().next();
    before.is_none_or(|c| c.is_whitespace() || "{[(,:=".contains(c))
        && after.is_some_and(|c| !c.is_whitespace())
}

fn mask_fields<'a>(text: &'a str, pattern: &Regex, reject_clock: bool) -> Cow<'a, str> {
    pattern.replace_all(text, |caps: &Captures| {
        let whole = caps.get(0).unwrap();
        let value = caps.name("value").unwrap();
        let (mut val, mut end) = (value.as_str(), value.end());
        // Sentence punctuation at the end stays outside the value.
        if reject_clock && matches!(val.as_bytes().last(), Some(b'.' | b'!' | b'?')) {
            val = &val[..val.len() - 1];
            end -= 1;
        }
        if !conceal(caps.name("name").unwrap().as_str(), val, reject_clock) {
            return whole.as_str().to_owned();
        }
        let (start, end) = (value.start() - whole.start(), end - whole.start());
        let w = whole.as_str();
        format!("{}{SECRET}{}", &w[..start], &w[end..])
    })
}

fn is_safe_value(value: &str, password: bool) -> bool {
    value.is_empty()
        || value.starts_with('$')
        || value.starts_with("«redacted")
        || value == "***"
        || (value.starts_with(['/', '~']) && !password)
}

fn has_part(set: &str, word: &str) -> bool {
    set.split_ascii_whitespace().any(|p| p == word)
}

fn masks(label: Option<Label>, value: &str, password: bool) -> bool {
    label.is_some_and(|l| !is_safe_value(value, password) && convicts(l, value))
}

fn conceal(name: &str, value: &str, reject_clock: bool) -> bool {
    Field::of(name).is_some_and(|field| field.hides(value)) && !(reject_clock && clock(value))
}

/// A field whose name marks its values as secrets.
#[derive(Clone, Copy)]
struct Field {
    label: Label,
    password: bool,
    /// Named in Korean as in [`KOREAN_LABEL`], which reads values in ASCII only: `"비밀번호": "필수"` stays.
    korean: bool,
}

/// The English name that means the same as a Korean one of a secret, so that one set of rules judges both. A hint of
/// [`KOREAN_LABEL`] is a hint here as well.
fn in_english(name: &str) -> Option<&'static str> {
    static KOREAN: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(&format!(r"(?i)(?:(?P<password>{KOREAN_PASSWORD})|(?P<secret>{KOREAN_SECRET})|(?P<code>{KOREAN_CODE})|(?:{KOREAN_HINT}))\z")).unwrap()
    });
    if name.is_ascii() {
        return None;
    }
    let caps = KOREAN.captures(name)?;
    Some(match caps.name("secret").map(|name| name.as_str()) {
        Some("패스코드") => "PASSCODE",
        Some(name) if name.ends_with('키') => "API_KEY",
        Some(_) => "PIN",
        None if caps.name("password").is_some() => "PASSWORD",
        None if caps.name("code").is_some() => "OTP",
        None => "SECRET",
    })
}

impl Field {
    fn of(name: &str) -> Option<Self> {
        let known = |name: &str, korean| {
            label(&name_words(name), false).map(|label| Self {
                label,
                password: named(name, PASSWORD_PARTS),
                korean,
            })
        };
        known(name, false).or_else(|| known(in_english(name)?, true))
    }

    fn hides(self, value: &str) -> bool {
        (!self.korean || value.is_ascii()) && masks(Some(self.label), value, self.password)
    }
}

/// Upper-case words of a field name, split at `_`, `-`, `.` and lower-to-upper case changes in the last one (`accessToken`).
fn name_words(name: &str) -> Vec<String> {
    let mut segments: Vec<&str> = name.split(['_', '-', '.']).collect();
    let tail = segments.pop().unwrap_or(name);
    let b = tail.as_bytes();
    let at = (1..b.len())
        .rfind(|&i| b[i].is_ascii_uppercase() && b[i - 1].is_ascii_lowercase())
        .unwrap_or(0);
    let mut words: Vec<String> = segments.iter().map(|s| s.to_ascii_uppercase()).collect();
    if at > 0 {
        words.push(tail[..at].to_ascii_uppercase());
    }
    words.push(tail[at..].to_ascii_uppercase());
    words
}

fn named(name: &str, parts: &str) -> bool {
    has_part(parts, name_words(name).last().unwrap())
}

fn clock(value: &str) -> bool {
    let mut parts = value.split(':');
    let (Some(h), Some(m)) = (parts.next(), parts.next()) else {
        return false;
    };
    let s = parts.next();
    let digits = |t: &str, len: usize| t.len() == len && t.bytes().all(|b| b.is_ascii_digit());
    parts.next().is_none()
        && matches!(h.len(), 1 | 2)
        && h.bytes().all(|b| b.is_ascii_digit())
        && digits(m, 2)
        && s.is_none_or(|t| digits(t, 2))
}

pub fn would_mask(text: &str) -> bool {
    file_content(text, true) != text
}

const SECRET_URL_PARAMS: &str = "access_token refresh_token id_token token api_key apikey \
    client_secret password jwt secret signature x-amz-signature x-goog-signature sig";
/// Names that also carry plain values (`?key=apples`, `?code=KR`), so the value must look like a secret.
const HINT_URL_PARAMS: &str = "auth session key code";

static URL_PARAM: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r#"([?#&;])([A-Za-z0-9_.~+%\-]+)=([^#&;\s"'<>]*)"#).unwrap());
static URL_USERINFO: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"//[^/\s?#@]+@").unwrap());

/// Masks sensitive URL parameters as `***` and URL userinfo as `***:***@`.
pub fn url_credentials(text: &str) -> String {
    let text = URL_PARAM.replace_all(text, |caps: &Captures| match url_param_label(&caps[2]) {
        Some(label) if convicts(label, &form_decoded(&caps[3])) => {
            format!("{}{}=***", &caps[1], &caps[2])
        }
        _ => caps[0].to_owned(),
    });
    URL_USERINFO.replace_all(&text, "//***:***@").into_owned()
}

/// Masks text before storing or sending to a model (shared by owner input and the memory spool).
/// Strips NUL bytes first because Postgres text columns reject them and a NUL must not split a secret.
pub fn stored(text: &str) -> String {
    static INLINE_PASSWORD: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r#"(?i)(?:^|\s)(?P<name>password|passwd|pw)=(?P<value>[^\s,;&|"']+)"#).unwrap()
    });
    let text = url_credentials(&unjoined(&key_blocks(&text.replace('\0', "")), true));
    masked_last(mask_fields(&text, &INLINE_PASSWORD, true).into_owned())
}

/// Masks what [`stored`] does and also card, bank account and national ID numbers, for text a device collected.
/// Names and phone numbers stay. Other callers keep [`stored`]: some refuse a text that it changes.
pub fn captured(text: &str) -> String {
    numbers::mask(&stored(text))
}

/// [`stored`] for every string of a JSON value. A field's name also judges every text and number inside a list or an
/// object under it, by the same rules as a direct text.
pub fn stored_json(content: &Value) -> Value {
    json(content, stored, |_, _| false)
}

/// [`captured`] for a JSON value, with the names of [`stored_json`]. A card, account or ID number written as a JSON
/// number is masked too, and the name of an array labels each number in it.
pub fn captured_json(content: &Value) -> Value {
    json(content, captured, |name, value| match value {
        Value::String(text) => numbers::named(name, &text.replace('\0', "")),
        Value::Number(n) => {
            let text = n.to_string();
            captured(&text) != text || numbers::named(name, &text)
        }
        _ => false,
    })
}

/// `hides` judges a value by the name of its nearest field, beside the names of secrets. Names and texts are judged
/// without NUL bytes, which `mask` removes: they must not split a label or a secret.
fn json(content: &Value, mask: fn(&str) -> String, hides: fn(&str, &Value) -> bool) -> Value {
    // `above` holds the fields around `content` whose names can convict a value, so ordinary names cost nothing below.
    fn walk(
        content: &Value,
        field: &str,
        above: &mut Vec<Field>,
        mask: fn(&str) -> String,
        hides: fn(&str, &Value) -> bool,
    ) -> Value {
        let concealed =
            |text: &str| above.iter().any(|above| above.hides(text)) || hides(field, content);
        match content {
            Value::String(text) if concealed(&text.replace('\0', "")) => {
                Value::String(SECRET.into())
            }
            Value::Number(n) if concealed(&n.to_string()) => Value::String(SECRET.into()),
            Value::String(text) => Value::String(mask(text)),
            Value::Array(items) => Value::Array(
                items
                    .iter()
                    .map(|item| walk(item, field, above, mask, hides))
                    .collect(),
            ),
            Value::Object(map) => {
                let mut masked = serde_json::Map::new();
                for (name, value) in map {
                    let name = name.replace('\0', "");
                    let outer = above.len();
                    above.extend(Field::of(&name));
                    let value = walk(value, &name, above, mask, hides);
                    above.truncate(outer);
                    let mut name = mask(&name);
                    // Two names can mask to one text. Both values stay.
                    while masked.contains_key(&name) {
                        name = format!("{name} #{}", masked.len() + 1);
                    }
                    masked.insert(name, value);
                }
                Value::Object(masked)
            }
            other => other.clone(),
        }
    }
    walk(content, "", &mut Vec::new(), mask, hides)
}

fn form_decoded(text: &str) -> String {
    // Escape decoded `&` and `=` so the form parser treats them as characters of the text.
    let escaped = text.replace('&', "%26").replace('=', "%3D");
    url::form_urlencoded::parse(escaped.as_bytes())
        .map(|(n, _)| n.into_owned())
        .collect()
}

fn url_param_label(name: &str) -> Option<Label> {
    let mut decoded = name.to_owned();
    for _ in 0..3 {
        let next = form_decoded(&decoded);
        if next == decoded {
            break;
        }
        decoded = next;
    }
    // Rust to_lowercase does not full-casefold ß/ſ.
    let folded = decoded.to_lowercase().replace('ß', "ss").replace('ſ', "s");
    let known = |n: &str| {
        if has_part(SECRET_URL_PARAMS, n) {
            Some(Label::Secret)
        } else if has_part(HINT_URL_PARAMS, n) {
            Some(Label::Hint)
        } else {
            None
        }
    };
    known(&folded).or_else(|| known(&folded.replace('-', "_")))
}

/// Masks the keys that begin with a known prefix: those that stand by themselves or, in the `late_pass`, those that a
/// hyphen joins to the word before them and those of [`LATE_PREFIX_GROUPS`].
/// An underscore joins no key: it holds the parts of one identifier together, and `sk_`, `am_` or `npm_` can be such a part.
fn prefixed(text: &str, late_pass: bool) -> Cow<'_, str> {
    let matcher = &*PREFIX;
    let bytes = text.as_bytes();
    let mut out: Option<String> = None;
    let (mut last, mut i) = (0, 0);
    let mut names = late_pass.then(|| vec![0; matcher.bodies.len()]);
    while i + 1 < bytes.len() {
        let (b0, b1) = (bytes[i] as usize, bytes[i + 1] as usize);
        if b0 < 128 && b1 < 128 {
            let slot = matcher.starts[b0][b1];
            if slot != 0 {
                let bucket = &matcher.buckets[usize::from(slot - 1)];
                if let Some(end) = match_prefix_at(matcher, text, i, bucket, names.as_deref_mut()) {
                    let buf = out.get_or_insert_with(|| String::with_capacity(text.len()));
                    buf.push_str(&text[last..i]);
                    let label = bucket
                        .iter()
                        .map(|&idx| matcher.rules[idx].0)
                        .find(|p| text[i..end].starts_with(p))
                        .unwrap_or("");
                    buf.push_str("«redacted:");
                    buf.push_str(label);
                    buf.push_str("…»");
                    last = end;
                    i = end;
                    continue;
                }
            }
        }
        i += 1;
    }
    match out {
        None => Cow::Borrowed(text),
        Some(mut buf) => {
            buf.push_str(&text[last..]);
            Cow::Owned(buf)
        }
    }
}

/// The end of the key that begins at `i`. `names` is given in the late pass: for each kind of body, the end of the last one
/// that read as a name. A prefix whose text begins inside it is followed by a part of that name, so a long line is read only once.
fn match_prefix_at(
    matcher: &PrefixMatcher,
    text: &str,
    i: usize,
    bucket: &[usize],
    mut names: Option<&mut [usize]>,
) -> Option<usize> {
    let rest = &text.as_bytes()[i..];
    for &idx in bucket {
        let (prefix, body_idx, late) = matcher.rules[idx];
        if !rest.starts_with(prefix.as_bytes()) {
            continue;
        }
        // Reject here so the caller advances one byte and a match inside a word (`task-a.sk-…`) cannot swallow a real key.
        let late_pass = names.is_some();
        let starts = match text[..i].chars().next_back() {
            Some('-') => late_pass,
            before => late_pass == late && !before.is_some_and(token_char),
        };
        if !starts {
            continue;
        }
        let name_end = names
            .as_deref_mut()
            .filter(|_| has_part(NAME_PREFIXES, prefix))
            .map(|ends| &mut ends[body_idx]);
        if name_end
            .as_ref()
            .is_some_and(|end| i + prefix.len() < **end)
        {
            return None;
        }
        if let Some(found) = matcher.bodies[body_idx].find(&text[i + prefix.len()..]) {
            let end = i + prefix.len() + found.end();
            if let Some(name_end) = name_end
                && reads_as_name(found.as_str())
            {
                *name_end = end;
                return None;
            }
            return (!text[end..].chars().next().is_some_and(token_char)).then_some(end);
        }
    }
    None
}

/// Prefixes whose letters ordinary names hold too: a language (`messages-sk-translations`), a country
/// (`messages-en-SG.properties`), a CSS class, a tool or a product. No name has a part such as `glpat-` or `AKIA`.
const NAME_PREFIXES: &str =
    "sk- SG. pypi- fal_ pplx- fc- hf_ r8_ npm_ exa_ mem0_ sk_ am_ xai- fw- fw_";

/// Whether the text after one of [`NAME_PREFIXES`] goes on as a name: its parts are words, numbers and times, and one of
/// them can be the short hash of a built file. A key has a long part that mixes digits and cases.
fn reads_as_name(body: &str) -> bool {
    static PART: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"\A(?:[A-Za-z]{0,24}\d{0,4}|\d{1,14}[A-Za-z]{0,2}|\d{8}T\d{4,6}Z?)\z").unwrap()
    });
    let plain = |part: &&str| {
        PART.is_match(part) && (part.len() < 8 || part.len() >= 4 * (case_flips(part) + 1))
    };
    let mut others = body
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|part| !plain(part));
    others.next().is_none_or(|hash| hash.len() <= 8) && others.next().is_none()
}

fn assigned(name: &str, value: &str) -> String {
    let parts: Vec<String> = name.split('_').map(str::to_ascii_uppercase).collect();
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
    let password = parts.iter().any(|p| has_part(PASSWORD_PARTS, p));
    // The words of a joined name (`refreshToken`) are read as in any other field.
    if !masks(label(&parts, true), inner, password) && !conceal(name, inner, false) {
        return value.to_owned();
    }
    format!("{quote}{SECRET}{rest}")
}

/// The lines of a file's private key blocks (lina#297): a range between the markers, or a search that matches one
/// line of a block, is plain base64 to [`file_content`], so a result is masked by what the whole file it came from
/// holds.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Held {
    key_lines: Vec<String>,
}

impl Held {
    /// What `text`, a whole file, holds.
    pub fn of(text: &str) -> Self {
        let masked = key_blocks(text);
        let key_lines = text
            .split('\n')
            .zip(masked.split('\n'))
            .filter(|(line, mask)| *mask == KEY_MASK && *line != KEY_MASK)
            .map(|(line, _)| line.trim().to_owned())
            .filter(|line| !line.is_empty())
            .collect();
        Self { key_lines }
    }

    pub fn join(&mut self, other: Self) {
        self.key_lines.extend(other.key_lines);
        // Longest first, so a line that ends another is not masked in its place.
        self.key_lines.sort_by_key(|v| Reverse(v.len()));
        self.key_lines.dedup();
    }

    /// `text`, shown from these files, with each line ending in a key block's line as [`KEY_MASK`] after its gutter
    /// (a line number, a file name).
    pub fn mask(&self, text: &str) -> String {
        text.split('\n')
            .map(|line| {
                let end = line.trim_end();
                match self.key_lines.iter().find(|k| end.ends_with(k.as_str())) {
                    Some(k) => format!(
                        "{}{KEY_MASK}{}",
                        &end[..end.len() - k.len()],
                        &line[end.len()..]
                    ),
                    None => line.to_owned(),
                }
            })
            .collect::<Vec<_>>()
            .join("\n")
    }
}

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
#[rustfmt::skip]
mod tests {
    use super::*;

    #[test]
    fn memory_results_keep_fields_and_lines_after_a_header() {
        let result = serde_json::json!({"hits": [{"ref": "page:orchard", "text": "X-Api-Key: placeholder\nAmount=42000", "password": "sample"}], "next": 42});
        assert_eq!(stored_json(&result), serde_json::json!({"hits": [{"ref": "page:orchard", "text": format!("X-Api-Key: {SECRET}\nAmount=42000"), "password": SECRET}], "next": 42}));
    }

    #[test]
    fn a_secret_named_field_hides_lists_objects_and_numbers_under_it() {
        for (given, kept) in [
            (serde_json::json!({"password": ["orchard", ["harbor"]]}), serde_json::json!({"password": [SECRET, [SECRET]]})),
            (serde_json::json!({"password": {"value": "orchard", "set": true, "old": false, "hint": null}}), serde_json::json!({"password": {"value": SECRET, "set": true, "old": false, "hint": null}})),
            (serde_json::json!({"body": {"pin": 4821}}), serde_json::json!({"body": {"pin": SECRET}})),
            (serde_json::json!({"password": "orchard", "note": "harbor"}), serde_json::json!({"password": SECRET, "note": "harbor"})),
            (serde_json::json!({"key": ["simplicity", 12], "items": [{"quantity": 2}], "paid": true, "sent": false, "next": null}), serde_json::json!({"key": ["simplicity", 12], "items": [{"quantity": 2}], "paid": true, "sent": false, "next": null})),
        ] {
            assert_eq!(stored_json(&given), kept);
        }
    }

    #[test]
    fn two_names_that_mask_alike_keep_both_values() {
        let names = ["ghp_aaaaaaaaaa1", "ghp_aaaaaaaaaa2"];
        let masked = stored_json(&serde_json::json!({names[0]: "first", names[1]: "second"}));
        let values: Vec<_> = masked.as_object().unwrap().values().collect();
        assert_eq!(values, ["first", "second"], "{masked}");
        assert!(!masked.to_string().contains("ghp_aaaaaaaaaa"), "{masked}");
    }

    #[test]
    fn stored_leaves_text_without_a_secret_as_it_is() {
        for text in [
            "Plan the week, then book the dentist for Tuesday.",
            "한국어 문장도 그대로 남아야 합니다. 비밀번호를 바꾸는 방법을 알려 주세요.",
            "let x = 1;\nlet total = x + 2;\nPATH=/usr/bin\nHOME=/home/lina\nexport EDITOR=vim",
            "See https://example.com/docs/page?lang=en#top for the details.",
            "The call is at 12:30, and the next one at 9:05:30.",
            "git clone https://github.com/lina-system/lina.git && cd lina",
        ] {
            assert_eq!(stored(text), text);
        }
    }

    #[test]
    fn a_key_of_the_cores_own_ids_stays_when_a_uuid_ends_in_digits() {
        const RUN: &str = "fea0fbb9-db1a-4234-8cba-2b7fb3c3e097";
        const CLAIM: &str = "87637934-10d1-4d01-8960-d0d881726107";
        const DIGEST: &str = "3f3d166b3507302c73e73bd519eb98cca0d940306e2f97040b466f2a13bd60af";
        for text in [
            format!("outward:{RUN}:{CLAIM}:{DIGEST}"),
            format!("outward:{CLAIM}:{RUN}:{DIGEST}"),
            format!("outward:{CLAIM}:{CLAIM}:{DIGEST}"),
        ] {
            assert_eq!(stored(&text), text);
        }
        // Assembled here so that no line of this file has the form of a token.
        let secret = ["AAHdqTcvCH1vGWJxfSeof", "SAs0K5PALDsaw"].concat();
        for (before, after) in [
            ("110201543", secret.as_str()),
            ("https://api.telegram.org/bot110201543", &secret),
            (CLAIM, &secret),
            ("110201543", DIGEST),
            ("x87637934-10d1-4d01-8960-d0d881726107", DIGEST),
            (CLAIM, &format!("{DIGEST}0")),
        ] {
            assert_eq!(
                stored(&format!("{before}:{after}")),
                format!("{before}:{SECRET}")
            );
        }
    }

    #[test]
    fn stored_masks_what_the_memory_spool_masks() {
        let key = format!("sk-{}", "a".repeat(30));
        let masked = stored(&format!("use {key} on https://user:pw@example.com/x?token={key}"));
        assert!(!masked.contains(&key) && !masked.contains("user:pw"), "{masked}");
    }

    #[test]
    fn stored_drops_a_nul_before_it_can_split_a_secret() {
        let (head, tail) = ("a".repeat(15), "a".repeat(15));
        let masked = stored(&format!("use sk-{head}\0{tail} now\0"));
        assert!(!masked.contains('\0') && !masked.contains(&head) && masked.starts_with("use ") && masked.ends_with(" now"), "{masked:?}");
        assert_eq!(stored("Plan\0 the week."), "Plan the week.");
    }

    #[test]
    fn a_part_of_a_file_is_masked_by_the_key_blocks_the_whole_file_holds() {
        let pem = ["-----BEGIN ", "PRIVATE KEY-----\nc3ludGhldGljIGJvZHkgb25l\nQUJD\n-----END ", "PRIVATE KEY-----\nplain\n"].concat();
        let mut held = Held::default();
        held.join(Held::of(&pem));
        assert_eq!(held.mask("3|c3ludGhldGljIGJvZHkgb25l\n4|QUJD\n5|plain"), format!("3|{KEY_MASK}\n4|{KEY_MASK}\n5|plain"));
        assert_eq!(held.mask("notes.txt:3:c3ludGhldGljIGJvZHkgb25l"), format!("notes.txt:3:{KEY_MASK}"));
        let open = ["-----BEGIN ", "PRIVATE KEY-----\nc3ludGhldGljIGJvZHkgb25l\n"].concat();
        assert_eq!(Held::of(&open), Held::default(), "an unclosed BEGIN is not a block");
    }

    #[test]
    fn exact_masks_every_occurrence_of_each_value() {
        let secrets = vec!["Bearer abc".to_owned(), "abc".to_owned()];
        assert_eq!(exact(&secrets, "sent Bearer abc and abc"), format!("sent {SECRET} and {SECRET}"));
        assert_eq!(exact(&[], "abc"), "abc");
        assert_eq!(exact(&[String::new()], "abc"), "abc");
    }

    #[test]
    fn streaming_exact_masks_at_every_split() {
        let (out1, exp1) = ("id: pässwörd-7 ok".as_bytes(), format!("id: {SECRET} ok"));
        for split in 0..=out1.len() {
            let mut m = Exact::new(["pässwörd-7"]);
            assert_eq!([m.push(&out1[..split]), m.push(&out1[split..]), m.end()].concat(), exp1.as_bytes(), "split at {split}");
        }
        let out2 = b"a=mail-pass-7f3k b=mail-key-90xq";
        for split in 0..=out2.len() {
            let mut m = Exact::labelled([
                (b"mail-pass-7f3k".into(), b"[secret MAIL_PASSWORD]".into()),
                (b"mail-key-90xq".into(), b"[secret MAIL_KEY]".into()),
            ]);
            assert_eq!([m.push(&out2[..split]), m.push(&out2[split..]), m.end()].concat(), b"a=[secret MAIL_PASSWORD] b=[secret MAIL_KEY]", "split at {split}");
        }
    }

    #[test]
    fn a_value_that_holds_another_is_masked_whole() {
        let mut mask = Exact::new(["qjx", "token-qjx-long"]);
        assert_eq!(mask.push(b"id token-qjx"), b"id ");
        assert_eq!(mask.held(), b"token-qjx");
        assert_eq!(mask.end(), format!("token-{SECRET}").as_bytes());
        assert_eq!(mask.push(b"-long and qjx"), format!("{SECRET} and {SECRET}").as_bytes());
        assert_eq!(exact(&["token-qjx-long".into(), "qjx".into()], "id token-qjx-long and qjx"), format!("id {SECRET} and {SECRET}"));
    }

    #[test]
    fn a_value_cut_before_its_end_quote_does_not_open_the_next_line() {
        let cases = [
            // The first line lost its end, so the next quote begins a field and does not end the value.
            ("{\"note\":\"cut he\n{\"password\":\"hunter2\",\"n\":1}", "{\"note\":\"cut he\n{\"password\":\"{S}\",\"n\":1}"),
            ("{'note': 'cut he\n{'password': 'hunter2'}", "{'note': 'cut he\n{'password': '{S}'}"),
            ("NOTE=\"cut he\nlogin PASSWORD=\"hunter2\"\nend", "NOTE=\"cut he\nlogin PASSWORD=\"{S}\"\nend"),
            // A cut secret is masked, and so is the one on the next line. Its ordinary neighbour stays.
            ("{\"password\":\"hunt\n{\"password\":\"hunter2\"}", "{\"password\":\"{S}\n{\"password\":\"{S}\"}"),
            ("{\"password\":\"hunt\n{\"note\":\"stays\"}", "{\"password\":\"{S}\n{\"note\":\"stays\"}"),
            ("{\"api_key\":\"MIIB\nabcd\n{\"note\":\"stays\"}", "{\"api_key\":\"{S}\n{\"note\":\"stays\"}"),
            // A quote that can be either is read both ways, and what either finds is masked.
            ("1|{\"note\":\"cut\n2|\"password\":\"hunter2\"}", "1|{\"note\":\"cut\n2|\"password\":\"{S}\"}"),
            ("NOTE=\"cut\nPASSWORD=\")hunter2\"", "NOTE=\"cut\nPASSWORD=\"{S}\""),
            ("PASSWORD=\"hunt\nlogin PASSWORD=\"hunter2\"", "PASSWORD=\"{S}\"{S}\""),
            ("a.json:3:{\"api_key\":\"MIIB\n.env:1:PASSWORD=\"hunter2\"", "a.json:3:{\"api_key\":\"{S}\"{S}\""),
            ("{\"api_key\":\"MIIB\nexport DB_PASSWORD=\"hunter2\"", "{\"api_key\":\"{S}\"{S}\""),
            ("{\"a\":\"cut\n{\"note\":\"cut\n-\"password\":\"hunter2\"}", "{\"a\":\"cut\n{\"note\":\"cut\n-\"password\":\"{S}\"}"),
            // A masked value that ends like a name hides nothing after it.
            ("request body={\"token\":\"QUJDRUY=\"} password=\"hunter2\"", "request body={\"token\":\"{S}\"} password=\"{S}\""),
            ("{'token': 'QUJDRUY='} password='hunter2'", "{'token': '{S}'} password='{S}'"),
            ("PASSWORD=\"a token='b\" API_KEY='hunter2'", "PASSWORD=\"{S}\" API_KEY='{S}'"),
            ("{\"password\": \"TOKEN='\" + t + \"'\"}", "{\"password\": \"{S}\" + t + \"'\"}"),
            // A value that really holds line ends is masked to its own end quote.
            ("<server apiKey=\"MIIBaaaa\nbbbbTAIL=\"/>", "<server apiKey=\"{S}\"/>"),
            ("<server apiKey=\"MIIBaaaa\nbbbbTAIL=\"></server>", "<server apiKey=\"{S}\"></server>"),
            ("Use `API_KEY=\"MIIBaaaa\nbbbbTAIL=\"`.", "Use `API_KEY=\"{S}\"`."),
            ("echo API_KEY=\"MIIBaaaa\nbbbbTAIL=\">.env", "echo API_KEY=\"{S}\">.env"),
            ("password = \"one\ntwo: \"+suffix", "password = \"{S}\"+suffix"),
            ("API_KEY=\"\nTAIL=\"/>", "API_KEY=\"{S}\"/>"),
            ("<a note=\"x\ny=\"/><b password=\"hunter2\"/>", "<a note=\"x\ny=\"/><b password=\"{S}\"/>"),
            ("{\"password\":\"one\ntwo\nthree\",\"note\":\"stays\"}", "{\"password\":\"{S}\",\"note\":\"stays\"}"),
            ("API_KEY=\"MIIB\nabcd\nefgh=\"\nNOTE=\"stays\"", "API_KEY=\"{S}\"\nNOTE=\"stays\""),
            ("{\"api_key\": \"MIIB\nabcd\nefgh=\"}", "{\"api_key\": \"{S}\"}"),
            ("{\"note\":\"one\ntwo\",\"password\":\"hunter2\"}", "{\"note\":\"one\ntwo\",\"password\":\"{S}\"}"),
        ];
        for (text, masked) in cases {
            assert_eq!(file_content(text, false), masked.replace("{S}", SECRET), "{text}");
        }
    }

    #[test]
    fn a_quoted_value_that_is_never_closed_is_masked_to_the_end() {
        let masked = [
            ("{\"user\":\"casey\",\"password\":\"hunt", "{\"user\":\"casey\",\"password\":\"{S}"),
            ("{'api_key': 'abc12", "{'api_key': '{S}"),
            ("login PASSWORD=\"hunt", "login PASSWORD=\"{S}"),
            ("set token='abc\nand the next line", "set token='{S}"),
            ("{\"api_key\":\"MIIB\nabcd\nefgh", "{\"api_key\":\"{S}"),
            ("{\"password\":\"hunt\\", "{\"password\":\"{S}"),
            ("NOTE=\"cut he PASSWORD=\"hunt", "NOTE=\"cut he PASSWORD=\"{S}"),
            ("it's login password='hunt", "it's login password='{S}"),
            ("a.json:3:{\"api_key\":\"MIIB\n.env:1:PASSWORD=\"hunt", "a.json:3:{\"api_key\":\"{S}\"{S}"),
        ];
        for (text, masked) in masked {
            assert_eq!(file_content(text, false), masked.replace("{S}", SECRET), "{text}");
        }
        // The last quote of these closes a text, or its field has no secret name.
        let kept = [
            "grep \"TOKEN=\" .env and read what it prints",
            "Use `password=\"` here, then plain words",
            "{\"note\":\"it says PASSWORD=\"} then more text",
            "{\"note\":\"plain text that was cut",
            "NOTE=\"plain text\nthat was cut 12",
            "What does password=\" mean? Then summarise the report.",
            "if 'password=\"' in line:\n    count += 1\nreturn count",
            "curl \"https://x.test/\n?token=\" and rest",
            "{\"path\":\"C:\\\\\",\"note\":\"my token=\"} rest",
            "Run grep '\"password\":\"' app.log and tell me how many lines match.",
            "grep '\"token\": \"' app.log | wc -l\necho done",
            "if '\"api_key\":\"' in line:\n    count += 1\nreturn count",
            "line.includes('\"token\":\"')\nnext()",
            "Look for `\"password\": \"` in the file, then report.",
            "print(\"'token': '\")\nmore()",
            "They said \"wait here\nand left at 12:30",
            "{\"key\":\"apples and pears\nsold 12 today",
            "echo 'one\ntwo TOKEN=' and the rest stays",
        ];
        for text in kept {
            assert_eq!(file_content(text, false), text);
        }
    }

    #[test]
    fn a_quoted_field_is_masked_whatever_value_stands_before_it() {
        let masked = [
            ("{\"user\":\"QUJDRUY=\"} password=\"hunter2\"", "{\"user\":\"QUJDRUY=\"} password=\"{S}\""),
            ("{'user': 'QUJDRUY='} password='hunter2'", "{'user': 'QUJDRUY='} password='{S}'"),
            ("[\"QUJDRUY=\"] DB_PASSWORD=\"hunter2\" and more", "[\"QUJDRUY=\"] DB_PASSWORD=\"{S}\" and more"),
            ("user: \"QUJDRUY=\", password = \"hunter2\"", "user: \"QUJDRUY=\", password = \"{S}\""),
            ("id=\"QUJDRUY=\" password=\"hunter2\"", "id=\"QUJDRUY=\" password=\"{S}\""),
            ("id='QUJDRUY=' password='hunter2'", "id='QUJDRUY=' password='{S}'"),
            ("{\"user\":\"QUJDRUY=\"} {\"password\":\"hunter2\"}", "{\"user\":\"QUJDRUY=\"} {\"password\":\"{S}\"}"),
            ("{'user':'QUJDRUY='} {'password':'hunter2'}", "{'user':'QUJDRUY='} {'password':'{S}'}"),
            ("{\"user\":\"QUJDRUY=\"} api_key=\"MIIB\nabcd\nefgh=\"", "{\"user\":\"QUJDRUY=\"} api_key=\"{S}\""),
        ];
        for (text, masked) in masked {
            assert_eq!(file_content(text, false), masked.replace("{S}", SECRET), "{text}");
        }
        let kept = [
            "{\"user\":\"QUJDRUY=\"} note=\"plain words\"",
            "<a href=\"/l?page=2&token=\" class=\"big\" title=\"x\">text</a>",
            "url=\"https://x.test/?page=2&token=\"+tok+\"&page=\"+n+\".\"",
            "{\"q\":\"a=\"} b=\"c=\" d=\"e\"",
            "note=\"say password=\" and then name=\"casey\"",
            "url=\"https://x.test/?token=\"+token\nr=get(url, headers={\"a\":\"b\"})",
            "var u=\"/l?token=\"+t;f(\"a\");",
            "fetch(url=\"/x?token=\"+tok,\"GET\")",
            "$u=\"/x?token=\".$tok;\necho \"done\";",
            "He wrote 'a=' and then b='c'",
        ];
        for text in kept {
            assert_eq!(file_content(text, false), text);
        }
    }

    #[test]
    fn a_plain_name_with_a_quoted_value_is_masked_and_ordinary_text_stays() {
        let masked = [
            ("password: \"hunter2\"", "password: \"{S}\""),
            ("db_password: 'hunter2'", "db_password: '{S}'"),
            ("api_key: \"abc123xyz\"  # note", "api_key: \"{S}\"  # note"),
            ("- token: \"abc123xyz\"", "- token: \"{S}\""),
            ("users:\n  - name: 'kim'\n    password: 'hunter2'\n    role: 'admin'", "users:\n  - name: 'kim'\n    password: '{S}'\n    role: 'admin'"),
            ("{ user: \"kim\", password: \"two words\" }", "{ user: \"kim\", password: \"{S}\" }"),
            ("12|  password: \"/hunt2\"", "12|  password: \"{S}\""),
            ("config.yml:12:password: \"hunter2\"", "config.yml:12:password: \"{S}\""),
            ("The password: \"hunter2\"", "The password: \"{S}\""),
            ("Here's the password: 'hunter2', keep it.", "Here's the password: '{S}', keep it."),
            ("Das neue password: \"abc123xyz\" gilt ab heute.", "Das neue password: \"{S}\" gilt ab heute."),
            ("새 password: \"hunter2\"", "새 password: \"{S}\""),
            ("p = input(\"Password: \")\npassword: \"hunter2\"", "p = input(\"Password: \")\npassword: \"{S}\""),
            ("password: \"hunter2", "password: \"{S}"),
            ("name: 'kim'\ntoken: 'abc123", "name: 'kim'\ntoken: '{S}"),
            ("password: \"hunt\nuser: \"bob\"", "password: \"{S}\nuser: \"bob\""),
            ("token: \"abc123\nuser: bob\nnote: \"x\"", "token: \"{S}\nnote: \"x\""),
            ("secret_key: \"correct-horse-12\"", "secret_key: \"{S}\""),
            ("key: \"aBcDeFgHiJkLmNoP\"", "key: \"{S}\""),
            ("key: \"abcd12-9f8e7d6c\"", "key: \"{S}\""),
            ("key: \"horsebattery12\"", "key: \"{S}\""),
            ("user: \"kim\" password: \"hunter2\" host: \"db\"", "user: \"kim\" password: \"{S}\" host: \"db\""),
            ("password: \"summer\" host=db", "password: \"{S}\" host=db"),
            ("The password: \"summer\".", "The password: \"{S}\"."),
            ("The password: \"hunter2\" works until Friday.", "The password: \"{S}\" works until Friday."),
            ("**password: \"summer\"**", "**password: \"{S}\"**"),
            ("<li>password: \"summer\"</li>", "<li>password: \"{S}\"</li>"),
            ("token: \"abc123\n비밀번호: \"hunter2\"", "token: \"{S}\n비밀번호: \"{S}\""),
            ("token: \"abc123\nverification code: \"482913\"", "token: \"{S}\nverification code: \"{S}\""),
            ("    12\tpassword: \"two words\"", "    12\tpassword: \"{S}\""),
            ("license_key: \"ABCDE-12345-FGHIJ-67890\"", "license_key: \"{S}\""),
            ("name: \"cut\npassword: \"hunter2\"", "name: \"cut\npassword: \"{S}\""),
            ("password: \"맑은 하늘 7\"", "password: \"{S}\""),
            ("secret: \"wJalrXUtnFEMI/K7MDENG\"", "secret: \"{S}\""),
            ("key: \"a8Fk29dLq0\"", "key: \"{S}\""),
            ("id: \"QUJDRUY=\" password: \"hunter2\"", "id: \"QUJDRUY=\" password: \"{S}\""),
            ("api_key: \"MIIB\n  abcd\n  efgh=\"", "api_key: \"{S}\""),
        ];
        for (text, masked) in masked {
            assert_eq!(file_content(text, false), masked.replace("{S}", SECRET), "{text}");
        }
        let kept = [
            "name: \"casey\"",
            "title: \"Say hello\"",
            "description: 'What the agent does'",
            "appToken: \"App token\", typeToken: \"Enter an app token\",",
            "nodeToken: \"토큰\"",
            "token: '앱 토큰',",
            "request_key: \"digest-open-1\".into(),",
            "source_key: \"src:shared-01\",",
            "key: \"no_answer:q-2\"",
            "episode_key: \"msg:iso-a1\"",
            "key: \"lfm2.5-230m\"",
            "key: \"toolSchemasInContext\"",
            "The key: \"simplicity\"",
            "key: \"ArrowDown\"",
            "password: \"\"",
            "password: \"${DB_PASSWORD}\"",
            "token: '$TOKEN'",
            "token_file: \"/run/token\"",
            "type Token = { token: \"access\" | \"refresh\" };",
            "log(\"token: \" + token + \".\")",
            "console.log('password: ', pw, 'user: ', user)",
            "p = input(\"Password: \")\nq = input(\"Again: \")",
            "print(\"Token: \")\nprint(\"done\")",
            "let s = \"password: \"+pw+\"&\";",
            "grep 'password: ' app.log | grep 'user: '",
            "Look for `password: \"` in the file, then report.",
            "She asked for the password: \"what is it for?\" and left.",
            "He said the token: \"is it still valid today?\"",
            "Write the token: \"refresh\" or \"access\".",
            "Er fragte nach dem Token: \"Ist es noch gültig?\"",
            "Der Hinweis zum Passwort: \"Bitte ändern\"",
            "회의 메모: \"비밀번호 규칙을 정하자\"",
            "그가 말한 token: \"아직 쓸 수 있나요?\"",
            "오늘의 할 일: \"우유 사기\"",
            "Meeting pw: \"12:30\"",
            "It's the pass: 'mountain road'",
        ];
        for text in kept {
            assert_eq!(file_content(text, false), text);
        }
    }

    #[test]
    fn a_yaml_value_on_the_next_line_or_behind_an_anchor_or_a_tag_is_masked() {
        let masked = [
            ("password:\n  \"hunter2\"", "password:\n  \"{S}\""),
            ("db:\n  password:\n    'hunter2'\n  user: 'kim'", "db:\n  password:\n    '{S}'\n  user: 'kim'"),
            ("- token:\r\n    \"abc123xyz\"\r\n", "- token:\r\n    \"{S}\"\r\n"),
            ("password: &pw \"hunter2\"", "password: &pw \"{S}\""),
            ("password: !!str 'two words'", "password: !!str '{S}'"),
            ("api_key: &k !vault \"abc123xyz\"  # note", "api_key: &k !vault \"{S}\"  # note"),
            ("password: !<tag:example.org:str> \"hunter2\"", "password: !<tag:example.org:str> \"{S}\""),
            ("password: &pw \"hunter2", "password: &pw \"{S}"),
            ("password:\n  hunter2", "password:\n  {S}"),
            ("note: !token: \"hunter2\"", "note: !token: \"{S}\""),
        ];
        for (text, masked) in masked {
            assert_eq!(file_content(text, false), masked.replace("{S}", SECRET), "{text}");
        }
        let kept = [
            "password:\n  \"length\": 12",
            "token:\n  \"v1\": \"a\"\n  \"v2\": \"b\"",
            "token:\n  - \"first\"\n  - \"second\"",
            "token:\n\"next\"",
            "  password:\n  \"next\"",
            "He asked for the password:\n  \"What is it for?\"",
            "Type the token:\n  \"next\"",
            "if token:\n    \"none\"",
            "class Password:\n    'Holds a password.'",
            "title:\n  \"Release 12 notes\"",
            "name: &n \"casey\"",
            "label: !!str \"Kim 1234\"",
            "fn f(token: &mut String, key: &dyn Name) {}",
            "fn f(token: &str) -> &str {",
            "const PIN: &str = \"SELECT 1\";",
            "password: !secret mqtt_password",
            "MasterUserPassword: !Ref DbPassword",
            "Er fragte nach dem Token:\n  \"Ist es noch gültig?\"",
            "비밀번호 규칙:\n  \"여덟 글자\"",
        ];
        for text in kept {
            assert_eq!(file_content(text, false), text);
        }
    }

    #[test]
    fn a_korean_name_in_quotes_is_a_field_name() {
        let masked = [
            ("{\"비밀번호\": \"hunter2\"}", "{\"비밀번호\": \"{S}\"}"),
            ("{'새 비번': 'two words'}", "{'새 비번': '{S}'}"),
            ("{\"user\": \"kim\", \"암호\": \"/hunt2\", \"role\": \"admin\"}", "{\"user\": \"kim\", \"암호\": \"{S}\", \"role\": \"admin\"}"),
            ("\"패스워드\" : \"hunter2\"", "\"패스워드\" : \"{S}\""),
            ("{\"인증번호\": \"482913\"}", "{\"인증번호\": \"{S}\"}"),
            ("{\"토큰\": \"abc123xyz\"}", "{\"토큰\": \"{S}\"}"),
            ("{\"API 키\": \"abc123xyz\"}", "{\"API 키\": \"{S}\"}"),
            ("{\"비밀번호\": \"hunter2", "{\"비밀번호\": \"{S}"),
        ];
        for (text, masked) in masked {
            assert_eq!(file_content(text, false), masked.replace("{S}", SECRET), "{text}");
        }
        let kept = [
            "{\"이름\": \"김하나\", \"제목\": \"비밀번호 규칙\"}",
            "{\"비밀번호 규칙\": \"8 characters\"}",
            "{\"비밀번호 변경일\": \"2026-12-25\"}",
            "{\"비밀번호\": \"필수\"}",
            "{\"비번\": \"김하나\"}",
            "{\"토큰\": \"3000개\"}",
            "{\"스키\": \"resort2026\"}",
            "{\"키\": \"173cm\"}",
            "{\"인증번호\": \"없음\"}",
            "{\"확인번호\": \"482913\"}",
            "\"암호\"라는 말은 \"code\"와 다르다.",
            "그는 \"비밀번호\"를 \"잊었다\"고 말했다.",
        ];
        for text in kept {
            assert_eq!(file_content(text, false), text);
        }
        assert_eq!(
            stored_json(&serde_json::json!({"비밀번호": "hunter2", "회원_password": "가나", "계정": {"비번": ["abc", 1234, "필수"]}, "이름": "김하나", "토큰": "3000개"})),
            serde_json::json!({"비밀번호": SECRET, "회원_password": SECRET, "계정": {"비번": [SECRET, SECRET, "필수"]}, "이름": "김하나", "토큰": "3000개"})
        );
    }

    #[test]
    fn an_anchor_or_a_tag_stands_after_a_quoted_name_too() {
        for (text, masked) in [
            ("\"password\": &pw \"hunter2\"", "\"password\": &pw \"{S}\""),
            ("'password': !!str 'two words'", "'password': !!str '{S}'"),
            ("{\"api_key\": !vault \"abc123xyz\", \"user\": \"kim\"}", "{\"api_key\": !vault \"{S}\", \"user\": \"kim\"}"),
            ("\"비밀번호\": &pw \"hunter2\"", "\"비밀번호\": &pw \"{S}\""),
            ("\"password\": !!str \"hunter2", "\"password\": !!str \"{S}"),
            ("\"password\": &pw\n  \"hunter2\"", "\"password\": &pw\n  \"{S}\""),
            ("password: &pw\n  \"hunter2\"", "password: &pw\n  \"{S}\""),
            ("- token: &t\r\n    'abc123xyz'", "- token: &t\r\n    '{S}'"),
        ] {
            assert_eq!(file_content(text, false), masked.replace("{S}", SECRET), "{text}");
        }
        for text in [
            "\"title\": &t \"Release 12 notes\"",
            "\"password\": !secret mqtt_password",
            "'password': *pw",
            "\"label\": !!str \"Kim 1234\"",
            "title: &t\n  \"Release 12 notes\"",
            "if token: &x\n  \"none\"",
        ] {
            assert_eq!(file_content(text, false), text);
        }
    }

    #[test]
    fn a_korean_field_after_a_cut_value_is_masked() {
        for (text, masked) in [
            ("{\"name\": \"cut\n12|\"비밀번호\":\"hunter2\"}", "{\"name\": \"cut\n12|\"비밀번호\":\"{S}\"}"),
            ("{'name': 'cut\n12|'새 비번': 'hunter2'}", "{'name': 'cut\n12|'새 비번': '{S}'}"),
            ("{\"name\": \"cut\n\"암호\":\"hunter2\"}", "{\"name\": \"cut\n\"암호\":\"{S}\"}"),
            ("notes.json-12-\"name\": \"cut\nnotes.json-13-\"비밀번호\":\"hunter2\"", "notes.json-12-\"name\": \"cut\nnotes.json-13-\"비밀번호\":\"{S}\""),
            ("{\"password\": \"abc\n12|\"비밀번호\":\"hunter2\"}", "{\"password\": \"{S}\n12|\"비밀번호\":\"{S}\"}"),
            ("{\"name\": \"cut\n12|\"비밀번호\":\"hunter2", "{\"name\": \"cut\n12|\"비밀번호\":\"{S}"),
        ] {
            assert_eq!(file_content(text, false), masked.replace("{S}", SECRET), "{text}");
        }
        for text in [
            "{\"name\": \"cut\n12|\"제목\":\"규칙 12\"}",
            "{\"name\": \"cut\n12|\"비밀번호 규칙\":\"8 characters\"}",
            "{\"name\": \"one\ntwo\", \"제목\": \"비밀번호\"}",
        ] {
            assert_eq!(file_content(text, false), text);
        }
    }

    #[test]
    fn a_path_under_a_korean_key_or_code_name_stays() {
        for (text, masked) in [
            ("{\"비밀번호\": \"/hunt2\"}", "{\"비밀번호\": \"{S}\"}"),
            ("{\"패스워드\": \"~hunt2\"}", "{\"패스워드\": \"{S}\"}"),
            ("{\"API 키\": \"abc123xyz\"}", "{\"API 키\": \"{S}\"}"),
            ("{\"PIN 번호\": \"4829\"}", "{\"PIN 번호\": \"{S}\"}"),
        ] {
            assert_eq!(file_content(text, false), masked.replace("{S}", SECRET), "{text}");
        }
        for text in [
            "{\"API 키\": \"/run/keys/api\"}",
            "{\"패스코드\": \"/etc/lina/code\"}",
            "{\"PIN 번호\": \"~/pin\"}",
            "{'핀 코드': '/run/pin'}",
            "{\"api_key\": \"/run/keys/api\"}",
            "API 키: /run/keys/api",
        ] {
            assert_eq!(file_content(text, false), text);
        }
        let paths = serde_json::json!({"API 키": "/run/keys/api", "패스코드": ["~/code"], "password": "kim"});
        assert_eq!(stored_json(&paths), serde_json::json!({"API 키": "/run/keys/api", "패스코드": ["~/code"], "password": SECRET}));
    }

    #[test]
    fn names_in_numbered_lines_and_of_several_parts_are_read_alike() {
        for (text, masked) in [
            ("12|password:\n13|  \"hunter2\"", "12|password:\n13|  \"{S}\""),
            ("12|  - token:\n13|      'abc123xyz'", "12|  - token:\n13|      '{S}'"),
            ("12|\"password\":\n13|  \"hunter2\"", "12|\"password\":\n13|  \"{S}\""),
            ("12|\"비밀번호\":\n13|  \"hunter2\"", "12|\"비밀번호\":\n13|  \"{S}\""),
            ("{\"회원-비밀번호\": \"hunter2\"}", "{\"회원-비밀번호\": \"{S}\"}"),
            ("{'db.암호': 'hunter2'}", "{'db.암호': '{S}'}"),
            ("password: \"summer\" 사용자: \"kim\"", "password: \"{S}\" 사용자: \"kim\""),
        ] {
            assert_eq!(file_content(text, false), masked.replace("{S}", SECRET), "{text}");
        }
        for text in [
            "12|title:\n13|  \"Release 12 notes\"",
            "12|password:\n13|  \"length\": 12",
            "12|if token:\n13|    \"none\"",
            "12|  password:\n13|  \"next\"",
            "12|\"title\":\n13|  \"Release 12 notes\"",
            "{\"회원-이름\": \"kim 1234\"}",
            "token: \"refresh\" 로 바꾼 뒤 결과: 정상",
        ] {
            assert_eq!(file_content(text, false), text);
        }
    }

    #[test]
    fn a_field_on_the_line_below_a_quoted_name_is_no_value_of_it() {
        for (text, masked) in [
            ("\"database\": &db\n  \"password\": \"hunter2\"", "\"database\": &db\n  \"password\": \"{S}\""),
            ("\"db\": !!map\n  \"api_key\": \"abc123xyz\"", "\"db\": !!map\n  \"api_key\": \"{S}\""),
            ("\"database\":\n  \"password\": \"hunter2\"", "\"database\":\n  \"password\": \"{S}\""),
            ("12|\"database\":\n13|  \"비밀번호\": \"hunter2\"", "12|\"database\":\n13|  \"비밀번호\": \"{S}\""),
            ("'database':\n  'password' : 'hunter2'", "'database':\n  'password' : '{S}'"),
            ("\"tokens\":\n  \"user\": \"kim\"\n  \"token\": \"abc123xyz\"", "\"tokens\":\n  \"user\": \"kim\"\n  \"token\": \"{S}\""),
            ("12|\"password\": &a\n13|  \"hunter2\"", "12|\"password\": &a\n13|  \"{S}\""),
        ] {
            assert_eq!(file_content(text, false), masked.replace("{S}", SECRET), "{text}");
        }
        for text in [
            "\"database\": &db\n  \"name\": \"kim\"",
            "\"password\":\n  \"length\": \"12 or more\"",
            "\"token\":\n  \"kind\": \"access\"",
        ] {
            assert_eq!(file_content(text, false), text);
        }
    }

    #[test]
    fn a_name_and_its_value_can_stand_in_different_quotes() {
        for (text, masked) in [
            ("\"password\": 'hunter2'", "\"password\": '{S}'"),
            ("'비밀번호': \"two words\"", "'비밀번호': \"{S}\""),
            ("{'user': \"kim\", 'token': \"abc123xyz\"}", "{'user': \"kim\", 'token': \"{S}\"}"),
            ("\"password\": 'hunter2", "\"password\": '{S}"),
            ("{\"사용자_password\": \"hunter2\"}", "{\"사용자_password\": \"{S}\"}"),
        ] {
            assert_eq!(file_content(text, false), masked.replace("{S}", SECRET), "{text}");
        }
        for text in [
            "\"title\": 'Release 12 notes'",
            "if '\"password\":' in line: print('found')",
            "body = '{\"token\":' + t + '}'",
            "grep '\"api_key\":' file | cut -d'\"' -f4",
            "'비밀번호': \"필수\"",
            "{'user': \"kim\", 'role': \"admin\"}",
            "\"token\": '' + token + ''",
        ] {
            assert_eq!(file_content(text, false), text);
        }
    }

    #[test]
    fn a_korean_name_without_quotes_is_read_as_an_english_one() {
        for (text, masked) in [
            ("비밀번호: &a \"hunter2\"", "비밀번호: &a \"{S}\""),
            ("비밀번호: \"two words\"", "비밀번호: \"{S}\""),
            ("임시비밀번호: \"two words\"", "임시비밀번호: \"{S}\""),
            ("암호: \"/hunt2\"", "암호: \"{S}\""),
            ("비밀번호 = 'two words'", "비밀번호 = '{S}'"),
            ("- API 키: &a \"abc123xyz\"", "- API 키: &a \"{S}\""),
            ("비밀번호:\n  \"hunter2\"", "비밀번호:\n  \"{S}\""),
        ] {
            assert_eq!(file_content(text, false), masked.replace("{S}", SECRET), "{text}");
        }
        for text in [
            "비밀번호: \"여덟 글자\"",
            "비밀번호: &a \"여덟 글자\"",
            "제목: \"Release 12 notes\"",
            "토큰: \"3000개\"",
            "API 키: \"/run/keys/api\"",
            "비밀번호 규칙: \"two words\"",
        ] {
            assert_eq!(file_content(text, false), text);
        }
    }

    #[test]
    fn a_next_field_of_two_words_ends_a_value() {
        for (text, masked) in [
            ("password: \"summer\" API 키: \"abc123xyz\"", "password: \"{S}\" API 키: \"{S}\""),
            ("password: \"two words\" 새 비번: \"hunter2\"", "password: \"{S}\" 새 비번: \"{S}\""),
            ("password: \"summer\" 새 이름: \"kim\"", "password: \"{S}\" 새 이름: \"kim\""),
            ("password: \"summer\" 회원 ID: \"kim\"", "password: \"{S}\" 회원 ID: \"kim\""),
            ("password: \"summer\" verification code: \"482913\"", "password: \"{S}\" verification code: \"{S}\""),
            ("암호: &a 'two words' PIN 번호: '4829'", "암호: &a '{S}' PIN 번호: '{S}'"),
        ] {
            assert_eq!(file_content(text, false), masked.replace("{S}", SECRET), "{text}");
        }
        for text in [
            "token: \"refresh\" 로 바꾼 뒤 결과: 정상",
            "token: \"refresh\" and then: done",
            "token: \"expired\" the error code: 401",
            "password: \"string\" country code: KR",
            "제목: \"두 단어\" 새 이름: \"kim\"",
            "token: \"access\" 또는 \"refresh\" 가운데 하나",
        ] {
            assert_eq!(file_content(text, false), text);
        }
    }

    #[test]
    fn a_korean_passcode_or_pin_is_judged_as_an_english_one() {
        for (text, masked) in [
            ("패스코드: \"two words\"", "패스코드: \"{S}\""),
            ("passcode: \"two words\"", "passcode: \"{S}\""),
            ("PIN 번호: &a \"4829\" 오늘부터", "PIN 번호: &a \"{S}\" 오늘부터"),
            ("pin: &a \"4829\" from today", "pin: &a \"{S}\" from today"),
            ("패스코드: &a \"summer\".", "패스코드: &a \"{S}\"."),
            ("비밀 번호: \"two words\"", "비밀 번호: \"{S}\""),
            ("{\"비밀 번호\": \"hunter2\"}", "{\"비밀 번호\": \"{S}\"}"),
            ("비밀 번호는 hunter2", "비밀 번호는 {S}"),
            ("임시패스코드: \"two words\"", "임시패스코드: \"{S}\""),
            ("핀 코드:\n  \"4829\"", "핀 코드:\n  \"{S}\""),
        ] {
            assert_eq!(file_content(text, false), masked.replace("{S}", SECRET), "{text}");
        }
        for text in [
            "패스코드: \"네 자리 숫자\"",
            "PIN 번호: \"~/pin\"",
            "API 키: \"두 단어\"",
            "pin: \"two words\"",
            "패스코드: \"/etc/lina/code\"",
        ] {
            assert_eq!(file_content(text, false), text);
        }
    }

    #[test]
    fn a_secret_named_field_is_masked_and_ordinary_text_stays() {
        let mask = |t: &str| t.replace("hunter2", SECRET).replace("abc123xyz", SECRET);
        let masked = [
            r#"{"user":"casey","password":"hunter2"}"#, r#"{"accessToken":"abc123xyz"}"#,
            "{'api_key': 'abc123xyz'}", r#"login password="hunter2" now"#, "set token='abc123xyz' please",
            "a=1&password=hunter2&b=2", "password=hunter2&a=1", "a=&password=hunter2",
            "password=hunter2&a=", "a=1&accessToken=abc123xyz", "1|password=hunter2&a=1",
            "note\npassword=hunter2&a=1", "user casey password: hunter2", "password: hunter2",
            "password: hunter2 ", "password: hunter2\r\n",
        ];
        let kept = [
            "I reset the password yesterday", "Remember the password: never write it down",
            r#""token_count": 12"#, "token_count: 12", "password_policy: strict",
            "The meeting is at: 09:15", "password: 09:15", "Call 415-555-0199 or +82 10 1234 5678 tomorrow",
            "a=1&phone=415-555-0199", "a=1&token_count=12", "a=1&password_policy=strict",
            "keyboard=clicky&a=1", "monkey=banana&a=1", "a|password=hunter2&b=1",
            "I set password=hunter2 in prose", "a=1&token=/usr/bin", "a=1&token=$HOME",
            "a=1&password=$HOME", "tokenizer: cl100k",
        ];
        for sf in [false, true] {
            for text in masked { assert_eq!(file_content(text, sf), mask(text), "sf={sf} {text}"); }
            for text in kept { assert_eq!(file_content(text, sf), text, "sf={sf} {text}"); }
        }
        let cases = [
            ("export API_KEY=abc123xyz\n", false, ""),
            ("export API_KEY=abc123xyz\n", true, "export API_KEY={S}\n"),
            ("KEYBOARD=clicky\n", true, ""),
            ("SSH_AUTH_SOCK=/run/agent.sock\n", true, ""),
            ("a=1&password=/tmp/hunter2", false, "a=1&password={S}"),
            ("password: alpha.beta.gamma", false, "password: {S}"),
            (r#"{"password":"alpha\"beta"}"#, false, r#"{"password":"{S}"}"#),
            (r#"login password="alpha\"beta" now"#, false, r#"login password="{S}" now"#),
            (r"{'api_key': 'alpha\'beta'}", false, "{'api_key': '{S}'}"),
            ("PASSWORD=alpha\\&beta\n", true, "PASSWORD={S}\n"),
            ("PASSWORD=alpha\\&beta\n", false, ""),
            ("PASSWORD=alpha\\\"beta\nX=1&Y=2\n", true, "PASSWORD={S}\nX=1&Y=2\n"),
            (r#"MY_PASSWORD_VALUE="a\"secret""#, true, r#"MY_PASSWORD_VALUE="{S}""#),
            (r#"MY_PASSWORD_VALUE="a\\" # keep"#, true, r#"MY_PASSWORD_VALUE="{S}" # keep"#),
        ];
        for (input, sf, exp) in cases {
            let expected = if exp.is_empty() { input.to_owned() } else { exp.replace("{S}", SECRET) };
            assert_eq!(file_content(input, sf), expected, "sf={sf} {input}");
        }
    }

    #[test]
    fn a_label_that_may_head_plain_text_masks_only_a_value_that_looks_like_a_secret() {
        let cases = [
            ("The key: simplicity.", "The key: simplicity."),
            ("The key: kJ8x2LpQ9zWm.", "The key: {S}."),
            (r#"const key = "theme";"#, r#"const key = "theme";"#),
            (r#"const key = "kJ8x2LpQ9zWm";"#, r#"const key = "{S}";"#),
            ("Pass: 12, Fail: 0", "Pass: 12, Fail: 0"),
            ("Pass: x7Kq92LmZp4, Fail: 0", "Pass: {S}, Fail: 0"),
            ("secret: be kind", "secret: be kind"),
            ("key: kQzXmPvLrTwNbYcHdGf", "key: {S}"),
            ("key: Simplicity", "key: Simplicity"),
            ("key: 2024-01-15", "key: 2024-01-15"),
        ];
        for sf in [false, true] {
            for (input, exp) in cases {
                assert_eq!(file_content(input, sf), exp.replace("{S}", SECRET), "sf={sf} {input}");
            }
        }
        let assignments = [
            ("KEY=theme\n", "KEY=theme\n"),
            ("KEY=kJ8x2LpQ9zWm\n", "KEY={S}\n"),
            ("PASS=12\n", "PASS=12\n"),
        ];
        for (input, exp) in assignments {
            assert_eq!(file_content(input, true), exp.replace("{S}", SECRET), "{input}");
        }
    }

    #[test]
    fn a_label_that_always_means_a_secret_masks_any_value() {
        let cases = [
            ("My password: hunter2", "My password: {S}"),
            ("pw: 0000", "pw: {S}"),
            ("My pin: 1234", "My pin: {S}"),
            ("token: letmein", "token: {S}"),
            ("api_key: letmein", "api_key: {S}"),
            ("client_secret: letmein", "client_secret: {S}"),
            ("db_pass: letmein", "db_pass: {S}"),
            ("sk-abcdefghij0123456789", "«redacted:sk-…»"),
        ];
        for sf in [false, true] {
            for (input, exp) in cases {
                assert_eq!(file_content(input, sf), exp.replace("{S}", SECRET), "sf={sf} {input}");
            }
        }
        assert_eq!(file_content("DB_PASS=letmein\n", true), format!("DB_PASS={SECRET}\n"));
    }

    #[test]
    fn a_korean_label_for_a_password_pin_or_key_masks_the_value_after_it() {
        let cases = [
            ("비밀번호: 1234", "비밀번호: {S}"),
            ("내 비밀번호는 hunter2야.", "내 비밀번호는 {S}야."),
            ("비번 0000", "비번 {S}"),
            ("임시비밀번호 = letmein", "임시비밀번호 = {S}"),
            ("암호: letmein", "암호: {S}"),
            ("핀 번호: 4821", "핀 번호: {S}"),
            ("PIN번호 4821", "PIN번호 {S}"),
            ("API 키: kJ8x2LpQ9zWm", "API 키: {S}"),
            ("키: kJ8x2LpQ9zWm", "키: {S}"),
            ("키: simplicity", "키: simplicity"),
            ("토큰: abc123xyz9", "토큰: {S}"),
            ("토큰 3000개 초과", "토큰 3000개 초과"),
            ("비밀번호 변경 방법", "비밀번호 변경 방법"),
            ("비밀번호를 입력하세요", "비밀번호를 입력하세요"),
            ("암호화: AES256", "암호화: AES256"),
            ("스키 2024", "스키 2024"),
            ("비밀번호: 09:15", "비밀번호: 09:15"),
        ];
        for sf in [false, true] {
            for (input, exp) in cases {
                assert_eq!(file_content(input, sf), exp.replace("{S}", SECRET), "sf={sf} {input}");
            }
        }
    }

    #[test]
    fn a_labelled_sign_in_code_is_masked_and_the_work_text_around_it_stays() {
        let cases = [
            ("Amount: 1,250,000 KRW, Date: 2026-12-31, OTP: 482913, Ref: INV-2026-0412", "Amount: 1,250,000 KRW, Date: 2026-12-31, OTP: {S}, Ref: INV-2026-0412"),
            ("Order total: 89,000원 / 인증번호 482913 / 배송 12월 20일", "Order total: 89,000원 / 인증번호 {S} / 배송 12월 20일"),
            ("Your verification code is 482913.", "Your verification code is {S}."),
            ("one-time code: 4829AB", "one-time code: {S}"),
            ("2FA code: 482913", "2FA code: {S}"),
            ("인증번호는 482913입니다.", "인증번호는 {S}입니다."),
            ("보안코드: 4821", "보안코드: {S}"),
            ("passcode: 0000", "passcode: {S}"),
            (r#"{"amount":1250000,"due":"2026-12-31","otp":"482913"}"#, r#"{"amount":1250000,"due":"2026-12-31","otp":"{S}"}"#),
            (r#"{"verificationCode":"482913"}"#, r#"{"verificationCode":"{S}"}"#),
            ("amount=5000&one_time_code=482913&date=2026-12-31", "amount=5000&one_time_code={S}&date=2026-12-31"),
            // A Hangul letter touching the label or the value is not part of either word.
            ("Your verification code is 482913야.", "Your verification code is {S}야."),
            ("일회용otp 482913", "일회용otp {S}"),
        ];
        let kept = [
            "Booking confirmation code: ABC123, flight KE017 on 2026-12-20.",
            "예약 확인번호: R12345678",
            "카드 승인번호: 30012345, 금액 1,250,000원",
            "인증번호 6자리를 입력하세요",
            "OTP is enabled for the team account.",
            "otp: enabled",
            "The security code review is on 12/20.",
            "error code: 4041", "promo code: SAVE2026", "zip code: 06236", "code: 482913",
            "hotpot 1234",
        ];
        for sf in [false, true] {
            for (input, exp) in cases {
                assert_eq!(file_content(input, sf), exp.replace("{S}", SECRET), "sf={sf} {input}");
            }
            for text in kept { assert_eq!(file_content(text, sf), text, "sf={sf} {text}"); }
        }
        assert_eq!(file_content("OTP_CODE=482913\n", true), format!("OTP_CODE={SECRET}\n"));
    }

    /// The engine waits a bounded time for a long output's mask and keeps nothing when it does not come (lina#1164), so
    /// one letter beyond ASCII must not move the masking of the whole text off its fast path.
    #[test]
    fn a_long_text_masks_as_fast_with_a_letter_beyond_ascii() {
        let count: String = (1..=100_000).map(|i| format!("{i}\n")).collect();
        let fastest = |text: &str| (0..3).map(|_| { let at = std::time::Instant::now(); file_content(text, false); at.elapsed() }).min().unwrap();
        let (ascii, hangul) = (fastest(&format!("a\n{count}")), fastest(&format!("한\n{count}")));
        assert!(hangul < ascii * 5, "ascii {ascii:?}, hangul {hangul:?}");
    }

    #[test]
    fn a_link_query_value_is_masked_only_when_its_name_or_value_says_secret() {
        let cases = [
            ("https://x.test/a?key=apples&code=KR&lang=en", "https://x.test/a?key=apples&code=KR&lang=en"),
            ("https://x.test/a?key=apples%20and%20pears", "https://x.test/a?key=apples%20and%20pears"),
            ("https://x.test/a?session=abc", "https://x.test/a?session=abc"),
            ("https://x.test/a?%6bey=apples", "https://x.test/a?%6bey=apples"),
            ("https://x.test/a?key=kJ8x2LpQ9zWm&code=4%2F0AX4XfWhq", "https://x.test/a?key=***&code=***"),
            ("https://x.test/a?session=a1B2c3D4e5#top", "https://x.test/a?session=***#top"),
            ("https://x.test/a?%6bey=kJ8x2LpQ9zWm", "https://x.test/a?%6bey=***"),
            ("https://x.test/a?token=1&password=letmein", "https://x.test/a?token=***&password=***"),
            ("https://x.test/a?access-token=abc", "https://x.test/a?access-token=***"),
        ];
        for (input, exp) in cases {
            assert_eq!(url_credentials(input), exp, "{input}");
        }
    }

    #[test]
    fn a_mib_line_of_bars_is_read_within_two_seconds() {
        let mut line = "ab|".repeat((1024_usize * 1024).div_ceil(3));
        line.push('&');
        let started = std::time::Instant::now();
        let read = file_content(&line, false);
        assert!(started.elapsed() < std::time::Duration::from_secs(2));
        assert_eq!(read, line);

        // Include `=` so `form_fields` cannot skip the `|` boundary scan via an `=` check.
        let mut with_eq = line;
        with_eq.push_str("a=1&b=2");
        let started = std::time::Instant::now();
        let read = file_content(&with_eq, false);
        assert!(started.elapsed() < std::time::Duration::from_secs(2));
        assert_eq!(read, with_eq);
    }

    #[test]
    fn a_key_that_a_hyphen_joins_to_a_word_is_masked_in_logs_errors_and_tool_output() {
        // Joined here so that no line of this file has the form of a key.
        let random = "q7Rk2Zp9Lw4Xv8Bn3Td6";
        for (prefix, body) in [
            ("sk-", format!("proj-{random}_{random}")),
            ("sk-", "abcdefghij0123456789".to_owned()),
            ("ghp_", random.to_owned()),
            ("github_pat_", format!("{random}_{random}")),
            // No ordinary name holds these prefixes, so what follows them is not judged.
            ("glpat-", "Vr7uUsv-xBClA81-QzD1".to_owned()),
            ("AKIA", "QWERTYUIOPASDFGH".to_owned()),
            ("SG.", random.to_owned()),
            ("npm_", random.to_owned()),
            ("fc-", "3f3d166b3507302c73e73bd519eb98cc".to_owned()),
            ("am_", random.to_owned()),
        ] {
            let text = format!("open /srv/backup-{prefix}{body}/notes.txt failed");
            let masked = format!("open /srv/backup-«redacted:{prefix}…»/notes.txt failed");
            assert_eq!(file_content(&text, false), masked, "tool output");
            assert_eq!(card(&text, &[]), masked, "log line");
            assert_eq!(stored(&text), masked, "stored error");
            assert_eq!(stored_json(&serde_json::json!({"cause": text})), serde_json::json!({"cause": masked}));
        }
    }

    #[test]
    fn a_name_that_holds_the_letters_of_a_prefix_after_a_hyphen_stays() {
        for text in [
            "docs/risk-management-plan-2026.md",
            "desk-booking-overview and disk-space-report-20241215T101500",
            "locales/messages-sk-translations.json",
            "dist/messages-sk-DfG3kLm9.js",
            "web-sk-SK-messages-2024-01-15",
            "messages-en-SG.properties",
            "app-zh-SG.translation-file.json",
            "run-npm_configuration.log",
            "site-fc-toolbarChunkPrimary",
            "publish-pypi-package-v1beta1",
        ] {
            assert_eq!(file_content(text, true), text);
            assert_eq!(stored(text), text);
        }
    }

    #[test]
    fn a_joined_key_inside_a_longer_secret_leaves_no_part_of_it() {
        let key = ["-ghp", "_q7Rk2Zp9Lw4X"].concat();
        let jwt = ["eyJ", "hbGciOiJIUzI1NiJ9.cGF5bG9hZA", &key, ".c2lnbmF0dXJl"].concat();
        let bot = ["110201543", ":AAHdqTcvCH1vGWJ", &key].concat();
        for text in [file_content(&jwt, false), stored(&jwt)] {
            assert_eq!(text, SECRET);
        }
        for text in [file_content(&bot, false), stored(&bot)] {
            assert_eq!(text, format!("110201543:{SECRET}"));
        }
    }

    /// Every prefix in these lines follows a hyphen and goes on as a name, so judging each one to its end takes minutes.
    #[test]
    fn a_mib_line_of_joined_prefixes_is_read_within_two_seconds() {
        for unit in ["a-sk-", "a-sk-b-pypi-c.d-fal_e"] {
            let line = unit.repeat(1024 * 1024 / unit.len());
            let started = std::time::Instant::now();
            let read = file_content(&line, false);
            assert!(started.elapsed() < std::time::Duration::from_secs(2), "{unit}: {:?}", started.elapsed());
            assert_eq!(read, line);
        }
    }

    #[test]
    fn the_shapes_of_more_providers_are_masked_whole() {
        // Joined here so that no line of this file has the form of a key.
        let (short, random) = ("q7Rk2Zp9Lw4Xv8Bn3Td6Yc", "q7Rk2Zp9Lw4Xv8Bn3Td6Yc5Hs1Mf0Jg8Ea2Uo4Ki9Pq3");
        for (prefix, body) in [
            ("SG.", format!("{short}.{random}")),
            ("ASIA", "Q7RK2ZP9LW4XV8BN".to_owned()),
            ("rk_test_", short.to_owned()),
            ("whsec_", short.to_owned()),
            ("GHP_", random[..36].to_owned()),
            ("GITHUB_PAT_", format!("{short}_{random}")),
        ] {
            for before in ["use ", "/srv/", "backup-"] {
                let text = format!("{before}{prefix}{body} now");
                let masked = format!("{before}«redacted:{prefix}…» now");
                assert_eq!(file_content(&text, false), masked);
                assert_eq!(stored(&text), masked);
            }
        }
        // A field's rule hides both parts of a pair, and still does.
        assert_eq!(file_content(&["key: ASIA", "Q7RK2ZP9LW4XV8BN:q7Rk2Zp9"].concat(), false), format!("key: {SECRET}"));
        // The second part ends where another secret begins.
        assert_eq!(file_content(&format!("SG.{short}.{random} password: hunter2"), false), format!("«redacted:SG.…» password: {SECRET}"));
        for text in [
            "GITHUB_PAT_FOR_RELEASES=1 and GHS_CONFIGURATION",
            "ASIA-PACIFIC and ASIAPACIFIC offices",
            "messages-en-SG.translations-of-the-settings.properties",
            "whsec_ and rk_test_ keys",
        ] {
            assert_eq!(stored(text), text);
        }
    }

    #[test]
    fn a_bearer_token_outside_of_a_header_is_masked_and_ordinary_text_stays() {
        let token = ["q7Rk2Zp9Lw4Xv8Bn", "3Td6Yc5Hs1Mf.0Jg8/Ea2+Uo4=="].concat();
        for (text, masked) in [
            (format!("sent Bearer {token}, then waited"), "sent Bearer {S}, then waited"),
            (format!("{{\"Authorization\": \"bearer {token}\"}}"), "{\"Authorization\": \"bearer {S}\"}"),
            (format!("The bearer {token}."), "The bearer {S}."),
        ] {
            assert_eq!(file_content(&text, false), masked.replace("{S}", SECRET));
        }
        for text in [
            "bearer authentication-and-authorization/middleware.rs",
            "A bearer token-verification-and-signing step, since 2026-12-26.",
            "Bearer $ACCESS_TOKEN and Bearer <token>",
        ] {
            assert_eq!(stored(text), text);
        }
    }

    #[test]
    fn prefixed_preserves_labels_and_token_boundaries() {
        let sk_live = format!("sk_live_{}", "a".repeat(12));
        let sk_under = format!("sk_live_{}_tail", "a".repeat(5));
        let am_key = format!("am_{}", "A".repeat(20));
        let cases = [
            (sk_live.as_str(), "«redacted:sk_live_…»"),
            (sk_under.as_str(), "«redacted:sk_live_…»"),
            ("am_example_identifier_123456", "am_example_identifier_123456"),
            (am_key.as_str(), "«redacted:am_…»"),
            ("task-a.sk-abcdefghij0123456789", "task-a.«redacted:sk-…»"),
            ("x_sk-abcdefghij0123456789", "x_sk-abcdefghij0123456789"),
            ("한sk-abcdefghij0123456789야", "한«redacted:sk-…»야"),
        ];
        for (input, expected) in cases {
            assert_eq!(file_content(input, false), expected, "{input}");
        }
        let tail_secret = format!("{}&a=1&password=hunter2", "ab|".repeat(1000));
        assert_eq!(
            file_content(&tail_secret, false),
            format!("{}&a=1&password={SECRET}", "ab|".repeat(1000))
        );
        let tail_key = format!("{}sk-abcdefghij0123456789", "ab|".repeat(1000));
        assert_eq!(
            file_content(&tail_key, false),
            format!("{}«redacted:sk-…»", "ab|".repeat(1000))
        );
    }
}
