//! The rules migrations 0004, 0010 and 0027 leave on the first work record: per-agent rows, the derived to-do view and
//! the shared repository registry.

use std::collections::BTreeMap;

use tokio_postgres::error::SqlState;

use crate::{connect, support};

const WORK: &str = include_str!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../services/store/migrations/0004_work.sql"
));
const TODO_RUNS_ONCE: &str = include_str!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../services/store/migrations/0010_work_todo_runs_once.sql"
));
const REPO: &str = include_str!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../services/store/migrations/0027_work_repo.sql"
));

#[tokio::test]
async fn every_work_table_with_an_agent_id_is_forced_through_lina_agent_rows() {
    let database = support::database("work_agent_rls_forced");
    let owner = connect(&database.owner_dsn()).await;
    let rows = owner
        .query(
            "SELECT c.relname::text, c.relrowsecurity AND c.relforcerowsecurity
                 AND EXISTS (SELECT 1 FROM pg_policy p WHERE p.polrelid = c.oid AND p.polname = 'lina_agent_rows')
             FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace
             JOIN pg_attribute a ON a.attrelid = c.oid
             WHERE n.nspname = 'work' AND c.relkind = 'r' AND a.attname = 'agent_id' AND NOT a.attisdropped",
            &[],
        )
        .await
        .unwrap();
    let tables: BTreeMap<String, bool> = rows.iter().map(|row| (row.get(0), row.get(1))).collect();
    let expected = [
        "area", "project", "goal", "todo", "run", "wait", "decision", "link", "event", "outbox",
        "artifact",
    ];
    // A work table a later migration adds is held to the rule too, so the 0004 tables are a floor, not the whole set.
    for table in expected {
        assert!(tables.contains_key(table), "{table}");
    }
    assert!(tables.values().all(|forced| *forced), "{tables:?}");
}

#[tokio::test]
async fn an_agent_reads_only_its_own_work_areas() {
    let database = support::database("work_agent_rows_hidden");
    let owner = connect(&database.owner_dsn()).await;
    owner
        .batch_execute(
            "INSERT INTO work.actor VALUES ('a', 'agent', 'A'), ('b', 'agent', 'B');
             INSERT INTO work.area (id, title, agent_id, created_by) VALUES ('a', 'A', 'a', 'a'), ('b', 'B', 'b', 'b');",
        )
        .await
        .unwrap();
    let app = connect(&database.app_dsn()).await;
    app.batch_execute("SET lina.agent_id = 'a'").await.unwrap();

    let rows = app
        .query("SELECT id, agent_id FROM work.area ORDER BY id", &[])
        .await
        .unwrap();
    let areas: Vec<(String, String)> = rows.iter().map(|row| (row.get(0), row.get(1))).collect();
    assert_eq!(areas, [("a".to_owned(), "a".to_owned())]);
}

#[tokio::test]
async fn the_work_migration_runs_again_on_a_migrated_store() {
    let database = support::database("work_0004_reruns");
    let owner = connect(&database.owner_dsn()).await;
    owner.batch_execute(WORK).await.unwrap();
}

/// `CREATE VIEW <as_name>` with the body a migration gives the view `name`.
fn view(migration: &str, name: &str, as_name: &str) -> String {
    let head = format!("CREATE OR REPLACE VIEW {name} WITH (security_invoker = true) AS\n");
    let body = migration.split_once(&head).unwrap().1;
    let body = body.split_once(";\n").unwrap().0;
    format!("CREATE VIEW {as_name} AS\n{body}")
}

/// One record that reaches every branch of 0004's v_todo, one to-do per state.
const RECORD: &str = "
    INSERT INTO actor VALUES ('o', 'human', 'O'), ('a', 'agent', 'A');
    INSERT INTO area (id, title, agent_id, created_by) VALUES ('A1', 'A', 'a', 'o');
    INSERT INTO goal (id, area_id, title, agent_id, created_by, created_at) VALUES
        ('G1', 'A1', 'G1', 'a', 'o', '2026-01-01'), ('G2', 'A1', 'G2', 'a', 'o', '2026-01-01'),
        ('G3', 'A1', 'G3', 'a', 'o', '2026-01-01');
    INSERT INTO run (id, runner, title, agent_id, created_at, started_at, last_activity_at, ended_at, exit_code,
                     result_path, cancelled_at, background_since) VALUES
        ('r02a', 'omo', 'r02a', 'a', '2026-01-02', '2026-01-02', NULL, '2026-01-02', 0, 'out/report.md', NULL, NULL),
        ('r02b', 'omo', 'r02b', 'a', '2026-01-05', '2026-01-05', NULL, '2026-01-05', 1, NULL, NULL, NULL),
        ('r03a', 'omo', 'r03a', 'a', '2026-01-06', '2026-01-06', NULL, '2026-01-06', 1, NULL, NULL, NULL),
        ('r03b', 'omo', 'r03b', 'a', '2026-01-06', '2026-01-06', NULL, '2026-01-06', 0, 'out/report.md', NULL, NULL),
        ('r04a', 'omo', 'r04a', 'a', '2026-01-07', NULL, NULL, NULL, NULL, NULL, '2026-01-07', NULL),
        ('r04b', 'omo', 'r04b', 'a', '2026-01-08', NULL, NULL, NULL, NULL, NULL, '2026-01-08', NULL),
        ('r05a', 'omo', 'r05a', 'a', '2026-01-02', '2026-01-02', NULL, '2026-01-02', 0, 'out/report.md', NULL, NULL),
        ('r05b', 'omo', 'r05b', 'a', '2026-01-09', '2026-01-09', NULL, NULL, NULL, NULL, '2026-01-09', NULL),
        ('r06a', 'omo', 'r06a', 'a', '2026-01-02', '2026-01-02', NULL, '2026-01-02', 0, 'out/report.md', NULL, NULL),
        ('r06b', 'omo', 'r06b', 'a', '2026-01-03', '2026-01-03', '2999-01-01', NULL, NULL, NULL, NULL, NULL),
        ('r07a', 'omo', 'r07a', 'a', '2026-01-03', '2026-01-03', '2999-01-01', NULL, NULL, NULL, NULL, NULL),
        ('r11a', 'omo', 'r11a', 'a', '2026-01-02', '2026-01-02', NULL, '2026-01-02', 0, 'out/report.md', NULL, NULL),
        ('r13a', 'omo', 'r13a', 'a', '2026-01-04', '2026-01-04', NULL, '2026-01-04', 0, NULL, NULL, NULL),
        ('r14a', 'omo', 'r14a', 'a', '2026-01-04', '2026-01-04', '2026-01-04', NULL, NULL, NULL, NULL, NULL),
        ('r15a', 'omo', 'r15a', 'a', '2026-01-04', '2026-01-04', '2999-01-01', NULL, NULL, NULL, NULL, '2026-01-04'),
        ('r16a', 'omo', 'r16a', 'a', '2026-01-04', NULL, NULL, NULL, NULL, NULL, NULL, NULL);
    INSERT INTO todo (id, goal_id, title, agent_id, created_by, created_at, closed_at, close_kind) VALUES
        ('T01', 'G1', 'T01', 'a', 'o', '2026-01-01', NULL, NULL),
        ('T02', 'G1', 'T02', 'a', 'o', '2026-01-01', NULL, NULL),
        ('T03', 'G1', 'T03', 'a', 'o', '2026-01-01', NULL, NULL),
        ('T04', 'G1', 'T04', 'a', 'o', '2026-01-01', NULL, NULL),
        ('T05', 'G1', 'T05', 'a', 'o', '2026-01-01', NULL, NULL),
        ('T06', 'G2', 'T06', 'a', 'o', '2026-01-01', NULL, NULL),
        ('T07', 'G2', 'T07', 'a', 'o', '2026-01-01', NULL, NULL),
        ('T08', 'G2', 'T08', 'a', 'o', '2026-01-01', NULL, NULL),
        ('T09', 'G2', 'T09', 'a', 'o', '2026-01-01', NULL, NULL),
        ('T10', 'G3', 'T10', 'a', 'o', '2026-01-01', NULL, NULL),
        ('T11', 'G3', 'T11', 'a', 'o', '2026-01-01', '2026-01-03', 'done'),
        ('T12', 'G3', 'T12', 'a', 'o', '2026-01-01', '2026-01-03', 'dropped'),
        ('T13', NULL, 'T13', 'a', 'o', '2026-01-01', NULL, NULL),
        ('T14', NULL, 'T14', 'a', 'o', '2026-01-01', NULL, NULL),
        ('T15', NULL, 'T15', 'a', 'o', '2026-01-01', NULL, NULL),
        ('T16', NULL, 'T16', 'a', 'o', '2026-01-01', NULL, NULL);
    INSERT INTO run_todo (run_id, todo_id, added_by) VALUES
        ('r02a', 'T02', 'o'), ('r02b', 'T02', 'o'), ('r03a', 'T03', 'o'), ('r03b', 'T03', 'o'),
        ('r04a', 'T04', 'o'), ('r04b', 'T04', 'o'), ('r05a', 'T05', 'o'), ('r05b', 'T05', 'o'),
        ('r06a', 'T06', 'o'), ('r06b', 'T06', 'o'), ('r07a', 'T07', 'o'), ('r06a', 'T08', 'o'),
        ('r02b', 'T10', 'o'), ('r11a', 'T11', 'o'), ('r13a', 'T13', 'o'), ('r14a', 'T14', 'o'),
        ('r15a', 'T15', 'o'), ('r16a', 'T16', 'o');
    INSERT INTO decision (id, kind, prompt, asked_by, asked_at, answer, answered_at, agent_id, run_id, todo_id) VALUES
        (1, 'question', '?', 'a', '2026-01-03', NULL, NULL, 'a', 'r07a', NULL),
        (2, 'question', '?', 'a', '2026-01-03', NULL, NULL, 'a', NULL, 'T10'),
        (3, 'question', '?', 'a', '2026-01-03', 'yes', '2026-01-04', 'a', NULL, 'T10');
    INSERT INTO wait (id, todo_id, reason, on_text, since, released_at, agent_id) VALUES
        (1, 'T08', 'feedback', 'feedback', '2026-01-03', NULL, 'a'),
        (2, 'T08', 'review', 'review', '2026-01-05', NULL, 'a'),
        (3, 'T08', 'hold', 'hold', '2026-01-09', '2026-01-09', 'a'),
        (4, 'T09', 'hold', 'hold', '2026-01-05', NULL, 'a'),
        (5, 'T09', 'blocked_by_item', 'blocked_by_item', '2026-01-05', NULL, 'a'),
        (6, 'T12', 'hold', 'hold', '2026-01-02', NULL, 'a');
    INSERT INTO event (actor_id, kind, agent_id, todo_id, at) VALUES
        ('o', 'note', 'a', 'T02', '2026-01-03'), ('o', 'note', 'a', 'T02', '2026-01-08'),
        ('o', 'note', 'a', 'T16', '2026-01-05');
";

#[tokio::test]
async fn the_to_do_view_of_0010_returns_the_rows_and_columns_of_0004s() {
    let database = support::database("work_v_todo_0010_is_0004");
    let owner = connect(&database.owner_dsn()).await;
    owner
        .batch_execute("SET search_path TO work, public")
        .await
        .unwrap();
    owner.batch_execute(RECORD).await.unwrap();
    for statement in [
        view(WORK, "v_todo", "v_todo_0004"),
        view(TODO_RUNS_ONCE, "v_todo", "v_todo_0010"),
        view(WORK, "v_goal", "v_goal_over_0004").replace("v_todo vt", "v_todo_0004 vt"),
        view(WORK, "v_goal", "v_goal_over_0010").replace("v_todo vt", "v_todo_0010 vt"),
    ] {
        owner.batch_execute(&statement).await.unwrap();
    }

    let states: BTreeMap<String, (String, Option<String>, i64)> = owner
        .query("SELECT id, status, reason, run_count FROM v_todo_0004", &[])
        .await
        .unwrap()
        .iter()
        .map(|row| (row.get(0), (row.get(1), row.get(2), row.get(3))))
        .collect();
    let expected = [
        ("T01", "planned", None, 0),
        ("T02", "stopped", Some("failed"), 2),
        ("T03", "stopped", Some("failed"), 2),
        ("T04", "planned", None, 0),
        ("T05", "waiting", Some("review"), 1),
        ("T06", "in_progress", None, 2),
        ("T07", "waiting", Some("decision"), 1),
        ("T08", "waiting", Some("review"), 1),
        ("T09", "waiting", Some("hold"), 0),
        ("T10", "waiting", Some("decision"), 1),
        ("T11", "done", None, 1),
        ("T12", "dropped", None, 0),
        ("T13", "stopped", Some("result_missing"), 1),
        ("T14", "stopped", Some("no_response"), 1),
        ("T15", "stopped", Some("no_response"), 1),
        ("T16", "planned", None, 1),
    ];
    assert_eq!(
        states,
        expected
            .into_iter()
            .map(|(id, status, reason, runs)| (
                id.to_owned(),
                (status.to_owned(), reason.map(str::to_owned), runs)
            ))
            .collect()
    );

    // row_to_json keeps the column names in their order, so equal text is equal rows and equal columns.
    let read = async |view: &str| -> String {
        owner
            .query_one(
                &format!("SELECT json_agg(v ORDER BY id)::text FROM {view} v"),
                &[],
            )
            .await
            .unwrap()
            .get(0)
    };
    let old = read("v_todo_0004").await;
    assert_eq!(read("v_todo_0010").await, old);
    assert_eq!(read("v_todo").await, old);
    let goals = read("v_goal_over_0004").await;
    assert_eq!(read("v_goal_over_0010").await, goals);
    let goal_count: i64 = owner
        .query_one("SELECT count(*) FROM v_goal_over_0004", &[])
        .await
        .unwrap()
        .get(0);
    assert_eq!(goal_count, 3);
}

#[tokio::test]
async fn a_to_do_belongs_to_at_most_one_known_repo() {
    let database = support::database("work_todo_repo_keys");
    let owner = connect(&database.owner_dsn()).await;
    owner
        .batch_execute(
            "INSERT INTO work.actor VALUES ('alpha', 'agent', 'Alpha');
             INSERT INTO work.area (id, title, agent_id, created_by) VALUES ('A1', 'Notes', 'alpha', 'alpha');
             INSERT INTO work.todo (id, title, agent_id, created_by, created_at)
             VALUES ('T1', 'Review the notes', 'alpha', 'alpha', now()),
                    ('T2', 'Review the archive', 'alpha', 'alpha', now());
             INSERT INTO work.repo (id, area_id, name, forge_url) VALUES
                 ('A1/album', 'A1', 'album', 'https://forge.example/album'),
                 ('A1/archive', 'A1', 'archive', 'https://forge.example/archive');
             INSERT INTO work.todo_repo (todo_id, repo_id) VALUES ('T1', 'A1/archive');",
        )
        .await
        .unwrap();

    for (todo, repo, refusal) in [
        ("T2", "A1/missing", SqlState::FOREIGN_KEY_VIOLATION),
        ("T999", "A1/album", SqlState::FOREIGN_KEY_VIOLATION),
        ("T1", "A1/album", SqlState::UNIQUE_VIOLATION),
    ] {
        let error = owner
            .execute(
                "INSERT INTO work.todo_repo (todo_id, repo_id) VALUES ($1, $2)",
                &[&todo, &repo],
            )
            .await
            .unwrap_err();
        assert_eq!(error.code(), Some(&refusal), "{todo} {repo}");
    }
}

#[tokio::test]
async fn the_repo_migration_over_existing_to_dos_keeps_them() {
    let database = support::database("work_repo_keeps_todos");
    let owner = connect(&database.owner_dsn()).await;
    // The database was made already migrated, so 0027's tables go before the file runs over the to-dos.
    owner
        .batch_execute(
            "DROP TABLE work.todo_repo, work.repo;
             INSERT INTO work.actor VALUES ('alpha', 'agent', 'Alpha');
             INSERT INTO work.area (id, title, agent_id, created_by) VALUES ('A1', 'Notes', 'alpha', 'alpha');
             INSERT INTO work.todo (id, title, agent_id, created_by, created_at)
             VALUES ('T1', 'Review the notes', 'alpha', 'alpha', now()),
                    ('T2', 'Review the archive', 'alpha', 'alpha', now());",
        )
        .await
        .unwrap();

    owner.batch_execute(REPO).await.unwrap();

    let todos: Vec<(String, String)> = owner
        .query("SELECT id, title FROM work.todo ORDER BY id", &[])
        .await
        .unwrap()
        .iter()
        .map(|row| (row.get(0), row.get(1)))
        .collect();
    assert_eq!(
        todos,
        [
            ("T1".to_owned(), "Review the notes".to_owned()),
            ("T2".to_owned(), "Review the archive".to_owned())
        ]
    );
    let linked: i64 = owner
        .query_one("SELECT count(*) FROM work.todo_repo", &[])
        .await
        .unwrap()
        .get(0);
    assert_eq!(linked, 0);
}

#[tokio::test]
async fn repos_are_shared_while_a_to_dos_repo_shows_only_to_its_agent() {
    let database = support::database("work_repo_shared_todo_repo_rls");
    let owner = connect(&database.owner_dsn()).await;
    owner
        .batch_execute(
            "INSERT INTO work.actor VALUES ('alpha', 'agent', 'Alpha');
             INSERT INTO work.area (id, title, agent_id, created_by) VALUES ('A1', 'Notes', 'alpha', 'alpha');
             INSERT INTO work.todo (id, title, agent_id, created_by, created_at)
             VALUES ('T1', 'Review the notes', 'alpha', 'alpha', now()),
                    ('T2', 'Review the archive', 'alpha', 'alpha', now());",
        )
        .await
        .unwrap();
    let app = connect(&database.app_dsn()).await;
    let ids = async |sql: &str| -> Vec<String> {
        app.query(sql, &[])
            .await
            .unwrap()
            .iter()
            .map(|row| row.get(0))
            .collect()
    };

    app.batch_execute(
        "INSERT INTO work.repo (id, area_id, name, forge_url)
         VALUES ('A1/album', 'A1', 'album', 'https://forge.example/album')",
    )
    .await
    .unwrap();
    assert_eq!(ids("SELECT id FROM work.repo").await, ["A1/album"]);
    let row_security: bool = app
        .query_one("SELECT row_security_active('work.repo')", &[])
        .await
        .unwrap()
        .get(0);
    assert!(!row_security);

    app.batch_execute(
        "SET lina.agent_id = 'alpha';
         INSERT INTO work.todo_repo (todo_id, repo_id) VALUES ('T1', 'A1/album');",
    )
    .await
    .unwrap();
    assert_eq!(ids("SELECT todo_id FROM work.todo_repo").await, ["T1"]);

    app.batch_execute("SET lina.agent_id = 'beta'")
        .await
        .unwrap();
    assert_eq!(ids("SELECT id FROM work.repo").await, ["A1/album"]);
    assert_eq!(
        ids("SELECT todo_id FROM work.todo_repo").await,
        Vec::<String>::new()
    );
    let error = app
        .batch_execute("INSERT INTO work.todo_repo (todo_id, repo_id) VALUES ('T2', 'A1/album')")
        .await
        .unwrap_err();
    assert_eq!(error.code(), Some(&SqlState::INSUFFICIENT_PRIVILEGE));
}
