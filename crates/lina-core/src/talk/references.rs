//! Context references in app messages (lina#1072): `@file:<path>` and `@url:<address>`.
//! Expanded once before storage so later model requests carry the same bytes.

use std::fmt::Write;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::LazyLock;
use std::time::Duration;

use regex::Regex;
use reqwest::Client;
use serde::{Deserialize, Serialize};
use url::Url;

use crate::permissions::policy::read;
use crate::permissions::redact;

/// `@file:` and `@url:` references without line ranges; quoted values hold no newline.
static REFERENCE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r#"@(file|url):(`[^`\n]+`|"[^"\n]+"|'[^'\n]+'|\S+)"#).unwrap());
const TRAILING: &[char] = &[',', '.', ';', '!', '?'];
const MOST: usize = 16;
const TOKEN_BYTES: usize = 4;
const FETCH_TIMEOUT: Duration = Duration::from_secs(20);

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    File,
    Url,
}

#[derive(Debug, PartialEq, Eq)]
pub struct Reference {
    pub raw: String,
    pub kind: Kind,
    pub target: String,
}

pub struct Scope<'a> {
    pub home: &'a Path,
    pub workdir: Option<PathBuf>,
    pub window: usize,
}

pub struct TooLarge {
    pub limit: usize,
}

enum Missed {
    Refused(String),
    TooLarge,
}

/// Extracts `@file:` and `@url:` references in order, ignoring `@` after word chars or `/`.
pub fn parse(words: &str) -> Vec<Reference> {
    let (mut refs, mut at) = (Vec::new(), 0);
    while let Some(found) = REFERENCE.captures_at(words, at) {
        let whole = found.get(0).unwrap();
        let before = words[..whole.start()].chars().next_back();
        if before.is_some_and(|c| c.is_alphanumeric() || c == '_' || c == '/') {
            // Advance past `@` only so a reference starting inside the skipped value still matches.
            at = whole.start() + 1;
            continue;
        }
        let value = found.get(2).unwrap();
        let typed = trimmed(value.as_str());
        let quoted =
            typed.len() >= 2 && typed.starts_with(['`', '"', '\'']) && typed.ends_with(&typed[..1]);
        let target = if quoted {
            &typed[1..typed.len() - 1]
        } else {
            typed
        };
        refs.push(Reference {
            raw: words[whole.start()..value.start() + typed.len()].to_owned(),
            kind: if &found[1] == "file" {
                Kind::File
            } else {
                Kind::Url
            },
            target: target.to_owned(),
        });
        at = whole.end();
    }
    refs
}

/// Strips trailing punctuation and unmatched closing brackets so `(see @file:notes.txt)` drops `)`.
fn trimmed(mut value: &str) -> &str {
    value = value.trim_end_matches(TRAILING);
    while let Some(closer) = value.chars().next_back() {
        let opener = match closer {
            ')' => '(',
            ']' => '[',
            '}' => '{',
            _ => break,
        };
        if value.matches(closer).count() <= value.matches(opener).count() {
            break;
        }
        value = &value[..value.len() - 1];
    }
    value
}

/// A name or target a client sent, as the one line of the model's words it is written into. A control character,
/// a line break included, becomes a space and a backtick becomes `'`, so a value cannot open or close a code fence
/// or start a section of its own.
pub fn plain(value: &str) -> String {
    value
        .chars()
        .map(|c| match c {
            '`' => '\'',
            // U+2028 and U+2029 end a line and are no control characters.
            c if c.is_control() || matches!(c, '\u{2028}' | '\u{2029}') => ' ',
            c => c,
        })
        .collect()
}

impl Reference {
    /// A reference a client sent as a part, labelled as it would be typed.
    pub fn sent(kind: Kind, target: &str) -> Self {
        let name = match kind {
            Kind::File => "file",
            Kind::Url => "url",
        };
        let plain = !target.is_empty()
            && !target.contains(|c: char| c.is_whitespace() || "`\"'".contains(c));
        let raw = if plain {
            format!("@{name}:{target}")
        } else {
            format!("@{name}:`{target}`")
        };
        Self {
            raw,
            kind,
            target: target.to_owned(),
        }
    }
}

/// `words`, then the references that were not expanded, then what is attached: each reference's content and each text
/// file's `(name, text)`, in that order.
pub async fn expand(
    words: &str,
    refs: &[Reference],
    files: &[(&str, &str)],
    scope: &Scope<'_>,
) -> Result<String, TooLarge> {
    let limit = scope.window / 2;
    let most = limit * TOKEN_BYTES;
    let (mut missed, mut attached, mut held) = (Vec::new(), Vec::new(), 0);
    for (name, text) in files {
        held += text.len();
        if held > most {
            return Err(TooLarge { limit });
        }
        attached.push((*name, (*text).to_owned()));
    }
    for (i, r) in refs.iter().enumerate() {
        let read = if i >= MOST {
            refused(format!("a message expands at most {MOST} references"))
        } else {
            match r.kind {
                Kind::File => file(&r.target, scope, most),
                Kind::Url => url(&r.target, most).await,
            }
        };
        match read {
            Ok(text) => {
                held += text.len();
                if held > most {
                    return Err(TooLarge { limit });
                }
                attached.push((&r.raw, text));
            }
            Err(Missed::Refused(reason)) => missed.push((&r.raw, reason)),
            Err(Missed::TooLarge) => return Err(TooLarge { limit }),
        }
    }
    let mut msg = words.to_owned();
    if !missed.is_empty() {
        msg.push_str("\n\n--- References not expanded ---");
        for (raw, reason) in missed {
            let _ = write!(msg, "\n- {raw}: {reason}");
        }
    }
    if !attached.is_empty() {
        msg.push_str("\n\n--- Attached Context ---");
        for (raw, text) in attached {
            let fence = fence(&text);
            let _ = write!(msg, "\n\n{raw}\n{fence}\n{text}\n{fence}");
        }
    }
    Ok(msg)
}

/// The fence of one attachment: one backtick more than the longest run in its text, and at least three, so the
/// text ends where its closing fence does.
fn fence(text: &str) -> String {
    let longest = text.split(|c| c != '`').map(str::len).max().unwrap_or(0);
    "`".repeat((longest + 1).max(3))
}

fn refused<T>(msg: impl Into<String>) -> Result<T, Missed> {
    Err(Missed::Refused(msg.into()))
}

fn file(target: &str, scope: &Scope<'_>, most: usize) -> Result<String, Missed> {
    let workdir = scope.workdir.as_ref().ok_or_else(|| {
        Missed::Refused("this agent has no working folder, so it reads no file".into())
    })?;
    let grant = read::authorize(target, Some(workdir), scope.home)
        .map_err(|r| Missed::Refused(r["error"].as_str().unwrap_or_default().to_owned()))?;
    let folder = fs::canonicalize(workdir)
        .map_err(|e| Missed::Refused(format!("the working folder cannot be resolved: {e}")))?;
    if !grant.resolved.starts_with(&folder) {
        return refused("the file is outside the agent's working folder");
    }
    if grant.identity.size > most as u64 {
        return Err(Missed::TooLarge);
    }
    let bytes =
        fs::read(&grant.resolved).map_err(|e| Missed::Refused(format!("cannot be read: {e}")))?;
    let text =
        String::from_utf8(bytes).map_err(|_| Missed::Refused("the file is not text".to_owned()))?;
    Ok(redact::file_content(
        &text,
        read::is_secret_file(&grant.resolved),
    ))
}

async fn url(target: &str, most: usize) -> Result<String, Missed> {
    let address =
        Url::parse(target).map_err(|e| Missed::Refused(format!("not an address: {e}")))?;
    if !matches!(address.scheme(), "http" | "https") {
        return refused("only http and https addresses are fetched");
    }
    let show =
        |e: reqwest::Error| Missed::Refused(format!("the fetch failed: {}", e.without_url()));
    let client = Client::builder()
        .timeout(FETCH_TIMEOUT)
        .build()
        .map_err(show)?;
    let mut resp = client.get(address).send().await.map_err(show)?;
    let status = resp.status();
    if !status.is_success() {
        return refused(format!("the server answered {status}"));
    }
    let mut body = Vec::new();
    while let Some(chunk) = resp.chunk().await.map_err(show)? {
        body.extend_from_slice(&chunk);
        if body.len() > most {
            return Err(Missed::TooLarge);
        }
    }
    String::from_utf8(body).map_err(|_| Missed::Refused("the body is not text".to_owned()))
}
