use crate::goals::connection;
use crate::permissions::mcp_oauth::{
    GrantId, GrantKey, GrantRecord, McpOAuthRuntime, Version, checks,
    ending::{self, Revoked},
    proxy::{Revoking, now_epoch_secs},
    registration::{self, CONFLICT, FAILED, Registration, Removed},
    store::{GrantStore, Source, switched_off},
};
use crate::store::{AgentId, OwnerStore, Store, StoreError, Transaction};
use crate::wire::servers::{Access, seeded};
use crate::world::agent;
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use uuid::Uuid;

pub(crate) struct Registry(pub(crate) Store);

impl Registry {
    pub(crate) async fn source(&self, agent: &str, route: &str) -> Result<Source, StoreError> {
        self.0
            .scoped(&AgentId::new(agent), async |tx| {
                source(tx, agent, route).await
            })
            .await
    }
}

/// Where the server `route` on the list of `agent` is defined now.
async fn source(tx: &Transaction<'_>, agent: &str, route: &str) -> Result<Source, StoreError> {
    let sql = concat!(
        "WITH allowed AS (",
        agent::allowed_mcp_agent!(),
        ") ",
        registration::active_mcp!()
    );
    let Some(row) = tx.query_opt(sql, &[&agent, &route]).await? else {
        return Ok(Source::Disabled);
    };
    let Some(id) = row.get::<_, Option<Uuid>>(0) else {
        return Ok(Source::File);
    };
    let data = json!({
        "auth": "oauth",
        "url": row.get::<_, String>(1),
        "account": row.get::<_, String>(2),
        "oauth": row.get::<_, serde_json::Value>(3),
    });
    Ok(Source::Chat(id, data))
}

/// Starts the goal steps that wait for this connection, after `agent` read through it. The read counts only while the
/// server is on the agent's list with the entry the turn was given, so one that ends after the connection was removed or
/// changed starts nothing. The caller holds the sign-in and the events lock, so a removal or a stopped goal is either seen
/// here or comes after the step has started.
pub(crate) async fn read_worked(
    tx: &Transaction<'_>,
    home: &Path,
    agent: &AgentId,
    route: &str,
    given: &Access,
) -> Result<(), StoreError> {
    let entry = match source(tx, agent.as_str(), route).await? {
        Source::Chat(_, entry) => entry,
        Source::File => match GrantStore::new(home.to_owned()).manual_file() {
            Ok(file) => file["mcpServers"][route].clone(),
            // The parser's own message can quote a value of the file.
            Err(_) => {
                eprintln!("lina-core: mcp.json cannot be read, so this read starts no goal step");
                return Ok(());
            }
        },
        Source::Disabled => return Ok(()),
    };
    if switched_off(&entry) || checks::fingerprint(&entry) != given.entry {
        return Ok(());
    }
    connection::read(tx, agent, route, given.account.as_deref()).await
}

async fn lock_agent_settings(
    db: &mut deadpool_postgres::Object,
) -> Result<crate::store::Transaction<'_>, StoreError> {
    let tx = db.transaction().await?;
    tx.execute(crate::events::LOCK, &[]).await?;
    Ok(tx)
}

/// Why the connections cannot be listed. A file that cannot be read is an error, never a server or a sign-in shown as
/// missing.
pub(crate) enum Unlisted {
    Store(StoreError),
    Unreadable(&'static str),
}

impl From<StoreError> for Unlisted {
    fn from(error: StoreError) -> Self {
        Self::Store(error)
    }
}

pub(crate) struct Listed {
    /// What the owner API shows.
    pub(crate) row: Value,
    /// None while the server needs a sign-in.
    pub(crate) now: Option<Version>,
    /// The account the agent is signed in to.
    signed_in: Option<GrantKey>,
}

/// One row for each agent and server on its list. Being listed, signed in, seen with tools and read from are separate
/// facts: a check made with an earlier sign-in or server entry says nothing about the current one, so it reads as null.
pub(crate) async fn connections(
    runtime: &McpOAuthRuntime,
    store: &Store,
) -> Result<Vec<Listed>, Unlisted> {
    let (lists, checks) = store
        .shared(async |tx| Ok((agent::mcp_lists(tx).await?, checks::all(tx).await?)))
        .await?;
    let file = runtime
        .store
        .manual_file()
        .map_err(|_| Unlisted::Unreadable("mcp.json cannot be read"))?;
    let mut rows = Vec::new();
    for (agent, routes) in lists {
        for route in routes {
            let (registration, entry) = match runtime.store.source(&agent, &route).await? {
                Source::Chat(id, entry) => (Some(id), entry),
                Source::File => {
                    let entry = &file["mcpServers"][&route];
                    if seeded(&route, entry) {
                        continue;
                    }
                    (None, entry.clone())
                }
                Source::Disabled => continue,
            };
            let oauth = entry["auth"] == "oauth";
            let account = entry["account"].as_str().unwrap_or("default");
            let mut grant = None;
            if oauth {
                let mut key = GrantKey::new(&agent, &route, account);
                key.registration = registration;
                let saved = runtime
                    .store
                    .get_by_key(&key)
                    .map_err(|_| Unlisted::Unreadable("a saved MCP sign-in cannot be read"))?;
                if let Some(saved) = saved
                    && saved.active
                    && entry["url"] == saved.upstream_url
                    && runtime.proxy.stands(saved.grant_id).await
                {
                    grant = Some(saved);
                }
            }
            let now = (!oauth || grant.is_some()).then(|| Version {
                entry: checks::fingerprint(&entry),
                sign_in: grant.as_ref().and_then(|grant| grant.sign_in),
            });
            let check = |kind: &str| {
                let now = now.as_ref()?;
                let sign_in = json!(now.sign_in);
                checks.iter().find(|check| {
                    check["agent"] == agent
                        && check["route"] == route
                        && check["kind"] == kind
                        && check["entry"] == now.entry
                        && check["sign_in"] == sign_in
                })
            };
            let url = entry["url"].as_str();
            let unusable = if entry.is_null() {
                Some("not_defined")
            } else if switched_off(&entry) {
                Some("disabled")
            } else if url.is_some() == entry["command"].is_string() {
                Some("malformed")
            } else {
                None
            };
            let row = json!({
                "agent": agent,
                "route": route,
                "account": oauth.then_some(account),
                "host": url.and_then(|url| url::Url::parse(url).ok()?.host_str().map(str::to_owned)),
                "source": if registration.is_some() { "chat" } else { "file" },
                "transport": if url.is_some() { "http" } else { "stdio" },
                "registration_id": registration,
                "grant_id": grant.as_ref().map(|grant| grant.grant_id),
                "unusable": unusable,
                "sign_in": match (oauth, &grant) {
                    (false, _) => "not_needed",
                    (true, None) => "needed",
                    (true, Some(_)) => "signed_in",
                },
                "tools": check("tools").map(|check| {
                    let items: Vec<Value> = check["detail"]["tools"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .map(|tool| {
                            let access = if tool["read_only"] == true { "runs" } else { "asks" };
                            json!({"name": tool["name"], "access": access})
                        })
                        .collect();
                    json!({"ok": check["ok"], "at": check["at"], "items": items})
                }),
                "read": check("read").map(|check| json!({
                    "ok": check["ok"], "at": check["at"], "ok_at": check["ok_at"], "tool": check["detail"]["tool"]
                })),
            });
            rows.push(Listed {
                row,
                now,
                signed_in: grant.map(|grant| grant.key),
            });
        }
    }
    Ok(rows)
}

/// The sign-ins that were ended lately and not made again, beside the connections `listed` now.
pub(crate) fn ended(runtime: &McpOAuthRuntime, listed: &[Listed]) -> Result<Vec<Value>, Unlisted> {
    let signed_in: Vec<GrantKey> = listed
        .iter()
        .filter_map(|one| one.signed_in.clone())
        .collect();
    let grants = saved_grants(runtime)?;
    let ended = ending::listed(grants.values(), &signed_in, now_epoch_secs());
    Ok(ended
        .into_iter()
        .filter_map(|grant| ended_row(runtime, grant))
        .collect())
}

fn saved_grants(runtime: &McpOAuthRuntime) -> Result<BTreeMap<GrantKey, GrantRecord>, Unlisted> {
    runtime
        .store
        .list_grants()
        .map_err(|_| Unlisted::Unreadable("a saved MCP sign-in cannot be read"))
}

/// What the owner API shows of an ended sign-in.
fn ended_row(runtime: &McpOAuthRuntime, grant: &GrantRecord) -> Option<Value> {
    let ended = grant.ended.as_ref()?;
    let held = runtime.proxy.holds(ended.id, grant.grant_id);
    let revocable = runtime.proxy.can_revoke(ended.id, grant.grant_id);
    Some(json!({
        "id": ended.id,
        "agent": grant.key.agent,
        "route": grant.key.route,
        "account": grant.key.account,
        "registration_id": grant.key.registration,
        "at": ended.at,
        "access_expires_at": ended.access_expires_at,
        // A sign-in that came too late can have an endpoint where the one before it had none.
        "revocation_offered": revocable || grant.revocation_endpoint.is_some(),
        "revoke": ended.revoke.as_ref().map(|revoke| json!({
            "at": revoke.at, "outcome": revoke.outcome
        })),
        "check": ended.check.as_ref().map(|check| json!({
            "at": check.at, "outcome": check.outcome, "why": check.why, "expired": check.expired
        })),
        "remaining": ended.remaining(held, revocable),
        // Not a state, since the core cannot see any of it.
        "only_provider": ["consent", "other_grants", "sessions", "exported"],
    }))
}

/// Why access was not ended, or not in full.
pub(crate) enum NotEnded {
    /// No such connection.
    Unknown,
    Unlisted(Unlisted),
    /// The sign-ins of these agents are closed, and the files with their old tokens could not be cleared.
    NotCleared(BTreeSet<String>),
    /// No such ending.
    UnknownEnding,
    /// The core holds none of its old access any more.
    AccessGone,
    /// A sign-in made since could end with the old access.
    SignedInAgain,
    /// The provider offered no address for a revocation.
    NotOffered,
}

impl From<Unlisted> for NotEnded {
    fn from(why: Unlisted) -> Self {
        Self::Unlisted(why)
    }
}

impl From<StoreError> for NotEnded {
    fn from(error: StoreError) -> Self {
        Self::Unlisted(error.into())
    }
}

/// What ending the access through `route` would stop, one row for each connection it names. Changes nothing.
pub(crate) async fn impact(
    runtime: &McpOAuthRuntime,
    store: &Store,
    route: &str,
    account: Option<&str>,
    agent: Option<&str>,
) -> Result<Vec<Value>, NotEnded> {
    let mut listed = connections(runtime, store).await?;
    listed.retain(|one| {
        one.row["route"] == route
            && account.is_none_or(|account| one.row["account"] == account)
            && agent.is_none_or(|agent| one.row["agent"] == agent)
    });
    if listed.is_empty() {
        return Err(NotEnded::Unknown);
    }
    let grants = saved_grants(runtime)?;
    let waiting = store
        .shared(async |tx| {
            let mut waiting = Vec::new();
            for Listed { row, .. } in &listed {
                let agent = AgentId::new(row["agent"].as_str().unwrap_or_default());
                let account = row["account"].as_str();
                waiting.push(connection::waiting(tx, &agent, route, account).await?);
            }
            Ok(waiting)
        })
        .await?;
    let rows = listed.iter().zip(waiting).map(|(one, waiting)| {
        let own = one.signed_in.as_ref().and_then(|key| grants.get(key));
        let shares: Vec<Value> = own
            .into_iter()
            .flat_map(|own| {
                grants.values().filter(move |other| {
                    other.active && other.grant_id != own.grant_id && own.same_client(other)
                })
            })
            .map(|other| {
                let GrantKey {
                    agent,
                    route,
                    account,
                    ..
                } = &other.key;
                json!({"agent": agent, "route": route, "account": account})
            })
            .collect();
        json!({
            "agent": one.row["agent"],
            "account": one.row["account"],
            "sign_in": one.row["sign_in"],
            "tools": one.row["tools"],
            "waiting_steps": waiting,
            "revocation_offered": own.is_some_and(|own| own.revocation_endpoint.is_some()),
            "shares_client_with": shares,
        })
    });
    Ok(rows.collect())
}

fn members(
    runtime: &McpOAuthRuntime,
    such: impl Fn(&GrantKey) -> bool,
) -> Result<BTreeMap<GrantId, GrantKey>, Unlisted> {
    runtime
        .store
        .members(such)
        .map_err(|_| Unlisted::Unreadable("the list of saved MCP sign-ins cannot be read"))
}

/// Ends the sign-ins of `members` and shows the ending of each that ever had one.
async fn end(
    runtime: &McpOAuthRuntime,
    members: &BTreeMap<GrantId, GrantKey>,
) -> Result<Vec<Value>, NotEnded> {
    let mut ended = Vec::new();
    let mut left = BTreeSet::new();
    for (id, written) in runtime.proxy.end(members.keys().copied().collect()).await {
        match written {
            Ok(grant) => ended.extend(grant.and_then(|grant| ended_row(runtime, &grant))),
            // Only the kind: a parse error may quote the file.
            Err(error) => {
                eprintln!(
                    "lina-core: the file of the ended MCP sign-in {id} was not cleared: {}",
                    error.kind()
                );
                left.insert(members[&id].agent.clone());
            }
        }
    }
    if left.is_empty() {
        Ok(ended)
    } else {
        Err(NotEnded::NotCleared(left))
    }
}

/// Takes the server `route` from one agent: its sign-ins, its place on the list and, for a connection made in chat, the
/// registration.
pub(crate) async fn remove(
    runtime: &McpOAuthRuntime,
    owner: &OwnerStore,
    store: &Store,
    agent: &str,
    route: &str,
) -> Result<Value, NotEnded> {
    let own = |key: &GrantKey| key.agent == agent && key.route == route;
    // Before the settings lock, which `McpOAuthProxy::end` must never wait under. The one after it tells what could not
    // be cleared.
    let first = members(runtime, own)?.into_keys().collect();
    runtime.proxy.end(first).await;
    let mut db = owner.client().await?;
    let tx = lock_agent_settings(&mut db).await?;
    let in_chat = registration::end(&tx, agent, route, None).await?.is_some();
    let listed = agent::remove_mcp_server(&tx, agent, route, false).await?;
    tx.commit().await.map_err(StoreError::from)?;
    // The ending below can wait, and the core has few owner connections.
    drop(db);
    store.notify();
    let removed = listed || in_chat;
    let members = members(runtime, own)?;
    if !removed && members.is_empty() {
        return Err(NotEnded::Unknown);
    }
    // Again, for a sign-in that finished before the server was off the list. None can finish from here on.
    let ended = end(runtime, &members).await?;
    Ok(json!({"removed": removed, "ended": ended}))
}

/// Ends the sign-in of every agent to one account of the server `route`, also one that has not finished.
pub(crate) async fn disconnect(
    runtime: &McpOAuthRuntime,
    store: &Store,
    route: &str,
    account: &str,
) -> Result<Value, NotEnded> {
    let members = members(runtime, |key| key.route == route && key.account == account)?;
    if members.is_empty()
        && !connections(runtime, store)
            .await?
            .iter()
            .any(|one| one.row["route"] == route && one.row["account"] == account)
    {
        return Err(NotEnded::Unknown);
    }
    Ok(json!({"ended": end(runtime, &members).await?}))
}

/// The grants of the ending `id`, once no act is ending one of them.
async fn standing(runtime: &McpOAuthRuntime, id: Uuid) -> Result<Vec<GrantRecord>, NotEnded> {
    let grants = grants_of(runtime, id)?;
    if grants.is_empty() {
        return Err(NotEnded::UnknownEnding);
    }
    // An ending writes the file before it holds the old access, both under the lock this waits for.
    for grant in &grants {
        runtime.proxy.stands(grant.grant_id).await;
    }
    // A new sign-in can have replaced the ending meanwhile.
    let grants = grants_of(runtime, id)?;
    if grants.is_empty() {
        return Err(NotEnded::UnknownEnding);
    }
    Ok(grants)
}

/// Tries the old access again that the ending `id` left, where that is not settled, and shows the ending.
pub(crate) async fn check(runtime: &McpOAuthRuntime, id: Uuid) -> Result<Value, NotEnded> {
    let grants = standing(runtime, id).await?;
    let checks: Vec<_> = grants
        .iter()
        .filter(|grant| {
            let held = runtime.proxy.holds(id, grant.grant_id);
            grant
                .ended
                .as_ref()
                .is_some_and(|ended| ended.can_check(held))
        })
        .map(|grant| runtime.proxy.check(id, grant.grant_id, true))
        .collect();
    if checks.is_empty() {
        return Err(NotEnded::AccessGone);
    }
    futures_util::future::join_all(checks).await;
    shown(runtime, id)
}

/// Has the provider revoke the old access that the ending `id` left, tries it again and shows the ending. Asks for
/// nothing when that could end a sign-in made since. A sign-in whose answer is final is not asked about again.
pub(crate) async fn revoke(runtime: &McpOAuthRuntime, id: Uuid) -> Result<Value, NotEnded> {
    let grants = match standing(runtime, id).await {
        // No file names the ending any more when its only account was signed in again.
        Err(NotEnded::UnknownEnding) if runtime.proxy.made_again(id) => {
            return Err(NotEnded::SignedInAgain);
        }
        grants => grants?,
    };
    let members = grants.iter().map(|grant| grant.grant_id).collect();
    match runtime.proxy.revoke(id, &members).await {
        Revoking::Done => {}
        Revoking::MadeAgain => return Err(NotEnded::SignedInAgain),
        Revoking::Nothing => {
            let mut open = grants_of(runtime, id)?;
            open.retain(|grant| {
                let answer = grant.ended.as_ref().and_then(|ended| ended.revoked());
                !matches!(answer, Some(Revoked::Taken | Revoked::Refused))
            });
            if open.iter().any(|grant| grant.revocation_endpoint.is_some()) {
                return Err(NotEnded::AccessGone);
            }
            if !open.is_empty() {
                return Err(NotEnded::NotOffered);
            }
        }
    }
    shown(runtime, id)
}

fn shown(runtime: &McpOAuthRuntime, id: Uuid) -> Result<Value, NotEnded> {
    let rows: Vec<Value> = grants_of(runtime, id)?
        .iter()
        .filter_map(|grant| ended_row(runtime, grant))
        .collect();
    // A new sign-in replaced the ending while the act waited for it.
    if rows.is_empty() {
        return Err(NotEnded::UnknownEnding);
    }
    Ok(json!({"ended": rows}))
}

/// The grants the ending `id` ended, without those that were signed in again since.
fn grants_of(runtime: &McpOAuthRuntime, id: Uuid) -> Result<Vec<GrantRecord>, Unlisted> {
    let mut grants: Vec<_> = saved_grants(runtime)?.into_values().collect();
    grants.retain(|grant| grant.ended.as_ref().is_some_and(|ended| ended.id == id));
    Ok(grants)
}

pub(crate) enum Installation {
    Saved,
    /// The approval was no longer open, so nothing was saved now: the person removed the connection, a later approval took
    /// its place, or an earlier try had saved it.
    Closed,
    Unconfirmed,
}

impl Registration {
    pub(crate) async fn install(
        &self,
        runtime: &McpOAuthRuntime,
        owner: &OwnerStore,
        agent: &AgentId,
        approval: Uuid,
        answer: i64,
        client: crate::talk::input::Client,
    ) -> Result<Installation, &'static str> {
        let mut db = owner.client().await.map_err(|_| FAILED)?;
        let tx = lock_agent_settings(&mut db).await.map_err(|_| FAILED)?;
        // First, so that a removal which got the lock before this holds.
        if !registration::close_install(&tx, approval)
            .await
            .map_err(|_| FAILED)?
        {
            return Ok(Installation::Closed);
        }
        let proposed = json!(self);
        if !crate::goals::approved_mcp(&tx, approval, agent, &proposed)
            .await
            .map_err(|_| FAILED)?
        {
            return Err(CONFLICT);
        }
        let route = self.save(&tx, runtime, agent, approval).await?;
        if !agent::add_mcp_server(&tx, agent, route)
            .await
            .map_err(|_| FAILED)?
        {
            return Err(CONFLICT);
        }
        tx.execute("INSERT INTO permissions.mcp_results (registration_id,answer_id,client) VALUES ($1,$2,$3)",
            &[&approval,&answer,&client.as_str()]).await.map_err(|_|FAILED)?;
        let Err(error) = tx.commit().await else {
            return Ok(Installation::Saved);
        };
        // An explicit server rejection differs from a lost commit acknowledgement.
        if error.code().is_some_and(|state| {
            let code = state.code();
            code.starts_with("23") || matches!(code, "P0001" | "40001" | "40P01")
        }) {
            return Err(FAILED);
        }
        drop(db);
        match runtime.store.source(agent.as_str(), route).await {
            Ok(Source::Chat(id, saved))
                if id == approval
                    && saved["url"] == proposed["url"]
                    && saved["account"] == proposed["account"]
                    && saved["oauth"] == proposed["oauth"] =>
            {
                Ok(Installation::Saved)
            }
            _ => Ok(Installation::Unconfirmed),
        }
    }
}

impl McpOAuthRuntime {
    pub(crate) async fn remove_connection(
        &self,
        mut key: GrantKey,
        turn: Uuid,
        message: &str,
        url: &str,
    ) -> Result<(), &'static str> {
        const DENIED: &str =
            "Give a direct instruction naming the connection to remove on an owner device.";
        const STILL_LISTED: &str = "The unsaved approval has ended. \
            This name is still in the agent's server list, and that entry was not removed.";
        let mut db = self
            .removal
            .as_ref()
            .ok_or(DENIED)?
            .client()
            .await
            .map_err(|_| FAILED)?;
        let tx = lock_agent_settings(&mut db).await.map_err(|_| FAILED)?;
        let (words, at) = crate::talk::input::owner_instruction(&tx, &key.agent, turn, message)
            .await
            .map_err(|_| FAILED)?
            .ok_or(DENIED)?;
        let removed = registration::revoke(&tx, &key, url, &words, at)
            .await
            .map_err(|_| FAILED)?
            .ok_or(DENIED)?;
        let Removed::Registration(approval) = removed else {
            // The approval left nothing else behind, but another connection can hold its name.
            let listed = agent::lists_mcp_server(&tx, &key.agent, &key.route)
                .await
                .map_err(|_| FAILED)?;
            tx.commit().await.map_err(|_| FAILED)?;
            return if listed { Err(STILL_LISTED) } else { Ok(()) };
        };
        if !agent::remove_mcp_server(&tx, &key.agent, &key.route, true)
            .await
            .map_err(|_| FAILED)?
        {
            return Err(DENIED);
        }
        tx.commit().await.map_err(|_| FAILED)?;
        key.registration = Some(approval);
        if let Some(id) = self.store.find_grant_id(&key).map_err(|_| FAILED)? {
            self.proxy.revoke_grant(id).await.map_err(|_| FAILED)?;
        }
        Ok(())
    }
}
