//! What an agent may do with one Desk file (lina#26), in `permissions.desk_grants`. A row is for the file as it
//! exists: it names the commit that put the file at its path, so a different file at the same path and a moved file
//! have none. Besides its rows, an agent reads the files of the goals it keeps, as `open` already lets it.

use uuid::Uuid;

use crate::forge::Git;
use crate::store::{self, Store, StoreError};
use crate::views::{Access, Can, FileRef};

const MAY: &str = "SELECT EXISTS (
        SELECT FROM permissions.desk_grants
        WHERE agent_id = $1 AND repo = $2 AND path = $3 AND born = $4 AND revoked_at IS NULL
          AND (can = 'edit' OR NOT $5))";
/// A file of a goal the agent keeps: `<goal id>/<name>` in the repository the artifact row names.
const KEPT: &str = "SELECT EXISTS (
        SELECT FROM goals.artifacts a JOIN goals.runs r USING (run_id) JOIN goals.tasks t USING (task_id)
            JOIN goals.goals g USING (goal_id)
        WHERE g.goal_id = $1 AND a.name = $2 AND a.repo = $3 AND g.agent = $4
          AND r.state IN ('proven', 'accepted'))";
const ALLOW: &str = "INSERT INTO permissions.desk_grants (agent_id, repo, path, born, can, granted_by)
    VALUES ($1, $2, $3, $4, $5, $6)
    ON CONFLICT (agent_id, repo, path, born) DO UPDATE
        SET can = EXCLUDED.can, granted_by = EXCLUDED.granted_by, granted_at = now(), revoked_at = NULL";
const REVOKE: &str = "UPDATE permissions.desk_grants SET revoked_at = now()
    WHERE agent_id = $1 AND repo = $2 AND path = $3 AND revoked_at IS NULL";

/// `by` of a file the core made for a view of the agent.
const CORE: &str = "core";

/// Permissions' answer for the Desk, read from the store and the forge at the time of each call.
pub struct DeskAccess<'a> {
    pub store: &'a Store,
    pub forge: &'a Git,
}

fn word(can: Can) -> &'static str {
    match can {
        Can::Read => "read",
        Can::Edit => "edit",
    }
}

impl DeskAccess<'_> {
    /// The owner allows an agent a file. False when the file is not there to allow.
    pub async fn allow(
        &self,
        agent: &str,
        file: &FileRef,
        can: Can,
        by: &str,
    ) -> Result<bool, StoreError> {
        let Ok(Some(born)) = self.forge.born(&file.repo, &file.path).await else {
            return Ok(false);
        };
        let row: [&(dyn tokio_postgres::types::ToSql + Sync); 6] =
            [&agent, &file.repo, &file.path, &born, &word(can), &by];
        self.store
            .shared(async |tx| Ok(tx.execute(ALLOW, &row).await?))
            .await?;
        Ok(true)
    }

    /// The owner takes back what an agent was allowed on a file. False when it was allowed nothing.
    pub async fn revoke(&self, agent: &str, file: &FileRef) -> Result<bool, StoreError> {
        self.store
            .shared(async |tx| {
                Ok(tx
                    .execute(REVOKE, &[&agent, &file.repo, &file.path])
                    .await?
                    > 0)
            })
            .await
    }

    async fn asked(&self, agent: &str, file: &FileRef, can: Can) -> Result<bool, StoreError> {
        let Ok(Some(born)) = self.forge.born(&file.repo, &file.path).await else {
            return Ok(false);
        };
        let kept = file
            .path
            .split_once('/')
            .and_then(|(goal, name)| Some((Uuid::parse_str(goal).ok()?, name)));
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
                let Some((goal, name)) = kept else {
                    return Ok(false);
                };
                Ok(tx
                    .query_one(KEPT, &[&goal, &name, &file.repo, &agent])
                    .await?
                    .get(0))
            })
            .await
    }
}

impl Access for DeskAccess<'_> {
    /// Anything that cannot be read, the store or the forge, is a no.
    async fn may(&self, agent: &str, file: &FileRef, can: Can) -> bool {
        self.asked(agent, file, can).await.unwrap_or_else(|error| {
            store::report(&error);
            false
        })
    }

    async fn made(&self, agent: &str, file: &FileRef) {
        if let Err(error) = self.allow(agent, file, Can::Edit, CORE).await {
            store::report(&error);
        }
    }
}
