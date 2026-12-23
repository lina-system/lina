use crate::goals::connection;
use crate::permissions::mcp_oauth::{
    GrantKey, McpOAuthRuntime, Version, checks,
    registration::{self, CONFLICT, FAILED, Registration},
    store::{GrantStore, Source, switched_off},
};
use crate::store::{AgentId, OwnerStore, Store, StoreError, Transaction};
use crate::wire::servers::{Access, seeded};
use crate::world::agent;
use serde_json::{Value, json};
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
) -> Result<crate::store::Transaction<'_>, &'static str> {
    let tx = db.transaction().await.map_err(|_| FAILED)?;
    tx.execute(crate::events::LOCK, &[])
        .await
        .map_err(|_| FAILED)?;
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
            rows.push(Listed { row, now });
        }
    }
    Ok(rows)
}

pub(crate) enum Installation {
    Saved,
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
        let tx = lock_agent_settings(&mut db).await?;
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
        let mut db = self
            .removal
            .as_ref()
            .ok_or(DENIED)?
            .client()
            .await
            .map_err(|_| FAILED)?;
        let tx = lock_agent_settings(&mut db).await?;
        let (words, at) = crate::talk::input::owner_instruction(&tx, &key.agent, turn, message)
            .await
            .map_err(|_| FAILED)?
            .ok_or(DENIED)?;
        let approval = registration::revoke(&tx, &key, url, &words, at)
            .await
            .map_err(|_| FAILED)?
            .ok_or(DENIED)?;
        if !agent::remove_mcp_server(&tx, &key.agent, &key.route)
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
