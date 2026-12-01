//! The one store. SQL runs with an agent's rights only inside [`Store::scoped`].

use std::time::Duration;

use deadpool_postgres::{BuildError, Manager, Pool, PoolError};
use tokio_postgres::{Config, NoTls};

pub use deadpool_postgres::Transaction;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AgentId(String);

impl AgentId {
    pub fn new(id: impl Into<String>) -> Self {
        Self(id.into())
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

#[derive(Debug, thiserror::Error)]
pub enum StoreError {
    #[error("the store connection string must name the lina_app user")]
    NotAppDsn,
    #[error(transparent)]
    Postgres(#[from] tokio_postgres::Error),
    #[error(transparent)]
    Pool(#[from] PoolError),
    #[error(transparent)]
    Build(#[from] BuildError),
}

pub struct Store {
    pool: Pool,
}

impl Store {
    /// Refuses any user but lina_app, which owns no table, so row-level security always applies.
    pub async fn connect(app_dsn: &str, pool_size: usize) -> Result<Store, StoreError> {
        let mut config: Config = app_dsn.parse().map_err(|_| StoreError::NotAppDsn)?;
        if config.get_user() != Some("lina_app") {
            return Err(StoreError::NotAppDsn);
        }
        config.connect_timeout(Duration::from_secs(10));
        let pool = Pool::builder(Manager::new(config, NoTls))
            .max_size(pool_size)
            .build()?;
        // A store that cannot be reached fails here, not at the first request.
        drop(pool.get().await?);
        Ok(Store { pool })
    }

    /// One transaction with `lina.agent_id` set for that transaction only.
    /// It commits when `work` returns Ok. In every other case it rolls back.
    pub async fn scoped<R>(
        &self,
        agent: &AgentId,
        work: impl AsyncFnOnce(&Transaction<'_>) -> Result<R, StoreError>,
    ) -> Result<R, StoreError> {
        let mut client = self.pool.get().await?;
        // A dropped transaction queues its ROLLBACK ahead of the connection's next use; a raw BEGIN would not.
        let transaction = client.transaction().await?;
        transaction
            .query_one(
                "SELECT set_config('lina.agent_id', $1, true)",
                &[&agent.as_str()],
            )
            .await?;
        let result = work(&transaction).await?;
        transaction.commit().await?;
        Ok(result)
    }
}
