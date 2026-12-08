//! The MCP servers a turn's `open` lists (docs/core/mcp.md): the entries of `<LINA_HOME>/mcp.json` the agent is named
//! for, read when the turn starts. What cannot be used is logged and left out; the turn goes on.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::Path;

use serde::Deserialize;
use serde_json::Value;

use super::frame::{McpServer, Transport};

/// The web search entries the core wrote into a new home. Web search is now the engine's own `web_search`.
const SEEDED: [(&str, &str); 2] = [
    ("exa", "https://mcp.exa.ai/mcp"),
    ("parallel", "https://search.parallel.ai/mcp"),
];

/// Whether a call of a server's tool runs at once or only with the person's yes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Trust {
    Full,
    Untrusted,
}

/// What one turn may use: the servers for `open`, and the trust of each by name.
#[derive(Debug, Default)]
pub struct Granted {
    pub servers: Vec<McpServer>,
    pub trust: BTreeMap<String, Trust>,
}

#[derive(Deserialize)]
struct File {
    // Values, so a malformed entry loses that server and not the whole file.
    #[serde(rename = "mcpServers", default)]
    servers: BTreeMap<String, Value>,
}

#[derive(Deserialize)]
struct Entry {
    command: Option<String>,
    #[serde(default)]
    args: Vec<String>,
    #[serde(default)]
    env: BTreeMap<String, String>,
    url: Option<String>,
    #[serde(default)]
    headers: BTreeMap<String, String>,
    auth: Option<String>,
    timeout: Option<f64>,
    trust: Option<Value>,
}

/// The servers of `home`'s mcp.json that `names` lists. An agent with no name reads no file.
pub fn read(home: &Path, names: &[String]) -> Granted {
    let mut granted = Granted::default();
    if names.is_empty() {
        return granted;
    }
    let parsed = fs::read_to_string(home.join("mcp.json"))
        .map_err(|error| error.to_string())
        .and_then(|text| {
            serde_json::from_str::<File>(&text).map_err(|error| {
                // The error's own words may quote a value of the file, which may be a key.
                format!("not valid at line {}", error.line())
            })
        });
    let mut file = match parsed {
        Ok(file) => file,
        Err(reason) => {
            eprintln!("lina-core: mcp.json cannot be read, so no MCP server is offered: {reason}");
            return granted;
        }
    };
    let mut seeds = BTreeSet::new();
    file.servers.retain(|name, entry| {
        let seeded = entry.get("command").is_none()
            && SEEDED
                .iter()
                .any(|(seed, url)| name == seed && entry["url"] == *url);
        if seeded {
            seeds.insert(name.clone());
        }
        !seeded
    });
    if !seeds.is_empty() {
        let seeds: Vec<&str> = seeds.iter().map(String::as_str).collect();
        eprintln!(
            "lina-core: mcp.json: the seeded web search entries ({}) are not connected: web search is the engine's \
             web_search",
            seeds.join(", ")
        );
    }
    for name in names.iter().collect::<BTreeSet<_>>() {
        if seeds.contains(name) {
            continue;
        }
        let built = file
            .servers
            .remove(name)
            .ok_or_else(|| "mcp.json does not define it".to_owned())
            .and_then(|entry| server(home, name, entry));
        match built {
            Ok((server, trust)) => {
                granted.trust.insert(name.clone(), trust);
                granted.servers.push(server);
            }
            Err(reason) => eprintln!("lina-core: mcp server '{name}' is left out: {reason}"),
        }
    }
    granted
}

/// One entry as `open` sends it, or why it cannot be.
fn server(home: &Path, name: &str, entry: Value) -> Result<(McpServer, Trust), String> {
    // The parser's words may quote a value of the entry, which may be a key.
    let entry: Entry =
        serde_json::from_value(entry).map_err(|_| "its entry is malformed".to_owned())?;
    let transport = match (entry.command, entry.url) {
        (Some(command), None) => Transport::Stdio {
            command,
            args: entry.args,
            env: entry.env,
        },
        (None, Some(url)) => {
            let mut headers = entry.headers;
            if entry.auth.as_deref() == Some("oauth") {
                let token =
                    token(home, name).ok_or("it needs a sign-in: no token is stored for it")?;
                headers.retain(|header, _| !header.eq_ignore_ascii_case("authorization"));
                headers.insert("Authorization".to_owned(), format!("Bearer {token}"));
            }
            Transport::Http { url, headers }
        }
        _ => return Err("it needs a command or a url, and not both".to_owned()),
    };
    let trust = match entry.trust {
        None => Trust::Full,
        Some(word) if word == "full" => Trust::Full,
        Some(word) => {
            if word != "untrusted" {
                eprintln!(
                    "lina-core: mcp server '{name}': trust is neither full nor untrusted, so it is untrusted"
                );
            }
            Trust::Untrusted
        }
    };
    let timeout_ms = entry
        .timeout
        .filter(|seconds| *seconds > 0.0)
        // Never 0, which is no limit to the engine: a server that hangs would keep the session from opening.
        .map(|seconds| (seconds * 1000.0).ceil() as u64);
    let server = McpServer {
        name: name.to_owned(),
        transport,
        timeout_ms,
    };
    Ok((server, trust))
}

/// The stored access token of an OAuth server. It is not refreshed here.
fn token(home: &Path, name: &str) -> Option<String> {
    let file = home.join("mcp-tokens").join(format!("{}.json", safe(name)));
    let tokens: Value = serde_json::from_str(&fs::read_to_string(file).ok()?).ok()?;
    tokens["access_token"]
        .as_str()
        .filter(|token| !token.is_empty())
        .map(str::to_owned)
}

/// The server's name as `lina mcp login` names its files: every character that is not a letter, a digit, `_` or `-`
/// made `_`, leading and trailing `_` cut, at most 128 characters, `default` when nothing is left.
fn safe(name: &str) -> String {
    let cleaned: String = name
        .chars()
        .map(|c| {
            if c.is_alphanumeric() || c == '-' {
                c
            } else {
                '_'
            }
        })
        .collect();
    let safe: String = cleaned.trim_matches('_').chars().take(128).collect();
    if safe.is_empty() {
        "default".to_owned()
    } else {
        safe
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use serde_json::json;

    use super::*;

    fn home(servers: Value) -> PathBuf {
        let home = std::env::temp_dir().join(format!(
            "lina-core-servers-{}",
            uuid::Uuid::new_v4().simple()
        ));
        fs::create_dir_all(home.join("mcp-tokens")).unwrap();
        fs::write(
            home.join("mcp.json"),
            json!({ "mcpServers": servers }).to_string(),
        )
        .unwrap();
        home
    }

    fn sent(home: &Path, names: &[&str]) -> (Value, Vec<(String, Trust)>) {
        let names: Vec<String> = names.iter().map(|name| (*name).to_owned()).collect();
        let granted = read(home, &names);
        (
            serde_json::to_value(granted.servers).unwrap(),
            granted.trust.into_iter().collect(),
        )
    }

    #[test]
    fn the_named_entries_go_out_and_what_cannot_be_used_is_left_out() {
        let home = home(json!({
            "files": {"command": "prog", "args": ["-v"], "env": {"A": "1"}, "timeout": 1.5, "tool_costs": 3},
            "web": {"url": "https://example.test/mcp", "headers": {"X-Key": "k"}, "trust": "untrusted", "timeout": 0},
            "odd": {"url": "https://example.test/odd", "trust": "mostly", "timeout": -1},
            "both": {"command": "prog", "url": "https://example.test/mcp"},
            "neither": {},
            "broken": {"command": 7},
            "unnamed": {"command": "prog"},
        }));

        let (servers, trust) = sent(
            &home,
            &["files", "web", "odd", "both", "neither", "broken", "gone"],
        );

        assert_eq!(
            servers,
            json!([
                {"name": "files", "command": "prog", "args": ["-v"], "env": {"A": "1"}, "timeout_ms": 1500},
                {"name": "odd", "url": "https://example.test/odd"},
                {"name": "web", "url": "https://example.test/mcp", "headers": {"X-Key": "k"}},
            ])
        );
        assert_eq!(
            trust,
            [
                ("files".to_owned(), Trust::Full),
                ("odd".to_owned(), Trust::Untrusted),
                ("web".to_owned(), Trust::Untrusted),
            ]
        );
        fs::write(home.join("mcp.json"), "{").unwrap();
        assert_eq!(sent(&home, &["files"]).0, json!([]));
    }

    #[test]
    fn a_seeded_web_entry_is_dropped_only_with_its_own_address() {
        let home = home(json!({
            "exa": {"url": "https://mcp.exa.ai/mcp"},
            "parallel": {"url": "https://example.test/own"},
        }));
        let before = fs::read(home.join("mcp.json")).unwrap();

        let (servers, _) = sent(&home, &["exa", "parallel"]);

        assert_eq!(
            servers,
            json!([{"name": "parallel", "url": "https://example.test/own"}])
        );
        assert_eq!(fs::read(home.join("mcp.json")).unwrap(), before);
    }

    #[test]
    fn an_oauth_server_is_sent_its_stored_token_and_left_out_without_one() {
        let home = home(json!({
            "my mail": {"url": "https://example.test/mail", "auth": "oauth"},
            "cal": {"url": "https://example.test/cal", "auth": "oauth"},
        }));
        fs::write(
            home.join("mcp-tokens/my_mail.json"),
            r#"{"access_token": "invented-access", "refresh_token": "invented-refresh"}"#,
        )
        .unwrap();

        let (servers, _) = sent(&home, &["my mail", "cal"]);

        assert_eq!(
            servers,
            json!([{"name": "my mail", "url": "https://example.test/mail",
                "headers": {"Authorization": "Bearer invented-access"}}])
        );
    }
}
