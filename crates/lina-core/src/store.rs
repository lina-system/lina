//! The one store. SQL runs with an agent's rights only inside [`Store::scoped`], and on the shared work record inside
//! [`Store::shared`]; the reads of `memory.events`, which has no agent, are fixed statements, and the store wakes the
//! events sockets after each commit.

use std::error::Error;
use std::iter;
use std::time::Duration;

use deadpool_postgres::{BuildError, Manager, Object, Pool, PoolError};
use serde::Serialize;
use tokio::runtime::Handle;
use tokio::sync::watch;
use tokio::task::JoinHandle;
use tokio_postgres::{Client, Config, NoTls};

pub use deadpool_postgres::Transaction;

const LAST_EVENT: &str = "SELECT coalesce(max(seq), 0) FROM memory.events";

const EVENTS_AFTER: &str = "SELECT seq, source, kind, id, floor(extract(epoch FROM at))::bigint
    FROM memory.events WHERE seq > $1 ORDER BY seq";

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

/// The owner's pool, for the writes of the owner's own paths that `lina_app` cannot make (`memory.agents`).
#[derive(Clone)]
pub struct OwnerStore {
    pool: Pool,
}

impl OwnerStore {
    pub async fn connect(config: Config, pool_size: usize) -> Result<Self, StoreError> {
        let pool = Pool::builder(Manager::new(config, NoTls))
            .max_size(pool_size)
            .build()?;
        drop(pool.get().await?);
        Ok(Self { pool })
    }

    pub async fn client(&self) -> Result<Object, StoreError> {
        Ok(self.pool.get().await?)
    }
}

/// How long a start tries for the core lock before it refuses. A core killed a moment ago still holds it until the
/// store's side of its connection notices the client is gone, which takes well under a second; a supervisor that
/// restarts a crashed core at once meets that moment. Five seconds covers it on a loaded host and still refuses a
/// second core beside a living one soon.
pub const LOCK_WAIT: Duration = Duration::from_secs(5);

/// The one core of a store: a session-level advisory lock on a connection outside the pool. The lock ends with that
/// connection, so a turn left unfinished when it was taken belongs to a core that died.
pub struct CoreLock {
    _client: Client,
    connection: JoinHandle<Result<(), tokio_postgres::Error>>,
}

impl CoreLock {
    /// Takes the lock, trying for up to [`LOCK_WAIT`], ends the process groups a crashed core's terminal commands left, then ends every turn left
    /// queued or running as interrupted.
    pub async fn take(app_dsn: &str) -> Result<CoreLock, StoreError> {
        let (client, connection) = app_config(app_dsn)?.connect(NoTls).await?;
        let connection = tokio::spawn(connection);
        let deadline = tokio::time::Instant::now() + LOCK_WAIT;
        loop {
            let locked: bool = client
                .query_one(
                    "SELECT pg_try_advisory_lock(hashtextextended('lina.core', 0))",
                    &[],
                )
                .await?
                .get(0);
            if locked {
                break;
            }
            if tokio::time::Instant::now() >= deadline {
                return Err(StoreError::Locked);
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        // The groups go first. recover_turns marks the calls unknown, and a crash between the two leaves them
        // staged, so the next start ends the groups again.
        let groups: Vec<(i32, String)> = client
            .query(
                "SELECT process_group, group_started FROM memory.staged_groups()",
                &[],
            )
            .await?
            .iter()
            .map(|row| (row.get(0), row.get(1)))
            .collect();
        tokio::task::spawn_blocking(move || crate::process::end_recorded(&groups))
            .await
            .expect("ending the process groups a crash left");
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

/// One row of `memory.events`; it serializes as the contract's `ChangeEvent`.
#[derive(Serialize)]
pub struct EventRow {
    #[serde(skip)]
    pub seq: i64,
    pub source: String,
    pub kind: String,
    pub id: String,
    /// Epoch seconds.
    pub at: i64,
}

/// A pooled connection that goes back to the pool only once its transaction committed. A transaction dropped
/// mid-statement leaves that statement running on the server with the transaction's locks, and closing the connection
/// does not stop it, so the connection is closed and the statement cancelled. The connection serves no later
/// transaction, so the cancel reaches none of theirs. Outside a runtime the cancel is not sent, since spawning there
/// panics.
struct Lease(Option<Object>);

impl Drop for Lease {
    fn drop(&mut self) {
        if let Some(object) = self.0.take() {
            let cancel = object.cancel_token();
            drop(Object::take(object));
            if let Ok(runtime) = Handle::try_current() {
                runtime.spawn(async move {
                    let _ = cancel.cancel_query(NoTls).await;
                });
            }
        }
    }
}

/// Sets whose rows the rest of the transaction reads and writes, until it ends or is set again.
pub(crate) async fn scope(
    transaction: &Transaction<'_>,
    agent: &AgentId,
) -> Result<(), StoreError> {
    transaction
        .query_one(
            "SELECT set_config('lina.agent_id', $1, true)",
            &[&agent.as_str()],
        )
        .await?;
    Ok(())
}

/// A handle on the pool; a clone shares the pool and the wake, for a tool whose run outlives the borrow of the turn.
#[derive(Clone)]
pub struct Store {
    pool: Pool,
    /// The core is the only writer of `memory.events`, so it wakes its own sockets after every commit.
    wake: watch::Sender<()>,
}

impl Store {
    /// A pool that is never asked for a connection. A test clones it into tool closures and must not query.
    #[cfg(test)]
    pub(crate) fn unconnected() -> Self {
        let config =
            app_config("postgres://lina_app@127.0.0.1/lina").expect("the test DSN names lina_app");
        let pool = Pool::builder(Manager::new(config, NoTls))
            .max_size(1)
            .build()
            .expect("an unconnected pool builds without a server");
        Self {
            pool,
            wake: watch::Sender::new(()),
        }
    }

    pub async fn connect(app_dsn: &str, pool_size: usize) -> Result<Store, StoreError> {
        let config = app_config(app_dsn)?;
        let pool = Pool::builder(Manager::new(config, NoTls))
            .max_size(pool_size)
            .build()?;
        // A store that cannot be reached fails here, not at the first request.
        drop(pool.get().await?);
        Ok(Store {
            pool,
            wake: watch::Sender::new(()),
        })
    }

    /// One transaction with `lina.agent_id` set for that transaction only.
    /// It commits when `work` returns Ok. In every other case it rolls back.
    pub async fn scoped<R>(
        &self,
        agent: &AgentId,
        work: impl AsyncFnOnce(&Transaction<'_>) -> Result<R, StoreError>,
    ) -> Result<R, StoreError> {
        self.transaction(Some(agent), work).await
    }

    /// One transaction with no character set, for the work record, which every character shares; every table with
    /// the agent policy shows no row in it. It commits and rolls back as [`Store::scoped`] does.
    pub async fn shared<R>(
        &self,
        work: impl AsyncFnOnce(&Transaction<'_>) -> Result<R, StoreError>,
    ) -> Result<R, StoreError> {
        self.transaction(None, work).await
    }

    async fn transaction<R>(
        &self,
        agent: Option<&AgentId>,
        work: impl AsyncFnOnce(&Transaction<'_>) -> Result<R, StoreError>,
    ) -> Result<R, StoreError> {
        let mut lease = Lease(Some(self.pool.get().await?));
        let client = lease
            .0
            .as_mut()
            .expect("the lease holds its connection until it ends");
        let transaction = client.transaction().await?;
        if let Some(agent) = agent {
            scope(&transaction, agent).await?;
        }
        let result = work(&transaction).await?;
        transaction.commit().await?;
        drop(lease.0.take());
        self.notify();
        Ok(result)
    }

    /// Wakes every events socket, for a write another connection committed.
    pub fn notify(&self) {
        self.wake.send_replace(());
    }

    /// A receiver that sees each wake from now on.
    pub fn subscribe(&self) -> watch::Receiver<()> {
        self.wake.subscribe()
    }

    /// The `seq` of the last event, or 0 when there is none.
    pub async fn last_event(&self) -> Result<i64, StoreError> {
        let client = self.pool.get().await?;
        Ok(client.query_one(LAST_EVENT, &[]).await?.get(0))
    }

    /// The events after `seq`, in order.
    pub async fn events_after(&self, seq: i64) -> Result<Vec<EventRow>, StoreError> {
        let client = self.pool.get().await?;
        let rows = client.query(EVENTS_AFTER, &[&seq]).await?;
        Ok(rows
            .iter()
            .map(|row| EventRow {
                seq: row.get(0),
                source: row.get(1),
                kind: row.get(2),
                id: row.get(3),
                at: row.get(4),
            })
            .collect())
    }
}

pub(crate) const STORE_FAILED: &str = "the store failed; the core's log has the detail";

/// The detail of a store error goes to stderr only; tokio-postgres keeps the server's message in the source.
pub(crate) fn report(error: &StoreError) {
    eprintln!("lina-core: {}", detail(error));
}

/// An error with every cause under it.
pub(crate) fn detail(error: &dyn Error) -> String {
    iter::successors(error.source(), |&cause| cause.source())
        .fold(error.to_string(), |message, cause| {
            format!("{message}: {cause}")
        })
}

pub(crate) fn stored(error: StoreError) -> String {
    report(&error);
    STORE_FAILED.to_owned()
}
