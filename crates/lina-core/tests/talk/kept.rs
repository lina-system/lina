//! A command the core lets run keeps a copy of what it deletes first, writes a decision row whose undo handle names
//! it, and the undo from that row puts the files back (lina#609). Where the operating system holds the terminal to its
//! scratch folder, the command reaches nothing outside it and nothing is kept.

use std::collections::BTreeMap;

use lina_core::permissions::{decision, keep};

use super::*;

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

#[tokio::test]
async fn an_approved_delete_keeps_its_files_and_is_undone_from_its_row() {
    let outside = scratch("kept_outside");
    fs::create_dir_all(outside.join("data/deep")).unwrap();
    fs::write(outside.join("data/a.txt"), "alpha").unwrap();
    fs::write(
        outside.join("data/deep/b.bin"),
        (0..=255u8).collect::<Vec<_>>(),
    )
    .unwrap();
    let before = files(&outside);
    // chmod 777 asks with or without the hold, so the delete runs after the same yes on every machine.
    let cmd = format!(
        r#"mkdir -p "$TMPDIR/open" && chmod 777 "$TMPDIR/open" && rm -r {}/data"#,
        outside.display()
    );
    let (db, _m, core) = start_alpha(
        "kept_delete",
        rs! { bash("call_rm", &cmd), says("Asked."), bash("call_rm", &cmd), says("Done.") },
    );
    say(&core, "Clean up.").await;
    let cs = on_person(&core).await;
    ans_ok(&core, vs(&cs[0], "id"), json!({"option": "approve"})).await;
    assert_eq!(ended_turns(&db, 2).await, ["complete", "complete"]);

    let s = Store::connect(&db.app_dsn(), 1).await.unwrap();
    let rows: Vec<(i64, String, Value)> = s
        .shared(async |tx| {
            let r = tx
                .query(
                    "SELECT decision_id, what, undo FROM permissions.decisions WHERE kind = 'kept'",
                    &[],
                )
                .await?;
            Ok(r.iter().map(|r| (r.get(0), r.get(1), r.get(2))).collect())
        })
        .await
        .unwrap();
    if lina_core::wire::landlock::available() {
        assert!(rows.is_empty() && files(&outside) == before, "{rows:?}");
        return;
    }
    let [(id, what, undo)] = &rows[..] else {
        panic!("{rows:?}")
    };
    assert_eq!(what, &cmd);
    assert!(
        undo["after"].is_array(),
        "the command's end was not recorded: {undo}"
    );
    assert!(!outside.join("data").exists());
    let undone = decision::undo(&s, &core.home.join(keep::FOLDER), *id)
        .await
        .unwrap();
    assert!(undone.is_ok(), "{undone:?}");
    assert_eq!(files(&outside), before);
}
