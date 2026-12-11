//! Redacts text before the model sees it: file content and exact secret values.
//! Masks hold no secret characters so a model writing them back cannot leak partial keys.

use std::cmp::Reverse;
use std::sync::LazyLock;

use regex::{Captures, Regex, bytes};

pub const SECRET: &str = "«redacted-secret»";

/// `text` with every occurrence of each of `values`, in the order given, as [`SECRET`]; an empty value masks nothing.
pub fn exact(values: &[String], text: &str) -> String {
    let pairs: Vec<(&str, &str)> = values.iter().map(|v| (v.as_str(), SECRET)).collect();
    let (out, _) = masked(&pairs, text.as_bytes(), true);
    String::from_utf8(out).expect("whole UTF-8 values replaced in UTF-8 text leave UTF-8")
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
pub(crate) static KEY_MARKER: LazyLock<bytes::Regex> =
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
pub(crate) fn cut_key_blocks(text: &str) -> String {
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

fn token_char(ch: char) -> bool {
    ch.is_ascii_alphanumeric() || ch == '_' || ch == '-'
}

static PREFIX: LazyLock<(Regex, Vec<&'static str>)> = LazyLock::new(|| {
    let mut alts = Vec::new();
    let mut labels = Vec::new();
    for &(group, body) in PREFIX_GROUPS {
        for prefix in group.split_ascii_whitespace() {
            alts.push(format!("{}{body}", regex::escape(prefix)));
            labels.push(prefix);
        }
    }
    (Regex::new(&alts.join("|")).unwrap(), labels)
});

static PATTERNS: LazyLock<Vec<(Regex, String)>> = LazyLock::new(|| {
    let hdr = "x-api-key|x-goog-api-key|api-key|apikey|x-api-token|x-auth-token|x-access-token";
    let hdr_pat = format!(r"(?i)((?:{hdr})\s*:\s*)\S+");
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
        // Keeps Telegram's numeric bot id while masking the secret after the colon.
        (r"(bot)?(\d{8,}):[-A-Za-z0-9_]{30,}", "${1}${2}:{S}"),
    ];
    specs
        .iter()
        .map(|(p, m)| (Regex::new(p).unwrap(), m.replace("{S}", SECRET)))
        .collect()
});

static ASSIGNMENT: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?m)^((?:\d+\|)?[ \t]*(?:export[ \t]+)?([A-Za-z_][A-Za-z0-9_]*)=)([^\n]*)")
        .unwrap()
});

const SECRET_PARTS: &str =
    "APIKEY KEY TOKEN SECRET PASSWORD PASSWD PASS PW CREDENTIAL CREDENTIALS AUTH";
/// Password names mask a path too; other names keep one (`SSH_AUTH_SOCK=/run/agent.sock`).
const PASSWORD_PARTS: &str = "PASSWORD PASSWD PASS PW";
const FIELD_NAME: &str = r"[A-Za-z_][A-Za-z0-9_.\-]*";

static FIELD_PATTERNS: LazyLock<(Vec<Regex>, Regex)> = LazyLock::new(|| {
    let f = FIELD_NAME;
    let quoted = [
        format!(r#"(?i)"(?P<name>{f})"\s*:\s*"(?P<value>(?:\\.|[^"\\])*)""#),
        format!(r"(?i)'(?P<name>{f})'\s*:\s*'(?P<value>(?:\\.|[^'\\])*)'"),
        format!(r#"(?i)(?P<name>{f})\s*=\s*"(?P<value>(?:\\.|[^"\\])*)""#),
        format!(r"(?i)(?P<name>{f})\s*=\s*'(?P<value>(?:\\.|[^'\\])*)'"),
    ];
    let colon = format!(r#"(?im)(?P<name>{f})\s*:\s*(?P<value>[^\s,;&|"']+)[ \t]*\r?(?:$|[,;&])"#);
    (
        quoted
            .into_iter()
            .map(|p| Regex::new(&p).unwrap())
            .collect(),
        Regex::new(&colon).unwrap(),
    )
});

/// Redacts `text` read from a file. `secret_file` also masks shell assignments (e.g. rc files).
pub fn file_content(text: &str, secret_file: bool) -> String {
    let mut text = prefixed(text);
    for (pattern, mask) in PATTERNS.iter() {
        text = pattern.replace_all(&text, mask.as_str()).into_owned();
    }
    // Before the line-start pass so a form starting with a secret name keeps the later pairs.
    text = secret_fields(&text);
    if secret_file {
        text = ASSIGNMENT
            .replace_all(&text, |c: &Captures| {
                format!("{}{}", &c[1], assigned(&c[2], &c[3]))
            })
            .into_owned();
    }
    text
}

fn secret_fields(text: &str) -> String {
    let (quoted, colon) = &*FIELD_PATTERNS;
    let out = quoted
        .iter()
        .fold(text.to_owned(), |acc, pat| mask_fields(&acc, pat, false));
    mask_fields(&form_fields(&out), colon, true)
}

fn form_fields(text: &str) -> String {
    if !text.contains('&') {
        return text.to_owned();
    }
    let (mut out, mut i) = (String::with_capacity(text.len()), 0);
    while i < text.len() {
        if form_bound(text, i)
            && let Some((end, masked)) = form_run(text, i)
        {
            out.push_str(&masked);
            i = end;
            continue;
        }
        let ch = text[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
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

fn mask_fields(text: &str, pattern: &Regex, reject_clock: bool) -> String {
    pattern
        .replace_all(text, |caps: &Captures| {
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
        .into_owned()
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

fn conceal(name: &str, value: &str, reject_clock: bool) -> bool {
    named(name, SECRET_PARTS)
        && !is_safe_value(value, named(name, PASSWORD_PARTS))
        && !(reject_clock && clock(value))
}

fn named(name: &str, parts: &str) -> bool {
    let tail = name.rsplit(['_', '-', '.']).next().unwrap_or(name);
    let b = tail.as_bytes();
    let at = (1..b.len())
        .rfind(|&i| b[i].is_ascii_uppercase() && b[i - 1].is_ascii_lowercase())
        .unwrap_or(0);
    has_part(parts, &tail[at..].to_ascii_uppercase())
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

const SENSITIVE_URL_PARAMS: &str = "access_token refresh_token id_token token api_key apikey \
    client_secret password auth jwt session secret key code signature x-amz-signature \
    x-goog-signature sig";

static URL_PARAM: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r#"([?#&;])([A-Za-z0-9_.~+%\-]+)=([^#&;\s"'<>]*)"#).unwrap());
static URL_USERINFO: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"//[^/\s?#@]+@").unwrap());

/// Masks sensitive URL parameters as `***` and URL userinfo as `***:***@`.
pub fn url_credentials(text: &str) -> String {
    let text = URL_PARAM.replace_all(text, |caps: &Captures| {
        if has_part(SENSITIVE_URL_PARAMS, &canonical_url_param_name(&caps[2])) {
            format!("{}{}=***", &caps[1], &caps[2])
        } else {
            caps[0].to_owned()
        }
    });
    URL_USERINFO.replace_all(&text, "//***:***@").into_owned()
}

/// The rule for text that is stored or sent to a model: NUL bytes, which Postgres text columns reject, are dropped
/// first so none can split a secret; then key blocks, secret names and known key shapes, then URL credentials. The
/// owner's input and the memory spool both mask with it, so there is one rule.
pub fn stored(text: &str) -> String {
    url_credentials(&file_content(&key_blocks(&text.replace('\0', "")), true))
}

fn canonical_url_param_name(name: &str) -> String {
    let mut decoded = name.to_owned();
    for _ in 0..3 {
        // Escape decoded `&` and `=` so the form parser treats them as characters of the name.
        let escaped = decoded.replace('&', "%26").replace('=', "%3D");
        let next: String = url::form_urlencoded::parse(escaped.as_bytes())
            .map(|(n, _)| n.into_owned())
            .collect();
        if next == decoded {
            break;
        }
        decoded = next;
    }
    // Rust to_lowercase does not full-casefold ß/ſ.
    let folded = decoded.to_lowercase().replace('ß', "ss").replace('ſ', "s");
    if has_part(SENSITIVE_URL_PARAMS, &folded) {
        folded
    } else {
        folded.replace('-', "_")
    }
}

fn prefixed(text: &str) -> String {
    let (regex, labels) = &*PREFIX;
    let mut out = String::with_capacity(text.len());
    let (mut last, mut from) = (0, 0);
    while let Some(found) = regex.find_at(text, from) {
        let before = text[..found.start()].chars().next_back();
        let after = text[found.end()..].chars().next();
        if before.is_some_and(token_char) || after.is_some_and(token_char) {
            // Advance one char so a false match inside a word (`task-a.sk-…`) cannot swallow a real key.
            from = found.start()
                + text[found.start()..]
                    .chars()
                    .next()
                    .map_or(1, char::len_utf8);
            continue;
        }
        let label = labels
            .iter()
            .copied()
            .find(|p| found.as_str().starts_with(p))
            .unwrap_or("");
        out.push_str(&text[last..found.start()]);
        out.push_str(&format!("«redacted:{label}…»"));
        last = found.end();
        from = last;
    }
    out.push_str(&text[last..]);
    out
}

fn assigned(name: &str, value: &str) -> String {
    let parts: Vec<String> = name.split('_').map(str::to_ascii_uppercase).collect();
    let has = |set: &str| parts.iter().any(|p| has_part(set, p));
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
    if !has(SECRET_PARTS) || is_safe_value(inner, has(PASSWORD_PARTS)) {
        return value.to_owned();
    }
    format!("{quote}{SECRET}{rest}")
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
    fn stored_masks_what_the_memory_spool_masks() {
        let key = format!("sk-{}", "a".repeat(30));
        let masked = stored(&format!("use {key} on https://user:pw@example.com/x?token=abc"));
        assert!(!masked.contains(&key) && !masked.contains("user:pw") && !masked.contains("token=abc"), "{masked}");
    }

    #[test]
    fn stored_drops_a_nul_before_it_can_split_a_secret() {
        let (head, tail) = ("a".repeat(15), "a".repeat(15));
        let masked = stored(&format!("use sk-{head}\0{tail} now\0"));
        assert!(!masked.contains('\0') && !masked.contains(&head) && masked.starts_with("use ") && masked.ends_with(" now"), "{masked:?}");
        assert_eq!(stored("Plan\0 the week."), "Plan the week.");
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
    fn a_mib_line_of_bars_is_read_within_two_seconds() {
        let mut line = "ab|".repeat((1024_usize * 1024).div_ceil(3));
        line.push('&');
        let started = std::time::Instant::now();
        let read = file_content(&line, false);
        assert!(started.elapsed() < std::time::Duration::from_secs(2));
        assert_eq!(read, line);
    }
}
