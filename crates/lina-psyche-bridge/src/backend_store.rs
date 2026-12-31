// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! The records of Psyche's shared backend in LINA's PostgreSQL: its delivery ledger, its clock and
//! its approval relay.
//!
//! [`BackendStore`] commits by itself. [`JoinedStore`] works in a transaction of the caller, so its
//! changes are saved or lost together with what else the caller writes there.
//!
//! A product table can have no unique key. Every commit therefore takes a lock that it keeps to the
//! end of its transaction, and compares the versions only then.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use lina_api::backend::{Fault, Uuid};
use psys_backend::Error;
use psys_backend::store::{Change, Row, Store};
use psys_outlets::BoxFuture;
use psys_storage::products;
use tokio::sync::Mutex;
use tokio::time::timeout;
use tokio_postgres::{Client, GenericClient, IsolationLevel, Transaction};

use crate::database::{Database, LEDGER, SourceState, down, failed, request_source};
use crate::writer::{Lock, no_source};

const WAIT: Duration = Duration::from_secs(30);

type Rows = Vec<(String, Row)>;

/// The store on a connection of its own. What a commit saved survives a crash.
///
/// The caller needs a Tokio runtime with a timer. While a [`JoinedStore`] has changes that are not
/// committed yet, a commit here waits for that transaction and fails after five seconds. So does
/// the first call after a lost connection. Any other read shows what was committed before.
pub struct BackendStore {
    /// `None` after a failure.
    client: Mutex<Option<Client>>,
    seat: i32,
    database: Arc<Database>,
}

impl BackendStore {
    /// Like the other stores, this must not be called inside an async runtime.
    pub fn open(database: Arc<Database>) -> Result<Self, Fault> {
        if database.register(LEDGER)? != SourceState::Live {
            return Err(down("the source of the ledger was withdrawn"));
        }
        let seat = lock_of(&database)?;
        let client = database.runtime.block_on(connect(&database, seat));
        Ok(Self {
            client: Mutex::new(Some(client.map_err(|error| down(error.to_string()))?)),
            seat,
            database,
        })
    }

    async fn run(&self, work: Work<'_>) -> Result<Rows, Error> {
        let mut place = self.client.lock().await;
        // It goes back only after a clean end. A call that is dropped half way drops it too.
        let mut client = match place.take().filter(|client| !client.is_closed()) {
            Some(client) => client,
            None => connect(&self.database, self.seat).await?,
        };
        let once = async {
            let tx = client
                .build_transaction()
                .isolation_level(IsolationLevel::ReadCommitted)
                .start()
                .await
                .map_err(unsure)?;
            scope(&tx, self.database.seat()).await?;
            let rows = work
                .run(&tx, self.database.seat(), self.seat, LEDGER)
                .await?;
            tx.commit().await.map_err(unsure)?;
            Ok(rows)
        };
        let result = timeout(WAIT, once)
            .await
            .unwrap_or_else(|_| Err(Error::Unsure("PostgreSQL did not answer in time".into())));
        if matches!(result, Ok(_) | Err(Error::Conflict)) {
            *place = Some(client);
        }
        result
    }
}

impl Store for BackendStore {
    fn get<'a>(&'a self, key: &'a str) -> BoxFuture<'a, Result<Option<Row>, Error>> {
        Box::pin(async move { Ok(first(self.run(Work::Get(key)).await?)) })
    }

    fn scan<'a>(&'a self, prefix: &'a str) -> BoxFuture<'a, Result<Rows, Error>> {
        Box::pin(self.run(Work::Scan(prefix)))
    }

    fn commit(&self, changes: Vec<Change>) -> BoxFuture<'_, Result<(), Error>> {
        Box::pin(async move { self.run(Work::Commit(&changes)).await.map(drop) })
    }

    fn durable(&self) -> bool {
        true
    }
}

/// The store inside an open transaction of the caller, who commits it.
///
/// After [`Error::Conflict`] nothing was changed and the transaction can go on. After
/// [`Error::Unsure`] or a withdrawn source PostgreSQL has given the transaction up: roll it back,
/// because committing it saves nothing and reports no error.
pub struct JoinedStore<'a> {
    tx: &'a Transaction<'a>,
    seat: i64,
    lock: i32,
    source: String,
}

impl<'a> JoinedStore<'a> {
    /// `tx` has to be on a connection of the role `lina_app` at the level READ COMMITTED. From here
    /// on it sees only the rows of LINA's seat.
    ///
    /// Rows that are created with a `request` are removed when that request is withdrawn, so text
    /// that comes from one belongs there. Its source has to be registered, which the journal does.
    /// Without a request they outlive every withdrawal.
    pub async fn join(
        database: &Database,
        tx: &'a Transaction<'a>,
        request: Option<Uuid>,
    ) -> Result<Self, Fault> {
        let level = tx
            .query_one(
                "SELECT pg_catalog.current_setting('transaction_isolation')",
                &[],
            )
            .await
            .map_err(|error| failed("reading the isolation level", &error))?;
        // Any other level goes on seeing the rows from before the lock.
        if level.get::<_, &str>(0) != "read committed" {
            return Err(down("the backend store needs a READ COMMITTED transaction"));
        }
        let seat = database.seat();
        scope(tx, seat)
            .await
            .map_err(|error| down(error.to_string()))?;
        Ok(Self {
            tx,
            seat,
            lock: lock_of(database)?,
            source: request.map_or_else(|| LEDGER.into(), request_source),
        })
    }

    async fn run(&self, work: Work<'_>) -> Result<Rows, Error> {
        work.run(self.tx, self.seat, self.lock, &self.source).await
    }
}

impl Store for JoinedStore<'_> {
    fn get<'a>(&'a self, key: &'a str) -> BoxFuture<'a, Result<Option<Row>, Error>> {
        Box::pin(async move { Ok(first(self.run(Work::Get(key)).await?)) })
    }

    fn scan<'a>(&'a self, prefix: &'a str) -> BoxFuture<'a, Result<Rows, Error>> {
        Box::pin(self.run(Work::Scan(prefix)))
    }

    fn commit(&self, changes: Vec<Change>) -> BoxFuture<'_, Result<(), Error>> {
        Box::pin(async move { self.run(Work::Commit(&changes)).await.map(drop) })
    }

    fn durable(&self) -> bool {
        false
    }
}

/// What both stores do in their transaction.
enum Work<'a> {
    Get(&'a str),
    Scan(&'a str),
    Commit(&'a [Change]),
}

impl Work<'_> {
    async fn run(
        self,
        tx: &Transaction<'_>,
        seat: i64,
        lock_id: i32,
        source: &str,
    ) -> Result<Rows, Error> {
        // PostgreSQL's text has no NUL, so no saved key has one, and asking would be an error.
        let (sql, text) = match self {
            Self::Get(text) | Self::Scan(text) if text.contains('\0') => return Ok(vec![]),
            Self::Get(key) => (
                "SELECT key, version, body FROM product_lina_permissions.backend_records
                 WHERE key = $1",
                key,
            ),
            Self::Scan(prefix) => (
                "SELECT key, version, body FROM product_lina_permissions.backend_records
                 WHERE pg_catalog.starts_with(key, $1) ORDER BY key COLLATE \"C\"",
                prefix,
            ),
            Self::Commit(changes) => {
                commit(tx, seat, lock_id, source, changes).await?;
                return Ok(vec![]);
            }
        };
        let rows = tx.query(sql, &[&text]).await.map_err(unsure)?;
        let row = |row: &tokio_postgres::Row| {
            let version = row.get::<_, i64>(1).cast_unsigned();
            let body = row.get(2);
            (row.get(0), Row { version, body })
        };
        Ok(rows.iter().map(row).collect())
    }
}

async fn commit(
    tx: &Transaction<'_>,
    seat: i64,
    lock_id: i32,
    source: &str,
    changes: &[Change],
) -> Result<(), Error> {
    if changes.is_empty() {
        return Ok(());
    }
    let nul = |change: &Change| {
        change.key.contains('\0') || change.body.as_ref().is_some_and(|body| body.contains('\0'))
    };
    if changes.iter().any(nul) {
        return Err(Error::Invalid("a record cannot have a NUL character"));
    }
    lock(tx, lock_id).await?;
    let keys: Vec<&str> = changes.iter().map(|change| change.key.as_str()).collect();
    // The rows are locked too, because a withdrawal removes them without the lock above.
    let rows = tx
        .query(
            "SELECT key, version FROM product_lina_permissions.backend_records
             WHERE key = ANY($1) FOR UPDATE",
            &[&keys],
        )
        .await
        .map_err(unsure)?;
    let mut versions: HashMap<&str, u64> = keys.iter().map(|key| (*key, 0)).collect();
    if versions.len() < changes.len() {
        return Err(Error::Conflict);
    }
    for row in &rows {
        versions.insert(row.get(0), row.get::<_, i64>(1).cast_unsigned());
    }
    if changes.iter().any(|c| versions[c.key.as_str()] != c.expect) {
        return Err(Error::Conflict);
    }

    let mut removed = vec![];
    let (mut created, mut updated) = ((vec![], vec![]), (vec![], vec![]));
    for change in changes {
        let Some(body) = &change.body else {
            removed.push(&change.key);
            continue;
        };
        let (keys, bodies) = if change.expect == 0 {
            &mut created
        } else {
            &mut updated
        };
        keys.push(&change.key);
        bodies.push(body);
    }
    if !removed.is_empty() {
        tx.execute(
            "DELETE FROM product_lina_permissions.backend_records WHERE key = ANY($1)",
            &[&removed],
        )
        .await
        .map_err(unsure)?;
    }
    if !updated.0.is_empty() {
        tx.execute(
            "UPDATE product_lina_permissions.backend_records AS old
             SET version = old.version + 1, body = new.body
             FROM unnest($1::text[], $2::text[]) AS new (key, body)
             WHERE old.key = new.key",
            &[&updated.0, &updated.1],
        )
        .await
        .map_err(unsure)?;
    }
    if !created.0.is_empty() {
        tx.execute(
            "INSERT INTO product_lina_permissions.backend_records (seat, source, key, version, body)
             SELECT $1::bigint, $2::text, new.key, 1, new.body
             FROM unnest($3::text[], $4::text[]) AS new (key, body)",
            &[&seat, &source, &created.0, &created.1],
        )
        .await
        .map_err(unsure)?;
    }
    Ok(())
}

/// A new connection, once every commit that was going on has ended. The answer to one of them may have
/// been lost, here or before a restart, and nothing read after this is out of date because of it.
async fn connect(database: &Database, seat: i32) -> Result<Client, Error> {
    let client = match database.connect_in_background().await {
        Ok(client) => client.map_err(|fault| Error::Unsure(fault.message))?,
        Err(_) => return Err(Error::Unsure("the storage has stopped".into())),
    };
    lock(&client, seat).await?;
    Ok(client)
}

fn first(rows: Rows) -> Option<Row> {
    rows.into_iter().next().map(|(_, row)| row)
}

fn lock_of(database: &Database) -> Result<i32, Fault> {
    i32::try_from(database.seat()).map_err(|_| down("the seat has no lock"))
}

/// Until the transaction ends. Outside of one that is at once.
async fn lock(client: &impl GenericClient, seat: i32) -> Result<(), Error> {
    client
        .execute(
            "SELECT pg_catalog.pg_advisory_xact_lock($1, $2)",
            &[&(Lock::Backend as i32), &seat],
        )
        .await
        .map_err(unsure)?;
    Ok(())
}

async fn scope(tx: &Transaction<'_>, seat: i64) -> Result<(), Error> {
    let done = products::scope(tx, seat).await;
    done.map_err(|_| Error::Unsure("PostgreSQL: choosing the seat failed".into()))
}

fn unsure(error: tokio_postgres::Error) -> Error {
    if no_source(&error) {
        return Error::Invalid("the source of this record was withdrawn or never registered");
    }
    Error::Unsure(failed("the backend store", &error).message)
}
