use super::ssrf::{SystemDnsResolver, check_oauth_endpoint, is_public_mcp_url, pinned_client};
use crate::permissions::{ask::Question, redact};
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
}

fn endpoint(text: &str) -> Result<Url, &'static str> {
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
        let provider = metadata(&resource, &issuer, "oauth-authorization-server").await?;
        if provider["issuer"]
            .as_str()
            .and_then(|s| Url::parse(s).ok())
            .as_ref()
            != Some(&issuer)
        {
            return Err(INVALID);
        }
        let oauth: Provider = serde_json::from_value(provider).map_err(|_| INVALID)?;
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
            target: format!("MCP server {}", self.route),
            summary: format!(
                "Connect {} ({}) via OAuth as {} for {} only. Untrusted. Sign-in required.\nRequested scopes: none specified. The default scopes are unknown.\n{details}",
                self.route, self.url, self.account, agent
            ),
            code: Some("mcp_connect"),
            data: Some(json!(self)),
        }
    }
}

use super::{GrantKey, McpOAuthRuntime};
use crate::store::{AgentId, OwnerStore};

async fn lock_agent_settings(
    db: &mut deadpool_postgres::Object,
) -> Result<crate::store::Transaction<'_>, &'static str> {
    let tx = db.transaction().await.map_err(|_| FAILED)?;
    tx.execute(crate::events::LOCK, &[])
        .await
        .map_err(|_| FAILED)?;
    Ok(tx)
}

const CONFLICT: &str =
    "This server name or connection is already in use. Check the existing connection.";
const FAILED: &str = "Could not save the MCP connection.";

impl Registration {
    pub(crate) async fn install(
        &self,
        runtime: &McpOAuthRuntime,
        owner: &OwnerStore,
        agent: &AgentId,
        approval: uuid::Uuid,
    ) -> Result<(), &'static str> {
        let mut db = owner.client().await.map_err(|_| FAILED)?;
        let tx = lock_agent_settings(&mut db).await?;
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
             SELECT todo_id,keeper,$4,$5,$6,$7 FROM goals.todos
             WHERE todo_id=$1 AND keeper=$2 AND answer='approve' AND state='done'
             AND approval->>'code'='mcp_connect' AND approval->'data'=$3
             ON CONFLICT DO NOTHING",
            &[&approval, &agent.as_str(), &json!(self), &self.route, &self.url, &self.account, &json!(self.oauth)],
        ).await.map_err(|_| FAILED)?;
        if saved != 1 {
            return Err(CONFLICT);
        }
        let changed = tx
            .execute(
                "UPDATE world.agents SET mcp_servers=array_append(mcp_servers,$2)
            WHERE agent_id=$1 AND deleted_at IS NULL AND NOT EXISTS
            (SELECT FROM world.agents WHERE $2=ANY(mcp_servers))",
                &[&agent.as_str(), &self.route],
            )
            .await
            .map_err(|_| FAILED)?;
        if changed != 1 {
            return Err(CONFLICT);
        }
        tx.commit().await.map_err(|_| FAILED)
    }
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

impl McpOAuthRuntime {
    pub(crate) async fn remove_connection(
        &self,
        mut key: GrantKey,
        turn: uuid::Uuid,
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
        let row = tx.query_opt(
            "SELECT m.native#>>'{input,parts,0,text}', r.registration_id
             FROM talk.turns t JOIN talk.messages m USING(turn_id)
             JOIN permissions.mcp_registrations r ON r.agent_id=t.agent_id AND r.registered_at<=t.created_at
                AND r.revoked_at IS NULL AND r.route=$4 AND r.account=$5 AND r.url=$6
             WHERE t.turn_id=$1 AND t.agent_id=$2 AND m.uid=$3 AND m.speaker='owner'
             AND m.native->'owner_device'='true'::jsonb AND jsonb_array_length(m.native#>'{input,parts}')=1",
             &[&turn, &key.agent, &message, &key.route, &key.account, &url]
        ).await.map_err(|_| FAILED)?.ok_or(DENIED)?;
        if !removal_order(row.get(0), &key, url) {
            return Err(DENIED);
        }
        let changed = tx
            .execute(
                "UPDATE world.agents SET mcp_servers=array_remove(mcp_servers,$2)
            WHERE agent_id=$1 AND $2=ANY(mcp_servers) AND NOT EXISTS
            (SELECT FROM world.agents WHERE agent_id<>$1 AND $2=ANY(mcp_servers))",
                &[&key.agent, &key.route],
            )
            .await
            .map_err(|_| FAILED)?;
        if changed != 1 {
            return Err(DENIED);
        }
        let approval: uuid::Uuid = row.get(1);
        tx.execute(
            "UPDATE permissions.mcp_registrations SET revoked_at=clock_timestamp() WHERE registration_id=$1",
            &[&approval],
        ).await.map_err(|_|FAILED)?;
        tx.commit().await.map_err(|_| FAILED)?;
        key.registration = Some(approval);
        if let Some(id) = self.store.find_grant_id(&key).map_err(|_| FAILED)? {
            self.proxy.revoke_grant(id).await.map_err(|_| FAILED)?;
        }
        Ok(())
    }
}
