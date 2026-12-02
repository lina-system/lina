//! OAuth of an HTTP server with `auth: "oauth"`: the tokens `lina mcp login` stored under `<LINA_HOME>/mcp-tokens/`,
//! sent as a bearer, and refreshed with the stored refresh token when the server refuses them. Nothing here ever opens a
//! sign-in; a server whose tokens are missing or cannot be refreshed needs `lina mcp login` again.

use std::fmt;
use std::fs::{self, OpenOptions, Permissions};
use std::io::Write as _;
use std::os::unix::fs::{OpenOptionsExt as _, PermissionsExt as _};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use reqwest::Client;
use reqwest::header::{ACCEPT, AUTHORIZATION, CONTENT_TYPE};
use serde_json::{Map, Value, json};
use url::{Url, form_urlencoded};
use uuid::Uuid;

/// Why a request failed once the server refused the stored token and no other one could be had.
pub const REFUSED: &str =
    "it needs a sign-in: the server refused the stored token and it could not be refreshed";

/// How long one refresh may take.
const REFRESH_LIMIT: Duration = Duration::from_secs(30);

type Object = Map<String, Value>;

/// Why a refresh failed, in a text fixed per kind: nothing the token endpoint or the network said goes into it, since
/// either may quote a token.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Unrefreshed {
    NoRefreshToken,
    NoClient,
    NoOrigin,
    Unreachable,
    Late,
    Status(u16),
    NoToken,
    NotStored,
}

impl fmt::Display for Unrefreshed {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NoRefreshToken => f.write_str("no refresh token is stored"),
            Self::NoClient => f.write_str("no client is stored"),
            Self::NoOrigin => f.write_str("the server's url has no origin"),
            Self::Unreachable => f.write_str("the token endpoint could not be reached"),
            Self::Late => write!(
                f,
                "the token endpoint did not answer within {}s",
                REFRESH_LIMIT.as_secs()
            ),
            Self::Status(status) => write!(f, "the token endpoint answered HTTP {status}"),
            Self::NoToken => f.write_str("the token endpoint answered without a token"),
            Self::NotStored => f.write_str("the new token could not be stored"),
        }
    }
}

/// The stored sign-in of one server.
pub struct OAuth {
    name: String,
    url: String,
    /// `<LINA_HOME>/mcp-tokens`.
    dir: PathBuf,
    /// The server's name as its files are named.
    safe: String,
    /// The token object as last read or refreshed.
    tokens: Mutex<Object>,
    /// Every access and refresh token it held before the ones it holds now: a call still running with one may get a
    /// result that quotes it.
    former: Mutex<Vec<String>>,
    /// The client registration: `client_id`, and `client_secret` and `token_endpoint_auth_method` when it has them.
    client: Object,
    /// Held while a refused token is replaced, so refusals that meet refresh once.
    replacing: tokio::sync::Mutex<()>,
}

impl OAuth {
    /// The sign-in stored for this server; a server with no readable token file does not start.
    pub fn load(home: &Path, name: &str, url: &str) -> Result<Self, String> {
        let dir = home.join("mcp-tokens");
        let safe = safe(name);
        let tokens = read(&dir.join(format!("{safe}.json")))
            .filter(|tokens| access(tokens).is_some())
            .ok_or("it needs a sign-in: no token is stored for it")?;
        Ok(Self {
            name: name.to_owned(),
            url: url.to_owned(),
            client: read(&dir.join(format!("{safe}.client.json"))).unwrap_or_default(),
            dir,
            safe,
            tokens: Mutex::new(tokens),
            former: Mutex::default(),
            replacing: tokio::sync::Mutex::new(()),
        })
    }

    /// The token object it holds now.
    fn tokens(&self) -> std::sync::MutexGuard<'_, Object> {
        self.tokens.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The access token a request sends now.
    pub fn bearer(&self) -> String {
        access(&self.tokens()).unwrap_or_default().to_owned()
    }

    /// Holds these tokens in place of the ones it holds now, whose access and refresh tokens stay masked.
    fn hold(&self, tokens: Object) {
        let mut held = self.tokens();
        let replaced = std::mem::replace(&mut *held, tokens);
        let mut former = self.former.lock().unwrap_or_else(PoisonError::into_inner);
        for key in ["access_token", "refresh_token"] {
            if let Some(old) = text(&replaced, key).filter(|old| !old.is_empty())
                && !former.iter().any(|known| known == old)
            {
                former.push(old.to_owned());
            }
        }
    }

    /// The access and refresh tokens it holds now and held before, and the client secret, for the server to mask.
    pub fn secrets(&self) -> Vec<String> {
        let tokens = self.tokens();
        let former = self.former.lock().unwrap_or_else(PoisonError::into_inner);
        [
            tokens.get("access_token"),
            tokens.get("refresh_token"),
            self.client.get("client_secret"),
        ]
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .chain(former.iter().map(String::as_str))
        .filter(|secret| !secret.is_empty())
        .map(str::to_owned)
        .collect()
    }

    /// Replaces the access token the server refused, on its own task: a request dropped by a stop or a timeout leaves it
    /// to finish, so tokens the endpoint already rotated are never lost.
    pub async fn refused(self: &Arc<Self>, client: &Client, refused: &str) -> Result<(), String> {
        let (sign_in, client, refused) = (Arc::clone(self), client.clone(), refused.to_owned());
        tokio::spawn(async move { sign_in.replace(&client, &refused).await })
            .await
            .unwrap_or_else(|_| Err(REFUSED.to_owned()))
    }

    /// Replaces the refused access token: by the one in the token file when another process stored a new one, else by a
    /// refresh, whose tokens are stored.
    async fn replace(&self, client: &Client, refused: &str) -> Result<(), String> {
        let _replacing = self.replacing.lock().await;
        let stored = read(&self.dir.join(format!("{}.json", self.safe)))
            .filter(|tokens| access(tokens).is_some())
            .unwrap_or_else(|| self.tokens().clone());
        if access(&stored) != Some(refused) {
            self.hold(stored);
            return Ok(());
        }
        let refreshed = async {
            // Bounded here, since no caller's timeout reaches this task: an endpoint that never answers must not hold
            // the lock for good.
            let tokens = tokio::time::timeout(REFRESH_LIMIT, self.refresh(client, &stored))
                .await
                .map_err(|_| Unrefreshed::Late)??;
            self.store(&tokens).map_err(|_| Unrefreshed::NotStored)?;
            Ok::<_, Unrefreshed>(tokens)
        };
        match refreshed.await {
            Ok(tokens) => {
                self.hold(tokens);
                Ok(())
            }
            Err(reason) => {
                eprintln!(
                    "lina-core: mcp server '{}' could not refresh its token: {reason}",
                    self.name
                );
                Err(REFUSED.to_owned())
            }
        }
    }

    /// The stored tokens with the token endpoint's new ones over them.
    async fn refresh(&self, client: &Client, stored: &Object) -> Result<Object, Unrefreshed> {
        let refresh_token = text(stored, "refresh_token").ok_or(Unrefreshed::NoRefreshToken)?;
        let (body, basic) = self.form(refresh_token)?;
        let mut request = client
            .post(self.token_endpoint()?)
            .header(CONTENT_TYPE, "application/x-www-form-urlencoded")
            .header(ACCEPT, "application/json");
        if let Some(basic) = basic {
            request = request.header(AUTHORIZATION, basic);
        }
        let response = request
            .body(body)
            .send()
            .await
            .map_err(|_| Unrefreshed::Unreachable)?;
        if !response.status().is_success() {
            return Err(Unrefreshed::Status(response.status().as_u16()));
        }
        let answer: Object = response.json().await.map_err(|_| Unrefreshed::NoToken)?;
        if access(&answer).is_none() {
            return Err(Unrefreshed::NoToken);
        }
        let mut tokens = stored.clone();
        if let Some(expires_in) = answer.get("expires_in").and_then(Value::as_f64) {
            let now = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_secs_f64();
            tokens.insert("expires_at".to_owned(), json!(now + expires_in));
        }
        // A missing refresh_token or scope keeps the stored one.
        tokens.extend(answer);
        Ok(tokens)
    }

    /// The body of a refresh with this refresh token, and the HTTP Basic header when the client authenticates by one;
    /// otherwise its secret, if it has one, goes in the body.
    fn form(&self, refresh_token: &str) -> Result<(String, Option<String>), Unrefreshed> {
        let client_id = text(&self.client, "client_id").ok_or(Unrefreshed::NoClient)?;
        let mut form = form_urlencoded::Serializer::new(String::new());
        form.append_pair("grant_type", "refresh_token")
            .append_pair("refresh_token", refresh_token)
            .append_pair("client_id", client_id);
        let mut basic = None;
        if let Some(secret) = text(&self.client, "client_secret") {
            if text(&self.client, "token_endpoint_auth_method") == Some("client_secret_basic") {
                let encoded = |part: &str| {
                    form_urlencoded::byte_serialize(part.as_bytes()).collect::<String>()
                };
                let pair = format!("{}:{}", encoded(client_id), encoded(secret));
                basic = Some(format!("Basic {}", STANDARD.encode(pair)));
            } else {
                form.append_pair("client_secret", secret);
            }
        }
        Ok((form.finish(), basic))
    }

    /// The `token_endpoint` of the stored server metadata, or `/token` on the server's origin without it.
    fn token_endpoint(&self) -> Result<String, Unrefreshed> {
        if let Some(endpoint) = read(&self.dir.join(format!("{}.meta.json", self.safe)))
            .as_ref()
            .and_then(|meta| text(meta, "token_endpoint"))
        {
            return Ok(endpoint.to_owned());
        }
        Url::parse(&self.url)
            .and_then(|url| url.join("/token"))
            .map(String::from)
            .map_err(|_| Unrefreshed::NoOrigin)
    }

    /// Writes the token file whole or not at all, readable by its owner only.
    fn store(&self, tokens: &Object) -> std::io::Result<()> {
        fs::set_permissions(&self.dir, Permissions::from_mode(0o700))?;
        let temporary = self.dir.join(format!(
            "{}.json.{}.tmp",
            self.safe,
            Uuid::new_v4().simple()
        ));
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&temporary)?;
        file.write_all(Value::Object(tokens.clone()).to_string().as_bytes())?;
        file.sync_all()?;
        fs::rename(&temporary, self.dir.join(format!("{}.json", self.safe)))
    }
}

/// The server's name as its files are named: every character that is not a letter, a digit, `_` or `-` made `_`,
/// leading and trailing `_` cut, at most 128 characters, `default` when nothing is left. The same as `lina mcp login`
/// names them, which keeps the letters and digits of every script.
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

/// A JSON object file, or None when it cannot be read as one.
fn read(path: &Path) -> Option<Object> {
    serde_json::from_str(&fs::read_to_string(path).ok()?).ok()
}

/// A string field of a JSON object.
fn text<'a>(object: &'a Object, key: &str) -> Option<&'a str> {
    object.get(key).and_then(Value::as_str)
}

/// The access token of a token object, when it has a non-empty one.
fn access(tokens: &Object) -> Option<&str> {
    text(tokens, "access_token").filter(|token| !token.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn a_replaced_token_stays_among_the_secrets() {
        let home =
            std::env::temp_dir().join(format!("lina-core-oauth-{}", Uuid::new_v4().simple()));
        let dir = home.join("mcp-tokens");
        fs::create_dir_all(&dir).unwrap();
        let file = dir.join("web.json");
        fs::write(
            &file,
            r#"{"access_token": "old-access", "refresh_token": "old-refresh"}"#,
        )
        .unwrap();
        let sign_in = Arc::new(OAuth::load(&home, "web", "http://127.0.0.1:9/mcp").unwrap());
        // Another process stored new tokens, which a refusal of the old one adopts without any request.
        fs::write(
            &file,
            r#"{"access_token": "new-access", "refresh_token": "new-refresh"}"#,
        )
        .unwrap();

        sign_in.refused(&Client::new(), "old-access").await.unwrap();

        assert_eq!(sign_in.bearer(), "new-access");
        let secrets = sign_in.secrets();
        for (place, held) in ["old-access", "old-refresh", "new-access", "new-refresh"]
            .into_iter()
            .enumerate()
        {
            assert!(
                secrets.iter().any(|kept| kept == held),
                "the mask lacks entry {place} of the four"
            );
        }
        fs::remove_dir_all(&home).unwrap();
    }
}
