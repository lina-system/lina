//! What `lina-core migrate` makes of a store that starts empty and of one restored from a dump of v0.0.1-alpha.1: the
//! tables no code reads and the roles honcho and lina_refiner are gone (migrations 0204 and 0205), and every table
//! that stays is in the schema of its domain with its rows (migration 0206).

use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

use tokio_postgres::Client;

use crate::{connect_pg, support};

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
const DROPPED: &[&str] = &[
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
        "/../../services/store/renames.tsv"
    ))
    .lines()
    .map(|line| line.split('\t').collect::<Vec<_>>())
    .find(|fields| fields[0] == "table" && fields[1] == table)
    .map_or(table, |fields| fields[2])
    .to_owned()
}

/// What must be gone after migrations 0204 to 0206 and is still there.
async fn left(c: &Client) -> Vec<String> {
    let dropped: Vec<String> = DROPPED.iter().map(|t| (*t).to_owned()).collect();
    rows! { c, "SELECT 'schema ' || nspname FROM pg_namespace WHERE nspname IN ('ctx', 'ltm', 'brain', 'channel', 'reports', 'roster', 'vec', 'work')
        UNION ALL SELECT 'role ' || rolname FROM pg_roles WHERE rolname IN ('honcho', 'lina_refiner')
        UNION ALL SELECT 'table ' || n.nspname || '.' || c.relname FROM pg_class AS c JOIN pg_namespace AS n ON n.oid = c.relnamespace
            WHERE n.nspname || '.' || c.relname = ANY ($1)
        UNION ALL SELECT 'column memory.pages.' || attname FROM pg_attribute WHERE attrelid = 'memory.pages'::regclass AND attname = 'root_id' AND NOT attisdropped
        UNION ALL SELECT 'function ' || oid::regprocedure FROM pg_proc WHERE proname ~ 'rule_offer'
        ORDER BY 1", dropped }
}

/// The row count of every table of the store.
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

/// Applies the migrations v0.0.1-alpha.1 shipped, as its `lina-core migrate` did.
async fn migrate_as_alpha_1(c: &Client) {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../services/store/migrations");
    let mut files: Vec<String> = fs::read_dir(&dir)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .filter(|name| name.ends_with(".sql") && &name[..4] <= ALPHA_1)
        .collect();
    files.sort();
    batch! { c, "CREATE TABLE memory.schema_migrations (version text PRIMARY KEY, name text NOT NULL, applied_at timestamptz NOT NULL DEFAULT now())" };
    for name in files {
        let sql = fs::read_to_string(dir.join(&name)).unwrap();
        batch! { c, &format!("BEGIN;\n{sql}\n;INSERT INTO memory.schema_migrations (version, name) VALUES ('{}', '{name}'); COMMIT; RESET ALL", &name[..4]) };
    }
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
    eq! { schemas, ["goals", "memory", "permissions", "public", "talk", "world"] };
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
    // As a person restores a backup: into a database the dump itself creates, with its owners and grants.
    store.sh(r#"dump=$(mktemp) && pg_dump --format=custom --file "$dump" lina && dropdb --force lina && pg_restore --create --exit-on-error --dbname postgres "$dump" && rm "$dump""#);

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
    let after = rest(after);
    eq! { after, stays };
    eq! { (after["talk.messages"], after["memory.pages"], after["public.settings"], after["talk.conversations"], after["goals.nodes"]), (2, 2, 2, 2, 1) };
    eq! { (after["goals.reports"], after["memory.chunks"], after["memory.people"], after["memory.channel_accounts"], after["world.agents"]), (1, 1, 2, 1, 2) };
    // The settings keep their revisions, and each names the machines as nodes: in the settings and in its changes.
    let settings: Vec<String> = rows! { c, "SELECT jsonb_build_array(settings, changes)::text FROM public.settings ORDER BY rev" };
    eq! { settings, [
        r#"[{"theme": "dark"}, []]"#,
        r#"[{"theme": "dark", "devices": {"nodes": {"box": {"cap": 2}}}}, [{"to": 2, "from": 1, "path": "devices.nodes.box.cap"}, {"to": {"nodes": {"box": {"cap": 1}}}, "from": null, "path": "devices"}, {"to": "dark", "from": null, "path": "theme"}]]"#,
    ] };
    eq! { left(&c).await, Vec::<String>::new() };
}
