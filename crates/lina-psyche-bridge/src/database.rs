// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! Starts or reaches PostgreSQL 18, brings Psyche's and LINA's tables up to date and hands out
//! connections of an ordinary role.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use lina_channels::sdk::{MessageUid, RoomKey, SourceId};
use lina_contract::backend::{Fault, FaultKind, Uuid};
use lina_contract::hex::hex;
use psyche_system::ledger_pg::{PostgresSeat, local_config};
use psyche_system::mnemosyne::products;
use psyche_system::mnemosyne::server::{self, Lease, Server};
use psyche_system::types::{Owner, SourceRef};
use tokio::runtime::{Builder, Runtime};
use tokio::task::JoinHandle;
use tokio_postgres::{Client, Config, NoTls};

use crate::product::instructions;
use crate::{PRODUCT_ID, read_product};

/// The one seat of an installation. Like the product ID it must never change.
pub(crate) const SEAT: &str = "lina";
const DATABASE: &str = "lina";
/// Row security does not hold for the owner of the tables, so nothing but the setup and the
/// sources uses the owner's connection.
const ROLE: &str = "lina_app";
const MAJOR: i32 = 18;
const WAIT: Duration = Duration::from_secs(10);

/// Where the database is.
#[derive(Clone)]
pub enum Place {
    /// A server of LINA's own, which runs as long as a [`Database`] is open.
    Local {
        /// The folder with PostgreSQL's `bin`.
        programs: PathBuf,
        /// A private folder for the data and the socket. Its path has to stay below about 85
        /// bytes, since a socket takes no longer one.
        root: PathBuf,
    },
    /// A server on this computer that somebody else runs.
    Server {
        /// The connection of a superuser to a database for LINA alone, as `postgres://…`.
        owner: String,
        /// The password that the role `lina_app` gets.
        password: String,
    },
}

impl Place {
    /// A server in the folder `root`, with the PostgreSQL 18 that is installed in one of the usual
    /// folders.
    pub fn local(root: PathBuf) -> Result<Self, Fault> {
        const FOLDERS: [&str; 4] = [
            "/usr/lib/postgresql/18",
            "/usr/pgsql-18",
            "/opt/homebrew/opt/postgresql@18",
            "/usr/local/opt/postgresql@18",
        ];
        let programs = FOLDERS
            .iter()
            .map(PathBuf::from)
            .find(|folder| folder.join("bin/postgres").is_file())
            .ok_or_else(|| no_programs(&format!("in {}", FOLDERS.join(", "))))?;
        Ok(Self::Local { programs, root })
    }
}

fn no_programs(place: &str) -> Fault {
    down(format!(
        "PostgreSQL {MAJOR} is not installed {place}; install the package postgresql-{MAJOR} \
         (postgresql@{MAJOR} in Homebrew) or name the folder that has its bin/postgres"
    ))
}

/// The storage of one installation. The stores share it.
pub struct Database {
    // Dropped in this order: the connections, the server, and what drives them.
    seat: PostgresSeat,
    _lease: Option<Lease>,
    pub(crate) runtime: Runtime,
    owner: Config,
    app: Config,
    instructions: String,
}

/// Whether a source takes rows.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum SourceState {
    Live,
    Withdrawn,
}

impl Database {
    /// `product` is the folder `agents/product`. Everything here can be repeated.
    pub fn open(place: &Place, product: &Path) -> Result<Arc<Self>, Fault> {
        let contract = read_product(product).map_err(|error| down(error.to_string()))?;
        let runtime = Builder::new_multi_thread()
            .worker_threads(1)
            .thread_name("lina-storage")
            .enable_all()
            .build()
            .map_err(|error| down(error.to_string()))?;
        let (owner, password, lease) = match place {
            Place::Local { programs, root } => {
                let (config, lease) = runtime.block_on(start(programs, root))?;
                (config, None, Some(lease))
            }
            Place::Server { owner, password } => {
                let (config, _) = local_config(owner).map_err(|error| down(error.0))?;
                (config, Some(password.as_str()), None)
            }
        };
        let (seat, app) = runtime.block_on(async {
            let mut client = connect(&owner).await?;
            let version = "SELECT current_setting('server_version_num')::int / 10000";
            let row = client.query_one(version, &[]).await;
            let major: i32 = row.map_err(|error| failed("version check", &error))?.get(0);
            if major != MAJOR {
                return Err(down(format!(
                    "LINA needs PostgreSQL {MAJOR}, but the server is version {major}"
                )));
            }
            let seat = PostgresSeat::open(owner.clone(), SEAT)
                .await
                .map_err(|error| down(error.0))?;
            let setup = |error: psyche_system::mnemosyne::recovery::Error| down(error.to_string());
            products::migrate(&mut client, PRODUCT_ID, &contract.schemas)
                .await
                .map_err(setup)?;
            let mut app = owner.clone();
            app.user(ROLE);
            if let Some(password) = password {
                app.password(password);
            }
            grant(&client, &app, password).await?;
            products::bind(&mut client, PRODUCT_ID, SEAT, ROLE)
                .await
                .map_err(setup)?;
            is_ordinary(&app).await?;
            Ok((seat, app))
        })?;
        Ok(Arc::new(Self {
            seat,
            _lease: lease,
            runtime,
            owner,
            app,
            instructions: instructions(&contract),
        }))
    }

    /// Removes everything the request brought in: its text, the reply and what it asked to send.
    /// That something was sent stays. A running core still has the text in memory, so ask
    /// `lina_api::Server::withdraw` instead when there is one.
    pub fn withdraw_request(&self, request: Uuid) -> Result<(), Fault> {
        self.withdraw(&request_source(request))
    }

    pub(crate) fn withdraw(&self, source: &str) -> Result<(), Fault> {
        let done = self.runtime.block_on(self.seat.withdraw(source));
        done.map_err(|error| Fault::new(FaultKind::Transient, error.0))
    }

    /// Makes a source known, which a row needs before it is written. This commits by itself.
    pub(crate) fn register(&self, source: &str) -> Result<SourceState, Fault> {
        let source = SourceRef {
            id: source.to_owned(),
            revision: 0,
        };
        match self.runtime.block_on(self.seat.register_source(&source)) {
            Ok(()) => Ok(SourceState::Live),
            // The revision never changes and no source here is a record, so this is what is left
            // of "reserved, withdrawn or stale source".
            Err(error) if error.0.contains("withdrawn") => Ok(SourceState::Withdrawn),
            Err(error) => Err(Fault::new(FaultKind::Transient, error.0)),
        }
    }

    /// The scope of every transaction of the stores.
    pub(crate) fn seat(&self) -> i64 {
        self.seat.product_seat_id()
    }

    /// Another handle on the same seat, for Psyche's engines. It belongs to the runtime that this
    /// is called in, and writes only what `allows` lets through.
    pub(crate) async fn engine_seat(
        &self,
        allows: impl Fn(&str, &Owner, &str) -> bool + Send + Sync + 'static,
    ) -> Result<PostgresSeat, Fault> {
        let seat = PostgresSeat::open(self.owner.clone(), SEAT).await;
        Ok(seat
            .map_err(|error| down(error.0))?
            .with_kind_policy(allows))
    }

    /// The connection that may create tables, for an engine that brings its own.
    pub(crate) fn owner(&self) -> Config {
        self.owner.clone()
    }

    /// What the agent is told, from the product definition.
    pub(crate) fn instructions(&self) -> &str {
        &self.instructions
    }

    /// A new connection of the ordinary role.
    pub(crate) async fn connect(&self) -> Result<Client, Fault> {
        connect(&self.app).await
    }

    /// The same for a caller in another runtime. The connection lives on in the one of the storage.
    pub(crate) fn connect_in_background(&self) -> JoinHandle<Result<Client, Fault>> {
        let app = self.app.clone();
        self.runtime.spawn(async move { connect(&app).await })
    }
}

/// Never withdrawn, because it keeps what must outlive a withdrawal.
pub(crate) const LEDGER: &str = "lina:ledger/v1";

pub(crate) fn request_source(request: Uuid) -> String {
    format!("{REQUEST}{request}")
}

pub(crate) fn message_source(message: &MessageUid) -> String {
    format!("{MESSAGE}{message}")
}

/// What one reply was given from one room. It is withdrawn when the owner excludes the room, and
/// the message itself stays stored for the day they allow it again.
pub(crate) fn shown_source(room: &RoomKey, request: Uuid) -> String {
    format!("{}{request}", shown_in(room))
}

/// The ids are in hex, because one may have any character, also the one that separates the parts.
pub(crate) fn shown_in(room: &RoomKey) -> String {
    let id = hex(room.room.as_str().as_bytes());
    format!("{}{id}/", shown_from(&room.source))
}

pub(crate) fn shown_from(account: &SourceId) -> String {
    format!("{SHOWN}{}/", hex(account.as_str().as_bytes()))
}

pub(crate) const MESSAGE: &str = "lina:message/";
pub(crate) const SHOWN: &str = "lina:shown/";

pub(crate) fn report_source(report: Uuid) -> String {
    format!("{REPORT}{report}")
}

pub(crate) const REPORT: &str = "lina:report/";
pub(crate) const REQUEST: &str = "lina:request/";

pub(crate) fn down(message: impl Into<String>) -> Fault {
    Fault::new(FaultKind::DependencyDown, message)
}

/// Only the code of the error. Its text can quote what somebody wrote.
pub(crate) fn failed(what: &str, error: &tokio_postgres::Error) -> Fault {
    let code = error.code().map_or("no connection", |code| code.code());
    Fault::new(
        FaultKind::Transient,
        format!("PostgreSQL: {what} failed ({code})"),
    )
}

async fn start(programs: &Path, root: &Path) -> Result<(Config, Lease), Fault> {
    let problem = |error: server::Error| match error {
        server::Error::Programs(_) => no_programs("in the folder that the settings name"),
        error => {
            // It must not show where the owner keeps things.
            let text = error.to_string();
            let text = text.replace(&root.display().to_string(), "the data folder");
            let programs = programs.display().to_string();
            down(text.replace(&programs, "the folder of the programs"))
        }
    };
    let server = Server::new(programs, root).map_err(problem)?;
    let lease = server.lease().map_err(problem)?;
    server.create(DATABASE).await.map_err(problem)?;
    let config = server.connection(DATABASE).parse();
    Ok((config.map_err(|_| down("no connection settings"))?, lease))
}

async fn connect(config: &Config) -> Result<Client, Fault> {
    let mut config = config.clone();
    config
        .application_name("lina")
        .connect_timeout(WAIT)
        .keepalives_idle(Duration::from_secs(10))
        .keepalives_interval(Duration::from_secs(3))
        .keepalives_retries(3)
        .tcp_user_timeout(Duration::from_secs(20));
    let attempt = async {
        let (client, connection) = config.connect(NoTls).await?;
        // It ends when the client is dropped.
        tokio::spawn(connection);
        // The server notices a client that is gone also while it works for it, so the lock of a
        // dead writer does not stay.
        client
            .batch_execute(
                "SET synchronous_commit = on; SET lock_timeout = '5s'; \
                 SET idle_in_transaction_session_timeout = '30s'; \
                 SET client_connection_check_interval = '2s'",
            )
            .await?;
        Ok(client)
    };
    match tokio::time::timeout(WAIT, attempt).await {
        Ok(result) => result.map_err(|error| failed("connection", &error)),
        Err(_) => Err(Fault::new(
            FaultKind::Transient,
            "PostgreSQL did not answer in time",
        )),
    }
}

/// Creates the role and gives it the password, unless it can sign in already. A second LINA can do
/// the same at this moment, so a conflict is tried again.
async fn grant(client: &Client, app: &Config, password: Option<&str>) -> Result<(), Fault> {
    // The statement below holds the password. An owner who may not set this has no such log.
    let _ = client.batch_execute("SET log_statement = 'none'").await;
    let literal = |text: &str| format!("'{}'", text.replace('\'', "''"));
    let password = password.map_or(String::new(), |text| format!(" PASSWORD {}", literal(text)));
    let mut last = None;
    for _ in 0..5 {
        match connect(app).await {
            Ok(_) => return Ok(()),
            Err(fault) => last = last.or(Some(fault)),
        }
        let role = format!(
            "DO $$ BEGIN \
               IF NOT EXISTS (SELECT FROM pg_catalog.pg_roles WHERE rolname = '{ROLE}') THEN \
                 CREATE ROLE {ROLE} LOGIN NOSUPERUSER NOBYPASSRLS NOCREATEROLE NOCREATEDB \
                   NOREPLICATION NOINHERIT; \
               END IF; \
             END $$; \
             ALTER ROLE {ROLE} LOGIN{password}"
        );
        if let Err(error) = client.batch_execute(&role).await {
            last = Some(failed("creating the role", &error));
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }
    Err(last.unwrap_or_else(|| down("the role cannot sign in")))
}

/// Row security is worth nothing for a role that passes it by.
async fn is_ordinary(app: &Config) -> Result<(), Fault> {
    let client = connect(app).await?;
    let row = client
        .query_one(
            "SELECT session_user = $1::text::name AND current_user = session_user
                 AND NOT rolsuper AND NOT rolbypassrls AND NOT EXISTS (
                     SELECT FROM pg_catalog.pg_class c
                     JOIN pg_catalog.pg_namespace n ON n.oid = c.relnamespace
                     WHERE n.nspname LIKE 'product\\_lina\\_%' AND c.relkind = 'r'
                       AND (NOT c.relrowsecurity
                            OR pg_catalog.pg_has_role(session_user, c.relowner, 'MEMBER')))
             FROM pg_catalog.pg_roles WHERE rolname = session_user",
            &[&ROLE],
        )
        .await
        .map_err(|error| failed("role check", &error))?;
    if row.get(0) {
        Ok(())
    } else {
        Err(down(format!(
            "the role {ROLE} could read rows of others; it must not be a superuser, own LINA's \
             tables or have BYPASSRLS"
        )))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn problem(programs: &Path, root: &Path) -> Fault {
        let place = Place::Local {
            programs: programs.into(),
            root: root.into(),
        };
        let product = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../agents/product");
        Database::open(&place, &product).err().expect("no database")
    }

    #[test]
    fn the_owner_learns_what_is_missing_or_wrong_about_a_local_server() {
        let folder = tempfile::tempdir().unwrap();
        let fault = problem(folder.path(), &folder.path().join("pg"));
        assert_eq!(fault.kind, FaultKind::DependencyDown);
        assert!(fault.message.contains("postgresql-18"), "{fault}");
        let path = folder.path().display().to_string();
        assert!(!fault.message.contains(&path), "{fault}");

        let fault = problem(folder.path(), &folder.path().join("x".repeat(100)));
        assert!(fault.message.contains("too long"), "{fault}");
        assert!(!fault.message.contains(&path), "{fault}");
    }
}
