// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! A database for one test, and a connection to it that can end at a chosen moment.

use std::io::{Read, Write};
use std::net::{Shutdown, SocketAddr, TcpListener, TcpStream};
use std::path::PathBuf;
use std::sync::{Arc, Condvar, Mutex};
use std::thread;

use lina_api::backend::Uuid;
use lina_psyche_bridge::{Database, Place};
use tokio::runtime::Runtime;
use tokio_postgres::types::ToSql;
use tokio_postgres::{Client, NoTls, Row};

pub const APP: &str = "lina_app";
/// Roles belong to the whole server, so every test has to use the same one.
const PASSWORD: &str = "for-tests-only";

pub fn product() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../agents/product")
}

/// Runs statements on a connection of its own.
pub struct Sql {
    runtime: Runtime,
    client: Client,
}

impl Sql {
    pub fn connect(url: &str) -> Self {
        let runtime = Runtime::new().unwrap();
        let client = runtime.block_on(async {
            let (client, connection) = tokio_postgres::connect(url, NoTls).await.unwrap();
            tokio::spawn(connection);
            client
        });
        Self { runtime, client }
    }

    pub fn run(&self, sql: &str) {
        self.runtime
            .block_on(self.client.batch_execute(sql))
            .unwrap();
    }

    pub fn try_execute(
        &self,
        sql: &str,
        values: &[&(dyn ToSql + Sync)],
    ) -> Result<u64, tokio_postgres::Error> {
        self.runtime.block_on(self.client.execute(sql, values))
    }

    pub fn rows(&self, sql: &str) -> Vec<Row> {
        self.runtime.block_on(self.client.query(sql, &[])).unwrap()
    }

    pub fn count(&self, table: &str) -> i64 {
        let rows = self.rows(&format!("SELECT count(*) FROM {table}"));
        rows[0].get(0)
    }
}

pub struct TestDb {
    /// `user:password@host:port` of the superuser.
    server: String,
    name: String,
    admin: Sql,
}

impl TestDb {
    pub fn new() -> Self {
        let url = std::env::var("LINA_TEST_POSTGRES")
            .expect("set LINA_TEST_POSTGRES, as tests/postgres/main.rs says");
        let server = url.strip_prefix("postgres://").expect("a postgres:// URL");
        let server = server.split('/').next().unwrap().to_owned();
        let admin = Sql::connect(&url);
        let name = format!("lina_test_{}", Uuid::random().unwrap().simple());
        admin.run(&format!("CREATE DATABASE {name}"));
        Self {
            server,
            name,
            admin,
        }
    }

    pub fn url(&self) -> String {
        format!("postgres://{}/{}", self.server, self.name)
    }

    pub fn app_url(&self) -> String {
        let (_, host) = self.server.rsplit_once('@').unwrap();
        format!("postgres://{APP}:{PASSWORD}@{host}/{}", self.name)
    }

    /// As the superuser, whom no row security stops.
    pub fn owner(&self) -> Sql {
        Sql::connect(&self.url())
    }

    pub fn open(&self) -> Arc<Database> {
        Self::open_at(self.url())
    }

    fn open_at(owner: String) -> Arc<Database> {
        let place = Place::Server {
            owner,
            password: PASSWORD.into(),
        };
        Database::open(&place, &product()).unwrap()
    }

    /// The same database through a [`Cutter`].
    pub fn open_through_cutter(&self) -> (Arc<Database>, Cutter) {
        let (user, host) = self.server.rsplit_once('@').unwrap();
        let cutter = Cutter::start(host.replace("localhost", "127.0.0.1"));
        let url = format!("postgres://{user}@{}/{}", cutter.address, self.name);
        (Self::open_at(url), cutter)
    }

    /// Ends every connection that holds a write lock and waits until it is free.
    pub fn end_writers(&self) {
        let owner = self.owner();
        let holders = "FROM pg_locks WHERE locktype = 'advisory' AND database =
            (SELECT oid FROM pg_database WHERE datname = current_database())";
        let ended = owner.rows(&format!("SELECT pg_terminate_backend(pid, 5000) {holders}"));
        assert!(!ended.is_empty(), "nobody holds a lock");
        assert!(ended.iter().all(|row| row.get(0)));
    }
}

impl Drop for TestDb {
    fn drop(&mut self) {
        let sql = format!("DROP DATABASE {} WITH (FORCE)", self.name);
        let _ = self.admin.try_execute(&sql, &[]);
    }
}

#[derive(Clone, Copy, PartialEq)]
pub enum Cut {
    /// PostgreSQL never gets the commit.
    BeforeCommit,
    /// PostgreSQL commits, and its answer is lost.
    AfterCommit,
    /// PostgreSQL commits, and the connection ends right after its answer.
    AfterAnswer,
}

type Armed = Arc<Mutex<Option<(&'static str, Cut)>>>;

/// While it is held, LINA does not learn that its connection has ended.
type News = Arc<(Mutex<bool>, Condvar)>;

/// Stands between LINA and PostgreSQL.
pub struct Cutter {
    address: SocketAddr,
    armed: Armed,
    news: News,
}

impl Cutter {
    fn start(server: String) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let armed = Armed::default();
        let news = News::default();
        let state = (armed.clone(), news.clone());
        thread::spawn(move || {
            for client in listener.incoming().flatten() {
                let Ok(server) = TcpStream::connect(&server) else {
                    return;
                };
                let state = state.clone();
                thread::spawn(move || pass(client, server, &state.0, &state.1));
            }
        });
        Self {
            address,
            armed,
            news,
        }
    }

    /// Cuts the connection once, at the next commit of a transaction that names `table`.
    pub fn arm(&self, table: &'static str, cut: Cut) {
        *self.armed.lock().unwrap() = Some((table, cut));
    }

    pub fn disarm(&self) {
        *self.armed.lock().unwrap() = None;
    }

    /// Keeps the news of the cut from LINA, as a slow network does.
    pub fn hold_news(&self, held: bool) {
        *self.news.0.lock().unwrap() = held;
        self.news.1.notify_all();
    }

    pub fn is_armed(&self) -> bool {
        self.armed.lock().unwrap().is_some()
    }
}

fn pass(mut client: TcpStream, mut server: TcpStream, armed: &Armed, news: &News) {
    let back = (server.try_clone().unwrap(), client.try_clone().unwrap());
    // Answers go back as long as nobody holds this.
    let answers = Arc::new(Mutex::new(()));
    let held = answers.clone();
    thread::spawn(move || {
        let (mut server, mut client) = back;
        let mut buffer = [0; 1 << 16];
        while let Ok(size @ 1..) = server.read(&mut buffer) {
            let _open = held.lock().unwrap();
            if client.write_all(&buffer[..size]).is_err() {
                break;
            }
        }
        let _open = held.lock().unwrap();
        let _ = client.shutdown(Shutdown::Both);
    });
    let mut buffer = [0; 1 << 16];
    let mut sent = Vec::new();
    while let Ok(size @ 1..) = client.read(&mut buffer) {
        sent.extend_from_slice(&buffer[..size]);
        let has = |text: &str| sent.windows(text.len()).any(|part| part == text.as_bytes());
        if has("COMMIT\0") {
            let mut state = armed.lock().unwrap();
            if let Some((_, cut)) = state.filter(|(table, _)| has(table)) {
                *state = None;
                drop(state);
                let _shut = answers.lock().unwrap();
                if cut != Cut::BeforeCommit {
                    server.write_all(&buffer[..size]).unwrap();
                    // PostgreSQL ends the session once it has done the commit before it.
                    server.write_all(b"X\0\0\0\x04").unwrap();
                }
                if cut == Cut::BeforeCommit {
                    server.shutdown(Shutdown::Both).unwrap();
                }
                let held = news.0.lock().unwrap();
                drop(news.1.wait_while(held, |held| *held).unwrap());
                if cut != Cut::AfterAnswer {
                    client.shutdown(Shutdown::Both).unwrap();
                }
                return;
            }
            sent.clear();
        }
        if server.write_all(&buffer[..size]).is_err() {
            break;
        }
    }
    let _ = server.shutdown(Shutdown::Both);
}
