//! What `lina-core migrate` makes of a store that starts empty and of one restored from a dump of v0.0.1-alpha.1: the
//! tables no code reads and the roles honcho and lina_refiner are gone (migrations 0204 and 0205), and every table
//! that stays is in the schema of its domain with its rows (migration 0206). And what it makes of a store that stopped
//! at an earlier migration with rows of that time: each of those migrations rewrites the rows it was written for.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::Path;
use std::process::Output;
use std::time::Duration;

use lina_core::goals::{self, NewTodo, OpenedBy};
use lina_core::outgoing;
use lina_core::settings::{self, SettingsEdit, SettingsWrite, settings_revision, settings_write};
use lina_core::store::{AgentId, Store};
use serde_json::{Value, json};
use tokio_postgres::Client;
use uuid::Uuid;

use crate::{cli_ok, connect_pg, db_init, lina_cli, read_json, shared, store, support};

/// The last migration of v0.0.1-alpha.1.
const ALPHA_1: &str = "0203";

/// What the first-start script of v0.0.1-alpha.1 made and today's does not.
const ALPHA_1_FIRST_START: &str = "CREATE ROLE honcho LOGIN PASSWORD 'p';
    CREATE SCHEMA ltm AUTHORIZATION honcho; GRANT CREATE ON DATABASE lina TO honcho; GRANT USAGE ON SCHEMA ltm TO lina_app;";

/// Rows of an alpha.1 store: in tables that stay, and in tables that go while a staying row points at them or
/// they point at a staying row.
const ROWS: &str = "
    INSERT INTO memory.agents (agent_id, model) VALUES ('ada', 'test-model'), ('ben', 'test-model');
    INSERT INTO memory.conversations (conversation_id, agent_id, kind, system_prompt)
        SELECT gen_random_uuid(), agent, 'app', 'You are ' || agent || ', a LINA agent.' FROM unnest(ARRAY['ada', 'ben']) AS agent;
    INSERT INTO memory.messages (uid, source, agent_id, role, content, content_sha256)
        VALUES ('agent:ada:u1', 'agent', 'ada', 'user', 'We met at the station.', 'x'), ('agent:ada:a1', 'agent', 'ada', 'assistant', 'Lunch at noon.', 'x');
    INSERT INTO work.settings (rev, by, base, settings) VALUES (1, '{\"agent\": \"ada\"}', 0, '{\"theme\": \"dark\"}');
    INSERT INTO work.settings (rev, by, base, settings, changes) VALUES (2, '{\"agent\": \"ada\"}', 1, '{\"theme\": \"dark\", \"devices\": {\"workers\": {\"box\": {\"cap\": 2}}}}',
        '[{\"path\": \"devices.workers.box.cap\", \"from\": 1, \"to\": 2}, {\"path\": \"devices\", \"from\": null, \"to\": {\"workers\": {\"box\": {\"cap\": 1}}}}, {\"path\": \"theme\", \"from\": null, \"to\": \"dark\"}]');
    INSERT INTO work.machines (machine_id, name, keeper) VALUES (gen_random_uuid(), 'box', 'ada');
    INSERT INTO reports.report (report_id, agent_id, title, summary) VALUES ('rep_000000000001', 'ada', 'Weekly review', 'What moved this week.');
    INSERT INTO vec.chunks (source, agent_id, message_ids, text) VALUES ('messages', 'ada', '{1,2}', 'We met at the station.');
    INSERT INTO brain.pages (slug, type, title, compiled_truth, content_sha256) VALUES ('peach', 'concept', 'Peach', 'A fruit.', 'x');
    INSERT INTO brain.atoms (page_slug, claim) VALUES ('peach', 'A peach is a fruit.');
    INSERT INTO roster.people (name) VALUES ('Ada');
    INSERT INTO channel.accounts (channel, key) VALUES ('talk', 'a-1');
    INSERT INTO brain.roots (path, mapping) VALUES ('wiki', '{}');
    INSERT INTO brain.pages (slug, page_id, root_id, path, type, title, compiled_truth, content_sha256)
        SELECT 'plum', 7, root_id, 'plum.md', 'concept', 'Plum', 'A fruit.', 'x' FROM brain.roots;
    INSERT INTO memory.word_list (avoid_word, use_word, reason) VALUES ('slot', 'place', 'calque');
    INSERT INTO memory.word_pairs (entry_id, flagged, fixed) SELECT entry_id, 'A flagged sentence.', 'A fixed sentence.' FROM memory.word_list;
    INSERT INTO work.actor VALUES ('o', 'human', 'O'), ('a', 'agent', 'A');
    INSERT INTO work.area (id, title, agent_id, created_by) VALUES ('A1', 'A', 'a', 'o');
    INSERT INTO work.goal (id, area_id, title, agent_id, created_by, created_at) VALUES ('G1', 'A1', 'G1', 'a', 'o', '2026-01-01');
    INSERT INTO ctx.metadata (agent_id, key, value) VALUES ('ada', 'k1', 'one'), ('ben', 'k1', 'two');
    INSERT INTO ctx.lcm_messages (agent_id, store_id, session_id, text_uid, content_sha256, timestamp) VALUES ('ada', 1000, 's', 'agent:ada:u1', 'x', 0);";

/// The tables and views migrations 0204 and 0205 drop outside schema ctx, which goes whole.
#[rustfmt::skip]
pub(crate) const DROPPED: &[&str] = &[
    "brain.atoms", "brain.dream_inputs", "brain.dream_pages_seen", "brain.edges", "brain.merges", "brain.search_docs", "brain.search_terms",
    "memory.identity_links", "memory.personal_job_events", "memory.personal_job_sessions", "memory.personal_marks", "memory.taste_consumed", "memory.taste_voice_claims",
    "reports.desk_alias", "reports.desk_image", "vec.reembed_progress",
    "work.actor", "work.area", "work.artifact", "work.decision", "work.event", "work.goal", "work.link", "work.outbox", "work.project",
    "work.repo", "work.run", "work.run_todo", "work.setting", "work.status_label", "work.todo", "work.todo_repo", "work.wait",
    "brain.cycle_lock", "brain.dream_cycles", "brain.proposals", "brain.roots", "brain.timeline", "brain.dream_metrics", "brain.proposal_acceptance",
    "memory.identities", "memory.identity_keys", "memory.korean_eval_baselines", "memory.korean_eval_texts", "memory.rule_offers", "memory.word_list", "memory.word_pairs",
    "memory.message_source_speakers", "work.corrections", "work.goal_retro",
];

/// Where migration 0206 moved a table of v0.0.1-alpha.1, or its own name when it stays where it was.
fn moved(table: &str) -> String {
    include_str!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../storage/postgres/renames.tsv"
    ))
    .lines()
    .map(|line| line.split('\t').collect::<Vec<_>>())
    .find(|fields| fields[0] == "table" && fields[1] == table)
    .map_or(table, |fields| fields[2])
    .to_owned()
}

/// What must be gone after migrations 0204 to 0206 and the move of tables to `channels` and is still there. A function that
/// a later migration restates from an old version would still name a moved object in its body.
async fn left(c: &Client) -> Vec<String> {
    let dropped: Vec<String> = DROPPED.iter().map(|t| (*t).to_owned()).collect();
    rows! { c, "SELECT 'schema ' || nspname FROM pg_namespace WHERE nspname IN ('ctx', 'ltm', 'brain', 'channel', 'reports', 'roster', 'vec', 'work')
        UNION ALL SELECT 'role ' || rolname FROM pg_roles WHERE rolname IN ('honcho', 'lina_refiner')
        UNION ALL SELECT 'table ' || n.nspname || '.' || c.relname FROM pg_class AS c JOIN pg_namespace AS n ON n.oid = c.relnamespace
            WHERE n.nspname || '.' || c.relname = ANY ($1)
        UNION ALL SELECT 'column memory.pages.' || attname FROM pg_attribute WHERE attrelid = 'memory.pages'::regclass AND attname = 'root_id' AND NOT attisdropped
        UNION ALL SELECT 'function ' || oid::regprocedure FROM pg_proc WHERE proname ~ 'rule_offer'
        UNION ALL SELECT 'relation memory.' || relname FROM pg_class WHERE relnamespace = 'memory'::regnamespace AND relname ~ '^channel_'
        UNION ALL SELECT 'function ' || oid::regprocedure FROM pg_proc WHERE pronamespace = 'memory'::regnamespace AND proname ~ '^(channel_|add_channel_line$)'
        UNION ALL SELECT 'in channels ' || relname FROM pg_class WHERE relnamespace = 'channels'::regnamespace AND relname ~ '^channel_'
        UNION ALL SELECT 'in channels ' || proname FROM pg_proc WHERE pronamespace = 'channels'::regnamespace AND proname ~ '^channel_'
        UNION ALL SELECT 'body of ' || oid::regprocedure FROM pg_proc WHERE prosrc ~ 'memory\\.(channel_|add_channel_line\\M)'
        ORDER BY 1", dropped }
}

async fn counts(c: &Client) -> BTreeMap<String, i64> {
    let tables: Vec<(String, String)> = rows! { c, "SELECT n.nspname || '.' || c.relname, format('SELECT count(*) FROM %I.%I', n.nspname, c.relname)
        FROM pg_class AS c JOIN pg_namespace AS n ON n.oid = c.relnamespace
        WHERE c.relkind = 'r' AND n.nspname NOT IN ('pg_catalog', 'information_schema') AND n.nspname NOT LIKE 'pg\\_%'" => |r| (r.get(0), r.get(1)) };
    let mut counts = BTreeMap::new();
    for (table, count) in tables {
        let rows: i64 = q1! { c, &count };
        counts.insert(table, rows);
    }
    counts
}

fn migrations() -> Vec<(String, String)> {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../storage/postgres/migrations");
    let mut files: Vec<String> = fs::read_dir(&dir)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .filter(|name| name.ends_with(".sql"))
        .collect();
    files.sort();
    files
        .into_iter()
        .map(|name| {
            let sql = fs::read_to_string(dir.join(&name)).unwrap();
            (name, sql)
        })
        .collect()
}

/// The number of the one migration whose name ends with `suffix`, so that a test names a migration by what it does.
pub(crate) fn number_of(suffix: &str) -> String {
    let named: Vec<String> = migrations()
        .into_iter()
        .filter(|(name, _)| name.ends_with(suffix))
        .map(|(name, _)| name[..4].to_owned())
        .collect();
    assert_eq!(named.len(), 1, "one migration ends with {suffix}");
    named[0].clone()
}

pub(crate) fn after_alpha_1() -> usize {
    migrations()
        .iter()
        .filter(|(name, _)| &name[..4] > ALPHA_1)
        .count()
}

/// Applies the migrations below `next`, as the `lina-core migrate` of that time did.
async fn migrate_below(c: &Client, next: &str) {
    batch! { c, "CREATE TABLE memory.schema_migrations (version text PRIMARY KEY, name text NOT NULL, applied_at timestamptz NOT NULL DEFAULT now())" };
    for (name, sql) in migrations() {
        if &name[..4] < next {
            batch! { c, &format!("BEGIN;\n{sql}\n;INSERT INTO memory.schema_migrations (version, name) VALUES ('{}', '{name}'); COMMIT; RESET ALL", &name[..4]) };
        }
    }
}

/// Applies the migrations v0.0.1-alpha.1 shipped, as its `lina-core migrate` did: 0204 is the first after them.
async fn migrate_as_alpha_1(c: &Client) {
    migrate_below(c, "0204").await;
}

/// A store as the `lina-core migrate` of a release left it: the migrations below `next`, and no rows.
pub(crate) async fn store_below(next: &str) -> (support::Unmigrated, Client) {
    let store = support::unmigrated();
    let c = connect_pg(&store.owner_dsn("lina")).await;
    batch! { c, ALPHA_1_FIRST_START };
    migrate_below(&c, next).await;
    (store, c)
}

/// `sql`, written for a store below 0461, with the tables and functions 0461 moved to memory under their names now.
pub(crate) fn now_in_memory(sql: &str) -> String {
    include_str!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../storage/postgres/renames.tsv"
    ))
    .lines()
    .map(|line| line.split('\t').collect::<Vec<_>>())
    .filter(|row| {
        matches!(row[0], "table" | "function")
            && row[1].starts_with("world.")
            && row[2].starts_with("memory.")
    })
    .fold(sql.to_owned(), |sql, row| sql.replace(row[1], row[2]))
}

/// Moves the ledger to where a later `lina-core migrate` keeps it, which a backup of that time reads.
pub(crate) async fn move_ledger(c: &Client) {
    batch! { c, "ALTER TABLE memory.schema_migrations SET SCHEMA public" };
}

/// A comparison across all migrations finds one reviewed drop, a constant of the kind table that nothing read, and
/// nothing else missing or changed. The report does not compare the rows of a table that lost a column; the test of
/// that migration compares those of the kind table.
fn lost_only_the_unread_pace(report: &Output) {
    let out = String::from_utf8_lossy(&report.stdout);
    let lost: Vec<_> = out
        .lines()
        .filter(|l| l.starts_with("missing") || l.starts_with("changed"))
        .collect();
    eq! { lost, ["missing columns: memory.bond_kinds (recovery_pace_days)"], "{out}{}", String::from_utf8_lossy(&report.stderr) };
}

pub(crate) async fn alpha_1_store() -> (support::Unmigrated, Client) {
    let store = support::unmigrated();
    let c = connect_pg(&store.owner_dsn("lina")).await;
    batch! { c, ALPHA_1_FIRST_START };
    migrate_as_alpha_1(&c).await;
    batch! { c, ROWS };
    (store, c)
}

/// A store that stopped just below migration `next` and holds `rows`, migrated to the end. With `again`, migration
/// `next` has also run once outside the ledger, so that the migrate runs it a second time.
async fn migrated_from_below(next: &str, rows: &str, again: bool) -> (support::Unmigrated, Client) {
    let store = support::unmigrated();
    let c = connect_pg(&store.owner_dsn("lina")).await;
    batch! { c, ALPHA_1_FIRST_START };
    migrate_below(&c, next).await;
    batch! { c, rows };
    if again {
        let all = migrations();
        let (_, sql) = all.iter().find(|(name, _)| &name[..4] == next).unwrap();
        batch! { c, &format!("{sql}\n;RESET ALL") };
    }
    store.migrate("lina");
    (store, c)
}

const EXTERNAL_MESSAGE: &str = "INSERT INTO memory.messages (uid, source, agent_id, scope, role, content, content_sha256)
    VALUES ('messages:shared', 'messages', NULL, 'agents', 'user', 'the parcel is at the neighbour', 'x');";
const VECTOR: &str = "(SELECT array_agg(0.1)::vector FROM generate_series(1, 1024))";

#[tokio::test]
async fn forget_upgrade_keeps_existing_messages_and_starts_with_no_withdrawals() {
    let next = number_of("_forget_source.sql");
    let (store, c) = store_below(&next).await;
    batch!(c, "INSERT INTO talk.messages (uid, source, agent_id, scope, role, content, content_sha256, ts)
        VALUES ('*:prior', 'agent', '*', 'agents', 'user', 'Original message', 'x', now())");
    store.migrate("lina");
    let text: String = q1!(
        c,
        "SELECT content FROM talk.messages WHERE uid='*:prior' AND forgotten_at IS NULL"
    );
    assert_eq!(text, "Original message");
    let count: i64 = q1!(c, "SELECT count(*) FROM memory.forgotten");
    assert_eq!(count, 0);
}

#[tokio::test]
async fn the_external_messages_migration_applied_twice_leaves_one_shared_select_policy() {
    let (_store, c) = migrated_from_below("0005", "", true).await;
    let policies: i64 = q1! { c, "SELECT count(*) FROM pg_policy WHERE polrelid = 'talk.messages'::regclass AND polname = 'lina_shared_messages' AND polcmd = 'r'" };
    eq! { policies, 1 };
}

#[tokio::test]
async fn the_shared_vectors_migration_gives_vectors_written_with_the_none_owner_the_shared_owner() {
    let rows = format!("{EXTERNAL_MESSAGE}
        WITH chunk AS (INSERT INTO vec.chunks (source, agent_id, message_ids, text) SELECT 'messages', 'None', ARRAY[message_id], content FROM memory.messages RETURNING chunk_id)
        INSERT INTO vec.embeddings (kind, item_id, agent_id, model, dim, embedding) SELECT 'chunk', chunk_id, 'None', 'm', 1024, {VECTOR} FROM chunk");
    let (_store, c) = migrated_from_below("0009", &rows, true).await;
    let owners: Vec<(String, String)> = rows! { c, "SELECT (SELECT string_agg(agent_id, ',') FROM memory.chunks), (SELECT string_agg(agent_id, ',') FROM memory.embeddings)" => |r| (r.get(0), r.get(1)) };
    eq! { owners, [("*".to_owned(), "*".to_owned())] };
}

#[tokio::test]
async fn the_speaker_migration_backfills_old_rows_by_their_stored_fields_alone_and_runs_again() {
    let rows = "INSERT INTO memory.messages (uid, source, agent_id, role, tool_name, author, native, content, content_sha256) VALUES
        ('agent:p:u1', 'agent', 'p', 'user', NULL, NULL, '{}', 'x', 'x'), ('agent:p:a1', 'agent', 'p', 'assistant', NULL, NULL, '{}', 'x', 'x'),
        ('agent:p:t1', 'agent', 'p', 'tool', 'web_search', NULL, '{}', 'x', 'x'), ('agent:p:s1', 'agent', 'p', 'user', NULL, NULL, '{\"_compressed_summary\": true}', 'x', 'x'),
        ('messages:x1', 'messages', NULL, 'user', NULL, 'kakao:k-1', '{}', 'x', 'x'),
        ('heart:p:h1', 'heart', 'p', NULL, NULL, NULL, '{\"evidence\": [\"agent:p:u1\", \"agent:p:a1\"]}', 'x', 'x'),
        ('honcho:w:m1', 'agent', 'w', 'user', NULL, NULL, '{}', 'x', 'x')";
    let (_store, c) = migrated_from_below("0013", rows, true).await;
    let speakers: Vec<(String, String, Option<String>)> = rows! { c, "SELECT uid, speaker, speaker_ref FROM talk.messages ORDER BY uid" => |r| (r.get(0), r.get(1), r.get(2)) };
    let want = [
        ("agent:p:a1", "agent", Some("agent:p")),
        ("agent:p:s1", "agent", Some("agent:p")),
        ("agent:p:t1", "outside", Some("tool:web_search")),
        ("agent:p:u1", "unknown", None),
        ("heart:p:h1", "agent", Some("agent:p")),
        ("honcho:w:m1", "unknown", None),
        ("messages:x1", "outside", Some("kakao:k-1")),
    ]
    .map(|(uid, kind, reference)| {
        (
            uid.to_owned(),
            kind.to_owned(),
            reference.map(str::to_owned),
        )
    });
    eq! { speakers, want };
}

#[tokio::test]
async fn migration_0014_applies_on_a_store_holding_memory_and_vector_rows_keeps_them_and_runs_again()
 {
    let rows = format!("INSERT INTO memory.messages (uid, source, agent_id, role, content, content_sha256) VALUES ('agent:alpha:1', 'agent', 'alpha', 'user', 'hello', encode(sha256(convert_to('hello', 'UTF8')), 'hex'));
        INSERT INTO vec.embeddings (kind, item_id, agent_id, model, dim, embedding) VALUES ('chunk', 1, 'alpha', 'm', 1024, {VECTOR})");
    let (_store, c) = migrated_from_below("0014", &rows, true).await;
    let kept: String = q1! { c, "SELECT (SELECT string_agg(uid || '|' || content, ',') FROM talk.messages) || ' ' || (SELECT string_agg(kind || '|' || agent_id, ',') FROM memory.embeddings)
    || ' pages ' || (SELECT count(*) FROM memory.pages)" };
    eq! { kept, "agent:alpha:1|hello chunk|alpha pages 0" };
}

#[tokio::test]
async fn migration_0025_runs_again_and_every_reports_table_forces_the_agent_row_policy() {
    let (_store, c) = migrated_from_below("0025", "", true).await;
    let forced: Vec<(String, bool, bool)> = rows! { c, "SELECT c.relname::text, c.relrowsecurity, c.relforcerowsecurity FROM pg_policy p JOIN pg_class c ON c.oid = p.polrelid
    WHERE c.oid IN ('goals.reports'::regclass, 'goals.report_versions'::regclass) AND p.polname = 'lina_agent_rows' ORDER BY 1" => |r| (r.get(0), r.get(1), r.get(2)) };
    eq! { forced, ["report_versions", "reports"].map(|t| (t.to_owned(), true, true)) };
}

const AGENT: &str = "INSERT INTO memory.agents (agent_id, model) VALUES ('alpha', 'test-model');";

#[tokio::test]
async fn the_migration_ends_an_open_tool_todo_as_the_cores_with_no_answer() {
    let rows = format!("{AGENT} INSERT INTO work.todos (todo_id, keeper, what, why, recommend, once_key)
        VALUES (gen_random_uuid(), 'alpha', 'claude on machine box failed its proof run', 'why', 'recommend', 'tool:box:claude')");
    let (_store, c) = migrated_from_below("0115", &rows, false).await;
    let ended: Vec<(String, Option<String>, Option<String>)> = rows! { c, "SELECT state, ended_by, answer FROM goals.todos" => |r| (r.get(0), r.get(1), r.get(2)) };
    eq! { ended, [("done".to_owned(), Some("core".to_owned()), None)] };
}

#[tokio::test]
async fn the_migration_marks_the_to_dos_an_agent_or_the_core_opened() {
    let rows = format!("{AGENT} INSERT INTO work.todos (todo_id, keeper, what, why, once_key) VALUES (gen_random_uuid(), 'alpha', 'persons', '', NULL),
        (gen_random_uuid(), 'alpha', 'agents', 'The plan waits on it.', NULL), (gen_random_uuid(), 'alpha', 'cores', '', 'drive:ask')");
    let (_store, c) = migrated_from_below("0122", &rows, false).await;
    let marks: Vec<(String, String)> = rows! { c, "SELECT what, opened_by FROM goals.todos ORDER BY what" => |r| (r.get(0), r.get(1)) };
    eq! { marks, [("agents", "agent"), ("cores", "agent"), ("persons", "person")].map(|(w, m)| (w.to_owned(), m.to_owned())) };
}

const OPEN_TODO: Uuid = Uuid::from_u128(0x7f0c4a2e_1b6d_4c8a_9a35_2d1f6e8b9c01);

async fn item_read(s: &Store, todo: Uuid) -> Value {
    let item = shared(s, async |tx| goals::item(tx, todo, Duration::ZERO).await).await;
    let mut read = serde_json::to_value(item.expect("the to-do reads")).unwrap();
    for own in ["id", "since"] {
        read.as_object_mut().unwrap().remove(own);
    }
    read
}

#[tokio::test]
async fn the_assigned_and_prepared_migration_keeps_an_open_to_do_and_reads_it_as_a_new_one_does() {
    let (old, c) = store_below(&number_of("_todo_assigned_prepared.sql")).await;
    batch! { c, &format!("INSERT INTO world.agents (agent_id, model) VALUES ('alpha', 'test-model');
        INSERT INTO goals.todos (todo_id, keeper, what, why, opened_by, shown_at)
        VALUES ('{OPEN_TODO}', 'alpha', 'Review the draft', 'It waits on it.', 'agent', now())") };
    let row = "SELECT to_jsonb(w) - 'assigned_agent' - 'prepared' - 'external_ref' - 'external_state' - 'external_revision'
        - 'milestone' - 'labels' - 'import_key' - 'import_due' - 'on_hold_since' FROM goals.todos w";
    let before: Value = q1! { c, row };
    old.migrate("lina");
    let after: Value = q1! { c, row };
    eq! { after, before, "the row is as it was" };
    let bare: bool = q1! { c, "SELECT assigned_agent IS NULL AND prepared IS NULL AND on_hold_since IS NULL FROM goals.todos" };
    ok! { bare };
    let migrated = Store::connect(&old.app_dsn("lina"), 1).await.unwrap();

    let db = db_init("migrate_assigned_prepared_fresh", &["alpha"]);
    let fresh = store(&db, 1).await;
    let opened = NewTodo {
        goal: None,
        task: None,
        what: "Review the draft",
        why: "It waits on it.",
        recommend: "",
        material: "",
        once_key: None,
        options: &[],
        due: None,
        judgement: false,
        held: false,
        opened_by: OpenedBy::Agent,
    };
    let todo = shared(&fresh, async |tx| {
        goals::todo_open(tx, &AgentId::new("alpha"), opened).await
    })
    .await;
    eq! { item_read(&migrated, OPEN_TODO).await, item_read(&fresh, todo.unwrap().0).await };
}

#[tokio::test]
async fn the_external_items_migration_keeps_to_dos_and_numbers_tasks_by_their_first_pull_request() {
    let (store, c) = store_below(&number_of("_goal_external_items.sql")).await;
    batch! { c, &format!("INSERT INTO world.agents (agent_id, model) VALUES ('alpha', 'test-model');
        INSERT INTO goals.todos (todo_id, keeper, what, once_key, opened_by, shown_at) VALUES ('{OPEN_TODO}', 'alpha', 'Review the draft', 'stuck:a', 'agent', now());
        INSERT INTO talk.conversations (conversation_id, agent_id, kind, system_prompt) VALUES ('00000000-0000-0000-0000-0000000000c1', 'alpha', 'goal', 'You drive one goal.');
        INSERT INTO goals.goals (goal_id, agent, conversation_id, title, direction) VALUES ('00000000-0000-0000-0000-0000000000a1', 'alpha', '00000000-0000-0000-0000-0000000000c1', 'Yard', 'd');
        INSERT INTO goals.tasks (task_id, goal_id, n, title, done_when, kind, brief)
            SELECT ('00000000-0000-0000-0000-000000000b0' || n)::uuid, '00000000-0000-0000-0000-0000000000a1', n, 'Task ' || n, 'w', 'other', 'b' FROM generate_series(1, 4) n;
        INSERT INTO goals.pull_requests (pull_request_id, task_id, repo, branch, base, head, opened_at)
            SELECT gen_random_uuid(), ('00000000-0000-0000-0000-000000000b0' || n)::uuid, repo, branch, 'main', 'h', at::timestamptz
            FROM (VALUES (1, 'album', 'late', '2026-01-03'), (2, 'album', 'early', '2026-01-01'), (1, 'album', 'later', '2026-01-04'),
                         (3, 'site', 'only', '2026-01-02')) AS p (n, repo, branch, at)") };
    let row = "SELECT to_jsonb(w) FROM goals.todos w";
    let before: Value = q1! { c, row };
    store.migrate("lina");
    let after: Value = q1! { c, row };
    for (field, value) in before.as_object().unwrap() {
        eq! { &after[field], value, "{field}" };
    }
    let numbers: Vec<(String, i32, i32)> = rows! { c, "SELECT i.repo, i.number, t.n FROM goals.forge_issues i JOIN goals.tasks t USING (task_id) ORDER BY 1, 2" => |r| (r.get(0), r.get(1), r.get(2)) };
    eq! { numbers, [("album".to_owned(), 1, 2), ("album".to_owned(), 2, 1), ("site".to_owned(), 1, 3)] };
}

#[tokio::test]
async fn the_events_migration_renames_the_source_work_to_goals_and_leaves_other_sources_and_the_order_alone()
 {
    let rows = "INSERT INTO public.events (source, kind, id) VALUES ('work', 'goal', 'g1'), ('talk', 'message', 'ada'), ('work', 'notice', 'n1'), ('settings', 'revised', '3')";
    let (_store, c) = migrated_from_below("0212", rows, false).await;
    let events: Vec<(String, String, String)> = rows! { c, "SELECT source, kind, id FROM public.events ORDER BY seq" => |r| (r.get(0), r.get(1), r.get(2)) };
    let want = [
        ("goals", "goal", "g1"),
        ("talk", "message", "ada"),
        ("goals", "notice", "n1"),
        ("settings", "revised", "3"),
    ]
    .map(|(source, kind, id)| (source.to_owned(), kind.to_owned(), id.to_owned()));
    eq! { events, want };
}

/// Two goals of an agent. The first holds a plain subagent task each in the states a run can be left in, a task of a
/// machine's tool with a run waiting, and a finished plain task. The second holds only plain subagent tasks.
const PLAIN_RUNS: &str = "INSERT INTO world.agents (agent_id, model) VALUES ('alpha', 'test-model');
    INSERT INTO talk.conversations (conversation_id, agent_id, kind, system_prompt) VALUES
        ('00000000-0000-0000-0000-0000000000c1', 'alpha', 'goal', 'You drive one goal.'),
        ('00000000-0000-0000-0000-0000000000c2', 'alpha', 'goal', 'You drive one goal.');
    INSERT INTO goals.goals (goal_id, agent, conversation_id, title, direction) VALUES
        ('00000000-0000-0000-0000-0000000000a1', 'alpha', '00000000-0000-0000-0000-0000000000c1', 'Mixed', 'd'),
        ('00000000-0000-0000-0000-0000000000a2', 'alpha', '00000000-0000-0000-0000-0000000000c2', 'Plain only', 'd');
    INSERT INTO goals.tasks (task_id, goal_id, n, title, done_when, kind, brief, tool, state, state_why) VALUES
        ('00000000-0000-0000-0000-000000000b01', '00000000-0000-0000-0000-0000000000a1', 1, 'Queued look-up', 'w', 'other', 'b', 'subagent', 'planned', ''),
        ('00000000-0000-0000-0000-000000000b02', '00000000-0000-0000-0000-0000000000a1', 2, 'Running look-up', 'w', 'other', 'b', 'subagent', 'planned', ''),
        ('00000000-0000-0000-0000-000000000b03', '00000000-0000-0000-0000-0000000000a1', 3, 'Unstarted look-up', 'w', 'other', 'b', 'subagent', 'planned', ''),
        ('00000000-0000-0000-0000-000000000b04', '00000000-0000-0000-0000-0000000000a1', 4, 'Chairs', 'w', 'other', 'b', 'claude', 'planned', ''),
        ('00000000-0000-0000-0000-000000000b05', '00000000-0000-0000-0000-0000000000a1', 5, 'Finished look-up', 'w', 'other', 'b', 'subagent', 'done', ''),
        ('00000000-0000-0000-0000-000000000b06', '00000000-0000-0000-0000-0000000000a2', 1, 'Only look-up', 'w', 'other', 'b', 'subagent', 'planned', '');
    INSERT INTO goals.runs (run_id, task_id, attempt, brief, started_by, tool, state, claim, lease_until, verified_by) VALUES
        ('00000000-0000-0000-0000-000000000d01', '00000000-0000-0000-0000-000000000b01', 1, 'b', 'plan', NULL, 'queued', NULL, NULL, NULL),
        ('00000000-0000-0000-0000-000000000d02', '00000000-0000-0000-0000-000000000b02', 1, 'b', 'plan', 'subagent', 'running', gen_random_uuid(), now() + interval '1 minute', NULL),
        ('00000000-0000-0000-0000-000000000d04', '00000000-0000-0000-0000-000000000b04', 1, 'b', 'plan', 'claude', 'queued', NULL, NULL, NULL),
        ('00000000-0000-0000-0000-000000000d05', '00000000-0000-0000-0000-000000000b05', 1, 'b', 'plan', 'subagent', 'proven', NULL, NULL, 'core'),
        ('00000000-0000-0000-0000-000000000d06', '00000000-0000-0000-0000-000000000b06', 1, 'b', 'plan', 'subagent', 'queued', NULL, NULL, NULL);
    INSERT INTO public.events (source, kind, id) VALUES ('goals', 'run', 'before');";

#[tokio::test]
async fn the_migration_ends_the_plain_subagent_runs_and_tasks_and_leaves_the_goal_the_move() {
    let (_store, c) = migrated_from_below("0217", PLAIN_RUNS, false).await;
    let runs: Vec<(String, String, String, Option<String>, bool)> = rows! { c, "SELECT task.title, r.state, r.cause, r.verified_by, r.claim IS NULL AND r.lease_until IS NULL
    FROM goals.runs r JOIN goals.tasks task USING (task_id) ORDER BY task.title" => |r| (r.get(0), r.get(1), r.get(2), r.get(3), r.get(4)) };
    let lost = |title: &str| {
        (
            title.to_owned(),
            "rejected".to_owned(),
            "lost".to_owned(),
            Some("core".to_owned()),
            true,
        )
    };
    let kept = |title: &str, state: &str, by: Option<&str>| {
        (
            title.to_owned(),
            state.to_owned(),
            String::new(),
            by.map(str::to_owned),
            true,
        )
    };
    eq! { runs, [kept("Chairs", "queued", None), kept("Finished look-up", "proven", Some("core")), lost("Only look-up"), lost("Queued look-up"), lost("Running look-up")] };

    let tasks: Vec<(String, String, bool)> = rows! { c, "SELECT title, state, state_why <> '' FROM goals.tasks ORDER BY title" => |r| (r.get(0), r.get(1), r.get(2)) };
    let task = |title: &str, state: &str, why: bool| (title.to_owned(), state.to_owned(), why);
    eq! { tasks, [task("Chairs", "planned", false), task("Finished look-up", "done", false), task("Only look-up", "dropped", true),
    task("Queued look-up", "dropped", true), task("Running look-up", "dropped", true), task("Unstarted look-up", "dropped", true)] };

    let live: i64 = q1!(
        c,
        "SELECT count(*) FROM goals.runs WHERE state IN ('queued', 'running') AND tool = 'subagent'"
    );
    eq! { live, 0 };

    let readings: Vec<(String, String, Vec<String>)> = rows! { c, "SELECT g.title, s.reading, s.detail FROM goals.goal_stand s JOIN goals.goals g USING (goal_id) ORDER BY g.title"
    => |r| (r.get(0), r.get(1), r.get(2)) };
    let stand = |title: &str, reading: &str, detail: &[&str]| {
        (
            title.to_owned(),
            reading.to_owned(),
            detail.iter().map(|d| (*d).to_owned()).collect(),
        )
    };
    eq! { readings, [stand("Mixed", "waiting", &["queued: Chairs"]), stand("Plain only", "running", &["decide what is next"])] };

    let events: Vec<(String, String)> = rows! { c, "SELECT kind, id FROM public.events WHERE id <> 'before' ORDER BY kind, id" => |r| (r.get(0), r.get(1)) };
    let said = |kind: &str, n: u8| {
        (
            kind.to_owned(),
            format!(
                "00000000-0000-0000-0000-000000000{}{n:02}",
                if kind == "run" { "d" } else { "b" }
            ),
        )
    };
    eq! { events, [said("run", 1), said("run", 2), said("run", 6), said("task", 1), said("task", 2), said("task", 3), said("task", 6)] };
}

#[tokio::test]
async fn the_withdrawn_migration_leaves_the_decision_rows_a_store_holds_as_they_are_and_holds_them_from_then_on()
 {
    let (store, c) = store_below("0281").await;
    batch! { c, "INSERT INTO permissions.decisions (agent_id, kind, what, choice, evidence, undo) VALUES
        ('alpha', 'kept', 'rm notes.txt', 'ran it after keeping a snapshot of what it may change', '{\"rules\": [\"rm\"], \"kept\": [\"/work\"]}', '{\"roots\": []}'),
        ('alpha', 'kept', 'rm old.txt', 'ran it after keeping a snapshot of what it may change', '{\"rules\": [\"rm\"], \"kept\": [\"/work\"]}', '{\"roots\": [], \"after\": [null]}'),
        ('alpha', 'undone', 'undo of decision 2: rm old.txt', 'put the kept copy back', '{\"decision\": 2}', NULL),
        ('alpha', 'removed', 'the kept snapshot of decision 9', 'removed it after 30 days', '{\"decision\": 9, \"bytes\": 4096}', NULL),
        ('alpha', 'refused', 'write engine/config.yml', 'it would change the engine''s state', DEFAULT, NULL);
        UPDATE permissions.decisions SET spent_by = 3 WHERE decision_id = 2" };
    let held = "SELECT string_agg(to_jsonb(d)::text, E'\n' ORDER BY decision_id) FROM permissions.decisions AS d";
    let before: String = q1! { c, held };
    store.migrate("lina");
    let (after, standing): (String, i64) = (
        q1! { c, held },
        cnt! { c, "permissions.standing_decisions" },
    );
    eq! { (after, standing), (before.clone(), 5) };
    for refused in [
        "DELETE FROM permissions.decisions WHERE decision_id = 5",
        "UPDATE permissions.decisions SET what = 'rm other.txt' WHERE decision_id = 1",
    ] {
        let error = c.batch_execute(refused).await.unwrap_err();
        eq! { error.code(), Some(&tokio_postgres::error::SqlState::CHECK_VIOLATION), "{refused}" };
    }
    let settled = ex! { c, "UPDATE permissions.decisions SET undo = jsonb_set(undo, '{after}', '[null]') WHERE decision_id = 1 AND NOT undo ? 'after'" };
    let unchanged: String = q1! { c, "SELECT string_agg(to_jsonb(d)::text, E'\n' ORDER BY decision_id) FROM permissions.decisions AS d WHERE decision_id > 1" };
    eq! { (settled, unchanged.as_str()), (1, before.split_once('\n').unwrap().1) };
}

#[tokio::test]
async fn reopening_a_legacy_approval_withdraws_only_its_unused_grant() {
    let conv = Uuid::new_v4();
    let card = goals::TodoId(Uuid::new_v4());
    let rows = format!(
        "ALTER TABLE memory.schema_migrations SET SCHEMA public;
        INSERT INTO world.agents (agent_id, model) VALUES ('alpha', 'test-model');
        INSERT INTO talk.conversations (conversation_id, agent_id, kind, system_prompt)
            VALUES ('{conv}', 'alpha', 'goal', 'Drive a goal.');
        INSERT INTO goals.todos (todo_id, keeper, what, why, opened_by, once_key, options, state, answer, ended_by, shown_at)
            VALUES ('{}','alpha','original','Confirm','agent','question:{conv}:approval:ab',
                    '{{approve,reject}}','done','approve','person',now());
        INSERT INTO permissions.call_grants (agent_id, conversation_id, content_version, summary)
            VALUES ('alpha','{conv}','ab','original'), ('alpha','{conv}','cd','original')",
        card.0
    );
    let (old, c) = migrated_from_below(&number_of("_approval_answers.sql"), &rows, false).await;
    let app = Store::connect(&old.app_dsn("lina"), 1).await.unwrap();
    let opened = sh!(&app, |tx| goals::todo_reopen(tx, card).await);
    assert_eq!(opened, goals::Reopened::Open);
    for (version, allowed) in [("ab", false), ("cd", true)] {
        let spent = sc!(&app, "alpha", |tx| lina_core::talk::take_approval(
            tx, conv, version, "original", None
        )
        .await);
        assert_eq!(spent, allowed, "version {version} while the card is open");
    }
    let retained: bool = q1! { c, "SELECT answer_id IS NULL AND used_at IS NULL AND revoked_at IS NOT NULL
    FROM permissions.call_grants WHERE content_version='ab'" };
    assert!(retained);
}

#[tokio::test]
async fn approval_answers_preserve_existing_grants_and_decision_access() {
    let (store, c) = store_below(&number_of("_approval_answers.sql")).await;
    batch! { c, "ALTER TABLE memory.schema_migrations SET SCHEMA public;
        INSERT INTO world.agents (agent_id, model) VALUES ('alpha', 'test-model');
        INSERT INTO talk.conversations (conversation_id, agent_id, kind, system_prompt)
            VALUES (gen_random_uuid(), 'alpha', 'goal', 'Drive a goal.');
        INSERT INTO permissions.call_grants (agent_id, conversation_id, content_version, summary)
            SELECT agent_id, conversation_id, 'old', 'original' FROM talk.conversations WHERE agent_id='alpha';
        INSERT INTO permissions.decisions (agent_id, kind, what, choice) VALUES ('alpha','refused','fixture','refused')" };
    let snapshot = "SELECT jsonb_build_array(
        (SELECT to_jsonb(g)-'answer_id'-'revoked_at' FROM permissions.call_grants g WHERE content_version='old'),
        (SELECT to_jsonb(d) FROM permissions.standing_decisions d WHERE what='fixture'),
        (SELECT jsonb_agg(jsonb_build_array(relname,relacl,relrowsecurity,reloptions) ORDER BY relname)
         FROM pg_class WHERE relnamespace='permissions'::regnamespace
           AND relname IN ('decisions','standing_decisions','call_grants')))";
    let before: Value = q1! { c, snapshot };
    for _ in 0..2 {
        store.migrate("lina");
        let after: Value = q1! { c, snapshot };
        assert_eq!(after, before);
        let unbound: bool = q1! { c, "SELECT answer_id IS NULL AND revoked_at IS NULL FROM permissions.call_grants WHERE content_version='old'" };
        assert!(unbound);
    }
}

#[tokio::test]
async fn allowed_decisions_migration_preserves_rows_and_excludes_allowed_from_standing() {
    let (store, c) = store_below(&number_of("_approval_allowed_decisions.sql")).await;
    batch! { c, "INSERT INTO permissions.decisions (agent_id, kind, what, choice) VALUES ('alpha','refused','fixture','refused')" };
    let before: i64 = q1! { c, "SELECT count(*) FROM permissions.standing_decisions WHERE kind='refused' AND what='fixture'" };
    assert_eq!(before, 1);
    for _ in 0..2 {
        store.migrate("lina");
    }
    batch! { c, "INSERT INTO permissions.decisions (agent_id, kind, what, choice, evidence) VALUES ('alpha','allowed','echo ok','allowed','{\"rule\":\"policy.bash.allowed\"}')" };
    let (all_allowed, standing_allowed, standing_refused): (i64, i64, i64) = (
        q1! { c, "SELECT count(*) FROM permissions.decisions WHERE kind='allowed'" },
        q1! { c, "SELECT count(*) FROM permissions.standing_decisions WHERE kind='allowed'" },
        q1! { c, "SELECT count(*) FROM permissions.standing_decisions WHERE kind='refused' AND what='fixture'" },
    );
    assert_eq!((all_allowed, standing_allowed, standing_refused), (1, 0, 1));
}

#[tokio::test]
async fn the_call_verdicts_migration_keeps_every_row_and_no_blocked_or_guarded_row_is_a_standing_ground()
 {
    let (store, c) = store_below(&number_of("_call_verdicts.sql")).await;
    batch! { c, "INSERT INTO permissions.decisions (agent_id, kind, what, choice, evidence) VALUES
        ('alpha', 'refused', 'rm engine.db', 'it would change the engine''s state', '{}'),
        ('alpha', 'allowed', 'echo ok', 'allowed', '{\"rule\": \"policy.bash.read_only\", \"call\": \"c1\"}')" };
    let held = "SELECT string_agg(to_jsonb(d)::text, E'\n' ORDER BY decision_id) FROM permissions.decisions AS d";
    let before: String = q1! { c, held };
    for _ in 0..2 {
        store.migrate("lina");
        let after: String = q1! { c, held };
        assert_eq!(after, before);
    }
    let add = "INSERT INTO permissions.decisions (agent_id, kind, what, choice) VALUES ('alpha', $1, 'echo ok', 'fixture')";
    for kind in ["blocked", "guarded"] {
        eq! { c.execute(add, &[&kind]).await.unwrap(), 1 };
    }
    ok! { c.execute(add, &[&"guess"]).await.is_err(), "a kind the constraint does not name was written" };
    let standing: String =
        q1! { c, "SELECT string_agg(kind, ',') FROM permissions.standing_decisions" };
    eq! { standing, "refused" };
}

#[tokio::test]
async fn a_store_migrated_from_empty_has_the_domain_schemas_and_none_of_the_dropped_objects() {
    let store = support::unmigrated();
    let c = connect_pg(&store.owner_dsn("lina")).await;
    let honcho: i64 = q1! { c, "SELECT count(*) FROM pg_roles WHERE rolname = 'honcho'" };
    eq! { honcho, 0, "the first start makes no role honcho" };
    store.migrate("lina");
    eq! { left(&c).await, Vec::<String>::new() };
    let schemas: Vec<String> = rows! { c, "SELECT DISTINCT n.nspname::text FROM pg_class AS c JOIN pg_namespace AS n ON n.oid = c.relnamespace
    WHERE c.relkind = 'r' AND n.nspname NOT IN ('pg_catalog', 'information_schema') AND n.nspname NOT LIKE 'pg\\_%' ORDER BY 1" };
    eq! { schemas, ["capture", "channels", "goals", "learning", "memory", "permissions", "public", "talk", "world"] };
}

#[tokio::test]
async fn a_dump_restored_into_a_fresh_cluster_gives_lina_app_rights_on_every_schema() {
    let source = support::unmigrated();
    source.migrate("lina");
    let src = connect_pg(&source.owner_dsn("lina")).await;
    batch! { src, "INSERT INTO world.agents (agent_id, model) VALUES ('ada', 'test-model'), ('ben', 'test-model');
        INSERT INTO talk.conversations (conversation_id, agent_id, kind, system_prompt) VALUES
            ('00000000-0000-4000-8000-0000000000a1', 'ada', 'app', 'You are ada.');
        INSERT INTO talk.messages (uid, source, agent_id, conversation_id, role, speaker, scope, content, content_sha256, ts) VALUES
            ('ada:m1', 'agent', 'ada', '00000000-0000-4000-8000-0000000000a1', 'user', 'owner', 'agent', 'Meet at noon.', 'x', now());
        INSERT INTO memory.pages (slug, agent_id, type, title, compiled_truth) VALUES
            ('peach', 'ada', 'concept', 'Peach', 'A fruit.'),
            ('plum', 'ben', 'concept', 'Plum', 'Another fruit.'),
            ('shared-note', '*', 'concept', 'Shared', 'Visible to every agent.');
        INSERT INTO goals.goals (goal_id, agent, conversation_id, title, direction) VALUES
            ('00000000-0000-4000-8000-0000000000b1', 'ada', '00000000-0000-4000-8000-0000000000a1', 'Chairs', 'Find chairs');
        INSERT INTO public.settings (rev, by, base, settings) VALUES (1, '{\"agent\": \"ada\"}', 0, '{\"theme\": \"dark\"}')" };
    drop(src);
    let dump = source.dump("lina");

    // Brand-new cluster initialized only by 10-lina-store.sh: never migrated, so only lina and lina_app exist.
    let target = support::unmigrated();
    let fresh = connect_pg(&target.owner_dsn("lina")).await;
    let fresh_roles: Vec<String> = rows! { fresh, "SELECT rolname::text FROM pg_roles WHERE rolname NOT LIKE 'pg\\_%' ORDER BY 1" };
    eq! { fresh_roles, ["lina", "lina_app"] };
    drop(fresh);

    target.restore("lina", &dump);

    let owner = connect_pg(&target.owner_dsn("lina")).await;
    let schema_rights: Vec<(String, bool)> = rows! { owner, "SELECT nspname::text, has_schema_privilege('lina_app', nspname, 'USAGE')
        FROM pg_namespace
        WHERE nspname NOT IN ('pg_catalog', 'information_schema') AND nspname NOT LIKE 'pg\\_%'
        ORDER BY 1" => |r| (r.get(0), r.get(1)) };
    eq! {
        schema_rights,
        [
            ("capture".to_owned(), true),
            ("channels".to_owned(), true),
            ("goals".to_owned(), true),
            ("learning".to_owned(), true),
            ("memory".to_owned(), true),
            ("permissions".to_owned(), true),
            ("public".to_owned(), true),
            ("talk".to_owned(), true),
            ("world".to_owned(), true),
        ]
    };
    drop(owner);

    let app = Store::connect(&target.app_dsn("lina"), 2).await.unwrap();
    let ada_pages: Vec<String> =
        srows! { &app, "ada", "SELECT slug FROM memory.pages ORDER BY slug" };
    eq! { ada_pages, ["peach", "shared-note"] };
    let ada_messages: Vec<String> =
        srows! { &app, "ada", "SELECT uid FROM talk.messages ORDER BY uid" };
    eq! { ada_messages, ["ada:m1"] };
    let ben_messages: Vec<String> =
        srows! { &app, "ben", "SELECT uid FROM talk.messages ORDER BY uid" };
    eq! { ben_messages, Vec::<String>::new() };
    let ada_agents: Vec<String> =
        srows! { &app, "ada", "SELECT agent_id FROM world.agents ORDER BY agent_id" };
    eq! { ada_agents, ["ada"] };
    let (shared_agents, goals, settings, decisions, reviews): (i64, i64, i64, i64, i64) = sh! { &app, |tx| {
        let shared_agents: i64 = tx.query_one("SELECT count(*) FROM world.agents", &[]).await?.get(0);
        let goals: i64 = tx.query_one("SELECT count(*) FROM goals.goals", &[]).await?.get(0);
        let settings: i64 = tx.query_one("SELECT count(*) FROM public.settings", &[]).await?.get(0);
        let decisions: i64 = tx.query_one("SELECT count(*) FROM permissions.decisions", &[]).await?.get(0);
        let reviews: i64 = tx.query_one("SELECT count(*) FROM learning.reviews", &[]).await?.get(0);
        Ok((shared_agents, goals, settings, decisions, reviews))
    }};
    eq! { (shared_agents, goals, settings, decisions, reviews), (0, 1, 1, 0, 0) };
}

/// ARCHITECTURE.md (core domain rules): event streams, the model usage ledger, install settings, push notifications,
/// the scheduler and the node registry are the shared core platform, not a domain.
const PLATFORM_TABLES: [&str; 12] = [
    "events",
    "fires",
    "machine_roster",
    "model_calls",
    "node_asks",
    "node_probes",
    "nodes",
    "push_subscriptions",
    "pushes",
    "routines",
    "settings",
    "storage_results",
];

#[tokio::test]
async fn a_store_migrated_from_empty_keeps_the_shared_platform_tables_in_public() {
    let store = support::unmigrated();
    let c = connect_pg(&store.owner_dsn("lina")).await;
    store.migrate("lina");
    let names: Vec<String> = PLATFORM_TABLES.iter().map(|t| (*t).to_owned()).collect();
    let placed: Vec<String> = rows! { c, "SELECT n.nspname || '.' || c.relname FROM pg_class AS c
    JOIN pg_namespace AS n ON n.oid = c.relnamespace WHERE c.relkind = 'r' AND c.relname = ANY ($1) ORDER BY c.relname", names };
    let expected: Vec<String> = PLATFORM_TABLES
        .iter()
        .map(|t| format!("public.{t}"))
        .collect();
    eq! { placed, expected };
}

fn restore_dump(store: &support::Unmigrated) {
    store.sh(r#"dump=$(mktemp) && pg_dump --format=custom --file "$dump" lina && dropdb --force lina && pg_restore --create --exit-on-error --dbname postgres "$dump" && rm "$dump""#);
}

/// Each row cut to the columns of `like`'s rows: a later migration may add a column, but never change a kept one.
fn kept_columns(like: &[Value], rows: Vec<Value>) -> Vec<Value> {
    let keys: Vec<&String> = like
        .first()
        .and_then(Value::as_object)
        .map(|row| row.keys().collect())
        .unwrap_or_default();
    rows.into_iter()
        .map(|mut row| {
            if let Some(row) = row.as_object_mut() {
                row.retain(|key, _| keys.contains(&key));
            }
            row
        })
        .collect()
}

#[tokio::test]
async fn active_node_names_survive_migration_replay_and_dump_restore() {
    let suffix = "_nodes_active_name.sql";
    let (store, c) = store_below(&number_of(suffix)).await;
    batch! { c, "INSERT INTO world.agents (agent_id, model) VALUES ('alpha', 'test-model');
        INSERT INTO public.nodes (node_id, name, keeper, removed_at) VALUES
            (gen_random_uuid(), 'box', 'alpha', NULL),
            (gen_random_uuid(), 'box~removed-202612140004', 'alpha', now()),
            (gen_random_uuid(), 'desk', 'alpha', now()),
            (gen_random_uuid(), '~removed-empty', 'alpha', now()),
            (gen_random_uuid(), 'live~removed-label', 'alpha', NULL)" };
    let nodes = "SELECT to_jsonb(n) FROM public.nodes n ORDER BY node_id";
    let mut expected: Vec<Value> = rows! { c, nodes };
    eq! { expected.len(), 5 };
    for row in &mut expected {
        if row["name"] == "box~removed-202612140004" {
            row["name"] = Value::from("box");
        }
    }
    let (_, sql) = migrations()
        .into_iter()
        .find(|(file, _)| file.ends_with(suffix))
        .unwrap();
    batch! { c, &sql };
    store.migrate("lina");
    let migrated: Vec<Value> = rows! { c, nodes };
    eq! { kept_columns(&expected, migrated), expected };
    let insert =
        "INSERT INTO public.nodes (node_id, name, keeper) VALUES (gen_random_uuid(), $1, 'alpha')";
    eq! { ex!(c, insert, "desk"), 1 };
    let before: Vec<Value> = rows! { c, nodes };
    drop(c);
    restore_dump(&store);
    store.migrate("lina");
    let restored = connect_pg(&store.owner_dsn("lina")).await;
    let after: Vec<Value> = rows! { restored, nodes };
    eq! { after, before };
    for name in ["box", "desk"] {
        let err = restored.execute(insert, &[&name]).await.unwrap_err();
        eq! { err.code(), Some(&tokio_postgres::error::SqlState::UNIQUE_VIOLATION) };
        eq! { err.as_db_error().unwrap().constraint(), Some("nodes_name_key") };
    }
}

#[tokio::test]
async fn an_upgrade_gives_every_active_node_a_roster_entry_from_what_it_reported() {
    let (store, c) = store_below(&number_of("_machine_roster.sql")).await;
    batch! { c, "INSERT INTO world.agents (agent_id, model) VALUES ('alpha', 'test-model');
        INSERT INTO public.nodes (node_id, name, keeper, token_sha256, facts, removed_at) VALUES
            (gen_random_uuid(), 'linux', 'alpha', 'a', '{\"os\": \"linux\", \"gpus\": []}', NULL),
            (gen_random_uuid(), 'gpu', 'alpha', 'b', '{\"os\": \"linux\", \"gpus\": [{\"index\": 0, \"memory\": 24564}]}', NULL),
            (gen_random_uuid(), 'mac', 'alpha', 'c', '{\"os\": \"macos\", \"gpus\": [{\"index\": 0, \"memory\": 65536}]}', NULL),
            (gen_random_uuid(), 'waiting', 'alpha', NULL, '{}', NULL),
            (gen_random_uuid(), 'gone', 'alpha', NULL, '{\"os\": \"linux\"}', now())" };
    let nodes = "SELECT to_jsonb(n) FROM public.nodes n ORDER BY name";
    let before: Vec<Value> = rows! { c, nodes };
    store.migrate("lina");
    eq! { kept_columns(&before, rows! { c, nodes }), before };

    let app = Store::connect(&store.app_dsn("lina"), 1).await.unwrap();
    let derived = sh! { &app, |tx| lina_core::nodes::roster::current(tx).await };
    eq! { (derived.rev, derived.reason.as_str()), (1, "Derived on upgrade from what each node had reported") };
    eq! { serde_json::to_value(&derived.machines).unwrap(), serde_json::json!([
        {"name": "gpu", "roles": ["gpu_server", "linux_build_server"], "lifecycle": "joined"},
        {"name": "linux", "roles": ["linux_build_server"], "lifecycle": "joined"},
        {"name": "mac", "roles": ["mac_build_machine"], "lifecycle": "joined"},
        {"name": "waiting", "roles": ["linux_build_server"], "roles_assumed": true, "lifecycle": "preparing"},
    ]) };
}

#[tokio::test]
async fn a_restored_alpha_1_dump_keeps_every_row_in_its_tables_new_place_and_loses_the_dropped_objects()
 {
    let store = support::unmigrated();
    let c = connect_pg(&store.owner_dsn("lina")).await;
    batch! { c, ALPHA_1_FIRST_START };
    migrate_as_alpha_1(&c).await;
    batch! { c, ROWS };
    drop(c);
    restore_dump(&store);

    let c = connect_pg(&store.owner_dsn("lina")).await;
    let before = counts(&c).await;
    eq! { (before["work.setting"], before["brain.atoms"], before["ctx.metadata"], before["work.goal"]), (2, 1, 2, 1), "the restored store holds the rows of the tables that go" };
    eq! { (before["brain.roots"], before["memory.word_list"], before["memory.word_pairs"]), (1, 1, 1), "and of the tables that only tests read" };
    let ledger = "SELECT version FROM memory.schema_migrations ORDER BY version";
    let ran: Vec<String> = rows! { c, ledger };
    store.migrate("lina");
    let after = counts(&c).await;

    // The ledger is the one table a migration run writes: it moved with its rows and gained the later migrations.
    let ledger: Vec<String> = rows! { c, &ledger.replace("memory.", "public.") };
    eq! { ledger[..ran.len()], ran[..] };
    ok! { ledger.len() > ran.len() && ledger.last().map(String::as_str) > Some(ALPHA_1) };
    let rest = |counts: BTreeMap<String, i64>| -> BTreeMap<String, i64> {
        counts
            .into_iter()
            .filter(|(table, _)| !table.ends_with(".schema_migrations"))
            .collect()
    };
    let stays: BTreeMap<String, i64> = rest(before)
        .into_iter()
        .filter(|(table, _)| !table.starts_with("ctx.") && !DROPPED.contains(&table.as_str()))
        .map(|(table, rows)| (moved(&table), rows))
        .collect();
    // A table made by a migration after alpha.1 has nothing to carry: it starts empty, except
    // world.engine_state (0345 control row), memory.bond_kinds (0358 closed-list reference rows),
    // public.machine_roster (0403, one revision with the entry of the node this store holds) and
    // public.installation (0428 the id of this store).
    let (after, made): (BTreeMap<String, i64>, BTreeMap<String, i64>) = rest(after)
        .into_iter()
        .partition(|(table, _)| stays.contains_key(table));
    ok! {
        made.get("world.engine_state") == Some(&1)
            && made.get("memory.bond_kinds") == Some(&19)
            && made.get("public.machine_roster") == Some(&1)
            && made.get("public.installation") == Some(&1)
            && made.iter().all(|(table, &rows)| {
                matches!(
                    table.as_str(),
                    "world.engine_state" | "memory.bond_kinds" | "public.machine_roster" | "public.installation"
                ) || rows == 0
            }),
        "{made:?}"
    };
    eq! { after, stays };
    eq! { (after["talk.messages"], after["memory.pages"], after["public.settings"], after["talk.conversations"], after["public.nodes"]), (2, 2, 2, 2, 1) };
    eq! { (after["goals.reports"], after["memory.chunks"], after["memory.people"], after["channels.accounts"], after["world.agents"]), (1, 1, 2, 1, 2) };
    // The settings keep their revisions, and each names the machines as nodes: in the settings and in its changes.
    let settings: Vec<String> = rows! { c, "SELECT jsonb_build_array(settings, changes)::text FROM public.settings ORDER BY rev" };
    eq! { settings, [
        r#"[{"theme": "dark"}, []]"#,
        r#"[{"theme": "dark", "devices": {"nodes": {"box": {"cap": 2}}}}, [{"to": 2, "from": 1, "path": "devices.nodes.box.cap"}, {"to": {"nodes": {"box": {"cap": 1}}}, "from": null, "path": "devices"}, {"to": "dark", "from": null, "path": "theme"}]]"#,
    ] };
    eq! { left(&c).await, Vec::<String>::new() };
}

/// A node, its ask, a routine and its fire, as a store held them before migration 0220 moved them out of goals.
const PLATFORM_ROWS: &str = "
    INSERT INTO world.agents (agent_id, model) VALUES ('ada', 'test-model');
    INSERT INTO talk.conversations (conversation_id, agent_id, kind, system_prompt)
        VALUES ('00000000-0000-4000-8000-000000000001', 'ada', 'app', '');
    INSERT INTO goals.nodes (node_id, name, keeper) VALUES ('00000000-0000-4000-8000-000000000002', 'box', 'ada');
    INSERT INTO goals.node_asks (ask_id, node_id, action, target)
        VALUES ('00000000-0000-4000-8000-000000000003', '00000000-0000-4000-8000-000000000002', 'restart', 'codex');
    INSERT INTO goals.routines (routine_id, keeper, conversation_id, name, cron, zone, prompt, next_due)
        VALUES ('00000000-0000-4000-8000-000000000004', 'ada', '00000000-0000-4000-8000-000000000001', 'tea', '0 9 * * *',
            'UTC', 'Tea?', '2026-12-01T09:00:00Z');
    INSERT INTO goals.fires (routine_id, slot, turn_id)
        SELECT routine_id, next_due, '00000000-0000-4000-8000-000000000005' FROM goals.routines WHERE name = 'tea';";

const MOVED: [&str; 4] = ["fires", "node_asks", "nodes", "routines"];
/// The constraints and indexes later migrations add to moved tables (lina#672, lina#148, lina#2215), left out of the comparison like later columns.
const ADDED_AFTER_MOVE: [&str; 23] = [
    "fire_outcome",
    "fire_quiet",
    "fires_gap",
    "fires_reading",
    "fires_reading_value_check",
    "fires_turn",
    "routines_end_evidence_check",
    "routines_end_reason_check",
    "routines_end_report_uid_check",
    "routines_external_wait_reason_check",
    "routines_follow_up_decision_check",
    "routines_follow_up_due",
    "routines_follow_up_target_kind_check",
    "routines_kind_check",
    "routines_kind_shape",
    "routines_monitor_crossed_value_check",
    "routines_monitor_deadline",
    "routines_monitor_direction_check",
    "routines_monitor_threshold_check",
    "routines_occurrence_key_check",
    "routines_occurrence_key_idx",
    "routines_promised_report_due",
    "routines_stop_condition_check",
];

/// Each scheduler and node table in `schema`: its rows, the digest of its rows over `columns` (one comma-separated list
/// per table, as the tables had them before the move; a later migration may add one), its table constraints (excluding
/// PostgreSQL 18 `contype = 'n'` NOT NULL rows so post-move NOT NULL columns do not fail the comparison), the NOT NULL
/// state of the pre-move `columns`, indexes and grants. Objects in [`ADDED_AFTER_MOVE`] are left out.
async fn platform_tables(c: &Client, schema: &str, columns: &[String]) -> Vec<String> {
    let mut tables = Vec::new();
    for (table, columns) in MOVED.into_iter().zip(columns) {
        let col_names: Vec<String> = columns
            .split(',')
            .map(|col| col.trim().to_owned())
            .collect();
        let shape: String = q1! { c, "SELECT concat_ws(' | ', c.relname,
                (SELECT string_agg(conname || ' ' || contype::text, ', ' ORDER BY conname)
                    FROM pg_constraint WHERE conrelid = c.oid
                    AND contype <> 'n' AND NOT (conname = ANY ($4::text[]))
                    AND NOT ($1::text = 'goals' AND c.relname = 'nodes' AND conname = 'nodes_name_key' AND contype = 'u')),
                (SELECT string_agg(attname::text || ':' || attnotnull::text, ', ' ORDER BY attname)
                    FROM pg_attribute WHERE attrelid = c.oid AND attnum > 0 AND NOT attisdropped
                    AND attname::text = ANY ($3::text[])),
                (SELECT string_agg(i.relname, ', ' ORDER BY i.relname) FROM pg_index AS x JOIN pg_class AS i ON i.oid = x.indexrelid
                    WHERE x.indrelid = c.oid AND NOT (i.relname = ANY ($4::text[]))),
                c.relacl::text, 'row security ' || c.relrowsecurity)
            FROM pg_class AS c WHERE c.relnamespace = $1::text::regnamespace AND c.relname = $2", schema, table, col_names, ADDED_AFTER_MOVE.map(str::to_owned).to_vec() };
        let rows: String = q1! { c, &format!("SELECT count(*) || ' rows ' || coalesce(md5(string_agg(t::text, '|' ORDER BY t::text)), '')
        FROM (SELECT {columns} FROM {schema}.{table}) AS t") };
        tables.push(format!("{shape} | {rows}"));
    }
    tables
}

#[tokio::test]
async fn the_platform_migration_moves_the_scheduler_and_node_tables_to_public_with_every_row_key_and_grant()
 {
    let store = support::unmigrated();
    let c = connect_pg(&store.owner_dsn("lina")).await;
    batch! { c, ALPHA_1_FIRST_START };
    migrate_below(&c, "0220").await;
    // Where `lina-core migrate` keeps its ledger since 0206, so the binary below runs only what follows 0219.
    batch! { c, &format!("ALTER TABLE memory.schema_migrations SET SCHEMA public; {PLATFORM_ROWS}") };
    let old_key: String = q1! { c, "SELECT pg_get_constraintdef(oid) FROM pg_constraint
    WHERE conrelid = 'goals.nodes'::regclass AND conname = 'nodes_name_key' AND contype = 'u'" };
    eq! { old_key, "UNIQUE (name)" };
    let columns: Vec<String> = rows! { c, "SELECT string_agg(column_name::text, ', ' ORDER BY ordinal_position)
    FROM information_schema.columns WHERE table_schema = 'goals' AND table_name = ANY ($1) GROUP BY table_name
    ORDER BY table_name", MOVED.map(str::to_owned).to_vec() };
    eq! { columns.len(), MOVED.len() };
    let before = platform_tables(&c, "goals", &columns).await;
    let reports = Path::new(env!("CARGO_TARGET_TMPDIR")).join("platform_migration");
    fs::create_dir_all(&reports).unwrap();
    let (taken, compared) = (reports.join("before.json"), reports.join("after.json"));
    for report in [&taken, &compared] {
        let _ = fs::remove_file(report);
    }
    let dsn = store.owner_dsn("lina");
    cli_ok(&lina_cli(
        &[("LINA_STORE_OWNER_DSN", &dsn)],
        &["data", "report", taken.to_str().unwrap()],
    ));

    store.migrate("lina");

    let predicate: String = q1! { c, "SELECT pg_get_expr(indpred, indrelid) FROM pg_index
        WHERE indrelid = 'public.nodes'::regclass AND indexrelid = 'public.nodes_name_key'::regclass
          AND indisunique AND indisvalid AND indnkeyatts = 1 AND pg_get_indexdef(indexrelid, 1, false) = 'name'" };
    eq! { predicate, "(removed_at IS NULL)" };
    let mut expected = before;
    expected[0] = expected[0]
        .replace("turn_id:true", "turn_id:false")
        .replace(
            "fires_pkey p",
            "fire_dispatch c, fires_check_id_key u, fires_pkey p",
        )
        .replace(
            "| fires_pkey |",
            "| fires_check_id_key, fires_checking, fires_pkey, fires_queued |",
        );
    expected[3] = expected[3].replace("cron:true", "cron:false");
    eq! { platform_tables(&c, "public", &columns).await, expected };
    let legacy: i64 = q1! { c, "SELECT count(*) FROM public.fires f JOIN public.routines r USING (routine_id)
        WHERE f.turn_id = '00000000-0000-4000-8000-000000000005' AND f.dispatch IS NULL
            AND f.check_id IS NULL AND r.check_script IS NULL AND r.routine_revision = 1" };
    eq! { legacy, 1 };
    let unchanged: i64 =
        q1! { c, "SELECT count(*) FROM public.fires WHERE outcome IS NULL AND reason IS NULL" };
    eq! { unchanged, 1 };
    let added: i64 = q1! { c, "SELECT count(*) FROM pg_constraint WHERE conrelid = 'public.fires'::regclass AND conname = 'fire_outcome'" };
    eq! { added, 1 };
    let added: i64 =
        q1! { c, "SELECT count(*) FROM pg_index WHERE indexrelid = 'public.fires_turn'::regclass" };
    eq! { added, 1 };
    let left: i64 = q1! { c, "SELECT count(*) FROM pg_class WHERE relnamespace = 'goals'::regnamespace
    AND relname IN ('nodes', 'node_asks', 'routines', 'fires')" };
    eq! { left, 0 };
    let stand: i64 = q1! { c, "SELECT count(*) FROM goals.goal_stand" };
    eq! { stand, 0, "the goal stand view reads the node table where it is now" };
    let out = cli_ok(&lina_cli(
        &[("LINA_STORE_OWNER_DSN", &dsn)],
        &[
            "data",
            "report",
            compared.to_str().unwrap(),
            "--before",
            taken.to_str().unwrap(),
        ],
    ));
    ok! { out.contains("verdict: only additions"), "{out}" };
    let cmp = &read_json(&compared)["compared"];
    eq! { (&cmp["missing"], &cmp["changed"]), (&serde_json::json!([]), &serde_json::json!([])) };
}

const TASKS_BEFORE_HANDOFF: &str = "INSERT INTO world.agents (agent_id, model) VALUES ('alpha', 'test-model');
    INSERT INTO talk.conversations (conversation_id, agent_id, kind, system_prompt) VALUES
        ('00000000-0000-0000-0000-0000000000c1', 'alpha', 'goal', 'You drive one goal.');
    INSERT INTO goals.goals (goal_id, agent, conversation_id, title, direction) VALUES
        ('00000000-0000-0000-0000-0000000000a1', 'alpha', '00000000-0000-0000-0000-0000000000c1', 'Chairs', 'd');
    INSERT INTO talk.turns (turn_id, agent_id, conversation_id, state, model, reasoning_effort, ended_at) VALUES
        ('00000000-0000-0000-0000-000000000e01', 'alpha', '00000000-0000-0000-0000-0000000000c1', 'failed', 'test-model', 'medium', now()),
        ('00000000-0000-0000-0000-000000000e02', 'alpha', '00000000-0000-0000-0000-0000000000c1', 'complete', 'test-model', 'medium', now());
    WITH first_message AS (
        INSERT INTO talk.messages (uid, source, agent_id, conversation_id, turn_id, role, speaker, scope, content, content_sha256, ts)
        SELECT 'alpha:first', 'agent', agent_id, conversation_id, turn_id, 'user', 'owner', 'agent', 'Find vendors', 'x', now()
        FROM talk.turns WHERE turn_id = '00000000-0000-0000-0000-000000000e01' RETURNING message_id)
    INSERT INTO talk.messages (uid, source, agent_id, conversation_id, turn_id, role, speaker, scope, content, content_sha256, ts, native)
        SELECT 'alpha:retry', 'agent', agent_id, conversation_id, turn_id, 'user', 'owner', 'agent', 'Find vendors', 'x', now(), jsonb_build_object('retry_of', message_id)
        FROM talk.turns CROSS JOIN first_message WHERE turn_id = '00000000-0000-0000-0000-000000000e02';
    INSERT INTO goals.tasks (task_id, goal_id, n, title, purpose, done_when, kind, brief, tool, state, state_why) VALUES
        ('00000000-0000-0000-0000-000000000b01', '00000000-0000-0000-0000-0000000000a1', 1, 'Collect vendors', 'Vendors to choose from', 'vendors.md lists five vendors', 'other', 'b', 'claude', 'planned', ''),
        ('00000000-0000-0000-0000-000000000b02', '00000000-0000-0000-0000-0000000000a1', 2, 'Compare prices', 'Prices side by side', 'prices.md has a table', 'other', 'b', 'claude', 'done', ''),
        ('00000000-0000-0000-0000-000000000b03', '00000000-0000-0000-0000-0000000000a1', 3, 'Order samples', 'Samples to try', 'the order is placed', 'other', 'b', NULL, 'dropped', 'The person bought them already.');
    UPDATE goals.tasks SET added_turn = '00000000-0000-0000-0000-000000000e01' WHERE task_id = '00000000-0000-0000-0000-000000000b01';
    INSERT INTO goals.runs (run_id, task_id, attempt, brief, started_by, tool, state, cause, verified_by) VALUES
        ('00000000-0000-0000-0000-000000000d01', '00000000-0000-0000-0000-000000000b01', 1, 'b', 'plan', 'claude', 'rejected', 'exit: vendors.md was not uploaded', 'core'),
        ('00000000-0000-0000-0000-000000000d02', '00000000-0000-0000-0000-000000000b01', 2, 'b', 'rule', 'claude', 'queued', '', NULL),
        ('00000000-0000-0000-0000-000000000d03', '00000000-0000-0000-0000-000000000b02', 1, 'b', 'plan', 'claude', 'accepted', 'prices.md has the table.', 'alpha');";

#[tokio::test]
async fn the_handoff_migration_keeps_every_task_and_run_and_gives_the_tasks_no_proof_and_no_outward_step()
 {
    let store = support::unmigrated();
    let c = connect_pg(&store.owner_dsn("lina")).await;
    batch! { c, ALPHA_1_FIRST_START };
    migrate_below(&c, "0244").await;
    batch! { c, &format!("ALTER TABLE memory.schema_migrations SET SCHEMA public; {TASKS_BEFORE_HANDOFF}") };
    let reports = Path::new(env!("CARGO_TARGET_TMPDIR")).join("handoff_migration");
    fs::create_dir_all(&reports).unwrap();
    let (taken, compared) = (reports.join("before.json"), reports.join("after.json"));
    for report in [&taken, &compared] {
        let _ = fs::remove_file(report);
    }
    let dsn = store.owner_dsn("lina");
    cli_ok(&lina_cli(
        &[("LINA_STORE_OWNER_DSN", &dsn)],
        &["data", "report", taken.to_str().unwrap()],
    ));

    store.migrate("lina");

    let out = cli_ok(&lina_cli(
        &[("LINA_STORE_OWNER_DSN", &dsn)],
        &[
            "data",
            "report",
            compared.to_str().unwrap(),
            "--before",
            taken.to_str().unwrap(),
        ],
    ));
    ok! { out.contains("verdict: only additions"), "{out}" };
    let cmp = &read_json(&compared)["compared"];
    eq! { (&cmp["missing"], &cmp["changed"]), (&serde_json::json!([]), &serde_json::json!([])) };

    let keepers: Vec<(String, bool)> = rows! { c, "SELECT g.agent, s.scope IS NOT NULL AND r.recipient_turn IS NULL
        FROM goals.goals g LEFT JOIN goals.transfer_scopes s USING(goal_id)
        LEFT JOIN goals.handoff_receipts r USING(goal_id) WHERE g.title='Chairs'"
    => |r| (r.get(0), r.get(1)) };
    eq! { keepers, [("alpha".to_owned(), true)] };
    let tasks: Vec<(String, String, String, String)> = rows! { c, "SELECT title, state, proof::text, outward::text FROM goals.tasks ORDER BY n"
    => |r| (r.get(0), r.get(1), r.get(2), r.get(3)) };
    let task = |title: &str, state: &str| {
        (
            title.to_owned(),
            state.to_owned(),
            "[]".to_owned(),
            "[]".to_owned(),
        )
    };
    eq! { tasks, [task("Collect vendors", "planned"), task("Compare prices", "done"), task("Order samples", "dropped")] };
    let retry: Vec<(String, String, String)> = rows! { c, "SELECT t.title, a.state, b.state FROM goals.tasks t
        JOIN talk.turns a ON a.turn_id = t.added_turn JOIN talk.messages m ON m.turn_id = a.turn_id
        JOIN talk.messages r ON (r.native ->> 'retry_of')::bigint = m.message_id JOIN talk.turns b ON b.turn_id = r.turn_id"
    => |r| (r.get(0), r.get(1), r.get(2)) };
    eq! { retry, [("Collect vendors".to_owned(), "failed".to_owned(), "complete".to_owned())] };
    let runs: Vec<(i32, String, String, Option<String>)> = rows! { c, "SELECT r.attempt, r.state, r.started_by, r.verified_by FROM goals.runs r JOIN goals.tasks t USING (task_id) ORDER BY t.n, r.attempt"
    => |r| (r.get(0), r.get(1), r.get(2), r.get(3)) };
    let run = |attempt: i32, state: &str, by: &str, verdict: Option<&str>| {
        (
            attempt,
            state.to_owned(),
            by.to_owned(),
            verdict.map(str::to_owned),
        )
    };
    eq! { runs, [run(1, "rejected", "plan", Some("core")), run(2, "queued", "rule", None), run(1, "accepted", "plan", Some("alpha"))] };
}

#[tokio::test]
async fn the_runtime_migration_preserves_existing_runs_without_inventing_versions() {
    let next = number_of("_runtime.sql");
    let (store, c) = store_below(&next).await;

    batch! { c, "ALTER TABLE memory.schema_migrations SET SCHEMA public;
        INSERT INTO world.agents (agent_id, model) VALUES ('alpha', 'test-model');
        INSERT INTO public.nodes (node_id, name, keeper) VALUES (gen_random_uuid(), 'box', 'alpha');
        INSERT INTO talk.conversations (conversation_id, agent_id, kind, system_prompt)
            VALUES (gen_random_uuid(), 'alpha', 'goal', 'Drive a goal.');
        INSERT INTO goals.goals (goal_id, agent, conversation_id, title, direction)
            SELECT gen_random_uuid(), agent_id, conversation_id, 'Chairs', 'Find offers' FROM talk.conversations;
        INSERT INTO goals.tasks (task_id, goal_id, n, title, purpose, done_when, kind, brief)
            SELECT gen_random_uuid(), goal_id, n, task.title, task.title, 'Report ready', 'other', task.title
            FROM goals.goals CROSS JOIN (VALUES (1, 'List'), (2, 'Compare'), (3, 'Review')) AS task(n, title);
        INSERT INTO goals.runs (run_id, task_id, attempt, brief, started_by, state, cause, not_before, node_id, claim, lease_until)
            SELECT gen_random_uuid(), task_id, 1, brief, 'plan', CASE WHEN n = 3 THEN 'running' ELSE 'queued' END,
                CASE n WHEN 1 THEN 'usage limit' WHEN 2 THEN 'secrets: away' ELSE '' END, now() + interval '1 hour',
                CASE WHEN n = 3 THEN node_id END, CASE WHEN n = 3 THEN gen_random_uuid() END,
                CASE WHEN n = 3 THEN now() + interval '90 seconds' END
            FROM goals.tasks CROSS JOIN public.nodes;
        UPDATE goals.runs SET limit_waited=interval '1 hour', limit_until=not_before, pin=(SELECT node_id FROM public.nodes)
        WHERE cause='usage limit'" };
    let sql = "SELECT to_jsonb(r) FROM goals.runs r ORDER BY run_id";
    let before: Vec<Value> = rows! {c,sql};
    eq! {before.len(),3};
    for _ in 0..2 {
        store.migrate("lina");
        let after: Vec<Value> = rows! {c,sql};
        eq! {after.len(),before.len()};
        for (old, new) in before.iter().zip(&after) {
            for (key, value) in old.as_object().unwrap() {
                eq! {new.get(key.as_str()),Some(value),"{key}"};
            }
            for key in ["started_runtime", "started_scope", "runtime_offer"] {
                eq! {new.get(key),Some(&Value::Null)};
            }
            eq! {new.get("start_accepted"),Some(&Value::Bool(false))};
        }
    }
    let app = Store::connect(&store.app_dsn("lina"), 1).await.unwrap();
    let node = lina_core::nodes::MachineId(q1! {c,"SELECT node_id FROM public.nodes"});
    let run =
        goals::RunId(q1! {c,"SELECT run_id FROM goals.runs WHERE limit_waited > interval '0'"});
    let claim = async || sh! { &app, |tx| goals::run_claim(tx,node,&["claude".to_owned()],&[],Duration::from_secs(90)).await };
    assert!(claim().await.is_none());
    let waiting: String = q1! {c,"SELECT state FROM goals.runs WHERE run_id=$1", run.0};
    assert_eq!(waiting, "queued");
    ex! {c,"UPDATE goals.runs SET not_before=now()-interval '1 minute', limit_until=now()-interval '1 minute' WHERE run_id=$1",run.0};
    assert!(claim().await.is_none());
    let row = c.query_one("SELECT state,cause,started_runtime IS NULL AND claim IS NULL AND NOT start_accepted AND limit_waited=interval '1 hour' FROM goals.runs WHERE run_id=$1", &[&run.0]).await.unwrap();
    assert_eq!(row.get::<_, String>(0), "unverified");
    assert!(row.get::<_, String>(1).contains("original runtime"));
    assert!(row.get::<_, bool>(2));
    assert!(
        sh! { &app, |tx| goals::run_verdict(tx,run,&AgentId::new("alpha"),goals::Verdict::Rejected,"reviewed before retry").await }
    );
}

#[tokio::test]
async fn the_limit_wait_migration_preserves_claims_and_only_marks_quota_waits() {
    let (store, c) = store_below("0252").await;
    batch! { c, "ALTER TABLE memory.schema_migrations SET SCHEMA public;
        INSERT INTO world.agents (agent_id, model) VALUES ('alpha', 'test-model');
        INSERT INTO public.nodes (node_id, name, keeper) VALUES (gen_random_uuid(), 'box', 'alpha');
        INSERT INTO talk.conversations (conversation_id, agent_id, kind, system_prompt)
            VALUES (gen_random_uuid(), 'alpha', 'goal', 'Drive a goal.');
        INSERT INTO goals.goals (goal_id, agent, conversation_id, title, direction)
            SELECT gen_random_uuid(), agent_id, conversation_id, 'Chairs', 'Find offers' FROM talk.conversations;
        INSERT INTO goals.tasks (task_id, goal_id, n, title, purpose, done_when, kind, brief)
            SELECT gen_random_uuid(), goal_id, n, task.title, task.title, 'Report ready', 'other', task.title
            FROM goals.goals CROSS JOIN (VALUES (1, 'List'), (2, 'Compare'), (3, 'Review')) AS task(n, title);
        INSERT INTO goals.runs (run_id, task_id, attempt, brief, started_by, state, cause, not_before, node_id, claim, lease_until)
            SELECT gen_random_uuid(), task_id, 1, brief, 'plan', CASE WHEN n = 3 THEN 'running' ELSE 'queued' END,
                CASE n WHEN 1 THEN 'usage limit' WHEN 2 THEN 'secrets: away' ELSE '' END, now() + interval '1 hour',
                CASE WHEN n = 3 THEN node_id END, CASE WHEN n = 3 THEN gen_random_uuid() END,
                CASE WHEN n = 3 THEN now() + interval '90 seconds' END
            FROM goals.tasks CROSS JOIN public.nodes" };
    let runs = "SELECT to_jsonb(r) FROM goals.runs r ORDER BY run_id";
    let before: Vec<Value> = rows! { c, runs };
    eq! { before.len(), 3 };
    store.migrate("lina");
    let after: Vec<Value> = rows! { c, runs };
    eq! { after.len(), before.len() };
    for (old, new) in before.iter().zip(&after) {
        for (key, value) in old.as_object().unwrap() {
            eq! { new.get(key.as_str()), Some(value), "column {key}" };
        }
        eq! { new.get("activity_at"), Some(&Value::Null) };
        eq! { new.get("activity_notified_at"), Some(&Value::Null) };
        eq! { new.get("claim_generation"), Some(&serde_json::json!(0)) };
        for column in ["resume_revision", "resume_pins", "restored_claim"] {
            eq! { new.get(column), Some(&Value::Null) };
        }
    }
    let waits: Value = q1! { c, "SELECT waits FROM goals.goal_stand" };
    let reset: i64 = q1! { c, "SELECT floor(extract(epoch FROM not_before))::bigint FROM goals.runs
    WHERE cause = 'usage limit' AND limit_until = not_before AND limit_waited = interval '1 hour' AND NOT limit_spent" };
    eq! { waits, serde_json::json!([
        {"kind": "queued", "task": "List", "until": reset},
        {"kind": "queued", "task": "Compare"},
        {"kind": "running", "task": "Review", "node": "box"}
    ]) };
}

#[test]
fn clusters_started_together_in_one_process_get_no_shared_folder() {
    let threads: Vec<_> = (0..64)
        .map(|_| std::thread::spawn(|| (0..64).map(|_| support::store_name()).collect::<Vec<_>>()))
        .collect();
    let names: Vec<String> = threads
        .into_iter()
        .flat_map(|t| t.join().unwrap())
        .collect();
    let distinct: std::collections::BTreeSet<_> = names.iter().collect();
    eq! { distinct.len(), names.len(), "two clusters were given one folder" };
}

#[test]
fn a_cluster_whose_port_was_taken_after_it_was_chosen_starts_on_another() {
    let held = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let taken = held.local_addr().unwrap().port();
    let mut first = Some(taken);
    let Some(store) = support::unmigrated_on(|| first.take().unwrap_or_else(support::free_port))
    else {
        eprintln!("not run: this machine's stores are containers, whose port Docker chooses");
        return;
    };
    ok! { first.is_none(), "the taken port was never tried" };
    ok! { !store.owner_dsn("lina").contains(&format!("port={taken} ")) };
    store.sh("psql -qX -v ON_ERROR_STOP=1 -d lina -c 'SELECT 1'");
}

#[test]
fn a_cluster_that_fails_for_another_reason_is_not_started_again_and_shows_the_servers_log() {
    let mut starts = 0;
    let started = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        // Postgres refuses port 0 as a setting, before it opens a socket.
        support::unmigrated_on(|| {
            starts += 1;
            0
        })
        .is_some()
    }));
    let Err(failure) = started else {
        ok! { starts == 0, "a cluster started on port 0" };
        eprintln!("not run: this machine's stores are containers, whose port Docker chooses");
        return;
    };
    let failure = failure.downcast::<String>().unwrap();
    ok! { failure.contains("outside the valid range for parameter \"port\""), "{failure}" };
    eq! { starts, 1 };
}

const DECISION_ROWS: &str = "
    INSERT INTO permissions.decisions (agent_id, kind, what, choice, evidence, undo) VALUES
        ('ada', 'kept', 'rm -r build', 'ran it after keeping a snapshot of what it may change', '{\"rules\": [\"recursive_delete\"]}', '{\"id\": \"h1\"}'),
        ('ada', 'refused', 'rm engine.db', 'it would change the engine''s state', '{}', NULL);";

#[tokio::test]
async fn the_acts_migration_keeps_every_decision_row_and_takes_the_new_kind() {
    let (store, c) = store_below("0234").await;
    batch! { c, &format!("ALTER TABLE memory.schema_migrations SET SCHEMA public; {DECISION_ROWS}") };
    let rows =
        "SELECT string_agg(d::text, '|' ORDER BY decision_id) FROM permissions.decisions AS d";
    let before: String = q1! { c, rows };

    store.migrate("lina");

    let after: String = q1! { c, rows };
    eq! { after, before };
    eq! { cnt! { c, "goals.acts" }, 0 };
    let add = "INSERT INTO permissions.decisions (agent_id, kind, what, choice) VALUES ('ada', $1, 'Mail the vendors', 'left unknown, so no run does it again')";
    eq! { c.execute(add, &[&"act"]).await.unwrap(), 1 };
    ok! { c.execute(add, &[&"guess"]).await.is_err(), "a kind the constraint does not name was written" };
}

#[tokio::test]
async fn the_digest_migration_keeps_every_call_and_only_goal_turns_take_an_object() {
    let (store, c) = store_below(&number_of("_model_calls_digest.sql")).await;
    batch! { c, r#"INSERT INTO public.model_calls
        (purpose, model, usage, started_at, duration_ms, failed, texts, run_id, request_id, reasoning_effort, selection)
        SELECT p, 'test-model', '{"total_tokens": 12}', now(), 10, false,
            CASE WHEN p IN ('index','search','probe') THEN 2 END,
            CASE WHEN p = 'worker' THEN gen_random_uuid() END,
            CASE WHEN p = 'worker' THEN gen_random_uuid() END,
            CASE WHEN p = 'subagent' THEN 'high' END,
            CASE WHEN p = 'subagent' THEN 'explicit' END
        FROM unnest(ARRAY['turn', 'goal_turn', 'summary', 'extraction', 'promotion', 'consolidation',
            'person', 'sentence', 'subagent', 'comparison', 'index', 'search', 'probe', 'worker', 'judge']) p"# };
    // Later migrations add columns of their own, null on these rows.
    let rows = "SELECT jsonb_agg(to_jsonb(c) - 'digest' - 'conversation_id' - 'cache_evidence' - 'response_model'
        - 'failure' - 'status' ORDER BY call_id) FROM public.model_calls c";
    let before: Value = q1! { c, rows };
    eq! { before.as_array().unwrap().len(), 15 };
    store.migrate("lina");
    let after: Value = q1! { c, rows };
    eq! { after, before };
    let bare: bool = q1! { c, "SELECT bool_and(digest IS NULL) FROM public.model_calls" };
    ok! { bare };
    let insert =
        "INSERT INTO public.model_calls (purpose, model, started_at, duration_ms, failed, digest)
        VALUES ($1, 'test-model', now(), 10, false, $2)";
    eq! { c.execute(insert, &[&"goal_turn",&serde_json::json!({"bytes": 42})]).await.unwrap(), 1 };
    for (purpose, digest) in [
        ("goal_turn", serde_json::json!([])),
        ("judge", serde_json::json!({})),
        ("subagent", serde_json::json!({})),
    ] {
        let error = c.execute(insert, &[&purpose, &digest]).await.unwrap_err();
        eq! { error.as_db_error().unwrap().constraint(), Some("model_calls_digest_check") };
    }
}

#[tokio::test]
async fn the_cache_evidence_migration_keeps_every_call_and_only_conversation_rows_take_evidence() {
    let (store, c) = store_below(&number_of("_model_call_cache_evidence.sql")).await;
    batch! { c, r#"INSERT INTO public.model_calls (purpose, turn_id, model, usage, started_at, duration_ms, failed)
        SELECT p, CASE WHEN p IN ('turn', 'goal_turn', 'subagent') THEN gen_random_uuid() END, 'test-model',
            '{"total_tokens": 12, "prompt_tokens_details": {"cached_tokens": 3}}', now(), 10, false
        FROM unnest(ARRAY['turn', 'goal_turn', 'subagent', 'summary', 'judge']) p"# };
    // Later migrations add columns of their own, null on these rows.
    let rows =
        "SELECT jsonb_agg(to_jsonb(c) - 'response_model' - 'failure' - 'status' ORDER BY call_id)
        FROM public.model_calls c";
    let before: Value = q1! { c, rows };

    store.migrate("lina");

    let after: Value = q1! { c, rows };
    let kept: Vec<Value> = after
        .as_array()
        .unwrap()
        .iter()
        .map(|row| {
            let mut row = row.clone();
            let row = row.as_object_mut().unwrap();
            eq! { (row.remove("conversation_id"), row.remove("cache_evidence")), (Some(Value::Null), Some(Value::Null)) };
            Value::Object(row.clone())
        })
        .collect();
    eq! { Value::Array(kept), before };
    let insert = "INSERT INTO public.model_calls
            (purpose, turn_id, model, started_at, duration_ms, failed, conversation_id, cache_evidence)
        VALUES ($1, $2, 'test-model', now(), 10, false, $3, $4)";
    let (turn, conversation) = (Some(Uuid::new_v4()), Some(Uuid::new_v4()));
    let evidence = Some(serde_json::json!({"eligible_prefix_tokens": 8192}));
    for purpose in ["turn", "goal_turn", "subagent"] {
        eq! { c.execute(insert, &[&purpose, &turn, &conversation, &evidence]).await.unwrap(), 1 };
    }
    let none: Option<Uuid> = None;
    for (purpose, turn, conversation, evidence, constraint) in [
        (
            "summary",
            turn,
            conversation,
            None,
            "model_calls_conversation_check",
        ),
        (
            "turn",
            none,
            conversation,
            None,
            "model_calls_conversation_check",
        ),
        (
            "turn",
            turn,
            none,
            evidence.clone(),
            "model_calls_cache_evidence_check",
        ),
        (
            "turn",
            turn,
            conversation,
            Some(serde_json::json!([])),
            "model_calls_cache_evidence_check",
        ),
    ] {
        let error = c
            .execute(insert, &[&purpose, &turn, &conversation, &evidence])
            .await
            .unwrap_err();
        eq! { error.as_db_error().unwrap().constraint(), Some(constraint) };
    }
}

#[tokio::test]
async fn a_conversation_keeps_each_placement_of_its_prefix_from_the_cache_evidence_migration_on() {
    let (store, c) = store_below(&number_of("_model_call_cache_evidence.sql")).await;
    batch! { c, "INSERT INTO world.agents (agent_id, model) VALUES ('alpha', 'test-model');
        INSERT INTO talk.conversations (conversation_id, agent_id, kind, system_prompt, summary, after_turn)
        VALUES ('00000000-0000-0000-0000-0000000000c1', 'alpha', 'app', 'You help.', 'Earlier.', 4)" };
    let row = "SELECT jsonb_build_object('prompt', system_prompt, 'summary', summary, 'after', after_turn,
        'stale', stale) FROM talk.conversations";
    let before: Value = q1! { c, row };

    store.migrate("lina");

    let after: Value = q1! { c, row };
    eq! { after, before };
    let placed = "SELECT cardinality(compacted_at) FROM talk.conversations";
    let mut want = 0;
    for (update, places) in [
        (
            "SET system_prompt = 'You help more.', prompt_rules = '[]'",
            false,
        ),
        ("SET summary = 'Earlier, shorter.', after_turn = 6", true),
        ("SET summary = NULL, stale = true", false),
        ("SET system_prompt = 'You help.'", false),
        ("SET stale = false", true),
        ("SET after_turn = 9, stale = false", true),
        (
            "SET summary = summary, after_turn = after_turn, stale = false",
            false,
        ),
    ] {
        batch! { c, &format!("UPDATE talk.conversations {update}") };
        want += i32::from(places);
        let kept: i32 = q1! { c, placed };
        eq! { kept, want, "{update}" };
    }
    let ordered: bool = q1! { c, "SELECT compacted_at[1] < compacted_at[2] AND compacted_at[2] < compacted_at[3]
    FROM talk.conversations" };
    ok! { ordered };
}

#[tokio::test]
async fn the_run_answers_migration_counts_each_answer_of_a_live_runs_task_as_in_its_brief() {
    let (store, c) = store_below("0272").await;
    batch! { c, "ALTER TABLE memory.schema_migrations SET SCHEMA public;
        INSERT INTO world.agents (agent_id, model) VALUES ('alpha', 'test-model');
        INSERT INTO public.nodes (node_id, name, keeper) VALUES (gen_random_uuid(), 'box', 'alpha');
        INSERT INTO talk.conversations (conversation_id, agent_id, kind, system_prompt)
            VALUES (gen_random_uuid(), 'alpha', 'goal', 'Drive a goal.');
        INSERT INTO goals.goals (goal_id, agent, conversation_id, title, direction)
            SELECT gen_random_uuid(), agent_id, conversation_id, 'Chairs', 'Find offers' FROM talk.conversations;
        INSERT INTO goals.tasks (task_id, goal_id, n, title, purpose, done_when, kind, brief)
            SELECT gen_random_uuid(), goal_id, n, task.title, task.title, 'Report ready', 'other', task.title
            FROM goals.goals CROSS JOIN (VALUES (1, 'List'), (2, 'Compare')) AS task(n, title);
        INSERT INTO goals.runs (run_id, task_id, attempt, brief, started_by, state, node_id, claim, lease_until, verified_by)
            SELECT gen_random_uuid(), task_id, 1, brief, 'plan', CASE WHEN n = 1 THEN 'running' ELSE 'accepted' END,
                node_id, CASE WHEN n = 1 THEN gen_random_uuid() END,
                CASE WHEN n = 1 THEN now() + interval '90 seconds' END, CASE WHEN n = 2 THEN 'alpha' END
            FROM goals.tasks CROSS JOIN public.nodes;
        INSERT INTO goals.todos (todo_id, keeper, goal_id, task_id, what, why, opened_by, state, answer, ended_by, approval)
            SELECT gen_random_uuid(), 'alpha', goal_id, task_id, todo.what, 'It waits on it.', 'agent', 'done', todo.answer,
                'person', todo.approval
            FROM goals.tasks CROSS JOIN (VALUES ('Which city?', 'Berlin', NULL), ('Write /srv/out?', 'approve', '{\"target\": \"/srv/out\"}'::jsonb))
                AS todo(what, answer, approval)" };
    store.migrate("lina");
    let sql = "SELECT t.n, w.what, a.via, a.answered_at = w.state_at, a.reached_at = r.state_at, a.read_at = r.state_at
        FROM goals.run_answers a JOIN goals.runs r USING (run_id) JOIN goals.tasks t ON t.task_id = r.task_id
            JOIN goals.todos w ON w.todo_id = a.todo_id ORDER BY t.n, w.what";
    let kept: Vec<(i32, String, String, bool, bool, bool)> =
        rows! { c, sql => |r| (r.get(0), r.get(1), r.get(2), r.get(3), r.get(4), r.get(5)) };
    eq! { kept, [(1, "Which city?".to_owned(), "brief".to_owned(), true, true, true)] };
}

/// An act whose outcome is unknown and was read, and one done, each with a question that names the act alone: the first
/// still open with its card waiting to be sent, the second answered. And a question of another kind, open.
const UNATTRIBUTED: &str = "INSERT INTO world.agents (agent_id, model) VALUES ('alpha', 'test-model');
    INSERT INTO talk.conversations (conversation_id, agent_id, kind, system_prompt) VALUES
        ('00000000-0000-0000-0000-0000000000c1', 'alpha', 'goal', 'You drive one goal.');
    INSERT INTO goals.goals (goal_id, agent, conversation_id, title, direction) VALUES
        ('00000000-0000-0000-0000-0000000000a1', 'alpha', '00000000-0000-0000-0000-0000000000c1', 'Chairs', 'd');
    INSERT INTO goals.tasks (task_id, goal_id, n, title, done_when, kind, brief, tool, state, state_why) VALUES
        ('00000000-0000-0000-0000-000000000b01', '00000000-0000-0000-0000-0000000000a1', 1, 'Ask', 'w', 'other', 'b', 'claude', 'planned', '');
    INSERT INTO goals.runs (run_id, task_id, attempt, brief, started_by, tool, state) VALUES
        ('00000000-0000-0000-0000-000000000d01', '00000000-0000-0000-0000-000000000b01', 1, 'b', 'plan', 'claude', 'queued');
    INSERT INTO goals.acts (act_id, task_id, run_id, key, kind, summary, floor, state, result, read_at) VALUES
        ('00000000-0000-0000-0000-000000000e01', '00000000-0000-0000-0000-000000000b01', '00000000-0000-0000-0000-000000000d01',
            repeat('1', 64), 'message_send', 'Ask the vendor', true, 'outcome_unknown', NULL, now()),
        ('00000000-0000-0000-0000-000000000e02', '00000000-0000-0000-0000-000000000b01', '00000000-0000-0000-0000-000000000d01',
            repeat('2', 64), 'message_send', 'Ask the shop', true, 'done', 'the person said it was done', now());
    INSERT INTO goals.todos (todo_id, keeper, what, why, opened_by, once_key, options) VALUES
        ('00000000-0000-0000-0000-000000000f01', 'alpha', 'Was this done? Ask the vendor', 'w', 'agent',
            'act:00000000-0000-0000-0000-000000000e01', '{it was done,do it again}'),
        ('00000000-0000-0000-0000-000000000f03', 'alpha', 'Which colour?', 'w', 'agent', NULL, '{}');
    INSERT INTO goals.todos (todo_id, keeper, what, why, opened_by, once_key, options, state, answer, ended_by, state_at) VALUES
        ('00000000-0000-0000-0000-000000000f02', 'alpha', 'Was this done? Ask the shop', 'w', 'agent',
            'act:00000000-0000-0000-0000-000000000e02', '{it was done,do it again}', 'done', 'it was done', 'person', now());
    INSERT INTO public.outgoing (id, agent, kind, purpose, item_kind, item_id, class, title) VALUES
        (gen_random_uuid(), 'alpha', 'question', 'answer', 'todo', '00000000-0000-0000-0000-000000000f01', 'now', 'Was this done?');
    INSERT INTO public.events (source, kind, id) VALUES ('goals', 'todo', 'before');";

/// A question's once key, state, answer, who ended it, and whether it has a note.
type Asked = (String, String, Option<String>, Option<String>, bool);

#[tokio::test]
async fn the_attempts_migration_ends_an_open_question_that_names_no_attempt_and_keeps_every_question()
 {
    let (_store, c) =
        migrated_from_below(&number_of("_act_attempts.sql"), UNATTRIBUTED, false).await;
    let attempts: Vec<i32> =
        rows! { c, "SELECT attempt FROM goals.acts ORDER BY act_id" => |r| r.get(0) };
    eq! { attempts, [1, 1] };
    let todos: Vec<Asked> = rows! { c, "SELECT coalesce(once_key, ''), state, answer, ended_by, note <> ''
    FROM goals.todos ORDER BY todo_id" => |r| (r.get(0), r.get(1), r.get(2), r.get(3), r.get::<_, Option<bool>>(4).unwrap_or(false)) };
    let todo = |key: &str, state: &str, answer: Option<&str>, by: Option<&str>, note: bool| {
        (
            key.to_owned(),
            state.to_owned(),
            answer.map(str::to_owned),
            by.map(str::to_owned),
            note,
        )
    };
    eq! { todos, [
        todo("act:00000000-0000-0000-0000-000000000e01", "done", None, Some("core"), true),
        todo("act:00000000-0000-0000-0000-000000000e02", "done", Some("it was done"), Some("person"), false),
        todo("", "open", None, None, false),
    ] };
    let card: String = q1! { c, "SELECT state FROM public.outgoing" };
    eq! { card, "dropped" };
    let events: Vec<String> =
        rows! { c, "SELECT id FROM public.events WHERE id <> 'before'" => |r| r.get(0) };
    eq! { events, ["00000000-0000-0000-0000-000000000f01"] };
}

/// What waits when do-not-disturb goes: an urgent question the person opened, one its summary named, one that is over,
/// and a greeting it held.
const BEFORE_THE_SWITCH: &str = "INSERT INTO world.agents (agent_id, model) VALUES ('alpha', 'test-model');
    INSERT INTO goals.todos (todo_id, keeper, what, why, opened_by, shown_at) VALUES
        ('00000000-0000-0000-0000-000000000f01', 'alpha', 'Opened', '', 'agent', now()),
        ('00000000-0000-0000-0000-000000000f02', 'alpha', 'Named', '', 'agent', now());
    INSERT INTO goals.todos (todo_id, keeper, what, why, opened_by, state, answer, ended_by, state_at) VALUES
        ('00000000-0000-0000-0000-000000000f03', 'alpha', 'Over', '', 'agent', 'done', 'yes', 'person', now());
    INSERT INTO public.outgoing (id, agent, kind, purpose, item_kind, item_id, class, state, title, sent_at, resolved_at, delivery_kind, delivery_tag) VALUES
        (gen_random_uuid(), 'alpha', 'question', 'answer', 'todo', '00000000-0000-0000-0000-000000000f01', 'now', 'sent', 'Opened', now(), now(), 'single', NULL),
        (gen_random_uuid(), 'alpha', 'question', 'answer', 'todo', '00000000-0000-0000-0000-000000000f02', 'later', 'sent', 'Named', now(), NULL, 'dnd_summary', 'dnd-summary:1'),
        (gen_random_uuid(), 'alpha', 'question', 'answer', 'todo', '00000000-0000-0000-0000-000000000f03', 'now', 'sent', 'Over', now(), now(), 'single', NULL),
        (gen_random_uuid(), 'alpha', 'reach_out', 'answer', NULL, NULL, 'now', 'held', 'Hello', NULL, NULL, 'single', NULL);";

#[tokio::test]
async fn the_switch_migration_turns_notifications_off_once_where_do_not_disturb_was_in_use() {
    let next = number_of("_notification_switch.sql");
    let far = "2099-01-01T00:00:00Z";
    for (dnd, on) in [
        (json!({"enabled": true}), false),
        (json!({"enabled": true, "until": far}), false),
        (json!({"enabled": false, "until": far}), false),
        (
            json!({"daily_start": "23:00", "daily_end": "07:00", "zone": "Asia/Seoul"}),
            false,
        ),
        (
            json!({"enabled": true, "until": "2026-01-01T00:00:00Z"}),
            true,
        ),
        (json!({"enabled": false, "zone": "Asia/Seoul"}), true),
    ] {
        let (old, c) = store_below(&next).await;
        batch! { c, BEFORE_THE_SWITCH };
        let todos = json!({"times": ["10:00"]});
        let before = json!({"todos": todos, "dnd": dnd});
        let insert = "INSERT INTO public.settings (rev, by, base, settings) VALUES ($1, '{\"kind\": \"cli\"}', $2, $3)";
        c.execute(insert, &[&1_i32, &0_i32, &before]).await.unwrap();
        old.migrate("lina");

        let s = Store::connect(&old.app_dsn("lina"), 1).await.unwrap();
        let newest = async || {
            let read = shared(&s, async |tx| settings::settings_revision(tx, None).await).await;
            read.unwrap()
        };
        let upgraded = newest().await;
        assert_eq!(upgraded.rev, 2, "{dnd}");
        assert_eq!(upgraded.settings["todos"], todos, "{dnd}");
        assert!(upgraded.settings.get("dnd").is_none(), "{dnd}");
        assert_eq!(
            outgoing::notifications_enabled(&upgraded.settings),
            on,
            "{dnd}"
        );
        let kept: Value = q1! { c, "SELECT settings FROM public.settings WHERE rev = 1" };
        assert_eq!(kept, before, "an older revision stays as written");

        let rows: Vec<(String, String, bool, bool)> = rows! { c, "SELECT title, state, seen_at IS NOT NULL, resolved_at IS NOT NULL
        FROM public.outgoing ORDER BY title" => |r| (r.get(0), r.get(1), r.get(2), r.get(3)) };
        let row =
            |title: &str, state: &str, seen, over| (title.to_owned(), state.to_owned(), seen, over);
        eq! { rows, [
            row("Hello", "dropped", false, false),
            row("Named", "dropped", false, false),
            row("Opened", "sent", true, false),
            row("Over", "sent", false, true),
        ] };
        let at = "2099-01-02T10:00:00Z".parse().unwrap();
        let sent = shared(&s, async |tx| outgoing::dispatch_due(tx, at, "UTC").await).await;
        assert!(sent.released.is_empty(), "{sent:?}");
        let open = shared(&s, async |tx| outgoing::open_now_badge_count(tx).await).await;
        assert_eq!(open, 1, "the opened question still waits");

        // It happens once: a person who turns notifications on keeps them on through the next start.
        c.execute(
            insert,
            &[&3_i32, &2_i32, &json!({"notifications": {"enabled": true}})],
        )
        .await
        .unwrap();
        old.migrate("lina");
        assert!(outgoing::notifications_enabled(&newest().await.settings));
        // A revision an older core writes with the retired key follows the same rule.
        c.execute(insert, &[&4_i32, &3_i32, &before]).await.unwrap();
        assert_eq!(
            outgoing::notifications_enabled(&newest().await.settings),
            on,
            "{dnd}"
        );
    }
}

#[tokio::test]
async fn the_attempt_migration_keeps_every_call_and_only_a_failed_run_request_takes_a_kind() {
    let (store, c) = store_below(&number_of("_model_call_attempts.sql")).await;
    batch! { c, r#"INSERT INTO public.model_calls (purpose, turn_id, model, started_at, duration_ms, failed, run_id, request_id)
        SELECT p, CASE WHEN p = 'turn' THEN gen_random_uuid() END, 'test-model', now(), 10, p = 'worker',
            CASE WHEN p = 'worker' THEN gen_random_uuid() END, CASE WHEN p = 'worker' THEN gen_random_uuid() END
        FROM unnest(ARRAY['turn', 'worker', 'summary', 'judge']) p"# };
    let rows = "SELECT jsonb_agg(to_jsonb(c) ORDER BY call_id) FROM public.model_calls c";
    let before: Value = q1! { c, rows };

    store.migrate("lina");

    let after: Value = q1! { c, rows };
    let kept: Vec<Value> = after
        .as_array()
        .unwrap()
        .iter()
        .map(|row| {
            let mut row = row.as_object().unwrap().clone();
            let added = ["response_model", "failure", "status"].map(|k| row.remove(k));
            eq! { added, [Some(Value::Null), Some(Value::Null), Some(Value::Null)] };
            Value::Object(row)
        })
        .collect();
    eq! { Value::Array(kept), before };

    let insert = "INSERT INTO public.model_calls (purpose, model, started_at, duration_ms, failed, run_id, request_id,
            response_model, failure, status)
        VALUES ('worker', 'test-model', now(), 10, $1, $2, $3, $4, $5, $6)";
    let run = Some(Uuid::new_v4());
    let none: Option<Uuid> = None;
    let good = [
        (false, Some("test-model-2026"), None, None),
        (true, None, Some("transient"), Some(529_i16)),
        (true, None, Some("unknown"), None),
    ];
    for (failed, model, kind, status) in good {
        let request = Some(Uuid::new_v4());
        eq! { c.execute(insert, &[&failed, &run, &request, &model, &kind, &status]).await.unwrap(), 1 };
    }
    for (failed, run, model, kind, status) in [
        (false, run, None, Some("transient"), None),
        (true, run, None, Some("cheaper"), None),
        (false, run, None, None, Some(529_i16)),
        (true, run, None, Some("transient"), Some(42)),
        (false, run, Some(""), None, None),
        (true, none, None, Some("transient"), None),
    ] {
        let request = run.map(|_| Uuid::new_v4());
        let error = c
            .execute(insert, &[&failed, &run, &request, &model, &kind, &status])
            .await
            .unwrap_err();
        eq! { error.as_db_error().unwrap().constraint(), Some("model_calls_attempt_check") };
    }
}

#[tokio::test]
async fn the_wider_vectors_migration_keeps_every_stored_vector_and_goes_on_serving_it() {
    let (store, c) = store_below(&number_of("_embeddings_2048.sql")).await;
    batch! { c, &format!("INSERT INTO talk.messages (uid, source, agent_id, scope, role, content, content_sha256)
            VALUES ('a:peach', 'agent', 'a', 'agent', 'user', 'a peach', 'x');
        INSERT INTO memory.embeddings (kind, item_id, agent_id, model, dim, embedding)
            SELECT 'msg', message_id, 'a', 'm', 1024, {VECTOR} FROM talk.messages;
        INSERT INTO memory.embedding_model (model) VALUES ('m')") };
    let rows = "SELECT (SELECT jsonb_agg(to_jsonb(m) - 'holder' ORDER BY m.message_id) FROM talk.messages AS m),
        (SELECT jsonb_agg(to_jsonb(e) - 'holder' ORDER BY e.kind, e.item_id, e.model) FROM memory.embeddings AS e)";
    let before: (Value, Value) = {
        let row = c.query_one(rows, &[]).await.unwrap();
        (row.get(0), row.get(1))
    };
    store.migrate("lina");
    let after: (Value, Value) = {
        let row = c.query_one(rows, &[]).await.unwrap();
        (row.get(0), row.get(1))
    };
    eq! { after, before };
    let serving: (String, Option<String>) = {
        let row = c
            .query_one("SELECT model, model_2048 FROM memory.embedding_model", &[])
            .await
            .unwrap();
        (row.get(0), row.get(1))
    };
    eq! { serving, ("m".to_owned(), None) };
    batch! { c, "SET lina.agent_id = 'a'" };
    let found: Vec<String> =
        rows! { c, &format!("SELECT ref FROM memory.search(ARRAY['nothing'], {VECTOR}, 'm', 5)") };
    eq! { found, ["msg:a:peach"] };
}

#[tokio::test]
async fn the_inactive_line_vectors_migration_keeps_existing_rows_and_drops_on_state_change() {
    let (store, c) = store_below(&number_of("_lines_drop_inactive_vector.sql")).await;
    batch! { c, "INSERT INTO memory.pages (slug, agent_id, type, title, compiled_truth, person)
            VALUES ('person:owner', '*', 'person', 'owner', '', 'owner');
        INSERT INTO memory.lines (agent_id, page_slug, at, grade, text)
            VALUES ('*', 'person:owner', current_date, 'agent', 'old fact'),
                   ('*', 'person:owner', current_date, 'agent', 'live fact');
        INSERT INTO memory.embeddings (kind, item_id, agent_id, model, dim, embedding)
            SELECT 'line', line_id, agent_id, 'm', 1024,
                (SELECT array_agg((n = 1)::int::real ORDER BY n)::vector FROM generate_series(1, 1024) AS n)
            FROM memory.lines;
        INSERT INTO memory.embeddings_2048 (kind, item_id, agent_id, model, embedding)
            SELECT 'line', line_id, agent_id, 'm',
                (SELECT array_agg((n = 1)::int::real ORDER BY n)::halfvec FROM generate_series(1, 2048) AS n)
            FROM memory.lines;" };
    let old: i64 = q1! { c, "SELECT line_id FROM memory.lines WHERE text = 'old fact'" };
    let live: i64 = q1! { c, "SELECT line_id FROM memory.lines WHERE text = 'live fact'" };
    let snapshot = "SELECT (SELECT md5(string_agg((to_jsonb(l) - 'holder')::text, '' ORDER BY l.line_id)) FROM memory.lines AS l)
        || (SELECT md5(string_agg((to_jsonb(e) - 'holder')::text, '' ORDER BY e.item_id)) FROM memory.embeddings AS e)
        || (SELECT md5(string_agg((to_jsonb(e) - 'holder')::text, '' ORDER BY e.item_id)) FROM memory.embeddings_2048 AS e)";
    let before: String = q1! { c, snapshot };
    store.migrate("lina");
    let after: String = q1! { c, snapshot };
    eq! { after, before };
    ex! { c, "UPDATE memory.lines SET state = 'replaced', replaced_by = $2 WHERE line_id = $1", old, live };
    let counts =
        "SELECT (SELECT count(*) FROM memory.embeddings WHERE kind = 'line' AND item_id = $1),
        (SELECT count(*) FROM memory.embeddings_2048 WHERE kind = 'line' AND item_id = $1)";
    let row_old = c.query_one(counts, &[&old]).await.unwrap();
    let row_live = c.query_one(counts, &[&live]).await.unwrap();
    eq! { (row_old.get::<_, i64>(0), row_old.get::<_, i64>(1)), (0, 0) };
    eq! { (row_live.get::<_, i64>(0), row_live.get::<_, i64>(1)), (1, 1) };
}

#[tokio::test]
async fn the_withdrawn_confirmation_migration_clears_only_confirmations_by_forgotten_messages() {
    let (store, c) = store_below(&number_of("_withdrawn_confirmation.sql")).await;
    batch! { c, "INSERT INTO memory.pages (slug, agent_id, type, title, compiled_truth)
            VALUES ('courier', '*', 'concept', 'Courier', 'It comes on Friday.'), ('ferry', '*', 'concept', 'Ferry', 'It is red.');
        INSERT INTO talk.messages (uid, source, agent_id, role, speaker, scope, content, content_sha256, forgotten_at)
            VALUES ('a:gone', 'agent', 'a', 'user', 'owner', 'agent', '', 'forgotten', now()),
                   ('a:kept', 'agent', 'a', 'user', 'owner', 'agent', 'The ferry is red.', 'x', NULL);
        INSERT INTO memory.lines (agent_id, page_slug, at, grade, text, confirmed_by)
            SELECT '*', slug, current_date, 'external', said, message_id
            FROM (VALUES ('courier', 'Parcel on Friday.', 'a:gone'), ('ferry', 'The ferry is red.', 'a:kept')) AS l(slug, said, by)
            JOIN talk.messages ON uid = by" };
    store.migrate("lina");
    let after: Vec<(String, bool, String)> = rows! { c, "SELECT l.text, l.confirmed, p.compiled_truth
    FROM memory.lines AS l JOIN memory.pages AS p ON p.slug = l.page_slug ORDER BY l.line_id" => |r| (r.get(0), r.get(1), r.get(2)) };
    let row =
        |text: &str, confirmed, compiled: &str| (text.to_owned(), confirmed, compiled.to_owned());
    eq! { after, [row("Parcel on Friday.", false, ""), row("The ferry is red.", true, "It is red.")] };
    eq! { cnt!(c, "memory.line_events WHERE kind = 'unconfirmed'"), 1 };
}

#[tokio::test]
async fn the_world_events_migration_keeps_existing_world_rows_and_protects_new_tables() {
    let (store, c) = store_below(&number_of("_world_events.sql")).await;
    batch! { c, "INSERT INTO world.agents (agent_id, model, display_name) VALUES ('alpha', 'test-model', 'Alpha'), ('beta', 'test-model', 'Beta');
    INSERT INTO world.person (lina_agent, watch_agent, name) VALUES ('alpha', 'beta', 'Owner');" };
    let agents_before: Value =
        q1! { c, "SELECT jsonb_agg(to_jsonb(a) ORDER BY agent_id) FROM world.agents AS a" };
    let person_before: Value = q1! { c, "SELECT jsonb_agg(to_jsonb(p)) FROM world.person AS p" };

    store.migrate("lina");

    let agents_after: Value = q1! { c, "SELECT jsonb_agg((to_jsonb(a) - 'mood_pace' - 'display_reveal' - 'display_covers' - 'display_slip_sentence' - 'display_rule_source' - 'mood_strength_cap' - 'display_rule_digest' - 'minds_unanswered_first' - 'moods_start_stronger' - 'self_refiner' - 'feeling_rule' - 'feeling_rule_reveal') ORDER BY agent_id) FROM world.agents AS a" };
    let person_after: Value = q1! { c, "SELECT jsonb_agg(to_jsonb(p) - 'todo_agent' - 'first_lead' - 'timezone') FROM world.person AS p" };
    eq! { agents_after, agents_before };
    eq! { person_after, person_before };

    let rls_tables: Vec<(String, bool)> = rows! { c, "SELECT n.nspname || '.' || c.relname, c.relrowsecurity
        FROM pg_class AS c
        JOIN pg_namespace AS n ON n.oid = c.relnamespace
        WHERE n.nspname || '.' || c.relname IN (
            'memory.world_interpretations', 'world.shared_events', 'world.observations', 'world.posts'
        )
        ORDER BY 1" => |r| (r.get(0), r.get(1)) };
    eq! { rls_tables, [
        ("memory.world_interpretations".to_owned(), true),
        ("world.observations".to_owned(), true),
        ("world.posts".to_owned(), true),
        ("world.shared_events".to_owned(), true),
    ] };
}

/// A store upgraded with a lead reads the same person: nothing is chosen for them (lina#1634).
#[tokio::test]
async fn the_assignments_migration_keeps_the_saved_lead_and_chooses_nothing_else() {
    let (store, c) = store_below(&number_of("_person_assignments.sql")).await;
    batch! { c, "INSERT INTO world.agents (agent_id, model, timezone) VALUES ('alpha', 'test-model', 'Asia/Seoul'), ('beta', 'test-model', 'UTC');
    INSERT INTO world.person (lina_agent, watch_agent, name) VALUES ('alpha', 'beta', 'Owner');" };

    store.migrate("lina");

    let person: Value = q1! { c, "SELECT to_jsonb(p) FROM world.person AS p" };
    eq! { person, serde_json::json!({"singleton": true, "lina_agent": "alpha", "watch_agent": "beta", "name": "Owner",
    "todo_agent": null, "first_lead": null, "timezone": null}) };
}

#[tokio::test]
async fn the_world_friendships_migration_keeps_existing_world_rows_and_protects_new_tables() {
    let (store, c) = store_below(&number_of("_world_friendships.sql")).await;
    batch! { c, "INSERT INTO world.agents (agent_id, model, display_name) VALUES ('alpha', 'test-model', 'Alpha'), ('beta', 'test-model', 'Beta');
    SELECT event_id FROM world.commit_event(NULL, 'event', '2026-12-01T09:00:00Z', ARRAY['alpha', 'beta'], 'rain', NULL, 'Met under awning.', NULL, '{}', 'external', '{\"alpha\":\"Saw beta.\",\"beta\":\"Saw alpha.\"}');" };
    let agents_before: Value =
        q1! { c, "SELECT jsonb_agg(to_jsonb(a) ORDER BY agent_id) FROM world.agents AS a" };
    let events_before: Value =
        q1! { c, "SELECT jsonb_agg(to_jsonb(e) ORDER BY event_id) FROM world.shared_events AS e" };

    store.migrate("lina");

    let agents_after: Value = q1! { c, "SELECT jsonb_agg((to_jsonb(a) - 'mood_pace' - 'display_reveal' - 'display_covers' - 'display_slip_sentence' - 'display_rule_source' - 'mood_strength_cap' - 'display_rule_digest' - 'minds_unanswered_first' - 'moods_start_stronger' - 'self_refiner' - 'feeling_rule' - 'feeling_rule_reveal') ORDER BY agent_id) FROM world.agents AS a" };
    let events_after: Value =
        q1! { c, "SELECT jsonb_agg(to_jsonb(e) ORDER BY event_id) FROM world.shared_events AS e" };
    eq! { agents_after, agents_before };
    eq! { events_after, events_before };

    let enabled: bool = q1! { c, "SELECT enabled FROM world.engine_state WHERE singleton = 1" };
    eq! { enabled, false };

    let rls_tables: Vec<(String, bool)> = rows! { c, "SELECT n.nspname || '.' || c.relname, c.relrowsecurity
        FROM pg_class AS c
        JOIN pg_namespace AS n ON n.oid = c.relnamespace
        WHERE n.nspname || '.' || c.relname IN (
            'world.engine_state', 'memory.friendship_events', 'memory.friendships'
        )
        ORDER BY 1" => |r| (r.get(0), r.get(1)) };
    eq! { rls_tables, [
        ("memory.friendship_events".to_owned(), true),
        ("memory.friendships".to_owned(), true),
        ("world.engine_state".to_owned(), true),
    ] };
}

#[tokio::test]
async fn the_world_tastes_migration_keeps_existing_legacy_taste_rows_and_extends_schema() {
    let (store, c) = store_below(&number_of("_world_tastes.sql")).await;
    batch! { c, "INSERT INTO world.agents (agent_id, model, display_name) VALUES ('alpha', 'test-model', 'Alpha');
    INSERT INTO talk.messages (agent_id, uid, source, content_sha256) VALUES ('alpha', 'j1', 'heart', 'x'), ('alpha', 't1', 'agent', 'x');
    INSERT INTO world.tastes (agent_id, target_kind, label, valence, strength, status, origin)
        VALUES ('alpha', 'method', 'grid sorting', 'like', 0.4, 'active', 'outcome');
    INSERT INTO world.taste_evidence (agent_id, taste_id, journal_uid, message_uids, observed_on, route, sign, weight, note)
        SELECT 'alpha', id, 'j1', ARRAY['t1'], CURRENT_DATE, 'outcome', 1, 0.15, 'legacy' FROM world.tastes;
    INSERT INTO world.taste_events (agent_id, taste_id, reason, changed_by, to_strength)
        SELECT 'alpha', id, 'created', 'review', 0.4 FROM world.tastes;" };
    let before: Value = q1! { c, "SELECT jsonb_build_object(
        'tastes', (SELECT jsonb_agg(jsonb_build_array(agent_id, target_kind, label, status::text, strength)) FROM world.tastes),
        'evidence', (SELECT jsonb_agg(jsonb_build_array(agent_id, journal_uid, weight)) FROM world.taste_evidence),
        'events', (SELECT jsonb_agg(jsonb_build_array(agent_id, reason, changed_by)) FROM world.taste_events)
    )" };

    store.migrate("lina");

    let after: Value = q1! { c, "SELECT jsonb_build_object(
        'tastes', (SELECT jsonb_agg(jsonb_build_array(agent_id, target_kind, label, status::text, strength)) FROM memory.tastes),
        'evidence', (SELECT jsonb_agg(jsonb_build_array(agent_id, journal_uid, weight)) FROM memory.taste_evidence),
        'events', (SELECT jsonb_agg(jsonb_build_array(agent_id, reason, changed_by)) FROM memory.taste_events)
    )" };
    eq! { after, before };
    let modes: (String, bool) = {
        let row = c
            .query_one(
                "SELECT t.entry_mode, e.is_legacy FROM memory.tastes t JOIN memory.taste_evidence e ON e.taste_id = t.id",
                &[],
            )
            .await
            .unwrap();
        (row.get(0), row.get(1))
    };
    eq! { modes, ("legacy".to_owned(), true) };
}

#[tokio::test]
async fn the_visit_reasons_migration_keeps_what_was_counted_and_asks_later_visits_for_a_reason() {
    let (store, c) = store_below(&number_of("_visit_reasons.sql")).await;
    let visit = "world.record_taste_evidence('taste', 'place', label, 'like', 1::smallint, 'conversation:' || day,
        'conversation', day, 'agent_reaction', 'msg:' || day, '1', NULL, NULL, NULL, NULL, 'real', false, '{}', NULL,
        '{}', NULL, NULL)";
    batch! { c, &format!("SET lina.agent_id = 'alpha';
        INSERT INTO world.agents (agent_id, model, display_name) VALUES ('alpha', 'test-model', 'Alpha');
        SELECT v.* FROM (VALUES ('old pier', date '2026-12-01'), ('old pier', '2026-12-02'), ('old pier', '2026-12-03'),
            ('new pier', '2026-12-01'), ('new pier', '2026-12-02')) AS seen(label, day), LATERAL {visit} AS v") };
    let rows = "SELECT jsonb_build_array(
        (SELECT jsonb_agg(to_jsonb(t) - 'turned_after_seq' - 'turned_from' - 'holder' ORDER BY id) FROM world.tastes AS t),
        (SELECT jsonb_agg(to_jsonb(e) - 'is_visit' - 'visit_reason' - 'lacks_only_reason' - 'holder' ORDER BY evidence_seq) FROM world.taste_evidence AS e),
        (SELECT jsonb_agg(to_jsonb(h) - 'holder' ORDER BY event_id) FROM world.taste_events AS h))";
    let before: Value = q1! { c, rows };
    eq! { before[1].as_array().unwrap().len(), 5 };

    store.migrate("lina");

    let after: Value = q1! { c, &now_in_memory(rows) };
    eq! { after, before };
    let visit = "memory.record_taste_evidence('place', label, 'like', 1::smallint, 'conversation:' || day,
        'conversation', day, 'agent_reaction', 'msg:' || day, '1', NULL, NULL, NULL, NULL, 'real', false, '{}', NULL, NULL)";
    // One more visit of the kind that made the first a taste and the second nearly one: it changes neither.
    let later: Vec<(String, i32)> = rows! { c, &format!("SELECT v.status, v.support_episodes
        FROM (VALUES ('new pier', date '2026-12-04'), ('old pier', '2026-12-04')) AS seen(label, day), LATERAL {visit} AS v
        ORDER BY label") => |r| (r.get(0), r.get(1)) };
    eq! { later, [("candidate".to_owned(), 2), ("adopted".to_owned(), 3)] };
}

/// The upgrade that ends withdrawal leaves each row as it stands, also one that was withdrawn before.
#[tokio::test]
async fn the_settled_tastes_migration_keeps_every_world_and_taste_row_and_ends_withdrawal() {
    let (store, c) = store_below(&number_of("_keep_settled_tastes.sql")).await;
    batch! { c, "SET lina.agent_id = 'alpha';
        INSERT INTO world.agents (agent_id, model, display_name)
            VALUES ('alpha', 'test-model', 'Alpha'), ('beta', 'test-model', 'Beta');
        INSERT INTO talk.messages (agent_id, uid, source, role, speaker, content, content_sha256)
            VALUES ('alpha', 'alpha:cited', 'agent', 'assistant', 'agent', 'I like it here.', 'x'),
                ('alpha', 'alpha:gone', 'agent', 'assistant', 'agent', 'I like that too.', 'x');
        SELECT v.* FROM talk.messages AS m, (VALUES (date '2026-12-01'), ('2026-12-02'), ('2026-12-03')) AS seen(day),
            LATERAL world.record_taste_evidence('taste', 'media',
                CASE m.uid WHEN 'alpha:cited' THEN 'quiet jazz' ELSE 'tin kettles' END, 'like', 1::smallint, 'conversation:' || day,
                'conversation', day, 'agent_reaction', 'line of ' || day, m.message_id || ':' || m.xmin, m.message_id, NULL,
                NULL, NULL, 'real', false, '{}', NULL, '{}', 'I like it here.', NULL) AS v;
        SELECT world.commit_event('00000000-0000-0000-0000-000000000001', 'event', '2026-12-01T09:00:00Z', ARRAY['alpha'],
            'rain', NULL, 'Went out.', NULL, '{}', 'external', '{\"alpha\":\"Got wet.\"}');
        SELECT world.commit_event('00000000-0000-0000-0000-000000000002', 'event', '2026-12-02T09:00:00Z', ARRAY['alpha'],
            'sun', NULL, 'Went out again.', NULL, '{}', 'external', '{\"alpha\":\"Got warm.\"}');
        SELECT memory.record_world_interpretation(NULL, 'weather', ARRAY[observation_id], 'It changes.', 'external', now())
            FROM world.observations;
        SELECT world.set_enabled(true, '2026-12-01T00:00:00Z');
        SELECT world.record_private_exchange(NULL, id, '2026-12-03T09:00:00Z', ARRAY['alpha','beta'], 'tea', NULL, 'Had tea.',
                '{\"summary\":\"Had tea.\"}', '{}', 'external', '{\"alpha\":\"Tea with beta.\",\"beta\":\"Tea with alpha.\"}',
                '[{\"agent_id\":\"alpha\",\"peer_agent_id\":\"beta\",\"effect\":\"closer\",\"note\":\"Kind.\"}]')
            FROM (VALUES (uuid '00000000-0000-0000-0000-000000000003'), ('00000000-0000-0000-0000-000000000004')) AS e(id);
        SELECT world.publish_post(NULL, id, 1, 'alpha', 'Tea today.', '2026-12-03T10:00:00Z')
            FROM (VALUES (uuid '00000000-0000-0000-0000-000000000003'), ('00000000-0000-0000-0000-000000000004')) AS e(id);
        SELECT world.withdraw_event('00000000-0000-0000-0000-000000000001', 1, now());
        SELECT world.withdraw_event('00000000-0000-0000-0000-000000000003', 1, now());
        SELECT world.correct_event('00000000-0000-0000-0000-000000000002', 1, '2026-12-02T09:00:00Z', ARRAY['alpha'],
            'cloud', 'Went out later.', NULL, '{}', 'external', '{\"alpha\":\"Got cold.\"}', now());
        UPDATE talk.messages SET forgotten_at = now(), content = '' WHERE uid = 'alpha:gone';" };
    let rows = "SELECT jsonb_build_array(
        (SELECT jsonb_agg(to_jsonb(t) - 'turned_after_seq' - 'turned_from' - 'holder' ORDER BY id) FROM world.tastes AS t),
        (SELECT jsonb_agg(to_jsonb(e) - 'holder' ORDER BY evidence_seq) FROM world.taste_evidence AS e),
        (SELECT jsonb_agg(to_jsonb(h) - 'holder' ORDER BY event_id) FROM world.taste_events AS h),
        (SELECT jsonb_agg(to_jsonb(s) ORDER BY event_id) FROM world.shared_events AS s),
        (SELECT jsonb_agg(to_jsonb(o) ORDER BY observation_id) FROM world.observations AS o),
        (SELECT jsonb_agg(to_jsonb(i) ORDER BY interpretation_id) FROM memory.world_interpretations AS i),
        (SELECT jsonb_agg(to_jsonb(p) ORDER BY post_id) FROM world.posts AS p),
        (SELECT jsonb_agg(to_jsonb(f) - 'holder' ORDER BY agent_id, peer_agent_id) FROM world.friendships AS f),
        (SELECT jsonb_agg(to_jsonb(f) - 'holder' ORDER BY entry_id) FROM world.friendship_events AS f))";
    let before: Value = q1! { c, rows };
    // One of each kind was withdrawn, replaced or sent back under the old rule, and one of each stands.
    let standing: Value = q1! { c, "SELECT jsonb_build_array(
        (SELECT jsonb_agg(label || ' ' || status ORDER BY label) FROM world.tastes),
        (SELECT jsonb_agg(state || ' ' || revision ORDER BY event_id) FROM world.shared_events),
        (SELECT jsonb_agg(DISTINCT state) FROM world.observations),
        (SELECT jsonb_agg(DISTINCT state) FROM world.posts),
        (SELECT jsonb_agg(DISTINCT state) FROM world.friendship_events))" };
    eq! { standing, serde_json::json!([["quiet jazz adopted", "tin kettles candidate"],
    ["withdrawn 2", "active 2", "withdrawn 2", "active 1"], ["active", "superseded", "withdrawn"],
    ["published", "withdrawn"], ["active", "withdrawn"]]) };

    store.migrate("lina");

    let after: Value = q1! { c, &now_in_memory(rows) };
    eq! { after, before };
    let gone = [
        "world.correct_event",
        "world.withdraw_event",
        "world.dependent_events",
        "world.withdraw_observation_friendships",
        "withdraw_taste_message_sources",
        "withdraw_stale_taste_message_revision",
        "withdraw_taste_observation_sources",
        "tastes_on_message_",
        "tastes_on_observation_change",
        "recompute_world_interpretation",
        "withdraw_world_event_interpretations",
    ];
    let callers: Vec<String> = q1! { c, "SELECT ARRAY(SELECT p.oid::regprocedure::text FROM pg_proc AS p, unnest($1::text[]) AS old
    WHERE p.prokind <> 'a' AND strpos(regexp_replace(pg_get_functiondef(p.oid), '--[^\n]*', '', 'g'), old) > 0)", gone.as_slice() };
    eq! { callers, Vec::<String>::new() };
    // The taste rests on that one message. Forgotten, it takes its words along and leaves the taste.
    batch! { c, "UPDATE talk.messages SET forgotten_at = now(), content = '' WHERE uid = 'alpha:cited'" };
    let left: Value = q1! { c, "SELECT jsonb_build_array((SELECT status FROM memory.tastes WHERE label = 'quiet jazz'),
    (SELECT count(*) FROM memory.taste_evidence), (SELECT count(*) FROM memory.taste_evidence WHERE note IS NOT NULL))" };
    eq! { left, serde_json::json!(["adopted", 3, 0]) };
}

#[tokio::test]
async fn the_world_bonds_migration_keeps_existing_world_rows_and_protects_new_tables() {
    let (store, c) = store_below(&number_of("_world_bonds.sql")).await;
    batch! { c, "INSERT INTO world.agents (agent_id, model, display_name) VALUES ('alpha', 'test-model', 'Alpha'), ('beta', 'test-model', 'Beta');" };
    let agents_before: Value =
        q1! { c, "SELECT jsonb_agg(to_jsonb(a) ORDER BY agent_id) FROM world.agents AS a" };

    store.migrate("lina");

    let agents_after: Value = q1! { c, "SELECT jsonb_agg((to_jsonb(a) - 'mood_pace' - 'display_reveal' - 'display_covers' - 'display_slip_sentence' - 'display_rule_source' - 'mood_strength_cap' - 'display_rule_digest' - 'minds_unanswered_first' - 'moods_start_stronger' - 'self_refiner' - 'feeling_rule' - 'feeling_rule_reveal') ORDER BY agent_id) FROM world.agents AS a" };
    eq! { agents_after, agents_before };

    let kinds_count: i64 = q1! { c, "SELECT count(*) FROM memory.bond_kinds" };
    eq! { kinds_count, 19 };

    let rls_tables: Vec<(String, bool)> = rows! { c, "SELECT n.nspname || '.' || c.relname, c.relrowsecurity
        FROM pg_class AS c
        JOIN pg_namespace AS n ON n.oid = c.relnamespace
        WHERE n.nspname || '.' || c.relname IN (
            'memory.bond_events', 'memory.bond_kinds', 'memory.bonds'
        )
        ORDER BY 1" => |r| (r.get(0), r.get(1)) };
    eq! { rls_tables, [
        ("memory.bond_events".to_owned(), true),
        ("memory.bond_kinds".to_owned(), true),
        ("memory.bonds".to_owned(), true),
    ] };
}

#[tokio::test]
async fn the_live_mood_migrations_keep_existing_display_rules_and_bonds() {
    let (store, c) = store_below(&number_of("_world_display_rule_reading.sql")).await;
    batch! { c, "INSERT INTO world.agents (agent_id, model, mood_pace, display_reveal, display_covers, display_rule_source)
        VALUES ('alpha', 'test-model', 'slow', 'some', ARRAY['deny'], 'fixed_rule');
    INSERT INTO world.bonds (agent_id, person_id, affection_step) VALUES ('alpha', 'owner', 'warm');
    INSERT INTO memory.pages (slug, agent_id, type, title, compiled_truth, person)
        VALUES ('person:owner@alpha', 'alpha', 'person', 'owner', 'They cook together.', 'owner');
    INSERT INTO memory.lines (agent_id, page_slug, at, grade, text)
        VALUES ('alpha', 'person:owner@alpha', current_date, 'agent', 'They cooked on Sunday.');" };
    let memory = "SELECT jsonb_build_array((SELECT jsonb_agg(to_jsonb(p)) FROM memory.pages AS p),
        (SELECT jsonb_agg(to_jsonb(l)) FROM memory.lines AS l))";
    let memory_before: Value = q1! { c, memory };
    let agents_before: Value = q1! { c, "SELECT jsonb_agg(to_jsonb(a)) FROM world.agents AS a" };
    let bonds_before: Value =
        q1! { c, "SELECT jsonb_agg(to_jsonb(b) - 'holder') FROM world.bonds AS b" };

    store.migrate("lina");

    let agents_after: Value = q1! { c, "SELECT jsonb_agg(to_jsonb(a) - 'mood_strength_cap' - 'display_rule_digest' - 'minds_unanswered_first' - 'moods_start_stronger' - 'self_refiner' - 'feeling_rule' - 'feeling_rule_reveal') FROM world.agents AS a" };
    let bonds_after: Value =
        q1! { c, "SELECT jsonb_agg(to_jsonb(b) - 'holder') FROM memory.bonds AS b" };
    let memory_after: Value = q1! { c, memory };
    eq! { agents_after, agents_before };
    eq! { bonds_after, bonds_before };
    eq! { memory_after, memory_before };
    let policies: Vec<String> = rows! { c, "SELECT p.polname::text FROM pg_policy AS p JOIN pg_class AS r ON r.oid = p.polrelid
        WHERE r.oid = 'memory.relationship_lines'::regclass AND r.relrowsecurity AND r.relforcerowsecurity
            AND p.polname IN ('lina_agent_rows', 'lina_holder_select') ORDER BY 1" };
    eq! { policies, ["lina_agent_rows", "lina_holder_select"] };
}

#[tokio::test]
async fn the_note_facts_migration_keeps_existing_inner_notes_and_gives_them_neither_fact() {
    let (store, c) = store_below(&number_of("_memory_inner_note_facts.sql")).await;
    batch! { c, "INSERT INTO world.agents (agent_id, model) VALUES ('alpha', 'test-model');
    INSERT INTO memory.inner_notes (agent_id, source_kind, source_timer_key, felt, plain_unsaid, held)
        VALUES ('alpha', 'timer', 'earlier', 'a little left out', 'I wanted to come along', 'the trip');" };
    let before: Value = q1! { c, "SELECT jsonb_agg(to_jsonb(n)) FROM memory.inner_notes AS n" };

    store.migrate("lina");

    let after: Value = q1! { c, "SELECT jsonb_agg(to_jsonb(n) - 'heavy_news' - 'reluctance') FROM memory.inner_notes AS n" };
    eq! { after, before };
    let facts: Vec<bool> = rows! { c, "SELECT heavy_news OR reluctance FROM memory.inner_notes" };
    eq! { facts, [false] };
}

#[tokio::test]
async fn the_unanswered_first_message_migration_keeps_readings_and_events_and_lets_nobody_mind_it()
{
    let (store, c) = store_below(&number_of("_world_unanswered_first_message.sql")).await;
    batch! { c, "INSERT INTO world.agents (agent_id, model, mood_pace, display_reveal, display_covers, display_rule_source,
            mood_strength_cap, display_rule_digest)
        VALUES ('alpha', 'test-model', 'slow', 'some', ARRAY['deny'], 'persona', 'mild', repeat('0', 64));
    INSERT INTO world.bonds (agent_id, person_id, affection_step, mood_name, mood_strength, mood_about)
        VALUES ('alpha', 'owner', 'warm', 'hurt', 'mild', 'sharp remark');
    INSERT INTO world.bond_events (agent_id, kind, direction, source_origin, episode_key, observed_on, occurred_at)
        VALUES ('alpha', 'no_answer', 'none', 'record_fact', 'question', '2026-12-01', '2026-12-01T10:00:00Z');" };
    let rows = "SELECT jsonb_build_array((SELECT jsonb_agg(to_jsonb(a) - 'minds_unanswered_first' - 'moods_start_stronger' - 'self_refiner' - 'feeling_rule' - 'feeling_rule_reveal') FROM world.agents AS a),
        (SELECT jsonb_agg(to_jsonb(b) - 'holder') FROM world.bonds AS b), (SELECT jsonb_agg(to_jsonb(e) - 'strength_raised' - 'holder') FROM world.bond_events AS e),
        (SELECT jsonb_agg(to_jsonb(k) - 'recovery_pace_days' ORDER BY kind) FROM world.bond_kinds AS k
         WHERE kind NOT IN ('first_message_unanswered', 'misreading_cleared', 'absence_after_first_message')))";
    let before: Value = q1! { c, rows };

    store.migrate("lina");

    let after: Value = q1! { c, &now_in_memory(rows) };
    eq! { after, before };
    let changed: bool = q1! { c, "SELECT minds_unanswered_first OR moods_start_stronger
    OR EXISTS (SELECT 1 FROM memory.bond_events WHERE strength_raised) FROM world.agents" };
    eq! { changed, false };
}

#[tokio::test]
async fn the_kept_bonds_migration_keeps_every_row_and_lets_an_old_event_outlive_its_message() {
    let (store, c) = store_below(&number_of("_world_bonds_outlive_their_source.sql")).await;
    batch! { c, "INSERT INTO world.agents (agent_id, model) VALUES ('alpha', 'test-model');
    INSERT INTO talk.conversations (conversation_id, agent_id, kind, system_prompt)
        VALUES ('00000000-0000-0000-0000-000000000c84', 'alpha', 'app', 'Prompt');
    INSERT INTO talk.turns (turn_id, agent_id, conversation_id, state, model, reasoning_effort)
        VALUES ('00000000-0000-0000-0000-000000000d84', 'alpha', '00000000-0000-0000-0000-000000000c84', 'complete', 'test-model', 'medium');
    INSERT INTO talk.messages (uid, source, agent_id, session_id, role, speaker, grade, scope, content, content_sha256, ts, turn_id)
        VALUES ('m84', 'agent', 'alpha', 's', 'user', 'owner', 'owner', 'agent', 'You ruined the whole plan.', 'x84', now(), '00000000-0000-0000-0000-000000000d84');
    INSERT INTO world.bonds (agent_id, mood_name, mood_strength, mood_about) VALUES ('alpha', 'hurt', 'strong', 'ruined the whole plan by accident');
    INSERT INTO world.bond_events (agent_id, kind, direction, source_origin, episode_key, observed_on, occurred_at, message_id, state, withdrawn_at)
        SELECT 'alpha', 'rough_words', 'down', 'deriver_reading', k.episode, '2026-12-01', '2026-12-01T10:00:00Z', m.message_id, k.state, k.at
        FROM talk.messages AS m, (VALUES ('taken back before', 'withdrawn', now()), ('kept', 'active', NULL)) AS k (episode, state, at);" };
    let events =
        "SELECT jsonb_agg(to_jsonb(e) - 'holder' ORDER BY episode_key) FROM world.bond_events AS e";
    let events_before: Value = q1! { c, events };
    let bonds = "SELECT jsonb_agg(to_jsonb(b) - 'holder') FROM world.bonds AS b";
    let bonds_before: Value = q1! { c, bonds };

    store.migrate("lina");

    let bonds_after: Value = q1! { c, &now_in_memory(bonds) };
    eq! { bonds_after, bonds_before };
    batch! { c, "DELETE FROM talk.messages WHERE uid = 'm84'" };
    let events_after: Value = q1! { c, &now_in_memory(events) };
    eq! { events_after, events_before };
    let held: (String, String) = c
        .query_one("SELECT mood_name, mood_about FROM memory.bonds", &[])
        .await
        .map(|r| (r.get(0), r.get(1)))
        .unwrap();
    eq! { held, ("hurt".to_owned(), "by accident".to_owned()) };
}

#[tokio::test]
async fn the_kept_notes_migration_keeps_every_row_and_lets_an_old_note_outlive_its_message() {
    let (store, c) = store_below(&number_of("_memory_inner_notes_outlive_their_source.sql")).await;
    batch! { c, "INSERT INTO world.agents (agent_id, model) VALUES ('alpha', 'test-model');
    INSERT INTO talk.messages (uid, source, agent_id, session_id, role, speaker, grade, scope, content, content_sha256, ts)
        VALUES ('m85', 'agent', 'alpha', 's', 'user', 'owner', 'owner', 'agent', 'You ruined the whole plan.', 'x85', now());
    INSERT INTO memory.inner_notes (agent_id, person_id, holder, source_kind, source_message_id, source_revision, felt, plain_unsaid, held, state, withdrawn_at)
        SELECT 'alpha', 'owner', 'owner', 'message', m.message_id, 'r', k.felt, k.unsaid, k.held, k.state, k.at
        FROM talk.messages AS m, (VALUES
            ('', '', '', 'withdrawn', now()),
            ('ruined the whole plan', 'I tried my best', 'you ruined the whole plan by accident', 'held', NULL)
        ) AS k (felt, unsaid, held, state, at);
    INSERT INTO memory.inner_notes (agent_id, person_id, holder, source_kind, source_timer_key, felt, plain_unsaid, held, state, let_go,
        released_at, admitted_at, admitted_turn_id, admission_claim_token, admission_claim_turn_id, admission_claimed_at)
        SELECT 'alpha', 'owner', 'owner', 'timer', k.key, 'ruined the whole plan', 'I tried my best', 'you ruined the whole plan by accident',
            k.state, k.state = 'released', k.released, k.admitted, k.reply, k.claim, k.claim, k.claimed
        FROM (VALUES
            ('let-go', 'released', now(), NULL::timestamptz, NULL::uuid, NULL::uuid, NULL::timestamptz),
            ('said', 'admitted', NULL, now(), gen_random_uuid(), NULL, NULL),
            ('claimed', 'held', NULL, NULL, NULL, gen_random_uuid(), now())
        ) AS k (key, state, released, admitted, reply, claim, claimed);" };
    // Admitted, held, held and claimed, released, withdrawn.
    let notes = "SELECT jsonb_agg(to_jsonb(n) - 'heavy_news' - 'reluctance' ORDER BY state, source_kind) FROM memory.inner_notes AS n";
    let before: Value = q1! { c, notes };

    store.migrate("lina");

    let after: Value = q1! { c, notes };
    eq! { after, before };
    batch! { c, "DELETE FROM talk.messages WHERE uid = 'm85'" };
    let mut expected = before;
    for note in &mut expected.as_array_mut().unwrap()[..4] {
        note["felt"] = "".into();
        note["held"] = "by accident".into();
        note["revision"] = 2.into();
    }
    let gone: Value = q1! { c, notes };
    eq! { gone, expected };
}

#[tokio::test]
async fn the_misreading_migration_adds_two_kinds_and_moves_no_recorded_state() {
    let (store, c) = store_below(&number_of("_world_misreading_and_counted_silence.sql")).await;
    batch! { c, "SELECT world.set_enabled(true, '2000-01-01T00:00:00Z');
    INSERT INTO world.agents (agent_id, model) VALUES ('alpha', 'test-model');
    INSERT INTO world.bonds (agent_id, person_id, affection_step, mood_name, mood_strength, mood_about)
        VALUES ('alpha', 'owner', 'warm', 'hurt', 'mild', 'sharp remark');
    INSERT INTO world.bond_events (agent_id, kind, direction, source_origin, episode_key, observed_on, occurred_at)
        VALUES ('alpha', 'long_absence', 'down', 'record_fact', 'absence:1', '2026-12-01', '2026-12-01T10:00:00Z');" };
    let rows =
        "SELECT jsonb_build_array((SELECT jsonb_agg(to_jsonb(b) - 'holder') FROM world.bonds AS b),
        (SELECT jsonb_agg(to_jsonb(e) - 'holder') FROM world.bond_events AS e),
        (SELECT jsonb_agg(to_jsonb(k) ORDER BY kind) FROM world.bond_kinds AS k
         WHERE kind NOT IN ('misreading_cleared', 'absence_after_first_message')))";
    let before: Value = q1! { c, rows };

    store.migrate("lina");

    let after: Value = q1! { c, &now_in_memory(rows) };
    eq! { after, before };
}

#[tokio::test]
async fn the_memory_holder_isolation_migration_preserves_existing_rows_and_isolates_holders() {
    let (store, c) = store_below(&number_of("_memory_holder_isolation.sql")).await;
    batch! { c, &format!("
        INSERT INTO world.agents (agent_id, model) VALUES ('alpha', 'test-model');
        INSERT INTO talk.conversations (conversation_id, agent_id, kind, system_prompt)
            VALUES ('00000000-0000-0000-0000-000000000144', 'alpha', 'app', 'prompt');
        INSERT INTO talk.messages (uid, source, agent_id, scope, role, speaker, grade, content, content_sha256)
            VALUES ('alpha:keep', 'agent', 'alpha', 'agent', 'user', 'owner', 'owner', 'kept message', 'x');
        INSERT INTO memory.pages (slug, agent_id, type, title, compiled_truth)
            VALUES ('kept-page', '*', 'concept', 'Kept Page', 'Kept truth');
        INSERT INTO memory.lines (agent_id, page_slug, at, grade, text)
            VALUES ('*', 'kept-page', current_date, 'owner', 'kept line');
        INSERT INTO memory.line_sources (line_id, message_id, agent_id)
            SELECT l.line_id, m.message_id, '*' FROM memory.lines AS l, talk.messages AS m;
        INSERT INTO memory.summaries (agent_id, conversation_id, depth, from_turn, to_turn, text)
            VALUES ('alpha', '00000000-0000-0000-0000-000000000144', 0, 1, 1, 'kept summary');
        INSERT INTO memory.summary_inputs (summary_id, ordinal, agent_id, holder, source_kind, source_id, revision)
            SELECT s.summary_id, 0, 'alpha', 'owner', 'message', m.message_id::text, m.message_id::text || ':1'
            FROM memory.summaries AS s, talk.messages AS m;
        INSERT INTO memory.embeddings (kind, item_id, agent_id, model, dim, embedding)
            SELECT 'msg', message_id, 'alpha', 'm', 1024, {VECTOR} FROM talk.messages;
        INSERT INTO memory.standing_rules (rule_id, version, kind, scope, agent_id, statement, source_uid, said_at, recorded_by, status)
            VALUES (gen_random_uuid(), 1, 'conduct', 'all', '*', 'Keep data safe.', 'alpha:keep', now(), 'agent:alpha', 'active');
    ") };
    let pages_before: Value = q1! { c, "SELECT jsonb_agg(to_jsonb(p)) FROM memory.pages AS p" };
    let lines_before: Value = q1! { c, "SELECT jsonb_agg(to_jsonb(l)) FROM memory.lines AS l" };
    let msgs_before: Value = q1! { c, "SELECT jsonb_agg(to_jsonb(m)) FROM talk.messages AS m" };
    let sums_before: Value = q1! { c, "SELECT jsonb_agg(to_jsonb(s)) FROM memory.summaries AS s" };

    store.migrate("lina");

    let pages_after: Vec<Value> = rows! { c, "SELECT to_jsonb(p) FROM memory.pages AS p" };
    let lines_after: Vec<Value> = rows! { c, "SELECT to_jsonb(l) FROM memory.lines AS l" };
    let msgs_after: Vec<Value> = rows! { c, "SELECT to_jsonb(m) FROM talk.messages AS m" };
    let sums_after: Vec<Value> = rows! { c, "SELECT to_jsonb(s) FROM memory.summaries AS s" };
    eq! { Value::Array(kept_columns(pages_before.as_array().unwrap(), pages_after)), pages_before };
    eq! { Value::Array(kept_columns(lines_before.as_array().unwrap(), lines_after)), lines_before };
    eq! { Value::Array(kept_columns(msgs_before.as_array().unwrap(), msgs_after)), msgs_before };
    eq! { Value::Array(kept_columns(sums_before.as_array().unwrap(), sums_after)), sums_before };

    let holders: Vec<String> = rows! { c, "
        SELECT holder FROM memory.pages
        UNION ALL SELECT holder FROM memory.lines
        UNION ALL SELECT holder FROM memory.line_sources
        UNION ALL SELECT holder FROM memory.summaries
        UNION ALL SELECT holder FROM memory.summary_inputs
        UNION ALL SELECT holder FROM memory.embeddings
        UNION ALL SELECT holder FROM memory.standing_rules
        UNION ALL SELECT holder FROM talk.conversations
        UNION ALL SELECT holder FROM talk.messages" };
    assert!(holders.iter().all(|h| h == "owner"), "{holders:?}");
}

#[tokio::test]
async fn the_act_attempts_history_migration_backfills_existing_acts_and_preserves_retry_uncertainty()
 {
    let (store, c) = store_below(&number_of("_goals_act_history.sql")).await;
    batch! { c, "INSERT INTO world.agents (agent_id, model) VALUES ('alpha', 'test-model');
    INSERT INTO talk.conversations (conversation_id, agent_id, kind, system_prompt) VALUES
        ('00000000-0000-0000-0000-0000000000c1', 'alpha', 'goal', 'You drive one goal.');
    INSERT INTO goals.goals (goal_id, agent, conversation_id, title, direction) VALUES
        ('00000000-0000-0000-0000-0000000000a1', 'alpha', '00000000-0000-0000-0000-0000000000c1', 'Chairs', 'd');
    INSERT INTO goals.tasks (task_id, goal_id, n, title, done_when, kind, brief, tool, state, state_why) VALUES
        ('00000000-0000-0000-0000-000000000b01', '00000000-0000-0000-0000-0000000000a1', 1, 'Pay', 'w', 'other', 'b', 'lina-engine', 'planned', '');
    INSERT INTO goals.runs (run_id, task_id, attempt, brief, started_by, tool, state, claim_generation) VALUES
        ('00000000-0000-0000-0000-000000000d01', '00000000-0000-0000-0000-000000000b01', 1, 'b', 'plan', 'lina-engine', 'queued', 7);
    INSERT INTO goals.acts (act_id, task_id, run_id, key, kind, summary, floor, state, result, read_at, attempt) VALUES
        ('00000000-0000-0000-0000-000000000e01', '00000000-0000-0000-0000-000000000b01', '00000000-0000-0000-0000-000000000d01',
            repeat('1', 64), 'payment', 'Retry unknown', true, 'failed', 'the person said to do it again', now(), 1),
        ('00000000-0000-0000-0000-000000000e02', '00000000-0000-0000-0000-000000000b01', '00000000-0000-0000-0000-000000000d01',
            repeat('2', 64), 'mail_send', 'Owner confirmed', true, 'done', 'the person said it was done', now(), 2),
        ('00000000-0000-0000-0000-000000000e03', '00000000-0000-0000-0000-000000000b01', '00000000-0000-0000-0000-000000000d01',
            repeat('3', 64), 'comment_post', 'Receiver proved', false, 'done', 'the core read that it took effect', now(), 1);" };

    store.migrate("lina");

    let acts: Vec<(String, Option<String>, i32)> = rows! { c,
        "SELECT state, outcome_source, read_count FROM goals.acts ORDER BY act_id"
        => |r| (r.get(0), r.get(1), r.get(2))
    };
    eq! { acts, [
        ("failed".to_owned(), Some("retry_request".to_owned()), 1),
        ("done".to_owned(), Some("owner_confirmation".to_owned()), 1),
        ("done".to_owned(), Some("receiver_proof".to_owned()), 1),
    ] };

    type HistoryRow = (
        i32,
        i64,
        String,
        Option<String>,
        Option<String>,
        Option<String>,
    );
    let history: Vec<HistoryRow> = rows! { c,
        "SELECT attempt, claim_generation, state, outcome_source, decision, retry_requested_by
         FROM goals.act_attempts ORDER BY act_id, attempt"
        => |r| (r.get(0), r.get(1), r.get(2), r.get(3), r.get(4), r.get(5))
    };
    eq! { history, [
        (1, 7, "outcome_unknown".to_owned(), None, Some("retry_requested_by_person".to_owned()), Some("person".to_owned())),
        (2, 7, "done".to_owned(), Some("owner_confirmation".to_owned()), Some("confirmed_done_by_person".to_owned()), None),
        (1, 7, "done".to_owned(), Some("receiver_proof".to_owned()), None, None),
    ] };
}

#[tokio::test]
async fn the_routines_monitor_followup_migration_keeps_existing_rows_and_enforces_shapes() {
    let (store, c) = store_below(&number_of("_routines_monitor_followup.sql")).await;
    let conv_id = Uuid::new_v4();
    let routine_id = Uuid::new_v4();
    let turn_id = Uuid::new_v4();
    batch! { c, &format!("
        INSERT INTO world.agents (agent_id, model, display_name) VALUES ('alpha', 'test-model', 'Alpha');
        INSERT INTO talk.conversations (conversation_id, agent_id, kind, system_prompt)
            VALUES ('{conv_id}', 'alpha', 'app', 'You are alpha.');
        INSERT INTO public.routines (routine_id, keeper, conversation_id, name, cron, zone, prompt, state, next_due)
            VALUES ('{routine_id}', 'alpha', '{conv_id}', 'daily', '0 8 * * *', 'UTC', 'Report.', 'on', '2030-01-01T08:00:00Z');
        INSERT INTO public.fires (routine_id, slot, missed, turn_id, fired_at, dispatch, routine_revision)
            VALUES ('{routine_id}', '2030-01-01T08:00:00Z', 0, '{turn_id}', '2030-01-01T08:00:00Z', 'ended', 1);
    ") };

    store.migrate("lina");

    let r = c
        .query_one(
            "SELECT kind, state, cron FROM public.routines WHERE routine_id = $1",
            &[&routine_id],
        )
        .await
        .unwrap();
    let (kind, state, cron): (String, String, Option<String>) = (r.get(0), r.get(1), r.get(2));
    eq! { (kind.as_str(), state.as_str(), cron.as_deref()), ("routine", "on", Some("0 8 * * *")) };
    let fire_count: i64 =
        q1! { c, "SELECT count(*) FROM public.fires WHERE routine_id = $1", routine_id };
    eq! { fire_count, 1 };

    let bad_monitor = c
        .execute(
            "INSERT INTO public.routines (routine_id, keeper, conversation_id, name, kind, cron, zone, prompt, state, next_due)
             VALUES ($1, 'alpha', $2, 'bad-mon', 'monitor', '0 * * * *', 'UTC', 'Check', 'watching', '2030-01-01T09:00:00Z')",
            &[&Uuid::new_v4(), &conv_id],
        )
        .await;
    assert!(
        bad_monitor.is_err(),
        "monitor without condition/deadline must fail check"
    );

    let bad_followup = c
        .execute(
            "INSERT INTO public.routines (routine_id, keeper, conversation_id, name, kind, cron, zone, prompt, state, next_due)
             VALUES ($1, 'alpha', $2, 'bad-fu', 'follow_up', '0 * * * *', 'UTC', 'Look', 'waiting', '2030-01-01T09:00:00Z')",
            &[&Uuid::new_v4(), &conv_id],
        )
        .await;
    assert!(bad_followup.is_err(), "follow_up with cron must fail check");
}

#[tokio::test]
async fn the_summary_reads_migration_keeps_existing_receipts_and_accepts_summary_rows() {
    let (store, c) = store_below(&number_of("_summary_reads.sql")).await;
    batch! { c, "INSERT INTO world.agents (agent_id, model) VALUES ('alpha', 'test-model');
    INSERT INTO talk.conversations (conversation_id, agent_id, kind, system_prompt)
        VALUES ('00000000-0000-0000-0000-000000000c55', 'alpha', 'app', 'Prompt');
    INSERT INTO talk.turns (turn_id, agent_id, conversation_id, state, model, reasoning_effort)
        VALUES ('00000000-0000-0000-0000-000000000d55', 'alpha', '00000000-0000-0000-0000-000000000c55', 'complete', 'test-model', 'medium');
    INSERT INTO talk.messages (uid, source, agent_id, session_id, role, speaker, grade, scope, content, content_sha256, ts, turn_id)
        VALUES ('m55', 'agent', 'alpha', 's', 'user', 'owner', 'owner', 'agent', 'Kept text.', 'x55', now(), '00000000-0000-0000-0000-000000000d55');
    INSERT INTO memory.reads (agent_id, turn_id, via, skill, skill_version)
        VALUES ('alpha', '00000000-0000-0000-0000-000000000d55', 'skill', 'notes', 'v1');
    INSERT INTO memory.summaries (agent_id, conversation_id, depth, from_turn, to_turn, text)
        VALUES ('alpha', '00000000-0000-0000-0000-000000000c55', 0, 1, 1, 'Summary text.');" };
    let reads_before: Value =
        q1! { c, "SELECT jsonb_agg(to_jsonb(r) ORDER BY via) FROM memory.reads AS r" };

    store.migrate("lina");

    let kept_skill: Value = q1! { c, "SELECT jsonb_agg(to_jsonb(r) - ARRAY['summary_id', 'finding_id', 'finding_version', 'finding_spans']) FROM memory.reads AS r WHERE via = 'skill' AND finding_id IS NULL AND finding_version IS NULL AND finding_spans IS NULL" };
    eq! { kept_skill, reads_before };
    batch! { c, "INSERT INTO memory.reads (agent_id, turn_id, via, summary_id)
        SELECT 'alpha', '00000000-0000-0000-0000-000000000d55', 'summary', summary_id
        FROM memory.summaries;" };
    let total: i64 = q1! { c, "SELECT count(*) FROM memory.reads" };
    eq! { total, 2 };
}

#[tokio::test]
async fn the_private_work_kits_migration_keeps_existing_runs_as_bundled() {
    let (store, c) = store_below(&number_of("_private_work_kits.sql")).await;
    batch! { c, "INSERT INTO world.agents (agent_id, model) VALUES ('alpha', 'test-model');
    INSERT INTO talk.conversations (conversation_id, agent_id, kind, system_prompt)
        VALUES ('00000000-0000-0000-0000-000000001183', 'alpha', 'goal', 'Goal');
    INSERT INTO goals.goals (goal_id, agent, conversation_id, title, direction)
        VALUES ('00000000-0000-0000-0000-000000001184', 'alpha', '00000000-0000-0000-0000-000000001183', 'Existing', 'Keep');
    INSERT INTO goals.tasks (task_id, goal_id, n, title, done_when, kind, brief)
        VALUES ('00000000-0000-0000-0000-000000001185', '00000000-0000-0000-0000-000000001184', 1, 'Task', 'Done', 'other', 'Run');
    INSERT INTO goals.runs (run_id, task_id, attempt, brief, started_by, state)
        VALUES ('00000000-0000-0000-0000-000000001186', '00000000-0000-0000-0000-000000001185', 1, 'Run', 'plan', 'queued');" };

    store.migrate("lina");

    let row = c
        .query_one(
            "SELECT kit_origin, private_kit_id, private_kit_version, private_kit_hash
             FROM goals.runs WHERE run_id = '00000000-0000-0000-0000-000000001186'",
            &[],
        )
        .await
        .unwrap();
    let origin: String = row.get(0);
    let kit_id: Option<Uuid> = row.get(1);
    let version: Option<i32> = row.get(2);
    let hash: Option<String> = row.get(3);
    eq! { (origin.as_str(), kit_id, version, hash), ("bundled", None, None, None) };
}

#[tokio::test]
async fn the_memory_inner_notes_migration_preserves_existing_rows_and_forces_rls() {
    let (store, c) = store_below(&number_of("_memory_inner_notes.sql")).await;
    batch! { c, "INSERT INTO world.agents (agent_id, model) VALUES ('alpha', 'test-model');
    INSERT INTO talk.conversations (conversation_id, agent_id, kind, system_prompt)
        VALUES ('00000000-0000-0000-0000-000000000c70', 'alpha', 'app', 'Prompt');
    INSERT INTO talk.turns (turn_id, agent_id, conversation_id, state, model, reasoning_effort)
        VALUES ('00000000-0000-0000-0000-000000000d70', 'alpha', '00000000-0000-0000-0000-000000000c70', 'complete', 'test-model', 'medium');
    INSERT INTO talk.messages (uid, source, agent_id, session_id, role, speaker, grade, scope, content, content_sha256, ts, turn_id)
        VALUES ('m70', 'agent', 'alpha', 's', 'user', 'owner', 'owner', 'agent', 'Kept message.', 'x70', now(), '00000000-0000-0000-0000-000000000d70');" };
    let msg_before: Value = q1! { c, "SELECT jsonb_agg(to_jsonb(m)) FROM talk.messages AS m" };
    let agents_before: Value = q1! { c, "SELECT jsonb_agg(to_jsonb(a)) FROM world.agents AS a" };

    store.migrate("lina");

    let msg_after: Value = q1! { c, "SELECT jsonb_agg(to_jsonb(m)) FROM talk.messages AS m" };
    let agents_after: Value = q1! { c, "SELECT jsonb_agg(to_jsonb(a) - 'mood_strength_cap' - 'display_rule_digest' - 'minds_unanswered_first' - 'moods_start_stronger' - 'self_refiner' - 'feeling_rule' - 'feeling_rule_reveal') FROM world.agents AS a" };
    eq! { msg_after, msg_before };
    eq! { agents_after, agents_before };
    let (rls, forced): (bool, bool) = c
        .query_one(
            "SELECT relrowsecurity, relforcerowsecurity
             FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace
             WHERE n.nspname = 'memory' AND c.relname = 'inner_notes'",
            &[],
        )
        .await
        .map(|r| (r.get(0), r.get(1)))
        .unwrap();
    eq! { (rls, forced), (true, true) };
}

#[tokio::test]
async fn the_goals_request_ledger_migration_backfills_end_reasons_and_last_report_at() {
    let (store, c) = store_below(&number_of("_goals_request_ledger.sql")).await;
    let conv_1 = Uuid::new_v4();
    let conv_2 = Uuid::new_v4();
    let conv_3 = Uuid::new_v4();
    let g_agent = Uuid::new_v4();
    let g_person = Uuid::new_v4();
    let g_open = Uuid::new_v4();
    let t_id = Uuid::new_v4();
    let r_act = Uuid::new_v4();
    let r_end = Uuid::new_v4();
    batch! { c, &format!("
        INSERT INTO world.agents (agent_id, model) VALUES ('alpha', 'test-model');
        INSERT INTO talk.conversations (conversation_id, agent_id, kind, system_prompt) VALUES
            ('{conv_1}', 'alpha', 'goal', 'Prompt'),
            ('{conv_2}', 'alpha', 'goal', 'Prompt'),
            ('{conv_3}', 'alpha', 'goal', 'Prompt');
        INSERT INTO goals.goals (goal_id, agent, conversation_id, title, direction, state, state_why) VALUES
            ('{g_agent}', 'alpha', '{conv_1}', 'Agent done', 'd', 'done', ''),
            ('{g_person}', 'alpha', '{conv_2}', 'Person done', 'd', 'done', 'person'),
            ('{g_open}', 'alpha', '{conv_3}', 'Open goal', 'd', 'open', '');
        INSERT INTO goals.tasks (task_id, goal_id, n, title, done_when, kind, brief)
            VALUES ('{t_id}', '{g_open}', 1, 'Task', 'ok', 'other', 'do it');
        INSERT INTO goals.runs (run_id, task_id, attempt, brief, started_by, state, verified_by, activity_at) VALUES
            ('{r_act}', '{t_id}', 1, 'b', 'plan', 'rejected', 'core', '2026-12-01T10:00:00Z'),
            ('{r_end}', '{t_id}', 2, 'b', 'plan', 'checking', NULL, '2026-12-01T09:00:00Z');
        INSERT INTO goals.end_reports (run_id, node_id, claim, generation, digest, state, registered_at)
            VALUES ('{r_end}', gen_random_uuid(), gen_random_uuid(), 1, 'd', 'recorded', '2026-12-01T11:30:00Z');
    ") };

    store.migrate("lina");

    let reasons: Vec<(Uuid, Option<String>)> = rows! { c,
        "SELECT goal_id, end_reason FROM goals.goals WHERE goal_id = ANY($1) ORDER BY title",
        vec![g_agent, g_person, g_open] => |r| (r.get(0), r.get(1))
    };
    eq! {
        reasons,
        vec![
            (g_agent, Some("completed".to_owned())),
            (g_open, None),
            (g_person, Some("person_ended".to_owned())),
        ]
    };
    let reports: Vec<(Uuid, String)> = rows! { c,
        "SELECT run_id, to_char(last_report_at AT TIME ZONE 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS\"Z\"')
         FROM goals.runs WHERE run_id = ANY($1) ORDER BY attempt",
        vec![r_act, r_end] => |r| (r.get(0), r.get(1))
    };
    eq! {
        reports,
        vec![
            (r_act, "2026-12-01T10:00:00Z".to_owned()),
            (r_end, "2026-12-01T11:30:00Z".to_owned()),
        ]
    };
}

#[tokio::test]
async fn the_goals_task_deadlines_migration_keeps_existing_rows_and_extends_follow_up_targets() {
    let (store, c) = store_below(&number_of("_goals_task_deadlines.sql")).await;
    let conv_id = Uuid::new_v4();
    let goal_id = Uuid::new_v4();
    let task_id = Uuid::new_v4();
    let routine_id = Uuid::new_v4();
    batch! { c, &format!("
        INSERT INTO world.agents (agent_id, model, display_name) VALUES ('alpha', 'test-model', 'Alpha');
        INSERT INTO talk.conversations (conversation_id, agent_id, kind, system_prompt)
            VALUES ('{conv_id}', 'alpha', 'goal', 'You are alpha.');
        INSERT INTO goals.goals (goal_id, agent, conversation_id, title, direction, state)
            VALUES ('{goal_id}', 'alpha', '{conv_id}', 'Album launch', 'Ship it', 'open');
        INSERT INTO goals.tasks (task_id, goal_id, n, title, done_when, kind, brief)
            VALUES ('{task_id}', '{goal_id}', 1, 'Prepare master', 'Master ready', 'other', 'Do it');
        INSERT INTO public.routines (routine_id, keeper, conversation_id, name, kind, zone, prompt, state, next_due, follow_up_target_kind, follow_up_target_id)
            VALUES ('{routine_id}', 'alpha', '{conv_id}', 'goal-check', 'follow_up', 'UTC', 'Check goal', 'waiting', '2030-01-15T09:00:00Z', 'goal', '{goal_id}');
    ") };

    store.migrate("lina");

    let existing: (String, Option<String>) = c
        .query_one(
            "SELECT kind, due::text FROM goals.items WHERE item_id = $1",
            &[&task_id],
        )
        .await
        .map(|r| (r.get(0), r.get(1)))
        .unwrap();
    eq! { existing, ("task".to_owned(), None) };
    let kept_fu: (String, String) = c
        .query_one(
            "SELECT state, follow_up_target_kind FROM public.routines WHERE routine_id = $1",
            &[&routine_id],
        )
        .await
        .map(|r| (r.get(0), r.get(1)))
        .unwrap();
    eq! { kept_fu, ("waiting".to_owned(), "goal".to_owned()) };

    let task_fu = Uuid::new_v4();
    let milestone_id = Uuid::new_v4();
    batch! { c, &format!("
        INSERT INTO public.routines (routine_id, keeper, conversation_id, name, kind, zone, prompt, state, next_due, follow_up_target_kind, follow_up_target_id)
            VALUES ('{task_fu}', 'alpha', '{conv_id}', 'task-check', 'follow_up', 'Asia/Seoul', 'Check task', 'waiting', '2030-01-15T00:00:00Z', 'task', '{task_id}');
        INSERT INTO goals.task_deadlines (task_id, milestone_id, due_date, zone, lead, reminder_lead, reminder_at, follow_up_id, edit_origin)
            VALUES ('{task_id}', '{milestone_id}', '2030-01-16', 'Asia/Seoul', '2 days', '1 day', '09:00:00', '{task_fu}', 'agent');
    ") };
    let due_after: String =
        q1! { c, "SELECT due::text FROM goals.items WHERE item_id = $1", task_id };
    eq! { due_after, "2030-01-16" };
    let due_col_type: String = q1! {
        c,
        "SELECT data_type FROM information_schema.columns WHERE table_schema = 'goals' AND table_name = 'items' AND column_name = 'due'"
    };
    eq! { due_col_type, "date" };
}

#[tokio::test]
async fn the_handoff_work_obligations_migration_preserves_rows_and_tracks_uncertainty() {
    let (store, c) = store_below(&number_of("_handoff_work_obligations.sql")).await;
    let conv_a = Uuid::new_v4();
    let goal_id = Uuid::new_v4();
    let task_open = Uuid::new_v4();
    let task_dropped = Uuid::new_v4();
    let run_id = Uuid::new_v4();
    let act_id = Uuid::new_v4();
    let todo_id = Uuid::new_v4();
    batch! { c, &format!("
        INSERT INTO world.agents (agent_id, model) VALUES ('alpha', 'test-model'), ('beta', 'test-model');
        INSERT INTO talk.conversations (conversation_id, agent_id, kind, system_prompt)
            VALUES ('{conv_a}', 'alpha', 'goal', 'Prompt');
        INSERT INTO goals.goals (goal_id, agent, conversation_id, title, direction)
            VALUES ('{goal_id}', 'alpha', '{conv_a}', 'Snack table', 'Plan it');
        INSERT INTO goals.tasks (task_id, goal_id, n, title, done_when, kind, brief, tool, state, state_why) VALUES
            ('{task_open}', '{goal_id}', 1, 'Notify room', 'Sent', 'other', 'b', 'claude', 'planned', ''),
            ('{task_dropped}', '{goal_id}', 2, 'Old check', 'Done', 'other', 'b', 'claude', 'dropped', 'private drop reason');
        INSERT INTO goals.runs (run_id, task_id, attempt, brief, started_by, tool, state)
            VALUES ('{run_id}', '{task_open}', 1, 'b', 'plan', 'claude', 'cancelled');
        INSERT INTO goals.acts (act_id, task_id, run_id, key, kind, summary, floor, state, result, attempt, read_at)
            VALUES ('{act_id}', '{task_open}', '{run_id}', repeat('a', 64), 'message_send',
                    'private summary text', true, 'outcome_unknown', 'private timeout body', 1, now());
        INSERT INTO goals.act_attempts (act_id, attempt, run_id, claim_generation, state, result, read_at)
            VALUES ('{act_id}', 1, '{run_id}', 1, 'outcome_unknown', 'private timeout body', now());
        INSERT INTO goals.todos (todo_id, keeper, goal_id, task_id, what, why, material, opened_by, once_key, options, judgement)
            VALUES ('{todo_id}', 'alpha', '{goal_id}', '{task_open}', 'private todo what', 'private todo why',
                    'private todo material', 'agent', 'act:{act_id}:1', '{{it was done,do it again}}', true);
    ") };
    let reports = Path::new(env!("CARGO_TARGET_TMPDIR")).join("handoff_work_obligations");
    fs::create_dir_all(&reports).unwrap();
    let (taken, compared) = (reports.join("before.json"), reports.join("after.json"));
    for report in [&taken, &compared] {
        let _ = fs::remove_file(report);
    }
    let dsn = store.owner_dsn("lina");
    cli_ok(&lina_cli(
        &[("LINA_STORE_OWNER_DSN", &dsn)],
        &["data", "report", taken.to_str().unwrap()],
    ));

    store.migrate("lina");

    lost_only_the_unread_pace(&lina_cli(
        &[("LINA_STORE_OWNER_DSN", &dsn)],
        &[
            "data",
            "report",
            compared.to_str().unwrap(),
            "--before",
            taken.to_str().unwrap(),
        ],
    ));
    let work: Value = q1! { c, "SELECT goals.handoff_work($1)", goal_id };
    let raw = work.to_string();
    for secret in [
        "private drop reason",
        "private summary text",
        "private timeout body",
        "private todo what",
        "private todo why",
        "private todo material",
    ] {
        assert!(!raw.contains(secret), "handoff_work leaked {secret}: {raw}");
    }
    eq! { work["tasks"].as_array().unwrap().len(), 2 };
    eq! { work["tasks"][0]["state"], "planned" };
    eq! { work["tasks"][1]["state"], "dropped" };
    eq! { work["acts"][0]["state"], "outcome_unknown" };
    eq! { work["acts"][0]["prior_unknown"], true };
    eq! { work["obligations"][0]["kind"], "act_outcome" };
    eq! { work["obligations"][0]["judgement"], true };
    let rev_before = work["obligations"][0]["revision"]
        .as_str()
        .expect("opaque obligation revision")
        .to_owned();
    eq! { rev_before.len(), 64 };
    c.execute(
        "UPDATE goals.todos SET what = 'revised private question', recommend = '', auto_at = NULL WHERE todo_id = $1",
        &[&todo_id],
    )
    .await
    .unwrap();
    let revised: Value = q1! { c, "SELECT goals.handoff_work($1)", goal_id };
    assert!(
        !revised.to_string().contains("revised private question"),
        "handoff_work leaked revised obligation text"
    );
    let rev_after = revised["obligations"][0]["revision"].as_str().unwrap();
    assert_ne!(rev_after, rev_before);
}

/// lina#2146: a device already shows each stored push under its tag, so the tag stays the id that replaces or closes it.
#[tokio::test]
async fn the_push_wake_ids_migration_keeps_every_shown_push_under_its_tag_and_gives_new_ones_a_random_id()
 {
    let rows = "INSERT INTO public.push_subscriptions (subscription_id, endpoint, p256dh, auth)
            VALUES (repeat('a', 32), 'https://push.example/phone', decode(repeat('04', 65), 'hex'), decode(repeat('07', 16), 'hex'));
        INSERT INTO public.pushes (subscription_id, tag, message) VALUES (repeat('a', 32), 'todo:1', '{\"title\": \"Venue\"}');";
    let (_store, c) = migrated_from_below(&number_of("_push_wake_ids.sql"), rows, false).await;
    batch! { c, "INSERT INTO public.pushes (subscription_id, tag) VALUES (repeat('a', 32), 'todo:2')" };
    let kept: String =
        q1! { c, "SELECT wake_id || ' ' || message FROM public.pushes WHERE tag = 'todo:1'" };
    eq! { kept, "todo:1 {\"title\": \"Venue\"}" };
    let new: String = q1! { c, "SELECT wake_id FROM public.pushes WHERE tag = 'todo:2'" };
    ok! { Uuid::parse_str(&new).is_ok(), "{new}" };
}

#[tokio::test]
async fn the_routine_promises_migration_preserves_existing_rows_and_enforces_rules() {
    let (store, c) = store_below(&number_of("_routine_promises.sql")).await;
    let conv_id = Uuid::new_v4();
    let routine_id = Uuid::new_v4();
    let monitor_id = Uuid::new_v4();
    let follow_up_id = Uuid::new_v4();
    batch! { c, &format!("
        INSERT INTO world.agents (agent_id, model, display_name) VALUES ('alpha', 'test-model', 'Alpha');
        INSERT INTO talk.conversations (conversation_id, agent_id, kind, system_prompt)
            VALUES ('{conv_id}', 'alpha', 'app', 'You are alpha.');
        INSERT INTO public.routines (routine_id, keeper, conversation_id, name, kind, cron, zone, prompt, state, next_due)
            VALUES ('{routine_id}', 'alpha', '{conv_id}', 'monthly', 'routine', '0 9 1 * *', 'UTC', 'Check.', 'on', '2030-01-01T09:00:00Z');
        INSERT INTO public.routines (
            routine_id, keeper, conversation_id, name, kind, cron, zone, prompt, state, next_due,
            monitor_reason, monitor_measure, monitor_direction, monitor_threshold, monitor_unit, monitor_deadline
        ) VALUES (
            '{monitor_id}', 'alpha', '{conv_id}', 'watch', 'monitor', '0 * * * *', 'UTC', 'Alert.', 'ended', '2030-01-01T10:00:00Z',
            'price drop', 'price', 'below', 50, 'usd', '2030-01-02T00:00:00Z'
        );
        INSERT INTO public.routines (
            routine_id, keeper, conversation_id, name, kind, cron, zone, prompt, state, next_due, follow_up_decision
        ) VALUES (
            '{follow_up_id}', 'alpha', '{conv_id}', 'reply-look', 'follow_up', NULL, 'UTC', 'Check reply.', 'fired', '2030-01-01T11:00:00Z', 'fired'
        );
    ") };

    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("routine_promises");
    fs::create_dir_all(&dir).unwrap();
    let taken = dir.join("before.json");
    let compared = dir.join("after.json");
    for report in [&taken, &compared] {
        let _ = fs::remove_file(report);
    }
    let dsn = store.owner_dsn("lina");
    cli_ok(&lina_cli(
        &[("LINA_STORE_OWNER_DSN", &dsn)],
        &["data", "report", taken.to_str().unwrap()],
    ));

    store.migrate("lina");

    lost_only_the_unread_pace(&lina_cli(
        &[("LINA_STORE_OWNER_DSN", &dsn)],
        &[
            "data",
            "report",
            compared.to_str().unwrap(),
            "--before",
            taken.to_str().unwrap(),
        ],
    ));

    let row = c
        .query_one(
            "SELECT kind, state, volunteered, end_reason, occurrence_key FROM public.routines WHERE routine_id = $1",
            &[&routine_id],
        )
        .await
        .unwrap();
    eq! { row.get::<_, String>(0), "routine" };
    eq! { row.get::<_, String>(1), "on" };
    eq! { row.get::<_, bool>(2), false };
    eq! { row.get::<_, Option<String>>(3), None };
    eq! { row.get::<_, Option<String>>(4), None };

    let mon_state: String =
        q1! { c, "SELECT state FROM public.routines WHERE routine_id = $1", monitor_id };
    eq! { mon_state, "ended" };
    let fu_state: String =
        q1! { c, "SELECT state FROM public.routines WHERE routine_id = $1", follow_up_id };
    eq! { fu_state, "fired" };

    let bad = c
        .execute(
            "INSERT INTO public.routines (routine_id, keeper, conversation_id, name, kind, zone, prompt, state, next_due, end_reason, ended_at)
             VALUES ($1, 'alpha', $2, 'bad-unatt', 'follow_up', 'UTC', 'Check.', 'ended', '2030-01-01T12:00:00Z', 'unattainable', now())",
            &[&Uuid::new_v4(), &conv_id],
        )
        .await;
    assert!(
        bad.is_err(),
        "unattainable without evidence/alternatives/report_uid must fail"
    );
}

#[tokio::test]
async fn the_multi_step_migration_keeps_the_files_of_a_queued_run_and_names_only_a_plan_it_knows() {
    let (store, c) = store_below(&number_of("_goals_multi_step.sql")).await;
    let (goal, conversation) = (Uuid::new_v4(), Uuid::new_v4());
    let [collect, send, again, dropped, fix] = [(); 5].map(|()| Uuid::new_v4());
    let [collected, queued, cancelled] = [(); 3].map(|()| Uuid::new_v4());
    // Step 3 replaces the finished step 1 and is not done; the run of step 2 waits for a node with the files of step 1.
    batch! { c, &format!("
        INSERT INTO world.agents (agent_id, model) VALUES ('alpha', 'test-model');
        INSERT INTO talk.conversations (conversation_id, agent_id, kind, system_prompt)
            VALUES ('{conversation}', 'alpha', 'goal', 'Prompt');
        INSERT INTO goals.goals (goal_id, agent, conversation_id, title, direction)
            VALUES ('{goal}', 'alpha', '{conversation}', 'Tell the vendors', 'd');
        INSERT INTO goals.tasks (task_id, goal_id, n, title, done_when, kind, brief, state, state_why, after, skills, needs) VALUES
            ('{collect}', '{goal}', 1, 'Collect', 'ok', 'other', 'go', 'done', '', '{{}}', '{{research-report}}', '{{}}'),
            ('{send}', '{goal}', 2, 'Send', 'ok', 'other', 'go', 'planned', '', '{{1}}', '{{}}', '{{}}'),
            ('{again}', '{goal}', 3, 'Collect again', 'ok', 'other', 'go', 'planned', '', '{{}}', '{{}}', '{{\"replaces\": 1}}'),
            ('{dropped}', '{goal}', 4, 'Print', 'ok', 'other', 'go', 'dropped', 'not needed', '{{}}', '{{}}', '{{}}');
        INSERT INTO goals.tasks (task_id, goal_id, n, title, done_when, kind, brief, state, repo)
            VALUES ('{fix}', '{goal}', 5, 'Fix', 'ok', 'code', 'go', 'done', 'bot:synthetic-token@git.example.com:shop.git');
        INSERT INTO goals.runs (run_id, task_id, attempt, brief, started_by, state, verified_by) VALUES
            ('{collected}', '{collect}', 1, 'go', 'plan', 'proven', 'core'),
            ('{queued}', '{send}', 1, 'go', 'plan', 'queued', NULL),
            ('{cancelled}', '{dropped}', 1, 'go', 'plan', 'cancelled', NULL);
        INSERT INTO goals.artifacts (run_id, name, sha256, bytes)
            VALUES ('{collected}', 'notes.md', decode(repeat('01', 32), 'hex'), 5);
    ") };
    // `prepares` comes with a later migration.
    let saved = "SELECT to_jsonb(t) - 'prepares' FROM goals.tasks t ORDER BY n";
    let before: Vec<Value> = rows! { c, saved };

    store.migrate("lina");

    let after: Vec<Value> = rows! { c, saved };
    eq! { after, before, "a saved task is not written again" };

    let inputs: Vec<(Uuid, i32, Uuid, Uuid, String)> = rows! { c,
        "SELECT run_id, after_n, source_task, source_run, name FROM goals.run_inputs"
        => |r| (r.get(0), r.get(1), r.get(2), r.get(3), r.get(4))
    };
    eq! { inputs, [(queued, 1, collect, collected, "notes.md".to_owned())] };
    let versions: Vec<(Uuid, Option<i32>)> = rows! { c,
        "SELECT r.run_id, r.plan_version FROM goals.runs r JOIN goals.tasks t USING (task_id) ORDER BY t.n"
        => |r| (r.get(0), r.get(1))
    };
    eq! { versions, [(collected, Some(1)), (queued, Some(1)), (cancelled, None)] };
    let plan: Vec<(i32, String, String)> = rows! { c,
        "SELECT (s ->> 'n')::integer, s ->> 'title', s ->> 'kind'
         FROM goals.plan_versions v, jsonb_array_elements(v.graph) s WHERE v.version = 1 ORDER BY 1"
        => |r| (r.get(0), r.get(1), r.get(2))
    };
    let step = |n, title: &str, kind: &str| (n, title.to_owned(), kind.to_owned());
    eq! { plan, [step(1, "Collect", "research"), step(2, "Send", "other"), step(3, "Collect again", "other"), step(5, "Fix", "code")] };
    let repo: String =
        q1! { c, "SELECT graph #>> '{3,repo}' FROM goals.plan_versions WHERE goal_id = $1", goal };
    eq! { repo, "git.example.com:shop.git", "the saved plan holds no sign-in" };
    // Step 3 has another kind than the step the work started from, so the run is not given out and the card says so.
    let waits: Value = q1! { c, "SELECT waits FROM goals.goal_stand WHERE goal_id = $1", goal };
    let waits: Vec<_> = waits
        .as_array()
        .unwrap()
        .iter()
        .map(|w| (w["task"].as_str().unwrap(), w["kind"].as_str().unwrap()))
        .collect();
    eq! { waits, [("Send", "held"), ("Collect again", "held")] };
}

#[tokio::test]
async fn the_memory_inner_deriver_migration_preserves_existing_rows_and_forces_rls() {
    let (store, c) = store_below(&number_of("_memory_inner_deriver.sql")).await;
    batch! { c, "INSERT INTO world.agents (agent_id, model) VALUES ('alpha', 'test-model');
    INSERT INTO talk.conversations (conversation_id, agent_id, kind, system_prompt)
        VALUES ('00000000-0000-0000-0000-000000000c76', 'alpha', 'app', 'Prompt');
    INSERT INTO talk.turns (turn_id, agent_id, conversation_id, state, model, reasoning_effort)
        VALUES ('00000000-0000-0000-0000-000000000d76', 'alpha', '00000000-0000-0000-0000-000000000c76', 'complete', 'test-model', 'medium');
    INSERT INTO talk.messages (uid, source, agent_id, session_id, role, speaker, grade, scope, content, content_sha256, ts, turn_id)
        VALUES ('m76', 'agent', 'alpha', 's', 'user', 'owner', 'owner', 'agent', 'Kept message.', 'x76', now(), '00000000-0000-0000-0000-000000000d76');
    INSERT INTO memory.inner_notes (agent_id, person_id, holder, source_kind, source_timer_key, felt, plain_unsaid, held, let_go, state)
        VALUES ('alpha', 'owner', 'owner', 'timer', 'pre-0376', 'calm', 'Kept note.', '', false, 'held');" };
    let msg_before: Value = q1! { c, "SELECT jsonb_agg(to_jsonb(m)) FROM talk.messages AS m" };
    let notes_before: Value =
        q1! { c, "SELECT jsonb_agg(to_jsonb(n)) FROM memory.inner_notes AS n" };

    store.migrate("lina");

    let msg_after: Value = q1! { c, "SELECT jsonb_agg(to_jsonb(m)) FROM talk.messages AS m" };
    // A later migration adds these two columns; `the_note_facts_migration_keeps_existing_inner_notes_and_gives_them_neither_fact` checks them.
    let notes_after: Value = q1! { c, "SELECT jsonb_agg(to_jsonb(n) - 'heavy_news' - 'reluctance') FROM memory.inner_notes AS n" };
    eq! { msg_after, msg_before };
    eq! { notes_after, notes_before };
    let flags: Vec<(String, bool, bool)> = rows! { c,
        "SELECT c.relname, c.relrowsecurity, c.relforcerowsecurity
         FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace
         WHERE n.nspname = 'memory'
           AND c.relname IN ('inner_deriver_cursors', 'inner_deriver_jobs', 'inner_deriver_timers')
         ORDER BY c.relname" => |r| (r.get(0), r.get(1), r.get(2))
    };
    eq! { flags, vec![
        ("inner_deriver_cursors".to_owned(), true, true),
        ("inner_deriver_jobs".to_owned(), true, true),
        ("inner_deriver_timers".to_owned(), true, true),
    ] };
}

#[tokio::test]
async fn a_goal_that_ended_before_the_seen_mark_counts_as_seen() {
    let (store, c) = store_below(&number_of("_goal_seen.sql")).await;
    batch! { c, "INSERT INTO world.agents (agent_id, model) VALUES ('alpha', 'test-model');
    INSERT INTO talk.conversations (conversation_id, agent_id, kind, system_prompt)
        SELECT ('00000000-0000-0000-0000-00000000000' || n)::uuid, 'alpha', 'goal', 'Prompt' FROM generate_series(1, 3) AS n;
    INSERT INTO goals.goals (goal_id, agent, conversation_id, title, direction, state, state_at)
        SELECT conversation_id, 'alpha', conversation_id, right(conversation_id::text, 1), 'Go.',
            (ARRAY['done', 'stopped', 'open'])[right(conversation_id::text, 1)::int], '2026-01-01T00:00:00Z' FROM talk.conversations;
    -- The run of the stopped goal was rejected after the stop.
    INSERT INTO goals.tasks (task_id, goal_id, n, title, done_when, kind, brief)
        SELECT goal_id, goal_id, 1, 'Task', 'ok', 'other', 'b' FROM goals.goals WHERE state = 'stopped';
    INSERT INTO goals.runs (run_id, task_id, attempt, brief, started_by, state, verified_by, state_at)
        SELECT task_id, task_id, 1, 'b', 'plan', 'rejected', 'core', '2026-01-02T00:00:00Z' FROM goals.tasks;" };
    store.migrate("lina");
    let seen: Vec<(String, Option<String>, i32)> = rows! { c,
    "SELECT state, (seen_at AT TIME ZONE 'UTC')::date::text, cardinality(seen_runs) FROM goals.goals ORDER BY title" => |r| (r.get(0), r.get(1), r.get(2)) };
    eq! { seen, [("done", Some("2026-01-01"), 0), ("stopped", Some("2026-01-02"), 1), ("open", None, 0)].map(|(s, at, runs)| (s.to_owned(), at.map(str::to_owned), runs)) };
}

#[tokio::test]
async fn the_memory_impact_migration_links_existing_bindings_and_captures_a_missed_correction() {
    let (store, c) = store_below(&number_of("_memory_impact.sql")).await;
    let ids: Vec<Uuid> = (0..11).map(|_| Uuid::new_v4()).collect();
    let [
        conv,
        goal,
        kept,
        missed,
        kept_fu,
        missed_fu,
        demo,
        delivery,
        orphan,
        orphan_fu,
        forgotten,
    ] = ids[..]
    else {
        unreachable!()
    };
    batch! { c, &format!("
        INSERT INTO world.agents (agent_id, model, display_name) VALUES ('alpha', 'test-model', 'Alpha');
        INSERT INTO talk.conversations (conversation_id, agent_id, holder, kind, system_prompt)
            VALUES ('{conv}', 'alpha', 'owner', 'goal', 'You are alpha.');
        INSERT INTO goals.goals (goal_id, agent, conversation_id, title, direction, state)
            VALUES ('{goal}', 'alpha', '{conv}', 'Album launch', 'Ship it', 'open');
        INSERT INTO goals.tasks (task_id, goal_id, n, title, done_when, kind, brief)
            VALUES ('{kept}', '{goal}', 1, 'Demo', 'Done', 'other', 'Do it'),
                   ('{missed}', '{goal}', 2, 'Master', 'Done', 'other', 'Do it'),
                   ('{orphan}', '{goal}', 3, 'Print', 'Done', 'other', 'Do it');
        INSERT INTO memory.pages (slug, holder, type, title, compiled_truth) VALUES ('album', 'owner', 'project', 'Album', '');
        INSERT INTO memory.milestones (milestone_id, holder, project_page_id, deliverable, kind)
            SELECT v.id, 'owner', page_id, 'Original', v.kind FROM memory.pages,
                (VALUES ('{demo}'::uuid, 'demo'), ('{delivery}', 'final_delivery')) v(id, kind) WHERE slug = 'album';
        INSERT INTO memory.claims (milestone_id, holder, due_date, source_key, replaced_at)
            VALUES ('{demo}', 'owner', '2030-01-10', 'demo', NULL),
                   ('{delivery}', 'owner', '2030-01-18', 'old', now()),
                   ('{delivery}', 'owner', '2030-01-23', 'new', NULL);
        INSERT INTO goals.task_deadlines (task_id, milestone_id, claim_id, due_date, zone, follow_up_id, edit_origin)
            SELECT v.task, c.milestone_id, c.claim_id, c.due_date, 'UTC', v.fu, 'agent' FROM memory.claims c
                JOIN (VALUES ('demo', '{kept}'::uuid, '{kept_fu}'::uuid), ('old', '{missed}', '{missed_fu}'))
                    v(key, task, fu) ON v.key = c.source_key;
        INSERT INTO goals.task_deadlines (task_id, milestone_id, claim_id, due_date, zone, follow_up_id, edit_origin)
            VALUES ('{orphan}', '{forgotten}', gen_random_uuid(), '2030-01-15', 'UTC', '{orphan_fu}', 'agent');
    ") };

    store.migrate("lina");

    let links: Vec<(String, Uuid, Uuid)> = rows! { c, "SELECT consumer_kind, consumer_id, input_id FROM memory.dependencies
    WHERE input_kind <> 'claim' ORDER BY consumer_kind DESC, consumer_id" => |r| (r.get(0), r.get(1), r.get(2)) };
    let mut expected = vec![
        ("task".to_owned(), kept, demo),
        ("task".to_owned(), missed, delivery),
        ("task".to_owned(), orphan, forgotten),
        ("reminder".to_owned(), kept_fu, kept),
        ("reminder".to_owned(), missed_fu, missed),
        ("reminder".to_owned(), orphan_fu, orphan),
    ];
    expected[..3].sort_by_key(|link| link.1);
    expected[3..].sort_by_key(|link| link.1);
    eq! { links, expected };
    eq! { cnt! { c, "memory.dependencies d JOIN memory.claims m ON m.claim_id = d.input_id AND m.replaced_at IS NULL" }, 2 };
    let event: (i64, i32) = c
        .query_one(
            "SELECT s.last_seq, jsonb_array_length(e.changes) FROM memory.graph_scopes s
             JOIN memory.graph_events e ON e.agent_id = s.agent_id AND e.seq = s.last_seq",
            &[],
        )
        .await
        .map(|r| (r.get(0), r.get(1)))
        .unwrap();
    eq! { event, (1, 8) };
    // One missed its correction, the other's milestone was already forgotten.
    let captured: BTreeSet<Uuid> =
        rows! { c, "SELECT consumer_id FROM memory.impact_captures WHERE settled_at IS NULL" }
            .into_iter()
            .collect();
    eq! { captured, [missed, missed_fu, orphan, orphan_fu].into() };
}

#[tokio::test]
async fn the_memory_impact_migration_holds_a_deadline_of_a_milestone_its_goal_cannot_read() {
    let (store, c) = store_below(&number_of("_memory_impact.sql")).await;
    let ids: Vec<Uuid> = (0..8).map(|_| Uuid::new_v4()).collect();
    let [
        conv,
        goal,
        theirs,
        private,
        shared,
        theirs_ms,
        private_ms,
        shared_ms,
    ] = ids[..]
    else {
        unreachable!()
    };
    let other: i64 =
        q1! { c, "INSERT INTO memory.people (name) VALUES ('Second') RETURNING person_id" };
    let group: i64 =
        q1! { c, "INSERT INTO memory.groups (name) VALUES ('Band') RETURNING group_id" };
    batch! { c, &format!("
        INSERT INTO memory.group_members (group_id, person_id) SELECT {group}, person_id FROM memory.people;
        INSERT INTO world.agents (agent_id, model, display_name)
            VALUES ('alpha', 'test-model', 'Alpha'), ('beta', 'test-model', 'Beta');
        INSERT INTO talk.conversations (conversation_id, agent_id, holder, kind, system_prompt)
            VALUES ('{conv}', 'alpha', 'owner', 'goal', 'You are alpha.');
        INSERT INTO goals.goals (goal_id, agent, conversation_id, title, direction, state)
            VALUES ('{goal}', 'alpha', '{conv}', 'Album launch', 'Ship it', 'open');
        INSERT INTO goals.tasks (task_id, goal_id, n, title, done_when, kind, brief)
            VALUES ('{theirs}', '{goal}', 1, 'Demo', 'Done', 'other', 'Do it'),
                   ('{private}', '{goal}', 2, 'Master', 'Done', 'other', 'Do it'),
                   ('{shared}', '{goal}', 3, 'Print', 'Done', 'other', 'Do it');
        INSERT INTO memory.pages (slug, agent_id, holder, type, title, compiled_truth)
            VALUES ('theirs', '*', 'roster:{other}', 'project', 'Album', ''),
                   ('private@beta', 'beta', 'owner', 'project', 'Album', ''),
                   ('shared', '*', 'group:{group}', 'project', 'Album', '');
        INSERT INTO memory.milestones (milestone_id, agent_id, holder, project_page_id, deliverable, kind)
            SELECT v.id, p.agent_id, p.holder, p.page_id, 'Original', 'demo' FROM memory.pages p
                JOIN (VALUES ('{theirs_ms}'::uuid, 'theirs'), ('{private_ms}', 'private@beta'), ('{shared_ms}', 'shared'))
                    v(id, slug) USING (slug);
        INSERT INTO memory.claims (milestone_id, agent_id, holder, due_date, source_key)
            SELECT milestone_id, agent_id, holder, '2030-01-10', 'first' FROM memory.milestones;
        INSERT INTO goals.task_deadlines (task_id, milestone_id, claim_id, due_date, zone, edit_origin)
            SELECT v.task, c.milestone_id, c.claim_id, c.due_date, 'UTC', 'agent' FROM memory.claims c
                JOIN (VALUES ('{theirs_ms}'::uuid, '{theirs}'::uuid), ('{private_ms}', '{private}'), ('{shared_ms}', '{shared}'))
                    v(id, task) ON v.id = c.milestone_id;
    ") };

    store.migrate("lina");

    let mut links: Vec<(Uuid, String, String, bool)> = rows! { c, "SELECT d.consumer_id, d.agent_id, d.holder,
        EXISTS (SELECT FROM memory.impact_captures h WHERE h.dep_id = d.dep_id AND h.settled_at IS NULL)
        FROM memory.dependencies d WHERE d.consumer_kind = 'task'" => |r| (r.get(0), r.get(1), r.get(2), r.get(3)) };
    let owners = |task, held| (task, "*".to_owned(), "owner".to_owned(), held);
    let mut expected = vec![
        owners(theirs, true),
        owners(private, true),
        (shared, "*".to_owned(), format!("group:{group}"), false),
    ];
    links.sort();
    expected.sort();
    eq! { links, expected };
    // The person of the goal can clear both holds.
    batch! { c, "SET lina.agent_id = 'alpha'" };
    for task in [theirs, private] {
        let settled: i64 = q1! { c, "SELECT memory.settle_captures('task', $1)", task };
        eq! { settled, 1 };
    }
}

#[tokio::test]
async fn the_world_switch_migration_keeps_world_rows_closes_open_work_and_refuses_new_rows_while_off()
 {
    let (store, c) = store_below(&number_of("_world_switch.sql")).await;
    // World writers did not all read the switch before this migration, so rows can exist with World off.
    batch! { c, "INSERT INTO world.agents (agent_id, model) VALUES ('alpha', 'test-model');
    SELECT world.publish_post(NULL, e.event_id, 1, 'alpha', 'The harbor today.', '2026-12-01T10:00:00Z')
        FROM world.commit_event(NULL, 'event', '2026-12-01T09:00:00Z', ARRAY['alpha'], 'walk', NULL, 'Walked by the harbor.', NULL, '{}', 'external', '{\"alpha\":\"Quiet.\"}') AS e;
    INSERT INTO public.outgoing (id, agent, kind, purpose, class, title, state)
        VALUES (gen_random_uuid(), 'alpha', 'reach_out', 'answer', 'now', 'Sent', 'sent'),
            (gen_random_uuid(), 'alpha', 'notice', 'answer', 'now', 'Work', 'pending');" };
    const ROWS: &str = "SELECT jsonb_build_array(
        (SELECT jsonb_agg(to_jsonb(s)) FROM world.engine_state AS s),
        (SELECT jsonb_agg(to_jsonb(e)) FROM world.shared_events AS e),
        (SELECT jsonb_agg(to_jsonb(o)) FROM world.observations AS o),
        (SELECT jsonb_agg(to_jsonb(p)) FROM world.posts AS p),
        (SELECT jsonb_agg(to_jsonb(o)) FROM public.outgoing AS o))";
    let before: Value = q1! { c, ROWS };
    // Work still open would be done, and delivered, with World off.
    batch! { c, "INSERT INTO public.outgoing (id, agent, kind, purpose, class, title, state)
        VALUES (gen_random_uuid(), 'alpha', 'reach_out', 'answer', 'now', 'Open', 'pending'),
            (gen_random_uuid(), 'alpha', 'reach_out', 'answer', 'now', 'Open', 'held');
    INSERT INTO memory.inner_deriver_jobs (agent_id, person_id, holder, episode_key, source_kind, source_goal_id,
            event_kind, occurred_at, observed_on, due_at)
        VALUES ('alpha', 'owner', 'owner', 'goal:1', 'goal', gen_random_uuid(), 'goal_ended', now(), now(), now());" };

    store.migrate("lina");

    let closed: Vec<String> = {
        let sql = "SELECT state FROM public.outgoing WHERE title = 'Open'
            UNION ALL SELECT state FROM memory.inner_deriver_jobs";
        let rows = c.query(sql, &[]).await.unwrap();
        rows.iter().map(|r| r.get(0)).collect()
    };
    eq! { closed, ["dropped", "dropped", "withdrawn"] };
    batch! { c, "DELETE FROM public.outgoing WHERE title = 'Open'" };
    let after: Value = q1! { c, ROWS };
    eq! { after, before };
    for refused in [
        "SELECT world.publish_post(NULL, event_id, 1, 'alpha', 'Again.', now()) FROM world.shared_events",
        "INSERT INTO public.outgoing (id, agent, kind, purpose, class, title)
            VALUES (gen_random_uuid(), 'alpha', 'reach_out', 'answer', 'now', 'Again')",
    ] {
        assert!(c.batch_execute(refused).await.is_err(), "{refused}");
    }
    batch! { c, "INSERT INTO public.outgoing (id, agent, kind, purpose, class, title)
    VALUES (gen_random_uuid(), 'alpha', 'notice', 'answer', 'now', 'Work')" };
}

/// A migrated store and its settings revisions. `cards` are caps cards of one goal, oldest answer first:
/// `(n, day_cap, month_cap, margin, approved)`.
async fn migrated_with_caps_cards(
    cards: &str,
) -> (support::Unmigrated, Vec<(i32, i32, Value, Value)>) {
    let (store, c) = store_below(&number_of("_spending_limits.sql")).await;
    batch! { c, &format!("INSERT INTO world.agents (agent_id, model) VALUES ('alpha', 'test-model');
    INSERT INTO talk.conversations (conversation_id, agent_id, kind, system_prompt) VALUES
        ('00000000-0000-0000-0000-0000000000c1', 'alpha', 'goal', 'You drive one goal.');
    INSERT INTO goals.goals (goal_id, agent, conversation_id, title, direction) VALUES
        ('00000000-0000-0000-0000-0000000000a1', 'alpha', '00000000-0000-0000-0000-0000000000c1', 'Chairs', 'd');
    INSERT INTO public.settings (rev, by, base, settings) VALUES
        (1, '{{\"kind\": \"app\", \"principal\": \"owner\", \"device\": \"phone\"}}', 0, '{{\"todos\": {{\"ceiling\": 3}}}}');
    WITH cards AS (
        SELECT gen_random_uuid() AS todo_id, card.* FROM (VALUES {cards}) AS card(n, day_cap, month_cap, margin, approved)
    ), todos AS (
        INSERT INTO goals.todos (todo_id, keeper, goal_id, what, why, opened_by, state, answer, ended_by, state_at)
        SELECT todo_id, 'alpha', '00000000-0000-0000-0000-0000000000a1', 'Limits ' || n, '', 'agent', 'done',
            CASE WHEN approved THEN 'approve' ELSE 'reject' END, 'person', now() FROM cards
        RETURNING todo_id
    )
    INSERT INTO goals.spend_cards (todo_id, goal_id, kind, day_cap, month_cap, margin, approved, answered_at)
    SELECT todo_id, '00000000-0000-0000-0000-0000000000a1', 'caps', day_cap, month_cap, margin, approved,
        now() + n * interval '1 minute' FROM cards JOIN todos USING (todo_id)") };
    store.migrate("lina");
    let revisions = rows! { c, "SELECT rev, base, settings, changes FROM public.settings ORDER BY rev"
    => |r| (r.get(0), r.get(1), r.get(2), r.get(3)) };
    (store, revisions)
}

#[tokio::test]
async fn the_spending_limits_migration_keeps_the_newest_approved_caps_and_every_other_setting() {
    let first = (1, 0, json!({"todos": {"ceiling": 3}}), json!([]));
    eq! {
        migrated_with_caps_cards("(1, 10, 20, 5, true), (2, 3000000, 40000000, 0, true), (3, 900, 900, 900, false)").await.1,
        [
            first.clone(),
            (
                2,
                1,
                json!({"todos": {"ceiling": 3}, "spending": {"day": 3_000_000, "month": 40_000_000, "margin_percent": 0}}),
                json!([
                    {"path": "spending.day", "from": null, "to": 3_000_000},
                    {"path": "spending.month", "from": null, "to": 40_000_000},
                    {"path": "spending.margin_percent", "from": null, "to": 0},
                ]),
            ),
        ]
    };
    eq! { migrated_with_caps_cards("(1, 900, 900, 900, false)").await.1, [first] };
}

#[tokio::test]
async fn an_undo_after_the_upgrade_never_drops_the_spending_limits_it_carried_over() {
    let (db, _) = migrated_with_caps_cards("(1, 3000000, 40000000, 0, true)").await;
    let s = Store::connect(&db.app_dsn("lina"), 1).await.unwrap();
    let edit = async |edit: SettingsEdit<'_>| {
        let by = json!({"kind": "app", "principal": "owner", "device": "phone"});
        sh! { &s, |tx| {
            let etag = settings_revision(tx, None).await?.unwrap().etag();
            settings_write(tx, &etag, edit, &by, false).await
        } }
    };
    let newest = async || {
        let newest = sh! { &s, |tx| settings_revision(tx, None).await }.unwrap();
        (newest.rev, newest.settings)
    };
    let carried = json!({"todos": {"ceiling": 3}, "spending": {"day": 3_000_000, "month": 40_000_000, "margin_percent": 0}});
    ok! { matches!(edit(SettingsEdit::Rollback).await, SettingsWrite::Invalid(_)) };
    eq! { newest().await, (2, carried.clone()) };
    let change = json!({"todos": {"ceiling": 4}});
    ok! { matches!(edit(SettingsEdit::Patch(&change)).await, SettingsWrite::Written { .. }) };
    ok! { matches!(edit(SettingsEdit::Rollback).await, SettingsWrite::Written { .. }) };
    eq! { newest().await, (4, carried) };
}

#[tokio::test]
async fn the_source_entries_migration_keeps_existing_sources_and_their_passages() {
    let (store, c) = store_below(&number_of("_source_entries.sql")).await;
    batch! { c, "INSERT INTO world.agents (agent_id, model) VALUES ('alpha', 'test-model');
    INSERT INTO talk.conversations (conversation_id, agent_id, kind, system_prompt)
        VALUES ('00000000-0000-0000-0000-000000000c85', 'alpha', 'app', 'Prompt');
    INSERT INTO talk.turns (turn_id, agent_id, conversation_id, state, model, reasoning_effort)
        VALUES ('00000000-0000-0000-0000-000000000d85', 'alpha', '00000000-0000-0000-0000-000000000c85', 'complete', 'test-model', 'medium');
    INSERT INTO talk.messages (uid, source, agent_id, role, content, content_sha256, turn_id)
        VALUES ('m85', 'agent', 'alpha', 'tool', 'result', 'x85', '00000000-0000-0000-0000-000000000d85');
    INSERT INTO memory.sources (agent_id, turn_id, message_id, kind, origin, sha256, bytes, body, published_on)
        SELECT 'alpha', turn_id, message_id, kind, origin, encode(sha256(convert_to(coalesce(body, origin), 'UTF8')), 'hex'),
            coalesce(octet_length(body), 8388609), body, published_on
        FROM talk.messages, (VALUES
            ('web_page', 'https://example.test/feed', E'# News\\n\\n## Out\\n*2026-06-01*\\n\\nIt is out.', NULL),
            ('file', 'filing.txt', 'Filing date: 2024-02-29', '2024-02-29'::date),
            ('file', 'large.bin', NULL, NULL)) AS read (kind, origin, body, published_on);
    INSERT INTO memory.spans (source_id, agent_id, start_char, end_char, sha256)
        SELECT source_id, 'alpha', 0, 6, encode(sha256('Filing'), 'hex') FROM memory.sources WHERE origin = 'filing.txt';" };
    let sources =
        "SELECT jsonb_agg(to_jsonb(s) - 'final_url' ORDER BY source_id) FROM memory.sources AS s";
    let before: Value = q1! { c, sources };

    store.migrate("lina");

    let after: Value = q1! { c, sources };
    eq! { after, before };
    eq! { cnt!(c, "memory.sources WHERE final_url IS NULL"), 3 };
    let passages: Vec<(String, String)> = rows! { c,
        "SELECT r.state, r.text FROM memory.spans, memory.read_span(span_id) AS r" => |r| (r.get(0), r.get(1))
    };
    eq! { passages, vec![("ok".to_owned(), "Filing".to_owned())] };
    // Nothing is made up for a feed read before entries were kept.
    eq! { (cnt!(c, "memory.source_entries"), cnt!(c, "memory.source_reads")), (0, 0) };
    let forced: Vec<bool> = rows! { c, "SELECT relrowsecurity AND relforcerowsecurity FROM pg_class
    WHERE oid IN ('memory.source_entries'::regclass, 'memory.source_reads'::regclass)" };
    eq! { forced, vec![true, true] };
}

/// The columns that migration 0459 adds to memory.feed_contributions.
const CARD_COLUMNS: &str = "'{card,card_event,card_edition,card_figures,card_states,card_words,card_pages,card_read_at,card_source}'::text[]";

#[tokio::test]
async fn the_feed_entry_items_migration_keeps_every_contribution_and_its_repeat_key() {
    let (store, c) = store_below(&number_of("_feed_entry_items.sql")).await;
    batch! { c, "INSERT INTO world.agents (agent_id, model) VALUES ('alpha', 'test-model');
    INSERT INTO talk.conversations (conversation_id, agent_id, kind, system_prompt)
        VALUES ('00000000-0000-0000-0000-000000000c86', 'alpha', 'app', 'Prompt');
    INSERT INTO talk.turns (turn_id, agent_id, conversation_id, state, model, reasoning_effort)
        VALUES ('00000000-0000-0000-0000-000000000d86', 'alpha', '00000000-0000-0000-0000-000000000c86', 'complete', 'test-model', 'medium');
    INSERT INTO talk.messages (uid, source, agent_id, role, content, content_sha256, turn_id, tool_name)
        VALUES ('m86', 'agent', 'alpha', 'tool', 'result', 'x86', '00000000-0000-0000-0000-000000000d86', 'read');
    INSERT INTO memory.sources (agent_id, turn_id, message_id, kind, origin, sha256, bytes, body, published_on)
        SELECT 'alpha', turn_id, message_id, 'web_page', 'https://example.com/news', encode(sha256(convert_to(body, 'UTF8')), 'hex'),
            octet_length(body), body, '2027-01-10'
        FROM talk.messages, (VALUES (E'Harbor Festival opens soon.\nWinter Gala is cancelled.')) AS page (body);" };
    let propose = "SELECT outcome, contribution_id FROM memory.sources AS s, LATERAL memory.feed_contribute(s.turn_id, s.source_id,
        'https://example.com/news', $1, NULL, $2, $2, 'announced', NULL, 'It is news.', 'You asked.')";
    let items = [
        ("Harbor Festival opens soon.", "Harbor Festival"),
        ("Winter Gala is cancelled.", "Winter Gala"),
    ];
    batch! { c, "SELECT set_config('lina.agent_id', 'alpha', false)" };
    let mut ids = Vec::new();
    for (passage, event) in items {
        let row = c.query_one(propose, &[&passage, &event]).await.unwrap();
        eq! { row.get::<_, &str>(0), "added" };
        ids.push(row.get::<_, i64>(1));
    }
    batch! { c, "UPDATE memory.feed_contributions SET withdrawn_at = now(), withdrawn_by = 'person' WHERE event = 'Winter Gala'" };
    let rows: &str = &format!(
        "SELECT jsonb_agg(to_jsonb(f) - 'entry' - {CARD_COLUMNS} ORDER BY contribution_id) FROM memory.feed_contributions AS f"
    );
    let before: Value = q1! { c, rows };

    store.migrate("lina");

    let after: Value = q1! { c, rows };
    eq! { after, before };
    eq! { cnt!(c, "memory.feed_contributions WHERE entry IS NULL"), 2 };
    for ((passage, event), (outcome, id)) in items
        .into_iter()
        .zip(["repeated", "withdrawn"].into_iter().zip(ids))
    {
        let row = c.query_one(propose, &[&passage, &event]).await.unwrap();
        eq! { (row.get::<_, &str>(0), row.get::<_, i64>(1)), (outcome, id) };
    }
}

/// The tables of `channels` with the rows that point at them, by the name each table has before the move from `memory`.
const CHANNEL_TABLES: [(&str, &str); 5] = [
    ("memory.channel_accounts", "channels.accounts"),
    ("memory.channel_rooms", "channels.rooms"),
    ("memory.channel_messages", "channels.messages"),
    ("memory.channel_passes", "channels.passes"),
    ("memory.channel_silences", "channels.silences"),
];

#[tokio::test]
async fn the_channel_records_migration_moves_every_row_id_reference_and_rule() {
    let (store, c) = store_below(&number_of("_channel_records.sql")).await;
    batch! { c, "
        INSERT INTO memory.channel_accounts (channel, key, name, read_since) VALUES
            ('talk', 'rin', 'Rin', '2026-11-01Z'), ('talk', 'mira', 'Mira', NULL), ('talk', 'gone', NULL, NULL);
        DELETE FROM memory.channel_accounts WHERE key = 'gone';
        INSERT INTO memory.channel_rooms (account_id, key, name, left_out)
            SELECT account_id, r.key, 'Room', r.out FROM memory.channel_accounts,
                (VALUES ('a', false), ('b', true)) AS r(key, out) WHERE channel_accounts.key = 'rin';
        INSERT INTO memory.channel_messages (room_id, key, sender, ts, text, live)
            SELECT r.room_id, m.key, a.account_id, m.ts::timestamptz, 'The ferry leaves at nine.', m.live
            FROM memory.channel_rooms r, memory.channel_accounts a,
                (VALUES ('old', 'mira', '2026-10-01Z', false), ('new', 'rin', '2026-11-02Z', true)) AS m(key, who, ts, live)
            WHERE r.key = 'a' AND a.key = m.who;
        INSERT INTO memory.channel_passes (channel, node, good_at, good_messages) VALUES ('talk', 'mac', now(), 2);
        INSERT INTO memory.channel_silences (channel, since) VALUES ('talk', now());
        INSERT INTO memory.people (name) VALUES ('Mira');
        INSERT INTO memory.person_links (account_id, person_id)
            SELECT account_id, person_id FROM memory.channel_accounts, memory.people
            WHERE key = 'mira' AND people.name = 'Mira';
        SELECT memory.add_channel_line(NULL, 'Mira', '2026-11-02', 'The ferry leaves at nine.', message_id)
            FROM memory.channel_messages WHERE key = 'new'" };
    let mut before = Vec::new();
    for (old, _) in CHANNEL_TABLES {
        let held: Vec<Value> =
            rows! { c, &format!("SELECT to_jsonb(t) FROM {old} AS t ORDER BY t::text") };
        ok! { !held.is_empty(), "{old}" };
        before.push(held);
    }
    let points = "SELECT (SELECT account_id FROM memory.person_links), (SELECT message_id FROM memory.line_channel_sources)";
    let refs = c.query_one(points, &[]).await.unwrap();
    let refs: (i64, i64) = (refs.get(0), refs.get(1));
    // Without NOT NULL, which only PostgreSQL 18 keeps in pg_constraint: the migration adds a column that has it.
    // Without constraint triggers: they move no row, and a later migration adds some to the messages.
    let rules = async |table: &str| -> Vec<String> {
        rows! { c, "SELECT contype::text || ' ' || pg_get_constraintdef(oid) FROM pg_constraint
        WHERE conrelid = $1::text::regclass AND contype NOT IN ('n', 't') ORDER BY 1", table }
    };
    let mut ruled = Vec::new();
    for (old, _) in CHANNEL_TABLES {
        let named = |rule: String| {
            CHANNEL_TABLES
                .iter()
                .fold(rule, |r, (old, new)| r.replace(old, new))
        };
        ruled.push(rules(old).await.into_iter().map(named).collect::<Vec<_>>());
    }

    store.migrate("lina");

    for ((_, new), held) in CHANNEL_TABLES.iter().zip(before) {
        let rows: Vec<Value> =
            rows! { c, &format!("SELECT to_jsonb(t) FROM {new} AS t ORDER BY t::text") };
        eq! { kept_columns(&held, rows), held, "{new}" };
    }
    let now = c.query_one(points, &[]).await.unwrap();
    eq! { (now.get::<_, i64>(0), now.get::<_, i64>(1)), refs };
    for ((_, new), ruled) in CHANNEL_TABLES.iter().zip(ruled) {
        eq! { rules(new).await, ruled, "{new}" };
    }
    eq! { left(&c).await, Vec::<String>::new() };
    let open: Vec<String> = rows! { c, "SELECT relname::text FROM pg_class WHERE relnamespace = 'channels'::regnamespace
    AND relkind = 'r' AND has_table_privilege('lina_app', oid, 'SELECT, INSERT, UPDATE, DELETE')" };
    eq! { open, Vec::<String>::new() };
    // Ids go on after the ones used, a deleted one too.
    let next: i64 = q1! { c, "INSERT INTO channels.accounts (channel, key) VALUES ('talk', 'next') RETURNING account_id" };
    eq! { next, 4 };
}

/// A refusal the person was not told of before the upgrade still has a start that names it (lina#1589).
#[tokio::test]
async fn the_risk_sources_migration_keeps_the_channel_passes_and_names_the_failures_among_them() {
    let (store, c) = store_below(&number_of("_risk_sources.sql")).await;
    batch! { c, "INSERT INTO channels.passes (channel, node, good_at, good_messages, failed_at, failed_code, held_at)
    VALUES ('discord', 'core', '2026-01-03', 1, NULL, NULL, NULL),
           ('mail', 'core', '2026-01-01', 1, '2026-01-02', 'sign_in_refused', '2026-01-02'),
           ('slack', 'core', '2026-01-03', 1, '2026-01-02', 'network_error', NULL),
           ('talk', 'mac-a', NULL, NULL, '2026-01-02', 'signed_out', '2026-01-02');" };
    let rows = "SELECT jsonb_agg(to_jsonb(p) - 'failing_since' ORDER BY channel) FROM channels.passes AS p";
    let before: Value = q1! { c, rows };
    store.migrate("lina");
    let after: Value = q1! { c, rows };
    eq! { after, before };
    let refusals: Vec<(String, bool, bool, bool)> = rows! { c,
        "SELECT channel, failing_since = '2026-01-02', worked, recovered FROM channels.refusals() ORDER BY channel"
        => |r| (r.get(0), r.get(1), r.get(2), r.get(3))
    };
    eq! { refusals, vec![
        ("mail".to_owned(), true, true, false),
        ("slack".to_owned(), true, true, true),
        ("talk".to_owned(), true, false, false),
    ] };
}

#[tokio::test]
async fn the_quota_samples_migration_keeps_every_call_and_starts_with_no_sample() {
    let (store, c) = store_below(&number_of("_quota_samples.sql")).await;
    batch! { c, "INSERT INTO public.model_calls (agent_id, purpose, model, started_at, duration_ms, failed)
    VALUES ('alpha', 'turn', 'test-model', now(), 10, true)" };
    let before: Value = q1! { c, "SELECT jsonb_agg(to_jsonb(m)) FROM public.model_calls AS m" };

    store.migrate("lina");

    let after: Value = q1! { c, "SELECT jsonb_agg(to_jsonb(m)) FROM public.model_calls AS m" };
    eq! { after, before };
    let samples: i64 = q1! { c, "SELECT count(*) FROM public.quota_samples" };
    eq! { samples, 0 };
    let granted: Vec<String> = rows! { c, "SELECT privilege_type::text FROM information_schema.role_table_grants
    WHERE grantee = 'lina_app' AND table_schema = 'public' AND table_name = 'quota_samples' ORDER BY 1" };
    eq! { granted, ["DELETE", "INSERT", "SELECT"] };
}

#[tokio::test]
async fn the_quota_reading_sights_migration_keeps_samples_and_starts_empty() {
    let (store, c) = store_below(&number_of("_quota_reading_sights.sql")).await;
    batch! { c, "INSERT INTO public.quota_samples (account, window_key, at, percent)
    VALUES ('acct1', 'weekly', '2026-01-01T00:00:00Z', 42.0)" };
    let before: Value = q1! { c, "SELECT jsonb_agg(to_jsonb(q)) FROM public.quota_samples AS q" };

    store.migrate("lina");

    let after: Value = q1! { c, "SELECT jsonb_agg(to_jsonb(q)) FROM public.quota_samples AS q" };
    eq! { after, before };
    let sights: i64 = q1! { c, "SELECT count(*) FROM public.quota_reading_sights" };
    eq! { sights, 0 };
    let granted: Vec<String> = rows! { c, "SELECT privilege_type::text FROM information_schema.role_table_grants
    WHERE grantee = 'lina_app' AND table_schema = 'public' AND table_name = 'quota_reading_sights' ORDER BY 1" };
    eq! { granted, ["DELETE", "INSERT", "SELECT"] };
}

#[tokio::test]
async fn the_feed_cards_migration_gives_every_contribution_its_card_and_changes_nothing_else() {
    let (store, c) = store_below(&number_of("_feed_cards.sql")).await;
    batch! { c, "INSERT INTO world.agents (agent_id, model) VALUES ('alpha', 'test-model');
    INSERT INTO talk.conversations (conversation_id, agent_id, kind, system_prompt)
        VALUES ('00000000-0000-0000-0000-000000000c87', 'alpha', 'app', 'Prompt');
    INSERT INTO talk.turns (turn_id, agent_id, conversation_id, state, model, reasoning_effort)
        VALUES ('00000000-0000-0000-0000-000000000d87', 'alpha', '00000000-0000-0000-0000-000000000c87', 'complete', 'test-model', 'medium');
    INSERT INTO talk.messages (uid, source, agent_id, role, content, content_sha256, turn_id, tool_name)
        VALUES ('m87', 'agent', 'alpha', 'tool', 'result', 'x87', '00000000-0000-0000-0000-000000000d87', 'read');
    INSERT INTO memory.sources (agent_id, turn_id, message_id, kind, origin, sha256, bytes, body)
        SELECT 'alpha', turn_id, message_id, 'web_page', 'https://example.com/news', encode(sha256(convert_to(body, 'UTF8')), 'hex'),
            octet_length(body), body
        FROM talk.messages, (VALUES (E'Harbor Festival opens on 5 March 2027 at 19:00.\nHarbor Festival starts March 5, 2027, 7 pm.\n'
            || 'Winter Gala is cancelled.')) AS page (body);
    SELECT set_config('lina.agent_id', 'alpha', false)" };
    let propose = "SELECT outcome FROM memory.sources AS s, LATERAL memory.feed_contribute(s.turn_id, s.source_id,
        'https://example.com/news', $1, NULL, $2, $2, 'announced', $3::text::date, 'It is news.', 'You asked.')";
    let day = Some("2027-03-05");
    for (passage, event, on) in [
        (
            "Harbor Festival opens on 5 March 2027 at 19:00.",
            "Harbor Festival",
            day,
        ),
        (
            "Harbor Festival starts March 5, 2027, 7 pm.",
            "Harbor Festival",
            day,
        ),
        ("Winter Gala is cancelled.", "Winter Gala", None),
    ] {
        let row = c
            .query_one(propose, &[&passage, &event, &on])
            .await
            .unwrap();
        eq! { row.get::<_, &str>(0), "added" };
    }
    batch! { c, "UPDATE memory.feed_contributions SET withdrawn_at = now(), withdrawn_by = 'person' WHERE event = 'Winter Gala'" };
    batch! { c, "INSERT INTO memory.feed_settings (holder) VALUES ('owner') ON CONFLICT DO NOTHING;
    INSERT INTO memory.feed_feedback (holder, signal, target_kind, target, target_key)
        VALUES ('owner', 'save', 'item', 'sample-1', 'sample-1'), ('owner', 'fewer', 'topic', 'Chess', 'chess')" };
    let rows: &str = &format!(
        "SELECT jsonb_agg(to_jsonb(f) - {CARD_COLUMNS} ORDER BY contribution_id) FROM memory.feed_contributions AS f"
    );
    let before: Value = q1! { c, rows };

    store.migrate("lina");

    let after: Value = q1! { c, rows };
    eq! { after, before };
    let cards: Vec<String> =
        rows! { c, "SELECT card FROM memory.feed_contributions ORDER BY contribution_id" };
    eq! { cards.iter().collect::<std::collections::BTreeSet<_>>().len(), 3 };
    let figures: Vec<Vec<String>> =
        rows! { c, "SELECT card_figures FROM memory.feed_contributions ORDER BY contribution_id" };
    eq! { figures, vec![vec!["19:00".to_owned()], vec!["19:00".to_owned()], vec![]] };
    // One page, whose times and numbers are kept once.
    let pages: Vec<Vec<String>> = rows! { c, "SELECT ARRAY(SELECT f FROM unnest(figures) AS u(f) ORDER BY f COLLATE \"C\") FROM memory.feed_page_figures" };
    eq! { pages, vec![["19:00", "2027", "5"].map(str::to_owned).to_vec()] };
    let first_read =
        "memory.feed_contributions WHERE card_read_at = read_at AND card_source IS NULL";
    eq! { cnt!(c, first_read), 3 };
    let covered: Vec<String> = rows! { c, "SELECT part FROM memory.feed_signal_parts" };
    eq! { covered, vec!["sample-1".to_owned()] };
}
