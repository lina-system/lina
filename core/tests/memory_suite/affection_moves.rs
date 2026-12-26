//! Migration 0461: affection, friendships and tastes move from World to memory with every row, their history and their
//! access rules, from a store an older version filled (lina#3069).

use std::fs;
use std::path::Path;

use serde_json::Value;
use tokio_postgres::Client;
use tokio_postgres::error::SqlState;

use crate::migrate::{now_in_memory, number_of, store_below};
use crate::{cli_ok, connect_pg, lina_cli, read_json, support};

const SEED: &str = include_str!("../fixtures/affection_before_0461.sql");
const MIGRATION: &str =
    include_str!("../../../storage/postgres/migrations/0461_cognition_owns_affection.sql");

/// Every row of the nine tables, whole.
const BEFORE: &str = "SELECT jsonb_build_object(
    'bonds', (SELECT jsonb_agg(to_jsonb(r) ORDER BY to_jsonb(r)) FROM world.bonds AS r),
    'bond_events', (SELECT jsonb_agg(to_jsonb(r) ORDER BY to_jsonb(r)) FROM world.bond_events AS r),
    'bond_kinds', (SELECT jsonb_agg(to_jsonb(r) ORDER BY to_jsonb(r)) FROM world.bond_kinds AS r),
    'friendships', (SELECT jsonb_agg(to_jsonb(r) ORDER BY to_jsonb(r)) FROM world.friendships AS r),
    'friendship_events', (SELECT jsonb_agg(to_jsonb(r) ORDER BY to_jsonb(r)) FROM world.friendship_events AS r),
    'taste_voice_measurements', (SELECT jsonb_agg(to_jsonb(r) ORDER BY to_jsonb(r)) FROM world.taste_voice_measurements AS r),
    'tastes', (SELECT jsonb_agg(to_jsonb(r) ORDER BY to_jsonb(r)) FROM world.tastes AS r),
    'taste_evidence', (SELECT jsonb_agg(to_jsonb(r) ORDER BY to_jsonb(r)) FROM world.taste_evidence AS r),
    'taste_events', (SELECT jsonb_agg(to_jsonb(r) ORDER BY to_jsonb(r)) FROM world.taste_events AS r))";
/// The same rows where they are now, both halves of a split table together under the names they had.
const AFTER: &str = "SELECT jsonb_build_object(
    'bonds', (SELECT jsonb_agg(r ORDER BY r) FROM (SELECT to_jsonb(t) - 'holder' AS r FROM memory.bonds AS t) AS q),
    'bond_events', (SELECT jsonb_agg(r ORDER BY r) FROM (SELECT to_jsonb(t) - 'holder' AS r FROM memory.bond_events AS t) AS q),
    'bond_kinds', (SELECT jsonb_agg(r ORDER BY r) FROM (SELECT to_jsonb(t) AS r FROM memory.bond_kinds AS t) AS q),
    'friendships', (SELECT jsonb_agg(r ORDER BY r) FROM (SELECT to_jsonb(t) - 'holder' AS r FROM memory.friendships AS t) AS q),
    'friendship_events', (SELECT jsonb_agg(r ORDER BY r) FROM (SELECT to_jsonb(t) - 'holder' AS r FROM memory.friendship_events AS t) AS q),
    'taste_voice_measurements', (SELECT jsonb_agg(r ORDER BY r)
        FROM (SELECT to_jsonb(t) - 'holder' AS r FROM memory.taste_voice_measurements AS t) AS q),
    'tastes', (SELECT jsonb_agg(r ORDER BY r) FROM (SELECT to_jsonb(t) - 'holder' AS r FROM memory.tastes AS t
        UNION ALL SELECT to_jsonb(w) FROM world.whereabouts AS w) AS q),
    'taste_evidence', (SELECT jsonb_agg(r ORDER BY r) FROM (SELECT to_jsonb(t) - 'holder' AS r FROM memory.taste_evidence AS t
        UNION ALL SELECT to_jsonb(w) - 'whereabouts_id' || jsonb_build_object('taste_id', w.whereabouts_id)
            FROM world.whereabouts_evidence AS w) AS q),
    'taste_events', (SELECT jsonb_agg(r ORDER BY r) FROM (SELECT to_jsonb(t) - 'holder' AS r FROM memory.taste_events AS t
        UNION ALL SELECT to_jsonb(w) - 'whereabouts_id' || jsonb_build_object('taste_id', w.whereabouts_id)
            FROM world.whereabouts_events AS w) AS q))";

async fn filled() -> (support::Unmigrated, Client) {
    let (store, c) = store_below(&number_of("_cognition_owns_affection.sql")).await;
    batch! { c, SEED };
    (store, c)
}

async fn reopened(store: &support::Unmigrated) -> Client {
    connect_pg(&store.owner_dsn("lina")).await
}

fn report(store: &support::Unmigrated, name: &str, before: Option<&Path>) -> std::path::PathBuf {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("affection_moves");
    fs::create_dir_all(&dir).unwrap();
    let path = dir.join(name);
    let _ = fs::remove_file(&path);
    let mut args = vec!["data", "report", path.to_str().unwrap()];
    if let Some(before) = before {
        args.extend(["--before", before.to_str().unwrap()]);
    }
    cli_ok(&lina_cli(
        &[("LINA_STORE_OWNER_DSN", &store.owner_dsn("lina"))],
        &args,
    ));
    path
}

#[tokio::test]
async fn an_upgrade_keeps_every_row_and_its_history_and_a_second_run_changes_nothing() {
    let (store, c) = filled().await;
    let before: Value = q1! { c, BEFORE };
    for (table, rows) in before.as_object().unwrap() {
        ok! { rows.as_array().is_some_and(|rows| !rows.is_empty()), "{table} is empty" };
    }
    crate::migrate::move_ledger(&c).await;
    let taken = report(&store, "before.json", None);

    store.migrate("lina");

    let after: Value = q1! { c, AFTER };
    eq! { after, before };
    let compared = read_json(&report(&store, "after.json", Some(&taken)))["compared"].clone();
    eq! { (&compared["missing"], &compared["changed"]), (&serde_json::json!([]), &serde_json::json!([])) };

    // Each record is with its owner, also the history of whereabouts that are gone.
    let kinds: Vec<String> = rows! { c, "SELECT 'memory ' || label || ' ' || entry_mode FROM memory.tastes
    UNION ALL SELECT 'world ' || label || ' ' || entry_mode FROM world.whereabouts ORDER BY 1" };
    eq! { kinds, ["memory grid sorting legacy", "memory quiet jazz episode", "memory tea house episode", "memory the pier legacy",
    "memory tide tables episode", "world harbor library episode", "world lantern cafe episode"] };
    let orphans: Vec<String> = rows! { c, "SELECT DISTINCT reason FROM world.whereabouts_events AS e
    WHERE NOT EXISTS (SELECT FROM world.whereabouts AS w WHERE w.agent_id = e.agent_id AND w.id = e.whereabouts_id)" };
    eq! { orphans, ["adopted", "whereabouts_stated"] };
    let old: i64 = q1! { c, "SELECT count(*) FROM pg_class WHERE relnamespace = 'world'::regnamespace AND relname ~ '^(bond|friendship|taste)'" };
    eq! { old, 0 };

    let ledger =
        "SELECT jsonb_agg(to_jsonb(m) ORDER BY version) FROM public.schema_migrations AS m";
    let applied: Value = q1! { c, ledger };
    store.migrate("lina");
    let (again, same): (Value, Value) = (q1! { c, ledger }, q1! { c, AFTER });
    eq! { again, applied };
    eq! { same, before };

    // A row lost from either half is a loss of the one table the older report names.
    for half in ["world.whereabouts_events", "memory.taste_events"] {
        batch! { c, &format!("SET session_replication_role = replica;
            CREATE TEMP TABLE lost AS SELECT * FROM {half} ORDER BY event_id LIMIT 1;
            DELETE FROM {half} WHERE event_id = (SELECT event_id FROM lost)") };
        let path = taken.with_file_name("lost.json");
        let _ = fs::remove_file(&path);
        let out = lina_cli(
            &[("LINA_STORE_OWNER_DSN", &store.owner_dsn("lina"))],
            &[
                "data",
                "report",
                path.to_str().unwrap(),
                "--before",
                taken.to_str().unwrap(),
            ],
        );
        eq! { out.status.code(), Some(1), "{half}: {out:?}" };
        let changed = read_json(&path)["compared"]["changed"].clone();
        let row = &changed[0];
        eq! { (changed.as_array().unwrap().len(), &row["table"]), (1, &serde_json::json!("memory.taste_events")), "{half}: {changed}" };
        eq! { row["rows"].as_i64().unwrap() + 1, row["before_rows"].as_i64().unwrap(), "{half}" };
        batch! { c, &format!("INSERT INTO {half} OVERRIDING SYSTEM VALUE SELECT * FROM lost; DROP TABLE lost; RESET session_replication_role") };
    }
}

/// The next id of each kind, by the function that writes it.
async fn next_ids(c: &Client, label: &str) -> [i64; 2] {
    let sql = format!("SELECT t.taste_id, w.whereabouts_id FROM
        memory.record_taste_evidence('topic', '{label}', 'like', 1::smallint, 'conversation:{label}', 'conversation', '2026-12-05',
            'agent_reaction', '{label}', '1', NULL, NULL, NULL, NULL, 'real', false, '{{}}', NULL, NULL) AS t,
        world.record_whereabouts_evidence('{label}', 'like', 1::smallint, 'conversation:{label}', 'conversation', '2026-12-05',
            'agent_reaction', '{label}', '1', NULL, NULL, NULL, NULL, 'real', false, '{{}}', NULL, '{{}}', NULL, NULL) AS w");
    let row = c.query_one(&sql, &[]).await.unwrap();
    [row.get(0), row.get(1)]
}

#[tokio::test]
async fn new_tastes_and_whereabouts_never_share_an_id_also_after_a_restore() {
    let (store, c) = filled().await;
    let last: i64 = q1! { c, "SELECT max(taste_id) FROM world.taste_events" };
    store.migrate("lina");
    batch! { c, "SET lina.agent_id = 'alpha'" };
    let mut given = Vec::new();
    for label in ["north quay", "south quay", "east quay"] {
        given.extend(next_ids(&c, label).await);
    }
    drop(c);
    let dump = store.dump("lina");
    store.restore("lina", &dump);
    let c = reopened(&store).await;
    batch! { c, "SET lina.agent_id = 'alpha'" };
    for label in ["west quay", "old quay"] {
        given.extend(next_ids(&c, label).await);
    }
    ok! { given.iter().all(|id| *id > last), "{given:?} after {last}" };
    let mut distinct = given.clone();
    distinct.sort_unstable();
    distinct.dedup();
    eq! { distinct.len(), given.len(), "{given:?}" };
}

#[tokio::test]
async fn a_backup_from_before_the_upgrade_restores_into_the_new_layout() {
    let (store, c) = filled().await;
    let before: Value = q1! { c, BEFORE };
    let dump = store.dump("lina");
    store.migrate("lina");
    batch! { c, "UPDATE memory.bonds SET mood_about = 'written after the backup'" };
    drop(c);

    store.restore("lina", &dump);
    store.migrate("lina");

    let c = reopened(&store).await;
    let after: Value = q1! { c, AFTER };
    eq! { after, before };
}

#[tokio::test]
async fn an_unknown_kind_or_a_half_that_differs_stops_the_upgrade_and_leaves_the_store_as_it_was() {
    let (_store, c) = filled().await;
    let halves = "-- Both halves together must equal the original";
    ok! { MIGRATION.contains(halves) };
    let after_the_copy =
        |change: &str| MIGRATION.replacen(halves, &format!("{change};\n{halves}"), 1);
    let before: Value = q1! { c, BEFORE };
    for (sql, why) in [
        (after_the_copy("DELETE FROM memory.taste_events WHERE event_id = (SELECT min(event_id) FROM memory.taste_events)"), "content equal: f"),
        (after_the_copy("UPDATE world.whereabouts SET last_evidenced_at = now()"), "the two halves of world.tastes differ"),
        (after_the_copy("UPDATE memory.taste_evidence SET note = 'other'"), "the two halves of world.taste_evidence differ"),
        (MIGRATION.replacen("LOCK TABLE", "ALTER TABLE world.tastes DISABLE TRIGGER USER;
            DO $$ DECLARE c name; BEGIN FOR c IN SELECT conname FROM pg_constraint WHERE conrelid = 'world.tastes'::regclass AND contype = 'c'
                LOOP EXECUTE format('ALTER TABLE world.tastes DROP CONSTRAINT %I', c); END LOOP; END $$;
            UPDATE world.tastes SET record_kind = 'habit' WHERE label = 'quiet jazz';\nLOCK TABLE", 1), "unknown kind: habit"),
    ] {
        let refused = c.batch_execute(&format!("BEGIN;\n{sql}")).await.unwrap_err();
        batch! { c, "ROLLBACK" };
        let refused = refused.as_db_error().unwrap().message().to_owned();
        ok! { refused.contains(why), "{refused}" };
        let left: Value = q1! { c, BEFORE };
        eq! { left, before };
    }
}

/// What the role of the server may do with the nine tables and the functions that write them, for one agent and person.
async fn access(app: &Client, moved: bool, agent: &str, holder: &str) -> Vec<String> {
    let named = |sql: &str| {
        if moved {
            now_in_memory(sql)
        } else {
            sql.to_owned()
        }
    };
    ex! { app, "SELECT set_config('lina.agent_id', $1, false), set_config('lina.holder', $2, false)", agent, holder };
    let mut seen = Vec::new();
    for table in [
        "bonds",
        "bond_events",
        "friendships",
        "friendship_events",
        "tastes",
        "taste_evidence",
        "taste_events",
        "taste_voice_measurements",
    ] {
        let mut sql = named(&format!(
            "SELECT count(*), count(DISTINCT agent_id), min(agent_id) FROM world.{table}"
        ));
        if moved && ["tastes", "taste_evidence", "taste_events"].contains(&table) {
            let half = table
                .replace("tastes", "whereabouts")
                .replace("taste_", "whereabouts_");
            sql = format!("SELECT count(*), count(DISTINCT agent_id), min(agent_id)
                FROM (SELECT agent_id FROM memory.{table} UNION ALL SELECT agent_id FROM world.{half}) AS both_halves");
        }
        let row = app.query_one(&sql, &[]).await.unwrap();
        seen.push(format!(
            "{table} {} {} {:?}",
            row.get::<_, i64>(0),
            row.get::<_, i64>(1),
            row.get::<_, Option<String>>(2)
        ));
    }
    for sql in [
        "INSERT INTO world.bonds (agent_id, affection_step) VALUES ('alpha', 'close')",
        "UPDATE world.bonds SET affection_step = 'close'",
        "DELETE FROM world.bonds",
        "UPDATE world.bond_events SET state = 'withdrawn'",
        "DELETE FROM world.bond_events",
        "UPDATE world.bond_kinds SET direction = 'up'",
        "UPDATE world.friendships SET stance = 'warm'",
        "DELETE FROM world.friendship_events",
        "SELECT world.bond_recompute('alpha', 'owner', now(), NULL, NULL, NULL)",
        "SELECT world.recompute_friendship('alpha', 'beta', now())",
        "SELECT world.recompute_taste_state('alpha', 3, now())",
        "SELECT world.forget_taste_quotes('alpha', 3, 'x')",
        "SELECT world.record_taste_disagreement(3, 'msg:x', '1', NULL, NULL)",
        "SELECT world.set_taste_topic_stopped(3, true, 'msg:x', NULL)",
        "SELECT * FROM world.bond_persons('alpha')",
    ] {
        batch! { app, "BEGIN" };
        let code = match app.execute(&named(sql), &[]).await {
            Ok(rows) => format!("{rows} rows"),
            Err(error) => error
                .code()
                .map_or_else(|| error.to_string(), |code| code.code().to_owned()),
        };
        batch! { app, "ROLLBACK" };
        seen.push(format!("{sql}: {code}"));
    }
    seen
}

#[tokio::test]
async fn each_role_may_do_after_the_upgrade_what_it_could_before() {
    let (store, c) = filled().await;
    let app = connect_pg(&store.app_dsn("lina")).await;
    let readers = [
        ("alpha", ""),
        ("alpha", "owner"),
        ("beta", ""),
        ("gamma", ""),
        ("", ""),
    ];
    let mut before = Vec::new();
    for (agent, holder) in readers {
        before.push(access(&app, false, agent, holder).await);
    }
    store.migrate("lina");
    for ((agent, holder), before) in readers.into_iter().zip(&before) {
        eq! { &access(&app, true, agent, holder).await, before, "agent {agent:?} for {holder:?}" };
    }
    // The owner agent reads its own, another agent and no agent read nothing of it.
    ok! { before[0][4].ends_with("1 Some(\"alpha\")"), "{}", before[0][4] };
    ok! { before[2][4].ends_with("1 1 Some(\"beta\")"), "{}", before[2][4] };
    for nobody in &before[3..] {
        ok! { nobody[..8].iter().all(|line| line.ends_with("0 0 None")), "{nobody:?}" };
    }

    // For another person none of it is open: memory keeps these records for the owner.
    let person: i64 = q1! { c, "INSERT INTO memory.people (name, owner) VALUES ('Second Person', false) RETURNING person_id" };
    ex! { app, "SELECT set_config('lina.agent_id', 'alpha', false), set_config('lina.holder', $1, false)", format!("roster:{person}") };
    for table in [
        "bonds",
        "bond_events",
        "friendships",
        "friendship_events",
        "tastes",
        "taste_evidence",
        "taste_events",
        "taste_voice_measurements",
    ] {
        let rows: i64 = q1! { app, &format!("SELECT count(*) FROM memory.{table}") };
        eq! { rows, 0, "{table}" };
    }

    // The functions a helper calls inside the owner's functions stay closed to the server's role.
    let open: Vec<String> = rows! { c, "SELECT p.oid::regprocedure::text FROM pg_proc AS p
        WHERE p.proname = ANY (ARRAY['mood_pace_of', 'witness_of', 'lock_episode', 'is_whereabouts_place', 'are_real_whereabouts',
                'whereabouts_episode_stats', 'recompute_whereabouts_state', 'forget_whereabouts_quotes', 'record_heard_account',
                'record_post_read', 'record_friendship_signal', 'apply_peer_updates', 'is_real_taste', 'forms_while_off'])
            AND (has_function_privilege('lina_app', p.oid, 'EXECUTE')
                OR EXISTS (SELECT FROM aclexplode(coalesce(p.proacl, acldefault('f', p.proowner))) AS a WHERE a.grantee = 0))" };
    eq! { open, Vec::<String>::new() };
}

/// The code and words of the refusal of `sql`, which must be refused.
async fn refusal(c: &Client, sql: &str) -> (String, String) {
    batch! { c, "BEGIN" };
    let refused = c.batch_execute(sql).await;
    batch! { c, "ROLLBACK" };
    let refused = refused.expect_err(sql);
    let refused = refused.as_db_error().unwrap();
    (
        refused.code().code().to_owned(),
        refused.message().to_owned(),
    )
}

/// Writes the guards refuse to the record labelled `label`: first those of the server's role, then those of anyone.
fn guarded(label: &str, [records, evidence, events, id]: [&str; 4]) -> [Vec<String>; 2] {
    let of = format!("(SELECT id FROM {records} WHERE label = '{label}')");
    [
        vec![
            format!("UPDATE {records} SET contested = true WHERE label = '{label}'"),
            format!("DELETE FROM {records} WHERE label = '{label}'"),
            format!("UPDATE {evidence} SET note = 'other' WHERE {id} = {of}"),
            format!("DELETE FROM {evidence} WHERE {id} = {of}"),
            format!(
                "INSERT INTO {events} (agent_id, {id}, reason, changed_by) VALUES ('alpha', {of}, 'adopted', 'world')"
            ),
        ],
        vec![
            format!("UPDATE {records} SET entry_mode = 'legacy' WHERE label = '{label}'"),
            format!("UPDATE {records} SET label = 'other name' WHERE label = '{label}'"),
            format!("UPDATE {events} SET note = 'other' WHERE {id} = {of}"),
            format!("DELETE FROM {events} WHERE {id} = {of}"),
        ],
    ]
}

/// Tastes and whereabouts were guarded by one set of functions. Each owner has its own now, with the same refusals.
#[tokio::test]
async fn both_halves_refuse_what_the_one_table_refused_in_the_same_words() {
    const OLD: [&str; 4] = [
        "world.tastes",
        "world.taste_evidence",
        "world.taste_events",
        "taste_id",
    ];
    const TASTES: [&str; 4] = [
        "memory.tastes",
        "memory.taste_evidence",
        "memory.taste_events",
        "taste_id",
    ];
    const PLACES: [&str; 4] = [
        "world.whereabouts",
        "world.whereabouts_evidence",
        "world.whereabouts_events",
        "whereabouts_id",
    ];
    const UNCITED: &str = "INSERT INTO world.taste_evidence (agent_id, taste_id, journal_uid, message_uids, observed_on, route, sign, weight)
        SELECT 'alpha', id, 'nowhere', ARRAY['t1'], CURRENT_DATE, 'outcome', 1, 0.15 FROM world.tastes WHERE label = 'grid sorting'";
    const ORIGIN: [&str; 2] = [
        "UPDATE world.friendships SET origin = 'real'",
        "UPDATE world.friendship_events SET origin = 'real'",
    ];
    let (store, c) = filled().await;
    let app = connect_pg(&store.app_dsn("lina")).await;
    batch! { app, "SET lina.agent_id = 'alpha'" };
    let refusals = async |label: &str, tables: [&str; 4]| {
        let mut said = Vec::new();
        let [by_app, by_anyone] = guarded(label, tables);
        for sql in &by_app {
            said.push(refusal(&app, sql).await);
        }
        for sql in &by_anyone {
            said.push(refusal(&c, sql).await);
        }
        said
    };
    let (taste, place) = ("quiet jazz", "lantern cafe");
    let before = [refusals(taste, OLD).await, refusals(place, OLD).await];
    let uncited = refusal(&app, UNCITED).await;
    let mut origin = Vec::new();
    for sql in ORIGIN {
        origin.push(refusal(&c, sql).await);
    }

    store.migrate("lina");

    let after = [refusals(taste, TASTES).await, refusals(place, PLACES).await];
    eq! { after, before };
    eq! { refusal(&app, &now_in_memory(UNCITED)).await, uncited };
    for (sql, before) in ORIGIN.into_iter().zip(origin) {
        eq! { refusal(&c, &now_in_memory(sql)).await, before };
    }

    // A cited message is locked until the evidence is stored, so a forget cannot come in between.
    batch! { app, "BEGIN" };
    ex! { app, "INSERT INTO memory.taste_evidence (agent_id, taste_id, journal_uid, message_uids, observed_on, route, sign, weight)
    SELECT 'alpha', id, 'j2', ARRAY['t1'], CURRENT_DATE, 'outcome', 1, 0.15 FROM memory.tastes WHERE label = 'grid sorting'" };
    let forget = refusal(
        &c,
        "SELECT FROM talk.messages WHERE uid = 'j2' FOR UPDATE NOWAIT",
    )
    .await;
    batch! { app, "ROLLBACK" };
    eq! { forget.0, SqlState::LOCK_NOT_AVAILABLE.code() };

    // Taking World away leaves the guards of memory: only its switch and the agent's display setting are asked there.
    let asked: Vec<String> = rows! { c, "SELECT DISTINCT p.proname::text FROM pg_trigger AS t
        JOIN pg_class AS r ON r.oid = t.tgrelid JOIN pg_proc AS p ON p.oid = t.tgfoid
        WHERE NOT t.tgisinternal AND r.relnamespace = 'memory'::regnamespace AND p.pronamespace = 'world'::regnamespace
        ORDER BY 1" };
    eq! { asked, ["feeling_rule_ended", "refuse_evidence_while_off", "refuse_while_off"] };
}

#[tokio::test]
async fn forgetting_and_corrections_reach_the_moved_records() {
    let (store, c) = filled().await;
    store.migrate("lina");
    let held = "SELECT jsonb_build_array(
        (SELECT count(*) FROM memory.taste_evidence WHERE note = 'I like quiet jazz.'),
        (SELECT count(*) FROM world.whereabouts_evidence WHERE note = 'often at the lantern cafe'),
        (SELECT count(*) FROM memory.bonds WHERE mood_about = 'Thank you, that helped'))";
    let quoted: Value = q1! { c, held };
    ok! { quoted[0] != 0 && quoted[1] != 0 && quoted[2] != 0, "{quoted}" };
    // The person takes back a taste, and corrects where the agent spends its time.
    let app = connect_pg(&store.app_dsn("lina")).await;
    batch! { app, "SET lina.agent_id = 'alpha'" };
    for (sql, table) in [
        (
            "SELECT memory.record_taste_disagreement(id, 'msg:no', '1', NULL, NULL) FROM memory.tastes WHERE label = 'quiet jazz'",
            "memory.taste_events",
        ),
        (
            "SELECT world.record_whereabouts_fact_correction(id, 'msg:fix', '1', NULL, NULL) FROM world.whereabouts WHERE label = 'harbor library'",
            "world.whereabouts_events",
        ),
    ] {
        let count = format!("SELECT count(*) FROM {table}");
        let was: i64 = q1! { c, &count };
        ex! { app, sql };
        let is: i64 = q1! { c, &count };
        ok! { is > was, "{table}" };
    }
    let other = connect_pg(&store.app_dsn("lina")).await;
    batch! { other, "SET lina.agent_id = 'beta'" };
    for sql in [
        "SELECT memory.record_taste_disagreement(3, 'msg:no', '1', NULL, NULL)",
        "SELECT world.record_whereabouts_disagreement(4, 'msg:no', '1', NULL, NULL)",
    ] {
        eq! { other.execute(sql, &[]).await.unwrap_err().code(), Some(&SqlState::CHECK_VIOLATION) };
    }

    batch! { c, "UPDATE talk.messages SET forgotten_at = now(), content = '' WHERE uid IN ('alpha:cited', 'alpha:said', 'alpha:thanks')" };

    let left: Value = q1! { c, held };
    eq! { left, serde_json::json!([0, 0, 0]) };
}
