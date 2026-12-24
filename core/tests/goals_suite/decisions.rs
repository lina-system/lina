//! A copy the core keeps before a command deletes or writes over files is a decision row, and the owner undoes the
//! command from that row (lina#609): the files come back byte for byte, never over a newer change, and a kept copy
//! past its time or above its room is removed as a row of its own.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use lina_core::permissions::decision;
use lina_core::permissions::keep::{self, Handle, Place};
use lina_core::store::{AgentId, Store};
use reqwest::Method;
use serde_json::Value;
use uuid::Uuid;

use crate::magpie::Magpie;
use crate::server::{Core, OWNER_ADDRESS};
use crate::{api_json, db_init, owner, start_gated, store, tmp_dir};

fn files(dir: &Path) -> BTreeMap<PathBuf, Vec<u8>> {
    let mut out = BTreeMap::new();
    let mut pending = vec![dir.to_owned()];
    while let Some(d) = pending.pop() {
        for e in fs::read_dir(&d).into_iter().flatten().flatten() {
            let p = e.path();
            if p.is_dir() {
                pending.push(p)
            } else {
                out.insert(p.clone(), fs::read(&p).unwrap());
            }
        }
    }
    out
}

/// A folder of its own for the files a test changes: an empty repository, so the scope a command gets is this folder
/// and not a checkout the test happens to run in.
fn work(name: &str) -> PathBuf {
    let dir = tmp_dir(name);
    let made = std::process::Command::new("git")
        .args(["init", "-q"])
        .current_dir(&dir)
        .status()
        .unwrap();
    assert!(made.success());
    dir
}

/// Keeps what `command` changes in `work`, writes its row for alpha naming `rule`, and gives the row and its handle.
async fn kept(s: &Store, core: &Core, work: &Path, command: &str, rule: &str) -> (i64, Handle) {
    let kept = core.home.join(keep::FOLDER);
    let place = Place {
        workdir: work,
        home: None,
        scratch: None,
        kept: &kept,
    };
    let handle = keep::command(command, &place)
        .unwrap()
        .unwrap_or_else(|| panic!("nothing kept for {command}"));
    let id = s
        .scoped(&AgentId::new("alpha"), async |tx| {
            decision::kept_approved(
                tx,
                &AgentId::new("alpha"),
                Uuid::new_v4(),
                command,
                &[rule],
                &handle,
            )
            .await
        })
        .await
        .unwrap();
    (id, handle)
}

async fn settle(s: &Store, core: &Core, id: i64, handle: &Handle) {
    let after = keep::prints(&core.home.join(keep::FOLDER), handle);
    s.scoped(&AgentId::new("alpha"), async |tx| {
        decision::settle(tx, id, &after).await
    })
    .await
    .unwrap();
}

async fn undo(core: &Core, id: i64) -> (u16, Value) {
    api_json(
        core,
        Method::POST,
        &format!("/decisions/{id}/undo"),
        Some(OWNER_ADDRESS),
        None,
    )
    .await
}

#[tokio::test]
async fn a_kept_delete_is_undone_from_its_row_byte_for_byte_and_never_over_a_newer_change() {
    let db = db_init("decisions_undo", &["alpha"]);
    let magpie = Magpie::start(Vec::new());
    let (core, _) = start_gated(&db, &magpie, "decisions_undo");
    let s = store(&db, 2).await;
    let work = work("decisions_undo_work");
    fs::create_dir_all(work.join("data/deep")).unwrap();
    fs::write(work.join("data/a.txt"), "alpha").unwrap();
    fs::write(
        work.join("data/deep/b.bin"),
        (0..=255u8).collect::<Vec<_>>(),
    )
    .unwrap();
    let before = files(&work);

    let (id, handle) = kept(&s, &core, &work, "rm -r data", "recursive_delete").await;
    fs::remove_dir_all(work.join("data")).unwrap();
    let (st, body) = undo(&core, id).await;
    assert!(
        st == 409
            && body["error"]["message"]
                .as_str()
                .unwrap()
                .contains("has not ended"),
        "{st} {body}"
    );

    settle(&s, &core, id, &handle).await;
    fs::create_dir_all(work.join("data")).unwrap();
    fs::write(work.join("data/new.txt"), "newer").unwrap();
    let (st, body) = undo(&core, id).await;
    assert!(
        st == 409
            && body["error"]["message"]
                .as_str()
                .unwrap()
                .contains("changed after the command"),
        "{st} {body}"
    );
    assert_eq!(
        fs::read_to_string(work.join("data/new.txt")).unwrap(),
        "newer"
    );

    fs::remove_dir_all(work.join("data")).unwrap();
    let (st, body) = undo(&core, id).await;
    assert_eq!(st, 200, "{body}");
    assert_eq!(files(&work), before);
    let by = body["undone_by"].as_i64().unwrap();
    let (kind, spent): (String, Option<i64>) = s
        .shared(async |tx| {
            let k = tx
                .query_one(
                    "SELECT kind FROM permissions.decisions WHERE decision_id = $1",
                    &[&by],
                )
                .await?
                .get(0);
            Ok((
                k,
                tx.query_one(
                    "SELECT spent_by FROM permissions.decisions WHERE decision_id = $1",
                    &[&id],
                )
                .await?
                .get(0),
            ))
        })
        .await
        .unwrap();
    assert_eq!((kind.as_str(), spent), ("undone", Some(by)));

    let (st, body) = undo(&core, id).await;
    assert!(
        st == 409
            && body["error"]["message"]
                .as_str()
                .unwrap()
                .contains("already used up"),
        "{st} {body}"
    );
    assert_eq!(undo(&core, i64::MAX).await.0, 404);
    let (st, _) = api_json(
        &core,
        Method::POST,
        &format!("/decisions/{id}/undo"),
        None,
        None,
    )
    .await;
    assert_eq!(st, 403);
}

/// Each rule of a recursive delete (lina#612) runs on a kept copy: the command deletes for real, its row names the rule
/// and the kept copy, and the undo from that row puts every file back byte for byte.
#[tokio::test]
async fn each_recursive_delete_rule_is_undone_from_its_row() {
    let db = db_init("decisions_rules", &["alpha"]);
    let magpie = Magpie::start(Vec::new());
    let (core, _) = start_gated(&db, &magpie, "decisions_rules");
    let s = store(&db, 2).await;
    let work = work("decisions_rules_work");
    for (text, rule) in [
        ("rm -rf build".to_owned(), "recursive_delete"),
        (format!("rm {}/notes.txt", work.display()), "delete_in_root"),
        ("find build -name '*.o' -delete".to_owned(), "find_delete"),
        (
            "find build -name '*.o' -exec rm {} +".to_owned(),
            "find_exec_rm",
        ),
        (
            "ls build/*.o build/sub/*.o | xargs rm -f".to_owned(),
            "xargs_rm",
        ),
        (
            "find build -name '*.o' -{delete,print}".to_owned(),
            "find_dynamic",
        ),
    ] {
        fs::create_dir_all(work.join("build/sub")).unwrap();
        fs::write(work.join("build/a.o"), "a").unwrap();
        fs::write(work.join("build/sub/b.o"), [0u8, 159, 255]).unwrap();
        fs::write(work.join("notes.txt"), "notes").unwrap();
        let before = files(&work);
        let (id, handle) = kept(&s, &core, &work, &text, rule).await;
        let ran = std::process::Command::new("bash")
            .args(["-c", &text])
            .current_dir(&work)
            .status()
            .unwrap();
        assert!(ran.success() && files(&work) != before, "{text}");
        settle(&s, &core, id, &handle).await;
        let evidence: Value = s
            .shared(async |tx| {
                let r = tx
                    .query_one(
                        "SELECT evidence FROM permissions.decisions WHERE decision_id = $1",
                        &[&id],
                    )
                    .await?;
                Ok(r.get(0))
            })
            .await
            .unwrap();
        assert_eq!(evidence["rules"], serde_json::json!([rule]), "{text}");
        let (st, body) = undo(&core, id).await;
        assert_eq!(st, 200, "{text}: {body}");
        assert_eq!(files(&work), before, "{text}");
    }
}

/// Every decision row, whole, as text.
async fn rows(s: &Store) -> String {
    s.shared(async |tx| {
        let r = tx
            .query(
                "SELECT row_to_json(d)::text FROM permissions.decisions d ORDER BY decision_id",
                &[],
            )
            .await?;
        Ok(r.iter()
            .map(|r| r.get::<_, String>(0))
            .collect::<Vec<_>>()
            .join("\n"))
    })
    .await
    .unwrap()
}

#[tokio::test]
async fn a_kept_copy_s_rows_and_undo_answers_name_paths_never_what_the_files_hold() {
    let db = db_init("decisions_contents", &["alpha"]);
    let magpie = Magpie::start(Vec::new());
    let (core, _) = start_gated(&db, &magpie, "decisions_contents");
    let s = store(&db, 2).await;
    let work = work("decisions_contents_work");
    let secrets = [
        "API_KEY=sk-kept-never-shown-4417",
        "the owner's private note 9182",
    ];
    fs::write(work.join(".env"), secrets[0]).unwrap();
    fs::write(work.join("notes.txt"), secrets[1]).unwrap();
    let shown = |text: &str| {
        secrets
            .iter()
            .chain(&["sk-newer-never-shown-5520"])
            .any(|x| text.contains(x))
    };

    let (id, handle) = kept(&s, &core, &work, "rm -f .env notes.txt", "recursive_delete").await;
    fs::remove_file(work.join(".env")).unwrap();
    fs::remove_file(work.join("notes.txt")).unwrap();
    settle(&s, &core, id, &handle).await;
    fs::write(work.join(".env"), "API_KEY=sk-newer-never-shown-5520").unwrap();
    let (st, body) = undo(&core, id).await;
    assert_eq!(st, 409, "{body}");
    assert!(
        body.to_string().contains(".env") && !shown(&body.to_string()),
        "{body}"
    );

    fs::remove_file(work.join(".env")).unwrap();
    let (st, body) = undo(&core, id).await;
    assert_eq!(st, 200, "{body}");
    assert!(!shown(&body.to_string()), "{body}");
    assert_eq!(fs::read_to_string(work.join(".env")).unwrap(), secrets[0]);
    let all = rows(&s).await;
    let root = handle.roots[0].path.display().to_string();
    assert!(all.contains(&root) && !shown(&all), "{all}");
}

fn texts(value: &Value, found: &mut Vec<String>) {
    match value {
        Value::String(text) => found.push(text.clone()),
        Value::Array(items) => items.iter().for_each(|item| texts(item, found)),
        Value::Object(fields) => fields.values().for_each(|field| texts(field, found)),
        _ => {}
    }
}

#[tokio::test]
async fn the_evidence_each_writer_leaves_holds_rule_names_kept_paths_and_ids_and_no_other_text() {
    let db = db_init("decisions_evidence", &["alpha"]);
    let magpie = Magpie::start(Vec::new());
    let (core, _) = start_gated(&db, &magpie, "decisions_evidence");
    let s = store(&db, 2).await;
    let work = work("decisions_evidence_work");
    let held = "the owner's synthetic note 6031";
    let alpha = AgentId::new("alpha");

    fs::write(work.join("notes.txt"), held).unwrap();
    let (undone, handle) = kept(&s, &core, &work, "rm -f notes.txt", "recursive_delete").await;
    fs::remove_file(work.join("notes.txt")).unwrap();
    settle(&s, &core, undone, &handle).await;
    assert_eq!(undo(&core, undone).await.0, 200);
    let (_, removed) = kept(&s, &core, &work, "echo new > notes.txt", "overwrite").await;
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs();
    let later = i64::try_from(now).unwrap() + 7200;
    let store_of_copies = core.home.join(keep::FOLDER);
    decision::sweep_within(
        &s,
        &store_of_copies,
        later,
        Duration::from_secs(3600),
        1 << 30,
    )
    .await;
    let refused = format!("write engine/config.yml with {held}");
    s.scoped(&alpha, async |tx| {
        decision::refused(
            tx,
            &alpha,
            Uuid::new_v4(),
            &refused,
            "it would change the engine's state",
        )
        .await
    })
    .await
    .unwrap();

    let rows: Vec<(String, Value)> = s
        .shared(async |tx| {
            let rows = tx
                .query(
                    "SELECT kind, evidence FROM permissions.decisions ORDER BY decision_id",
                    &[],
                )
                .await?;
            Ok(rows.iter().map(|r| (r.get(0), r.get(1))).collect())
        })
        .await
        .unwrap();
    let kinds: Vec<&str> = rows.iter().map(|(kind, _)| kind.as_str()).collect();
    assert_eq!(kinds, ["kept", "undone", "kept", "removed", "refused"]);
    let mut found = Vec::new();
    rows.iter()
        .for_each(|(_, evidence)| texts(evidence, &mut found));
    found.sort();
    found.dedup();
    let mut named = vec![
        "overwrite".to_owned(),
        "recursive_delete".to_owned(),
        handle.roots[0].path.display().to_string(),
        removed.roots[0].path.display().to_string(),
    ];
    named.sort();
    named.dedup();
    assert_eq!(found, named);
}

#[tokio::test]
async fn kept_copies_past_their_time_or_above_their_room_are_removed_each_as_a_row() {
    let db = db_init("decisions_sweep", &["alpha"]);
    let magpie = Magpie::start(Vec::new());
    let (core, _) = start_gated(&db, &magpie, "decisions_sweep");
    let s = store(&db, 2).await;
    let work = work("decisions_sweep_work");
    let mut rows = Vec::new();
    for n in 0..3 {
        fs::write(work.join("notes.txt"), vec![b'x'; 1000 + n]).unwrap();
        let (id, handle) = kept(&s, &core, &work, "echo new > notes.txt", "recursive_delete").await;
        rows.push((id, handle));
    }
    let kept = core.home.join(keep::FOLDER);
    let now = i64::try_from(
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_secs(),
    )
    .unwrap();
    // Room for all but what the two older copies alone hold: they go, oldest first.
    let room =
        keep::store_size(&kept) - keep::room(&kept, &rows[0].1) - keep::room(&kept, &rows[1].1);
    decision::sweep_within(&s, &kept, now, Duration::from_secs(3600), room).await;
    assert_eq!(removed(&s).await, vec![rows[0].0, rows[1].0]);
    assert!(
        !keep::stored(&kept, rows[0].1.id).exists() && keep::stored(&kept, rows[2].1.id).exists()
    );
    // A day later than its time, the last one goes too.
    decision::sweep_within(&s, &kept, now + 7200, Duration::from_secs(3600), 1 << 30).await;
    assert_eq!(removed(&s).await, vec![rows[0].0, rows[1].0, rows[2].0]);
    assert!(!keep::stored(&kept, rows[2].1.id).exists());
    let (st, body) = undo(&core, rows[2].0).await;
    assert!(
        st == 409
            && body["error"]["message"]
                .as_str()
                .unwrap()
                .contains("already used up"),
        "{st} {body}"
    );
}

#[tokio::test]
async fn overlapping_sweeps_spend_each_copy_once_and_leave_room_for_the_newer_copy() {
    let db = db_init("sweep_overlap", &["alpha"]);
    let magpie = Magpie::start(Vec::new());
    let (core, _) = start_gated(&db, &magpie, "sweep_overlap");
    let s = store(&db, 4).await;
    let work = work("sweep_overlap_work");
    let dir = core.home.join(keep::FOLDER);
    let mut copies = Vec::new();
    for content in ["first", "second", "third"] {
        fs::write(work.join("notes"), content).unwrap();
        copies.push(kept(&s, &core, &work, "echo new > notes", "overwrite").await);
    }
    let room = keep::store_size(&dir) - keep::room(&dir, &copies[0].1);
    let sweep = |now| decision::sweep_within(&s, &dir, now, Duration::from_secs(3600), room);
    tokio::join!(sweep(0), sweep(0));
    sweep(0).await;
    assert_eq!(removed(&s).await, [copies[0].0]);
    assert!(!keep::stored(&dir, copies[0].1.id).exists());
    for (_, handle) in &copies[1..] {
        assert!(keep::stored(&dir, handle.id).exists());
    }
    tokio::join!(sweep(i64::MAX), sweep(i64::MAX));
    sweep(i64::MAX).await;
    assert_eq!(
        removed(&s).await,
        copies.iter().map(|(id, _)| *id).collect::<Vec<_>>()
    );
    let links = "SELECT count(*) FROM permissions.decisions k
        JOIN permissions.decisions r ON r.decision_id = k.spent_by
        WHERE k.kind = 'kept' AND r.kind = 'removed'
          AND (r.evidence->>'decision')::bigint = k.decision_id";
    let linked = s
        .shared(async |tx| Ok(tx.query_one(links, &[]).await?.get::<_, i64>(0)))
        .await
        .unwrap();
    assert_eq!(linked, 3);
}

#[tokio::test]
async fn a_sweep_and_an_undo_cannot_both_spend_the_same_copy() {
    let db = db_init("sweep_undo", &["alpha"]);
    let magpie = Magpie::start(Vec::new());
    let (core, _) = start_gated(&db, &magpie, "sweep_undo");
    let s = store(&db, 2).await;
    let work = work("sweep_undo_work");
    let dir = core.home.join(keep::FOLDER);
    let notes = work.join("notes");
    fs::write(&notes, b"before").unwrap();
    let (id, handle) = kept(&s, &core, &work, "echo new > notes", "overwrite").await;
    fs::write(&notes, b"new").unwrap();
    settle(&s, &core, id, &handle).await;
    let (undo, ()) = tokio::join!(
        decision::undo(&s, &dir, id),
        decision::sweep(&s, &dir, i64::MAX)
    );
    let by = match undo.unwrap() {
        Ok(by) => {
            assert_eq!(fs::read(&notes).unwrap(), b"before");
            assert!(removed(&s).await.is_empty());
            by
        }
        Err(decision::Unundone::Spent(by)) => {
            assert_eq!(fs::read(&notes).unwrap(), b"new");
            assert_eq!(removed(&s).await, [id]);
            by
        }
        Err(other) => panic!("{}", other.why()),
    };
    assert!(
        matches!(decision::undo(&s, &dir, id).await.unwrap(), Err(decision::Unundone::Spent(again)) if again == by)
    );
}

#[tokio::test]
async fn a_sweep_counts_the_space_freed_by_another_undo_before_removing_the_oldest_copy() {
    for (name, still_over) in [("space_fits", false), ("space_over", true)] {
        let db = db_init(name, &["alpha"]);
        let magpie = Magpie::start(Vec::new());
        let (core, _) = start_gated(&db, &magpie, name);
        let s = store(&db, 4).await;
        let dir = core.home.join(keep::FOLDER);
        let save = async |text: &str| {
            let root = work(&format!("{name}_{text}"));
            let path = root.join("notes");
            fs::write(&path, text).unwrap();
            let (id, handle) = kept(&s, &core, &root, "echo new > notes", "overwrite").await;
            fs::write(&path, b"new").unwrap();
            settle(&s, &core, id, &handle).await;
            (id, path)
        };
        let (first, original) = save("first").await;
        let limit = keep::store_size(&dir);
        let (second, restored) = save("other").await;
        let survivor = if still_over {
            save("third").await
        } else {
            (first, original)
        };
        assert!(keep::store_size(&dir) > limit);

        let sweep = s.shared(async |tx| {
            tx.query_one("SELECT decision_id FROM permissions.decisions WHERE decision_id = $1 FOR UPDATE", &[&first]).await?;
            let sweep = tokio::spawn({
                let s = s.clone();
                let dir = dir.clone();
                async move { decision::sweep_within(&s, &dir, 0, Duration::from_secs(3600), limit).await }
            });
            // Only the sweep can be waiting on this transaction's row lock.
            let waiting = "SELECT EXISTS (SELECT FROM pg_locks WHERE NOT granted AND pg_backend_pid() = ANY(pg_blocking_pids(pid)))";
            let until = std::time::Instant::now() + Duration::from_secs(5);
            while !tx.query_one(waiting, &[]).await?.get::<_, bool>(0) {
                assert!(std::time::Instant::now() < until, "sweep never reached the oldest copy");
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            decision::undo(&s, &dir, second).await?.unwrap();
            assert_eq!(fs::read(&restored).unwrap(), b"other");
            assert_eq!(keep::store_size(&dir) > limit, still_over);
            Ok(sweep)
        }).await.unwrap();
        sweep.await.unwrap();
        assert_eq!(
            removed(&s).await,
            Vec::from_iter(still_over.then_some(first))
        );
        assert_eq!(keep::store_size(&dir), limit);
        decision::undo(&s, &dir, survivor.0).await.unwrap().unwrap();
        assert_eq!(
            fs::read(survivor.1).unwrap(),
            if still_over { b"third" } else { b"first" }
        );
    }
}

async fn removed(s: &Store) -> Vec<i64> {
    s.shared(async |tx| {
        let r = tx.query("SELECT (evidence->>'decision')::bigint FROM permissions.decisions WHERE kind = 'removed' ORDER BY decision_id", &[]).await?;
        Ok(r.iter().map(|r| r.get::<_, i64>(0)).collect())
    })
    .await
    .unwrap()
}

#[tokio::test]
async fn daily_sweep_applies_the_configured_store_limits_and_logs_each_removal() {
    if std::env::var_os("TEST_RETENTION_CHILD").is_none() {
        let status = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", std::thread::current().name().unwrap()])
            .env("TEST_RETENTION_CHILD", "1")
            .env("LINA_KEEP_DAYS", "2")
            .env("LINA_KEEP_STORE_BYTES", "1048576")
            .status()
            .unwrap();
        assert!(status.success());
        return;
    }
    let db = db_init("decisions_limits", &["alpha"]);
    let magpie = Magpie::start(Vec::new());
    let (core, _) = start_gated(&db, &magpie, "decisions_limits");
    let s = store(&db, 2).await;
    let work = work("decisions_limits_work");
    let dir = core.home.join(keep::FOLDER);
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs() as i64;
    fs::write(work.join("notes.txt"), vec![b'x'; 2 << 20]).unwrap();
    let (large, first) = kept(&s, &core, &work, "echo new > notes.txt", "overwrite").await;
    decision::sweep(&s, &dir, now).await;
    assert!(!keep::stored(&dir, first.id).exists());
    fs::write(work.join("notes.txt"), b"small").unwrap();
    let (small, second) = kept(&s, &core, &work, "echo new > notes.txt", "overwrite").await;
    decision::sweep(&s, &dir, now + 86_400).await;
    assert!(keep::stored(&dir, second.id).exists());
    decision::sweep(&s, &dir, now + 3 * 86_400).await;
    assert!(!keep::stored(&dir, second.id).exists());
    assert_eq!(removed(&s).await, [large, small]);
}

#[tokio::test]
async fn a_node_recovers_its_own_completed_copy_after_losing_its_store() {
    use lina_core::nodes;
    use sha2::{Digest, Sha256};
    if let Ok(url) = std::env::var("TEST_KEPT_URL") {
        let local = PathBuf::from(std::env::var_os("TEST_KEPT_DIR").unwrap());
        assert!(url.starts_with("http://127.0.0.1:"));
        assert!(local.starts_with(env!("CARGO_TARGET_TMPDIR")));
        assert!(!local.exists());
        let client = lina_core::http_client::builder()
            .no_proxy()
            .build()
            .unwrap();
        let list = client.get(&url).bearer_auth("north").send().await.unwrap();
        assert_eq!(list.status(), 200);
        let copies: Vec<Value> = list.json().await.unwrap();
        assert_eq!(copies.len(), 1);
        let id = Uuid::parse_str(copies[0]["snapshot"].as_str().unwrap()).unwrap();
        let digest = copies[0]["digest"].as_str().unwrap();
        let data = client
            .get(format!("{url}/{id}"))
            .bearer_auth("north")
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .bytes()
            .await
            .unwrap();
        let mut changed = data.to_vec();
        changed.insert(0, b' ');
        assert!(keep::archive::unpack(&local, id, digest, &changed).is_err());
        assert!(!local.exists());
        let recovered = keep::archive::unpack(&local, id, digest, &data).unwrap();
        assert_eq!(recovered.roots.len(), 1);
        let root = &recovered.roots[0].path;
        assert!(root.starts_with(env!("CARGO_TARGET_TMPDIR")));
        let result = keep::restore(&local, &recovered);
        if std::env::var_os("TEST_KEPT_CHANGED").is_some() {
            let why = result.unwrap_err();
            assert!(
                matches!(&why, keep::Unrestored::Changed(paths) if paths.contains(&root.join("notes"))),
                "{why:?}"
            );
        } else {
            result.unwrap();
        }
        return;
    }
    let db = db_init("node_kept", &["alpha"]);
    let magpie = Magpie::start(Vec::new());
    let (core, _) = start_gated(&db, &magpie, "node_kept");
    let s = store(&db, 2).await;
    use std::os::unix::fs::PermissionsExt;
    let mut machines = BTreeMap::new();
    for name in ["north", "south"] {
        let machine = s
            .shared(async |tx| {
                nodes::machine_invite(
                    tx,
                    name,
                    &AgentId::new("alpha"),
                    name,
                    Duration::from_secs(600),
                )
                .await?
                .unwrap();
                nodes::machine_join(tx, name, name).await
            })
            .await
            .unwrap()
            .unwrap();
        machines.insert(name, machine.0);
    }
    let dir = work("node_kept_work");
    let local = tmp_dir("node_kept_home").join(keep::FOLDER);
    let path = dir.join("notes");
    fs::write(&path, b"original").unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o751)).unwrap();
    let mut handle = keep::command(
        "echo new > notes",
        &Place {
            workdir: &dir,
            home: None,
            scratch: None,
            kept: &local,
        },
    )
    .unwrap()
    .unwrap();
    fs::write(&path, b"new").unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
    handle.after = Some(keep::prints(&local, &handle));
    let body = fs::read(keep::stored(&local, handle.id)).unwrap();
    let client = lina_core::http_client::builder()
        .no_proxy()
        .build()
        .unwrap();
    let url = format!(
        "{}/node/kept/{}",
        core.agents.strip_suffix("/agents").unwrap(),
        handle.id
    );
    let put = |token: &str, bytes: &[u8]| {
        client
            .put(&url)
            .bearer_auth(token)
            .header(
                "x-lina-sha256",
                base16ct::lower::encode_string(&Sha256::digest(bytes)),
            )
            .body(bytes.to_vec())
            .send()
    };
    assert_eq!(put("north", &body).await.unwrap().status(), 422);
    let get = |token: &str| client.get(&url).bearer_auth(token).send();
    let bytes = keep::archive::pack(&local, &handle).unwrap();
    let digest = base16ct::lower::encode_string(&Sha256::digest(&bytes));
    let mut broken = bytes.clone();
    *broken.last_mut().unwrap() ^= 1;
    assert_eq!(put("north", &broken).await.unwrap().status(), 422);
    assert_eq!(
        put("north", &bytes[..bytes.len() - 1])
            .await
            .unwrap()
            .status(),
        422
    );
    assert_eq!(get("north").await.unwrap().status(), 404);
    assert_eq!(put("unknown", &bytes).await.unwrap().status(), 401);
    let server = core.home.join(keep::FOLDER);
    fs::create_dir_all(&server).unwrap();
    let blocked = server.join("nodes");
    fs::write(&blocked, b"blocked").unwrap();
    assert_eq!(put("north", &bytes).await.unwrap().status(), 507);
    assert_eq!(get("north").await.unwrap().status(), 404);
    fs::remove_file(&blocked).unwrap();
    let (first, retry) = tokio::join!(put("north", &bytes), put("north", &bytes));
    assert_eq!(first.unwrap().status(), 204);
    assert_eq!(retry.unwrap().status(), 204);
    let saved = blocked
        .join(machines["north"].to_string())
        .join(handle.id.to_string());
    let catalog = format!("{}/node/kept", core.agents.strip_suffix("/agents").unwrap());
    let list = |token: &str| client.get(&catalog).bearer_auth(token).send();
    assert_eq!(list("unknown").await.unwrap().status(), 401);
    assert_eq!(
        list("south").await.unwrap().json::<Value>().await.unwrap(),
        serde_json::json!([])
    );
    fs::write(&saved, &broken).unwrap();
    let receipts = list("north")
        .await
        .unwrap()
        .json::<Vec<Value>>()
        .await
        .unwrap();
    assert_eq!(receipts[0]["digest"], digest);
    assert_eq!(receipts[0]["snapshot"], handle.id.to_string());
    let older = client
        .get(format!("{catalog}?before={}", receipts[0]["decision"]))
        .bearer_auth("north")
        .send()
        .await
        .unwrap();
    assert_eq!(older.json::<Value>().await.unwrap(), serde_json::json!([]));
    assert_eq!(get("north").await.unwrap().status(), 500);
    assert_eq!(put("north", &bytes).await.unwrap().status(), 204);
    assert_eq!(get("south").await.unwrap().status(), 404);
    let mut other = bytes.clone();
    other.insert(0, b' ');
    assert_eq!(put("north", &other).await.unwrap().status(), 409);
    assert_eq!(put("south", &other).await.unwrap().status(), 204);
    let ids = s.shared(async |tx| {
        let rows = tx.query("SELECT decision_id FROM permissions.decisions WHERE kind='kept' ORDER BY decision_id", &[]).await?;
        Ok(rows.iter().map(|r| r.get::<_, i64>(0)).collect::<Vec<_>>())
    }).await.unwrap();
    assert_eq!(ids.len(), 2);
    let returned = get("north")
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .bytes()
        .await
        .unwrap();
    assert_eq!(returned.as_ref(), bytes);
    assert!(keep::archive::unpack(&local, handle.id, &digest, &other).is_err());
    let recovered = keep::archive::unpack(&local, handle.id, &digest, &returned).unwrap();
    assert_eq!(recovered, handle);
    fs::remove_dir_all(&local).unwrap();
    let mut restart = std::process::Command::new(std::env::current_exe().unwrap());
    restart
        .args(["--exact", std::thread::current().name().unwrap()])
        .env("TEST_KEPT_URL", &catalog)
        .env("TEST_KEPT_DIR", &local);
    assert!(restart.status().unwrap().success());
    assert_eq!(fs::read(&path).unwrap(), b"original");
    assert_eq!(
        fs::metadata(&path).unwrap().permissions().mode() & 0o777,
        0o751
    );
    fs::write(&path, b"later").unwrap();
    fs::remove_dir_all(&local).unwrap();
    assert!(
        restart
            .env("TEST_KEPT_CHANGED", "1")
            .status()
            .unwrap()
            .success()
    );
    assert_eq!(fs::read(&path).unwrap(), b"later");
    decision::sweep_within(
        &s,
        &server,
        0,
        Duration::from_secs(86400),
        other.len() as u64,
    )
    .await;
    assert_eq!(removed(&s).await, ids[..1]);
    assert!(!saved.exists());
    assert_eq!(
        list("north").await.unwrap().json::<Value>().await.unwrap(),
        serde_json::json!([])
    );
    assert_eq!(get("north").await.unwrap().status(), 404);
    assert_eq!(put("north", &bytes).await.unwrap().status(), 409);
    assert_eq!(get("south").await.unwrap().status(), 200);
    decision::sweep(&s, &server, i64::MAX).await;
    assert_eq!(removed(&s).await, ids);
    assert_eq!(get("south").await.unwrap().status(), 404);
}

#[tokio::test]
async fn refused_outside_folder_leaves_one_decision_row_without_a_todo_for_chat_and_task_paths() {
    let db = db_init("decisions_outside_refusal", &["alpha"]);
    let s = store(&db, 2).await;
    let alpha = AgentId::new("alpha");
    let chat = Uuid::new_v4();
    let other_chat = Uuid::new_v4();
    let command = "echo x > /outside/note.txt";
    let chat_folder = "/var/lina/scratch/chat";
    let task_folder = "/var/lina/tasks/task-1/work";
    let other_task_folder = "/var/lina/tasks/task-2/work";

    for (conversation, folder, other_scope, other_folder) in [
        (Some(chat), chat_folder, Some(other_chat), chat_folder),
        (None, task_folder, None, other_task_folder),
    ] {
        let first = s
            .scoped(&alpha, async |tx| {
                decision::refused_outside(
                    tx,
                    &alpha,
                    conversation,
                    command,
                    folder,
                    decision::SCRATCH_ONLY_REASON,
                )
                .await
            })
            .await
            .unwrap()
            .expect("first refusal inserts one decision row");
        let duplicate = s
            .scoped(&alpha, async |tx| {
                decision::refused_outside(
                    tx,
                    &alpha,
                    conversation,
                    command,
                    folder,
                    decision::SCRATCH_ONLY_REASON,
                )
                .await
            })
            .await
            .unwrap();
        assert_eq!(duplicate, None, "repeat refusal reuses the first row");

        let prior = s
            .scoped(&alpha, async |tx| {
                decision::prior_outside_refusal(tx, &alpha, conversation, command, folder).await
            })
            .await
            .unwrap();
        assert_eq!(
            prior,
            Some((first, decision::SCRATCH_ONLY_REASON.to_owned()))
        );

        let isolated = s
            .scoped(&alpha, async |tx| {
                decision::prior_outside_refusal(tx, &alpha, other_scope, command, other_folder)
                    .await
            })
            .await
            .unwrap();
        assert_eq!(isolated, None, "another conversation or folder is isolated");
    }

    type RefusedRow = (Option<Uuid>, String, String, String, Value, Option<Value>);
    let (rows, todos): (Vec<RefusedRow>, i64) = s
        .shared(async |tx| {
            let rows = tx
                .query(
                    "SELECT conversation_id, kind, what, choice, evidence, undo
                     FROM permissions.standing_decisions
                     WHERE kind = 'refused'
                     ORDER BY decision_id",
                    &[],
                )
                .await?
                .into_iter()
                .map(|r| (r.get(0), r.get(1), r.get(2), r.get(3), r.get(4), r.get(5)))
                .collect();
            let todos = tx
                .query_one("SELECT count(*) FROM goals.todos", &[])
                .await?
                .get(0);
            Ok((rows, todos))
        })
        .await
        .unwrap();
    assert_eq!(todos, 0, "no to-do or card opens");
    assert_eq!(rows.len(), 2, "{rows:?}");
    assert_eq!(rows[0].0, Some(chat));
    assert_eq!(rows[0].1, "refused");
    assert_eq!(rows[0].2, command);
    assert_eq!(rows[0].3, decision::SCRATCH_ONLY_REASON);
    assert_eq!(
        rows[0].4,
        serde_json::json!({"rule": decision::SCRATCH_ONLY, "folder": chat_folder})
    );
    assert_eq!(rows[0].5, None);
    assert_eq!(rows[1].0, None);
    assert_eq!(rows[1].1, "refused");
    assert_eq!(rows[1].2, command);
    assert_eq!(rows[1].3, decision::SCRATCH_ONLY_REASON);
    assert_eq!(
        rows[1].4,
        serde_json::json!({"rule": decision::SCRATCH_ONLY, "folder": task_folder})
    );
    assert_eq!(rows[1].5, None);
}

#[tokio::test]
async fn the_verdicts_of_one_chat_are_found_by_its_index_and_not_among_every_decision() {
    let db = db_init("decisions_of_turns", &["alpha"]);
    let s = store(&db, 1).await;
    let own = owner(&db).await;
    own.batch_execute(
        "INSERT INTO permissions.decisions (agent_id, conversation_id, kind, what, choice, evidence)
            SELECT 'alpha', md5('chat' || (n % 200)::text)::uuid, 'allowed', 'bash', 'fixture',
                jsonb_build_object('rule', 'policy.bash.read_only', 'call', 'c' || n::text,
                    'turn', md5('turn' || n::text)::uuid)
            FROM generate_series(1, 20000) AS n;
        ANALYZE permissions.decisions;",
    )
    .await
    .unwrap();
    let row = own
        .query_one(
            "SELECT conversation_id, (evidence ->> 'turn')::uuid, decision_id
             FROM permissions.decisions WHERE evidence ->> 'call' = 'c7'",
            &[],
        )
        .await
        .unwrap();
    let (chat, turn, id): (Uuid, Uuid, i64) = (row.get(0), row.get(1), row.get(2));
    let alpha = AgentId::new("alpha");
    let turns = vec![turn.to_string()];
    let (found, plan) = s
        .scoped(&alpha, async |tx| {
            let found = decision::of_turns(tx, &alpha, chat, &[turn]).await?;
            let explain = format!("EXPLAIN (FORMAT JSON) {}", decision::OF_TURNS);
            let plan: Value = tx
                .query_one(&explain, &[&alpha.as_str(), &chat, &turns])
                .await?
                .get(0);
            Ok((found, plan.to_string()))
        })
        .await
        .unwrap();
    assert_eq!(found.len(), 1, "{found:?}");
    assert_eq!(found[&(turn, "c7".to_owned())], [id]);
    assert!(
        plan.contains(r#""Index Cond":"(conversation_id = "#),
        "the chat's rows are not searched by an index: {plan}"
    );
}

/// The turn used one call id twice, and its first call was refused after all.
#[tokio::test]
async fn a_verdict_that_replaces_another_stands_in_its_place() {
    let db = db_init("decisions_replaced", &["alpha"]);
    let s = store(&db, 1).await;
    let alpha = AgentId::new("alpha");
    let (chat, turn) = (Uuid::new_v4(), Uuid::new_v4());
    let own = owner(&db).await;
    let mut ids = Vec::new();
    for (kind, replaces) in [("allowed", false), ("allowed", false), ("blocked", true)] {
        let mut evidence = serde_json::json!({"call": "same", "turn": turn});
        if replaces {
            evidence["replaces"] = ids[0].into();
        }
        let row = own
            .query_one(
                "INSERT INTO permissions.decisions (agent_id, conversation_id, kind, what, choice, evidence)
                 VALUES ('alpha', $1, $2, 'bash', 'fixture', $3) RETURNING decision_id",
                &[&chat, &kind, &evidence],
            )
            .await
            .unwrap();
        ids.push(row.get::<_, i64>(0));
    }
    let found = s
        .scoped(&alpha, async |tx| {
            decision::of_turns(tx, &alpha, chat, &[turn]).await
        })
        .await
        .unwrap();
    assert_eq!(
        found[&(turn, "same".to_owned())],
        [ids[2], ids[1]],
        "the refusal takes the first call's place"
    );
}

#[path = "decisions/mixed.rs"]
mod mixed;
