//! Local loopback MCP OAuth proxy (`127.0.0.1:0`).
//! Hands engines only a route+agent-scoped HMAC bearer and local proxy URL, injects the real
//! upstream OAuth token, shares a refresh before expiry or on `401` per grant generation,
//! never returns `401` to the engine, and stops routes immediately on disable or sign-out.

use std::collections::HashMap;
use std::io;
use std::net::SocketAddr;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::Router;
use axum::body::{Body, Bytes};
use axum::extract::{Path, State};
use axum::http::{HeaderMap, HeaderName, HeaderValue, Method, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::any;
use axum::serve::ListenerExt;
use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use hmac::{Hmac, KeyInit, Mac};
use serde_json::{Value, json};
use subtle::ConstantTimeEq as _;
use tokio::net::TcpListener;
use tokio::sync::{Mutex as AsyncMutex, OwnedMutexGuard};

use super::redact::SecretMasker;
use super::replay::{Budget, Replay};
use super::ssrf::{DnsResolver, SsrfError, SystemDnsResolver, check_oauth_endpoint, pinned_client};
use super::store::{GrantId, GrantKey, GrantRecord, GrantStore, TokenPair};
use crate::panics;

const UPSTREAM_CONNECT_TIMEOUT: Duration = Duration::from_secs(60);
const MAX_READY_BYTES: usize = 64 * 1024;

/// Scoped proxy credentials handed to an engine session instead of raw OAuth tokens.
pub struct ProxyRouteGrant {
    pub proxy_url: String,
    pub bearer: String,
    pub masks: Arc<SecretMasker>,
}

/// Whoever needs both locks takes `turn` first. Sign-out takes only `pub_lock`, which nobody holds during a request to
/// the provider, so it never waits for one.
struct GrantCoordinator {
    pub_lock: AsyncMutex<GrantLiveState>,
    /// Held by the one refresh or sign-in that may ask the provider for this account's tokens.
    turn: Arc<AsyncMutex<()>>,
    /// Refreshes that failed for a while: requests that waited for one share its outcome.
    outages: AtomicU64,
}

struct GrantLiveState {
    record: GrantRecord,
    /// The generation the last sign-in or sign-out left. Only refreshes made the later ones, so a sign-in that began at
    /// one of them may still replace the grant. Flows end with the process, so this needs no place in the grant file.
    signed_in: u64,
    issued_at: Option<i64>,
    active: bool,
    bearers: Vec<(std::sync::Weak<SecretMasker>, String)>,
}

impl GrantLiveState {
    /// Hides the secrets of `record` from every open session.
    fn mask(&self, record: &GrantRecord) {
        for masks in self.bearers.iter().filter_map(|(weak, _)| weak.upgrade()) {
            mask_grant(&masks, record);
        }
    }

    /// Replaces the copy in memory with a stored grant that differs from it.
    fn adopt(&mut self, stored: GrantRecord) {
        self.mask(&stored);
        if stored.generation != self.record.generation {
            self.signed_in = stored.generation;
        }
        self.issued_at = None;
        self.record = stored;
    }

    fn renewal_due(&self, now: i64) -> bool {
        let tokens = &self.record.tokens;
        let Some(expiry) = tokens.expires_at else {
            return false;
        };
        let remaining = expiry.saturating_sub(now);
        remaining <= 0
            || (remaining <= UPSTREAM_CONNECT_TIMEOUT.as_secs() as i64
                && self
                    .issued_at
                    .is_none_or(|start| remaining <= now.saturating_sub(start))
                && tokens
                    .refresh_token
                    .as_ref()
                    .is_some_and(|token| !token.is_empty())
                && self.record.token_endpoint.is_some())
    }
}

enum RefreshError {
    /// The grant cannot be renewed any more: the person signs in again.
    Refused(String),
    /// The provider was not asked or did not decide. The grant stays, and a later request asks again.
    Temporary(String),
}

impl From<String> for RefreshError {
    fn from(message: String) -> Self {
        Self::Refused(message)
    }
}

type RefreshResult = Result<u64, RefreshError>;

pub struct McpOAuthProxy {
    store: Arc<GrantStore>,
    hmac_key: [u8; 32],
    bound_addr: Mutex<Option<SocketAddr>>,
    grants: Mutex<HashMap<GrantId, Arc<GrantCoordinator>>>,
    resolver: Arc<dyn DnsResolver>,
    last_diagnostic: Mutex<Option<String>>,
    http: reqwest::Client,
    budget: Budget,
    /// Tells a test that a refresh or sign-in found the turn taken.
    #[cfg(test)]
    pub(super) queued: tokio::sync::Notify,
}

impl McpOAuthProxy {
    pub fn new(store: Arc<GrantStore>) -> Self {
        Self::with_resolver(store, Arc::new(SystemDnsResolver))
    }

    pub fn with_resolver(store: Arc<GrantStore>, resolver: Arc<dyn DnsResolver>) -> Self {
        let mut hmac_key = [0u8; 32];
        getrandom::fill(&mut hmac_key).expect("OS randomness for MCP proxy HMAC key");
        let http = crate::http_client::builder()
            .no_proxy()
            .connect_timeout(UPSTREAM_CONNECT_TIMEOUT)
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .expect("MCP proxy reqwest client");
        Self {
            store,
            hmac_key,
            bound_addr: Mutex::new(None),
            grants: Mutex::new(HashMap::new()),
            resolver,
            last_diagnostic: Mutex::new(None),
            budget: Budget::new(),
            http,
            #[cfg(test)]
            queued: tokio::sync::Notify::new(),
        }
    }

    /// Returns the most recent redacted error diagnostic formatted by the proxy.
    pub fn last_diagnostic(&self) -> Option<String> {
        self.last_diagnostic.lock().expect("diag lock").clone()
    }

    /// Returns the local loopback address once started.
    pub fn bound_addr(&self) -> Option<SocketAddr> {
        *self.bound_addr.lock().expect("addr lock")
    }

    /// Binds an ephemeral `127.0.0.1:0` listener and spawns the proxy server task.
    pub async fn start(self: &Arc<Self>) -> io::Result<SocketAddr> {
        if let Some(addr) = self.bound_addr() {
            return Ok(addr);
        }
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let addr = listener.local_addr()?;
        let listener = listener.tap_io(|stream| {
            let _ = stream.set_nodelay(true);
        });
        *self.bound_addr.lock().expect("addr lock") = Some(addr);
        let router = self.router();
        panics::spawn("MCP sign-in proxy", async move {
            if let Err(err) = axum::serve(listener, router).await {
                eprintln!("lina-core: mcp oauth proxy stopped: {err}");
            }
        });
        Ok(addr)
    }

    pub fn router(self: &Arc<Self>) -> Router {
        Router::new()
            .route("/mcp/{grant_id}", any(handle_proxy_request))
            .fallback(|| async { StatusCode::FORBIDDEN })
            .with_state(Arc::clone(self))
    }

    async fn take_turn(&self, coord: &GrantCoordinator) -> OwnedMutexGuard<()> {
        #[cfg(test)]
        if coord.turn.try_lock().is_err() {
            self.queued.notify_one();
        }
        Arc::clone(&coord.turn).lock_owned().await
    }

    /// The generation a sign-in that begins now may replace. It is higher in memory than in the store after a sign-out
    /// that could not be written.
    pub(super) async fn generation(&self, grant_id: GrantId, key: &GrantKey) -> io::Result<u64> {
        let live = self
            .grants
            .lock()
            .expect("grants lock")
            .get(&grant_id)
            .cloned();
        let live = match live {
            Some(coord) => coord.pub_lock.lock().await.record.generation,
            None => 0,
        };
        let stored = self.store.get_by_key(key)?;
        Ok(stored.map_or(0, |r| r.generation).max(live))
    }

    /// Waits for the account's turn and returns it with the grant that is stored then and the generation to replace.
    /// Fails if anything but a refresh changed the grant since the sign-in began at generation `previous`. The caller
    /// keeps the turn until it has published its grant or failed.
    pub(super) async fn begin_sign_in(
        &self,
        grant_id: GrantId,
        key: &GrantKey,
        previous: u64,
    ) -> io::Result<(OwnedMutexGuard<()>, Option<GrantRecord>, u64)> {
        let known = self
            .store
            .known(grant_id)?
            .filter(|record| record.key == *key)
            .ok_or_else(|| io::Error::other("account changed"))?;
        let coord = self.coordinator_for(&known);
        let turn = self.take_turn(&coord).await;
        let state = coord.pub_lock.lock().await;
        let stored = self.store.get_by_key(key)?;
        let generation = stored
            .as_ref()
            .map_or(0, |r| r.generation)
            .max(state.record.generation);
        let only_refreshed = state.record.generation == generation
            && (state.signed_in..=generation).contains(&previous);
        if generation != previous && !only_refreshed {
            return Err(io::Error::other("account changed"));
        }
        Ok((turn, stored, generation))
    }

    /// Stores a sign-in's grant and makes it the live one. The caller holds the account's turn.
    pub(super) async fn publish(&self, record: GrantRecord, previous: u64) -> io::Result<()> {
        let coord = self.coordinator_for(&record);
        let mut state = coord.pub_lock.lock().await;
        let current = self.store.get_by_key(&record.key)?;
        let generation = current
            .map_or(0, |r| r.generation)
            .max(state.record.generation);
        if generation != previous || !self.store.enabled(&record).await {
            return Err(io::Error::other("sign-in changed"));
        }
        state.active = false;
        state.bearers.clear();
        self.store.commit(&record)?;

        state.issued_at = Some(now_epoch_secs());
        state.signed_in = record.generation;
        state.record = record;
        state.active = true;
        Ok(())
    }

    pub async fn issue_session_route_async(
        &self,
        record: &GrantRecord,
    ) -> Result<ProxyRouteGrant, String> {
        if !record.active || record.tokens.access_token.is_empty() {
            return Err("MCP OAuth grant is inactive or signed out".to_owned());
        }
        let addr = self
            .bound_addr()
            .ok_or_else(|| "MCP OAuth proxy listener is not started".to_owned())?;
        let masks = Arc::new(SecretMasker::new());
        mask_grant(&masks, record);
        let coord = self.coordinator_for(record);

        let mut nonce = [0u8; 16];
        getrandom::fill(&mut nonce).expect("OS randomness for route nonce");
        let bearer = self.mint_bearer(record.grant_id, &record.key, &nonce);
        masks.register(&bearer);

        {
            let mut state = coord.pub_lock.lock().await;
            if !state.active
                || state.record != *record
                || self.store.get_by_key(&record.key).ok().flatten().as_ref() != Some(record)
                || !self.store.enabled(record).await
            {
                return Err("sign in again".into());
            }
            state.bearers.retain(|(weak, _)| weak.strong_count() > 0);
            state.bearers.push((Arc::downgrade(&masks), bearer.clone()));
        }
        Ok(ProxyRouteGrant {
            masks,
            proxy_url: format!("http://{addr}/mcp/{}", record.grant_id),
            bearer,
        })
    }

    /// Immediately invalidates a grant in memory and revokes it on disk.
    /// Any in-flight token refresh that completes later will see `active == false` and discard its result.
    pub async fn revoke_grant(&self, grant_id: GrantId) -> io::Result<bool> {
        let live = self
            .grants
            .lock()
            .expect("grants lock")
            .get(&grant_id)
            .cloned();
        // A live grant is closed even if its file cannot be read.
        let coord = match live {
            Some(coord) => coord,
            None => match self.store.known(grant_id)? {
                Some(known) => self.coordinator_for(&known),
                None => return Ok(false),
            },
        };
        let mut state = coord.pub_lock.lock().await;
        state.active = false;
        state.record.active = false;
        state.record.client_secret = None;
        // The file may be ahead of memory. If it cannot be read, memory alone counts.
        let stored = self.store.get_by_id(grant_id).ok().flatten();
        let stored = stored.map_or(0, |r| r.generation);
        state.record.generation = state.record.generation.max(stored).saturating_add(1);
        state.signed_in = state.record.generation;
        state.record.tokens = TokenPair {
            access_token: String::new(),
            refresh_token: None,
            expires_at: None,
        };
        state.bearers.clear();
        self.store.revoke(grant_id)
    }

    fn coordinator_for(&self, record: &GrantRecord) -> Arc<GrantCoordinator> {
        let mut guard = self.grants.lock().expect("grants lock");
        Arc::clone(guard.entry(record.grant_id).or_insert_with(|| {
            Arc::new(GrantCoordinator {
                turn: Arc::new(AsyncMutex::new(())),
                outages: AtomicU64::new(0),
                pub_lock: AsyncMutex::new(GrantLiveState {
                    record: record.clone(),
                    signed_in: record.generation,
                    issued_at: None,
                    active: record.active,
                    bearers: Vec::new(),
                }),
            })
        }))
    }

    fn mint_bearer(&self, grant_id: GrantId, key: &GrantKey, nonce: &[u8; 16]) -> String {
        let mut mac = Hmac::<sha2::Sha256>::new_from_slice(&self.hmac_key)
            .expect("HMAC accepts any key length");
        mac.update(grant_id.as_bytes());
        mac.update(b"\0");
        mac.update(key.agent.as_bytes());
        mac.update(b"\0");
        mac.update(key.route.as_bytes());
        mac.update(b"\0");
        mac.update(key.account.as_bytes());
        mac.update(b"\0");
        mac.update(nonce);
        let tag = mac.finalize().into_bytes();
        format!(
            "lina_mcp_{}.{}",
            URL_SAFE_NO_PAD.encode(nonce),
            URL_SAFE_NO_PAD.encode(tag)
        )
    }

    fn check_host(&self, headers: &HeaderMap) -> bool {
        let Some(raw) = headers.get(header::HOST).and_then(|v| v.to_str().ok()) else {
            return false;
        };
        let host = raw.trim().to_ascii_lowercase();
        let Some(bound) = self.bound_addr() else {
            return false;
        };
        let port = bound.port();
        host == format!("127.0.0.1:{port}")
            || host == format!("localhost:{port}")
            || host == format!("[::1]:{port}")
            || (port == 80 && (host == "127.0.0.1" || host == "localhost" || host == "[::1]"))
    }

    fn record_diagnostic(&self, raw: &str) -> String {
        let masked = crate::permissions::redact::stored(raw);
        *self.last_diagnostic.lock().expect("diag lock") = Some(masked.clone());
        eprintln!("lina-core: mcp oauth proxy: {masked}");
        masked
    }

    async fn refresh_coalesced(
        self: &Arc<Self>,
        coord: &Arc<GrantCoordinator>,
        grant_id: GrantId,
        expected_gen: u64,
    ) -> RefreshResult {
        let outages = coord.outages.load(Ordering::SeqCst);
        // Outside the task: a request that is gone before its turn leaves the line and asks for nothing.
        let turn = self.take_turn(coord).await;
        if coord.outages.load(Ordering::SeqCst) != outages {
            return Err(RefreshError::Temporary("token refresh just failed".into()));
        }
        let (proxy, coord) = (Arc::clone(self), Arc::clone(coord));
        // Its own task: the provider may already have replaced the refresh token when the caller goes away.
        tokio::spawn(async move {
            let _turn = turn;
            let result = proxy
                .run_single_refresh(&coord, grant_id, expected_gen)
                .await;
            match &result {
                Ok(_) => {}
                Err(RefreshError::Temporary(_)) => {
                    coord.outages.fetch_add(1, Ordering::SeqCst);
                }
                Err(RefreshError::Refused(_)) => {
                    let mut state = coord.pub_lock.lock().await;
                    if state.record.generation <= expected_gen {
                        state.active = false;
                        state.bearers.clear();
                    }
                }
            }
            result
        })
        .await
        .expect("MCP token refresh task")
    }

    async fn run_single_refresh(
        &self,
        coord: &GrantCoordinator,
        grant_id: GrantId,
        expected_gen: u64,
    ) -> RefreshResult {
        let snapshot = {
            let unusable =
                || RefreshResult::Err("grant is signed out or disabled".to_owned().into());
            let mut state = coord.pub_lock.lock().await;
            if !state.active {
                return unusable();
            }
            // Only the kind: a parse error may quote the file.
            let stored = self.store.get_by_key(&state.record.key).map_err(|e| {
                RefreshError::Temporary(self.record_diagnostic(&format!(
                    "stored OAuth grant {grant_id} cannot be read: {}",
                    e.kind()
                )))
            })?;
            let Some(stored) = stored.filter(|record| record.active) else {
                return unusable();
            };
            if !self.store.enabled(&stored).await {
                return unusable();
            }
            if state.record != stored {
                state.adopt(stored);
            }
            if state.record.generation > expected_gen {
                return Ok(state.record.generation);
            }
            state.record.clone()
        };

        let token_endpoint = snapshot.token_endpoint.as_deref().ok_or_else(|| {
            self.record_diagnostic(&format!(
                "no token_endpoint configured for account {}",
                snapshot.key.account
            ))
        })?;
        let refresh_token = snapshot
            .tokens
            .refresh_token
            .as_deref()
            .filter(|t| !t.is_empty())
            .ok_or_else(|| {
                self.record_diagnostic(&format!(
                    "no refresh_token available for account {}; sign-in required",
                    snapshot.key.account
                ))
            })?;

        let validated = check_oauth_endpoint(
            &snapshot.upstream_url,
            token_endpoint,
            self.resolver.as_ref(),
        )
        .await
        .map_err(|e| {
            let message = self.record_diagnostic(&format!("token refresh blocked: {e}"));
            match e {
                SsrfError::DnsFailed { .. } | SsrfError::EmptyResolution(_) => {
                    RefreshError::Temporary(message)
                }
                _ => RefreshError::Refused(message),
            }
        })?;
        let client = pinned_client(&validated)
            .map_err(|e| self.record_diagnostic(&format!("token refresh client error: {e}")))?;

        let mut form = vec![
            ("grant_type", "refresh_token".to_owned()),
            ("refresh_token", refresh_token.to_owned()),
        ];
        if let Some(cid) = snapshot.client_id.as_deref() {
            form.push(("client_id", cid.to_owned()));
        }
        if let Some(csec) = snapshot.client_secret.as_deref() {
            form.push(("client_secret", csec.to_owned()));
        }

        self.store.check_writable(&snapshot).map_err(|e| {
            RefreshError::Temporary(self.record_diagnostic(&format!(
                "token refresh not started, OAuth grant {grant_id} cannot be stored: {e}"
            )))
        })?;
        let unreachable = |e: reqwest::Error| {
            RefreshError::Temporary(
                self.record_diagnostic(&format!("token refresh request failed: {e}")),
            )
        };
        let resp = client
            .post(validated.url)
            .form(&form)
            .send()
            .await
            .map_err(unreachable)?;

        let status = resp.status();
        let body_text = match resp.text().await {
            Ok(text) => text,
            // The new tokens did not arrive. A refusal is one by its status, however much of its body did.
            Err(e) if status.is_success() => return Err(unreachable(e)),
            Err(_) => String::new(),
        };

        let parsed: Option<Value> = serde_json::from_str(&body_text).ok();
        if let Some(val) = &parsed {
            let state = coord.pub_lock.lock().await;
            for mask in state.bearers.iter().filter_map(|(weak, _)| weak.upgrade()) {
                mask.register_opt(val.get("access_token").and_then(Value::as_str));
                mask.register_opt(val.get("refresh_token").and_then(Value::as_str));
            }
        }

        if !status.is_success() {
            let message = self.record_diagnostic(&format!("token refresh returned {status}"));
            let refused = parsed.is_some_and(|val| val["error"] == "invalid_grant");
            let busy = status.is_server_error()
                || matches!(
                    status,
                    StatusCode::TOO_MANY_REQUESTS | StatusCode::REQUEST_TIMEOUT
                );
            return Err(if busy && !refused {
                RefreshError::Temporary(message)
            } else {
                RefreshError::Refused(message)
            });
        }

        let val =
            parsed.ok_or_else(|| self.record_diagnostic("token refresh returned invalid JSON"))?;
        let new_access = val
            .get("access_token")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| self.record_diagnostic("token refresh response missing access_token"))?
            .to_owned();
        let new_refresh = val
            .get("refresh_token")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .or_else(|| snapshot.tokens.refresh_token.clone());
        let issued_at = now_epoch_secs();
        let expires_at = val
            .get("expires_in")
            .and_then(Value::as_i64)
            .map(|secs| issued_at.saturating_add(secs));

        if expires_at.is_some_and(|expiry| expiry <= now_epoch_secs()) {
            return Err(self
                .record_diagnostic("token refresh returned an expired token")
                .into());
        }
        let mut state = coord.pub_lock.lock().await;
        if !state.active
            || state.record.generation != snapshot.generation
            || !self.store.enabled(&state.record).await
        {
            return Err(self
                .record_diagnostic(
                    "grant was signed out or rotated during refresh; discarding stale tokens",
                )
                .into());
        }

        let mut updated = state.record.clone();
        updated.generation = snapshot.generation.saturating_add(1);
        updated.tokens = TokenPair {
            access_token: new_access,
            refresh_token: new_refresh,
            expires_at,
        };

        if let Err(err) = self.store.commit(&updated) {
            state.active = false;
            return Err(self
                .record_diagnostic(&format!(
                    "failed to commit refreshed OAuth grant {grant_id}: {err}"
                ))
                .into());
        }

        // Also a session that opened after the answer came.
        state.mask(&updated);
        state.issued_at = Some(issued_at);
        state.record = updated;
        Ok(state.record.generation)
    }

    async fn forward_once(
        &self,
        method: &Method,
        record: &GrantRecord,
        incoming_headers: &HeaderMap,
        body: &Replay,
    ) -> Result<reqwest::Response, String> {
        let mut req = self.http.request(method.clone(), &record.upstream_url);
        let config = self
            .store
            .active_config(record)
            .await
            .ok_or("grant is signed out or disabled")?;
        if let Some(extra) = config["headers"].as_object() {
            for (name, value) in extra {
                if let Ok(header) = HeaderName::from_bytes(name.as_bytes())
                    && !is_proxy_managed_header(&header)
                    && header != "mcp-protocol-version"
                    && !incoming_headers.contains_key(&header)
                    && let Some(value) = value.as_str()
                {
                    req = req.header(header, value);
                }
            }
        }
        for (name, value) in incoming_headers {
            if is_proxy_managed_header(name) {
                continue;
            }
            req = req.header(name, value);
        }
        req = req.header(header::ACCEPT_ENCODING, "identity");
        req = req.header(
            header::AUTHORIZATION,
            format!("Bearer {}", record.tokens.access_token),
        );
        body.attach(req)
            .send()
            .await
            .map_err(|e| self.record_diagnostic(&format!("upstream MCP request failed: {e}")))
    }
}

async fn handle_proxy_request(
    State(proxy): State<Arc<McpOAuthProxy>>,
    Path(grant_id_raw): Path<String>,
    method: Method,
    headers: HeaderMap,
    body: Body,
) -> Response {
    if !proxy.check_host(&headers) {
        return StatusCode::FORBIDDEN.into_response();
    }

    let Ok(grant_id) = grant_id_raw.parse::<GrantId>() else {
        return StatusCode::FORBIDDEN.into_response();
    };
    let Some(coord) = proxy
        .grants
        .lock()
        .expect("grants lock")
        .get(&grant_id)
        .cloned()
    else {
        return StatusCode::FORBIDDEN.into_response();
    };

    let Some(presented) = extract_bearer(&headers) else {
        return StatusCode::FORBIDDEN.into_response();
    };
    let authorize = async || {
        let mut state = coord.pub_lock.lock().await;
        if !proxy.store.enabled(&state.record).await {
            state.bearers.clear();
            return None;
        }
        if !state.active || state.record.tokens.access_token.is_empty() {
            return None;
        }
        let masks = state.bearers.iter().find_map(|(weak, expected)| {
            bool::from(presented.as_bytes().ct_eq(expected.as_bytes()))
                .then(|| weak.upgrade())
                .flatten()
        })?;
        Some((
            state.record.clone(),
            masks,
            state.renewal_due(now_epoch_secs()),
        ))
    };
    if authorize().await.is_none() {
        return StatusCode::FORBIDDEN.into_response();
    }
    let body = match Replay::receive(body, &proxy.budget).await {
        Ok(body) => body,
        Err(status) => return status.into_response(),
    };
    let Some((mut record, masks, mut renew)) = authorize().await else {
        return StatusCode::FORBIDDEN.into_response();
    };
    let changed = || json_rpc_error(&body, -32001, "MCP OAuth grant is no longer current");
    let mut rejected = false;
    let resp = loop {
        if renew {
            match proxy
                .refresh_coalesced(&coord, grant_id, record.generation)
                .await
            {
                Ok(_) => {}
                Err(RefreshError::Refused(err)) => {
                    let msg = format!(
                        "MCP OAuth authentication failed for account '{}'; sign-in required ({err})",
                        record.key.account
                    );
                    return json_rpc_error(&body, -32001, &masks.mask(&msg));
                }
                // Renewed ahead of its expiry: the access token still works.
                Err(RefreshError::Temporary(_))
                    if !rejected
                        && record
                            .tokens
                            .expires_at
                            .is_some_and(|at| at > now_epoch_secs()) =>
                {
                    renew = false;
                }
                Err(RefreshError::Temporary(err)) => {
                    // A sign-in or sign-out ended this session meanwhile, so trying again does not help.
                    if authorize().await.is_none() {
                        return changed();
                    }
                    let msg = format!(
                        "MCP OAuth access for account '{}' could not be renewed right now; try again later ({err})",
                        record.key.account
                    );
                    return json_rpc_error(&body, -32002, &masks.mask(&msg));
                }
            }
            let Some((current, _, _)) = authorize().await else {
                return changed();
            };
            record = current;
        }
        let response = match proxy.forward_once(&method, &record, &headers, &body).await {
            Ok(r) => r,
            Err(msg) => return json_rpc_error(&body, -32002, &msg),
        };
        if response.status() != StatusCode::UNAUTHORIZED {
            break response;
        }
        if renew {
            return json_rpc_error(
                &body,
                -32001,
                "MCP OAuth authentication rejected after refresh; sign-in required",
            );
        }
        renew = true;
        rejected = true;
    };
    let grant = ResponseGrant {
        coord,
        store: Arc::clone(&proxy.store),
        session: Arc::downgrade(&masks),
    };
    if !grant.current().await {
        return changed();
    }
    relay_upstream_response(resp, &masks, grant)
}

fn mask_grant(masks: &SecretMasker, record: &GrantRecord) {
    masks.register(&record.tokens.access_token);
    masks.register_opt(record.tokens.refresh_token.as_deref());
    masks.register_opt(record.client_secret.as_deref());
}

struct ResponseGrant {
    coord: Arc<GrantCoordinator>,
    store: Arc<GrantStore>,
    session: std::sync::Weak<SecretMasker>,
}

impl ResponseGrant {
    async fn current(&self) -> bool {
        let state = self.coord.pub_lock.lock().await;
        state.active
            && state
                .bearers
                .iter()
                .any(|(session, _)| session.ptr_eq(&self.session))
            && self.store.enabled(&state.record).await
    }
}

fn relay_upstream_response(
    resp: reqwest::Response,
    masker: &SecretMasker,
    grant: ResponseGrant,
) -> Response {
    if resp
        .headers()
        .get_all(header::CONTENT_ENCODING)
        .iter()
        .any(|value| !value.as_bytes().eq_ignore_ascii_case(b"identity"))
    {
        return StatusCode::BAD_GATEWAY.into_response();
    }
    let status = resp.status();
    let mut out = Response::builder().status(status);
    for name in [
        "content-type",
        "mcp-session-id",
        "mcp-protocol-version",
        "retry-after",
    ] {
        if let Some(v) = resp.headers().get(name).and_then(|v| v.to_str().ok()) {
            out = out.header(
                name,
                crate::permissions::redact::exact(&masker.variants(), v),
            );
        }
    }
    let variants = masker.variants();
    let mask = crate::permissions::redact::Exact::new(variants.iter().map(String::as_str));
    let stream = futures_util::stream::try_unfold(
        (resp, false, true, mask, grant),
        move |(mut response, done, first, mut current, grant)| async move {
            if done {
                return Ok::<_, io::Error>(None);
            }
            let mut bytes = Vec::new();
            let mut done = false;
            let deadline = tokio::time::Instant::now() + Duration::from_millis(1);
            while bytes.len() < MAX_READY_BYTES {
                let chunk = if bytes.is_empty() {
                    response.chunk().await
                } else if first {
                    break;
                } else {
                    tokio::select! {
                        biased;
                        _ = tokio::time::sleep_until(deadline) => break,
                        chunk = response.chunk() => chunk,
                    }
                };
                match chunk.map_err(|_| io::Error::other("MCP read failed"))? {
                    Some(chunk) => bytes.extend(current.push(&chunk)),
                    None => {
                        done = true;
                        bytes.extend(current.end());
                        break;
                    }
                }
            }
            if bytes.is_empty() && done {
                return Ok(None);
            }
            if !grant.current().await {
                return Err(io::Error::other("MCP OAuth grant changed during read"));
            }
            Ok(Some((
                Bytes::from(bytes),
                (response, done, false, current, grant),
            )))
        },
    );
    out.body(axum::body::Body::from_stream(stream)).unwrap()
}

fn json_rpc_error(request_body: &Replay, code: i64, message: &str) -> Response {
    let id = request_body.request_id_from_first_block();
    let payload = json!({
        "jsonrpc": "2.0",
        "id": id,
        "error": {
            "code": code,
            "message": message,
        }
    });
    (
        StatusCode::OK,
        [(
            header::CONTENT_TYPE,
            HeaderValue::from_static("application/json"),
        )],
        serde_json::to_string(&payload).unwrap_or_default(),
    )
        .into_response()
}

fn extract_bearer(headers: &HeaderMap) -> Option<&str> {
    let raw = headers.get(header::AUTHORIZATION)?.to_str().ok()?;
    let (scheme, token) = raw.split_once(' ')?;
    if scheme.eq_ignore_ascii_case("bearer") && !token.is_empty() {
        Some(token.trim())
    } else {
        None
    }
}

fn is_proxy_managed_header(name: &HeaderName) -> bool {
    matches!(
        name.as_str(),
        "host"
            | "accept-encoding"
            | "authorization"
            | "connection"
            | "keep-alive"
            | "proxy-authenticate"
            | "proxy-authorization"
            | "te"
            | "trailers"
            | "transfer-encoding"
            | "upgrade"
            | "content-length"
    )
}

fn now_epoch_secs() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| i64::try_from(d.as_secs()).unwrap_or(i64::MAX))
        .unwrap_or(0)
}
