//! Local loopback MCP OAuth proxy (`127.0.0.1:0`).
//! Hands engines only a route+agent-scoped HMAC bearer and local proxy URL, injects the real
//! upstream OAuth token, shares a refresh before expiry or on `401` per grant generation,
//! never returns `401` to the engine, and stops routes immediately on disable or sign-out.

use std::collections::{BTreeSet, HashMap, HashSet};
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
use futures_util::future::join_all;
use hmac::{Hmac, KeyInit, Mac};
use serde_json::{Value, json};
use subtle::ConstantTimeEq as _;
use tokio::net::TcpListener;
use tokio::sync::{Mutex as AsyncMutex, OwnedMutexGuard};
use uuid::Uuid;

use super::ending::{Revocation, Revoked};
use super::held::{Held, OldAccess};
use super::redact::SecretMasker;
use super::replay::{Budget, Replay};
use super::revocation;
use super::ssrf::{DnsResolver, SsrfError, SystemDnsResolver, check_oauth_endpoint, pinned_client};
use super::store::{GrantId, GrantKey, GrantRecord, GrantStore, TokenPair};
use super::trial;
use crate::crypto::domain::Domain;
use crate::panics;

const UPSTREAM_CONNECT_TIMEOUT: Duration = Duration::from_secs(60);
const MAX_READY_BYTES: usize = 64 * 1024;
const NOT_ENABLED: &str = "the server is switched off or its entry cannot be read";

/// Scoped proxy credentials handed to an engine session instead of raw OAuth tokens.
pub struct ProxyRouteGrant {
    pub proxy_url: String,
    pub bearer: String,
    pub masks: Arc<SecretMasker>,
}

/// Whoever needs both locks takes `turn` first. Sign-out takes only `pub_lock`, which nobody holds during a request to
/// the provider, so it never waits for one. A [`HeldSignIn`] keeps `pub_lock` only while a check is saved.
struct GrantCoordinator {
    pub_lock: Arc<AsyncMutex<GrantLiveState>>,
    /// Held by the one refresh or sign-in that may ask the provider for this account's tokens, or by a check or
    /// revocation of the old ones. Whoever needs those of several accounts takes them in the order of the grants' IDs.
    turn: Arc<AsyncMutex<()>>,
    /// Refreshes that failed for a while: requests that waited for one share its outcome.
    outages: AtomicU64,
}

/// The sign-in a turn was given.
#[derive(Clone)]
pub(crate) struct SignIn {
    pub(crate) proxy: Arc<McpOAuthProxy>,
    pub(crate) grant_id: GrantId,
    pub(crate) id: Option<Uuid>,
}

impl SignIn {
    /// Keeps the account as it is until the result is dropped: no one signs it in or out meanwhile. None when the
    /// account was signed in to again since.
    pub(crate) async fn hold(&self) -> Option<HeldSignIn> {
        let coord = self
            .proxy
            .grants
            .lock()
            .expect("grants lock")
            .get(&self.grant_id)
            .cloned()?;
        let state = Arc::clone(&coord.pub_lock).lock_owned().await;
        (state.record.sign_in == self.id).then_some(HeldSignIn(state))
    }
}

/// A sign-in that nothing changes while this is held.
pub(crate) struct HeldSignIn(OwnedMutexGuard<GrantLiveState>);

impl HeldSignIn {
    /// Whether the account is still signed in.
    pub(crate) fn active(&self) -> bool {
        self.0.active
    }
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
    /// Closes the route at once. A sign-in or refresh that is still running finds a later generation than `stored`, the
    /// one of the grant's file, and publishes nothing.
    fn close(&mut self, stored: u64) {
        self.active = false;
        self.record.active = false;
        self.record.client_secret = None;
        self.record.generation = self.record.generation.max(stored).saturating_add(1);
        self.signed_in = self.record.generation;
        self.record.tokens = TokenPair {
            access_token: String::new(),
            refresh_token: None,
            expires_at: None,
        };
        self.bearers.clear();
    }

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

/// Why a sign-in did not go on or was not stored.
#[derive(Debug)]
pub(super) enum Unpublished {
    /// The account was signed in to or out of meanwhile. `held` says that the core holds the new tokens beside the old
    /// access, and the owner can have them revoked.
    SignedOut {
        held: bool,
    },
    /// The server is not on the agent's list any more, or its entry changed.
    Disconnected,
    NotSaved(io::Error),
}

/// What became of the owner's wish to revoke the old access of an ending.
pub(crate) enum Revoking {
    /// Each sign-in the provider was asked about has its answer.
    Done,
    /// It could end a sign-in made since, so the provider was asked for nothing.
    MadeAgain,
    /// The core holds nothing to revoke.
    Nothing,
}

type RefreshResult = Result<u64, RefreshError>;

enum RefreshError {
    /// The grant cannot be renewed any more: the person signs in again.
    Refused(String),
    /// The provider was not asked or did not decide. The grant stays, and a later request asks again.
    Temporary(String),
}

/// Whether the provider refused the refresh token or the client, rather than failed to decide. OAuth does so with 400
/// or 401 (RFC 6749, section 5.2). Some providers send the same error with 403, and GitHub sends its own with 200.
/// `invalid_grant` is a refusal with every status.
fn refuses(status: StatusCode, reply: Option<&Value>) -> bool {
    let error = reply.and_then(|reply| reply["error"].as_str());
    matches!(status, StatusCode::BAD_REQUEST | StatusCode::UNAUTHORIZED)
        || error == Some("invalid_grant")
        || !status.is_server_error()
            && matches!(
                error,
                Some("invalid_client" | "unauthorized_client" | "bad_refresh_token")
            )
}

pub struct McpOAuthProxy {
    store: Arc<GrantStore>,
    hmac_key: [u8; 32],
    bound_addr: Mutex<Option<SocketAddr>>,
    grants: Mutex<HashMap<GrantId, Arc<GrantCoordinator>>>,
    resolver: Arc<dyn DnsResolver>,
    last_diagnostic: Mutex<Option<String>>,
    http: reqwest::Client,
    budget: Budget,
    held: Arc<Held>,
    /// Tells a test that a refresh or sign-in found the turn taken.
    #[cfg(test)]
    pub(super) queued: tokio::sync::Notify,
    /// Tells a test that a check has ended and what it found is stored.
    #[cfg(test)]
    pub(super) checked: tokio::sync::Notify,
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
            held: Arc::default(),
            http,
            #[cfg(test)]
            queued: tokio::sync::Notify::new(),
            #[cfg(test)]
            checked: tokio::sync::Notify::new(),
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
    ) -> Result<(OwnedMutexGuard<()>, Option<GrantRecord>, u64), Unpublished> {
        let known = self
            .store
            .known(grant_id)
            .map_err(Unpublished::NotSaved)?
            .filter(|record| record.key == *key)
            .ok_or(Unpublished::SignedOut { held: false })?;
        let coord = self.coordinator_for(&known);
        let turn = self.take_turn(&coord).await;
        let state = coord.pub_lock.lock().await;
        let stored = self.store.get_by_key(key).map_err(Unpublished::NotSaved)?;
        let generation = stored
            .as_ref()
            .map_or(0, |r| r.generation)
            .max(state.record.generation);
        let only_refreshed = state.record.generation == generation
            && (state.signed_in..=generation).contains(&previous);
        if generation != previous && !only_refreshed {
            return Err(Unpublished::SignedOut { held: false });
        }
        Ok((turn, stored, generation))
    }

    /// Stores a sign-in's grant and makes it the live one. The caller holds the account's turn.
    pub(super) async fn publish(
        &self,
        record: GrantRecord,
        previous: u64,
    ) -> Result<(), Unpublished> {
        // Not from `record`: a live state made from it would count as a grant that is already there.
        let known = self
            .store
            .known(record.grant_id)
            .map_err(Unpublished::NotSaved)?
            .ok_or(Unpublished::SignedOut { held: false })?;
        let coord = self.coordinator_for(&known);
        let mut state = coord.pub_lock.lock().await;
        let current = self
            .store
            .get_by_key(&record.key)
            .map_err(Unpublished::NotSaved)?;
        let generation = current
            .as_ref()
            .map_or(0, |r| r.generation)
            .max(state.record.generation);
        if generation != previous {
            let held = self.keep_late(record);
            return Err(Unpublished::SignedOut { held });
        }
        if !self.store.enabled(&record).await {
            return Err(Unpublished::Disconnected);
        }
        state.active = false;
        state.bearers.clear();
        self.store.commit(&record).map_err(Unpublished::NotSaved)?;
        let before = current.and_then(|r| r.ended).map(|ended| ended.id);
        for other in self.held.signed_in(&record, before) {
            self.release(other);
        }

        state.issued_at = Some(now_epoch_secs());
        state.signed_in = record.generation;
        state.record = record;
        state.active = true;
        Ok(())
    }

    /// Holds the tokens of a sign-in that ended before they came with the old access of its grant. They never replace
    /// that access: another client can have got them. The caller holds the grant's `pub_lock` and its turn. Returns
    /// whether the owner can have them revoked.
    fn keep_late(&self, record: GrantRecord) -> bool {
        let grant_id = record.grant_id;
        let Some((ending, used)) = self.held.add_late(record.clone()) else {
            return false;
        };
        // An earlier answer of the provider was not about these.
        if let Err(error) = self.store.amend(ending, &used, |ended| ended.revoke = None) {
            not_stored("late sign-in", grant_id, &error);
        }
        self.mark_shared(ending, &record);
        // The old access beside it can have an address where this has none. Then this cannot be revoked.
        record.revocation_endpoint.is_some() && self.can_revoke(ending, grant_id)
    }

    /// Marks `ending`, which `late` just joined, if another grant is signed in as the same client.
    ///
    /// That grant is stored before [`Held::signed_in`] looks for its client, and `late` joined before this reads the
    /// store, so at least one of the two sees the other. A sign-out writes its file before it lifts the marks. If one
    /// did so since this began to read, what was read can be old, and it is read again.
    fn mark_shared(&self, ending: Uuid, late: &GrantRecord) {
        let left = loop {
            let sign_outs = self.held.sign_outs();
            let others: Option<HashSet<GrantId>> = match self.store.list_grants() {
                Ok(grants) => Some(
                    grants
                        .into_values()
                        .filter(|other| other.active && other.grant_id != late.grant_id)
                        .filter(|other| other.same_client(late))
                        .map(|other| other.grant_id)
                        .collect(),
                ),
                // Only the kind: a parse error may quote the file.
                Err(error) => {
                    eprintln!(
                        "lina-core: the late MCP sign-in {} cannot be revoked, the stored ones cannot be read: {}",
                        late.grant_id,
                        error.kind()
                    );
                    None
                }
            };
            if let Some(left) = self.held.shared(ending, others.as_ref(), sign_outs) {
                break left;
            }
        };
        for grant_id in left {
            self.release(grant_id);
        }
    }

    /// Drops the old access of a grant once neither a check nor a revocation is left for it.
    fn release(&self, grant_id: GrantId) {
        let stored = self.store.get_by_id(grant_id).ok().flatten();
        if let Some(ended) = stored.and_then(|r| r.ended)
            && !ended.can_check(true)
            && !ended.can_revoke(self.can_revoke(ended.id, grant_id))
        {
            self.held.forget(ended.id, grant_id);
        }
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
    /// It runs on a task of its own, so a caller that is gone meanwhile does not leave the tokens on disk.
    pub async fn revoke_grant(self: &Arc<Self>, grant_id: GrantId) -> io::Result<bool> {
        let (proxy, members) = (Arc::clone(self), BTreeSet::from([grant_id]));
        let ended = tokio::spawn(async move { proxy.end(members).await }).await;
        let mut ended = ended.map_err(|_| io::Error::other("the sign-out stopped"))?;
        let (_, written) = ended.pop().expect("one member has one result");
        Ok(written?.is_some())
    }

    /// Ends the sign-ins of all `members` and returns what is stored of each, None for an unknown one. Every route
    /// closes before the first file is written, and a file that cannot be written keeps none of the others from it.
    ///
    /// The locks of the members are taken in the order of their IDs, so two endings never wait for each other, and are
    /// all held until the last file is written and the old access is held, so no sign-in comes in between. Whoever holds
    /// the events lock must not call this: a read that is being saved takes that lock while it holds its grant's.
    ///
    /// The old access is held for a while and tried once, on a task of its own. An ending joins an earlier one while the
    /// core still holds old access of that one.
    pub(crate) async fn end(
        self: &Arc<Self>,
        members: BTreeSet<GrantId>,
    ) -> Vec<(GrantId, io::Result<Option<GrantRecord>>)> {
        let mut closed = Vec::new();
        let mut locks = Vec::new();
        let mut joined = None;
        for grant_id in members {
            let coord = match self.live_or_known(grant_id) {
                Ok(coord) => coord,
                Err(error) => {
                    closed.push((grant_id, None, Err(error)));
                    continue;
                }
            };
            let (mut own, mut old) = (None, None);
            if let Some(coord) = coord {
                let mut state = Arc::clone(&coord.pub_lock).lock_owned().await;
                // The file may be ahead of memory. If it cannot be read, memory alone counts.
                let stored = self.store.get_by_id(grant_id).ok().flatten();
                // A sign-in or refresh writes the file before memory, so an active file is the newest.
                old = stored
                    .clone()
                    .filter(|r| r.active)
                    .or_else(|| Some(state.record.clone()))
                    .filter(|r| !r.tokens.access_token.is_empty());
                state.close(stored.as_ref().map_or(0, |r| r.generation));
                // A repeat after a failed write joins the ending that was cut short, but none that is long over.
                let held = self.held.ending_of(grant_id);
                joined = joined.or(held);
                own = stored.and_then(|r| r.ended).map(|ended| ended.id).or(held);
                locks.push(state);
            }
            closed.push((grant_id, own, Ok(old)));
        }
        let joined = joined.unwrap_or_else(Uuid::new_v4);
        let mut results = Vec::new();
        let mut left = Vec::new();
        for (grant_id, own, old) in closed {
            let id = own.unwrap_or(joined);
            let written = old.and_then(|old| {
                left.extend(old.map(|record| (id, record)));
                self.store.end(grant_id, id)
            });
            results.push((grant_id, written));
        }
        // Only after the files: [`Self::mark_shared`] relies on that order.
        for state in &locks {
            self.held.signed_out(state.record.grant_id);
        }
        // Only now, because this can wait for the database: no token stays on disk for it.
        for (id, record) in left {
            let headers = self.entry_headers(&record).await;
            self.held.keep(id, OldAccess { record, headers });
        }
        drop(locks);
        for (grant_id, written) in &results {
            if let Ok(Some(GrantRecord {
                ended: Some(ended), ..
            })) = written
                && ended.check.is_none()
                && self.holds(ended.id, *grant_id)
            {
                let proxy = Arc::clone(self);
                let (id, grant_id) = (ended.id, *grant_id);
                tokio::spawn(async move { proxy.check(id, grant_id, false).await });
            }
        }
        results
    }

    /// The headers of the entry `record` signed in to. None when the core cannot use that entry: it is gone, changed or
    /// switched off, or it cannot be read.
    async fn entry_headers(&self, record: &GrantRecord) -> Option<Value> {
        // A connection made in chat has none, and its registration can be gone by now.
        if record.key.registration.is_some() {
            return Some(Value::Null);
        }
        let config = self.store.active_config(record).await?;
        Some(config["headers"].clone())
    }

    /// Whether the core still holds the old access of this grant.
    pub(crate) fn holds(&self, id: Uuid, grant_id: GrantId) -> bool {
        self.held.get(id, grant_id).is_some()
    }

    /// Whether the core holds old access of this grant that it may ask the provider to revoke.
    pub(crate) fn can_revoke(&self, id: Uuid, grant_id: GrantId) -> bool {
        self.held.revocable(id, grant_id)
    }

    /// Whether a sign-in was made since the ending `id` that a revocation could end too.
    pub(crate) fn made_again(&self, id: Uuid) -> bool {
        self.held.made_again(id)
    }

    /// Asks the provider to revoke the old access that the ending `id` left of its `members`, and then tries that access
    /// again. The turns of all members are held until every answer is stored, so none of them is signed in meanwhile and
    /// a sign-in or refresh that was running has handed over its tokens.
    pub(crate) async fn revoke(&self, id: Uuid, members: &BTreeSet<GrantId>) -> Revoking {
        let mut turns = Vec::new();
        for grant_id in members {
            let coord = self
                .grants
                .lock()
                .expect("grants lock")
                .get(grant_id)
                .cloned();
            if let Some(coord) = coord {
                let turn = self.take_turn(&coord).await;
                turns.push((*grant_id, coord, turn));
            }
        }
        if self.made_again(id) {
            return Revoking::MadeAgain;
        }
        let due = |grant_id: GrantId| {
            let stored = self.store.get_by_id(grant_id).ok().flatten();
            stored.and_then(|r| r.ended).is_some_and(|ended| {
                ended.id == id && ended.can_revoke(self.can_revoke(id, grant_id))
            })
        };
        let mut asked = Vec::new();
        let mut asking = Vec::new();
        for (grant_id, coord, _) in &turns {
            if due(*grant_id) {
                asked.push(*grant_id);
                asking.push(self.revoke_one(id, *grant_id, coord));
            }
        }
        if asked.is_empty() {
            return Revoking::Nothing;
        }
        join_all(asking).await;
        drop(turns);
        join_all(asked.into_iter().map(|one| self.check(id, one, true))).await;
        Revoking::Done
    }

    /// The caller holds the grant's turn.
    async fn revoke_one(&self, id: Uuid, grant_id: GrantId, coord: &GrantCoordinator) {
        let mut issued = self.held.issued(id, grant_id);
        for one in &mut issued {
            if matches!(one.revoked, None | Some(Revoked::Failed)) {
                // The requests before this one can have taken longer than the core may hold the tokens, and another
                // account of the same client can have been signed in meanwhile.
                let held = || {
                    let held = self.held.issued(id, grant_id);
                    !self.made_again(id) && held.iter().any(|held| held.record == one.record)
                };
                one.revoked =
                    Some(revocation::ask(&one.record, self.resolver.as_ref(), held).await);
            }
        }
        let outcome = issued.iter().filter_map(|one| one.revoked).max();
        let (Some(used), Some(outcome)) = (issued.first(), outcome) else {
            return;
        };
        let at = now_epoch_secs();
        let _state = coord.pub_lock.lock().await;
        self.held.revoked(grant_id, &issued);
        let stored = self.store.amend(id, &used.record, |ended| {
            ended.revoke = Some(Revocation {
                at,
                outcome,
                checked: false,
            });
        });
        if let Err(error) = stored {
            not_stored("revocation", grant_id, &error);
        }
    }

    /// Tries the old access of a sign-in that the ending `id` ended, and stores what came of it. Does nothing when one
    /// that ran before settled it; without `again`, any result does.
    pub(crate) async fn check(&self, id: Uuid, grant_id: GrantId, again: bool) {
        let coord = self
            .grants
            .lock()
            .expect("grants lock")
            .get(&grant_id)
            .cloned();
        let Some(coord) = coord else { return };
        // A refresh that was running when the sign-in ended has handed over its tokens by then.
        let _turn = self.take_turn(&coord).await;
        let stored = self.store.get_by_id(grant_id).ok().flatten();
        let due = stored
            .and_then(|r| r.ended)
            .is_some_and(|ended| ended.id == id && (again || ended.check.is_none()));
        let Some(old) = self.held.get(id, grant_id).filter(|_| due) else {
            return;
        };
        let check = trial::run(&old, self.resolver.as_ref()).await;
        let state = coord.pub_lock.lock().await;
        let stored = self.store.amend(id, &old.record, |ended| {
            ended.check = Some(check);
            // The turn kept a revocation from coming in between, so this one was there before the check began.
            if let Some(revoke) = &mut ended.revoke {
                revoke.checked = true;
            }
            ended.access_expires_at = old.record.tokens.expires_at;
        });
        match stored {
            Ok(()) => self.release(grant_id),
            Err(error) => not_stored("check", grant_id, &error),
        }
        drop(state);
        #[cfg(test)]
        self.checked.notify_one();
    }

    /// The live state of a grant, made from its file or its place in the index if it has none yet. A live grant is found
    /// even if its file cannot be read.
    fn live_or_known(&self, grant_id: GrantId) -> io::Result<Option<Arc<GrantCoordinator>>> {
        let live = self
            .grants
            .lock()
            .expect("grants lock")
            .get(&grant_id)
            .cloned();
        if live.is_some() {
            return Ok(live);
        }
        let known = self.store.known(grant_id)?;
        Ok(known.map(|known| self.coordinator_for(&known)))
    }

    /// Whether nothing ended this sign-in since the core started. A refusal is not saved, so after a restart the
    /// sign-in stands until the provider refuses it again.
    pub(crate) async fn stands(&self, grant_id: GrantId) -> bool {
        let coord = self
            .grants
            .lock()
            .expect("grants lock")
            .get(&grant_id)
            .cloned();
        match coord {
            Some(coord) => coord.pub_lock.lock().await.active,
            None => true,
        }
    }

    fn coordinator_for(&self, record: &GrantRecord) -> Arc<GrantCoordinator> {
        let mut guard = self.grants.lock().expect("grants lock");
        Arc::clone(guard.entry(record.grant_id).or_insert_with(|| {
            Arc::new(GrantCoordinator {
                turn: Arc::new(AsyncMutex::new(())),
                outages: AtomicU64::new(0),
                pub_lock: Arc::new(AsyncMutex::new(GrantLiveState {
                    record: record.clone(),
                    signed_in: record.generation,
                    issued_at: None,
                    active: record.active,
                    bearers: Vec::new(),
                })),
            })
        }))
    }

    fn mint_bearer(&self, grant_id: GrantId, key: &GrantKey, nonce: &[u8; 16]) -> String {
        let mut mac = Hmac::<sha2::Sha256>::new_from_slice(&self.hmac_key)
            .expect("HMAC accepts any key length");
        mac.update(Domain::McpBearer.as_bytes());
        mac.update(b"\0");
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

    fn unavailable(&self, raw: &str) -> RefreshError {
        RefreshError::Temporary(self.record_diagnostic(raw))
    }

    fn ended(&self, raw: &str) -> RefreshError {
        RefreshError::Refused(self.record_diagnostic(raw))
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
            let signed_out = || Err(RefreshError::Refused("grant is signed out".to_owned()));
            let mut state = coord.pub_lock.lock().await;
            if !state.active {
                return signed_out();
            }
            // Only the kind: a parse error may quote the file.
            let stored = self.store.get_by_key(&state.record.key).map_err(|e| {
                self.unavailable(&format!(
                    "stored OAuth grant {grant_id} cannot be read: {}",
                    e.kind()
                ))
            })?;
            let Some(stored) = stored.filter(|record| record.active) else {
                return signed_out();
            };
            if !self.store.enabled(&stored).await {
                return Err(self.unavailable(NOT_ENABLED));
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
            self.ended(&format!(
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
                self.ended(&format!(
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
            .map_err(|e| self.unavailable(&format!("token refresh client error: {e}")))?;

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
            self.unavailable(&format!(
                "token refresh not started, OAuth grant {grant_id} cannot be stored: {e}"
            ))
        })?;
        let resp = client
            .post(validated.url)
            .form(&form)
            .send()
            .await
            .map_err(|e| self.unavailable(&format!("token refresh request failed: {e}")))?;

        let status = resp.status();
        let body = resp.text().await;

        let parsed = body
            .as_ref()
            .ok()
            .and_then(|text| serde_json::from_str::<Value>(text).ok());
        if let Some(val) = &parsed {
            let state = coord.pub_lock.lock().await;
            for mask in state.bearers.iter().filter_map(|(weak, _)| weak.upgrade()) {
                mask.register_opt(val.get("access_token").and_then(Value::as_str));
                mask.register_opt(val.get("refresh_token").and_then(Value::as_str));
            }
        }

        if refuses(status, parsed.as_ref()) {
            return Err(self.ended(&format!("token refresh was refused with {status}")));
        }
        if !status.is_success() {
            return Err(self.unavailable(&format!("token refresh returned {status}")));
        }

        let val = parsed.ok_or_else(|| {
            self.unavailable(&match body {
                Ok(_) => "token refresh returned invalid JSON".to_owned(),
                Err(e) => format!("token refresh reply broke off: {e}"),
            })
        })?;
        let new_access = val
            .get("access_token")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| self.unavailable("token refresh response missing access_token"))?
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
            return Err(self.ended("token refresh returned an expired token"));
        }
        let tokens = TokenPair {
            access_token: new_access,
            refresh_token: new_refresh,
            expires_at,
        };
        let mut state = coord.pub_lock.lock().await;
        if !state.active || state.record.generation != snapshot.generation {
            // They replaced the old ones at the provider, so they are what a check must try and a revocation must name.
            self.held.renew(&snapshot, tokens);
            return Err(self
                .ended("grant was signed out or rotated during refresh; discarding stale tokens"));
        }
        if !self.store.enabled(&state.record).await {
            return Err(self.unavailable(NOT_ENABLED));
        }

        let mut updated = state.record.clone();
        updated.generation = snapshot.generation.saturating_add(1);
        updated.tokens = tokens;

        if let Err(err) = self.store.commit(&updated) {
            state.active = false;
            return Err(self.ended(&format!(
                "failed to commit refreshed OAuth grant {grant_id}: {err}"
            )));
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
        let req = self.http.request(method.clone(), &record.upstream_url);
        let config = self
            .store
            .active_config(record)
            .await
            .ok_or("grant is signed out or disabled")?;
        let mut req = add_configured(req, &config["headers"], incoming_headers);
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
                    // A sign-in or sign-out ended this session meanwhile, so trying again does not help. A server that is
                    // only switched off ends nothing here.
                    let state = coord.pub_lock.lock().await;
                    if !state.active
                        || !state.bearers.iter().any(|(_, bearer)| *bearer == presented)
                    {
                        return changed();
                    }
                    drop(state);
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

/// Only the kind: a parse error may quote the file.
fn not_stored(what: &str, grant_id: GrantId, error: &io::Error) {
    eprintln!(
        "lina-core: the {what} of the ended MCP sign-in {grant_id} was not stored: {}",
        error.kind()
    );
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

/// Adds the `headers` of a server's entry, except those the core sets itself and those in `own`.
pub(super) fn add_configured(
    mut req: reqwest::RequestBuilder,
    headers: &Value,
    own: &HeaderMap,
) -> reqwest::RequestBuilder {
    for (name, value) in headers.as_object().into_iter().flatten() {
        if let Ok(header) = HeaderName::from_bytes(name.as_bytes())
            && !is_proxy_managed_header(&header)
            && header != "mcp-protocol-version"
            && !own.contains_key(&header)
            && let Some(value) = value.as_str()
        {
            req = req.header(header, value);
        }
    }
    req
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

pub(crate) fn now_epoch_secs() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| i64::try_from(d.as_secs()).unwrap_or(i64::MAX))
        .unwrap_or(0)
}
