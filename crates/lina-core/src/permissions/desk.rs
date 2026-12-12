//! What an agent may do with one Desk file (lina#26), in `permissions.desk_grants`. An allowance is for the file as
//! it exists: its row names the commit that put the file at its path, so a different file at the same path and a
//! moved file have none. Every allowance and every revocation stays as a row. Besides its rows, an agent reads the
//! files of the goals it keeps, as `open` already lets it.

use serde_json::{Value, json};
use tokio_postgres::types::Json;
use uuid::Uuid;

use crate::forge::Git;
use crate::store::{self, AgentId, Store, StoreError, Transaction};
use crate::views::{Access, Can, FileRef};

const MAY: &str = "SELECT EXISTS (
        SELECT FROM permissions.desk_grants
        WHERE agent_id = $1 AND repo = $2 AND path = $3 AND born = $4 AND revoked_at IS NULL
          AND (can = 'edit' OR NOT $5))";
/// The agents that keep the goal a file is a result of: `<goal id>/<name>` in the repository the artifact row names.
const KEEPERS: &str = "SELECT DISTINCT g.agent
    FROM goals.artifacts a JOIN goals.runs r USING (run_id) JOIN goals.tasks t USING (task_id)
        JOIN goals.goals g USING (goal_id)
    WHERE g.goal_id = $1 AND a.name = $2 AND a.repo = $3 AND r.state IN ('proven', 'accepted')";
/// Asked in the agent's own scope, where the row of an agent is visible.
const AGENT: &str =
    "SELECT EXISTS (SELECT FROM world.agents WHERE agent_id = $1 AND deleted_at IS NULL)";
/// Ends what is in force for the agent at the path, but for the very allowance that is asked for.
const SUPERSEDE: &str = "UPDATE permissions.desk_grants SET revoked_at = now(), revoked_by = $6
    WHERE agent_id = $1 AND repo = $2 AND path = $3 AND revoked_at IS NULL AND (born <> $4 OR can <> $5)";
const ALLOW: &str =
    "INSERT INTO permissions.desk_grants (agent_id, repo, path, born, can, granted_by)
    VALUES ($1, $2, $3, $4, $5, $6)
    ON CONFLICT (agent_id, repo, path, born) WHERE revoked_at IS NULL DO NOTHING";
const REVOKE: &str = "UPDATE permissions.desk_grants SET revoked_at = now(), revoked_by = $4
    WHERE agent_id = $1 AND repo = $2 AND path = $3 AND revoked_at IS NULL";
const IN_FORCE: &str =
    "SELECT agent_id, can, granted_by ->> 'kind', floor(extract(epoch FROM granted_at))::bigint
    FROM permissions.desk_grants
    WHERE repo = $1 AND path = $2 AND born = $3 AND revoked_at IS NULL ORDER BY agent_id";

/// Permissions' answer for the Desk, read from the store at the time of each call.
pub struct DeskAccess<'a> {
    pub store: &'a Store,
    pub forge: &'a Git,
}

/// One agent's access to a file as it is now, and where it comes from.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Allowed {
    pub agent: String,
    pub can: Can,
    pub from: From,
    /// Seconds since the epoch; `None` for the keeper of a goal, whose access is no row.
    pub at: Option<i64>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum From {
    /// The owner allowed it from a device.
    Owner,
    /// The core made the file for a view of the agent.
    Core,
    /// The file is a result of a goal the agent keeps.
    Goal,
}

fn word(can: Can) -> &'static str {
    match can {
        Can::Read => "read",
        Can::Edit => "edit",
    }
}

/// The goal and the name of a file that can be a goal's result.
fn result_of(file: &FileRef) -> Option<(Uuid, &str)> {
    let (goal, name) = file.path.split_once('/')?;
    Some((Uuid::parse_str(goal).ok()?, name))
}

async fn keepers(tx: &Transaction<'_>, file: &FileRef) -> Result<Vec<String>, StoreError> {
    let Some((goal, name)) = result_of(file) else {
        return Ok(Vec::new());
    };
    let rows = tx.query(KEEPERS, &[&goal, &name, &file.repo]).await?;
    Ok(rows.iter().map(|row| row.get(0)).collect())
}

impl DeskAccess<'_> {
    /// One allowance for the file that `born` put at its path, by `by`. What the agent already holds there with
    /// another reach ends, and the very allowance that is in force stays as it is. False when there is no such
    /// agent.
    pub async fn allow(
        &self,
        agent: &str,
        file: &FileRef,
        born: &str,
        can: Can,
        by: &Value,
    ) -> Result<bool, StoreError> {
        let (can, by) = (word(can), Json(by));
        let row: [&(dyn tokio_postgres::types::ToSql + Sync); 6] =
            [&agent, &file.repo, &file.path, &born, &can, &by];
        let known: bool = self
            .store
            .scoped(&AgentId::new(agent), async |tx| {
                Ok(tx.query_one(AGENT, &[&agent]).await?.get(0))
            })
            .await?;
        if !known {
            return Ok(false);
        }
        self.store
            .shared(async |tx| {
                tx.execute(SUPERSEDE, &row).await?;
                tx.execute(ALLOW, &row).await?;
                Ok(true)
            })
            .await
    }

    /// Takes back what an agent was allowed at a path, by `by`. False when it was allowed nothing there.
    pub async fn revoke(
        &self,
        agent: &str,
        file: &FileRef,
        by: &Value,
    ) -> Result<bool, StoreError> {
        let by = Json(by);
        self.store
            .shared(async |tx| {
                Ok(tx
                    .execute(REVOKE, &[&agent, &file.repo, &file.path, &by])
                    .await?
                    > 0)
            })
            .await
    }

    /// Who may read or edit the file that `born` put at its path, now.
    pub async fn allowed(&self, file: &FileRef, born: &str) -> Result<Vec<Allowed>, StoreError> {
        self.store
            .shared(async |tx| {
                let rows = tx.query(IN_FORCE, &[&file.repo, &file.path, &born]).await?;
                let mut allowed: Vec<Allowed> = rows
                    .iter()
                    .map(|row| Allowed {
                        agent: row.get(0),
                        can: match row.get::<_, &str>(1) {
                            "edit" => Can::Edit,
                            _ => Can::Read,
                        },
                        from: match row.get::<_, Option<&str>>(2) {
                            Some("core") => From::Core,
                            _ => From::Owner,
                        },
                        at: Some(row.get(3)),
                    })
                    .collect();
                allowed.extend(keepers(tx, file).await?.into_iter().map(|agent| Allowed {
                    agent,
                    can: Can::Read,
                    from: From::Goal,
                    at: None,
                }));
                Ok(allowed)
            })
            .await
    }

    async fn asked(
        &self,
        agent: &str,
        file: &FileRef,
        born: &str,
        can: Can,
    ) -> Result<bool, StoreError> {
        self.store
            .shared(async |tx| {
                let edit = can == Can::Edit;
                let granted: bool = tx
                    .query_one(MAY, &[&agent, &file.repo, &file.path, &born, &edit])
                    .await?
                    .get(0);
                if granted || edit {
                    return Ok(granted);
                }
                Ok(keepers(tx, file)
                    .await?
                    .iter()
                    .any(|keeper| keeper == agent))
            })
            .await
    }
}

impl Access for DeskAccess<'_> {
    /// A store that cannot be read is a no.
    async fn may(&self, agent: &str, file: &FileRef, born: &str, can: Can) -> bool {
        self.asked(agent, file, born, can)
            .await
            .unwrap_or_else(|error| {
                store::report(&error);
                false
            })
    }

    async fn made(&self, agent: &str, file: &FileRef) {
        let Ok(Some(born)) = self.forge.born(&file.repo, &file.path).await else {
            return;
        };
        let by = json!({"kind": "core"});
        if let Err(error) = self.allow(agent, file, &born, Can::Edit, &by).await {
            store::report(&error);
        }
    }
}
