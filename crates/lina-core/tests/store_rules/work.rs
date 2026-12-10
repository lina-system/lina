//! The rules migrations 0004, 0010 and 0027 leave on the first work record: per-agent rows, the derived to-do view and
//! the shared repository registry.

use std::collections::BTreeMap;

use tokio_postgres::error::SqlState;

use crate::*;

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
    let (_db, o) = open_owner("work_agent_rls_forced").await;
    let sql = "SELECT c.relname::text, c.relrowsecurity AND c.relforcerowsecurity AND EXISTS (SELECT 1 FROM pg_policy p WHERE p.polrelid = c.oid AND p.polname = 'lina_agent_rows') FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace JOIN pg_attribute a ON a.attrelid = c.oid WHERE n.nspname = 'work' AND c.relkind = 'r' AND a.attname = 'agent_id' AND NOT a.attisdropped";
    let tables: BTreeMap<String, bool> = q2(&o, sql, &[]).await.into_iter().collect();
    for table in [
        "area", "project", "goal", "todo", "run", "wait", "decision", "link", "event", "outbox",
        "artifact",
    ] {
        assert!(tables.contains_key(table), "{table}");
    }
    assert!(tables.values().all(|forced| *forced), "{tables:?}");
}

#[tokio::test]
async fn an_agent_reads_only_its_own_work_areas() {
    let (db, o) = open_owner("work_agent_rows_hidden").await;
    let app = connect(&db.app_dsn()).await;
    seq! {
        exec(&o, "INSERT INTO work.actor VALUES ('a', 'agent', 'A'), ('b', 'agent', 'B'); INSERT INTO work.area (id, title, agent_id, created_by) VALUES ('a', 'A', 'a', 'a'), ('b', 'B', 'b', 'b');").await;
        exec(&app, "SET lina.agent_id = 'a'").await;
        assert_eq!(q2::<String, String>(&app, "SELECT id, agent_id FROM work.area ORDER BY id", &[]).await, [("a".to_owned(), "a".to_owned())]);
    }
}

#[tokio::test]
async fn the_work_migration_runs_again_on_a_migrated_store() {
    let (_db, o) = open_owner("work_0004_reruns").await;
    exec(&o, WORK).await;
}

fn view(m: &str, name: &str, as_name: &str) -> String {
    let head = format!("CREATE OR REPLACE VIEW {name} WITH (security_invoker = true) AS\n");
    let body = m.split_once(&head).unwrap().1.split_once(";\n").unwrap().0;
    format!("CREATE VIEW {as_name} AS\n{body}")
}

const RECORD: &str = "
    INSERT INTO actor VALUES ('o', 'human', 'O'), ('a', 'agent', 'A');
    INSERT INTO area (id, title, agent_id, created_by) VALUES ('A1', 'A', 'a', 'o');
    INSERT INTO goal (id, area_id, title, agent_id, created_by, created_at) VALUES
        ('G1', 'A1', 'G1', 'a', 'o', '2026-01-01'), ('G2', 'A1', 'G2', 'a', 'o', '2026-01-01'), ('G3', 'A1', 'G3', 'a', 'o', '2026-01-01');
    INSERT INTO run (id, runner, title, agent_id, created_at, started_at, last_activity_at, ended_at, exit_code, result_path, cancelled_at, background_since) VALUES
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
        ('T01', 'G1', 'T01', 'a', 'o', '2026-01-01', NULL, NULL), ('T02', 'G1', 'T02', 'a', 'o', '2026-01-01', NULL, NULL),
        ('T03', 'G1', 'T03', 'a', 'o', '2026-01-01', NULL, NULL), ('T04', 'G1', 'T04', 'a', 'o', '2026-01-01', NULL, NULL),
        ('T05', 'G1', 'T05', 'a', 'o', '2026-01-01', NULL, NULL), ('T06', 'G2', 'T06', 'a', 'o', '2026-01-01', NULL, NULL),
        ('T07', 'G2', 'T07', 'a', 'o', '2026-01-01', NULL, NULL), ('T08', 'G2', 'T08', 'a', 'o', '2026-01-01', NULL, NULL),
        ('T09', 'G2', 'T09', 'a', 'o', '2026-01-01', NULL, NULL), ('T10', 'G3', 'T10', 'a', 'o', '2026-01-01', NULL, NULL),
        ('T11', 'G3', 'T11', 'a', 'o', '2026-01-01', '2026-01-03', 'done'), ('T12', 'G3', 'T12', 'a', 'o', '2026-01-01', '2026-01-03', 'dropped'),
        ('T13', NULL, 'T13', 'a', 'o', '2026-01-01', NULL, NULL), ('T14', NULL, 'T14', 'a', 'o', '2026-01-01', NULL, NULL),
        ('T15', NULL, 'T15', 'a', 'o', '2026-01-01', NULL, NULL), ('T16', NULL, 'T16', 'a', 'o', '2026-01-01', NULL, NULL);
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
        (1, 'T08', 'feedback', 'feedback', '2026-01-03', NULL, 'a'), (2, 'T08', 'review', 'review', '2026-01-05', NULL, 'a'),
        (3, 'T08', 'hold', 'hold', '2026-01-09', '2026-01-09', 'a'), (4, 'T09', 'hold', 'hold', '2026-01-05', NULL, 'a'),
        (5, 'T09', 'blocked_by_item', 'blocked_by_item', '2026-01-05', NULL, 'a'), (6, 'T12', 'hold', 'hold', '2026-01-02', NULL, 'a');
    INSERT INTO event (actor_id, kind, agent_id, todo_id, at) VALUES
        ('o', 'note', 'a', 'T02', '2026-01-03'), ('o', 'note', 'a', 'T02', '2026-01-08'), ('o', 'note', 'a', 'T16', '2026-01-05');
";

#[tokio::test]
async fn the_to_do_view_of_0010_returns_the_rows_and_columns_of_0004s() {
    let (_db, o) = open_owner("work_v_todo_0010_is_0004").await;
    seq! { exec(&o, "SET search_path TO work, public").await; exec(&o, RECORD).await; }
    table! { |stmt| { exec(&o, &stmt).await; };
        view(WORK, "v_todo", "v_todo_0004"); view(TODO_RUNS_ONCE, "v_todo", "v_todo_0010");
        view(WORK, "v_goal", "v_goal_over_0004").replace("v_todo vt", "v_todo_0004 vt");
        view(WORK, "v_goal", "v_goal_over_0010").replace("v_todo vt", "v_todo_0010 vt");
    }
    let states: BTreeMap<String, (String, Option<String>, i64)> = o
        .query("SELECT id, status, reason, run_count FROM v_todo_0004", &[])
        .await
        .unwrap()
        .iter()
        .map(|r| (r.get(0), (r.get(1), r.get(2), r.get(3))))
        .collect();
    let mut want = BTreeMap::new();
    table! { |(id, s, r, n)| { want.insert(id.to_owned(), (s.to_owned(), r.map(str::to_owned), n)); };
        ("T01", "planned", None, 0); ("T02", "stopped", Some("failed"), 2); ("T03", "stopped", Some("failed"), 2); ("T04", "planned", None, 0);
        ("T05", "waiting", Some("review"), 1); ("T06", "in_progress", None, 2); ("T07", "waiting", Some("decision"), 1); ("T08", "waiting", Some("review"), 1);
        ("T09", "waiting", Some("hold"), 0); ("T10", "waiting", Some("decision"), 1); ("T11", "done", None, 1); ("T12", "dropped", None, 0);
        ("T13", "stopped", Some("result_missing"), 1); ("T14", "stopped", Some("no_response"), 1); ("T15", "stopped", Some("no_response"), 1); ("T16", "planned", None, 1);
    }
    let read = async |v: &str| {
        one::<String>(
            &o,
            &format!("SELECT json_agg(v ORDER BY id)::text FROM {v} v"),
            &[],
        )
        .await
    };
    let (old, goals) = (read("v_todo_0004").await, read("v_goal_over_0004").await);
    check! {
        states => want; read("v_todo_0010").await => old; read("v_todo").await => old;
        read("v_goal_over_0010").await => goals; count_of(&o, "SELECT count(*) FROM v_goal_over_0004", &[]).await => 3;
    }
}

#[tokio::test]
async fn a_to_do_belongs_to_at_most_one_known_repo() {
    let (_db, o) = open_owner("work_todo_repo_keys").await;
    exec(&o, "INSERT INTO work.actor VALUES ('alpha', 'agent', 'Alpha');
        INSERT INTO work.area (id, title, agent_id, created_by) VALUES ('A1', 'Notes', 'alpha', 'alpha');
        INSERT INTO work.todo (id, title, agent_id, created_by, created_at) VALUES ('T1', 'Review the notes', 'alpha', 'alpha', now()), ('T2', 'Review the archive', 'alpha', 'alpha', now());
        INSERT INTO work.repo (id, area_id, name, forge_url) VALUES ('A1/album', 'A1', 'album', 'https://forge.example/album'), ('A1/archive', 'A1', 'archive', 'https://forge.example/archive');
        INSERT INTO work.todo_repo (todo_id, repo_id) VALUES ('T1', 'A1/archive');").await;
    let q = "INSERT INTO work.todo_repo (todo_id, repo_id) VALUES ($1, $2)";
    table! { |(todo, repo, refusal)| { assert_eq!(err_code(o.execute(q, &[&todo, &repo]).await), refusal, "{todo} {repo}"); };
        ("T2", "A1/missing", SqlState::FOREIGN_KEY_VIOLATION); ("T999", "A1/album", SqlState::FOREIGN_KEY_VIOLATION); ("T1", "A1/album", SqlState::UNIQUE_VIOLATION);
    }
}

#[tokio::test]
async fn the_repo_migration_over_existing_to_dos_keeps_them() {
    let (_db, o) = open_owner("work_repo_keeps_todos").await;
    seq! {
        exec(&o, "DROP TABLE work.todo_repo, work.repo; INSERT INTO work.actor VALUES ('alpha', 'agent', 'Alpha'); INSERT INTO work.area (id, title, agent_id, created_by) VALUES ('A1', 'Notes', 'alpha', 'alpha'); INSERT INTO work.todo (id, title, agent_id, created_by, created_at) VALUES ('T1', 'Review the notes', 'alpha', 'alpha', now()), ('T2', 'Review the archive', 'alpha', 'alpha', now());").await;
        exec(&o, REPO).await;
    }
    check! {
        q2::<String, String>(&o, "SELECT id, title FROM work.todo ORDER BY id", &[]).await => [("T1".to_owned(), "Review the notes".to_owned()), ("T2".to_owned(), "Review the archive".to_owned())];
        count_of(&o, "SELECT count(*) FROM work.todo_repo", &[]).await => 0;
    }
}

#[tokio::test]
async fn repos_are_shared_while_a_to_dos_repo_shows_only_to_its_agent() {
    let (db, o) = open_owner("work_repo_shared_todo_repo_rls").await;
    let app = connect(&db.app_dsn()).await;
    seq! {
        exec(&o, "INSERT INTO work.actor VALUES ('alpha', 'agent', 'Alpha'); INSERT INTO work.area (id, title, agent_id, created_by) VALUES ('A1', 'Notes', 'alpha', 'alpha'); INSERT INTO work.todo (id, title, agent_id, created_by, created_at) VALUES ('T1', 'Review the notes', 'alpha', 'alpha', now()), ('T2', 'Review the archive', 'alpha', 'alpha', now());").await;
        exec(&app, "INSERT INTO work.repo (id, area_id, name, forge_url) VALUES ('A1/album', 'A1', 'album', 'https://forge.example/album')").await;
    }
    check! { query_strs(&app, "SELECT id FROM work.repo").await => ["A1/album"]; !one::<bool>(&app, "SELECT row_security_active('work.repo')", &[]).await => true; }
    seq! {
        exec(&app, "SET lina.agent_id = 'alpha'; INSERT INTO work.todo_repo (todo_id, repo_id) VALUES ('T1', 'A1/album');").await;
        assert_eq!(query_strs(&app, "SELECT todo_id FROM work.todo_repo").await, ["T1"]);
        exec(&app, "SET lina.agent_id = 'beta'").await;
    }
    check! {
        query_strs(&app, "SELECT id FROM work.repo").await => ["A1/album"];
        query_strs(&app, "SELECT todo_id FROM work.todo_repo").await => Vec::<String>::new();
        err_code(app.batch_execute("INSERT INTO work.todo_repo (todo_id, repo_id) VALUES ('T2', 'A1/album')").await) => SqlState::INSUFFICIENT_PRIVILEGE;
    }
}
