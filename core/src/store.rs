use std::ops::{Deref, DerefMut};
use std::sync::Arc;

use tokio::sync::{Mutex, watch};
use tokio_postgres::Row;

pub use lina_storage::store::{
    AgentId, EventRow, LOCK_WAIT, OwnerStore, STORE_FAILED, StoreError, Transaction, detail,
    report, scope, stored, within,
};

#[derive(Clone)]
pub struct Store {
    inner: lina_storage::store::Store,
    pub(crate) copies: Arc<crate::nodes::copies::Exchange>,
    /// Held by the one `events::announce` that may use a connection.
    pub(crate) announcing: Arc<Mutex<()>>,
}

impl Store {
    #[cfg(test)]
    pub(crate) fn unconnected() -> Self {
        Self {
            inner: lina_storage::store::Store::unconnected(),
            copies: Arc::default(),
            announcing: Arc::default(),
        }
    }

    pub async fn connect(app_dsn: &str, pool_size: usize) -> Result<Store, StoreError> {
        Ok(Self {
            inner: lina_storage::store::Store::connect(app_dsn, pool_size).await?,
            copies: Arc::default(),
            announcing: Arc::default(),
        })
    }

    pub fn with_queue(mut self, queue: watch::Receiver<()>) -> Self {
        self.inner = self.inner.with_queue(queue);
        self
    }
}

impl Deref for Store {
    type Target = lina_storage::store::Store;

    fn deref(&self) -> &Self::Target {
        &self.inner
    }
}

impl DerefMut for Store {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.inner
    }
}

pub struct CoreLock(lina_storage::store::CoreLock);

impl CoreLock {
    pub async fn take(app_dsn: &str) -> Result<CoreLock, StoreError> {
        Self::take_after(app_dsn, async |_| Ok(())).await
    }

    /// Takes the lock and runs `first` before the turns a stopped core left open are settled.
    pub async fn take_after(
        app_dsn: &str,
        first: impl AsyncFnOnce(&CoreLock) -> Result<(), StoreError>,
    ) -> Result<CoreLock, StoreError> {
        let lock = CoreLock(lina_storage::store::CoreLock::acquire(app_dsn).await?);
        first(&lock).await?;
        // A forget of the core before this one may still run in the store, so its lock comes first, as at any turn's end.
        lock.0
            .execute(
                "SELECT talk.recover_turns() FROM (
                    SELECT pg_advisory_xact_lock(hashtextextended('talk.forget_quoted_results', 0)) OFFSET 0
                ) AS forgets",
            )
            .await?;
        Ok(lock)
    }

    pub(crate) async fn query(&self, sql: &str) -> Result<Vec<Row>, StoreError> {
        self.0.query(sql).await
    }

    /// Whether a core serves the store `client` is connected to.
    pub async fn is_held(client: &tokio_postgres::Client) -> Result<bool, StoreError> {
        lina_storage::store::CoreLock::is_held(client).await
    }

    pub async fn listen(&self) -> Result<watch::Receiver<()>, StoreError> {
        self.0.listen().await
    }

    pub async fn lost(self) -> StoreError {
        self.0.lost().await
    }
}
