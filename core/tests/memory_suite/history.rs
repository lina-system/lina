use lina_core::forge::{Author, BRAIN, Change, Forge, Git};
use lina_core::memory::pages;
use lina_core::store::Store;

use crate::{db_init, git_cfg, owner, store, tmp_dir};

fn repository(root: &std::path::Path) -> Git {
    git_cfg(
        root,
        &[],
        &["init", "--bare", "--initial-branch=main", "brain.git"],
    );
    Git::new(&format!("file://{}/{{repo}}.git", root.display()), root)
}

async fn refine(s: &Store, text: &str, summary: &str) -> i64 {
    sc! { s, "a", |tx| {
        let id = tx.query_one("SELECT memory.add_line(memory.page_of('person:owner', false), NULL, current_date, $1, ARRAY(SELECT message_id FROM talk.messages WHERE uid = 'a:source'))", &[&text]).await?.get(0);
        tx.execute("SELECT memory.set_compiled('person:owner', $1)", &[&summary]).await?;
        Ok(id)
    } }
}

async fn replace(s: &Store, prior: i64, text: &str) -> i64 {
    sc! { s, "a", |tx| {
        let row = tx.query_one(
            "SELECT outcome, line_id FROM memory.remember_line('person:owner', current_date, $1,
                (SELECT message_id FROM talk.messages WHERE uid = 'a:update'), $2, NULL)",
            &[&text, &prior],
        ).await?;
        assert_eq!(row.get::<_, &str>(0), "added");
        Ok(row.get(1))
    } }
}

#[tokio::test]
async fn reverting_two_replacements_in_one_commit_restores_the_first_fact() {
    let db = db_init("brain_chain", &["a"]);
    let c = owner(&db).await;
    let s = store(&db, 1).await;
    let root = tmp_dir("brain-chain");
    let forge = repository(&root);
    let git = |args: &[&str]| git_cfg(&root, &[], args);
    batch!(c, "INSERT INTO talk.messages (uid, source, agent_id, role, speaker, scope, content, content_sha256, ts) VALUES
        ('a:source', 'agent', 'a', 'user', 'owner', 'agent', 'Initial choice', 'x', now()),
        ('a:update', 'agent', 'a', 'user', 'owner', 'agent', 'New choices', 'y', now())");
    let first = refine(&s, "Apricots in May", "Spring").await;
    pages::sync(&s, &forge).await.unwrap();
    let one = forge.head(BRAIN).await.unwrap().unwrap();
    let middle = replace(&s, first, "Blueberries in June").await;
    let last = replace(&s, middle, "Chestnuts in October").await;
    ex!(c, "SELECT memory.set_compiled('person:owner', 'Autumn')");
    pages::sync(&s, &forge).await.unwrap();
    let two = forge.head(BRAIN).await.unwrap().unwrap();
    let files = forge.files(BRAIN, &two, ".md").await.unwrap();
    assert_eq!(files.len(), 1);
    let body = std::str::from_utf8(&files[0].1).unwrap();
    assert!(body.contains("Chestnuts in October"));
    assert!(!body.contains("Apricots") && !body.contains("Blueberries"));
    git(&["clone", "brain.git", "work"]);
    assert_eq!(git(&["-C", "work", "rev-parse", "HEAD^"]), one);
    let revert = || {
        git(&["-C", "work", "revert", "--no-edit", "HEAD"]);
        git(&["-C", "work", "push", "origin", "main"]);
        git(&["-C", "work", "rev-parse", "HEAD"])
    };
    let current =
        "SELECT line_id FROM memory.lines WHERE page_slug = 'person:owner' AND state = 'current'";
    let summary = "SELECT compiled_truth FROM memory.pages WHERE slug = 'person:owner'";
    let mark = "SELECT mark FROM memory.refine_marks WHERE refiner = 'index' AND subject = '*'";
    let undo = revert();
    for _ in 0..2 {
        pages::sync(&s, &forge).await.unwrap();
        let visible: i64 = q1!(c, current);
        assert_eq!(
            visible, first,
            "restore the first fact across both replacements"
        );
        let compiled: String = q1!(c, summary);
        assert_eq!(compiled, "Spring");
        let indexed_head: String = q1!(c, mark);
        assert_eq!(indexed_head, undo);
        assert_eq!(forge.head(BRAIN).await.unwrap().as_ref(), Some(&undo));
    }
    assert_eq!(
        cnt!(
            c,
            "memory.lines WHERE line_id = $1 AND state = 'replaced' AND replaced_by = $2",
            middle,
            last
        ),
        1
    );
    assert_eq!(
        cnt!(
            c,
            "memory.lines WHERE line_id = $1 AND state = 'ended' AND end_reason = 'forge_revert'",
            last
        ),
        1
    );
    let events: Vec<String> = rows!(
        c,
        "SELECT kind FROM memory.line_events WHERE line_id = $1 ORDER BY event_id",
        first
    );
    assert_eq!(events, ["added", "replaced", "added"]);
    assert_eq!(
        cnt!(
            c,
            "memory.line_events WHERE line_id = $1 AND kind = 'ended' AND reason = 'forge_revert'",
            last
        ),
        1
    );

    let redo = revert();
    pages::sync(&s, &forge).await.unwrap();
    let visible: i64 = q1!(c, current);
    assert_eq!(visible, last);
    let compiled: String = q1!(c, summary);
    assert_eq!(compiled, "Autumn");
    let indexed_head: String = q1!(c, mark);
    assert_eq!(indexed_head, redo);

    ex!(
        c,
        "UPDATE talk.messages SET forgotten_at = now() WHERE uid = 'a:source'"
    );
    let blocked = revert();
    pages::sync(&s, &forge).await.unwrap();
    let indexed_head: String = q1!(c, mark);
    assert_eq!(indexed_head, blocked);
    let visible: i64 = q1!(c, current);
    assert_eq!(visible, last);
    let compiled: String = q1!(c, summary);
    assert_eq!(compiled, "Autumn");
}

#[tokio::test]
async fn reverting_a_replacement_and_its_published_removal_restores_the_first_fact() {
    let db = db_init("brain_removed_chain", &["a"]);
    let c = owner(&db).await;
    let s = store(&db, 1).await;
    let root = tmp_dir("brain-removed-chain");
    let forge = repository(&root);
    let git = |args: &[&str]| git_cfg(&root, &[], args);
    batch!(c, "INSERT INTO talk.messages (uid, source, agent_id, role, speaker, scope, content, content_sha256, ts) VALUES
        ('a:source', 'agent', 'a', 'user', 'owner', 'agent', 'Initial choice', 'x', now()),
        ('a:update', 'agent', 'a', 'user', 'owner', 'agent', 'New choice', 'y', now())");
    let first = refine(&s, "Apricots in May", "Spring").await;
    pages::sync(&s, &forge).await.unwrap();
    let one = forge.head(BRAIN).await.unwrap().unwrap();
    let second = replace(&s, first, "Blueberries in June").await;
    ex!(c, "SELECT memory.set_compiled('person:owner', 'Summer')");
    pages::sync(&s, &forge).await.unwrap();
    sc! { &s, "a", |tx| {
        let ended: bool = tx.query_one("SELECT memory.end_line($1, 'outdated', ARRAY(SELECT message_id FROM talk.messages WHERE uid = 'a:update'))", &[&second]).await?.get(0);
        assert!(ended);
        Ok(())
    } };
    ex!(c, "SELECT memory.set_compiled('person:owner', 'Autumn')");
    pages::sync(&s, &forge).await.unwrap();
    let three = forge.head(BRAIN).await.unwrap().unwrap();
    let files = forge.files(BRAIN, &three, ".md").await.unwrap();
    assert_eq!(files.len(), 1);
    let body = std::str::from_utf8(&files[0].1).unwrap();
    assert!(!body.contains("Apricots") && !body.contains("Blueberries"));
    git(&["clone", "brain.git", "work"]);
    assert_eq!(git(&["-C", "work", "rev-parse", "HEAD~2"]), one);
    git(&["-C", "work", "revert", "--no-edit", "HEAD~2..HEAD"]);
    git(&["-C", "work", "push", "origin", "main"]);
    let undo = git(&["-C", "work", "rev-parse", "HEAD"]);
    for _ in 0..2 {
        pages::sync(&s, &forge).await.unwrap();
        let visible: Vec<i64> = rows!(
            c,
            "SELECT line_id FROM memory.lines WHERE page_slug = 'person:owner' AND state = 'current'"
        );
        assert_eq!(
            visible,
            [first],
            "restore the first fact across the published removal of its replacement"
        );
        let compiled: String = q1!(
            c,
            "SELECT compiled_truth FROM memory.pages WHERE slug = 'person:owner'"
        );
        assert_eq!(compiled, "Spring");
        let indexed_head: String = q1!(
            c,
            "SELECT mark FROM memory.refine_marks WHERE refiner = 'index' AND subject = '*'"
        );
        assert_eq!(indexed_head, undo);
        assert_eq!(forge.head(BRAIN).await.unwrap().as_ref(), Some(&undo));
    }
    assert_eq!(
        cnt!(
            c,
            "memory.lines WHERE line_id = $1 AND state = 'ended' AND end_reason = 'outdated'",
            second
        ),
        1
    );
    let events: Vec<String> = rows!(
        c,
        "SELECT kind FROM memory.line_events WHERE line_id = $1 ORDER BY event_id",
        first
    );
    assert_eq!(events, ["added", "replaced", "added"]);
}

#[tokio::test]
async fn reverting_the_published_removal_of_a_contested_fact_restores_it_over_its_rival() {
    let db = db_init("brain_contested", &["a"]);
    let c = owner(&db).await;
    let s = store(&db, 1).await;
    let root = tmp_dir("brain-contested");
    let forge = repository(&root);
    let git = |args: &[&str]| git_cfg(&root, &[], args);
    batch!(c, "INSERT INTO talk.messages (uid, source, agent_id, role, speaker, scope, content, content_sha256, ts) VALUES
        ('a:source', 'agent', 'a', 'user', 'owner', 'agent', 'Initial choice', 'x', now()),
        ('a:update', 'agent', 'a', 'user', 'owner', 'agent', 'Doubt', 'y', now())");
    let fact = refine(&s, "Apricots in May", "Spring").await;
    pages::sync(&s, &forge).await.unwrap();
    let rival = refine(&s, "Chestnuts in October", "Spring").await;
    sc! { &s, "a", |tx| {
        tx.execute("SELECT memory.contest_lines($1, $2, ARRAY(SELECT message_id FROM talk.messages WHERE uid = 'a:update'))", &[&fact, &rival]).await?;
        Ok(())
    } };
    ex!(c, "SELECT memory.set_compiled('person:owner', 'Unsure')");
    pages::sync(&s, &forge).await.unwrap();
    let removal = forge.head(BRAIN).await.unwrap().unwrap();
    let files = forge.files(BRAIN, &removal, ".md").await.unwrap();
    assert_eq!(files.len(), 1);
    let body = std::str::from_utf8(&files[0].1).unwrap();
    assert!(!body.contains("Apricots") && !body.contains("Chestnuts"));
    git(&["clone", "brain.git", "work"]);
    git(&["-C", "work", "revert", "--no-edit", "HEAD"]);
    git(&["-C", "work", "push", "origin", "main"]);
    let undo = git(&["-C", "work", "rev-parse", "HEAD"]);
    for _ in 0..2 {
        pages::sync(&s, &forge).await.unwrap();
        let shown: Vec<i64> = rows!(
            c,
            "SELECT line_id FROM memory.lines WHERE page_slug = 'person:owner'
                AND state IN ('current', 'contested') AND contested_with IS NULL"
        );
        assert_eq!(shown, [fact], "the reverted file settles the contest");
        let compiled: String = q1!(
            c,
            "SELECT compiled_truth FROM memory.pages WHERE slug = 'person:owner'"
        );
        assert_eq!(compiled, "Spring");
        let indexed_head: String = q1!(
            c,
            "SELECT mark FROM memory.refine_marks WHERE refiner = 'index' AND subject = '*'"
        );
        assert_eq!(indexed_head, undo);
        assert_eq!(forge.head(BRAIN).await.unwrap().as_ref(), Some(&undo));
    }
    assert_eq!(
        cnt!(
            c,
            "memory.lines WHERE line_id = $1 AND state = 'ended' AND end_reason = 'forge_revert' AND contested_with IS NULL",
            rival
        ),
        1
    );
    let events: Vec<String> = rows!(
        c,
        "SELECT kind FROM memory.line_events WHERE line_id = $1 ORDER BY event_id",
        fact
    );
    assert_eq!(events, ["added", "contested", "added"]);
    git(&["-C", "work", "revert", "--no-edit", "HEAD"]);
    git(&["-C", "work", "push", "origin", "main"]);
    let redo = git(&["-C", "work", "rev-parse", "HEAD"]);
    for _ in 0..2 {
        pages::sync(&s, &forge).await.unwrap();
        let pairs: Vec<(i64, i64)> = rows!(
            c,
            "SELECT line_id, contested_with FROM memory.lines WHERE page_slug = 'person:owner'
                AND state = 'contested' ORDER BY line_id"
            => |r| (r.get(0), r.get(1))
        );
        assert_eq!(
            pairs,
            [(fact, rival), (rival, fact)],
            "replaying the recorded removal restores both contested lines and their partner link"
        );
        let compiled: String = q1!(
            c,
            "SELECT compiled_truth FROM memory.pages WHERE slug = 'person:owner'"
        );
        assert_eq!(compiled, "Unsure");
        let indexed_head: String = q1!(
            c,
            "SELECT mark FROM memory.refine_marks WHERE refiner = 'index' AND subject = '*'"
        );
        assert_eq!(indexed_head, redo);
        assert_eq!(forge.head(BRAIN).await.unwrap().as_ref(), Some(&redo));
    }
    let found_fact: Vec<String> = srows!(
        &s,
        "a",
        "SELECT ref FROM memory.search(ARRAY['Apricots'], NULL, NULL, 10) WHERE kind = 'line'"
    );
    let found_rival: Vec<String> = srows!(
        &s,
        "a",
        "SELECT ref FROM memory.search(ARRAY['Chestnuts'], NULL, NULL, 10) WHERE kind = 'line'"
    );
    assert_eq!(found_fact, [format!("line:{fact}")]);
    assert_eq!(found_rival, [format!("line:{rival}")]);
}

#[tokio::test]
async fn a_forgotten_source_leaves_its_line_out_and_later_facts_still_publish() {
    let db = db_init("brain_forgotten", &["a"]);
    let c = owner(&db).await;
    let s = store(&db, 1).await;
    let forge = repository(&tmp_dir("brain-forgotten"));
    batch!(c, "INSERT INTO talk.messages (uid, source, agent_id, role, speaker, scope, content, content_sha256, ts) VALUES
        ('a:source', 'agent', 'a', 'user', 'owner', 'agent', 'Initial choice', 'x', now()),
        ('a:fresh', 'agent', 'a', 'user', 'owner', 'agent', 'Later choice', 'y', now())");
    refine(&s, "Apricots in May", "Spring").await;
    pages::sync(&s, &forge).await.unwrap();
    ex!(
        c,
        "UPDATE talk.messages SET forgotten_at = now() WHERE uid = 'a:source'"
    );
    sc! { &s, "a", |tx| {
        tx.execute("SELECT memory.add_line(memory.page_of('person:owner', false), NULL, current_date, 'Blueberries in June', ARRAY(SELECT message_id FROM talk.messages WHERE uid = 'a:fresh'))", &[]).await?;
        Ok(())
    } };
    pages::sync(&s, &forge).await.unwrap();
    let head = forge.head(BRAIN).await.unwrap().unwrap();
    let files = forge.files(BRAIN, &head, ".md").await.unwrap();
    assert_eq!(files.len(), 1);
    let body = std::str::from_utf8(&files[0].1).unwrap();
    assert!(body.contains("Blueberries in June"));
    assert!(!body.contains("Apricots"));
    pages::sync(&s, &forge).await.unwrap();
    assert_eq!(forge.head(BRAIN).await.unwrap(), Some(head));
    assert_eq!(
        cnt!(c, "memory.refinement_heads WHERE saved = generation"),
        1
    );
}

#[tokio::test]
async fn reverting_a_published_removal_restores_a_fact_an_agent_ended() {
    let db = db_init("brain_ended", &["a"]);
    let c = owner(&db).await;
    let s = store(&db, 1).await;
    let root = tmp_dir("brain-ended");
    let forge = repository(&root);
    let git = |args: &[&str]| git_cfg(&root, &[], args);
    ex!(
        c,
        "INSERT INTO talk.messages (uid, source, agent_id, role, speaker, scope, content, content_sha256, ts) VALUES ('a:source', 'agent', 'a', 'user', 'owner', 'agent', 'Initial choice', 'x', now())"
    );
    let fact = refine(&s, "Apricots in May", "Spring").await;
    pages::sync(&s, &forge).await.unwrap();
    sc! { &s, "a", |tx| {
        let ended: bool = tx.query_one("SELECT memory.end_line($1, 'outdated', ARRAY(SELECT message_id FROM talk.messages WHERE uid = 'a:source'))", &[&fact]).await?.get(0);
        assert!(ended);
        Ok(())
    } };
    pages::sync(&s, &forge).await.unwrap();
    let head = forge.head(BRAIN).await.unwrap().unwrap();
    let files = forge.files(BRAIN, &head, ".md").await.unwrap();
    assert!(
        !std::str::from_utf8(&files[0].1)
            .unwrap()
            .contains("Apricots")
    );
    git(&["clone", "brain.git", "work"]);
    git(&["-C", "work", "revert", "--no-edit", "HEAD"]);
    git(&["-C", "work", "push", "origin", "main"]);
    let undo = git(&["-C", "work", "rev-parse", "HEAD"]);
    for _ in 0..2 {
        pages::sync(&s, &forge).await.unwrap();
        assert_eq!(
            cnt!(
                c,
                "memory.lines WHERE line_id = $1 AND state = 'current' AND end_reason IS NULL",
                fact
            ),
            1
        );
        let compiled: String = q1!(
            c,
            "SELECT compiled_truth FROM memory.pages WHERE slug = 'person:owner'"
        );
        assert_eq!(compiled, "Spring");
        assert_eq!(forge.head(BRAIN).await.unwrap().as_ref(), Some(&undo));
    }
}

#[tokio::test]
async fn two_syncs_at_once_index_a_new_page_once_and_end_on_the_latest_commit() {
    let db = db_init("brain_two_syncs", &["a"]);
    let c = owner(&db).await;
    let holder = owner(&db).await;
    let (one, two) = (store(&db, 1).await, store(&db, 1).await);
    let forge = repository(&tmp_dir("brain-two-syncs"));
    let save = async |body: &str| {
        let file = ("plan.md".to_owned(), body.as_bytes().to_vec());
        let author = Author {
            name: "Owner".into(),
            email: "owner@example.invalid".into(),
        };
        forge
            .commit(BRAIN, Change::Write(&[file]), &author, "Plan")
            .await
            .unwrap()
    };
    save("---\ntitle: First\n---\n").await;

    // The first sync to write stops at the mark with its page inserted; the other one then waits for the first.
    batch!(
        holder,
        "BEGIN; INSERT INTO memory.refine_marks (refiner, subject, mark) VALUES ('index', '*', 'held')"
    );
    let release = async {
        crate::turn_extraction::wait_for(
            &c,
            "SELECT count(*) = 2 FROM pg_stat_activity
             WHERE datname = current_database() AND wait_event_type = 'Lock'",
        )
        .await;
        let latest = save("---\ntitle: Second\n---\n").await;
        batch!(holder, "ROLLBACK");
        latest
    };
    let (first, second, latest) = tokio::join!(
        pages::sync(&one, &forge),
        pages::sync(&two, &forge),
        release
    );
    first.unwrap();
    second.unwrap();
    let indexed: Vec<(String, String)> = rows!(
        c,
        "SELECT p.title, m.mark FROM memory.pages p, memory.refine_marks m
         WHERE p.slug = 'plan' AND m.refiner = 'index' AND m.subject = '*'"
        => |r| (r.get(0), r.get(1))
    );
    assert_eq!(indexed, [("Second".to_owned(), latest)]);
}

#[tokio::test]
async fn an_owner_file_that_beats_the_first_publication_is_indexed_as_the_owners() {
    use lina_core::forge::ForgeError;
    use lina_core::memory::pages::IndexError;
    use std::time::Duration;

    let db = db_init("brain_first", &["a"]);
    let c = owner(&db).await;
    let s = store(&db, 1).await;
    let forge = repository(&tmp_dir("brain-first"));
    ex!(
        c,
        "INSERT INTO talk.messages (uid, source, agent_id, role, speaker, scope, content, content_sha256, ts) VALUES ('a:source', 'agent', 'a', 'user', 'owner', 'agent', 'Private source', 'x', now())"
    );
    refine(&s, "Apricots in May", "Spring").await;
    let page: i64 = q1!(
        c,
        "SELECT page_id FROM memory.pages WHERE slug = 'person:owner'"
    );
    let path = format!("Refinements/{page}.md");
    let note = b"Owner notes.\n---\n## Timeline\n- Kiwis in August\n";
    let held = forge.lock().await;
    let save = async {
        tokio::time::timeout(Duration::from_secs(10), async {
            while cnt!(c, "memory.refinement_versions") < 1 {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap();
        let saved = forge
            .commit_held(
                &held,
                BRAIN,
                Change::Write(&[(path.clone(), note.to_vec())]),
                &Author {
                    name: "Owner".into(),
                    email: "owner@example.invalid".into(),
                },
                "Notes",
            )
            .await
            .unwrap();
        drop(held);
        saved
    };
    let (attempt, saved) = tokio::join!(pages::sync(&s, &forge), save);
    assert!(matches!(
        attempt,
        Err(IndexError::Forge(ForgeError::Stale(_)))
    ));
    for _ in 0..2 {
        pages::sync(&s, &forge).await.unwrap();
        assert_eq!(forge.head(BRAIN).await.unwrap().as_ref(), Some(&saved));
        assert_eq!(forge.read(BRAIN, None, &path).await.unwrap(), note);
        assert_eq!(
            cnt!(
                c,
                "memory.lines WHERE grade = 'owner' AND in_file AND text = 'Kiwis in August' AND state = 'current'"
            ),
            1
        );
    }
}

#[tokio::test]
async fn reverting_a_refinement_restores_search_and_compiled_truth_without_touching_owner_text() {
    let db = db_init("brain_history", &["a"]);
    let c = owner(&db).await;
    let s = store(&db, 1).await;
    let root = tmp_dir("brain-history");
    let git = |args: &[&str]| git_cfg(&root, &[], args);
    let forge = repository(&root);
    let original = b"Handwritten.\r\n---\r\n## Timeline\r\n- Original fact\r\n";
    let base = forge
        .commit(
            BRAIN,
            Change::Write(&[("Notes.md".into(), original.to_vec())]),
            &Author::core(),
            "Notes",
        )
        .await
        .unwrap();
    pages::sync(&s, &forge).await.unwrap();
    ex!(
        c,
        "INSERT INTO talk.messages (uid, source, agent_id, role, speaker, scope, content, content_sha256, ts) VALUES ('a:source', 'agent', 'a', 'user', 'owner', 'agent', 'Private source', 'x', now())"
    );
    ex!(c, "SELECT memory.page_of('person:owner', false)");
    ex!(
        c,
        "INSERT INTO memory.lines (page_slug, at, grade, text) VALUES ('person:owner', current_date, 'owner', 'Protected entry')"
    );
    sc! { &s, "a", |tx| {
        tx.execute("SELECT memory.add_line(memory.page_of('person:owner', true), NULL, current_date, 'Hidden detail', ARRAY(SELECT message_id FROM talk.messages WHERE uid = 'a:source'))", &[]).await?;
        Ok(())
    } };
    let first = refine(&s, "Apricots in May", "First summary").await;
    pages::sync(&s, &forge).await.unwrap();
    let one = forge.head(BRAIN).await.unwrap().unwrap();
    assert_ne!(base, one);
    let second = refine(&s, "Blueberries in June", "Second summary").await;
    pages::sync(&s, &forge).await.unwrap();
    let two = forge.head(BRAIN).await.unwrap().unwrap();
    assert_ne!(one, two);
    let files = forge.files(BRAIN, &two, ".md").await.unwrap();
    assert_eq!(files.len(), 2);
    let (path, bytes) = files.iter().find(|(p, _)| p != "Notes.md").unwrap();
    let body = std::str::from_utf8(bytes).unwrap();
    for visible in ["Apricots in May", "Blueberries in June", "Second summary"] {
        assert!(body.contains(visible));
    }
    for private in ["Protected entry", "Private source", "Hidden detail"] {
        assert!(!body.contains(private));
    }
    git(&["clone", "brain.git", "work"]);
    git(&["-C", "work", "revert", "--no-edit", &two]);
    git(&["-C", "work", "push", "origin", "main"]);
    let back = forge.head(BRAIN).await.unwrap().unwrap();
    for _ in 0..2 {
        pages::sync(&s, &forge).await.unwrap();
        assert_eq!(forge.head(BRAIN).await.unwrap().as_ref(), Some(&back));
        let summary: String = q1!(
            c,
            "SELECT compiled_truth FROM memory.pages WHERE slug = 'person:owner'"
        );
        assert_eq!(summary, "First summary");
        let found: Vec<String> = srows! { &s, "a", "SELECT ref FROM memory.search(ARRAY['blueberries','apricots'], NULL, NULL, 20) WHERE kind='line'" };
        assert_eq!(found, [format!("line:{first}")]);
        assert_eq!(cnt!(c, "memory.line_sources WHERE line_id = $1", first), 1);
        assert_eq!(
            cnt!(
                c,
                "memory.lines WHERE line_id = $1 AND state = 'current'",
                second
            ),
            0
        );
        assert_eq!(
            cnt!(
                c,
                "memory.lines WHERE grade='owner' AND text IN ('Protected entry','Original fact') AND state='current'"
            ),
            2
        );
        assert_eq!(forge.read(BRAIN, None, "Notes.md").await.unwrap(), original);
    }
    git(&["-C", "work", "revert", "--no-edit", &one]);
    git(&["-C", "work", "push", "origin", "main"]);
    pages::sync(&s, &forge).await.unwrap();
    assert_eq!(
        cnt!(
            c,
            "memory.lines WHERE grade='agent' AND agent_id='*' AND state='current'"
        ),
        0
    );
    assert_eq!(
        cnt!(c, "memory.lines WHERE grade='owner' AND state='current'"),
        2
    );
    assert_eq!(
        cnt!(
            c,
            "memory.pages WHERE slug='person:owner' AND compiled_truth=''"
        ),
        1
    );
    ex!(c, "DELETE FROM talk.messages WHERE uid='a:source'");
    forge
        .commit(
            BRAIN,
            Change::Write(&[(path.clone(), bytes.clone())]),
            &Author::core(),
            "Restore old version",
        )
        .await
        .unwrap();
    pages::sync(&s, &forge).await.unwrap();
    assert_eq!(cnt!(c, "memory.lines WHERE grade='agent'"), 0);
    assert_eq!(
        cnt!(c, "memory.pages WHERE compiled_truth LIKE '%summary%'"),
        0
    );
}

#[tokio::test]
async fn an_owner_edit_between_read_and_publish_wins_the_race() {
    use lina_core::forge::ForgeError;
    use lina_core::memory::pages::IndexError;
    use std::time::Duration;

    let db = db_init("brain_race", &["a"]);
    let c = owner(&db).await;
    let s = store(&db, 1).await;
    let forge = repository(&tmp_dir("brain-race"));
    ex!(
        c,
        "INSERT INTO talk.messages (uid, source, agent_id, role, speaker, scope, content, content_sha256, ts) VALUES ('a:source', 'agent', 'a', 'user', 'owner', 'agent', 'Private source', 'x', now())"
    );
    refine(&s, "Contract 500, password: sampleonly", "New plan").await;
    pages::sync(&s, &forge).await.unwrap();
    let head = forge.head(BRAIN).await.unwrap().unwrap();
    let (path, initial) = forge
        .files(BRAIN, &head, ".md")
        .await
        .unwrap()
        .pop()
        .unwrap();
    let body = String::from_utf8(initial).unwrap();
    assert!(body.contains("Contract 500"));
    assert!(!body.contains("sampleonly"));
    refine(&s, "Pears in July", "Third summary").await;
    let held = forge.lock().await;
    let edited = b"Owner annotation\n";
    let save = async {
        tokio::time::timeout(Duration::from_secs(10), async {
            while cnt!(c, "memory.refinement_versions") < 2 {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap();
        let saved = forge
            .commit_held(
                &held,
                BRAIN,
                Change::Write(&[(path.clone(), edited.to_vec())]),
                &Author {
                    name: "Owner".into(),
                    email: "owner@example.invalid".into(),
                },
                "Annotate",
            )
            .await
            .unwrap();
        drop(held);
        saved
    };
    let (attempt, saved) = tokio::join!(pages::sync(&s, &forge), save);
    assert!(matches!(
        attempt,
        Err(IndexError::Forge(ForgeError::Stale(_)))
    ));
    pages::sync(&s, &forge).await.unwrap();
    assert_eq!(forge.read(BRAIN, None, &path).await.unwrap(), edited);
    assert_eq!(forge.head(BRAIN).await.unwrap(), Some(saved));
}

#[tokio::test]
async fn upgrading_does_not_publish_existing_knowledge_or_change_its_sources() {
    let (db, c) = crate::migrate::store_below("0274").await;
    batch!(c, "INSERT INTO world.agents (agent_id, model) VALUES ('a', 'test-model');
        SELECT memory.person_page('owner', false);
        INSERT INTO talk.messages (uid, source, agent_id, role, speaker, scope, content, content_sha256, ts) VALUES ('a:source', 'agent', 'a', 'user', 'owner', 'agent', 'Private source', 'x', now());
        INSERT INTO memory.lines (page_slug, at, grade, text) VALUES ('person:owner', current_date, 'agent', 'Existing knowledge');
        INSERT INTO memory.line_sources (line_id, message_id) SELECT line_id, message_id FROM memory.lines CROSS JOIN talk.messages WHERE uid = 'a:source';");
    let snapshot = "SELECT jsonb_build_array(to_jsonb(p) - 'holder', to_jsonb(l) - 'subject_key' - 'holder', to_jsonb(s) - 'holder')::text FROM memory.pages p JOIN memory.lines l ON l.page_slug=p.slug JOIN memory.line_sources s USING (line_id) WHERE p.slug='person:owner'";
    let before: String = q1!(c, snapshot);
    db.migrate("lina");
    let after: String = q1!(c, snapshot);
    assert_eq!(before, after);
    let holders: (String, String, String) = {
        let row = c
            .query_one(
                "SELECT p.holder, l.holder, s.holder FROM memory.pages p JOIN memory.lines l ON l.page_slug = p.slug JOIN memory.line_sources s USING (line_id) WHERE p.slug = 'person:owner'",
                &[],
            )
            .await
            .unwrap();
        (row.get(0), row.get(1), row.get(2))
    };
    assert_eq!(holders, ("owner".into(), "owner".into(), "owner".into()));
    assert_eq!(cnt!(c, "memory.lines WHERE subject_key IS NOT NULL"), 0);
    assert_eq!(cnt!(c, "memory.refinement_heads"), 0);
}

#[tokio::test]
async fn withdrawing_one_line_keeps_its_source_and_the_other_line_on_replay() {
    let db = db_init("brain_one_line", &["a"]);
    let c = owner(&db).await;
    let s = store(&db, 1).await;
    let forge = repository(&tmp_dir("brain-one-line"));
    let conversation = crate::open_conv(&c, "a", "app").await;
    ex!(
        c,
        "INSERT INTO talk.turns (turn_id, conversation_id, agent_id, state, model, reasoning_effort) VALUES (gen_random_uuid(), $1, 'a', 'complete', 'test', 'medium')",
        conversation
    );
    batch!(c, "INSERT INTO talk.messages (uid, source, agent_id, turn_id, role, speaker, scope, content, content_sha256, ts) SELECT 'a:source','agent','a',turn_id,'user','owner','agent','Private source','x',now() FROM talk.turns;
        INSERT INTO talk.messages (uid, source, agent_id, turn_id, role, content, content_sha256) SELECT 'a:reply','agent','a',turn_id,'assistant','Private reply','y' FROM talk.turns;");
    let source = "SELECT jsonb_agg(jsonb_build_array(to_jsonb(m),t.turn_id,c.conversation_id) ORDER BY m.message_id)::text FROM talk.messages m JOIN talk.turns t ON t.turn_id=m.turn_id JOIN talk.conversations c ON c.conversation_id=t.conversation_id";
    let before: String = q1!(c, source);
    let kept = refine(&s, "Blueberries in June", "Summer fruit").await;
    pages::sync(&s, &forge).await.unwrap();
    let first = forge.head(BRAIN).await.unwrap().unwrap();
    let safe = forge.files(BRAIN, &first, ".md").await.unwrap();
    let withdrawn = refine(&s, "Orchards in May", "Orchards").await;
    pages::sync(&s, &forge).await.unwrap();
    let two = forge.head(BRAIN).await.unwrap().unwrap();
    let mixed = forge.files(BRAIN, &two, ".md").await.unwrap();
    assert_eq!(mixed.len(), 1);
    assert!(
        std::str::from_utf8(&mixed[0].1)
            .unwrap()
            .contains("Orchards")
    );
    // Simulate the store withdrawing just this line and detaching its affected head.
    ex!(
        c,
        "UPDATE memory.refinement_heads h SET digest=NULL FROM memory.refinement_versions v WHERE v.page_id=h.page_id AND v.digest=h.digest AND $1=ANY(v.lines)",
        withdrawn
    );
    ex!(c, "DELETE FROM memory.lines WHERE line_id=$1", withdrawn);
    for change in [Change::Remove(&mixed), Change::Write(&mixed)] {
        forge
            .commit(BRAIN, change, &Author::core(), "Restore a version")
            .await
            .unwrap();
        pages::sync(&s, &forge).await.unwrap();
        pages::sync(&s, &forge).await.unwrap();
        let after: String = q1!(c, source);
        assert_eq!(after, before);
        assert_eq!(forge.files(BRAIN, &first, ".md").await.unwrap(), safe);
        assert_eq!(
            cnt!(
                c,
                "memory.lines WHERE line_id=$1 OR text LIKE '%Orchards%'",
                withdrawn
            ),
            0
        );
        assert_eq!(
            cnt!(c, "memory.pages WHERE compiled_truth LIKE '%Orchards%'"),
            0
        );
        assert_eq!(
            cnt!(
                c,
                "memory.lines JOIN memory.line_sources USING (line_id) WHERE line_id=$1 AND state='current'",
                kept
            ),
            1
        );
        let hits: Vec<String> = srows! { &s, "a", "SELECT ref FROM memory.search(ARRAY['blueberries','orchards'], NULL, NULL, 20) WHERE kind='line'" };
        assert_eq!(hits, [format!("line:{kept}")]);
    }
}

#[tokio::test]
async fn losing_channel_confirmation_blocks_an_old_version_of_the_fact() {
    let db = db_init("brain_channel", &["a"]);
    let c = owner(&db).await;
    let s = store(&db, 1).await;
    let forge = repository(&tmp_dir("brain-channel"));
    batch!(c, include_str!("../fixtures/channels/confirmation.sql"));
    let line: i64 = sc! { &s, "a", |tx| {
        let page: String = tx.query_one("SELECT memory.page_of('person:owner', false)", &[]).await?.get(0);
        let id = tx.query_one("SELECT memory.add_channel_line($1, NULL, current_date, 'Nine AM sailing', 1)", &[&page]).await?.get(0);
        tx.execute("SELECT memory.add_channel_line($1, NULL, current_date, 'Morning departure at nine', 3)", &[&page]).await?;
        Ok(id)
    } };
    pages::sync(&s, &forge).await.unwrap();
    assert_eq!(forge.head(BRAIN).await.unwrap(), None);
    sc! { &s, "a", |tx| {
        tx.execute("SELECT memory.confirm_line($1, 3, true)", &[&line]).await?;
        tx.execute("SELECT memory.set_compiled('person:owner', 'First sailing')", &[]).await?;
        Ok(())
    } };
    pages::sync(&s, &forge).await.unwrap();
    let head = forge.head(BRAIN).await.unwrap().unwrap();
    let files = forge.files(BRAIN, &head, ".md").await.unwrap();
    let published = std::str::from_utf8(&files[0].1).unwrap();
    assert!(published.contains("Nine AM sailing"));
    assert!(!published.contains("Morning departure at nine"));
    ex!(c, "DELETE FROM memory.channel_messages WHERE key='3'");
    pages::sync(&s, &forge).await.unwrap();
    let now = forge.read(BRAIN, None, &files[0].0).await.unwrap();
    assert!(!String::from_utf8(now).unwrap().contains("sailing"));
    forge
        .commit(BRAIN, Change::Write(&files), &Author::core(), "Restore")
        .await
        .unwrap();
    pages::sync(&s, &forge).await.unwrap();
    assert_eq!(
        cnt!(
            c,
            "memory.lines WHERE line_id=$1 AND NOT confirmed AND state='current'",
            line
        ),
        1
    );
    assert_eq!(
        cnt!(
            c,
            "memory.pages WHERE slug='person:owner' AND compiled_truth=''"
        ),
        1
    );
}

#[tokio::test]
async fn a_marked_owner_file_keeps_control_of_the_summary_on_restore() {
    let db = db_init("history_marked", &["a"]);
    let c = owner(&db).await;
    let s = store(&db, 1).await;
    let forge = repository(&tmp_dir("history-marked"));
    ex!(
        c,
        "INSERT INTO talk.messages (uid, source, agent_id, role, speaker, scope, content, content_sha256, ts) VALUES ('a:source', 'agent', 'a', 'user', 'owner', 'agent', 'Private source', 'x', now())"
    );
    refine(&s, "Apricots in May", "Earlier summary").await;
    pages::sync(&s, &forge).await.unwrap();
    let head = forge.head(BRAIN).await.unwrap().unwrap();
    let old = forge.files(BRAIN, &head, ".md").await.unwrap();
    let note = b"---\ntype: person\nperson: owner\n---\nOwner profile.\n";
    forge
        .commit(
            BRAIN,
            Change::Write(&[("Profile.md".into(), note.to_vec())]),
            &Author::core(),
            "Profile",
        )
        .await
        .unwrap();
    refine(&s, "Pears in July", "Pending summary").await;
    pages::sync(&s, &forge).await.unwrap();
    let bytes = forge.read(BRAIN, None, &old[0].0).await.unwrap();
    assert!(
        !String::from_utf8(bytes)
            .unwrap()
            .contains("Pending summary")
    );
    ex!(c, "SELECT memory.set_compiled('person:owner', '')");
    pages::sync(&s, &forge).await.unwrap();
    forge
        .commit(BRAIN, Change::Write(&old), &Author::core(), "Restore")
        .await
        .unwrap();
    pages::sync(&s, &forge).await.unwrap();
    assert_eq!(
        cnt!(
            c,
            "memory.pages WHERE slug='person:owner' AND compiled_truth=''"
        ),
        1
    );
    assert_eq!(
        cnt!(
            c,
            "memory.pages WHERE marked_person='owner' AND compiled_truth='Owner profile.' || chr(10)"
        ),
        1
    );
    assert_eq!(forge.read(BRAIN, None, "Profile.md").await.unwrap(), note);
}

#[tokio::test]
async fn reverting_past_a_later_empty_file_keeps_an_earlier_contested_snapshot() {
    let db = db_init("brain_contested_empty", &["a"]);
    let c = owner(&db).await;
    let s = store(&db, 1).await;
    let root = tmp_dir("brain-contested-empty");
    let forge = repository(&root);
    let git = |args: &[&str]| git_cfg(&root, &[], args);
    batch!(c, "INSERT INTO talk.messages (uid, source, agent_id, role, speaker, scope, content, content_sha256, ts) VALUES
        ('a:source', 'agent', 'a', 'user', 'owner', 'agent', 'Initial choice', 'x', now()),
        ('a:update', 'agent', 'a', 'user', 'owner', 'agent', 'Doubt', 'y', now())");
    let first = refine(&s, "Apricots in May", "").await;
    let second = refine(&s, "Chestnuts in October", "").await;
    sc! { &s, "a", |tx| {
        tx.execute("SELECT memory.contest_lines($1, $2, ARRAY(SELECT message_id FROM talk.messages WHERE uid = 'a:update'))", &[&first, &second]).await?;
        Ok(())
    } };
    pages::sync(&s, &forge).await.unwrap();
    let contested_head = forge.head(BRAIN).await.unwrap().unwrap();
    let contested_files = forge.files(BRAIN, &contested_head, ".md").await.unwrap();
    assert_eq!(contested_files.len(), 1);
    let contested_body = std::str::from_utf8(&contested_files[0].1).unwrap();
    assert!(contested_body.contains(&format!("<!-- contested: line:{first}<>line:{second} -->")));
    sc! { &s, "a", |tx| {
        let ended: bool = tx.query_one("SELECT memory.end_line($1, 'outdated', ARRAY(SELECT message_id FROM talk.messages WHERE uid = 'a:update'))", &[&first]).await?.get(0);
        assert!(ended);
        Ok(())
    } };
    pages::sync(&s, &forge).await.unwrap();
    sc! { &s, "a", |tx| {
        let ended: bool = tx.query_one("SELECT memory.end_line($1, 'outdated', ARRAY(SELECT message_id FROM talk.messages WHERE uid = 'a:update'))", &[&second]).await?.get(0);
        assert!(ended);
        Ok(())
    } };
    pages::sync(&s, &forge).await.unwrap();
    let empty_head = forge.head(BRAIN).await.unwrap().unwrap();
    let empty_files = forge.files(BRAIN, &empty_head, ".md").await.unwrap();
    assert_eq!(empty_files.len(), 1);
    let empty_body = std::str::from_utf8(&empty_files[0].1).unwrap();
    assert!(!empty_body.contains("<!-- contested:"));
    git(&["clone", "brain.git", "work"]);
    git(&["-C", "work", "revert", "--no-edit", "HEAD", "HEAD~1"]);
    git(&["-C", "work", "push", "origin", "main"]);
    let restored = git(&["-C", "work", "rev-parse", "HEAD"]);
    for _ in 0..2 {
        pages::sync(&s, &forge).await.unwrap();
        let pairs: Vec<(i64, i64)> = rows!(
            c,
            "SELECT line_id, contested_with FROM memory.lines WHERE page_slug = 'person:owner'
                AND state = 'contested' ORDER BY line_id"
            => |r| (r.get(0), r.get(1))
        );
        assert_eq!(
            pairs,
            [(first, second), (second, first)],
            "a later empty file must not overwrite the earlier contested snapshot"
        );
        assert_eq!(forge.head(BRAIN).await.unwrap().as_ref(), Some(&restored));
    }
    let found_first: Vec<String> = srows!(
        &s,
        "a",
        "SELECT ref FROM memory.search(ARRAY['Apricots'], NULL, NULL, 10) WHERE kind = 'line'"
    );
    let found_second: Vec<String> = srows!(
        &s,
        "a",
        "SELECT ref FROM memory.search(ARRAY['Chestnuts'], NULL, NULL, 10) WHERE kind = 'line'"
    );
    assert_eq!(found_first, [format!("line:{first}")]);
    assert_eq!(found_second, [format!("line:{second}")]);
}

#[tokio::test]
async fn reverting_a_published_fact_after_it_becomes_contested_removes_it_from_search() {
    let db = db_init("brain_revert_contested_prior", &["a"]);
    let c = owner(&db).await;
    let s = store(&db, 1).await;
    let root = tmp_dir("brain-revert-contested-prior");
    let forge = repository(&root);
    let git = |args: &[&str]| git_cfg(&root, &[], args);
    batch!(c, "INSERT INTO talk.messages (uid, source, agent_id, role, speaker, scope, content, content_sha256, ts) VALUES
        ('a:source', 'agent', 'a', 'user', 'owner', 'agent', 'Initial choice', 'x', now()),
        ('a:update', 'agent', 'a', 'user', 'owner', 'agent', 'Rival choice', 'y', now())");
    let published = refine(&s, "Apricots in May", "").await;
    pages::sync(&s, &forge).await.unwrap();
    let rival = refine(&s, "Chestnuts in October", "").await;
    sc! { &s, "a", |tx| {
        tx.execute("SELECT memory.contest_lines($1, $2, ARRAY(SELECT message_id FROM talk.messages WHERE uid = 'a:update'))", &[&published, &rival]).await?;
        Ok(())
    } };
    git(&["clone", "brain.git", "work"]);
    git(&["-C", "work", "revert", "--no-edit", "HEAD"]);
    git(&["-C", "work", "push", "origin", "main"]);
    pages::sync(&s, &forge).await.unwrap();
    assert_eq!(
        cnt!(
            c,
            "memory.lines WHERE line_id = $1 AND state = 'ended' AND end_reason = 'forge_revert' AND contested_with IS NULL",
            published
        ),
        1
    );
    assert_eq!(
        cnt!(
            c,
            "memory.lines WHERE line_id = $1 AND state = 'current' AND contested_with IS NULL",
            rival
        ),
        1
    );
    let found_published: Vec<String> = srows!(
        &s,
        "a",
        "SELECT ref FROM memory.search(ARRAY['Apricots'], NULL, NULL, 10) WHERE kind = 'line'"
    );
    let found_rival: Vec<String> = srows!(
        &s,
        "a",
        "SELECT ref FROM memory.search(ARRAY['Chestnuts'], NULL, NULL, 10) WHERE kind = 'line'"
    );
    assert!(found_published.is_empty());
    assert_eq!(found_rival, [format!("line:{rival}")]);
}

#[tokio::test]
async fn reverting_the_first_publication_of_a_contest_only_snapshot_removes_both_facts() {
    let db = db_init("brain_revert_contest_only", &["a"]);
    let c = owner(&db).await;
    let s = store(&db, 1).await;
    let root = tmp_dir("brain-revert-contest-only");
    let forge = repository(&root);
    let git = |args: &[&str]| git_cfg(&root, &[], args);
    batch!(c, "INSERT INTO talk.messages (uid, source, agent_id, role, speaker, scope, content, content_sha256, ts) VALUES
        ('a:source', 'agent', 'a', 'user', 'owner', 'agent', 'Initial choice', 'x', now()),
        ('a:update', 'agent', 'a', 'user', 'owner', 'agent', 'Rival choice', 'y', now())");
    let first = refine(&s, "Apricots in May", "").await;
    let second = refine(&s, "Chestnuts in October", "").await;
    sc! { &s, "a", |tx| {
        tx.execute("SELECT memory.contest_lines($1, $2, ARRAY(SELECT message_id FROM talk.messages WHERE uid = 'a:update'))", &[&first, &second]).await?;
        Ok(())
    } };
    pages::sync(&s, &forge).await.unwrap();
    git(&["clone", "brain.git", "work"]);
    git(&["-C", "work", "revert", "--no-edit", "HEAD"]);
    git(&["-C", "work", "push", "origin", "main"]);
    let undo = git(&["-C", "work", "rev-parse", "HEAD"]);
    for _ in 0..2 {
        pages::sync(&s, &forge).await.unwrap();
        assert_eq!(
            cnt!(
                c,
                "memory.lines WHERE line_id IN ($1, $2) AND state = 'ended' AND end_reason = 'forge_revert' AND contested_with IS NULL",
                first,
                second
            ),
            2
        );
        assert_eq!(forge.head(BRAIN).await.unwrap().as_ref(), Some(&undo));
    }
    let found_first: Vec<String> = srows!(
        &s,
        "a",
        "SELECT ref FROM memory.search(ARRAY['Apricots'], NULL, NULL, 10) WHERE kind = 'line'"
    );
    let found_second: Vec<String> = srows!(
        &s,
        "a",
        "SELECT ref FROM memory.search(ARRAY['Chestnuts'], NULL, NULL, 10) WHERE kind = 'line'"
    );
    assert!(found_first.is_empty());
    assert!(found_second.is_empty());
}

#[tokio::test]
async fn reverting_a_contested_fact_replacement_restores_the_previous_contest() {
    let db = db_init("brain_revert_contested_replace", &["a"]);
    let c = owner(&db).await;
    let s = store(&db, 1).await;
    let root = tmp_dir("brain-revert-contested-replace");
    let forge = repository(&root);
    let git = |args: &[&str]| git_cfg(&root, &[], args);
    batch!(c, "INSERT INTO talk.messages (uid, source, agent_id, role, speaker, scope, content, content_sha256, ts) VALUES
        ('a:source', 'agent', 'a', 'user', 'owner', 'agent', 'Initial choice', 'x', now()),
        ('a:update', 'agent', 'a', 'user', 'owner', 'agent', 'Update choice', 'y', now())");
    let first = refine(&s, "Apricots in May", "").await;
    let second = refine(&s, "Chestnuts in October", "").await;
    sc! { &s, "a", |tx| {
        tx.execute("SELECT memory.contest_lines($1, $2, ARRAY(SELECT message_id FROM talk.messages WHERE uid = 'a:update'))", &[&first, &second]).await?;
        Ok(())
    } };
    pages::sync(&s, &forge).await.unwrap();
    let third = replace(&s, first, "Blueberries in June").await;
    pages::sync(&s, &forge).await.unwrap();
    git(&["clone", "brain.git", "work"]);
    git(&["-C", "work", "revert", "--no-edit", "HEAD"]);
    git(&["-C", "work", "push", "origin", "main"]);
    let restored = git(&["-C", "work", "rev-parse", "HEAD"]);
    for _ in 0..2 {
        pages::sync(&s, &forge).await.unwrap();
        let pairs: Vec<(i64, i64)> = rows!(
            c,
            "SELECT line_id, contested_with FROM memory.lines WHERE page_slug = 'person:owner'
                AND state = 'contested' AND replaced_by IS NULL ORDER BY line_id"
            => |r| (r.get(0), r.get(1))
        );
        assert_eq!(pairs, [(first, second), (second, first)]);
        assert_eq!(
            cnt!(
                c,
                "memory.lines WHERE line_id = $1 AND state = 'ended' AND end_reason = 'forge_revert' AND contested_with IS NULL",
                third
            ),
            1
        );
        assert_eq!(forge.head(BRAIN).await.unwrap().as_ref(), Some(&restored));
    }
    let found_first: Vec<String> = srows!(
        &s,
        "a",
        "SELECT ref FROM memory.search(ARRAY['Apricots'], NULL, NULL, 10) WHERE kind = 'line'"
    );
    let found_second: Vec<String> = srows!(
        &s,
        "a",
        "SELECT ref FROM memory.search(ARRAY['Chestnuts'], NULL, NULL, 10) WHERE kind = 'line'"
    );
    let found_third: Vec<String> = srows!(
        &s,
        "a",
        "SELECT ref FROM memory.search(ARRAY['Blueberries'], NULL, NULL, 10) WHERE kind = 'line'"
    );
    assert_eq!(found_first, [format!("line:{first}")]);
    assert_eq!(found_second, [format!("line:{second}")]);
    assert!(found_third.is_empty());
}

#[tokio::test]
async fn reverting_the_first_publication_after_upgrade_restores_the_pre_upgrade_summary() {
    let (db, c) = crate::migrate::store_below("0274").await;
    batch!(c, "INSERT INTO world.agents (agent_id, model) VALUES ('a', 'test-model');
        SELECT memory.person_page('owner', false);
        SELECT memory.set_compiled('person:owner', 'Before upgrade');
        INSERT INTO talk.messages (uid, source, agent_id, role, speaker, scope, content, content_sha256, ts) VALUES ('a:source', 'agent', 'a', 'user', 'owner', 'agent', 'Private source', 'x', now());
        INSERT INTO memory.lines (page_slug, at, grade, text) VALUES ('person:owner', current_date, 'agent', 'Existing knowledge');
        INSERT INTO memory.line_sources (line_id, message_id) SELECT line_id, message_id FROM memory.lines CROSS JOIN talk.messages WHERE uid = 'a:source';");
    db.migrate("lina");
    let s = Store::connect(&db.app_dsn("lina"), 1).await.unwrap();
    let root = tmp_dir("brain-upgrade-summary");
    let forge = repository(&root);
    let git = |args: &[&str]| git_cfg(&root, &[], args);
    pages::sync(&s, &forge).await.unwrap();
    assert_eq!(forge.head(BRAIN).await.unwrap(), None);
    ex!(
        c,
        "SELECT memory.set_compiled('person:owner', 'After upgrade')"
    );
    pages::sync(&s, &forge).await.unwrap();
    let published = forge.head(BRAIN).await.unwrap().unwrap();
    let files = forge.files(BRAIN, &published, ".md").await.unwrap();
    assert_eq!(files.len(), 1);
    assert!(
        std::str::from_utf8(&files[0].1)
            .unwrap()
            .contains("After upgrade")
    );
    git(&["clone", "brain.git", "work"]);
    git(&["-C", "work", "revert", "--no-edit", "HEAD"]);
    git(&["-C", "work", "push", "origin", "main"]);
    let undo = git(&["-C", "work", "rev-parse", "HEAD"]);
    for _ in 0..2 {
        pages::sync(&s, &forge).await.unwrap();
        let compiled: String = q1!(
            c,
            "SELECT compiled_truth FROM memory.pages WHERE slug = 'person:owner'"
        );
        assert_eq!(compiled, "Before upgrade");
        assert_eq!(forge.head(BRAIN).await.unwrap().as_ref(), Some(&undo));
    }
    git(&["-C", "work", "revert", "--no-edit", "HEAD"]);
    git(&["-C", "work", "push", "origin", "main"]);
    let redo = git(&["-C", "work", "rev-parse", "HEAD"]);
    for _ in 0..2 {
        pages::sync(&s, &forge).await.unwrap();
        let compiled: String = q1!(
            c,
            "SELECT compiled_truth FROM memory.pages WHERE slug = 'person:owner'"
        );
        assert_eq!(compiled, "After upgrade");
        assert_eq!(forge.head(BRAIN).await.unwrap().as_ref(), Some(&redo));
    }
}

#[tokio::test]
async fn reverting_the_first_publication_after_upgrade_restores_replaced_pre_upgrade_facts() {
    let (db, c) = crate::migrate::store_below("0274").await;
    batch!(c, "INSERT INTO world.agents (agent_id, model) VALUES ('a', 'test-model');
        SELECT memory.person_page('owner', false);
        SELECT memory.set_compiled('person:owner', 'Before upgrade');
        INSERT INTO talk.messages (uid, source, agent_id, role, speaker, scope, content, content_sha256, ts) VALUES
            ('a:source', 'agent', 'a', 'user', 'owner', 'agent', 'Private source', 'x', now()),
            ('a:update', 'agent', 'a', 'user', 'owner', 'agent', 'Updated source', 'y', now());");
    let replaced: i64 = q1!(
        c,
        "INSERT INTO memory.lines (page_slug, at, grade, text)
            VALUES ('person:owner', current_date, 'agent', 'Apricots in April')
            RETURNING line_id"
    );
    let kept: i64 = q1!(
        c,
        "INSERT INTO memory.lines (page_slug, at, grade, text)
            VALUES ('person:owner', current_date, 'agent', 'Chestnuts in October')
            RETURNING line_id"
    );
    batch!(
        c,
        "INSERT INTO memory.line_sources (line_id, message_id)
            SELECT l.line_id, m.message_id FROM memory.lines l
            CROSS JOIN talk.messages m WHERE m.uid = 'a:source';"
    );
    db.migrate("lina");
    let s = Store::connect(&db.app_dsn("lina"), 1).await.unwrap();
    let root = tmp_dir("brain-upgrade-facts");
    let forge = repository(&root);
    let git = |args: &[&str]| git_cfg(&root, &[], args);
    assert_eq!(cnt!(c, "memory.refinement_heads"), 0);
    pages::sync(&s, &forge).await.unwrap();
    assert_eq!(forge.head(BRAIN).await.unwrap(), None);

    let replacement = replace(&s, replaced, "Blueberries in June").await;
    pages::sync(&s, &forge).await.unwrap();
    let published = forge.head(BRAIN).await.unwrap().unwrap();
    let files = forge.files(BRAIN, &published, ".md").await.unwrap();
    assert_eq!(files.len(), 1);
    assert!(
        std::str::from_utf8(&files[0].1)
            .unwrap()
            .contains("Blueberries in June")
    );

    git(&["clone", "brain.git", "work"]);
    git(&["-C", "work", "revert", "--no-edit", "HEAD"]);
    git(&["-C", "work", "push", "origin", "main"]);
    let undo = git(&["-C", "work", "rev-parse", "HEAD"]);
    for _ in 0..2 {
        pages::sync(&s, &forge).await.unwrap();
        assert_eq!(
            cnt!(
                c,
                "memory.lines WHERE line_id = $1 AND state = 'current' AND replaced_by IS NULL",
                replaced
            ),
            1
        );
        assert_eq!(
            cnt!(
                c,
                "memory.lines WHERE line_id = $1 AND state = 'current'",
                kept
            ),
            1
        );
        assert_eq!(
            cnt!(
                c,
                "memory.lines WHERE line_id = $1 AND state = 'ended' AND end_reason = 'forge_revert'",
                replacement
            ),
            1
        );
        let compiled: String = q1!(
            c,
            "SELECT compiled_truth FROM memory.pages WHERE slug = 'person:owner'"
        );
        assert_eq!(compiled, "Before upgrade");
        assert_eq!(forge.head(BRAIN).await.unwrap().as_ref(), Some(&undo));
    }
    let found_replaced: Vec<String> = srows!(
        &s,
        "a",
        "SELECT ref FROM memory.search(ARRAY['Apricots'], NULL, NULL, 10) WHERE kind = 'line'"
    );
    let found_kept: Vec<String> = srows!(
        &s,
        "a",
        "SELECT ref FROM memory.search(ARRAY['Chestnuts'], NULL, NULL, 10) WHERE kind = 'line'"
    );
    let found_replacement: Vec<String> = srows!(
        &s,
        "a",
        "SELECT ref FROM memory.search(ARRAY['Blueberries'], NULL, NULL, 10) WHERE kind = 'line'"
    );
    assert_eq!(found_replaced, [format!("line:{replaced}")]);
    assert_eq!(found_kept, [format!("line:{kept}")]);
    assert!(found_replacement.is_empty());

    git(&["-C", "work", "revert", "--no-edit", "HEAD"]);
    git(&["-C", "work", "push", "origin", "main"]);
    let redo = git(&["-C", "work", "rev-parse", "HEAD"]);
    for _ in 0..2 {
        pages::sync(&s, &forge).await.unwrap();
        assert_eq!(
            cnt!(
                c,
                "memory.lines WHERE line_id = $1 AND state = 'current'",
                replacement
            ),
            1
        );
        assert_eq!(
            cnt!(
                c,
                "memory.lines WHERE line_id = $1 AND state = 'current'",
                kept
            ),
            1
        );
        assert_eq!(
            cnt!(
                c,
                "memory.lines WHERE line_id = $1 AND state = 'ended' AND end_reason = 'forge_revert'",
                replaced
            ),
            1
        );
        assert_eq!(forge.head(BRAIN).await.unwrap().as_ref(), Some(&redo));
    }
    let found_replaced: Vec<String> = srows!(
        &s,
        "a",
        "SELECT ref FROM memory.search(ARRAY['Apricots'], NULL, NULL, 10) WHERE kind = 'line'"
    );
    let found_kept: Vec<String> = srows!(
        &s,
        "a",
        "SELECT ref FROM memory.search(ARRAY['Chestnuts'], NULL, NULL, 10) WHERE kind = 'line'"
    );
    let found_replacement: Vec<String> = srows!(
        &s,
        "a",
        "SELECT ref FROM memory.search(ARRAY['Blueberries'], NULL, NULL, 10) WHERE kind = 'line'"
    );
    assert!(found_replaced.is_empty());
    assert_eq!(found_kept, [format!("line:{kept}")]);
    assert_eq!(found_replacement, [format!("line:{replacement}")]);
}

#[tokio::test]
async fn reverting_an_intermediate_publication_after_upgrade_restores_replaced_pre_upgrade_facts() {
    let (db, c) = crate::migrate::store_below("0274").await;
    batch!(c, "INSERT INTO world.agents (agent_id, model) VALUES ('a', 'test-model');
        SELECT memory.person_page('owner', false);
        INSERT INTO talk.messages (uid, source, agent_id, role, speaker, scope, content, content_sha256, ts) VALUES
            ('a:source', 'agent', 'a', 'user', 'owner', 'agent', 'Private source', 'x', now()),
            ('a:update', 'agent', 'a', 'user', 'owner', 'agent', 'Updated source', 'y', now());");
    let pre: i64 = q1!(
        c,
        "INSERT INTO memory.lines (page_slug, at, grade, text)
            VALUES ('person:owner', current_date, 'agent', 'Apricots in April')
            RETURNING line_id"
    );
    batch!(
        c,
        "INSERT INTO memory.line_sources (line_id, message_id)
            SELECT l.line_id, m.message_id FROM memory.lines l
            CROSS JOIN talk.messages m WHERE m.uid = 'a:source';"
    );
    db.migrate("lina");
    let s = Store::connect(&db.app_dsn("lina"), 1).await.unwrap();
    let root = tmp_dir("brain-upgrade-intermediate");
    let forge = repository(&root);
    let git = |args: &[&str]| git_cfg(&root, &[], args);
    pages::sync(&s, &forge).await.unwrap();
    assert_eq!(forge.head(BRAIN).await.unwrap(), None);

    let added = refine(&s, "Chestnuts in October", "Autumn").await;
    pages::sync(&s, &forge).await.unwrap();
    let replacement = replace(&s, pre, "Blueberries in June").await;
    pages::sync(&s, &forge).await.unwrap();

    git(&["clone", "brain.git", "work"]);
    git(&["-C", "work", "revert", "--no-edit", "HEAD"]);
    git(&["-C", "work", "push", "origin", "main"]);
    let undo = git(&["-C", "work", "rev-parse", "HEAD"]);
    for _ in 0..2 {
        pages::sync(&s, &forge).await.unwrap();
        assert_eq!(
            cnt!(
                c,
                "memory.lines WHERE line_id = $1 AND state = 'current' AND replaced_by IS NULL",
                pre
            ),
            1
        );
        assert_eq!(
            cnt!(
                c,
                "memory.lines WHERE line_id = $1 AND state = 'current'",
                added
            ),
            1
        );
        assert_eq!(
            cnt!(
                c,
                "memory.lines WHERE line_id = $1 AND state = 'ended' AND end_reason = 'forge_revert'",
                replacement
            ),
            1
        );
        assert_eq!(forge.head(BRAIN).await.unwrap().as_ref(), Some(&undo));
    }
    let found_pre: Vec<String> = srows!(
        &s,
        "a",
        "SELECT ref FROM memory.search(ARRAY['Apricots'], NULL, NULL, 10) WHERE kind = 'line'"
    );
    let found_added: Vec<String> = srows!(
        &s,
        "a",
        "SELECT ref FROM memory.search(ARRAY['Chestnuts'], NULL, NULL, 10) WHERE kind = 'line'"
    );
    let found_replacement: Vec<String> = srows!(
        &s,
        "a",
        "SELECT ref FROM memory.search(ARRAY['Blueberries'], NULL, NULL, 10) WHERE kind = 'line'"
    );
    assert_eq!(found_pre, [format!("line:{pre}")]);
    assert_eq!(found_added, [format!("line:{added}")]);
    assert!(found_replacement.is_empty());

    git(&["-C", "work", "revert", "--no-edit", "HEAD"]);
    git(&["-C", "work", "push", "origin", "main"]);
    let redo = git(&["-C", "work", "rev-parse", "HEAD"]);
    for _ in 0..2 {
        pages::sync(&s, &forge).await.unwrap();
        assert_eq!(
            cnt!(
                c,
                "memory.lines WHERE line_id = $1 AND state = 'ended' AND end_reason = 'forge_revert'",
                pre
            ),
            1
        );
        assert_eq!(
            cnt!(
                c,
                "memory.lines WHERE line_id = $1 AND state = 'current'",
                added
            ),
            1
        );
        assert_eq!(
            cnt!(
                c,
                "memory.lines WHERE line_id = $1 AND state = 'current'",
                replacement
            ),
            1
        );
        assert_eq!(forge.head(BRAIN).await.unwrap().as_ref(), Some(&redo));
    }
    let found_pre: Vec<String> = srows!(
        &s,
        "a",
        "SELECT ref FROM memory.search(ARRAY['Apricots'], NULL, NULL, 10) WHERE kind = 'line'"
    );
    let found_added: Vec<String> = srows!(
        &s,
        "a",
        "SELECT ref FROM memory.search(ARRAY['Chestnuts'], NULL, NULL, 10) WHERE kind = 'line'"
    );
    let found_replacement: Vec<String> = srows!(
        &s,
        "a",
        "SELECT ref FROM memory.search(ARRAY['Blueberries'], NULL, NULL, 10) WHERE kind = 'line'"
    );
    assert!(found_pre.is_empty());
    assert_eq!(found_added, [format!("line:{added}")]);
    assert_eq!(found_replacement, [format!("line:{replacement}")]);
}

#[tokio::test]
async fn reverting_a_removal_only_first_publication_after_upgrade_restores_fact_and_summary() {
    let (db, c) = crate::migrate::store_below("0274").await;
    batch!(c, "INSERT INTO world.agents (agent_id, model) VALUES ('a', 'test-model');
        SELECT memory.person_page('owner', false);
        SELECT memory.set_compiled('person:owner', 'Before upgrade');
        INSERT INTO talk.messages (uid, source, agent_id, role, speaker, scope, content, content_sha256, ts) VALUES
            ('a:source', 'agent', 'a', 'user', 'owner', 'agent', 'Private source', 'x', now()),
            ('a:update', 'agent', 'a', 'user', 'owner', 'agent', 'Updated source', 'y', now());");
    let pre: i64 = q1!(
        c,
        "INSERT INTO memory.lines (page_slug, at, grade, text)
            VALUES ('person:owner', current_date, 'agent', 'Apricots in April')
            RETURNING line_id"
    );
    batch!(
        c,
        "INSERT INTO memory.line_sources (line_id, message_id)
            SELECT l.line_id, m.message_id FROM memory.lines l
            CROSS JOIN talk.messages m WHERE m.uid = 'a:source';"
    );
    db.migrate("lina");
    let s = Store::connect(&db.app_dsn("lina"), 1).await.unwrap();
    let root = tmp_dir("brain-upgrade-removal");
    let forge = repository(&root);
    let git = |args: &[&str]| git_cfg(&root, &[], args);
    assert_eq!(cnt!(c, "memory.refinement_heads"), 0);
    pages::sync(&s, &forge).await.unwrap();
    assert_eq!(forge.head(BRAIN).await.unwrap(), None);

    sc! { &s, "a", |tx| {
        let ended: bool = tx
            .query_one(
                "SELECT memory.end_line($1, 'outdated', ARRAY(SELECT message_id FROM talk.messages WHERE uid = 'a:update'))",
                &[&pre],
            )
            .await?
            .get(0);
        assert!(ended);
        Ok(())
    } };
    pages::sync(&s, &forge).await.unwrap();
    let published = forge.head(BRAIN).await.unwrap().unwrap();
    let files = forge.files(BRAIN, &published, ".md").await.unwrap();
    assert_eq!(files.len(), 1);
    let text = std::str::from_utf8(&files[0].1).unwrap();
    assert!(!text.contains("Apricots in April"));
    assert!(!text.contains("Before upgrade"));

    git(&["clone", "brain.git", "work"]);
    git(&["-C", "work", "revert", "--no-edit", "HEAD"]);
    git(&["-C", "work", "push", "origin", "main"]);
    let undo = git(&["-C", "work", "rev-parse", "HEAD"]);
    for _ in 0..2 {
        pages::sync(&s, &forge).await.unwrap();
        assert_eq!(
            cnt!(
                c,
                "memory.lines WHERE line_id = $1 AND state = 'current'",
                pre
            ),
            1
        );
        let compiled: String = q1!(
            c,
            "SELECT compiled_truth FROM memory.pages WHERE slug = 'person:owner'"
        );
        assert_eq!(compiled, "Before upgrade");
        assert_eq!(forge.head(BRAIN).await.unwrap().as_ref(), Some(&undo));
    }
    let found: Vec<String> = srows!(
        &s,
        "a",
        "SELECT ref FROM memory.search(ARRAY['Apricots'], NULL, NULL, 10) WHERE kind = 'line'"
    );
    assert_eq!(found, [format!("line:{pre}")]);

    git(&["-C", "work", "revert", "--no-edit", "HEAD"]);
    git(&["-C", "work", "push", "origin", "main"]);
    let redo = git(&["-C", "work", "rev-parse", "HEAD"]);
    for _ in 0..2 {
        pages::sync(&s, &forge).await.unwrap();
        assert_eq!(
            cnt!(
                c,
                "memory.lines WHERE line_id = $1 AND state = 'ended' AND end_reason = 'forge_revert'",
                pre
            ),
            1
        );
        let compiled: String = q1!(
            c,
            "SELECT compiled_truth FROM memory.pages WHERE slug = 'person:owner'"
        );
        assert_eq!(compiled, "");
        assert_eq!(forge.head(BRAIN).await.unwrap().as_ref(), Some(&redo));
    }
    let found: Vec<String> = srows!(
        &s,
        "a",
        "SELECT ref FROM memory.search(ARRAY['Apricots'], NULL, NULL, 10) WHERE kind = 'line'"
    );
    assert!(found.is_empty());
}

#[tokio::test]
async fn ending_a_baseline_fact_after_publishing_a_new_fact_creates_a_revertable_commit() {
    let (db, c) = crate::migrate::store_below("0274").await;
    batch!(c, "INSERT INTO world.agents (agent_id, model) VALUES ('a', 'test-model');
        SELECT memory.person_page('owner', false);
        INSERT INTO talk.messages (uid, source, agent_id, role, speaker, scope, content, content_sha256, ts) VALUES
            ('a:source', 'agent', 'a', 'user', 'owner', 'agent', 'Private source', 'x', now()),
            ('a:update', 'agent', 'a', 'user', 'owner', 'agent', 'Updated source', 'y', now());");
    let pre: i64 = q1!(
        c,
        "INSERT INTO memory.lines (page_slug, at, grade, text)
            VALUES ('person:owner', current_date, 'agent', 'Apricots in April')
            RETURNING line_id"
    );
    batch!(
        c,
        "INSERT INTO memory.line_sources (line_id, message_id)
            SELECT l.line_id, m.message_id FROM memory.lines l
            CROSS JOIN talk.messages m WHERE m.uid = 'a:source';"
    );
    db.migrate("lina");
    let s = Store::connect(&db.app_dsn("lina"), 1).await.unwrap();
    let root = tmp_dir("brain-upgrade-hidden-id");
    let forge = repository(&root);
    let git = |args: &[&str]| git_cfg(&root, &[], args);
    pages::sync(&s, &forge).await.unwrap();
    assert_eq!(forge.head(BRAIN).await.unwrap(), None);

    let added: i64 = sc! { &s, "a", |tx| {
        let row = tx
            .query_one(
                "SELECT outcome, line_id FROM memory.remember_line('person:owner', current_date, 'Chestnuts in October',
                    (SELECT message_id FROM talk.messages WHERE uid = 'a:source'), NULL, NULL)",
                &[],
            )
            .await?;
        assert_eq!(row.get::<_, &str>(0), "added");
        Ok(row.get::<_, i64>(1))
    } };
    pages::sync(&s, &forge).await.unwrap();
    let first = forge.head(BRAIN).await.unwrap().unwrap();

    sc! { &s, "a", |tx| {
        let ended: bool = tx
            .query_one(
                "SELECT memory.end_line($1, 'outdated', ARRAY(SELECT message_id FROM talk.messages WHERE uid = 'a:update'))",
                &[&pre],
            )
            .await?
            .get(0);
        assert!(ended);
        Ok(())
    } };
    pages::sync(&s, &forge).await.unwrap();
    let second = forge.head(BRAIN).await.unwrap().unwrap();
    assert_ne!(
        second, first,
        "ending a pre-upgrade baseline fact must create a distinct Forge commit"
    );

    git(&["clone", "brain.git", "work"]);
    git(&["-C", "work", "revert", "--no-edit", "HEAD"]);
    git(&["-C", "work", "push", "origin", "main"]);
    let undo = git(&["-C", "work", "rev-parse", "HEAD"]);
    for _ in 0..2 {
        pages::sync(&s, &forge).await.unwrap();
        assert_eq!(
            cnt!(
                c,
                "memory.lines WHERE line_id = $1 AND state = 'current'",
                pre
            ),
            1
        );
        assert_eq!(
            cnt!(
                c,
                "memory.lines WHERE line_id = $1 AND state = 'current'",
                added
            ),
            1
        );
        assert_eq!(forge.head(BRAIN).await.unwrap().as_ref(), Some(&undo));
    }
    let found_pre: Vec<String> = srows!(
        &s,
        "a",
        "SELECT ref FROM memory.search(ARRAY['Apricots'], NULL, NULL, 10) WHERE kind = 'line'"
    );
    let found_added: Vec<String> = srows!(
        &s,
        "a",
        "SELECT ref FROM memory.search(ARRAY['Chestnuts'], NULL, NULL, 10) WHERE kind = 'line'"
    );
    assert_eq!(found_pre, [format!("line:{pre}")]);
    assert_eq!(found_added, [format!("line:{added}")]);

    git(&["-C", "work", "revert", "--no-edit", "HEAD"]);
    git(&["-C", "work", "push", "origin", "main"]);
    let redo = git(&["-C", "work", "rev-parse", "HEAD"]);
    for _ in 0..2 {
        pages::sync(&s, &forge).await.unwrap();
        assert_eq!(
            cnt!(
                c,
                "memory.lines WHERE line_id = $1 AND state = 'ended' AND end_reason = 'forge_revert'",
                pre
            ),
            1
        );
        assert_eq!(
            cnt!(
                c,
                "memory.lines WHERE line_id = $1 AND state = 'current'",
                added
            ),
            1
        );
        assert_eq!(forge.head(BRAIN).await.unwrap().as_ref(), Some(&redo));
    }
    let found_pre: Vec<String> = srows!(
        &s,
        "a",
        "SELECT ref FROM memory.search(ARRAY['Apricots'], NULL, NULL, 10) WHERE kind = 'line'"
    );
    let found_added: Vec<String> = srows!(
        &s,
        "a",
        "SELECT ref FROM memory.search(ARRAY['Chestnuts'], NULL, NULL, 10) WHERE kind = 'line'"
    );
    assert!(found_pre.is_empty());
    assert_eq!(found_added, [format!("line:{added}")]);
}

#[tokio::test]
async fn reverting_a_first_publication_that_contests_a_pre_upgrade_fact_restores_it() {
    let (db, c) = crate::migrate::store_below("0274").await;
    batch!(c, "INSERT INTO world.agents (agent_id, model) VALUES ('a', 'test-model');
        SELECT memory.person_page('owner', false);
        INSERT INTO talk.messages (uid, source, agent_id, role, speaker, scope, content, content_sha256, ts) VALUES
            ('a:source', 'agent', 'a', 'user', 'owner', 'agent', 'Private source', 'x', now()),
            ('a:update', 'agent', 'a', 'user', 'owner', 'agent', 'Updated source', 'y', now());");
    let pre: i64 = q1!(
        c,
        "INSERT INTO memory.lines (page_slug, at, grade, text)
            VALUES ('person:owner', current_date, 'agent', 'Apricots in April')
            RETURNING line_id"
    );
    batch!(
        c,
        "INSERT INTO memory.line_sources (line_id, message_id)
            SELECT l.line_id, m.message_id FROM memory.lines l
            CROSS JOIN talk.messages m WHERE m.uid = 'a:source';"
    );
    db.migrate("lina");
    let s = Store::connect(&db.app_dsn("lina"), 1).await.unwrap();
    let root = tmp_dir("brain-upgrade-contest");
    let forge = repository(&root);
    let git = |args: &[&str]| git_cfg(&root, &[], args);
    pages::sync(&s, &forge).await.unwrap();
    assert_eq!(forge.head(BRAIN).await.unwrap(), None);

    let rival: i64 = sc! { &s, "a", |tx| {
        let row = tx
            .query_one(
                "SELECT outcome, line_id FROM memory.remember_line('person:owner', current_date, 'Blueberries in June',
                    (SELECT message_id FROM talk.messages WHERE uid = 'a:update'), NULL, NULL)",
                &[],
            )
            .await?;
        assert_eq!(row.get::<_, &str>(0), "added");
        let rival: i64 = row.get(1);
        tx.execute(
            "SELECT memory.contest_lines($1, $2, ARRAY(SELECT message_id FROM talk.messages WHERE uid = 'a:update'))",
            &[&pre, &rival],
        )
        .await?;
        Ok(rival)
    } };
    pages::sync(&s, &forge).await.unwrap();
    let published = forge.head(BRAIN).await.unwrap().unwrap();
    let files = forge.files(BRAIN, &published, ".md").await.unwrap();
    assert_eq!(files.len(), 1);
    assert!(
        std::str::from_utf8(&files[0].1)
            .unwrap()
            .contains(&format!("<!-- contested: line:{pre}<>line:{rival} -->"))
    );

    git(&["clone", "brain.git", "work"]);
    git(&["-C", "work", "revert", "--no-edit", "HEAD"]);
    git(&["-C", "work", "push", "origin", "main"]);
    let undo = git(&["-C", "work", "rev-parse", "HEAD"]);
    for _ in 0..2 {
        pages::sync(&s, &forge).await.unwrap();
        assert_eq!(
            cnt!(
                c,
                "memory.lines WHERE line_id = $1 AND state = 'current' AND contested_with IS NULL",
                pre
            ),
            1
        );
        assert_eq!(
            cnt!(
                c,
                "memory.lines WHERE line_id = $1 AND state = 'ended' AND end_reason = 'forge_revert' AND contested_with IS NULL",
                rival
            ),
            1
        );
        assert_eq!(forge.head(BRAIN).await.unwrap().as_ref(), Some(&undo));
    }
    let found_pre: Vec<String> = srows!(
        &s,
        "a",
        "SELECT ref FROM memory.search(ARRAY['Apricots'], NULL, NULL, 10) WHERE kind = 'line'"
    );
    let found_rival: Vec<String> = srows!(
        &s,
        "a",
        "SELECT ref FROM memory.search(ARRAY['Blueberries'], NULL, NULL, 10) WHERE kind = 'line'"
    );
    assert_eq!(found_pre, [format!("line:{pre}")]);
    assert!(found_rival.is_empty());

    git(&["-C", "work", "revert", "--no-edit", "HEAD"]);
    git(&["-C", "work", "push", "origin", "main"]);
    let redo = git(&["-C", "work", "rev-parse", "HEAD"]);
    for _ in 0..2 {
        pages::sync(&s, &forge).await.unwrap();
        let pairs: Vec<(i64, i64)> = rows!(
            c,
            "SELECT line_id, contested_with FROM memory.lines WHERE page_slug = 'person:owner'
                AND state = 'contested' ORDER BY line_id"
            => |r| (r.get(0), r.get(1))
        );
        assert_eq!(pairs, [(pre, rival), (rival, pre)]);
        assert_eq!(forge.head(BRAIN).await.unwrap().as_ref(), Some(&redo));
    }
}

#[tokio::test]
async fn reverting_an_intermediate_publication_after_upgrade_restores_a_resolved_contested_fact() {
    let (db, c) = crate::migrate::store_below("0274").await;
    batch!(c, "INSERT INTO world.agents (agent_id, model) VALUES ('a', 'test-model');
        SELECT memory.person_page('owner', false);
        INSERT INTO talk.messages (uid, source, agent_id, role, speaker, scope, content, content_sha256, ts) VALUES
            ('a:source', 'agent', 'a', 'user', 'owner', 'agent', 'Private source', 'x', now()),
            ('a:update', 'agent', 'a', 'user', 'owner', 'agent', 'Updated source', 'y', now());");
    let first: i64 = q1!(
        c,
        "INSERT INTO memory.lines (page_slug, at, grade, text)
            VALUES ('person:owner', current_date, 'agent', 'Apricots in April')
            RETURNING line_id"
    );
    let second: i64 = q1!(
        c,
        "INSERT INTO memory.lines (page_slug, at, grade, text)
            VALUES ('person:owner', current_date, 'agent', 'Chestnuts in October')
            RETURNING line_id"
    );
    batch!(
        c,
        "INSERT INTO memory.line_sources (line_id, message_id)
            SELECT l.line_id, m.message_id FROM memory.lines l
            CROSS JOIN talk.messages m WHERE m.uid = 'a:source';"
    );
    ex!(
        c,
        "UPDATE memory.lines SET state = 'contested',
            contested_with = CASE WHEN line_id = $1 THEN $2 ELSE $1 END
            WHERE line_id IN ($1, $2)",
        first,
        second
    );
    db.migrate("lina");
    let s = Store::connect(&db.app_dsn("lina"), 1).await.unwrap();
    let root = tmp_dir("brain-upgrade-contested-resolved");
    let forge = repository(&root);
    let git = |args: &[&str]| git_cfg(&root, &[], args);
    pages::sync(&s, &forge).await.unwrap();
    assert_eq!(forge.head(BRAIN).await.unwrap(), None);

    sc! { &s, "a", |tx| {
        let ended: bool = tx
            .query_one(
                "SELECT memory.end_line($1, 'outdated', ARRAY(SELECT message_id FROM talk.messages WHERE uid = 'a:update'))",
                &[&first],
            )
            .await?
            .get(0);
        assert!(ended);
        Ok(())
    } };
    pages::sync(&s, &forge).await.unwrap();
    let first_pub = forge.head(BRAIN).await.unwrap().unwrap();

    sc! { &s, "a", |tx| {
        let ended: bool = tx
            .query_one(
                "SELECT memory.end_line($1, 'outdated', ARRAY(SELECT message_id FROM talk.messages WHERE uid = 'a:update'))",
                &[&second],
            )
            .await?
            .get(0);
        assert!(ended);
        Ok(())
    } };
    pages::sync(&s, &forge).await.unwrap();
    let second_pub = forge.head(BRAIN).await.unwrap().unwrap();
    assert_ne!(second_pub, first_pub);

    git(&["clone", "brain.git", "work"]);
    git(&["-C", "work", "revert", "--no-edit", "HEAD"]);
    git(&["-C", "work", "push", "origin", "main"]);
    let undo = git(&["-C", "work", "rev-parse", "HEAD"]);
    for _ in 0..2 {
        pages::sync(&s, &forge).await.unwrap();
        assert_eq!(
            cnt!(
                c,
                "memory.lines WHERE line_id = $1 AND state = 'ended'",
                first
            ),
            1
        );
        assert_eq!(
            cnt!(
                c,
                "memory.lines WHERE line_id = $1 AND state = 'current' AND contested_with IS NULL",
                second
            ),
            1
        );
        assert_eq!(forge.head(BRAIN).await.unwrap().as_ref(), Some(&undo));
    }
    let found_first: Vec<String> = srows!(
        &s,
        "a",
        "SELECT ref FROM memory.search(ARRAY['Apricots'], NULL, NULL, 10) WHERE kind = 'line'"
    );
    let found_second: Vec<String> = srows!(
        &s,
        "a",
        "SELECT ref FROM memory.search(ARRAY['Chestnuts'], NULL, NULL, 10) WHERE kind = 'line'"
    );
    assert!(found_first.is_empty());
    assert_eq!(found_second, [format!("line:{second}")]);

    git(&["-C", "work", "revert", "--no-edit", "HEAD"]);
    git(&["-C", "work", "push", "origin", "main"]);
    let redo = git(&["-C", "work", "rev-parse", "HEAD"]);
    for _ in 0..2 {
        pages::sync(&s, &forge).await.unwrap();
        assert_eq!(
            cnt!(
                c,
                "memory.lines WHERE line_id = $1 AND state = 'ended'",
                first
            ),
            1
        );
        assert_eq!(
            cnt!(
                c,
                "memory.lines WHERE line_id = $1 AND state = 'ended' AND end_reason = 'forge_revert'",
                second
            ),
            1
        );
        assert_eq!(forge.head(BRAIN).await.unwrap().as_ref(), Some(&redo));
    }
    let found_second: Vec<String> = srows!(
        &s,
        "a",
        "SELECT ref FROM memory.search(ARRAY['Chestnuts'], NULL, NULL, 10) WHERE kind = 'line'"
    );
    assert!(found_second.is_empty());
}

#[tokio::test]
async fn confirming_a_pre_upgrade_external_fact_publishes_and_reverts_only_that_fact() {
    let (db, c) = crate::migrate::store_below("0274").await;
    batch!(c, "INSERT INTO world.agents (agent_id, model) VALUES ('a', 'test-model');
        SELECT memory.person_page('owner', false);
        INSERT INTO talk.messages (uid, source, agent_id, role, speaker, scope, content, content_sha256, ts) VALUES
            ('a:ext', 'messages', 'a', 'user', 'outside', 'agent', 'External note', 'e', now()),
            ('a:prior', 'agent', 'a', 'user', 'owner', 'agent', 'Owner prior note', 'p', now()),
            ('a:confirm', 'agent', 'a', 'user', 'owner', 'agent', 'Owner confirms external note', 'c', now());");
    let prior_id: i64 = q1!(
        c,
        "INSERT INTO memory.lines (page_slug, at, grade, text)
            VALUES ('person:owner', current_date, 'agent', 'Existing pre-upgrade fact')
            RETURNING line_id"
    );
    let ext_id: i64 = q1!(
        c,
        "INSERT INTO memory.lines (page_slug, at, grade, text)
            VALUES ('person:owner', current_date, 'external', 'Pre-upgrade unconfirmed external fact')
            RETURNING line_id"
    );
    ex!(
        c,
        "INSERT INTO memory.line_sources (line_id, message_id)
            SELECT $1, message_id FROM talk.messages WHERE uid = 'a:prior'",
        prior_id
    );
    ex!(
        c,
        "INSERT INTO memory.line_sources (line_id, message_id)
            SELECT $1, message_id FROM talk.messages WHERE uid = 'a:ext'",
        ext_id
    );
    let confirm_msg: i64 = q1!(
        c,
        "SELECT message_id FROM talk.messages WHERE uid = 'a:confirm'"
    );
    db.migrate("lina");
    let s = Store::connect(&db.app_dsn("lina"), 1).await.unwrap();
    let root = tmp_dir("brain-upgrade-external-confirm");
    let forge = repository(&root);
    let git = |args: &[&str]| git_cfg(&root, &[], args);

    pages::sync(&s, &forge).await.unwrap();
    assert_eq!(forge.head(BRAIN).await.unwrap(), None);

    sc! { &s, "a", |tx| {
        tx.execute("SELECT memory.confirm_line($1, $2)", &[&ext_id, &confirm_msg]).await?;
        Ok(())
    } };
    pages::sync(&s, &forge).await.unwrap();
    let pub_head = forge.head(BRAIN).await.unwrap().unwrap();
    let files = forge.files(BRAIN, &pub_head, ".md").await.unwrap();
    assert_eq!(files.len(), 1);
    let body = String::from_utf8_lossy(&files[0].1);
    assert!(body.contains("Pre-upgrade unconfirmed external fact"));
    assert!(!body.contains("Existing pre-upgrade fact"));

    git(&["clone", "brain.git", "work"]);
    git(&["-C", "work", "revert", "--no-edit", "HEAD"]);
    git(&["-C", "work", "push", "origin", "main"]);
    let undo = git(&["-C", "work", "rev-parse", "HEAD"]);
    for _ in 0..2 {
        pages::sync(&s, &forge).await.unwrap();
        assert_eq!(
            cnt!(
                c,
                "memory.lines WHERE line_id = $1 AND state = 'current'",
                prior_id
            ),
            1
        );
        assert_eq!(
            cnt!(
                c,
                "memory.lines WHERE line_id = $1 AND state = 'ended' AND end_reason = 'forge_revert'",
                ext_id
            ),
            1
        );
        assert_eq!(forge.head(BRAIN).await.unwrap().as_ref(), Some(&undo));
    }

    git(&["-C", "work", "revert", "--no-edit", "HEAD"]);
    git(&["-C", "work", "push", "origin", "main"]);
    let redo = git(&["-C", "work", "rev-parse", "HEAD"]);
    for _ in 0..2 {
        pages::sync(&s, &forge).await.unwrap();
        assert_eq!(
            cnt!(
                c,
                "memory.lines WHERE line_id = $1 AND state = 'current'",
                prior_id
            ),
            1
        );
        assert_eq!(
            cnt!(
                c,
                "memory.lines WHERE line_id = $1 AND state = 'current'",
                ext_id
            ),
            1
        );
        assert_eq!(forge.head(BRAIN).await.unwrap().as_ref(), Some(&redo));
    }
}

#[tokio::test]
async fn losing_confirmation_blocks_restoring_a_contested_snapshot_and_summary() {
    let db = db_init("brain_contested_lost_confirm", &["a"]);
    let c = owner(&db).await;
    let s = store(&db, 1).await;
    batch!(c, "SELECT memory.page_of('person:owner', false);
        INSERT INTO talk.messages (uid, source, agent_id, role, speaker, scope, content, content_sha256, ts) VALUES
            ('a:ext', 'messages', 'a', 'user', 'outside', 'agent', 'External rumor', 'e', now()),
            ('a:rival', 'agent', 'a', 'user', 'owner', 'agent', 'Owner rival', 'r', now()),
            ('a:confirm', 'agent', 'a', 'user', 'owner', 'agent', 'Owner confirms rumor', 'c', now());");
    let ext_id: i64 = q1!(
        c,
        "INSERT INTO memory.lines (page_slug, at, grade, text)
            VALUES ('person:owner', current_date, 'external', 'Confirmed external rumor')
            RETURNING line_id"
    );
    let rival_id: i64 = q1!(
        c,
        "INSERT INTO memory.lines (page_slug, at, grade, text)
            VALUES ('person:owner', current_date, 'agent', 'Rival agent claim')
            RETURNING line_id"
    );
    ex!(
        c,
        "INSERT INTO memory.line_sources (line_id, message_id)
            SELECT $1, message_id FROM talk.messages WHERE uid = 'a:ext'",
        ext_id
    );
    ex!(
        c,
        "INSERT INTO memory.line_sources (line_id, message_id)
            SELECT $1, message_id FROM talk.messages WHERE uid = 'a:rival'",
        rival_id
    );
    ex!(
        c,
        "UPDATE memory.lines SET state = 'contested',
            contested_with = CASE WHEN line_id = $1 THEN $2 ELSE $1 END
            WHERE line_id IN ($1, $2)",
        ext_id,
        rival_id
    );
    let confirm_msg: i64 = q1!(
        c,
        "SELECT message_id FROM talk.messages WHERE uid = 'a:confirm'"
    );
    let root = tmp_dir("brain-contested-lost-confirm");
    let forge = repository(&root);
    let git = |args: &[&str]| git_cfg(&root, &[], args);

    sc! { &s, "a", |tx| {
        tx.execute("SELECT memory.confirm_line($1, $2)", &[&ext_id, &confirm_msg]).await?;
        tx.execute("SELECT memory.set_compiled('person:owner', 'Summary citing confirmed rumor')", &[]).await?;
        Ok(())
    } };
    pages::sync(&s, &forge).await.unwrap();
    let first_pub = forge.head(BRAIN).await.unwrap().unwrap();

    ex!(
        c,
        "DELETE FROM talk.messages WHERE message_id = $1",
        confirm_msg
    );
    pages::sync(&s, &forge).await.unwrap();
    let cleared_pub = forge.head(BRAIN).await.unwrap().unwrap();
    assert_ne!(cleared_pub, first_pub);
    let summary: String = q1!(
        c,
        "SELECT compiled_truth FROM memory.pages WHERE slug = 'person:owner'"
    );
    assert!(summary.is_empty());

    git(&["clone", "brain.git", "work"]);
    git(&["-C", "work", "revert", "--no-edit", "HEAD"]);
    git(&["-C", "work", "push", "origin", "main"]);
    pages::sync(&s, &forge).await.unwrap();
    let summary: String = q1!(
        c,
        "SELECT compiled_truth FROM memory.pages WHERE slug = 'person:owner'"
    );
    assert!(summary.is_empty());
}

#[tokio::test]
async fn clearing_a_pre_upgrade_summary_after_publishing_a_new_fact_is_independently_revertable() {
    let (db, c) = crate::migrate::store_below("0274").await;
    batch!(c, "INSERT INTO world.agents (agent_id, model) VALUES ('a', 'test-model');
        SELECT memory.person_page('owner', false);
        UPDATE memory.pages SET compiled_truth = 'Existing pre-upgrade summary'
            WHERE slug = 'person:owner';
        INSERT INTO talk.messages (uid, source, agent_id, role, speaker, scope, content, content_sha256, ts) VALUES
            ('a:new', 'agent', 'a', 'user', 'owner', 'agent', 'New post-upgrade fact', 'n', now());");
    db.migrate("lina");
    let s = Store::connect(&db.app_dsn("lina"), 1).await.unwrap();
    let root = tmp_dir("brain-upgrade-clear-summary-after-fact");
    let forge = repository(&root);
    let git = |args: &[&str]| git_cfg(&root, &[], args);

    pages::sync(&s, &forge).await.unwrap();
    assert_eq!(forge.head(BRAIN).await.unwrap(), None);

    let new_fact: i64 = sc! { &s, "a", |tx| {
        let id: i64 = tx
            .query_one(
                "SELECT memory.add_line('person:owner', NULL, current_date, 'New fact after upgrade', ARRAY(SELECT message_id FROM talk.messages WHERE uid = 'a:new'))",
                &[],
            )
            .await?
            .get(0);
        Ok(id)
    } };
    pages::sync(&s, &forge).await.unwrap();
    let first_pub = forge.head(BRAIN).await.unwrap().unwrap();
    let files = forge.files(BRAIN, &first_pub, ".md").await.unwrap();
    let body = String::from_utf8_lossy(&files[0].1);
    assert!(body.contains("New fact after upgrade"));
    assert!(!body.contains("Existing pre-upgrade summary"));

    sc! { &s, "a", |tx| {
        tx.execute("SELECT memory.set_compiled('person:owner', '')", &[]).await?;
        Ok(())
    } };
    pages::sync(&s, &forge).await.unwrap();
    let second_pub = forge.head(BRAIN).await.unwrap().unwrap();
    assert_ne!(second_pub, first_pub);
    let summary: String = q1!(
        c,
        "SELECT compiled_truth FROM memory.pages WHERE slug = 'person:owner'"
    );
    assert!(summary.is_empty());

    git(&["clone", "brain.git", "work"]);
    git(&["-C", "work", "revert", "--no-edit", "HEAD"]);
    git(&["-C", "work", "push", "origin", "main"]);
    let undo = git(&["-C", "work", "rev-parse", "HEAD"]);
    for _ in 0..2 {
        pages::sync(&s, &forge).await.unwrap();
        let summary: String = q1!(
            c,
            "SELECT compiled_truth FROM memory.pages WHERE slug = 'person:owner'"
        );
        assert_eq!(summary, "Existing pre-upgrade summary");
        assert_eq!(
            cnt!(
                c,
                "memory.lines WHERE line_id = $1 AND state = 'current'",
                new_fact
            ),
            1
        );
        assert_eq!(forge.head(BRAIN).await.unwrap().as_ref(), Some(&undo));
    }

    git(&["-C", "work", "revert", "--no-edit", "HEAD"]);
    git(&["-C", "work", "push", "origin", "main"]);
    let redo = git(&["-C", "work", "rev-parse", "HEAD"]);
    for _ in 0..2 {
        pages::sync(&s, &forge).await.unwrap();
        let summary: String = q1!(
            c,
            "SELECT compiled_truth FROM memory.pages WHERE slug = 'person:owner'"
        );
        assert!(summary.is_empty());
        assert_eq!(
            cnt!(
                c,
                "memory.lines WHERE line_id = $1 AND state = 'current'",
                new_fact
            ),
            1
        );
        assert_eq!(forge.head(BRAIN).await.unwrap().as_ref(), Some(&redo));
    }
}

#[tokio::test]
async fn reverting_to_a_predecessor_after_its_successor_is_deleted_restores_the_predecessor_and_summary()
 {
    let db = db_init("brain_deleted_successor", &["a"]);
    let c = owner(&db).await;
    let s = store(&db, 1).await;
    batch!(c, "INSERT INTO talk.messages (uid, source, agent_id, role, speaker, scope, content, content_sha256, ts) VALUES
        ('a:source', 'agent', 'a', 'user', 'owner', 'agent', 'Original fact source', 's1', now()),
        ('a:update', 'agent', 'a', 'user', 'owner', 'agent', 'Replacement source', 's2', now());");
    let root = tmp_dir("brain-deleted-successor");
    let forge = repository(&root);
    let git = |args: &[&str]| git_cfg(&root, &[], args);

    let first = refine(&s, "Plums in August", "August fruit summary").await;
    pages::sync(&s, &forge).await.unwrap();
    let first_pub = forge.head(BRAIN).await.unwrap().unwrap();

    let second = replace(&s, first, "Peaches in September").await;
    sc! { &s, "a", |tx| {
        tx.execute("SELECT memory.set_compiled('person:owner', 'September fruit summary')", &[])
            .await?;
        Ok(())
    } };
    pages::sync(&s, &forge).await.unwrap();
    let second_pub = forge.head(BRAIN).await.unwrap().unwrap();
    assert_ne!(second_pub, first_pub);

    ex!(c, "DELETE FROM talk.messages WHERE uid = 'a:update'");
    assert_eq!(cnt!(c, "memory.lines WHERE line_id = $1", second), 0);
    assert_eq!(
        cnt!(
            c,
            "memory.lines WHERE line_id = $1 AND state = 'replaced' AND replaced_by IS NULL",
            first
        ),
        1
    );
    pages::sync(&s, &forge).await.unwrap();
    let third_pub = forge.head(BRAIN).await.unwrap().unwrap();
    assert_ne!(third_pub, second_pub);

    git(&["clone", "brain.git", "work"]);
    git(&["-C", "work", "checkout", &first_pub, "--", "."]);
    git(&["-C", "work", "commit", "-m", "Restore original snapshot"]);
    git(&["-C", "work", "push", "origin", "main"]);
    let restored_head = git(&["-C", "work", "rev-parse", "HEAD"]);
    for _ in 0..2 {
        pages::sync(&s, &forge).await.unwrap();
        assert_eq!(
            cnt!(
                c,
                "memory.lines WHERE line_id = $1 AND state = 'current' AND replaced_by IS NULL",
                first
            ),
            1
        );
        assert_eq!(cnt!(c, "memory.lines WHERE line_id = $1", second), 0);
        let summary: String = q1!(
            c,
            "SELECT compiled_truth FROM memory.pages WHERE slug = 'person:owner'"
        );
        assert_eq!(summary, "August fruit summary");
        assert_eq!(
            forge.head(BRAIN).await.unwrap().as_ref(),
            Some(&restored_head)
        );
    }
    let found: Vec<String> = srows!(
        &s,
        "a",
        "SELECT ref FROM memory.search(ARRAY['Plums'], NULL, NULL, 10) WHERE kind = 'line'"
    );
    assert_eq!(found, [format!("line:{first}")]);
}

#[tokio::test]
async fn reverting_superseding_of_three_way_contested_group_restores_all_three_lines() {
    let db = db_init("brain_contested_three_way", &["a"]);
    let c = owner(&db).await;
    let s = store(&db, 1).await;
    let root = tmp_dir("brain-contested-three-way");
    let forge = repository(&root);
    let git = |args: &[&str]| git_cfg(&root, &[], args);
    batch!(c, "INSERT INTO talk.messages (uid, source, agent_id, role, speaker, scope, content, content_sha256, ts) VALUES
        ('a:m1', 'agent', 'a', 'user', 'owner', 'agent', 'First figure', 's1', now()),
        ('a:m2', 'agent', 'a', 'user', 'owner', 'agent', 'Second figure', 's2', now()),
        ('a:m3', 'agent', 'a', 'user', 'owner', 'agent', 'Third figure', 's3', now()),
        ('a:m4', 'agent', 'a', 'user', 'owner', 'agent', 'Final figure', 's4', now())");

    let (l1, l2, l3): (i64, i64, i64) = sc! { &s, "a", |tx| {
        let page: String = tx.query_one("SELECT memory.page_of('person:owner', false)", &[]).await?.get(0);
        let l1: i64 = tx.query_one(
            "SELECT line_id FROM memory.remember_line($1, '2026-04-15'::date, 'Harborline Q1 revenue was 42M USD.',
                (SELECT message_id FROM talk.messages WHERE uid = 'a:m1'), NULL, NULL, 'q1_revenue')",
            &[&page],
        ).await?.get(0);
        let l2: i64 = tx.query_one(
            "SELECT line_id FROM memory.remember_line($1, '2026-04-15'::date, 'Harborline Q1 revenue was 38M USD.',
                (SELECT message_id FROM talk.messages WHERE uid = 'a:m2'), NULL, NULL, 'q1_revenue')",
            &[&page],
        ).await?.get(0);
        let l3: i64 = tx.query_one(
            "SELECT line_id FROM memory.remember_line($1, '2026-04-15'::date, 'Harborline Q1 revenue was 40M USD.',
                (SELECT message_id FROM talk.messages WHERE uid = 'a:m3'), NULL, NULL, 'q1_revenue')",
            &[&page],
        ).await?.get(0);
        Ok((l1, l2, l3))
    } };
    pages::sync(&s, &forge).await.unwrap();
    let contested_head = forge.head(BRAIN).await.unwrap().unwrap();
    let contested_files = forge.files(BRAIN, &contested_head, ".md").await.unwrap();
    assert_eq!(contested_files.len(), 1);
    let contested_body = std::str::from_utf8(&contested_files[0].1).unwrap();
    assert!(
        contested_body.contains(&format!(
            "<!-- contested: line:{l1}<>line:{l2}, line:{l3}<>line:{l1} -->"
        )),
        "expected all three contested lines in snapshot, got:\n{contested_body}"
    );

    let l4: i64 = sc! { &s, "a", |tx| {
        let l4: i64 = tx.query_one(
            "SELECT line_id FROM memory.remember_line('person:owner', '2026-04-20'::date, 'Harborline Q1 revenue was 45M USD.',
                (SELECT message_id FROM talk.messages WHERE uid = 'a:m4'), NULL, NULL, 'q1_revenue')",
            &[],
        ).await?.get(0);
        Ok(l4)
    } };
    pages::sync(&s, &forge).await.unwrap();
    assert_eq!(
        cnt!(
            c,
            "memory.lines WHERE line_id IN ($1, $2, $3) AND state = 'ended' AND end_reason = 'superseded'",
            l1,
            l2,
            l3
        ),
        3
    );

    git(&["clone", "brain.git", "work"]);
    git(&["-C", "work", "revert", "--no-edit", "HEAD"]);
    git(&["-C", "work", "push", "origin", "main"]);
    let undo = git(&["-C", "work", "rev-parse", "HEAD"]);
    for _ in 0..2 {
        pages::sync(&s, &forge).await.unwrap();
        let pairs: Vec<(i64, i64)> = rows!(
            c,
            "SELECT line_id, contested_with FROM memory.lines WHERE page_slug = 'person:owner'
                AND state = 'contested' ORDER BY line_id"
            => |r| (r.get(0), r.get(1))
        );
        assert_eq!(
            pairs,
            [(l1, l2), (l2, l1), (l3, l1)],
            "reverting must restore all three contested group members and their partner links"
        );
        assert_eq!(
            cnt!(
                c,
                "memory.lines WHERE line_id = $1 AND state = 'ended' AND end_reason = 'forge_revert' AND contested_with IS NULL",
                l4
            ),
            1
        );
        assert_eq!(forge.head(BRAIN).await.unwrap().as_ref(), Some(&undo));
    }
}

#[tokio::test]
async fn reverting_later_dated_repeat_restores_contested_pair_with_original_dates() {
    let db = db_init("brain_contested_repeat_dates", &["a"]);
    let c = owner(&db).await;
    let s = store(&db, 1).await;
    let root = tmp_dir("brain-contested-repeat-dates");
    let forge = repository(&root);
    let git = |args: &[&str]| git_cfg(&root, &[], args);
    batch!(c, "INSERT INTO talk.messages (uid, source, agent_id, role, speaker, scope, content, content_sha256, ts) VALUES
        ('a:m1', 'agent', 'a', 'user', 'owner', 'agent', 'First figure', 's1', now()),
        ('a:m2', 'agent', 'a', 'user', 'owner', 'agent', 'Second figure', 's2', now()),
        ('a:m3', 'agent', 'a', 'user', 'owner', 'agent', 'Repeated figure later', 's3', now())");

    let (line_a, line_b): (i64, i64) = sc! { &s, "a", |tx| {
        let page: String = tx.query_one("SELECT memory.page_of('person:owner', false)", &[]).await?.get(0);
        let a: i64 = tx.query_one(
            "SELECT line_id FROM memory.remember_line($1, '2026-04-15'::date, 'Harborline Q1 revenue was 42M USD.',
                (SELECT message_id FROM talk.messages WHERE uid = 'a:m1'), NULL, NULL, 'q1_revenue')",
            &[&page],
        ).await?.get(0);
        let b: i64 = tx.query_one(
            "SELECT line_id FROM memory.remember_line($1, '2026-04-15'::date, 'Harborline Q1 revenue was 38M USD.',
                (SELECT message_id FROM talk.messages WHERE uid = 'a:m2'), NULL, NULL, 'q1_revenue')",
            &[&page],
        ).await?.get(0);
        Ok((a, b))
    } };
    pages::sync(&s, &forge).await.unwrap();

    // Later-dated write repeating A supersedes both A and B without mutating A's original date.
    let line_a2: i64 = sc! { &s, "a", |tx| {
        let a2: i64 = tx.query_one(
            "SELECT line_id FROM memory.remember_line('person:owner', '2026-04-20'::date, 'Harborline Q1 revenue was 42M USD.',
                (SELECT message_id FROM talk.messages WHERE uid = 'a:m3'), NULL, NULL, 'q1_revenue')",
            &[],
        ).await?.get(0);
        Ok(a2)
    } };
    assert_ne!(line_a2, line_a);
    pages::sync(&s, &forge).await.unwrap();

    git(&["clone", "brain.git", "work"]);
    git(&["-C", "work", "revert", "--no-edit", "HEAD"]);
    git(&["-C", "work", "push", "origin", "main"]);
    let undo = git(&["-C", "work", "rev-parse", "HEAD"]);
    for _ in 0..2 {
        pages::sync(&s, &forge).await.unwrap();
        let restored: Vec<(i64, String, Option<i64>)> = rows!(
            c,
            "SELECT line_id, at::text, contested_with FROM memory.lines WHERE page_slug = 'person:owner'
                AND state = 'contested' ORDER BY line_id"
            => |r| (r.get(0), r.get(1), r.get(2))
        );
        assert_eq!(
            restored,
            [
                (line_a, "2026-04-15".into(), Some(line_b)),
                (line_b, "2026-04-15".into(), Some(line_a)),
            ],
            "reverting must restore both contested lines with their original same-date at intact"
        );
        assert_eq!(
            cnt!(
                c,
                "memory.lines WHERE line_id = $1 AND state = 'ended' AND end_reason = 'forge_revert' AND contested_with IS NULL",
                line_a2
            ),
            1
        );
        assert_eq!(forge.head(BRAIN).await.unwrap().as_ref(), Some(&undo));
    }

    // Trust verdict for the restored pair remains a tie (neither side preferred by recency).
    let verdict = sc! { &s, "a", |tx| {
        Ok(lina_core::memory::trust::verdicts(tx, &[(line_a, line_b)]).await?.remove(&line_a))
    } }
    .expect("verdict for restored pair");
    assert_eq!(verdict.trusted, None);
    assert!(verdict.reason.contains("tied"), "got: {}", verdict.reason);
}
