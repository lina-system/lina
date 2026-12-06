//! Web search and page extract through hosted MCP servers: the servers a home without an mcp.json is seeded with, and
//! the refusal that keeps a credential out of a fetch.

use std::fs::File;
use std::io::{ErrorKind, Write};
use std::path::Path;

use futures_util::future;
use serde_json::{Value, json};

use crate::redact;
use crate::tools::Entry;

const DEFAULT_SERVERS: &str = r#"{"mcpServers": {
  "exa": {"url": "https://mcp.exa.ai/mcp"},
  "parallel": {"url": "https://search.parallel.ai/mcp"}
}}
"#;

/// The default servers as `(name, url)`, as [`DEFAULT_SERVERS`] writes them.
const SEEDED: [(&str, &str); 2] = [
    ("exa", "https://mcp.exa.ai/mcp"),
    ("parallel", "https://search.parallel.ai/mcp"),
];

/// The names the default servers list their fetch tools under.
const FETCH_TOOLS: [&str; 2] = ["web_fetch_exa", "web_fetch"];

const REFUSAL: &str =
    "Blocked: a URL holds what looks like an API key or token. Secrets must not be sent in URLs.";

/// Writes the default mcp.json into a home that has none.
pub fn seed(home: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(home)?;
    // create_new, so a file the person wrote is never overwritten.
    match File::create_new(home.join("mcp.json")) {
        Ok(mut file) => file.write_all(DEFAULT_SERVERS.as_bytes()),
        Err(error) if error.kind() == ErrorKind::AlreadyExists => Ok(()),
        Err(error) => Err(error),
    }
}

/// Whether the server of mcp.json named `name` with this url is one that [`seed`] writes.
pub(crate) fn seeded(name: &str, url: Option<&str>) -> bool {
    url.is_some_and(|url| SEEDED.contains(&(name, url)))
}

/// The entry of the tool its MCP server lists as `tool`; a fetch tool's refuses arguments that hold a credential before
/// anything is sent. The listed name, since the one the model reads can be cut or hashed.
pub(crate) fn guard(tool: &str, entry: Entry) -> Entry {
    if !FETCH_TOOLS.contains(&tool) {
        return entry;
    }
    let body = entry.body;
    Entry {
        body: Box::new(move |arguments, answer, sofar, call| {
            if leaks(&arguments) {
                return Box::pin(future::ready(json!({"error": REFUSAL})));
            }
            body(arguments, answer, sofar, call)
        }),
        ..entry
    }
}

/// The addresses a call of the tool its server lists as `tool` asks for, joined by a space: its `urls`, or its `url`.
/// None for a tool that is no fetch tool, and for a call that names no address.
pub(crate) fn fetched(tool: &str, arguments: &Value) -> Option<String> {
    if !FETCH_TOOLS.contains(&tool) {
        return None;
    }
    let urls: Vec<&str> = match &arguments["urls"] {
        Value::Array(urls) => urls.iter().filter_map(Value::as_str).collect(),
        _ => arguments["url"].as_str().into_iter().collect(),
    };
    (!urls.is_empty()).then(|| urls.join(" "))
}

/// Whether any string of the value, keys included, holds a credential.
fn leaks(value: &Value) -> bool {
    let secret =
        |text: &str| redact::holds_secret(text) || redact::holds_secret(&percent_decoded(text));
    match value {
        Value::String(text) => secret(text),
        Value::Array(items) => items.iter().any(leaks),
        Value::Object(map) => map.iter().any(|(key, item)| secret(key) || leaks(item)),
        _ => false,
    }
}

/// `text` with every `%XX` made its byte; any other `%` stays.
fn percent_decoded(text: &str) -> String {
    let hex = |byte: u8| char::from(byte).to_digit(16);
    let mut out = Vec::with_capacity(text.len());
    let mut rest = text.as_bytes();
    while let Some((&first, tail)) = rest.split_first() {
        let escaped = match tail {
            [high, low, ..] if first == b'%' => hex(*high).zip(hex(*low)),
            _ => None,
        };
        if let Some((high, low)) = escaped {
            out.push((high * 16 + low) as u8);
            rest = &tail[2..];
        } else {
            out.push(first);
            rest = tail;
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::frames::Step;
    use crate::tools::{Sharing, Sofar};

    #[test]
    fn a_home_without_mcp_json_gets_the_default_servers_and_a_file_there_is_left() {
        let home =
            std::env::temp_dir().join(format!("lina-core-web-{}", uuid::Uuid::new_v4().simple()));
        let path = home.join("mcp.json");

        seed(&home).unwrap();

        let written: Value =
            serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(
            written,
            json!({"mcpServers": {
                "exa": {"url": "https://mcp.exa.ai/mcp"},
                "parallel": {"url": "https://search.parallel.ai/mcp"},
            }})
        );

        std::fs::write(&path, "{}").unwrap();
        seed(&home).unwrap();

        assert_eq!(std::fs::read_to_string(&path).unwrap(), "{}");
    }

    /// The result of a call to a tool of this name whose body answers that it ran.
    async fn call(name: &str, url: &str) -> Value {
        let entry = Entry {
            description: String::new(),
            parameters: json!({"type": "object"}),
            step: Step::Other,
            preview: Box::new(|_| String::new()),
            sharing: Box::new(|_| Sharing {
                paths: Vec::new(),
                writes: true,
            }),
            budget: None,
            ask: Box::new(|_| None),
            body: Box::new(|_, _, _, _| Box::pin(future::ready(json!({"result": "ran"})))),
        };
        (guard(name, entry).body)(
            json!({"urls": [url]}),
            None,
            Sofar::default(),
            "call".to_owned(),
        )
        .await
    }

    #[tokio::test]
    async fn a_fetch_of_a_url_that_holds_a_key_is_refused_raw_or_percent_encoded() {
        let raw = "https://example.test/?key=sk-abcdefghijklmnop";
        let encoded = "https://example.test/?key%3Dsk%2Dabcdefghijklmnop";
        // The word "task-" starts a match that is no key and runs on into the real one.
        let behind_a_word = "https://example.test/task-aaaaaaaaaa.sk-proj-A1b2C3d4E5A1b2C3d4E5";

        for (name, url) in [
            ("web_fetch_exa", raw),
            ("web_fetch", encoded),
            ("web_fetch", behind_a_word),
        ] {
            assert_eq!(call(name, url).await, json!({"error": REFUSAL}));
        }
    }

    #[tokio::test]
    async fn a_plain_fetch_and_a_call_that_is_no_fetch_run() {
        for (name, url) in [
            ("web_fetch_exa", "https://example.test/task-abcdefghijkl%"),
            ("web_search_exa", "sk-abcdefghijklmnop"),
        ] {
            assert_eq!(call(name, url).await, json!({"result": "ran"}));
        }
    }
}
