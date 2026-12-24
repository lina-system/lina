use crate::permissions::mcp_oauth::{
    GrantKey, McpOAuthRuntime,
    registration::{self, CONFLICT, FAILED, Registration, Revoked},
    store::Source,
};
use crate::store::{AgentId, OwnerStore, Store, StoreError};
use crate::world::agent;
use serde_json::json;
use uuid::Uuid;

pub(crate) struct Registry(pub(crate) Store);

impl Registry {
    pub(crate) async fn source(&self, agent: &str, route: &str) -> Result<Source, StoreError> {
        let sql = concat!(
            "WITH allowed AS (",
            agent::allowed_mcp_agent!(),
            ") ",
            registration::active_mcp!()
        );
        self.0
            .scoped(&AgentId::new(agent), async |tx| {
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
            })
            .await
    }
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
        registration::close_install(&tx, approval)
            .await
            .map_err(|_| FAILED)?;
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
        let tx = lock_agent_settings(&mut db).await?;
        let (words, at) = crate::talk::input::owner_instruction(&tx, &key.agent, turn, message)
            .await
            .map_err(|_| FAILED)?
            .ok_or(DENIED)?;
        let revoked = registration::revoke(&tx, &key, url, &words, at)
            .await
            .map_err(|_| FAILED)?
            .ok_or(DENIED)?;
        let Revoked::Registration(approval) = revoked else {
            // The approval left nothing else behind, but another connection can hold its name.
            let listed = agent::lists_mcp_server(&tx, &key.agent, &key.route)
                .await
                .map_err(|_| FAILED)?;
            tx.commit().await.map_err(|_| FAILED)?;
            return if listed { Err(STILL_LISTED) } else { Ok(()) };
        };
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
