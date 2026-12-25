use super::relay::offered_revocation;
use super::ssrf::{SystemDnsResolver, check_oauth_endpoint, is_public_mcp_url, pinned_client};
use crate::permissions::{ask::Question, floor, redact};
use crate::quoted::{self, Quoted};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use url::Url;

const INVALID: &str = "The service did not provide usable public OAuth metadata.";
const MAX_METADATA: usize = 64 * 1024;

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub(crate) struct Registration {
    route: String,
    account: String,
    url: String,
    oauth: Provider,
    scopes: Vec<String>,
    costs: Option<String>,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
struct Provider {
    authorization_endpoint: String,
    token_endpoint: String,
    registration_endpoint: String,
    /// Left out when there is none, so a card that was opened before this field existed still matches its approval.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    revocation_endpoint: Option<String>,
}

pub(super) fn endpoint(text: &str) -> Result<Url, &'static str> {
    let url = Url::parse(text).map_err(|_| INVALID)?;
    if text.len() > 512
        || url.host().is_none()
        || !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
        || redact::stored(text) != text
        || text.chars().any(char::is_whitespace)
    {
        return Err(INVALID);
    }
    Ok(url)
}

async fn metadata(resource: &Url, base: &Url, kind: &str) -> Result<Value, &'static str> {
    let mut url = base.clone();
    url.set_path(&format!(
        "/.well-known/{kind}{}",
        base.path().trim_end_matches('/')
    ));
    let target = check_oauth_endpoint(resource.as_str(), url.as_str(), &SystemDnsResolver)
        .await
        .map_err(|_| INVALID)?;
    let mut response = pinned_client(&target)
        .map_err(|_| INVALID)?
        .get(target.url)
        .send()
        .await
        .map_err(|_| INVALID)?;
    if !response.status().is_success() {
        return Err(INVALID);
    }
    let mut bytes = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(|_| INVALID)? {
        if bytes.len() + chunk.len() > MAX_METADATA {
            return Err(INVALID);
        }
        bytes.extend_from_slice(&chunk);
    }
    serde_json::from_slice(&bytes).map_err(|_| INVALID)
}

fn label(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 64
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"_-".contains(&b))
}

impl Registration {
    pub(crate) async fn discover(
        address: &str,
        route: &str,
        account: &str,
    ) -> Result<Self, &'static str> {
        if !label(route) || !label(account) {
            return Err("Use a short server and account label.");
        }
        let resource = endpoint(address)?;
        let local = cfg!(feature = "test-tools")
            && resource.host_str() == Some("127.0.0.1")
            && resource.scheme() == "http";
        if !local && (resource.scheme() != "https" || !is_public_mcp_url(address)) {
            return Err(INVALID);
        }
        let details = metadata(&resource, &resource, "oauth-protected-resource").await?;
        if details["resource"] != resource.as_str() {
            return Err(INVALID);
        }
        let [issuer] = details["authorization_servers"]
            .as_array()
            .ok_or(INVALID)?
            .as_slice()
        else {
            return Err(INVALID);
        };
        let issuer = endpoint(issuer.as_str().ok_or(INVALID)?)?;
        if local && issuer.origin() != resource.origin() {
            return Err(INVALID);
        }
        let mut provider = metadata(&resource, &issuer, "oauth-authorization-server").await?;
        if provider["issuer"]
            .as_str()
            .and_then(|s| Url::parse(s).ok())
            .as_ref()
            != Some(&issuer)
        {
            return Err(INVALID);
        }
        // Taken out first, because a value that is no address must not refuse the server.
        let offered = provider["revocation_endpoint"].take();
        let mut oauth: Provider = serde_json::from_value(provider).map_err(|_| INVALID)?;
        for text in [
            &oauth.authorization_endpoint,
            &oauth.registration_endpoint,
            &oauth.token_endpoint,
        ] {
            let dest = endpoint(text)?;
            if local && dest.origin() != resource.origin() && text != &oauth.authorization_endpoint
            {
                return Err(INVALID);
            }
            check_oauth_endpoint(resource.as_str(), text, &SystemDnsResolver)
                .await
                .map_err(|_| INVALID)?;
        }
        oauth.revocation_endpoint =
            offered_revocation(resource.as_str(), &offered, &SystemDnsResolver).await;
        let scopes: Vec<String> = details
            .get("scopes_supported")
            .map(|v| serde_json::from_value(v.clone()))
            .transpose()
            .map_err(|_| INVALID)?
            .unwrap_or_default();
        if scopes.len() > 32
            || scopes.iter().any(|s| {
                s.len() > 96
                    || s.is_empty()
                    || !s
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b"-_.:/".contains(&b))
            })
        {
            return Err(INVALID);
        }
        let costs = details
            .get("tool_costs")
            .filter(|v| !v.is_null())
            .map(|v| redact::card(&v.to_string(), &[]));
        if costs.as_ref().is_some_and(|text| text.len() > 512) {
            return Err(INVALID);
        }
        Ok(Self {
            route: route.into(),
            account: account.into(),
            url: resource.to_string(),
            oauth,
            scopes,
            costs,
        })
    }

    pub(crate) fn question(&self, agent: &str) -> Question {
        let scopes = if self.scopes.is_empty() {
            "unknown".to_owned()
        } else {
            self.scopes.join(", ")
        };
        let costs = self.costs.as_deref().unwrap_or("unknown");
        let details = quoted::block(&[Quoted {
            source: "OAuth metadata",
            date: "",
            origin: &self.url,
            text: &format!("Supported scopes: {scopes}\nDeclared costs: {costs}"),
        }]);
        Question::Approval {
            target: format!("MCP {} 연결 · {agent}만 사용", self.route),
            summary: format!(
                "Connect {} ({}) via OAuth as {} for {} only. Untrusted. Sign-in required.\nRequested scopes: none specified. The default scopes are unknown.\n{details}",
                self.route, self.url, self.account, agent
            ),
            code: floor::MCP_CONNECT,
            data: Some(json!(self)),
        }
    }
}

use super::{GrantKey, McpOAuthRuntime};
use crate::store::{AgentId, StoreError, Transaction};

pub(crate) const CONFLICT: &str =
    "This server name or connection is already in use. Check the existing connection.";
pub(crate) const FAILED: &str = "Could not save the MCP connection.";

impl Registration {
    pub(crate) async fn save(
        &self,
        tx: &Transaction<'_>,
        runtime: &McpOAuthRuntime,
        agent: &AgentId,
        approval: uuid::Uuid,
    ) -> Result<&str, &'static str> {
        let key = GrantKey::new(agent.as_str(), &self.route, &self.account);
        if runtime
            .store
            .get_by_key(&key)
            .map_err(|_| FAILED)?
            .is_some_and(|g| g.active)
        {
            return Err(CONFLICT);
        }
        let manual = runtime.store.manual_file().map_err(|_| FAILED)?;
        let servers = manual["mcpServers"].as_object().ok_or(FAILED)?;
        if servers.contains_key(&self.route)
            || servers.values().any(|s| {
                s["url"] == self.url && s["account"].as_str().unwrap_or("default") == self.account
            })
        {
            return Err(CONFLICT);
        }
        let saved = tx.execute(
            "INSERT INTO permissions.mcp_registrations (registration_id,agent_id,route,url,account,oauth)
             VALUES ($1,$2,$3,$4,$5,$6) ON CONFLICT DO NOTHING",
            &[&approval, &agent.as_str(), &self.route, &self.url, &self.account, &json!(self.oauth)],
        ).await.map_err(|_| FAILED)?;
        if saved != 1 {
            return Err(CONFLICT);
        }
        Ok(&self.route)
    }
}

/// An approved connection whose registration was not saved and not reported yet.
pub(crate) struct OpenInstall {
    pub(crate) approval: uuid::Uuid,
    pub(crate) answer: i64,
    pub(crate) agent: AgentId,
    pub(crate) client: String,
    pub(crate) proposal: serde_json::Value,
    pub(crate) conversation: uuid::Uuid,
    pub(crate) evidence: serde_json::Value,
}

/// Opens the installation in the transaction of its approval. It replaces an earlier open one of the same connection.
pub(crate) async fn open_install(
    tx: &Transaction<'_>,
    agent: &AgentId,
    approval: uuid::Uuid,
    answer: i64,
    client: &str,
    proposal: &serde_json::Value,
) -> Result<(), StoreError> {
    let [route, url, account] =
        ["route", "url", "account"].map(|k| proposal[k].as_str().unwrap_or_default());
    // Otherwise a later start would bring back what this approval replaces.
    tx.execute(
        "UPDATE permissions.mcp_installs SET pending=false WHERE agent_id=$1 AND pending
            AND (proposal->>'route'=$2 OR proposal->>'url'=$3 AND proposal->>'account'=$4)",
        &[&agent.as_str(), &route, &url, &account],
    )
    .await?;
    tx.execute(
        "INSERT INTO permissions.mcp_installs (approval_id,answer_id,agent_id,client,proposal) VALUES ($1,$2,$3,$4,$5)",
        &[&approval, &answer, &agent.as_str(), &client, proposal],
    )
    .await?;
    Ok(())
}

/// Whether this call closed it: only the one that did reports the result.
pub(crate) async fn close_install(
    tx: &Transaction<'_>,
    approval: uuid::Uuid,
) -> Result<bool, StoreError> {
    let sql = "UPDATE permissions.mcp_installs SET pending=false WHERE approval_id=$1 AND pending";
    Ok(tx.execute(sql, &[&approval]).await? == 1)
}

pub(crate) async fn open_installs(tx: &Transaction<'_>) -> Result<Vec<OpenInstall>, StoreError> {
    let sql = "SELECT i.approval_id, i.answer_id, i.agent_id, i.client, i.proposal, d.conversation_id, d.evidence
        FROM permissions.mcp_installs i JOIN permissions.decisions d ON d.decision_id=i.answer_id
        WHERE i.pending ORDER BY i.answer_id";
    Ok(tx
        .query(sql, &[])
        .await?
        .iter()
        .map(|row| OpenInstall {
            approval: row.get(0),
            answer: row.get(1),
            agent: AgentId::new(row.get::<_, String>(2)),
            client: row.get(3),
            proposal: row.get(4),
            conversation: row.get(5),
            evidence: row.get(6),
        })
        .collect())
}

fn removal_order(words: &str, key: &GrantKey, url: &str) -> bool {
    let route = &key.route;
    let account = &key.account;
    let words = words.trim().strip_suffix('.').unwrap_or(words.trim());
    words == format!("Remove {route} at {url} for {account}")
        || words == format!("{route} {account} 계정 연결 해제해줘")
        || (account == "default"
            && (words == format!("{route} 연결 해제해줘")
                || words == format!("{route} 연결 끊어줘")
                || words == format!("Remove {route}")))
}

/// What a removal ended.
pub(crate) enum Removed {
    Registration(uuid::Uuid),
    /// Only an approval whose registration was not saved yet, which a later start would have saved.
    OpenInstall,
}

pub(crate) async fn revoke(
    tx: &Transaction<'_>,
    key: &GrantKey,
    url: &str,
    words: &str,
    at: std::time::SystemTime,
) -> Result<Option<Removed>, StoreError> {
    if !removal_order(words, key, url) {
        return Ok(None);
    }
    end(tx, &key.agent, &key.route, Some((&key.account, url, at))).await
}

/// Ends the registration under which `agent` has the server `route`, and the approvals of it that were not saved yet. With
/// `named`, only those for that account and address that were there by then.
pub(crate) async fn end(
    tx: &Transaction<'_>,
    agent: &str,
    route: &str,
    named: Option<(&str, &str, std::time::SystemTime)>,
) -> Result<Option<Removed>, StoreError> {
    let (account, url, at) = named.map_or((None, None, None), |(account, url, at)| {
        (Some(account), Some(url), Some(at))
    });
    let closed = tx
        .execute(
            "UPDATE permissions.mcp_installs SET pending=false WHERE agent_id=$1 AND pending AND proposal->>'route'=$2
          AND ($3::text IS NULL OR (proposal->>'account'=$3 AND proposal->>'url'=$4 AND opened_at<=$5))",
            &[&agent, &route, &account, &url, &at],
        )
        .await?;
    let registration = tx
        .query_opt(
            "UPDATE permissions.mcp_registrations SET revoked_at=clock_timestamp()
        WHERE agent_id=$1 AND route=$2 AND revoked_at IS NULL
          AND ($3::text IS NULL OR (account=$3 AND url=$4 AND registered_at<=$5))
        RETURNING registration_id",
            &[&agent, &route, &account, &url, &at],
        )
        .await?;
    Ok(match registration {
        Some(row) => Some(Removed::Registration(row.get(0))),
        None => (closed > 0).then_some(Removed::OpenInstall),
    })
}

/// Whether the connection was saved and removed since.
pub(crate) async fn removed(
    tx: &Transaction<'_>,
    registration: uuid::Uuid,
) -> Result<bool, StoreError> {
    let sql = "SELECT FROM permissions.mcp_registrations WHERE registration_id=$1 AND revoked_at IS NOT NULL";
    Ok(tx.query_opt(sql, &[&registration]).await?.is_some())
}

/// The agent, server name and account of a connection saved in chat, while it is not removed.
pub(crate) async fn registered(
    tx: &Transaction<'_>,
    registration: uuid::Uuid,
) -> Result<Option<GrantKey>, StoreError> {
    let sql = "SELECT agent_id, route, account FROM permissions.mcp_registrations
        WHERE registration_id=$1 AND revoked_at IS NULL";
    Ok(tx.query_opt(sql, &[&registration]).await?.map(|row| {
        GrantKey::new(
            row.get::<_, &str>(0),
            row.get::<_, &str>(1),
            row.get::<_, &str>(2),
        )
    }))
}

macro_rules! active_mcp {
    () => { "SELECT r.registration_id,r.url,r.account,r.oauth FROM allowed a
        LEFT JOIN permissions.mcp_registrations r ON r.agent_id=a.agent_id AND r.route=$2 AND r.revoked_at IS NULL" };
}
pub(crate) use active_mcp;
