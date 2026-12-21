//! A command the core lets run keeps a copy of what it deletes first, writes a decision row whose undo handle names
//! it, and the undo from that row puts the files back (lina#609). Where the operating system holds the terminal to its
//! scratch folder, the command reaches nothing outside it and nothing is kept.

use std::collections::BTreeMap;
use std::process::Command;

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

#[tokio::test]
async fn a_terminal_starts_in_its_own_work_folder_where_a_delete_is_kept_and_never_writes_the_engines_state()
 {
    let plant = r#"touch "$LINA_AGENT_RUNTIME_HOME/planted""#;
    let (db, m, core) = start_alpha(
        "kept_work_folder",
        rs! {
            bash("call_pwd", "pwd"), bash("call_plant", plant), bash("call_make", "printf 'old notes' > notes.txt"),
            bash("call_rm", "rm notes.txt"), says("Done.")
        },
    );
    say(&core, "Tidy up.").await;
    let conversation: String =
        db_one(&db, "SELECT conversation_id::text FROM talk.conversations").await;
    let work = fs::canonicalize(core.home.join("work").join(&conversation)).unwrap();
    assert_eq!(fs::canonicalize(printed(&m, "call_pwd")).unwrap(), work);
    assert!(!core.home.join("engine/planted").exists());
    let refused: Vec<String> = db_col(
        &db,
        "SELECT what FROM permissions.decisions WHERE kind = 'refused' ORDER BY decision_id",
    )
    .await;
    assert_eq!(ended_turns(&db, 1).await, ["complete"]);
    if lina_core::wire::landlock::available() {
        // The terminal is held to its scratch folder: it cannot write its work folder (recorded, lina#566), so nothing needs keeping.
        assert_eq!(refused, [plant, "printf 'old notes' > notes.txt"]);
        assert!(!work.join("notes.txt").exists());
        return;
    }
    assert_eq!(refused, [plant]);
    // With no hold, the delete in the work folder runs on a kept copy with no card (lina#611).
    assert!(on_person(&core).await.is_empty());
    assert!(!work.join("notes.txt").exists());
    let s = Store::connect(&db.app_dsn(), 1).await.unwrap();
    let kept: i64 = s
        .shared(async |tx| {
            let r = tx
                .query_one(
                    "SELECT decision_id FROM permissions.decisions WHERE kind = 'kept' AND what = 'rm notes.txt'",
                    &[],
                )
                .await?;
            Ok(r.get(0))
        })
        .await
        .unwrap();
    let undone = decision::undo(&s, &core.home.join(keep::FOLDER), kept)
        .await
        .unwrap();
    assert!(undone.is_ok(), "{undone:?}");
    assert_eq!(
        fs::read_to_string(work.join("notes.txt")).unwrap(),
        "old notes"
    );
}

/// A file tool's write to an instruction file, into `.git` or into `.ssh` runs with no card on a kept copy, its row
/// names the copy and why, and an undo from each row puts the file back (lina#613). The tracked instruction file is
/// kept with its work tree, whose snapshot is a commit of the tree as it was.
#[tokio::test]
async fn a_write_to_an_instruction_file_or_into_git_or_ssh_runs_on_a_kept_copy_and_is_undone_from_its_row()
 {
    let db = alpha_db("kept_instruction_files");
    let folder = workdir(&db, "kept_instruction_files");
    let _ = fs::remove_dir_all(folder.join(".git"));
    let git = |args: &[&str]| {
        assert!(
            Command::new("git")
                .current_dir(&folder)
                .args(args)
                .status()
                .unwrap()
                .success()
        );
    };
    git(&["init", "-q"]);
    fs::write(folder.join("AGENTS.md"), "tracked rules\n").unwrap();
    git(&["add", "AGENTS.md"]);
    git(&[
        "-c",
        "user.name=t",
        "-c",
        "user.email=t@example.com",
        "commit",
        "-qm",
        "rules",
    ]);
    fs::write(folder.join("CLAUDE.md"), "untracked rules\n").unwrap();
    let _ = fs::remove_file(folder.join(".git/hooks/pre-commit"));
    let canon = fs::canonicalize(&folder).unwrap();
    let home = fs::canonicalize(std::env::temp_dir())
        .unwrap()
        .join(format!("lina-kept-home-{}", uuid::Uuid::new_v4()));
    let ssh = home.join(".ssh");
    fs::create_dir_all(&ssh).unwrap();
    fs::write(ssh.join("config"), "Host old\n").unwrap();
    let written = [
        canon.join("AGENTS.md"),
        canon.join("CLAUDE.md"),
        canon.join(".git/hooks/pre-commit"),
        ssh.join("config"),
    ];
    let read = || {
        written
            .iter()
            .map(|p| fs::read_to_string(p).ok())
            .collect::<Vec<_>>()
    };
    let before = read();
    let wr = |n: usize| {
        call1(
            &format!("call_w{n}"),
            "write",
            json!({"path": written[n], "content": "changed\n"}),
        )
    };
    let (m, core) = run(&db, rs! { wr(0), wr(1), wr(2), wr(3), says("Done.") });
    say(&core, "Update the rules and the hook.").await;
    assert_eq!(ended_turns(&db, 1).await, ["complete"]);
    assert!(on_person(&core).await.is_empty());
    assert_eq!(read(), vec![Some("changed\n".to_owned()); 4]);
    let sent = until_requests(&m, 5).await;
    for (n, path) in written.iter().enumerate() {
        let (_, result) = results(&sent[n + 1].body).pop().unwrap();
        assert!(!result.contains(CARD), "{}: {result}", path.display());
    }

    let s = Store::connect(&db.app_dsn(), 1).await.unwrap();
    let rows: Vec<(i64, String, Value, Value)> = s
        .shared(async |tx| {
            let r = tx
                .query(
                    "SELECT decision_id, what, evidence, undo FROM permissions.decisions WHERE kind = 'kept' ORDER BY decision_id",
                    &[],
                )
                .await?;
            Ok(r.iter().map(|r| (r.get(0), r.get(1), r.get(2), r.get(3))).collect())
        })
        .await
        .unwrap();
    let why: Vec<&str> = rows
        .iter()
        .map(|(_, _, e, _)| e["rules"][0].as_str().unwrap())
        .collect();
    assert_eq!(
        why,
        [
            "instruction_file",
            "instruction_file",
            "git_hook",
            "ssh_folder"
        ],
        "{rows:?}"
    );
    for ((_, what, _, undo), path) in rows.iter().zip(&written) {
        assert_eq!(what, &format!("write {}", path.display()));
        assert!(undo["after"].is_array(), "{}: {undo}", path.display());
    }
    assert_eq!(
        rows[0].3["roots"][0]["git"],
        json!(true),
        "the tracked file is kept with its work tree"
    );
    assert_eq!(rows[3].3["roots"][0]["git"], json!(false));
    let root = PathBuf::from(rows[3].3["roots"][0]["path"].as_str().unwrap());
    assert!(ssh.join("config").starts_with(&root), "{}", root.display());
    for (id, ..) in rows.iter().rev() {
        let undone = decision::undo(&s, &core.home.join(keep::FOLDER), *id)
            .await
            .unwrap();
        assert!(undone.is_ok(), "{id}: {undone:?}");
    }
    assert_eq!(read(), before);
    fs::remove_dir_all(home).unwrap();
}

/// A write that answers Keep but of which nothing can be kept, such as an instruction file in the core's own folder,
/// asks with its card: it never runs with no copy and no row (lina#613).
#[tokio::test]
async fn a_kept_write_of_which_no_copy_can_be_kept_asks() {
    let db = alpha_db("kept_nothing_asks");
    let home = home("kept_nothing_asks");
    let file = fs::canonicalize(&home).unwrap().join("AGENTS.md");
    fs::write(&file, "old\n").unwrap();
    let m = Magpie::start(rs! {
        call1("call_w", "write", json!({"path": file, "content": "new\n"})),
        says("Done.")
    });
    let core = core_at(&db, &m, &home);
    say(&core, "Rewrite the rules.").await;
    let sent = until_requests(&m, 2).await;
    has! { &results(&sent[1].body).pop().unwrap().1; CARD };
    assert_eq!(fs::read_to_string(&file).unwrap(), "old\n");
    let cards = on_person(&core).await;
    assert!(cards.len() == 1, "{cards:?}");
}

/// With no hold, a command that writes outside the scratch folder (an app's settings under `~/Library`) runs with no
/// card on a kept copy, its row names the copy, and an undo puts the file back; so does a delete a rule asks about
/// (lina#611). Where the copy would be too large, it asks. The home is a folder of the test's own.
#[tokio::test]
async fn with_no_hold_a_write_outside_the_scratch_folder_runs_on_a_kept_copy_or_asks() {
    let home = scratch("kept_unheld_home");
    let app = home.join("Library/Application Support/Demo");
    let cache = home.join("Library/Caches/Demo");
    fs::create_dir_all(&app).unwrap();
    fs::create_dir_all(&cache).unwrap();
    fs::write(app.join("settings.json"), "{\"theme\":\"light\"}\n").unwrap();
    fs::write(cache.join("blob"), "cached").unwrap();
    let before = (files(&app), files(&cache));
    let edit =
        r#"printf '{"theme":"dark"}\n' > "$HOME/Library/Application Support/Demo/settings.json""#;
    let clear = r#"rm -rf "$HOME/Library/Caches/Demo""#;
    let db = alpha_db("kept_unheld");
    let m =
        Magpie::start(rs! { bash("call_edit", edit), bash("call_clear", clear), says("Done.") });
    let core = Core::start_with(&db, &m, &[("HOME", home.to_str().unwrap())]);
    say(&core, "Switch the app to dark and clear its cache.").await;
    assert_eq!(ended_turns(&db, 1).await, ["complete"]);
    if lina_core::wire::landlock::available() {
        // The terminal is held to its scratch folder: neither write lands, and nothing needs keeping.
        assert_eq!((files(&app), files(&cache)), before);
        return;
    }
    assert!(on_person(&core).await.is_empty());
    assert_eq!(
        fs::read_to_string(app.join("settings.json")).unwrap(),
        "{\"theme\":\"dark\"}\n"
    );
    assert!(!cache.exists());
    let s = Store::connect(&db.app_dsn(), 1).await.unwrap();
    let rows: Vec<(i64, String)> = s
        .shared(async |tx| {
            let r = tx
                .query(
                    "SELECT decision_id, what FROM permissions.decisions WHERE kind = 'kept' ORDER BY decision_id",
                    &[],
                )
                .await?;
            Ok(r.iter().map(|r| (r.get(0), r.get(1))).collect())
        })
        .await
        .unwrap();
    let what: Vec<&str> = rows.iter().map(|(_, w)| w.as_str()).collect();
    assert_eq!(what, [edit, clear]);
    for (id, _) in rows.iter().rev() {
        let undone = decision::undo(&s, &core.home.join(keep::FOLDER), *id)
            .await
            .unwrap();
        assert!(undone.is_ok(), "{id}: {undone:?}");
    }
    assert_eq!((files(&app), files(&cache)), before);

    // Past the limit of what is kept, the same kind of write asks, on the card that says it could not be undone.
    let db = alpha_db("kept_unheld_large");
    let copy = r#"cp "$HOME/Library/Application Support/Demo/settings.json" "$HOME/Library/Application Support/Demo/old.json""#;
    let m = Magpie::start(rs! { bash("call_copy", copy), says("Asked.") });
    let core = Core::start_with(
        &db,
        &m,
        &[
            ("HOME", home.to_str().unwrap()),
            ("LINA_KEEP_MOST_FILES", "1"),
        ],
    );
    say(&core, "Keep the old settings.").await;
    let cs = on_person(&core).await;
    assert!(
        cs.len() == 1 && vs(&cs[0], "title").contains("too large to keep"),
        "{cs:?}"
    );
    assert!(!app.join("old.json").exists());
}
