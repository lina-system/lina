//! Owner-browser OAuth callback relay for remote sign-in (docs/core/mcp.md, lina#676).
//! The owner opens the `https:` authorize URL in their own browser; the client captures the
//! loopback or deep-link callback (or manual URL paste) and forwards ONLY the query string to core.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokio::time::Instant;

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use subtle::ConstantTimeEq as _;
use url::Url;
use uuid::Uuid;

use super::proxy::McpOAuthProxy;
use super::redact::SecretMasker;
use super::ssrf::{DnsResolver, SystemDnsResolver, check_oauth_endpoint, pinned_client};
use super::store::{GrantId, GrantKey, GrantRecord, GrantStore, TokenPair};

const DEFAULT_FLOW_TTL_SECS: u64 = 600;
const DEEP_LINK_CALLBACK: &str = "lina://oauth/callback";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RedirectMode {
    LoopbackIp,
    LoopbackLocalhost,
    DeepLink,
    ManualPaste,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FlowStatus {
    Pending,
    Completed,
    Cancelled,
    Expired,
    Failed,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StartFlowRequest {
    pub agent: String,
    pub route: String,
    #[serde(default = "default_account")]
    pub account: String,
    #[serde(default)]
    pub redirect_mode: Option<RedirectMode>,
}

fn default_account() -> String {
    "default".to_owned()
}

#[derive(Clone, Debug, Serialize)]
pub struct StartFlowResponse {
    pub flow_id: Uuid,
    pub grant_id: GrantId,
    pub state: String,
    pub authorize_url: String,
    pub redirect_mode: RedirectMode,
    pub redirect_uri: String,
    pub redirect_candidates: Vec<String>,
    pub expires_at: i64,
    pub status: FlowStatus,
}

/// Response returned by `status` (never contains tokens or authorization codes).
#[derive(Clone, Debug, Serialize)]
pub struct StatusFlowResponse {
    pub flow_id: Uuid,
    pub grant_id: GrantId,
    pub agent: String,
    pub route: String,
    pub account: String,
    pub status: FlowStatus,
    pub expires_at: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub generation: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// Client payload for `complete`. Strictly accepts ONLY query params; client cannot pick host/port/path.
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CompleteFlowRequest {
    pub query: String,
}

/// Response returned by `complete` (never contains tokens or authorization codes).
#[derive(Clone, Debug, Serialize)]
pub struct CompleteFlowResponse {
    pub flow_id: Uuid,
    pub status: FlowStatus,
    pub grant_id: GrantId,
    pub generation: u64,
}

#[derive(Clone, Debug, Serialize)]
pub struct CancelFlowResponse {
    pub flow_id: Uuid,
    pub status: FlowStatus,
}

#[derive(Debug)]
pub struct RelayError {
    pub status: u16,
    pub code: &'static str,
    pub message: String,
}

impl RelayError {
    fn bad_request(code: &'static str, message: impl Into<String>) -> Self {
        Self {
            status: 400,
            code,
            message: message.into(),
        }
    }
    fn forbidden(code: &'static str, message: impl Into<String>) -> Self {
        Self {
            status: 403,
            code,
            message: message.into(),
        }
    }
    fn not_found(code: &'static str, message: impl Into<String>) -> Self {
        Self {
            status: 404,
            code,
            message: message.into(),
        }
    }
    fn conflict(code: &'static str, message: impl Into<String>) -> Self {
        Self {
            status: 409,
            code,
            message: message.into(),
        }
    }
    fn gone(code: &'static str, message: impl Into<String>) -> Self {
        Self {
            status: 410,
            code,
            message: message.into(),
        }
    }
    fn bad_gateway(code: &'static str, message: impl Into<String>) -> Self {
        Self {
            status: 502,
            code,
            message: message.into(),
        }
    }
}

struct StoredFlow {
    flow_id: Uuid,

    grant_id: GrantId,
    key: GrantKey,
    owner_identity: String,
    state: String,
    upstream_url: String,
    token_endpoint: String,
    redirect_uri: String,
    client_id: Option<String>,
    client_secret: Option<String>,
    code_verifier: Option<String>,
    deadline: Instant,
    expires_at: i64,
    status: FlowStatus,
    generation: Option<u64>,
    error: Option<String>,
    consumed: bool,
    previous: u64,
}

pub struct OAuthRelay {
    store: Arc<GrantStore>,
    proxy: Arc<McpOAuthProxy>,
    flows: Mutex<HashMap<Uuid, StoredFlow>>,
    resolver: Arc<dyn DnsResolver>,
    last_diagnostic: Mutex<Option<String>>,
}

impl OAuthRelay {
    pub fn new(store: Arc<GrantStore>, proxy: Arc<McpOAuthProxy>) -> Self {
        Self::with_resolver(store, proxy, Arc::new(SystemDnsResolver))
    }

    pub fn with_resolver(
        store: Arc<GrantStore>,
        proxy: Arc<McpOAuthProxy>,
        resolver: Arc<dyn DnsResolver>,
    ) -> Self {
        Self {
            store,
            proxy,
            flows: Mutex::new(HashMap::new()),
            resolver,
            last_diagnostic: Mutex::new(None),
        }
    }

    pub fn last_diagnostic(&self) -> Option<String> {
        self.last_diagnostic.lock().expect("diag lock").clone()
    }

    /// Starts a new single-use OAuth flow bound to `owner_identity` and a core-selected `grant_id`.
    pub async fn start(
        &self,
        owner_identity: &str,
        req: StartFlowRequest,
    ) -> Result<StartFlowResponse, RelayError> {
        if req.agent.trim().is_empty()
            || req.route.trim().is_empty()
            || req.account.trim().is_empty()
        {
            return Err(RelayError::bad_request(
                "invalid_grant_key",
                "agent, route, and account must be non-empty",
            ));
        }

        let invalid =
            || RelayError::bad_request("invalid_config", "Check the OAuth server settings.");
        let mut key = GrantKey::new(req.agent.trim(), req.route.trim(), req.account.trim());
        let config = match self
            .store
            .source(&key.agent, &key.route)
            .await
            .map_err(|_| invalid())?
        {
            super::store::Source::Chat(id, data) => {
                key.registration = Some(id);
                data
            }
            super::store::Source::File => self.store.manual(&key.route).ok_or_else(invalid)?,
            super::store::Source::Disabled => return Err(invalid()),
        };
        if config["account"].as_str().unwrap_or("default") != req.account {
            return Err(invalid());
        }
        let upstream_url = config["url"].as_str().ok_or_else(invalid)?.to_owned();
        let resource = Url::parse(&upstream_url).map_err(|_| invalid())?;
        if !matches!(resource.scheme(), "http" | "https")
            || !resource.username().is_empty()
            || resource.password().is_some()
            || resource.fragment().is_some()
            || (super::ssrf::is_public_mcp_url(&upstream_url) && resource.scheme() != "https")
        {
            return Err(invalid());
        }
        let mut provider = config["oauth"].clone();
        if let Some(metadata) = provider["metadata_url"].as_str() {
            let discovered =
                super::ssrf::fetch_oauth_json(&upstream_url, metadata, self.resolver.as_ref())
                    .await
                    .map_err(|_| invalid())?;
            for field in [
                "authorization_endpoint",
                "token_endpoint",
                "registration_endpoint",
            ] {
                provider[field] = discovered[field].clone();
            }
        }
        let token_endpoint = provider["token_endpoint"]
            .as_str()
            .ok_or_else(invalid)?
            .to_owned();
        check_oauth_endpoint(&upstream_url, &token_endpoint, self.resolver.as_ref())
            .await
            .map_err(|_| invalid())?;
        let mut authorize = Url::parse(
            provider["authorization_endpoint"]
                .as_str()
                .ok_or_else(invalid)?,
        )
        .map_err(|_| {
            RelayError::bad_request("invalid_authorize_url", "authorize_url is not a valid URL")
        })?;
        if authorize.scheme() != "https" {
            return Err(RelayError::bad_request(
                "invalid_authorize_url",
                "authorize_url must use https:",
            ));
        }

        if authorize.fragment().is_some()
            || !authorize.username().is_empty()
            || authorize.password().is_some()
            || authorize.query_pairs().any(|(n, _)| {
                matches!(
                    n.as_ref(),
                    "state"
                        | "redirect_uri"
                        | "client_id"
                        | "response_type"
                        | "code_challenge"
                        | "code_challenge_method"
                )
            })
        {
            return Err(invalid());
        }
        let state = random_state();
        let port = 43123;
        let redirect_candidates = vec![
            format!("http://127.0.0.1:{port}/callback"),
            format!("http://localhost:{port}/callback"),
            DEEP_LINK_CALLBACK.to_owned(),
        ];
        let redirect_mode = req.redirect_mode.unwrap_or(RedirectMode::LoopbackIp);
        let redirect_uri = match redirect_mode {
            RedirectMode::LoopbackIp => redirect_candidates[0].clone(),
            RedirectMode::LoopbackLocalhost => redirect_candidates[1].clone(),
            RedirectMode::DeepLink => redirect_candidates[2].clone(),
            RedirectMode::ManualPaste => redirect_candidates[0].clone(),
        };

        if provider["client_id"].as_str().is_none() {
            let endpoint = provider["registration_endpoint"]
                .as_str()
                .ok_or_else(invalid)?;
            let validated = check_oauth_endpoint(&upstream_url, endpoint, self.resolver.as_ref())
                .await
                .map_err(|_| invalid())?;
            let registration=pinned_client(&validated).map_err(|_|invalid())?.post(validated.url).json(&serde_json::json!({"redirect_uris":[redirect_uri],"token_endpoint_auth_method":"none"})).send().await.and_then(|r|r.error_for_status()).map_err(|_|invalid())?.json::<Value>().await.map_err(|_|invalid())?;
            provider["client_id"] = registration["client_id"].clone();
        }
        let client_id = provider["client_id"]
            .as_str()
            .filter(|s| !s.is_empty())
            .ok_or_else(invalid)?
            .to_owned();
        let client_secret = provider["client_secret"].as_str().map(str::to_owned);
        let verifier = format!("{}{}", random_state(), random_state());
        use sha2::Digest;
        let challenge = URL_SAFE_NO_PAD.encode(sha2::Sha256::digest(verifier.as_bytes()));
        authorize
            .query_pairs_mut()
            .append_pair("state", &state)
            .append_pair("redirect_uri", &redirect_uri)
            .append_pair("client_id", &client_id)
            .append_pair("response_type", "code")
            .append_pair("code_challenge_method", "S256")
            .append_pair("code_challenge", &challenge);
        let grant_id = self.store.ensure_grant_id(&key).map_err(|e| {
            RelayError::bad_gateway(
                "grant_store_error",
                format!("failed to allocate grant: {e}"),
            )
        })?;

        let previous = self
            .store
            .get_by_key(&key)
            .map_err(|_| invalid())?
            .map_or(0, |r| r.generation);
        let ttl_secs = DEFAULT_FLOW_TTL_SECS;
        let deadline = Instant::now() + Duration::from_secs(ttl_secs);
        let expires_at = now_epoch_secs().saturating_add(i64::try_from(ttl_secs).unwrap_or(600));
        let flow_id = Uuid::new_v4();

        let stored = StoredFlow {
            flow_id,

            grant_id,
            key,
            owner_identity: owner_identity.to_owned(),
            state: state.clone(),
            upstream_url,
            token_endpoint,
            redirect_uri: redirect_uri.clone(),
            client_id: Some(client_id),
            client_secret,
            code_verifier: Some(verifier),
            previous,
            deadline,
            expires_at,
            status: FlowStatus::Pending,
            generation: None,
            error: None,
            consumed: false,
        };
        let mut flows = self.flows.lock().expect("flows lock");
        flows.retain(|_, f| f.deadline > Instant::now());
        flows.insert(flow_id, stored);

        Ok(StartFlowResponse {
            flow_id,
            grant_id,
            state,
            authorize_url: authorize.into(),
            redirect_mode,
            redirect_uri,
            redirect_candidates,
            expires_at,
            status: FlowStatus::Pending,
        })
    }

    /// Reads the current status of a flow for its owning device.
    pub fn status(
        &self,
        owner_identity: &str,
        flow_id: Uuid,
    ) -> Result<StatusFlowResponse, RelayError> {
        let mut guard = self.flows.lock().expect("flows lock");
        let flow = guard
            .get_mut(&flow_id)
            .ok_or_else(|| RelayError::not_found("unknown_flow", "OAuth flow not found"))?;
        if flow.owner_identity != owner_identity {
            return Err(RelayError::forbidden(
                "owner_mismatch",
                "OAuth flow belongs to another owner device",
            ));
        }
        if flow.status == FlowStatus::Pending && Instant::now() > flow.deadline {
            flow.status = FlowStatus::Expired;
        }
        Ok(StatusFlowResponse {
            flow_id: flow.flow_id,
            grant_id: flow.grant_id,
            agent: flow.key.agent.clone(),
            route: flow.key.route.clone(),
            account: flow.key.account.clone(),
            status: flow.status,
            expires_at: flow.expires_at,
            generation: flow.generation,
            error: flow.error.clone(),
        })
    }

    /// Cancels a pending flow so it can never be completed.
    pub fn cancel(
        &self,
        owner_identity: &str,
        flow_id: Uuid,
    ) -> Result<CancelFlowResponse, RelayError> {
        let mut guard = self.flows.lock().expect("flows lock");
        let flow = guard
            .get_mut(&flow_id)
            .ok_or_else(|| RelayError::not_found("unknown_flow", "OAuth flow not found"))?;
        if flow.owner_identity != owner_identity {
            return Err(RelayError::forbidden(
                "owner_mismatch",
                "OAuth flow belongs to another owner device",
            ));
        }
        if flow.consumed && flow.status != FlowStatus::Cancelled {
            return Err(RelayError::conflict(
                "flow_already_used",
                "Sign-in already submitted.",
            ));
        }
        if flow.status == FlowStatus::Pending {
            flow.client_secret = None;
            flow.code_verifier = None;
            flow.status = FlowStatus::Cancelled;
            flow.consumed = true;
        }
        Ok(CancelFlowResponse {
            flow_id: flow.flow_id,
            status: flow.status,
        })
    }

    /// Completes a pending flow using ONLY the callback query params forwarded by the owner client.
    pub async fn complete(
        &self,
        owner_identity: &str,
        flow_id: Uuid,
        req: CompleteFlowRequest,
    ) -> Result<CompleteFlowResponse, RelayError> {
        let raw_query = req.query.trim();
        let query_str = raw_query.strip_prefix('?').unwrap_or(raw_query);
        if query_str.contains("://") || query_str.starts_with('/') {
            return Err(RelayError::bad_request(
                "invalid_callback_query",
                "complete accepts only query parameters, never a URL, host, or path",
            ));
        }

        let mut params = HashMap::new();
        for (k, v) in url::form_urlencoded::parse(query_str.as_bytes()).into_owned() {
            if params.insert(k, v).is_some() {
                return Err(RelayError::bad_request(
                    "invalid_callback_query",
                    "Duplicate callback field.",
                ));
            }
        }
        let masker = SecretMasker::new();
        for key in ["code", "access_token", "refresh_token", "id_token"] {
            if let Some(val) = params.get(key) {
                masker.register(val);
            }
        }

        let exchange = {
            let mut guard = self.flows.lock().expect("flows lock");
            let flow = guard
                .get_mut(&flow_id)
                .ok_or_else(|| RelayError::not_found("unknown_flow", "OAuth flow not found"))?;
            if flow.owner_identity != owner_identity {
                return Err(RelayError::forbidden(
                    "owner_mismatch",
                    "OAuth flow belongs to another owner device",
                ));
            }
            if flow.status == FlowStatus::Cancelled {
                return Err(RelayError::conflict(
                    "flow_cancelled",
                    "OAuth flow was cancelled",
                ));
            }
            if flow.status == FlowStatus::Expired {
                return Err(RelayError::gone("flow_expired", "OAuth flow has expired"));
            }
            if flow.consumed || flow.status != FlowStatus::Pending {
                return Err(RelayError::conflict(
                    "flow_already_used",
                    "OAuth flow has already been used",
                ));
            }
            if Instant::now() > flow.deadline {
                flow.status = FlowStatus::Expired;
                flow.consumed = true;
                return Err(RelayError::gone("flow_expired", "OAuth flow has expired"));
            }

            let Some(received_state) = params.get("state").filter(|s| !s.is_empty()) else {
                return Err(RelayError::bad_request(
                    "missing_state",
                    "callback query must include state",
                ));
            };
            if !bool::from(received_state.as_bytes().ct_eq(flow.state.as_bytes())) {
                return Err(RelayError::bad_request(
                    "state_mismatch",
                    "callback state does not match stored OAuth flow",
                ));
            }

            if params.contains_key("error") {
                let masked = self.record_diagnostic(&masker, "Authorization was declined.");
                flow.status = FlowStatus::Failed;
                flow.consumed = true;
                flow.error = Some(masked.clone());
                return Err(RelayError::bad_request("oauth_error", masked));
            }

            let Some(code) = params.get("code").filter(|s| !s.is_empty()).cloned() else {
                return Err(RelayError::bad_request(
                    "missing_code",
                    "callback query must include code",
                ));
            };

            flow.consumed = true;
            ExchangeParams {
                previous: flow.previous,
                grant_id: flow.grant_id,
                key: flow.key.clone(),
                upstream_url: flow.upstream_url.clone(),
                token_endpoint: flow.token_endpoint.clone(),
                redirect_uri: flow.redirect_uri.clone(),
                client_id: flow.client_id.clone(),
                client_secret: flow.client_secret.take(),
                code_verifier: flow.code_verifier.take(),
                code,
            }
        };

        if !self.store.config(&exchange.key).await.is_some_and(|c| {
            c["url"] == exchange.upstream_url
                && c["account"].as_str().unwrap_or("default") == exchange.key.account
        }) {
            self.mark_failed(flow_id, "Connection changed.");
            return Err(RelayError::conflict(
                "account_conflict",
                "Connection changed.",
            ));
        }
        masker.register_opt(exchange.client_secret.as_deref());
        masker.register_opt(exchange.code_verifier.as_deref());
        match self.store.get_by_key(&exchange.key) {
            Ok(Some(existing))
                if existing.grant_id == exchange.grant_id
                    && existing.generation == exchange.previous =>
            {
                masker.register(&existing.tokens.access_token);
                masker.register_opt(existing.tokens.refresh_token.as_deref());
            }
            Ok(None) if exchange.previous == 0 => {}
            _ => {
                self.mark_failed(flow_id, "Account changed.");
                return Err(RelayError::conflict("account_conflict", "Account changed."));
            }
        }
        let validated = check_oauth_endpoint(
            &exchange.upstream_url,
            &exchange.token_endpoint,
            self.resolver.as_ref(),
        )
        .await
        .map_err(|e| {
            let msg = self.record_diagnostic(
                &masker,
                &format!("token exchange blocked by SSRF policy: {e}"),
            );
            self.mark_failed(flow_id, &msg);
            RelayError::bad_request("ssrf_blocked", msg)
        })?;

        let client = pinned_client(&validated).map_err(|e| {
            let msg = self.record_diagnostic(&masker, &format!("token exchange client error: {e}"));
            self.mark_failed(flow_id, &msg);
            RelayError::bad_gateway("token_exchange_failed", msg)
        })?;

        let mut form = vec![
            ("grant_type", "authorization_code".to_owned()),
            ("code", exchange.code.clone()),
            ("redirect_uri", exchange.redirect_uri.clone()),
        ];
        if let Some(cid) = exchange.client_id.as_deref() {
            form.push(("client_id", cid.to_owned()));
        }
        if let Some(csec) = exchange.client_secret.as_deref() {
            form.push(("client_secret", csec.to_owned()));
        }
        if let Some(verifier) = exchange.code_verifier.as_deref() {
            form.push(("code_verifier", verifier.to_owned()));
        }

        let resp = client
            .post(validated.url)
            .form(&form)
            .send()
            .await
            .map_err(|e| {
                let msg =
                    self.record_diagnostic(&masker, &format!("token exchange request failed: {e}"));
                self.mark_failed(flow_id, &msg);
                RelayError::bad_gateway("token_exchange_failed", msg)
            })?;

        let status = resp.status();
        let body_text = resp.text().await.unwrap_or_default();

        let parsed: Option<Value> = serde_json::from_str(&body_text).ok();
        if let Some(val) = &parsed {
            masker.register_opt(val.get("access_token").and_then(Value::as_str));
            masker.register_opt(val.get("refresh_token").and_then(Value::as_str));
        }

        if !status.is_success() {
            let msg = self.record_diagnostic(&masker, &format!("token exchange returned {status}"));
            self.mark_failed(flow_id, &msg);
            return Err(RelayError::bad_gateway("token_exchange_failed", msg));
        }

        let val = parsed.ok_or_else(|| {
            let msg = self.record_diagnostic(&masker, "token exchange returned invalid JSON");
            self.mark_failed(flow_id, &msg);
            RelayError::bad_gateway("token_exchange_failed", msg)
        })?;

        let access_token = val
            .get("access_token")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| {
                let msg = self.record_diagnostic(&masker, "token exchange missing access_token");
                self.mark_failed(flow_id, &msg);
                RelayError::bad_gateway("token_exchange_failed", msg)
            })?
            .to_owned();
        let refresh_token = val
            .get("refresh_token")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        let expires_at = val
            .get("expires_in")
            .and_then(Value::as_i64)
            .map(|secs| now_epoch_secs().saturating_add(secs));

        masker.register(&access_token);
        masker.register_opt(refresh_token.as_deref());

        let next_gen = exchange.previous + 1;
        let record = GrantRecord {
            grant_id: exchange.grant_id,
            key: exchange.key,
            upstream_url: exchange.upstream_url,
            token_endpoint: Some(exchange.token_endpoint),
            client_id: exchange.client_id,
            client_secret: exchange.client_secret,
            generation: next_gen,
            tokens: TokenPair {
                access_token,
                refresh_token,
                expires_at,
            },
            active: true,
        };

        if let Err(err) = self.proxy.publish(record, exchange.previous).await {
            let msg =
                self.record_diagnostic(&masker, &format!("failed to commit OAuth grant: {err}"));
            self.mark_failed(flow_id, &msg);
            return Err(RelayError::bad_gateway("grant_commit_failed", msg));
        }

        {
            let mut guard = self.flows.lock().expect("flows lock");
            if let Some(flow) = guard.get_mut(&flow_id) {
                flow.status = FlowStatus::Completed;
                flow.generation = Some(next_gen);
            }
        }

        Ok(CompleteFlowResponse {
            flow_id,
            status: FlowStatus::Completed,
            grant_id: exchange.grant_id,
            generation: next_gen,
        })
    }

    fn mark_failed(&self, flow_id: Uuid, message: &str) {
        let mut guard = self.flows.lock().expect("flows lock");
        if let Some(flow) = guard.get_mut(&flow_id) {
            flow.status = FlowStatus::Failed;
            flow.error = Some(message.to_owned());
        }
    }

    fn record_diagnostic(&self, masker: &SecretMasker, raw: &str) -> String {
        let masked = masker.mask(raw);
        *self.last_diagnostic.lock().expect("diag lock") = Some(masked.clone());
        eprintln!("lina-core: oauth relay: {masked}");
        masked
    }
}

struct ExchangeParams {
    previous: u64,
    grant_id: GrantId,
    key: GrantKey,
    upstream_url: String,
    token_endpoint: String,
    redirect_uri: String,
    client_id: Option<String>,
    client_secret: Option<String>,
    code_verifier: Option<String>,
    code: String,
}

fn random_state() -> String {
    let mut bytes = [0u8; 24];
    getrandom::fill(&mut bytes).expect("OS randomness for OAuth state");
    URL_SAFE_NO_PAD.encode(bytes)
}

fn now_epoch_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| i64::try_from(d.as_secs()).unwrap_or(i64::MAX))
        .unwrap_or(0)
}
