//! Owner-browser OAuth callback relay for remote sign-in (docs/core/mcp.md, lina#676).
//! The owner opens the `https:` authorize URL in their own browser. The provider sends that browser back to the
//! core's own callback page, or the client captures the loopback or deep-link callback (or manual URL paste).
//! Either way ONLY the query string reaches the relay.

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

use super::proxy::{McpOAuthProxy, Unpublished};
use super::redact::SecretMasker;
use super::registration::endpoint;
use super::ssrf::{DnsResolver, SystemDnsResolver, check_oauth_endpoint, pinned_client};
use super::store::{GrantId, GrantKey, GrantRecord, GrantStore, TokenPair};

const DEFAULT_FLOW_TTL_SECS: u64 = 600;
const DEEP_LINK_CALLBACK: &str = "lina://oauth/callback";
/// The core's own callback page, below its public origin.
pub const SERVER_CALLBACK: &str = "/oauth/callback";
/// Where a sign-in link from chat opens on this core, followed by the ID of its registration.
pub const SIGN_IN: &str = "/oauth/sign-in";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RedirectMode {
    Server,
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

/// Why a sign-in failed, for the app to say it in its own words. An expired or cancelled one has its status instead.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum FlowError {
    /// The provider sent the browser back with an error, as it does when the owner declines.
    Declined,
    /// The server is not on the agent's list any more, or its entry changed.
    ConnectionChanged,
    /// The account was signed in to or out of since the sign-in began.
    AccountChanged,
    /// The provider gave no usable token for the code.
    ExchangeFailed,
    /// The core could not store the sign-in.
    NotSaved,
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
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error_code: Option<FlowError>,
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
    revocation_endpoint: Option<String>,
    redirect_uri: String,
    client_id: Option<String>,
    client_secret: Option<String>,
    code_verifier: Option<String>,
    deadline: Instant,
    expires_at: i64,
    status: FlowStatus,
    generation: Option<u64>,
    error: Option<String>,
    error_code: Option<FlowError>,
    consumed: bool,
    previous: u64,
}

pub struct OAuthRelay {
    store: Arc<GrantStore>,
    proxy: Arc<McpOAuthProxy>,
    flows: Mutex<HashMap<Uuid, StoredFlow>>,
    resolver: Arc<dyn DnsResolver>,
    public_origin: Option<String>,
    last_diagnostic: Mutex<Option<String>>,
}

impl OAuthRelay {
    /// `public_origin` is the `https` origin owner browsers open this core at; unset, no flow is offered the callback
    /// page as its address.
    pub fn new(
        store: Arc<GrantStore>,
        proxy: Arc<McpOAuthProxy>,
        public_origin: Option<String>,
    ) -> Self {
        Self {
            public_origin,
            ..Self::with_resolver(store, proxy, Arc::new(SystemDnsResolver))
        }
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
            public_origin: None,
            last_diagnostic: Mutex::new(None),
        }
    }

    /// The link an owner device opens to sign in to the connection saved in chat under `registration`. Unset without
    /// `public_origin`, because no callback page would finish that sign-in.
    pub fn sign_in_link(&self, registration: Uuid) -> Option<String> {
        self.public_origin
            .as_ref()
            .map(|origin| format!("{origin}{SIGN_IN}/{registration}"))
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
                "revocation_endpoint",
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
        let revocation_endpoint = offered_revocation(
            &upstream_url,
            &provider["revocation_endpoint"],
            self.resolver.as_ref(),
        )
        .await;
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
        let server = self
            .public_origin
            .as_ref()
            .map(|origin| format!("{origin}{SERVER_CALLBACK}"));
        let loopback_ip = format!("http://127.0.0.1:{port}/callback");
        let loopback_localhost = format!("http://localhost:{port}/callback");
        let redirect_candidates = server
            .iter()
            .chain([&loopback_ip, &loopback_localhost])
            .cloned()
            .chain([DEEP_LINK_CALLBACK.to_owned()])
            .collect();
        let registers = provider["client_id"].as_str().is_none();
        // A client registered by hand knows only the addresses its owner gave the provider.
        let redirect_mode = req
            .redirect_mode
            .unwrap_or(if server.is_some() && registers {
                RedirectMode::Server
            } else {
                RedirectMode::LoopbackIp
            });
        let redirect_uri = match redirect_mode {
            RedirectMode::Server => server.ok_or_else(|| {
                RelayError::bad_request("no_public_url", "This core has no public address.")
            })?,
            RedirectMode::LoopbackIp | RedirectMode::ManualPaste => loopback_ip,
            RedirectMode::LoopbackLocalhost => loopback_localhost,
            RedirectMode::DeepLink => DEEP_LINK_CALLBACK.to_owned(),
        };

        if registers {
            let endpoint = provider["registration_endpoint"]
                .as_str()
                .ok_or_else(invalid)?;
            let validated = check_oauth_endpoint(&upstream_url, endpoint, self.resolver.as_ref())
                .await
                .map_err(|_| invalid())?;
            let reply = pinned_client(&validated)
                .map_err(|_| invalid())?
                .post(validated.url)
                .json(&serde_json::json!({"redirect_uris":[redirect_uri],"token_endpoint_auth_method":"none"}))
                .send()
                .await
                .map_err(|_| invalid())?;
            // The provider answered and took no client for this address; another address may still work.
            if reply.status().is_client_error() {
                return Err(RelayError::bad_request(
                    "registration_refused",
                    if redirect_mode == RedirectMode::Server {
                        "The provider refused this core's sign-in address. Sign in again to use another address."
                    } else {
                        "The provider refused this sign-in address. Check the OAuth server settings."
                    },
                ));
            }
            let registration = reply
                .error_for_status()
                .map_err(|_| invalid())?
                .json::<Value>()
                .await
                .map_err(|_| invalid())?;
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
            .proxy
            .generation(grant_id, &key)
            .await
            .map_err(|_| invalid())?;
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
            revocation_endpoint,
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
            error_code: None,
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
            error_code: flow.error_code,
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

    /// Completes the flow whose state the provider sent back with the owner's browser. [`Self::complete`] makes every
    /// other check.
    pub async fn complete_by_state(
        &self,
        owner_identity: &str,
        query: &str,
    ) -> Result<CompleteFlowResponse, RelayError> {
        let state = url::form_urlencoded::parse(query.as_bytes())
            .find_map(|(name, value)| (name == "state").then_some(value))
            .unwrap_or_default();
        let flow_id = self
            .flows
            .lock()
            .expect("flows lock")
            .values()
            .find(|flow| bool::from(state.as_bytes().ct_eq(flow.state.as_bytes())))
            .map(|flow| flow.flow_id)
            .ok_or_else(|| RelayError::not_found("unknown_flow", "OAuth flow not found"))?;
        let query = query.to_owned();
        self.complete(owner_identity, flow_id, CompleteFlowRequest { query })
            .await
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
        // Only the first name: a provider may send a URL as a value, such as `iss`, without encoding it.
        let first = query_str.split('=').next().unwrap_or_default();
        if first.contains("://") || first.starts_with('/') {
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
                flow.error_code = Some(FlowError::Declined);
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
                revocation_endpoint: flow.revocation_endpoint.clone(),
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
            self.mark_failed(flow_id, FlowError::ConnectionChanged, "Connection changed.");
            return Err(RelayError::conflict(
                "account_conflict",
                "Connection changed.",
            ));
        }
        masker.register_opt(exchange.client_secret.as_deref());
        masker.register_opt(exchange.code_verifier.as_deref());
        let (_turn, existing, replaced) = match self
            .proxy
            .begin_sign_in(exchange.grant_id, &exchange.key, exchange.previous)
            .await
        {
            Ok(begun) => begun,
            // Only the kind: a parse error may quote the file.
            Err(Unpublished::NotSaved(error)) => {
                let msg = self.record_diagnostic(
                    &masker,
                    &format!("stored OAuth grant cannot be read: {}", error.kind()),
                );
                self.mark_failed(flow_id, FlowError::NotSaved, &msg);
                return Err(RelayError::bad_gateway("grant_store_error", msg));
            }
            Err(Unpublished::SignedOut { .. } | Unpublished::Disconnected) => {
                self.mark_failed(flow_id, FlowError::AccountChanged, "Account changed.");
                return Err(RelayError::conflict("account_conflict", "Account changed."));
            }
        };
        if let Some(existing) = &existing {
            masker.register(&existing.tokens.access_token);
            masker.register_opt(existing.tokens.refresh_token.as_deref());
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
            self.mark_failed(flow_id, FlowError::ExchangeFailed, &msg);
            RelayError::bad_request("ssrf_blocked", msg)
        })?;

        let client = pinned_client(&validated).map_err(|e| {
            let msg = self.record_diagnostic(&masker, &format!("token exchange client error: {e}"));
            self.mark_failed(flow_id, FlowError::ExchangeFailed, &msg);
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
                self.mark_failed(flow_id, FlowError::ExchangeFailed, &msg);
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
            self.mark_failed(flow_id, FlowError::ExchangeFailed, &msg);
            return Err(RelayError::bad_gateway("token_exchange_failed", msg));
        }

        let val = parsed.ok_or_else(|| {
            let msg = self.record_diagnostic(&masker, "token exchange returned invalid JSON");
            self.mark_failed(flow_id, FlowError::ExchangeFailed, &msg);
            RelayError::bad_gateway("token_exchange_failed", msg)
        })?;

        let access_token = val
            .get("access_token")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| {
                let msg = self.record_diagnostic(&masker, "token exchange missing access_token");
                self.mark_failed(flow_id, FlowError::ExchangeFailed, &msg);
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

        let next_gen = replaced + 1;
        let record = GrantRecord {
            grant_id: exchange.grant_id,
            key: exchange.key,
            upstream_url: exchange.upstream_url,
            token_endpoint: Some(exchange.token_endpoint),
            revocation_endpoint: exchange.revocation_endpoint,
            client_id: exchange.client_id,
            client_secret: exchange.client_secret,
            sign_in: Some(flow_id),
            generation: next_gen,
            tokens: TokenPair {
                access_token,
                refresh_token,
                expires_at,
            },
            active: true,
            ended: None,
        };

        if let Err(why) = self.proxy.publish(record, replaced).await {
            let left =
                "The provider can still keep your consent: end it on the provider's own page.";
            let (code, why) = match why {
                Unpublished::SignedOut { held: true } => (
                    FlowError::AccountChanged,
                    "sign-in changed. The new access can be revoked with the ended sign-in."
                        .to_owned(),
                ),
                Unpublished::SignedOut { held: false } => (
                    FlowError::AccountChanged,
                    format!("sign-in changed. {left}"),
                ),
                Unpublished::Disconnected => (
                    FlowError::ConnectionChanged,
                    format!("connection changed. {left}"),
                ),
                // Only the kind: a parse error may quote the file.
                Unpublished::NotSaved(error) => {
                    (FlowError::NotSaved, format!("{}. {left}", error.kind()))
                }
            };
            let msg =
                self.record_diagnostic(&masker, &format!("failed to commit OAuth grant: {why}"));
            self.mark_failed(flow_id, code, &msg);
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

    fn mark_failed(&self, flow_id: Uuid, code: FlowError, message: &str) {
        let mut guard = self.flows.lock().expect("flows lock");
        if let Some(flow) = guard.get_mut(&flow_id) {
            flow.status = FlowStatus::Failed;
            flow.error = Some(message.to_owned());
            flow.error_code = Some(code);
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
    revocation_endpoint: Option<String>,
    redirect_uri: String,
    client_id: Option<String>,
    client_secret: Option<String>,
    code_verifier: Option<String>,
    code: String,
}

/// The revocation endpoint a provider offers, for a connection made in chat and one in `mcp.json`. Whatever the core may
/// not ask counts as not offered, because a sign-in works without it.
pub(super) async fn offered_revocation(
    upstream_url: &str,
    offered: &Value,
    resolver: &dyn DnsResolver,
) -> Option<String> {
    let text = offered.as_str()?;
    endpoint(text).ok()?;
    check_oauth_endpoint(upstream_url, text, resolver)
        .await
        .ok()?;
    Some(text.to_owned())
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
