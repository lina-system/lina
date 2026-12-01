//! The one store. SQL runs with an agent's rights only inside [`Store::scoped`].

use std::time::Duration;

use deadpool_postgres::{BuildError, Manager, Pool, PoolError};
use tokio::task::JoinHandle;
use tokio_postgres::{Client, Config, NoTls};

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
    #[error("another core holds this store")]
    Locked,
    #[error("the connection that holds the core lock ended")]
    LockLost,
    #[error(transparent)]
    Postgres(#[from] tokio_postgres::Error),
    #[error(transparent)]
    Pool(#[from] PoolError),
    #[error(transparent)]
    Build(#[from] BuildError),
}

/// Refuses any user but lina_app, which owns no table, so row-level security always applies.
fn app_config(app_dsn: &str) -> Result<Config, StoreError> {
    let mut config: Config = app_dsn.parse().map_err(|_| StoreError::NotAppDsn)?;
    if config.get_user() != Some("lina_app") {
        return Err(StoreError::NotAppDsn);
    }
    config.connect_timeout(Duration::from_secs(10));
    Ok(config)
}

/// The one core of a store: a session-level advisory lock on a connection outside the pool. The lock ends with that
/// connection, so a turn left unfinished when it was taken belongs to a core that died.
pub struct CoreLock {
    _client: Client,
    connection: JoinHandle<Result<(), tokio_postgres::Error>>,
}

impl CoreLock {
    /// Takes the lock, then ends every turn left queued or running as interrupted.
    pub async fn take(app_dsn: &str) -> Result<CoreLock, StoreError> {
        let (client, connection) = app_config(app_dsn)?.connect(NoTls).await?;
        let connection = tokio::spawn(connection);
        let locked: bool = client
            .query_one(
                "SELECT pg_try_advisory_lock(hashtextextended('lina.core', 0))",
                &[],
            )
            .await?
            .get(0);
        if !locked {
            return Err(StoreError::Locked);
        }
        client.execute("SELECT memory.recover_turns()", &[]).await?;
        Ok(CoreLock {
            _client: client,
            connection,
        })
    }

    /// Returns when the lock's connection ends; the lock has then ended with it.
    pub async fn lost(self) -> StoreError {
        match self.connection.await {
            Ok(Err(error)) => error.into(),
            _ => StoreError::LockLost,
        }
    }
}

pub struct Store {
    pool: Pool,
}

impl Store {
    pub async fn connect(app_dsn: &str, pool_size: usize) -> Result<Store, StoreError> {
        let config = app_config(app_dsn)?;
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
