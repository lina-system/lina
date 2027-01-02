// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! The records of Psyche's shared backend in LINA's PostgreSQL: its delivery ledger, its clock and
//! its approval relay.
//!
//! [`BackendStore`] commits by itself. [`JoinedStore`] works in a transaction of the caller, so its
//! changes are saved or lost together with what else the caller writes there.
//!
//! A product table can have no unique key. Every commit therefore takes a lock that it keeps to the
//! end of its transaction, and compares the versions only then.

use std::collections::HashSet;
use std::sync::Arc;
use std::time::Duration;

use lina_contract::backend::{Fault, Uuid};
use psyche_system::backend::store::{Change, Row, RowError, Store};
use psyche_system::mnemosyne::products;
use psyche_system::outlets::BoxFuture;
use psyche_system::outlets::delivery::Attempts;
use tokio::sync::Mutex;
use tokio::time::timeout;
use tokio_postgres::types::Type;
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
    attempts: Option<Arc<dyn Attempts>>,
}

impl BackendStore {
    /// Like the other stores, this must not be called inside an async runtime.
    pub fn open(database: Arc<Database>) -> Result<Self, Fault> {
        if database.register(LEDGER)? != SourceState::Live {
            return Err(down("the source of the ledger was withdrawn"));
        }
        let seat = seat_of(&database)?;
        let client = database.runtime.block_on(connect(&database, seat));
        Ok(Self {
            client: Mutex::new(Some(client.map_err(|error| down(error.to_string()))?)),
            seat,
            database,
            attempts: None,
        })
    }

    /// Every attempt at a delivery is in this ledger too, before it is made. A restored backup leaves
    /// it as it is.
    pub(crate) fn keep_attempts(&mut self, ledger: Arc<dyn Attempts>) {
        self.attempts = Some(ledger);
    }

    pub(crate) fn ledger(&self) -> Option<&Arc<dyn Attempts>> {
        self.attempts.as_ref()
    }

    async fn run(&self, work: Work<'_>) -> Result<Rows, RowError> {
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
            scope(&tx, self.seat).await?;
            let rows = work.run(&tx, self.seat, LEDGER).await?;
            tx.commit().await.map_err(unsure)?;
            Ok(rows)
        };
        let result = timeout(WAIT, once)
            .await
            .unwrap_or_else(|_| Err(RowError::Unsure("PostgreSQL did not answer in time".into())));
        if matches!(result, Ok(_) | Err(RowError::Conflict)) {
            *place = Some(client);
        }
        result
    }
}

impl Store for BackendStore {
    fn get<'a>(&'a self, key: &'a str) -> BoxFuture<'a, Result<Option<Row>, RowError>> {
        Box::pin(async move { Ok(first(self.run(Work::Get(key)).await?)) })
    }

    fn scan<'a>(&'a self, prefix: &'a str) -> BoxFuture<'a, Result<Rows, RowError>> {
        Box::pin(self.run(Work::Scan(prefix)))
    }

    fn commit(&self, changes: Vec<Change>) -> BoxFuture<'_, Result<(), RowError>> {
        Box::pin(async move { self.run(Work::Commit(&changes)).await.map(drop) })
    }

    fn durable(&self) -> bool {
        true
    }

    fn attempts(&self) -> Option<&dyn Attempts> {
        self.attempts.as_deref()
    }
}

/// The store inside an open transaction of the caller, who commits it.
///
/// After [`RowError::Conflict`] nothing was changed and the transaction can go on. After
/// [`RowError::Unsure`] or a withdrawn source PostgreSQL has given the transaction up: roll it back,
/// because committing it saves nothing and reports no error.
pub struct JoinedStore<'a> {
    tx: &'a Transaction<'a>,
    seat: i32,
    source: String,
    attempts: Option<Arc<dyn Attempts>>,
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
        let seat = seat_of(database)?;
        scope(tx, seat)
            .await
            .map_err(|error| down(error.to_string()))?;
        Ok(Self {
            tx,
            seat,
            source: request.map_or_else(|| LEDGER.into(), request_source),
            attempts: None,
        })
    }

    /// The same ledger as the [`BackendStore`] has.
    pub(crate) fn with_attempts(mut self, ledger: Option<Arc<dyn Attempts>>) -> Self {
        self.attempts = ledger;
        self
    }

    async fn run(&self, work: Work<'_>) -> Result<Rows, RowError> {
        work.run(self.tx, self.seat, &self.source).await
    }
}

impl Store for JoinedStore<'_> {
    fn get<'a>(&'a self, key: &'a str) -> BoxFuture<'a, Result<Option<Row>, RowError>> {
        Box::pin(async move { Ok(first(self.run(Work::Get(key)).await?)) })
    }

    fn scan<'a>(&'a self, prefix: &'a str) -> BoxFuture<'a, Result<Rows, RowError>> {
        Box::pin(self.run(Work::Scan(prefix)))
    }

    fn commit(&self, changes: Vec<Change>) -> BoxFuture<'_, Result<(), RowError>> {
        Box::pin(async move { self.run(Work::Commit(&changes)).await.map(drop) })
    }

    fn durable(&self) -> bool {
        false
    }

    fn attempts(&self) -> Option<&dyn Attempts> {
        self.attempts.as_deref()
    }
}

/// What both stores do in their transaction.
enum Work<'a> {
    Get(&'a str),
    Scan(&'a str),
    Commit(&'a [Change]),
}

impl Work<'_> {
    async fn run(self, tx: &Transaction<'_>, seat: i32, source: &str) -> Result<Rows, RowError> {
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
                commit(tx, seat, source, changes).await?;
                return Ok(vec![]);
            }
        };
        let rows = tx.query_typed(sql, &[(&text, Type::TEXT)]).await;
        let row = |row: &tokio_postgres::Row| {
            let version = row.get::<_, i64>(1).cast_unsigned();
            let body = row.get(2);
            (row.get(0), Row { version, body })
        };
        Ok(rows.map_err(unsure)?.iter().map(row).collect())
    }
}

async fn commit(
    tx: &Transaction<'_>,
    seat: i32,
    source: &str,
    changes: &[Change],
) -> Result<(), RowError> {
    if changes.is_empty() {
        return Ok(());
    }
    let nul = |change: &Change| {
        change.key.contains('\0') || change.body.as_ref().is_some_and(|body| body.contains('\0'))
    };
    if changes.iter().any(nul) {
        return Err(RowError::Invalid("a record cannot have a NUL character"));
    }
    let mut keys = HashSet::new();
    if !changes.iter().all(|change| keys.insert(&change.key)) {
        return Err(RowError::Conflict);
    }
    let keys: Vec<_> = changes.iter().map(|change| &change.key).collect();
    let bodies: Vec<_> = changes.iter().map(|change| &change.body).collect();
    // No row has a version that PostgreSQL cannot hold.
    let versions = changes.iter().map(|change| i64::try_from(change.expect));
    let versions: Vec<_> = versions
        .collect::<Result<_, _>>()
        .map_err(|_| RowError::Conflict)?;
    lock(tx, seat).await?;
    // One statement, because PostgreSQL's locks do not keep two commits in the same transaction
    // apart, and because a call that is dropped half way must not leave a part of its changes there.
    // The rows are locked too, since a withdrawal removes them without the lock above.
    // The writes find them by their place (`ctid`), which the row lock keeps. By their key, PostgreSQL
    // can read the whole table, and ask for each row whether this seat may see it, once per change.
    let row = tx
        .query_typed_one(
            "WITH change AS MATERIALIZED (
                 SELECT key, expect, body
                 FROM unnest($3::text[], $4::bigint[], $5::text[]) AS c (key, expect, body)
             ), old AS MATERIALIZED (
                 SELECT ctid AS place, key, version FROM product_lina_permissions.backend_records
                 WHERE key = ANY($3::text[]) FOR UPDATE
             ), fits AS MATERIALIZED (
                 SELECT bool_and(change.expect = coalesce(old.version, 0)) AS ok
                 FROM change LEFT JOIN old ON old.key = change.key
             ), removed AS (
                 DELETE FROM product_lina_permissions.backend_records AS record
                 USING old JOIN change ON change.key = old.key, fits
                 WHERE fits.ok AND record.ctid = old.place AND change.body IS NULL
             ), updated AS (
                 UPDATE product_lina_permissions.backend_records AS record
                 SET version = record.version + 1, body = change.body
                 FROM old JOIN change ON change.key = old.key, fits
                 WHERE fits.ok AND record.ctid = old.place AND change.body IS NOT NULL
             ), created AS (
                 INSERT INTO product_lina_permissions.backend_records
                     (seat, source, key, version, body)
                 SELECT $1::int, $2::text, change.key, 1, change.body
                 FROM change, fits
                 WHERE fits.ok AND change.expect = 0 AND change.body IS NOT NULL
             )
             SELECT ok FROM fits",
            &[
                (&seat, Type::INT4),
                (&source, Type::TEXT),
                (&keys, Type::TEXT_ARRAY),
                (&versions, Type::INT8_ARRAY),
                (&bodies, Type::TEXT_ARRAY),
            ],
        )
        .await
        .map_err(unsure)?;
    if row.get(0) {
        Ok(())
    } else {
        Err(RowError::Conflict)
    }
}

/// A new connection, once every commit that was going on has ended. The answer to one of them may have
/// been lost, here or before a restart, and nothing read after this is out of date because of it.
async fn connect(database: &Database, seat: i32) -> Result<Client, RowError> {
    let client = match database.connect_in_background().await {
        Ok(client) => client.map_err(|fault| RowError::Unsure(fault.message))?,
        Err(_) => return Err(RowError::Unsure("the storage has stopped".into())),
    };
    lock(&client, seat).await?;
    Ok(client)
}

fn first(rows: Rows) -> Option<Row> {
    rows.into_iter().next().map(|(_, row)| row)
}

/// As a number that a lock can have.
fn seat_of(database: &Database) -> Result<i32, Fault> {
    i32::try_from(database.seat()).map_err(|_| down("the seat has no lock"))
}

/// Until the transaction ends. Outside of one that is at once.
async fn lock(client: &impl GenericClient, seat: i32) -> Result<(), RowError> {
    client
        .query_typed(
            "SELECT pg_catalog.pg_advisory_xact_lock($1, $2)",
            &[(&(Lock::Backend as i32), Type::INT4), (&seat, Type::INT4)],
        )
        .await
        .map_err(unsure)?;
    Ok(())
}

async fn scope(tx: &Transaction<'_>, seat: i32) -> Result<(), RowError> {
    let done = products::scope(tx, seat.into()).await;
    done.map_err(|_| RowError::Unsure("PostgreSQL: choosing the seat failed".into()))
}

fn unsure(error: tokio_postgres::Error) -> RowError {
    if no_source(&error) {
        return RowError::Invalid("the source of this record was withdrawn or never registered");
    }
    RowError::Unsure(failed("the backend store", &error).message)
}
