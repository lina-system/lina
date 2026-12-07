//! `lina-core data report` (lina#104), through the real binary against real stores: a report taken before and one
//! taken after with `--before` agree on "only additions" exactly when nothing recorded before was lost or changed,
//! including after a dump is restored into another database, and only a role that sees every row may take one.

mod support;

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use serde_json::{Value, json};
use support::Database;
use tokio_postgres::{Client, NoTls};

/// Rows of several agents in each kind of schema the store has, and a table in the earlier memory service's schema
/// (`ltm`), whose `agent_id` gives it row-level security like the rest.
const SEED: &str = "
    INSERT INTO memory.conversations (conversation_id, agent_id, kind, system_prompt)
        SELECT gen_random_uuid(), agent, 'app', 'You are ' || agent || ', a LINA agent.'
        FROM unnest(ARRAY['ada', 'ben', 'cy']) AS agent;
    INSERT INTO work.settings (rev, by, base, settings)
        SELECT coalesce(max(rev), 0) + 1, '{\"agent\": \"ada\"}', coalesce(max(rev), 0), '{\"theme\": \"dark\"}'
        FROM work.settings;
    INSERT INTO brain.roots (path, mapping) VALUES ('notes', '{\"people\": \"person\"}');
    INSERT INTO reports.report (report_id, agent_id, title, summary, card)
        VALUES ('rep_000000000001', 'ada', 'Weekly review', 'What moved this week.', 'card-1'),
               ('rep_000000000002', 'ben', 'Trip plan', 'Trains and a ferry.', NULL);
    INSERT INTO ctx.metadata (agent_id, key, value)
        VALUES ('ada', 'k1', 'one'), ('ben', 'k1', 'two'), ('cy', 'k1', 'three'), ('cy', 'k2', 'four');
    INSERT INTO vec.chunks (source, agent_id, message_ids, text)
        VALUES ('messages', 'ada', '{1,2}', 'We met at the station.'), ('messages', 'ben', '{3}', 'Lunch at noon.');
    CREATE TABLE ltm.documents (
        id bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
        agent_id text NOT NULL,
        content text NOT NULL,
        weight real NOT NULL,
        created_at timestamptz NOT NULL DEFAULT now()
    );
    INSERT INTO ltm.documents (agent_id, content, weight)
        VALUES ('ada', 'Likes tea.', 0.1), ('ben', 'Runs on Sundays.', 2.5), ('cy', 'Moved in May.', 1e-7);
";

fn file(name: &str) -> PathBuf {
    let folder = Path::new(env!("CARGO_TARGET_TMPDIR")).join("data_report");
    fs::create_dir_all(&folder).unwrap();
    let file = folder.join(format!("{name}.json"));
    let _ = fs::remove_file(&file);
    file
}

fn in_store(dsn: &str, name: &str) -> String {
    format!("{} dbname={name}", dsn.rsplit_once(" dbname=").unwrap().0)
}

async fn connect(dsn: &str) -> Client {
    let (client, connection) = tokio_postgres::connect(dsn, NoTls).await.unwrap();
    tokio::spawn(connection);
    client
}

fn report(dsn: &str, file: &Path, before: Option<&Path>) -> Output {
    let mut command = Command::new(env!("CARGO_BIN_EXE_lina-core"));
    command.args(["data", "report"]).arg(file);
    if let Some(before) = before {
        command.arg("--before").arg(before);
    }
    command.env("LINA_STORE_OWNER_DSN", dsn).output().unwrap()
}

fn read(file: &Path) -> Value {
    serde_json::from_str(&fs::read_to_string(file).unwrap()).unwrap()
}

fn stdout(output: &Output) -> String {
    String::from_utf8_lossy(&output.stdout).into_owned()
}

async fn seeded(name: &str) -> (Database, PathBuf) {
    let database = support::database(name);
    for agent in ["ada", "ben", "cy"] {
        database.lina_core(&["agent", "set", agent, "--model", "test-model"]);
    }
    // A transaction left open from before the rows were written until after the report, as another session of the
    // cluster may hold one: the rows are still old to a later report.
    let open = connect(&database.owner_dsn()).await;
    open.batch_execute("BEGIN; SELECT pg_current_xact_id()")
        .await
        .unwrap();
    connect(&database.owner_dsn())
        .await
        .batch_execute(SEED)
        .await
        .unwrap();
    let before = file(&format!("{name}_before"));
    let output = report(&database.owner_dsn(), &before, None);
    assert!(output.status.success(), "{output:?}");
    open.batch_execute("COMMIT").await.unwrap();
    (database, before)
}

fn table<'a>(report: &'a Value, schema: &str, name: &str) -> &'a Value {
    report["tables"]
        .as_array()
        .unwrap()
        .iter()
        .find(|table| table["schema"] == schema && table["table"] == name)
        .unwrap()
}

#[tokio::test]
async fn new_tables_columns_and_rows_are_only_additions() {
    let (database, before) = seeded("data_report_add").await;
    let recorded = read(&before);
    // Every agent's rows, though row-level security is forced on the table.
    assert_eq!(table(&recorded, "ltm", "documents")["rows"], 3);
    assert_eq!(
        table(&recorded, "ltm", "documents")["columns"],
        json!(["agent_id", "content", "created_at", "id", "weight"])
    );

    connect(&database.owner_dsn())
        .await
        .batch_execute(
            "CREATE TABLE work.extra (id int, note text);
             INSERT INTO work.extra VALUES (1, 'new');
             ALTER TABLE reports.report ADD COLUMN note text;
             INSERT INTO ctx.metadata (agent_id, key, value) VALUES ('ada', 'k2', 'five'), ('ben', 'k2', 'six');
             INSERT INTO ltm.documents (agent_id, content, weight) VALUES ('cy', 'Has a cat.', 3);",
        )
        .await
        .unwrap();
    let after = file("data_report_add_after");
    let output = report(&database.owner_dsn(), &after, Some(&before));

    assert!(output.status.success(), "{output:?}");
    assert!(stdout(&output).contains("verdict: only additions"));
    let compared = &read(&after)["compared"];
    assert_eq!(compared["verdict"], "only additions");
    assert_eq!(compared["missing"], json!([]));
    assert_eq!(compared["changed"], json!([]));
    assert_eq!(compared["added_tables"], json!(["work.extra"]));
    assert_eq!(
        compared["added_columns"],
        json!([{"table": "reports.report", "columns": ["note"]}])
    );
    assert_eq!(
        compared["added_rows"],
        json!([{"table": "ctx.metadata", "rows": 2}, {"table": "ltm.documents", "rows": 1}])
    );
}

#[tokio::test]
async fn a_changed_or_lost_row_column_or_table_is_reported_and_fails() {
    let (database, before) = seeded("data_report_loss").await;
    let owner = database.owner_dsn();
    let server = connect(&in_store(&owner, "postgres")).await;
    let cases = [
        (
            "update",
            "UPDATE ctx.metadata SET value = 'ONE' WHERE agent_id = 'ada' AND key = 'k1'",
            json!({"changed": [{"table": "ctx.metadata", "before_rows": 4, "rows": 4}]}),
        ),
        (
            "swap",
            "DELETE FROM vec.chunks WHERE agent_id = 'ben';
             INSERT INTO vec.chunks (source, agent_id, message_ids, text)
                 VALUES ('messages', 'ben', '{4}', 'Dinner at eight.')",
            json!({"changed": [{"table": "vec.chunks", "before_rows": 2, "rows": 2}]}),
        ),
        (
            "delete",
            "DELETE FROM ltm.documents WHERE agent_id = 'cy'",
            json!({"changed": [{"table": "ltm.documents", "before_rows": 3, "rows": 2}]}),
        ),
        (
            "drop_column",
            "ALTER TABLE reports.report DROP COLUMN card",
            json!({"missing": [{"table": "reports.report", "columns": ["card"]}]}),
        ),
        (
            "drop_table",
            "DROP TABLE brain.roots CASCADE",
            json!({"missing": [{"table": "brain.roots", "columns": []}]}),
        ),
    ];
    for (case, change, found) in cases {
        let copy = format!("data_report_loss_{case}");
        server
            .batch_execute(&format!("CREATE DATABASE {copy} TEMPLATE data_report_loss"))
            .await
            .unwrap();
        let dsn = in_store(&owner, &copy);
        connect(&dsn).await.batch_execute(change).await.unwrap();
        let after = file(&copy);
        let output = report(&dsn, &after, Some(&before));

        assert_eq!(output.status.code(), Some(1), "{case}: {output:?}");
        assert!(stdout(&output).contains("verdict: changed"), "{case}");
        let compared = &read(&after)["compared"];
        assert_eq!(compared["verdict"], "changed", "{case}");
        let (list, entries) = found.as_object().unwrap().iter().next().unwrap();
        assert_eq!(&compared[list], entries, "{case}");
        let other = if list == "missing" {
            "changed"
        } else {
            "missing"
        };
        assert_eq!(compared[other], json!([]), "{case}");
    }
}

fn succeed(command: &mut Command) {
    let output = command.output().unwrap();
    assert!(output.status.success(), "{command:?}: {output:?}");
}

/// `pg_dump` of `from` restored by `pg_restore` into the empty database `into`, both of the store's own Postgres: a
/// newer pg_restore sets parameters an older server rejects. The store is this process's container when the support
/// code started one, and otherwise the machine's Postgres, whose tools are on PATH.
fn dump_and_restore(owner: &str, from: &str, into: &str) {
    let listed = Command::new("docker")
        .args(["ps", "--format", "{{.Names}}", "--filter"])
        .arg(format!("name=^lina-core-test-{}-", std::process::id()))
        .output();
    let container = listed
        .ok()
        .and_then(|listed| String::from_utf8(listed.stdout).ok())
        .and_then(|names| names.lines().next().map(str::to_owned));
    match container {
        Some(name) => {
            let dump = format!("/tmp/{from}.dump");
            let exec = |tool: &str| {
                let mut command = Command::new("docker");
                command.args(["exec", &name, tool, "--username", "lina"]);
                command
            };
            succeed(exec("pg_dump").args(["--format=custom", "--file", &dump, from]));
            succeed(exec("pg_restore").args(["--exit-on-error", "--dbname", into, &dump]));
        }
        None => {
            let dump = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("{from}.dump"));
            succeed(
                Command::new("pg_dump")
                    .args(["--format=custom", "--file"])
                    .arg(&dump)
                    .args(["--dbname", &in_store(owner, from)]),
            );
            succeed(
                Command::new("pg_restore")
                    .args(["--exit-on-error", "--dbname", &in_store(owner, into)])
                    .arg(&dump),
            );
        }
    }
}

#[tokio::test]
async fn a_dump_restored_into_another_database_holds_the_same_data() {
    let (database, before) = seeded("data_report_restore").await;
    let owner = database.owner_dsn();
    connect(&in_store(&owner, "postgres"))
        .await
        .batch_execute("CREATE DATABASE data_report_restored TEMPLATE template0")
        .await
        .unwrap();
    dump_and_restore(&owner, "data_report_restore", "data_report_restored");
    let restored = in_store(&owner, "data_report_restored");

    let after = file("data_report_restored");
    let output = report(&restored, &after, Some(&before));

    assert!(output.status.success(), "{output:?}");
    let compared = &read(&after)["compared"];
    assert_eq!(compared["verdict"], "only additions");
    assert_eq!(compared["before_database"], "data_report_restore");
    for list in [
        "missing",
        "changed",
        "added_tables",
        "added_columns",
        "added_rows",
    ] {
        assert_eq!(compared[list], json!([]), "{list}");
    }
    assert_eq!(
        compared["same"],
        read(&before)["tables"].as_array().unwrap().len()
    );
}

#[tokio::test]
async fn a_role_under_row_level_security_is_refused() {
    let database = support::database("data_report_app");
    let refused = file("data_report_app");

    let output = report(&database.app_dsn(), &refused, None);

    assert_eq!(output.status.code(), Some(1), "{output:?}");
    let said = String::from_utf8_lossy(&output.stderr);
    assert!(
        said.contains("lina_app is neither a superuser nor bypasses row-level security"),
        "{said}"
    );
    assert!(!refused.exists());
}
