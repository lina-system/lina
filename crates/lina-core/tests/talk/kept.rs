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

#[tokio::test]
async fn a_command_whose_scope_is_too_large_to_keep_asks_on_its_own_card() {
    let outside = scratch("kept_too_large");
    fs::write(outside.join("a.txt"), "a").unwrap();
    fs::write(outside.join("b.txt"), "b").unwrap();
    // It writes only in its scratch folder, so no rule asks; it names a folder the core then cannot keep in one file.
    let cmd = format!(r#"ls {} > "$TMPDIR/list""#, outside.display());
    let db = alpha_db("kept_too_large");
    let m = Magpie::start(
        rs! { bash("call_ls", &cmd), says("Asked."), bash("call_ls", &cmd), says("Done.") },
    );
    let core = Core::start_with(&db, &m, &[("LINA_KEEP_MOST_FILES", "1")]);
    say(&core, "List it.").await;
    if lina_core::wire::landlock::available() {
        // The terminal is held to its scratch folder, so nothing needs keeping and nothing asks.
        assert_eq!(ended_turns(&db, 1).await, ["complete"]);
        return;
    }
    let cs = on_person(&core).await;
    assert!(
        cs.len() == 1 && vs(&cs[0], "title").contains("too large to keep"),
        "{cs:?}"
    );
    assert!(cs[0].to_string().contains("ls "), "{cs:?}");
    ans_ok(&core, vs(&cs[0], "id"), json!({"option": "approve"})).await;
    assert_eq!(ended_turns(&db, 2).await, ["complete", "complete"]);
}
