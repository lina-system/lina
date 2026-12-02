//! References in a message from the app (lina#1072): `@file:<path>` attaches a file of the agent's working folder and
//! `@url:<address>` the body of one GET. The talk route expands them once, before the message is stored, so every later
//! request carries the same bytes and nothing is read again.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::LazyLock;
use std::time::Duration;

use regex::Regex;
use reqwest::Client;
use url::Url;

use crate::redact;
use crate::tools::file_policy;

/// The syntax of agent/context_references.py without line ranges: a quoted value holds no newline.
static REFERENCE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r#"@(file|url):(`[^`\n]+`|"[^"\n]+"|'[^'\n]+'|\S+)"#).unwrap());

/// Sentence punctuation after a reference is not part of it.
const TRAILING: &[char] = &[',', '.', ';', '!', '?'];

/// The references of one message that are expanded; each further one is named as not expanded.
const MOST: usize = 16;

/// How many bytes count as one token.
const TOKEN_BYTES: usize = 4;

/// The longest one fetch of a URL may take, its body included.
const FETCH_TIMEOUT: Duration = Duration::from_secs(20);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    File,
    Url,
}

#[derive(Debug, PartialEq, Eq)]
pub struct Reference {
    /// As typed, `@file:notes.txt`, without the punctuation after it.
    pub raw: String,
    pub kind: Kind,
    /// The path or the address, its quotes stripped.
    pub target: String,
}

/// What the references of a message expand against.
pub struct Scope<'a> {
    /// The LINA home, whose credential stores a reference never reads.
    pub home: &'a Path,
    /// The only folder a file reference may read in; an agent with none reads no file.
    pub workdir: Option<PathBuf>,
    /// The model's context window in tokens. The expanded references together may hold half of it.
    pub window: usize,
}

/// The expanded references hold more than `limit` tokens, half of the context window.
pub struct TooLarge {
    pub limit: usize,
}

/// Why a reference was not expanded.
enum Missed {
    /// The line the message gets for it.
    Refused(String),
    /// Its text alone is over the limit, so the whole message is.
    TooLarge,
}

impl From<String> for Missed {
    fn from(reason: String) -> Self {
        Missed::Refused(reason)
    }
}

fn refused(reason: impl Into<String>) -> Missed {
    Missed::Refused(reason.into())
}

/// The references of `words`, in order. An `@` right after a word character or `/` starts none, as in an address.
pub fn parse(words: &str) -> Vec<Reference> {
    let mut references = Vec::new();
    let mut at = 0;
    while let Some(found) = REFERENCE.captures_at(words, at) {
        let whole = found.get(0).unwrap();
        let before = words[..whole.start()].chars().next_back();
        if before.is_some_and(|c| c.is_alphanumeric() || c == '_' || c == '/') {
            // Past the `@` only: a reference may start inside the value this match took.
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
        references.push(Reference {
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
    references
}

/// The value without the punctuation after it, and without a closing bracket its value does not open, so
/// `(see @file:notes.txt)` keeps the `)` out.
fn trimmed(value: &str) -> &str {
    let mut value = value.trim_end_matches(TRAILING);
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

/// The words with the text of their references attached, at most MOST of them, in order. A reference that is
/// refused or cannot be read gets a line that says why and nothing of its target.
pub async fn expand(words: &str, scope: &Scope<'_>) -> Result<String, TooLarge> {
    let references = parse(words);
    if references.is_empty() {
        return Ok(words.to_owned());
    }
    let limit = scope.window / 2;
    let most = limit * TOKEN_BYTES;
    let mut missed = Vec::new();
    let mut attached = Vec::new();
    let mut held = 0;
    for (index, reference) in references.iter().enumerate() {
        let read = if index >= MOST {
            Err(refused(format!(
                "a message expands at most {MOST} references"
            )))
        } else {
            match reference.kind {
                Kind::File => file(&reference.target, scope, most),
                Kind::Url => url(&reference.target, most).await,
            }
        };
        match read {
            Ok(text) => {
                held += text.len();
                if held > most {
                    return Err(TooLarge { limit });
                }
                attached.push((&reference.raw, text));
            }
            Err(Missed::Refused(reason)) => missed.push((&reference.raw, reason)),
            Err(Missed::TooLarge) => return Err(TooLarge { limit }),
        }
    }
    let mut message = words.to_owned();
    if !missed.is_empty() {
        message.push_str("\n\n--- References not expanded ---");
        for (raw, reason) in missed {
            message.push_str(&format!("\n- {raw}: {reason}"));
        }
    }
    if !attached.is_empty() {
        message.push_str("\n\n--- Attached Context ---\n\n");
        let blocks: Vec<String> = attached
            .iter()
            .map(|(raw, text)| format!("{raw}\n```\n{text}\n```"))
            .collect();
        message.push_str(&blocks.join("\n\n"));
    }
    Ok(message)
}

/// The text of a file inside the working folder that read_file's rules let the model read, redacted as its pages are.
fn file(target: &str, scope: &Scope<'_>, most: usize) -> Result<String, Missed> {
    let Some(workdir) = &scope.workdir else {
        return Err(refused(
            "this agent has no working folder, so it reads no file",
        ));
    };
    let grant = file_policy::authorize(target, Some(workdir), scope.home)
        .map_err(|refusal| refusal["error"].as_str().unwrap_or_default().to_owned())?;
    let folder = fs::canonicalize(workdir)
        .map_err(|error| format!("the working folder cannot be resolved: {error}"))?;
    if !grant.resolved.starts_with(&folder) {
        return Err(refused("the file is outside the agent's working folder"));
    }
    if grant.identity.size > most as u64 {
        return Err(Missed::TooLarge);
    }
    let bytes = fs::read(&grant.resolved).map_err(|error| format!("cannot be read: {error}"))?;
    let text = String::from_utf8(bytes).map_err(|_| refused("the file is not text"))?;
    Ok(redact::file_content(
        &text,
        file_policy::is_secret_file(&grant.resolved),
    ))
}

/// The body of one GET of an http or https address, as fetched. A failure names its status or cause, never the body.
async fn url(target: &str, most: usize) -> Result<String, Missed> {
    let address = Url::parse(target).map_err(|error| format!("not an address: {error}"))?;
    if !matches!(address.scheme(), "http" | "https") {
        return Err(refused("only http and https addresses are fetched"));
    }
    let show = |error: reqwest::Error| format!("the fetch failed: {}", error.without_url());
    let client = Client::builder()
        .timeout(FETCH_TIMEOUT)
        .build()
        .map_err(show)?;
    let mut response = client.get(address).send().await.map_err(show)?;
    let status = response.status();
    if !status.is_success() {
        return Err(format!("the server answered {status}").into());
    }
    let mut body = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(show)? {
        body.extend_from_slice(&chunk);
        if body.len() > most {
            return Err(Missed::TooLarge);
        }
    }
    String::from_utf8(body).map_err(|_| refused("the body is not text"))
}
