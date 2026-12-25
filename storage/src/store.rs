use std::error::Error;
use std::iter;
use std::time::Duration;

use deadpool_postgres::{BuildError, Manager, Object, Pool, PoolError};
use serde::Serialize;
use tokio::runtime::Handle;
use tokio::sync::watch;
use tokio::task::JoinHandle;
use tokio_postgres::{Client, Config, NoTls, Row};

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
    #[error("goal {0} has no reading")]
    MissingGoalReading(uuid::Uuid),
    #[error("run {0} was claimed without the browser profile its task needs")]
    ProfileNotHeld(uuid::Uuid),
    #[error("the settings hold invalid spending limits: {0}")]
    InvalidSpending(String),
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

/// Refuses any user except `lina_app` so row-level security always applies.
fn app_config(app_dsn: &str) -> Result<Config, StoreError> {
    let mut cfg: Config = app_dsn.parse().map_err(|_| StoreError::NotAppDsn)?;
    if cfg.get_user() != Some("lina_app") {
        return Err(StoreError::NotAppDsn);
    }
    cfg.connect_timeout(Duration::from_secs(10));
    Ok(cfg)
}

async fn build_pool(cfg: Config, pool_size: usize) -> Result<Pool, StoreError> {
    let pool = Pool::builder(Manager::new(cfg, NoTls))
        .max_size(pool_size)
        .build()?;
    drop(pool.get().await?);
    Ok(pool)
}

#[derive(Clone)]
pub struct OwnerStore {
    pool: Pool,
}

impl OwnerStore {
    pub async fn connect(config: Config, pool_size: usize) -> Result<Self, StoreError> {
        Ok(Self {
            pool: build_pool(config, pool_size).await?,
        })
    }
    pub async fn client(&self) -> Result<Object, StoreError> {
        Ok(self.pool.get().await?)
    }
}

const TRY_LOCK: &str = "SELECT pg_try_advisory_lock(hashtextextended('lina.core', 0))";

/// Covers TCP close detection on a crashed prior core while refusing a living second core soon.
pub const LOCK_WAIT: Duration = Duration::from_secs(5);

pub struct CoreLock {
    client: Client,
    queue: watch::Receiver<()>,
    connection: JoinHandle<Result<(), tokio_postgres::Error>>,
}

impl CoreLock {
    pub async fn acquire(app_dsn: &str) -> Result<CoreLock, StoreError> {
        let (client, mut connection) = app_config(app_dsn)?.connect(NoTls).await?;
        // The core already keeps this connection for its lifetime. No pooled
        // connection belongs to an idle node, even with a pool of one.
        let (changed, queue) = watch::channel(());
        let connection = tokio::spawn(async move {
            while let Some(message) = std::future::poll_fn(|cx| connection.poll_message(cx)).await {
                if let tokio_postgres::AsyncMessage::Notification(n) = message?
                    && n.channel() == "lina_run_queued"
                {
                    changed.send_replace(());
                }
            }
            Ok(())
        });
        let deadline = tokio::time::Instant::now() + LOCK_WAIT;
        loop {
            if client.query_one(TRY_LOCK, &[]).await?.get::<_, bool>(0) {
                break;
            }
            if tokio::time::Instant::now() >= deadline {
                return Err(StoreError::Locked);
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        Ok(CoreLock {
            client,
            queue,
            connection,
        })
    }

    /// Whether a core serves the store `client` is connected to. Takes nothing.
    pub async fn is_held(client: &Client) -> Result<bool, StoreError> {
        if !client.query_one(TRY_LOCK, &[]).await?.get::<_, bool>(0) {
            return Ok(true);
        }
        let unlock = "SELECT pg_advisory_unlock(hashtextextended('lina.core', 0))";
        client.query_one(unlock, &[]).await?;
        Ok(false)
    }

    pub async fn execute(&self, sql: &str) -> Result<u64, StoreError> {
        Ok(self.client.execute(sql, &[]).await?)
    }

    pub async fn query(&self, sql: &str) -> Result<Vec<Row>, StoreError> {
        Ok(self.client.query(sql, &[]).await?)
    }

    pub async fn listen(&self) -> Result<watch::Receiver<()>, StoreError> {
        self.client.batch_execute("LISTEN lina_run_queued").await?;
        Ok(self.queue.clone())
    }

    pub async fn lost(self) -> StoreError {
        match self.connection.await {
            Ok(Err(error)) => error.into(),
            _ => StoreError::LockLost,
        }
    }
}

#[derive(Serialize)]
pub struct EventRow {
    #[serde(skip)]
    pub seq: i64,
    pub source: String,
    pub kind: String,
    pub id: String,
    pub at: i64,
}

/// Closes and cancels an uncommitted dropped connection so aborted statements cannot hold locks.
struct Lease(Option<Object>);

impl Drop for Lease {
    fn drop(&mut self) {
        if let Some(obj) = self.0.take() {
            let cancel = obj.cancel_token();
            drop(Object::take(obj));
            if let Ok(rt) = Handle::try_current() {
                rt.spawn(async move {
                    let _ = cancel.cancel_query(NoTls).await;
                });
            }
        }
    }
}

pub async fn scope(transaction: &Transaction<'_>, agent: &AgentId) -> Result<(), StoreError> {
    let sql = "SELECT set_config('lina.agent_id', $1, true)";
    transaction.query_one(sql, &[&agent.as_str()]).await?;
    Ok(())
}

/// Runs `work` in `agent`'s scope, then puts back the scope the transaction had, on an error too, so nothing the
/// transaction does after it reads or writes as that agent.
pub async fn within<R>(
    transaction: &Transaction<'_>,
    agent: &AgentId,
    work: impl AsyncFnOnce() -> Result<R, StoreError>,
) -> Result<R, StoreError> {
    let current = "SELECT current_setting('lina.agent_id', true)";
    let was: Option<String> = transaction.query_one(current, &[]).await?.get(0);
    scope(transaction, agent).await?;
    let done = work().await;
    let back = "SELECT set_config('lina.agent_id', $1, true)";
    let put_back = transaction
        .query_one(back, &[&was.unwrap_or_default()])
        .await;
    let done = done?;
    put_back?;
    Ok(done)
}

#[derive(Clone)]
pub struct Store {
    pub queue: Option<watch::Receiver<()>>,
    pool: Pool,
    wake: watch::Sender<()>,
}

impl Store {
    #[doc(hidden)]
    pub fn unconnected() -> Self {
        let cfg =
            app_config("postgres://lina_app@127.0.0.1/lina").expect("test DSN names lina_app");
        let pool = Pool::builder(Manager::new(cfg, NoTls))
            .max_size(1)
            .build()
            .expect("unconnected pool builds without a server");
        Self {
            queue: None,
            pool,
            wake: watch::Sender::new(()),
        }
    }

    pub async fn connect(app_dsn: &str, pool_size: usize) -> Result<Store, StoreError> {
        let pool = build_pool(app_config(app_dsn)?, pool_size).await?;
        Ok(Store {
            queue: None,
            pool,
            wake: watch::Sender::new(()),
        })
    }

    pub fn with_queue(mut self, queue: watch::Receiver<()>) -> Self {
        self.queue = Some(queue);
        self
    }

    pub async fn scoped<R>(
        &self,
        agent: &AgentId,
        work: impl AsyncFnOnce(&Transaction<'_>) -> Result<R, StoreError>,
    ) -> Result<R, StoreError> {
        self.transaction(Some(agent), true, work).await
    }

    /// Runs `work` in an agent-scoped transaction, rolling back instead of committing on `Ok(Err(_))`.
    pub async fn scoped_attempt<R, E>(
        &self,
        agent: &AgentId,
        work: impl AsyncFnOnce(&Transaction<'_>) -> Result<Result<R, E>, StoreError>,
    ) -> Result<Result<R, E>, StoreError> {
        let mut lease = Lease(Some(self.pool.get().await?));
        let client = lease
            .0
            .as_mut()
            .expect("lease holds its connection until it ends");
        let tx = client.transaction().await?;
        scope(&tx, agent).await?;
        match work(&tx).await? {
            Ok(value) => {
                tx.commit().await?;
                drop(lease.0.take());
                self.notify();
                Ok(Ok(value))
            }
            Err(err) => {
                tx.rollback().await?;
                drop(lease.0.take());
                Ok(Err(err))
            }
        }
    }

    pub async fn shared<R>(
        &self,
        work: impl AsyncFnOnce(&Transaction<'_>) -> Result<R, StoreError>,
    ) -> Result<R, StoreError> {
        self.transaction(None, true, work).await
    }

    /// Runs a shared transaction without waking event streams after commit.
    pub async fn shared_quiet<R>(
        &self,
        work: impl AsyncFnOnce(&Transaction<'_>) -> Result<R, StoreError>,
    ) -> Result<R, StoreError> {
        self.transaction(None, false, work).await
    }

    async fn transaction<R>(
        &self,
        agent: Option<&AgentId>,
        notify: bool,
        work: impl AsyncFnOnce(&Transaction<'_>) -> Result<R, StoreError>,
    ) -> Result<R, StoreError> {
        let mut lease = Lease(Some(self.pool.get().await?));
        let client = lease
            .0
            .as_mut()
            .expect("lease holds its connection until it ends");
        let tx = client.transaction().await?;
        if let Some(agent) = agent {
            scope(&tx, agent).await?;
        }
        let result = work(&tx).await?;
        tx.commit().await?;
        drop(lease.0.take());
        if notify {
            self.notify();
        }
        Ok(result)
    }

    pub fn notify(&self) {
        self.wake.send_replace(());
    }

    pub fn subscribe(&self) -> watch::Receiver<()> {
        self.wake.subscribe()
    }

    pub async fn last_event(&self) -> Result<i64, StoreError> {
        let sql = "SELECT coalesce(max(seq), 0) FROM public.events";
        Ok(self.pool.get().await?.query_one(sql, &[]).await?.get(0))
    }

    pub async fn events_after(&self, seq: i64) -> Result<Vec<EventRow>, StoreError> {
        let sql = "SELECT seq, source, kind, id, floor(extract(epoch FROM at))::bigint FROM public.events WHERE seq > $1 ORDER BY seq";
        let rows = self.pool.get().await?.query(sql, &[&seq]).await?;
        Ok(rows
            .iter()
            .map(|r| EventRow {
                seq: r.get(0),
                source: r.get(1),
                kind: r.get(2),
                id: r.get(3),
                at: r.get(4),
            })
            .collect())
    }
}

pub const STORE_FAILED: &str = "the store failed; the core's log has the detail";

pub fn report(error: &StoreError) {
    eprintln!("lina-core: {}", detail(error));
}

pub fn detail(error: &dyn Error) -> String {
    iter::successors(error.source(), |&c| c.source())
        .fold(error.to_string(), |msg, c| format!("{msg}: {c}"))
}

pub fn stored(error: StoreError) -> String {
    report(&error);
    STORE_FAILED.to_owned()
}
