// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! The one connection that may write to a store. It holds an advisory lock, which PostgreSQL
//! gives back when the connection ends, so a lost lock and a lost connection are the same thing.

use std::sync::Arc;
use std::time::{Duration, Instant};

use lina_contract::backend::Fault;
use psyche_system::mnemosyne::products;
use tokio::time::{sleep, timeout};
use tokio_postgres::error::Severity;
use tokio_postgres::{Client, Error, IsolationLevel, Transaction};

use crate::database::{Database, down, failed};

const WAIT: Duration = Duration::from_secs(30);

/// Which store the lock is for. The backend's is held for one transaction at a time.
#[derive(Clone, Copy)]
pub(crate) enum Lock {
    Backend = 0x4c49_4e42,
    Journal = 0x4c49_4e4a,
    Messages = 0x4c49_4e4d,
}

/// Why a transaction has no result.
pub(crate) enum Failure {
    /// Rolled back. The writer goes on.
    Rejected(Error),
    /// Rolled back as well, because the work itself gave up.
    Refused(Fault),
    /// Nothing was written, and the writer is lost.
    Lost,
    /// The connection ended during the commit, so it may have been written. The writer is lost.
    Unsure,
}

impl Failure {
    pub(crate) fn no_source(&self) -> bool {
        matches!(self, Self::Rejected(error) if no_source(error))
    }
}

/// Psyche refuses rows of a source that is withdrawn or was never registered.
pub(crate) fn no_source(error: &Error) -> bool {
    let error = error.as_db_error();
    error.is_some_and(|error| error.message() == "unavailable product source")
}

/// Why the work in a transaction gave up. Everything it did is rolled back.
pub(crate) enum Stopped {
    Database(Error),
    Refused(Fault),
}

impl From<Error> for Stopped {
    fn from(error: Error) -> Self {
        Self::Database(error)
    }
}

impl From<Fault> for Stopped {
    fn from(fault: Fault) -> Self {
        Self::Refused(fault)
    }
}

pub(crate) struct Writer {
    pub(crate) database: Arc<Database>,
    lock: Lock,
    client: Option<Client>,
}

impl Writer {
    pub(crate) fn new(database: Arc<Database>, lock: Lock) -> Self {
        Self {
            database,
            lock,
            client: None,
        }
    }

    /// Whether the lock is still held, as far as this side knows. A write over a connection that
    /// has ended fails in any case.
    pub(crate) fn holds(&self) -> bool {
        self.client.as_ref().is_some_and(|c| !c.is_closed())
    }

    /// Takes the lock on a new connection unless it is held. `grace` is for a connection that has
    /// just ended and that PostgreSQL may not have noticed yet.
    pub(crate) fn open(&mut self, grace: Duration) -> Result<(), Fault> {
        if self.holds() {
            return Ok(());
        }
        self.client = None;
        let database = self.database.clone();
        let seat = i32::try_from(database.seat()).map_err(|_| down("the seat has no lock"))?;
        let client = database.runtime.block_on(async {
            let client = database.connect().await?;
            let until = Instant::now() + grace;
            loop {
                let row = client
                    .query_one(
                        "SELECT pg_catalog.pg_try_advisory_lock($1, $2)",
                        &[&(self.lock as i32), &seat],
                    )
                    .await
                    .map_err(|error| failed("locking", &error))?;
                if row.get(0) {
                    return Ok(client);
                }
                if Instant::now() >= until {
                    return Err(down("another LINA is writing to this database"));
                }
                sleep(Duration::from_millis(50)).await;
            }
        })?;
        self.client = Some(client);
        Ok(())
    }

    /// Asks PostgreSQL whether the connection, and so the lock, is still there. An answer to an
    /// earlier statement can arrive after the connection has ended.
    pub(crate) fn confirm(&mut self) -> bool {
        self.run(IsolationLevel::ReadCommitted, async |_| Ok(()))
            .is_ok()
    }

    /// Runs `work` in one transaction that sees only the rows of LINA's seat.
    pub(crate) fn run<T>(
        &mut self,
        level: IsolationLevel,
        work: impl AsyncFnOnce(&Transaction<'_>) -> Result<T, Error>,
    ) -> Result<T, Failure> {
        self.run_or_stop(level, async |tx| Ok(work(tx).await?))
    }

    /// The same for work that can also give up for a reason of its own.
    pub(crate) fn run_or_stop<T>(
        &mut self,
        level: IsolationLevel,
        work: impl AsyncFnOnce(&Transaction<'_>) -> Result<T, Stopped>,
    ) -> Result<T, Failure> {
        let database = self.database.clone();
        let Some(client) = self.client.as_mut().filter(|client| !client.is_closed()) else {
            self.client = None;
            return Err(Failure::Lost);
        };
        let result = database.runtime.block_on(async {
            let before = async {
                let tx = client.build_transaction().isolation_level(level);
                let tx = tx.start().await?;
                // Its only error is one of the database.
                if let Err(error) = products::scope(&tx, database.seat()).await {
                    return match error {
                        psyche_system::mnemosyne::recovery::Error::Database(error) => {
                            Err(error.into())
                        }
                        error => unreachable!("scope: {error}"),
                    };
                }
                let result = work(&tx).await?;
                Ok((tx, result))
            };
            let (tx, result) = match timeout(WAIT, before).await {
                Ok(Ok(done)) => done,
                Ok(Err(Stopped::Refused(fault))) => return Err(Failure::Refused(fault)),
                Ok(Err(Stopped::Database(error))) if !ends_connection(&error) => {
                    return Err(Failure::Rejected(error));
                }
                Ok(Err(_)) | Err(_) => return Err(Failure::Lost),
            };
            match timeout(WAIT, tx.commit()).await {
                Ok(Ok(())) => Ok(result),
                Ok(Err(error)) if !ends_connection(&error) => Err(Failure::Rejected(error)),
                Ok(Err(_)) | Err(_) => Err(Failure::Unsure),
            }
        });
        if matches!(result, Err(Failure::Lost | Failure::Unsure)) {
            self.client = None;
        }
        result
    }
}

fn ends_connection(error: &Error) -> bool {
    error.as_db_error().is_none_or(|error| {
        matches!(
            error.parsed_severity(),
            Some(Severity::Fatal | Severity::Panic)
        )
    })
}

impl Drop for Writer {
    /// Gives the lock back at once, so the next writer need not wait for the connection to end.
    fn drop(&mut self) {
        if let Some(client) = self.client.take().filter(|client| !client.is_closed()) {
            let unlock = client.batch_execute("SELECT pg_catalog.pg_advisory_unlock_all()");
            let _ = self
                .database
                .runtime
                .block_on(async { timeout(Duration::from_secs(2), unlock).await });
        }
    }
}
