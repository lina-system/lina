//! A client disconnecting while `/talk` is admitting a turn must not drop or strand the turn (lina#487).

use lina_mock_magpie as magpie;
mod support;

use std::fs;
use std::os::unix::fs::PermissionsExt as _;
use std::path::Path;
use std::time::{Duration, Instant};

use lina_core::store::{AgentId, Store};
use magpie::Magpie;
use serde_json::json;
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::net::{TcpListener, TcpStream};
use tokio_postgres::{Client, NoTls};

const TOKEN: &str = "synthetic-app-token";
const WAIT: Duration = Duration::from_secs(30);

#[tokio::test]
async fn a_client_disconnect_during_admission_completes_the_turn() {
    let database = support::database("talk_disconnect_admit");
    database.lina_core(&["agent", "set", "alpha", "--model", "test-model"]);

    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("talk-disconnect");
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    let home = dir.join("home");
    fs::create_dir_all(&home).unwrap();
    let assistant_line = json!({
        "type": "message",
        "id": "e1",
        "message": {
            "role": "assistant",
            "timestamp": 1,
            "content": [{"type": "text", "text": "Completed."}]
        }
    });
    fs::write(
        dir.join("record.every"),
        json!([{"type": "line", "line": assistant_line.to_string()}]).to_string(),
    )
    .unwrap();
    let engine = dir.join("engine");
    fs::write(
        &engine,
        format!(
            "#!/bin/sh\nexec '{}' '{}' '{}' hello '{}'\n",
            env!("CARGO_BIN_EXE_engine-stand-in"),
            dir.join("env").display(),
            dir.join("pids").display(),
            dir.join("record").display(),
        ),
    )
    .unwrap();
    fs::set_permissions(&engine, fs::Permissions::from_mode(0o755)).unwrap();

    let magpie = Magpie::start(Vec::new());
    let store = Store::connect(&database.app_dsn(), 8).await.unwrap();
    let model = lina_core::model::Magpie::new(&magpie.base_url(), "synthetic-magpie-key").unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let core = lina_core::serve::Core {
        cors: None,
        engine,
        forge: None,
        goal_driver: false,
        hold: Duration::from_secs(1800),
        home,
        large_files: None,
        lease: Duration::from_secs(90),
        model,
        owner: lina_core::serve::Owner {
            agents: Vec::new(),
            devices: Vec::new(),
            login: String::new(),
            tailscale: "tailscale".into(),
        },
        owner_store: lina_core::store::OwnerStore::connect(
            database.owner_dsn().parse().unwrap(),
            2,
        )
        .await
        .unwrap(),
        secrets: None,
        spool: None,
        store: store.clone(),
        ticket_life: Duration::from_secs(30),
        tool_limit: Duration::from_secs(60),
        token: TOKEN.into(),
    };
    tokio::spawn(lina_core::serve::serve(listener, core));

    let (owner, connection) = tokio_postgres::connect(&database.owner_dsn(), NoTls)
        .await
        .unwrap();
    tokio::spawn(connection);
    // The admission's commit waits on the lock. A dropped store future cancels its statement; the wait outlasts the
    // cancel, as a commit the server finished before the cancel arrived does, so the turn is committed either way.
    owner
        .batch_execute(
            "CREATE FUNCTION memory.hold() RETURNS trigger LANGUAGE plpgsql AS $$
                BEGIN
                    IF NEW.role = 'user' THEN
                        BEGIN PERFORM pg_advisory_xact_lock(1089);
                        EXCEPTION WHEN query_canceled THEN PERFORM pg_advisory_xact_lock(1089); END;
                    END IF;
                    RETURN NULL;
                END $$;
            CREATE CONSTRAINT TRIGGER hold AFTER INSERT ON memory.messages
                DEFERRABLE INITIALLY DEFERRED FOR EACH ROW EXECUTE FUNCTION memory.hold();
            SELECT pg_advisory_lock(1089);",
        )
        .await
        .unwrap();

    let mut stream = TcpStream::connect(addr).await.unwrap();
    let body = r#"{"message":"Run even if I leave.","after_this":true}"#;
    let request = format!(
        "POST /api/lina/agents/alpha/talk HTTP/1.1\r\n\
         Host: {addr}\r\n\
         x-hermes-session-token: {TOKEN}\r\n\
         Content-Type: application/json\r\n\
         Content-Length: {}\r\n\
         Connection: close\r\n\
         \r\n\
         {body}",
        body.len()
    );
    stream.write_all(request.as_bytes()).await.unwrap();
    stream.flush().await.unwrap();

    held(&owner).await;

    // The client leaves; the server closing the connection unanswered shows it dropped the request's handler.
    stream.shutdown().await.unwrap();
    let mut answer = Vec::new();
    tokio::time::timeout(WAIT, stream.read_to_end(&mut answer))
        .await
        .expect("the server kept the connection")
        .unwrap();
    assert!(answer.is_empty(), "{}", String::from_utf8_lossy(&answer));

    owner
        .batch_execute("SELECT pg_advisory_unlock(1089); DROP TRIGGER hold ON memory.messages;")
        .await
        .unwrap();

    let deadline = Instant::now() + WAIT;
    let turns = loop {
        let states: Vec<String> = store
            .scoped(&AgentId::new("alpha"), async |transaction| {
                Ok(transaction
                    .query("SELECT state FROM memory.turns ORDER BY seq", &[])
                    .await?
                    .iter()
                    .map(|row| row.get(0))
                    .collect())
            })
            .await
            .unwrap();
        if states.len() == 1 && states[0] == "complete" {
            break states;
        }
        assert!(
            Instant::now() < deadline,
            "expected 1 completed turn, got {states:?}"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    };
    assert_eq!(turns, ["complete"]);

    let messages: Vec<(String, String)> = store
        .scoped(&AgentId::new("alpha"), async |transaction| {
            Ok(transaction
                .query(
                    "SELECT role, content FROM memory.messages ORDER BY message_id",
                    &[],
                )
                .await?
                .iter()
                .map(|row| (row.get(0), row.get(1)))
                .collect())
        })
        .await
        .unwrap();
    assert_eq!(messages.len(), 2, "{messages:?}");
    assert_eq!(messages[0].0, "user");
    assert!(
        messages[0].1.ends_with("\n\nRun even if I leave."),
        "{messages:?}"
    );
    assert_eq!(messages[1].0, "assistant");
    assert_eq!(messages[1].1, "Completed.");
}

async fn held(owner: &Client) {
    let deadline = Instant::now() + WAIT;
    while !owner
        .query_one(
            "SELECT EXISTS (SELECT FROM pg_locks JOIN pg_database ON pg_database.oid = pg_locks.database
                WHERE datname = current_database() AND locktype = 'advisory' AND NOT granted)",
            &[],
        )
        .await
        .unwrap()
        .get::<_, bool>(0)
    {
        assert!(Instant::now() < deadline, "no insert waited on the lock");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}
