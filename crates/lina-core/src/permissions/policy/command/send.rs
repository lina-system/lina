//! Whether one `curl` or `wget` call sends content of this machine (lina#574): its arguments read as the shell splits
//! them, so text inside a quoted value is never read as an option.

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Program {
    Curl,
    Wget,
}

/// One shell word up to the end of its command.
#[derive(Clone, Default)]
struct Word {
    raw: String,
    /// With its quotes and escapes taken out.
    plain: String,
    /// A `$` or a backtick outside single quotes: the shell puts something in it.
    expands: bool,
}

/// Curl's short options that take a value; the rest of a cluster after one is that value.
const CURL_SHORT_VALUES: &str = "AbcCdDeEFHKmoPQrtTuUwxXyYz";

#[rustfmt::skip]
const LONG_VALUES: &[&str] = &[
    "upload-file", "config", "data", "data-binary", "data-ascii", "data-raw", "data-urlencode", "json", "form",
    "form-string", "header", "variable", "url-query", "output", "request", "user", "user-agent", "referer", "cookie",
    "cookie-jar", "url", "proxy", "write-out", "max-time", "connect-timeout", "retry", "cert", "key", "cacert", "range",
    "resolve", "post-file", "body-file", "post-data", "body-data", "method", "output-document", "password", "timeout",
];

/// Whether the call whose arguments start `args` (after the program's name) sends a file or what the shell puts in
/// its data. Data written in the command, `--data-raw` and `--form-string` literals, and options of no request body
/// do not count.
pub(super) fn sends(program: Program, args: &str) -> bool {
    let words = words(args);
    let mut at = 0;
    while let Some(word) = words.get(at) {
        at += 1;
        let raw = word.raw.as_str();
        if !raw.starts_with('-') || raw.len() < 2 || raw == "--" {
            continue;
        }
        let mut next = || {
            let value = words.get(at).cloned().unwrap_or_default();
            at += 1;
            value
        };
        if let Some(long) = raw.strip_prefix("--") {
            let (name, value) = match long.split_once('=') {
                Some((name, value)) => (name, first(value)),
                None if LONG_VALUES.contains(&long) => (long, next()),
                None => (long, Word::default()),
            };
            if asks(program, name, &value) {
                return true;
            }
        } else if program == Program::Curl {
            let letters = &raw[1..];
            if let Some((i, c)) = letters
                .char_indices()
                .find(|(_, c)| CURL_SHORT_VALUES.contains(*c))
            {
                let rest = &letters[i + c.len_utf8()..];
                let value = if rest.is_empty() { next() } else { first(rest) };
                let name = match c {
                    'T' => "upload-file",
                    'K' => "config",
                    'd' => "data",
                    'F' => "form",
                    'H' => "header",
                    _ => continue,
                };
                if asks(program, name, &value) {
                    return true;
                }
            }
        }
    }
    false
}

fn asks(program: Program, name: &str, value: &Word) -> bool {
    let plain = value.plain.as_str();
    // `@` before any `=`: `name@file` or `@file`.
    let file_named = || {
        plain
            .find('@')
            .is_some_and(|a| plain.find('=').is_none_or(|e| a < e))
    };
    match (program, name) {
        (Program::Curl, "upload-file" | "config") | (Program::Wget, "post-file" | "body-file") => {
            true
        }
        (Program::Curl, "data" | "data-binary" | "data-ascii" | "json") => {
            plain.starts_with('@') || value.expands
        }
        (Program::Curl, "data-raw" | "form-string")
        | (Program::Wget, "post-data" | "body-data") => value.expands,
        (Program::Curl, "data-urlencode" | "url-query") => file_named() || value.expands,
        (Program::Curl, "form") => {
            let content = plain.split_once('=').map_or(plain, |(_, c)| c);
            plain.starts_with('@') || content.starts_with(['@', '<']) || value.expands
        }
        (Program::Curl, "header") => plain.starts_with('@'),
        (Program::Curl, "variable") => plain.starts_with('%') || file_named(),
        _ => false,
    }
}

fn first(text: &str) -> Word {
    words(text).into_iter().next().unwrap_or_default()
}

/// The shell words of `text` up to the end of its command (`;`, `|`, `&`, a newline or `)` outside quotes, or a
/// comment). A redirect splits words as a blank does.
fn words(text: &str) -> Vec<Word> {
    let mut out = Vec::new();
    let mut word: Option<Word> = None;
    let mut quote: Option<char> = None;
    let mut chars = text.chars();
    while let Some(c) = chars.next() {
        if quote.is_none() {
            if matches!(c, ';' | '|' | '&' | '\n' | ')') {
                break;
            }
            if c.is_whitespace() || matches!(c, '<' | '>') {
                out.extend(word.take());
                continue;
            }
            // A `#` that starts a word starts a comment.
            if c == '#' && word.is_none() {
                break;
            }
        }
        let w = word.get_or_insert_with(Word::default);
        w.raw.push(c);
        match (quote, c) {
            (Some('\''), '\'') | (Some('"'), '"') => quote = None,
            (Some('\''), _) => w.plain.push(c),
            (None, '\'' | '"') => quote = Some(c),
            (_, '\\') => {
                if let Some(n) = chars.next() {
                    w.raw.push(n);
                    w.plain.push(n);
                }
            }
            (_, '$' | '`') => {
                w.expands = true;
                w.plain.push(c);
            }
            _ => w.plain.push(c),
        }
    }
    out.extend(word);
    out
}
