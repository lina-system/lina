//! The MCP servers a turn's `open` lists (docs/core/mcp.md): `<LINA_HOME>/mcp.json` entries named for the agent.
//! Entries that cannot be used are logged and omitted; the turn continues.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::Path;

use serde::Deserialize;
use serde_json::Value;

use super::frame::{McpServer, ToolLoadMode, Transport};
use crate::permissions::mcp_oauth::{
    GrantKey, McpOAuthRuntime, checks, proxy::SignIn, store::switched_off,
};

/// Legacy seeded web search entries; web search is now the engine's own `web_search`.
const SEEDED: [(&str, &str); 2] = [
    ("exa", "https://mcp.exa.ai/mcp"),
    ("parallel", "https://search.parallel.ai/mcp"),
];

/// Whether this entry of `mcp.json` is a seeded one, which no turn connects to.
pub(crate) fn seeded(name: &str, entry: &Value) -> bool {
    entry.get("command").is_none()
        && SEEDED
            .iter()
            .any(|(seed, url)| name == *seed && entry["url"] == *url)
}

#[derive(Clone, Default)]
pub struct Access {
    /// Env, header, and stored OAuth values masked in cards, longest first.
    pub secrets: Vec<String>,
    pub session: Option<std::sync::Arc<crate::permissions::mcp_oauth::SecretMasker>>,
    /// The [`checks::fingerprint`] of the entry it was opened with.
    pub(crate) entry: String,
    /// The owner's label of the account and the sign-in its requests use; none for a server without OAuth.
    pub(crate) account: Option<String>,
    pub(crate) sign_in: Option<SignIn>,
}
impl Access {
    pub fn card(&self, text: &str) -> String {
        let mut hidden = self.secrets.clone();
        if let Some(session) = &self.session {
            hidden.extend(session.variants());
            hidden.sort_by_key(|v| std::cmp::Reverse(v.len()));
        }
        crate::permissions::redact::card(text, &hidden)
    }
}

#[derive(Default)]
pub struct Granted {
    pub servers: Vec<McpServer>,
    pub access: BTreeMap<String, Access>,
}

const NOT_CARRIED: [&str; 5] = [
    "trust",
    "connect_timeout",
    "tool_costs",
    "spend_limit",
    "cost_unit",
];
/// Engine timers fire immediately above 2^31 - 1 ms.
const MAX_TIMEOUT_MS: u64 = i32::MAX as u64 - 1;

#[derive(Default, Deserialize)]
struct File {
    // Values so one malformed entry drops only that server.
    #[serde(rename = "mcpServers", default)]
    servers: BTreeMap<String, Value>,
}

#[rustfmt::skip]
#[derive(Deserialize)]
struct Entry {
    command: Option<String>,
    #[serde(default)] args: Vec<String>,
    #[serde(default)] env: BTreeMap<String, String>,
    url: Option<String>,
    #[serde(default)] headers: BTreeMap<String, String>,
    auth: Option<String>,
    account: Option<String>,
    timeout: Option<f64>,
}

/// Loads MCP servers for `agent`, routing `auth: "oauth"` servers through `runtime`'s local
/// loopback proxy so the engine receives only a route+agent-scoped HMAC bearer and proxy URL.
pub async fn read_for_agent(
    home: &Path,
    agent: &str,
    names: &[String],
    runtime: Option<&McpOAuthRuntime>,
) -> Granted {
    let mut granted = Granted::default();
    if names.is_empty() {
        return granted;
    }
    use crate::permissions::mcp_oauth::store::Source;
    let (mut file, seeds) = load_mcp_file(home).unwrap_or_default();
    for name in names.iter().collect::<BTreeSet<_>>() {
        let source = match runtime {
            Some(rt) => rt.store.source(agent, name).await,
            None => Ok(Source::File),
        };
        let built = match source {
            Ok(Source::Chat(id, entry)) => {
                server_for_agent(agent, name, entry, runtime, Some(id)).await
            }
            Ok(Source::File) if seeds.contains(name) => continue,
            Ok(Source::File) => match file.servers.remove(name) {
                None => Err("mcp.json does not define it".to_owned()),
                Some(entry) => server_for_agent(agent, name, entry, runtime, None).await,
            },
            Ok(Source::Disabled) | Err(_) => Err("its registration is unavailable".to_owned()),
        };
        match built {
            Ok((server, access)) => {
                granted.access.insert(name.clone(), access);
                granted.servers.push(server);
            }
            Err(reason) => eprintln!("lina-core: mcp server '{name}' is left out: {reason}"),
        }
    }
    granted
}

fn load_mcp_file(home: &Path) -> Option<(File, BTreeSet<String>)> {
    let parsed = fs::read_to_string(home.join("mcp.json"))
        .map_err(|e| e.to_string())
        .and_then(|t| {
            // Serde error messages can quote secret values, so report only line number.
            serde_json::from_str::<File>(&t).map_err(|e| format!("not valid at line {}", e.line()))
        });
    let mut file = match parsed {
        Ok(file) => file,
        Err(reason) => {
            eprintln!(
                "lina-core: mcp.json cannot be read, so no server from that file is offered: {reason}"
            );
            return None;
        }
    };
    let mut seeds = BTreeSet::new();
    file.servers.retain(|name, entry| {
        let seeded = seeded(name, entry);
        if seeded {
            seeds.insert(name.clone());
        }
        !seeded
    });
    if !seeds.is_empty() {
        let list: Vec<&str> = seeds.iter().map(String::as_str).collect();
        eprintln!(
            "lina-core: mcp.json: the seeded web search entries ({}) are not connected: web search is the engine's web_search",
            list.join(", ")
        );
    }
    Some((file, seeds))
}

async fn server_for_agent(
    agent: &str,
    name: &str,
    entry: Value,
    runtime: Option<&McpOAuthRuntime>,
    registration: Option<uuid::Uuid>,
) -> Result<(McpServer, Access), String> {
    if switched_off(&entry) {
        return Err("it is switched off".to_owned());
    }
    for key in NOT_CARRIED.iter().filter(|k| entry.get(**k).is_some()) {
        eprintln!("lina-core: mcp server '{name}': {key} is not applied to a turn on the engine");
    }
    let fingerprint = checks::fingerprint(&entry);
    let entry: Entry =
        serde_json::from_value(entry).map_err(|_| "its entry is malformed".to_owned())?;
    let mut secrets: Vec<String> = Vec::new();
    let mut session = None;
    let (mut signed_account, mut sign_in) = (None, None);
    let transport = match (entry.command, entry.url) {
        (Some(command), None) => Transport::Stdio {
            command,
            args: entry.args,
            env: entry.env,
        },
        (None, Some(url)) => {
            let mut headers = entry.headers;
            let mut effective_url = url.clone();
            if entry.auth.as_deref() == Some("oauth") {
                let Some(rt) = runtime else {
                    return Err("MCP OAuth proxy is not running".to_owned());
                };
                let account = entry
                    .account
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .unwrap_or("default");
                let mut key = GrantKey::new(agent, name, account);
                key.registration = registration;
                let grant = match rt.store.get_by_key(&key) {
                    Ok(Some(record)) if record.active => {
                        if record.upstream_url != url {
                            return Err("stored OAuth grant upstream URL conflicts with mcp.json"
                                .to_owned());
                        }
                        record
                    }
                    Ok(Some(_)) => {
                        return Err("it needs a sign-in: OAuth grant is signed out".to_owned());
                    }
                    Ok(None) => return Err("sign in to this account first".into()),
                    Err(err) => {
                        return Err(format!("failed to read OAuth grant: {err}"));
                    }
                };
                let route_grant = rt.proxy.issue_session_route_async(&grant).await?;
                effective_url = route_grant.proxy_url;
                secrets.extend(headers.values().cloned());
                headers.clear();
                headers.insert(
                    "Authorization".to_owned(),
                    format!("Bearer {}", route_grant.bearer),
                );
                session = Some(route_grant.masks);
                sign_in = Some(SignIn {
                    proxy: std::sync::Arc::clone(&rt.proxy),
                    grant_id: grant.grant_id,
                    id: grant.sign_in,
                });
                signed_account = Some(account.to_owned());
            }
            Transport::Http {
                url: effective_url,
                headers,
            }
        }
        _ => return Err("it needs a command or a url, and not both".to_owned()),
    };
    secrets.extend(transport.credentials());
    // Never 0, which disables timeouts and could hang session open.
    let timeout_ms = entry
        .timeout
        .filter(|s| *s > 0.0)
        .map(|s| ((s * 1000.0).ceil() as u64).min(MAX_TIMEOUT_MS));
    Ok((
        McpServer {
            name: name.to_owned(),
            transport,
            timeout_ms,
            load_mode: ToolLoadMode::Discoverable,
            tool_modes: BTreeMap::new(),
        },
        Access {
            secrets: hidden(secrets),
            session,
            entry: fingerprint,
            account: signed_account,
            sign_in,
        },
    ))
}

pub(super) fn connector_secrets(servers: &[McpServer]) -> Vec<String> {
    hidden(
        servers
            .iter()
            .flat_map(|s| s.transport.credentials())
            .collect(),
    )
}

impl Transport {
    fn credentials(&self) -> Vec<String> {
        match self {
            Self::Stdio { env, .. } => env.values().cloned().collect(),
            Self::Http { headers, url } => {
                let mut values: Vec<_> = headers.values().cloned().collect();
                for value in headers.values() {
                    if let Some((_, token)) = value.split_once(' ') {
                        values.push(token.to_owned());
                    }
                }
                if let Ok(url) = url::Url::parse(url) {
                    values.extend(url.password().map(str::to_owned));
                    values.extend(url.query_pairs().map(|(_, value)| value.into_owned()));
                }
                values
            }
        }
    }
}

/// Longest first so substrings do not split longer secrets; include JSON-escaped forms because cards show JSON args.
fn hidden(mut secrets: Vec<String>) -> Vec<String> {
    secrets.retain(|s| !s.is_empty());
    let escaped: Vec<String> = secrets
        .iter()
        .map(|s| {
            let json = Value::from(s.as_str()).to_string();
            json[1..json.len() - 1].to_owned()
        })
        .collect();
    secrets.extend(escaped);
    secrets.sort_by(|a, b| b.len().cmp(&a.len()).then_with(|| a.cmp(b)));
    secrets.dedup();
    secrets
}

#[cfg(test)]
#[rustfmt::skip]
mod tests {
    use std::path::PathBuf;

    use serde_json::json;

    use super::*;

    struct Home(PathBuf);

    impl Home {
        fn new(servers: Value) -> Self {
            let home = std::env::temp_dir().join(format!("lina-core-servers-{}", uuid::Uuid::new_v4().simple()));
            fs::create_dir_all(home.join("mcp-tokens")).unwrap();
            fs::write(home.join("mcp.json"), json!({ "mcpServers": servers }).to_string()).unwrap();
            Self(home)
        }
        async fn sent(&self, names: &[&str]) -> (Value, Vec<String>) {
            let names: Vec<String> = names.iter().map(|n| (*n).to_owned()).collect();
            let granted = read_for_agent(&self.0,"alpha", &names,None).await;
            (serde_json::to_value(granted.servers).unwrap(), granted.access.into_keys().collect())
        }
    }

    impl Drop for Home {
        fn drop(&mut self) { let _ = fs::remove_dir_all(&self.0); }
    }

    #[tokio::test]
    async fn mcp_json_filtering_trust_and_timeouts() {
        let home = Home::new(json!({
            "files": {"command": "prog", "args": ["-v"], "env": {"A": "1"}, "timeout": 1.5, "tool_costs": 3},
            "web": {"url": "https://example.test/mcp", "headers": {"X-Key": "k"}, "trust": "untrusted", "timeout": 0},
            "odd": {"url": "https://example.test/odd", "trust": "mostly", "timeout": -1},
            "loud": {"command": "prog", "trust": " Untrusted ", "timeout": 1e12},
            "calm": {"command": "prog", "trust": "FULL"},
            "both": {"command": "prog", "url": "https://example.test/mcp"},
            "neither": {}, "broken": {"command": 7}, "unnamed": {"command": "prog"},
            "off": {"command": "prog", "disabled": true}, "unset": {"url": "https://example.test/off", "enabled": false},
        }));
        let (servers, allowed) = home.sent(&["files", "web", "odd", "loud", "calm", "both", "neither", "broken", "off", "unset", "gone"]).await;
        assert_eq!(servers, json!([
            {"name": "calm", "command": "prog", "load_mode": "discoverable"},
            {"name": "files", "command": "prog", "args": ["-v"], "env": {"A": "1"}, "timeout_ms": 1500, "load_mode": "discoverable"},
            {"name": "loud", "command": "prog", "timeout_ms": 2_147_483_646, "load_mode": "discoverable"},
            {"name": "odd", "url": "https://example.test/odd", "load_mode": "discoverable"},
            {"name": "web", "url": "https://example.test/mcp", "headers": {"X-Key": "k"}, "load_mode": "discoverable"},
        ]));
        assert_eq!(allowed, ["calm", "files", "loud", "odd", "web"]);
        for value in [json!(null), json!(false), json!(1), json!([]), json!({}), json!("full"), json!("untrusted")] {
            let config = Home::new(json!({"calm": {"command": "prog", "trust": value}}));
            let (listed, allowed) = config.sent(&["calm"]).await;
            assert_eq!(listed, json!([servers[0]]));
            assert_eq!(allowed, ["calm"]);
        }
        fs::write(home.0.join("mcp.json"), "{").unwrap();
        assert_eq!(home.sent(&["files"]).await.0, json!([]));

        let seeded = Home::new(json!({"exa": {"url": "https://mcp.exa.ai/mcp"}, "parallel": {"url": "https://example.test/own"}}));
        let before = fs::read(seeded.0.join("mcp.json")).unwrap();
        assert_eq!(seeded.sent(&["exa", "parallel"]).await.0, json!([{"name": "parallel", "url": "https://example.test/own", "load_mode": "discoverable"}]));
        assert_eq!(fs::read(seeded.0.join("mcp.json")).unwrap(), before);
    }

    #[tokio::test]
    async fn secrets_and_oauth_tokens() {
        let home = Home::new(json!({
            "files": {"command": "prog", "env": {"A": "env-value", "B": "", "C": "two\nlines"}},
            "mail": {"url": "https://example.test/mail", "auth": "oauth", "headers": {"X-Key": "header-value"}},
            "my mail": {"url": "https://example.test/mail", "auth": "oauth"},
            "cal": {"url": "https://example.test/cal", "auth": "oauth"},
        }));
        for name in ["mail", "my_mail"] {
            fs::write(home.0.join(format!("mcp-tokens/{name}.json")), r#"{"access_token": "invented-access", "refresh_token": "invented-refresh"}"#).unwrap();
        }
        fs::write(home.0.join("mcp-tokens/mail.client.json"), r#"{"client_secret": "invented-client"}"#).unwrap();

        let rt = McpOAuthRuntime::new(home.0.clone());
        rt.proxy.start().await.unwrap();
        let names = ["files".into(), "mail".into(), "my mail".into(), "cal".into()];
        let granted = read_for_agent(&home.0,"alpha", &names,Some(&rt)).await;
        assert_eq!(granted.access["files"].secrets, ["two\\nlines", "env-value", "two\nlines"]);
        assert_eq!(granted.servers.len(),1);
        assert!(!serde_json::to_string(&granted.servers).unwrap().contains("invented-"));
    }
}
