//! Core-enforced forgetting: scope separation, person-vs-agent authority, anti-recreation,
//! kept sources/spans (#1899), briefing freshness, and disposable Brain repository history purge (lina#95).

use lina_core::Tools;
use lina_core::application::affection;
use lina_core::channels::intake::{self, ChannelMessage};
use lina_core::forge::{Author, BRAIN, Change, Forge, Git};
use lina_core::memory::bonds;
use lina_core::memory::bonds::{BondEventInput, EventKind, OWNER_PERSON_ID};
use lina_core::memory::briefing::{self, RuleReceipt};
use lina_core::memory::forget::{self, ForgetError, Scope, TargetRef};
use lina_core::memory::pages;
use lina_core::memory::reads::{self, Target};
use lina_core::model::WIDTH;
use lina_core::store::{AgentId, Store, StoreError};
use lina_core::talk::{TestServices, Turn, presend};
use serde_json::{Value, json};
use tokio_postgres::Client;
use tokio_postgres::error::SqlState;
use uuid::Uuid;

use crate::impact::waiting;
use crate::magpie::Magpie;
use crate::server::Core;
use crate::{db_init, git_cfg, open_conv, owner, store, tmp_dir};

pub(super) fn repository(root: &std::path::Path) -> Git {
    git_cfg(
        root,
        &[],
        &["init", "--bare", "--initial-branch=main", "brain.git"],
    );
    Git::new(&format!("file://{}/{{repo}}.git", root.display()), root)
}

pub(super) async fn insert_turn_msg(
    c: &Client,
    conv: Uuid,
    agent: &str,
    state: &str,
    uid: &str,
    speaker_ref: Option<&str>,
    content: &str,
) -> (Uuid, i64, i64) {
    let turn_id = Uuid::new_v4();
    let seq: i64 = q1!(
        c,
        "INSERT INTO talk.turns (turn_id, conversation_id, agent_id, state, model, reasoning_effort) VALUES ($1, $2, $3, $4, 'test-model', 'medium') RETURNING seq",
        turn_id,
        conv,
        agent,
        state
    );
    let msg_id: i64 = q1!(
        c,
        "INSERT INTO talk.messages (uid, source, agent_id, turn_id, role, speaker, speaker_ref, scope, content, content_sha256, ts)
         VALUES ($1, 'agent', $2, $3, 'user', 'owner', $4, 'agent', $5, md5($5), now())
         RETURNING message_id",
        uid,
        agent,
        turn_id,
        speaker_ref,
        content
    );
    (turn_id, msg_id, seq)
}

#[tokio::test]
async fn forget_line_and_message_scope_authority_and_anti_recreation() {
    let db = db_init("forget_core_scope", &["a", "b"]);
    let c = owner(&db).await;
    let s = store(&db, 2).await;

    let conv_a = open_conv(&c, "a", "app").await;
    let conv_b = open_conv(&c, "b", "app").await;

    let page_id: i64 = q1!(
        c,
        "INSERT INTO memory.pages (slug, agent_id, type, title, compiled_truth, person)
         VALUES ('person:owner', '*', 'person', 'owner', 'Alice keeps honeybees on the roof.', 'owner')
         RETURNING page_id"
    );
    ex!(
        c,
        "INSERT INTO memory.refinement_heads (page_id, generation) VALUES ($1, 1)
         ON CONFLICT (page_id) DO UPDATE SET generation = 1",
        page_id
    );

    let (src_turn_id, src_msg_id, src_seq) = insert_turn_msg(
        &c,
        conv_a,
        "a",
        "complete",
        "a:m1",
        Some("person:alice"),
        "I keep honeybees on the roof and I like green tea.",
    )
    .await;

    let bees_line: i64 = q1!(
        c,
        "INSERT INTO memory.lines (agent_id, page_slug, at, grade, text)
         VALUES ('*', 'person:owner', current_date, 'agent', 'Alice keeps honeybees on the roof.')
         RETURNING line_id"
    );
    let tea_line: i64 = q1!(
        c,
        "INSERT INTO memory.lines (agent_id, page_slug, at, grade, text)
         VALUES ('*', 'person:owner', current_date, 'agent', 'Alice likes green tea.')
         RETURNING line_id"
    );
    ex!(
        c,
        "INSERT INTO memory.line_sources (line_id, message_id, agent_id) VALUES ($1, $2, 'a'), ($3, $2, 'a')",
        bees_line,
        src_msg_id,
        tea_line
    );
    ex!(
        c,
        "INSERT INTO memory.summaries (agent_id, conversation_id, depth, from_turn, to_turn, text)
         VALUES ('a', $1, 0, $2, $2, 'Alice mentioned honeybees and tea.')",
        conv_a,
        src_seq
    );

    // 1. Different person sharing the same agent cannot forget Alice's shared line even when readable.
    let (bob_turn, _, _) = insert_turn_msg(
        &c,
        conv_a,
        "a",
        "running",
        "a:m2",
        Some("person:bob"),
        &format!("Forget line:{bees_line}"),
    )
    .await;
    let err = forget::run(
        &s,
        None,
        &AgentId::new("a"),
        bob_turn,
        &[TargetRef::Line(bees_line)],
        Scope::Item,
    )
    .await
    .unwrap_err();
    ok!(
        matches!(err, ForgetError::Refused { .. }),
        "bob must be refused: {err:?}"
    );
    ex!(
        c,
        "UPDATE talk.turns SET state = 'complete' WHERE turn_id = $1",
        bob_turn
    );

    // 2. Read request and negated request are refused; stale turn is refused.
    let (read_turn, _, _) = insert_turn_msg(
        &c,
        conv_a,
        "a",
        "running",
        "a:m3",
        Some("person:alice"),
        &format!("Show me line:{bees_line}"),
    )
    .await;
    ok!(matches!(
        forget::run(
            &s,
            None,
            &AgentId::new("a"),
            read_turn,
            &[TargetRef::Line(bees_line)],
            Scope::Item,
        )
        .await,
        Err(ForgetError::Refused { .. })
    ));
    ex!(
        c,
        "UPDATE talk.turns SET state = 'complete' WHERE turn_id = $1",
        read_turn
    );

    // 3. Same person across another agent (b) can forget her shared line; private source message and other line remain intact.
    let (alice_b_turn, _, _) = insert_turn_msg(
        &c,
        conv_b,
        "b",
        "running",
        "b:m1",
        Some("person:alice"),
        &format!("Please forget line:{bees_line}."),
    )
    .await;
    // Scope expansion beyond explicit selection is refused.
    ok!(matches!(
        forget::run(
            &s,
            None,
            &AgentId::new("b"),
            alice_b_turn,
            &[TargetRef::Line(bees_line), TargetRef::Line(tea_line)],
            Scope::Item,
        )
        .await,
        Err(ForgetError::Refused { .. })
    ));

    let out = forget::run(
        &s,
        None,
        &AgentId::new("b"),
        alice_b_turn,
        &[TargetRef::Line(bees_line)],
        Scope::Item,
    )
    .await
    .unwrap();
    eq!(out.forgotten, vec![format!("line:{bees_line}")]);
    eq!(out.reason, "forgotten");

    // Repeat is idempotent.
    let repeat = forget::run(
        &s,
        None,
        &AgentId::new("b"),
        alice_b_turn,
        &[TargetRef::Line(bees_line)],
        Scope::Item,
    )
    .await
    .unwrap();
    ok!(repeat.forgotten.is_empty());
    eq!(repeat.already_forgotten, vec![format!("line:{bees_line}")]);

    eq!(cnt!(c, "memory.lines WHERE line_id = $1", bees_line), 0);
    eq!(
        cnt!(
            c,
            "memory.forgotten WHERE kind = 'line' AND target_key = $1 AND reason = 'forgotten'",
            format!("line:{bees_line}")
        ),
        1
    );
    let tea_state: String = q1!(
        c,
        "SELECT state FROM memory.lines WHERE line_id = $1",
        tea_line
    );
    eq!(tea_state, "current");
    let src_still_live: bool = q1!(
        c,
        "SELECT forgotten_at IS NULL AND content <> '' FROM talk.messages WHERE message_id = $1",
        src_msg_id
    );
    ok!(
        src_still_live,
        "forgetting a shared line must leave private source message intact"
    );

    // 4. Explicit msg: deletion removes source message, drops covering summaries, clears compiled text,
    //    bumps refinement_heads.generation (#762), records opaque ledger without copying deleted text,
    //    and preserves the requesting order message.
    let (alice_msg_turn, order_msg_id, _) = insert_turn_msg(
        &c,
        conv_a,
        "a",
        "running",
        "a:m4",
        Some("person:alice"),
        "Delete msg:a:m1 from memory.",
    )
    .await;
    // Cannot delete the requesting message itself.
    ok!(matches!(
        forget::run(
            &s,
            None,
            &AgentId::new("a"),
            alice_msg_turn,
            &[TargetRef::Message("a:m4".into())],
            Scope::Item,
        )
        .await,
        Err(ForgetError::Refused { .. })
    ));

    let msg_out = forget::run(
        &s,
        None,
        &AgentId::new("a"),
        alice_msg_turn,
        &[TargetRef::Message("a:m1".into())],
        Scope::Item,
    )
    .await
    .unwrap();
    eq!(msg_out.forgotten, vec!["msg:a:m1".to_owned()]);
    ex!(
        c,
        "UPDATE talk.turns SET state = 'complete' WHERE turn_id = $1",
        alice_msg_turn
    );

    let msg_forgotten: bool = q1!(
        c,
        "SELECT forgotten_at IS NOT NULL AND content = '' FROM talk.messages WHERE message_id = $1",
        src_msg_id
    );
    ok!(msg_forgotten);
    let order_preserved: bool = q1!(
        c,
        "SELECT forgotten_at IS NULL AND content <> '' FROM talk.messages WHERE message_id = $1",
        order_msg_id
    );
    ok!(order_preserved);
    eq!(
        cnt!(c, "memory.summaries WHERE conversation_id = $1", conv_a),
        0
    );
    let conv_stale: bool = q1!(
        c,
        "SELECT stale FROM talk.conversations WHERE conversation_id = $1",
        conv_a
    );
    ok!(conv_stale);
    let generation: i64 = q1!(
        c,
        "SELECT generation FROM memory.refinement_heads WHERE page_id = $1",
        page_id
    );
    ok!(
        generation > 1,
        "refinement_heads.generation must bump on forget"
    );

    // Ledger holds reason 'forgotten' and never copies deleted text.
    let ledger_leaks: i64 = q1!(
        c,
        "SELECT count(*) FROM memory.forgotten WHERE target_key ILIKE '%honeybees%' OR reason <> 'forgotten'"
    );
    eq!(ledger_leaks, 0);

    // 5. Anti-recreation: re-inserting forgotten message uid or linking forgotten message fails,
    //    while a separate later statement from Alice is allowed.
    let reinsert_msg = c
        .execute(
            "INSERT INTO talk.messages (uid, source, agent_id, role, speaker, scope, content, content_sha256, ts)
             VALUES ('a:m1', 'agent', 'a', 'user', 'owner', 'agent', 'replayed', 'r', now())",
            &[],
        )
        .await;
    ok!(
        reinsert_msg.is_err(),
        "re-inserting a forgotten message uid must fail"
    );

    let (_, later_msg_id, _) = insert_turn_msg(
        &c,
        conv_a,
        "a",
        "complete",
        "a:m5",
        Some("person:alice"),
        "I keep honeybees again this summer.",
    )
    .await;
    let later_line: i64 = q1!(
        c,
        "INSERT INTO memory.lines (agent_id, page_slug, at, grade, text)
         VALUES ('*', 'person:owner', current_date, 'agent', 'Alice keeps honeybees again this summer.')
         RETURNING line_id"
    );
    ex!(
        c,
        "INSERT INTO memory.line_sources (line_id, message_id, agent_id) VALUES ($1, $2, 'a')",
        later_line,
        later_msg_id
    );

    // 6. Kept source and span deletion (#1899).
    let (kept_turn, kept_msg_id, _) = insert_turn_msg(
        &c,
        conv_a,
        "a",
        "complete",
        "a:m5b",
        Some("person:alice"),
        "Attached tax file.",
    )
    .await;
    let sha64 = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
    let kept_source: i64 = q1!(
        c,
        "INSERT INTO memory.sources (agent_id, turn_id, message_id, kind, origin, sha256, bytes, body)
         VALUES ('a', $1, $2, 'file', 'vault/tax-2025.pdf', $3, 19, 'Tax return line 12.') RETURNING source_id",
        kept_turn,
        kept_msg_id,
        sha64
    );
    let kept_span: i64 = q1!(
        c,
        "INSERT INTO memory.spans (source_id, agent_id, start_char, end_char, sha256)
         VALUES ($1, 'a', 0, 19, $2) RETURNING span_id",
        kept_source,
        sha64
    );
    let (src_turn, _, _) = insert_turn_msg(
        &c,
        conv_a,
        "a",
        "running",
        "a:m6",
        Some("person:alice"),
        &format!("Forget source:{kept_source}."),
    )
    .await;
    let _ = src_turn_id;
    let src_out = forget::run(
        &s,
        None,
        &AgentId::new("a"),
        src_turn,
        &[TargetRef::Source(kept_source)],
        Scope::Item,
    )
    .await
    .unwrap();
    eq!(src_out.forgotten, vec![format!("source:{kept_source}")]);
    eq!(
        cnt!(c, "memory.sources WHERE source_id = $1", kept_source),
        0
    );
    eq!(cnt!(c, "memory.spans WHERE span_id = $1", kept_span), 0);
}

#[tokio::test]
async fn forget_preserves_owner_revisions_at_the_generated_path() {
    let db = db_init("forget_owner_versions", &["a"]);
    let c = owner(&db).await;
    let s = store(&db, 2).await;
    let root = tmp_dir("forget-owner-versions");
    let forge = repository(&root);
    let page: i64 = q1!(
        c,
        "INSERT INTO memory.pages (slug, agent_id, type, title, compiled_truth, person) VALUES ('seasons', '*', 'person', 'Seasons', '', 'seasons') RETURNING page_id"
    );
    let path = format!("Refinements/{page}.md");
    ex!(
        c,
        "SELECT memory.set_compiled('seasons', 'Generated summer')"
    );
    pages::sync(&s, &forge).await.unwrap();
    let generated = forge.read(BRAIN, None, &path).await.unwrap();
    let owner = Author {
        name: "Owner".into(),
        email: "owner@example.invalid".into(),
    };
    let note = b"Owner notes.\n---\n## Timeline\n- Kiwis in August\n";
    for text in [b"First owner draft".as_slice(), note] {
        forge
            .commit(
                BRAIN,
                Change::Write(&[(path.clone(), text.to_vec())]),
                &owner,
                "Owner edit",
            )
            .await
            .unwrap();
    }
    pages::sync(&s, &forge).await.unwrap();
    let conv = open_conv(&c, "a", "app").await;
    for (uid, scope, order) in [
        ("a:item", Scope::Item, "Delete page:seasons."),
        (
            "a:history",
            Scope::PageAndHistory,
            "Delete page:seasons and all its history.",
        ),
    ] {
        let (turn, _, _) =
            insert_turn_msg(&c, conv, "a", "running", uid, Some("person:owner"), order).await;
        forget::run(
            &s,
            Some(&forge),
            &AgentId::new("a"),
            turn,
            &[TargetRef::Page("seasons".into())],
            scope,
        )
        .await
        .unwrap();
        ex!(
            c,
            "UPDATE talk.turns SET state = 'complete' WHERE turn_id = $1",
            turn
        );
        pages::sync(&s, &forge).await.unwrap();
        assert_eq!(forge.read(BRAIN, None, &path).await.unwrap(), note);
        assert_eq!(
            cnt!(
                c,
                "memory.lines WHERE grade = 'owner' AND text = 'Kiwis in August' AND state = 'current'"
            ),
            1
        );
    }
    let history = git_cfg(
        &root,
        &[],
        &["--git-dir=brain.git", "log", "--all", "-p", "--", &path],
    );
    assert!(
        history.contains("First owner draft") && history.contains("Kiwis in August"),
        "{history}"
    );
    assert!(!history.contains("Generated summer"));
    forge
        .commit(
            BRAIN,
            Change::Write(&[(path.clone(), generated)]),
            &owner,
            "Restore generated version",
        )
        .await
        .unwrap();
    pages::sync(&s, &forge).await.unwrap();
    assert_eq!(cnt!(c, "memory.pages WHERE path = $1", path), 0);
}

#[tokio::test]
async fn forget_blocks_baseline_and_published_summary_restoration() {
    let (db, c) = crate::migrate::store_below("0274").await;
    batch!(c, "INSERT INTO world.agents (agent_id, model) VALUES ('a', 'test-model');
        SELECT memory.person_page('owner', false);
        SELECT memory.set_compiled('person:owner', 'Original secret');
        INSERT INTO talk.messages (uid, source, agent_id, role, speaker, speaker_ref, scope, content, content_sha256, ts) VALUES ('a:source', 'agent', 'a', 'user', 'owner', 'person:owner', 'agent', 'Private source', 'x', now());
        INSERT INTO memory.lines (page_slug, at, grade, text) VALUES ('person:owner', current_date, 'agent', 'Secret'), ('person:owner', current_date, 'agent', 'Keep');
        INSERT INTO memory.line_sources (line_id, message_id) SELECT line_id, message_id FROM memory.lines CROSS JOIN talk.messages WHERE uid = 'a:source';");
    db.migrate("lina");
    let s = lina_core::store::Store::connect(&db.app_dsn("lina"), 2)
        .await
        .unwrap();
    let forge = repository(&tmp_dir("forget-summary-restore"));
    ex!(
        c,
        "SELECT memory.set_compiled('person:owner', 'Published secret')"
    );
    pages::sync(&s, &forge).await.unwrap();
    let page: i64 = q1!(
        c,
        "SELECT page_id FROM memory.pages WHERE slug = 'person:owner'"
    );
    let path = format!("Refinements/{page}.md");
    let published = forge.read(BRAIN, None, &path).await.unwrap();
    assert!(published.starts_with(b"Published secret"));
    let line: i64 = q1!(c, "SELECT line_id FROM memory.lines WHERE text = 'Secret'");
    let conv = open_conv(&c, "a", "app").await;
    let (turn, _, _) = insert_turn_msg(
        &c,
        conv,
        "a",
        "running",
        "a:forget",
        Some("person:owner"),
        &format!("Forget line:{line}"),
    )
    .await;
    forget::run(
        &s,
        Some(&forge),
        &AgentId::new("a"),
        turn,
        &[TargetRef::Line(line)],
        Scope::Item,
    )
    .await
    .unwrap();
    pages::sync(&s, &forge).await.unwrap();
    let cleared = forge.read(BRAIN, None, &path).await.unwrap();
    assert!(!String::from_utf8_lossy(&cleared).contains("secret"));
    let mut summaries = Vec::<String>::new();
    for change in [
        Change::Remove(&[(path.clone(), cleared)]),
        Change::Write(&[(path, published)]),
    ] {
        forge
            .commit(BRAIN, change, &Author::core(), "Revert refinement")
            .await
            .unwrap();
        for _ in 0..2 {
            pages::sync(&s, &forge).await.unwrap();
            summaries.push(q1!(
                c,
                "SELECT compiled_truth FROM memory.pages WHERE slug = 'person:owner'"
            ));
        }
    }
    assert_eq!(summaries, ["", "", "", ""]);
    assert_eq!(
        cnt!(c, "memory.lines WHERE text = 'Keep' AND state = 'current'"),
        1
    );
    assert_eq!(cnt!(c, "memory.lines WHERE text = 'Secret'"), 0);
}

#[tokio::test]
async fn forget_brain_page_and_history_in_disposable_repository() {
    let db = db_init("forget_brain_repo", &["a"]);
    let c = owner(&db).await;
    let s = store(&db, 2).await;
    let root = tmp_dir("forget-brain");
    let forge = repository(&root);

    let secret_v1 = b"---\ntype: person\ntitle: Secret Note\nperson: owner\n---\n\nFirst draft of secret.\n\n---\n\n## Timeline\n- 2026-11-01 | Secret fact one\n- 2026-11-02 | Keepable fact two\n".to_vec();
    let keep_v1 =
        b"---\ntype: person\ntitle: Keep Me\n---\n\nUnrelated page version one.\n".to_vec();
    forge
        .commit(
            BRAIN,
            Change::Write(&[
                ("people/secret-note.md".into(), secret_v1),
                ("people/keep-me.md".into(), keep_v1.clone()),
            ]),
            &Author::core(),
            "Initial pages",
        )
        .await
        .unwrap();

    let secret_v2 = b"---\ntype: person\ntitle: Secret Note\nperson: owner\n---\n\nSecond draft of secret.\n\n---\n\n## Timeline\n- 2026-11-01 | Secret fact one\n- 2026-11-02 | Keepable fact two\n".to_vec();
    let keep_v2 =
        b"---\ntype: person\ntitle: Keep Me\n---\n\nUnrelated page version two.\n".to_vec();
    forge
        .commit(
            BRAIN,
            Change::Write(&[
                ("people/secret-note.md".into(), secret_v2),
                ("people/keep-me.md".into(), keep_v2.clone()),
            ]),
            &Author::core(),
            "Update both pages",
        )
        .await
        .unwrap();

    pages::sync(&s, &forge).await.unwrap();
    let page_id: i64 = q1!(
        c,
        "SELECT page_id FROM memory.pages WHERE slug = 'secret-note'"
    );
    let latest = b"Refinement summary of secret.\n".to_vec();
    let prior = b"Old summary.\n\n---\n## Timeline\n- Old private fact.\n".to_vec();
    ex!(c, "INSERT INTO memory.refinement_versions (page_id, revision, digest, lines, summary_chars)
        VALUES ($1, 1, encode(sha256($2), 'hex'), '{}', 0), ($1, 2, encode(sha256($3), 'hex'), '{}', 0)", page_id, prior, latest);
    forge
        .commit(
            BRAIN,
            Change::Write(&[(format!("Refinements/{page_id}.md"), latest)]),
            &Author::core(),
            "Add refinement view",
        )
        .await
        .unwrap();

    let conv = open_conv(&c, "a", "app").await;

    // 1. Narrower request (one in-file line) removes only that bullet, preserving the rest of the page and unrelated pages.
    let line_one: i64 = q1!(
        c,
        "SELECT line_id FROM memory.lines WHERE page_slug = 'secret-note' AND text = 'Secret fact one'"
    );
    let (line_turn, _, _) = insert_turn_msg(
        &c,
        conv,
        "a",
        "running",
        "a:l1",
        Some("person:owner"),
        &format!("Forget line:{line_one}"),
    )
    .await;
    forget::run(
        &s,
        Some(&forge),
        &AgentId::new("a"),
        line_turn,
        &[TargetRef::Line(line_one)],
        Scope::Item,
    )
    .await
    .unwrap();
    let after_line = String::from_utf8(
        forge
            .read(BRAIN, None, "people/secret-note.md")
            .await
            .unwrap(),
    )
    .unwrap();
    ok!(!after_line.contains("Secret fact one"));
    ok!(after_line.contains("Keepable fact two"));
    ex!(
        c,
        "UPDATE talk.turns SET state = 'complete' WHERE turn_id = $1",
        line_turn
    );

    // 2. Requesting page_and_history without asking for history is refused.
    let (no_hist_turn, _, _) = insert_turn_msg(
        &c,
        conv,
        "a",
        "running",
        "a:p1",
        Some("person:owner"),
        "Delete page:secret-note.",
    )
    .await;
    ok!(matches!(
        forget::run(
            &s,
            Some(&forge),
            &AgentId::new("a"),
            no_hist_turn,
            &[TargetRef::Page("secret-note".into())],
            Scope::PageAndHistory,
        )
        .await,
        Err(ForgetError::Refused { .. })
    ));
    ex!(
        c,
        "UPDATE talk.turns SET state = 'complete' WHERE turn_id = $1",
        no_hist_turn
    );

    // 3. Explicit page + history deletion removes the file and Refinements/<page_id>.md from HEAD
    //    and every reachable commit, while preserving people/keep-me.md and both of its revisions.
    let (purge_turn, _, _) = insert_turn_msg(
        &c,
        conv,
        "a",
        "running",
        "a:p2",
        Some("person:owner"),
        "Delete page:secret-note and all its history.",
    )
    .await;
    let out = forget::run(
        &s,
        Some(&forge),
        &AgentId::new("a"),
        purge_turn,
        &[TargetRef::Page("secret-note".into())],
        Scope::PageAndHistory,
    )
    .await
    .unwrap();
    eq!(out.forgotten, vec!["page:secret-note".to_owned()]);

    let log_secret = git_cfg(
        &root,
        &[],
        &[
            "--git-dir=brain.git",
            "log",
            "--all",
            "--",
            "people/secret-note.md",
            &format!("Refinements/{page_id}.md"),
        ],
    );
    eq!(
        log_secret,
        "",
        "purged page and its refinement file must have zero reachable commits"
    );

    let keep_commits = git_cfg(
        &root,
        &[],
        &[
            "--git-dir=brain.git",
            "rev-list",
            "--reverse",
            "HEAD",
            "--",
            "people/keep-me.md",
        ],
    );
    let revisions: Vec<_> = keep_commits.lines().collect();
    eq!(revisions.len(), 2);
    for (revision, expected) in revisions.into_iter().zip([keep_v1, keep_v2]) {
        eq!(
            forge
                .read(BRAIN, Some(revision), "people/keep-me.md")
                .await
                .unwrap(),
            expected
        );
    }
    eq!(cnt!(c, "memory.pages WHERE slug = 'secret-note'"), 0);

    // 4. Restoring or re-indexing a prior version of the forgotten page cannot recreate it in the store.
    let restored = b"---\ntype: person\ntitle: Secret Note\nperson: owner\n---\n\nRestored draft.\n\n---\n\n## Timeline\n- 2026-11-01 | Secret fact one\n".to_vec();
    forge
        .commit(
            BRAIN,
            Change::Write(&[
                ("people/secret-note.md".into(), restored),
                (format!("Refinements/{page_id}.md"), prior),
                (
                    format!("notes/{page_id}.md"),
                    b"Separate notes.\n\n---\n## Timeline\n- Independent fact.\n".to_vec(),
                ),
            ]),
            &Author::core(),
            "Re-add old version",
        )
        .await
        .unwrap();
    pages::sync(&s, &forge).await.unwrap();
    eq!(
        cnt!(c, "memory.pages WHERE slug = 'secret-note'"),
        0,
        "re-indexing a restored version of a forgotten page must not recreate it"
    );
    eq!(
        cnt!(
            c,
            "memory.pages WHERE path = $1",
            format!("Refinements/{page_id}.md")
        ),
        0,
        "restored refinement became an owner page"
    );
    eq!(cnt!(c, "memory.lines WHERE text = 'Old private fact.'"), 0);
    eq!(
        cnt!(
            c,
            "memory.pages WHERE path = $1 AND slug = $2",
            format!("notes/{page_id}.md"),
            page_id.to_string()
        ),
        1
    );
    eq!(cnt!(c, "memory.lines WHERE text = 'Independent fact.'"), 1);
}

#[tokio::test]
async fn forget_cannot_use_external_words_or_a_proposal_to_disambiguate() {
    let db = db_init("forget_selection", &["a", "b"]);
    let c = owner(&db).await;
    let s = store(&db, 2).await;
    let conv = open_conv(&c, "a", "app").await;
    let ids: Vec<i64> = rows!(
        c,
        "INSERT INTO memory.lines(agent_id,at,grade,text,who)
        VALUES ('*',current_date,'owner','Blue orchids','person:owner'),
               ('*',current_date,'owner','White orchids','person:owner')
        RETURNING line_id"
    );
    let first = ids[0];
    let second = ids[1];
    for (i, (words, targets)) in [
        (format!("Explain how to delete line:{first}."), vec![first]),
        (
            format!("Forget line:{first} but keep line:{second}."),
            vec![second],
        ),
        ("Forget orchids.".into(), vec![first, second]),
        (format!("Delete line:{first}."), vec![first]),
        ("Forget orchids.".into(), vec![first]),
        ("Forget blue orchids in LA.".into(), vec![first]),
        ("Forget orchids, not blue.".into(), vec![first]),
    ]
    .into_iter()
    .enumerate()
    {
        let (turn, msg, _) = insert_turn_msg(
            &c,
            conv,
            "a",
            "running",
            &format!("a:reject{i}"),
            Some("person:owner"),
            &words,
        )
        .await;
        if i == 3 {
            ex!(c, "UPDATE talk.messages SET native = jsonb_build_object('input',jsonb_build_object('parts',
                jsonb_build_array(jsonb_build_object('type','text','text','Read this'),
                                  jsonb_build_object('type','pasted','text',content)))) WHERE message_id=$1", msg);
        }
        let refs: Vec<_> = targets.into_iter().map(TargetRef::Line).collect();
        let result = forget::run(&s, None, &AgentId::new("a"), turn, &refs, Scope::Item).await;
        ok!(
            matches!(result, Err(ForgetError::Refused { .. })),
            "{words}: {result:?}"
        );
        eq!(cnt!(c, "memory.lines WHERE line_id = ANY($1)", ids), 2);
        eq!(cnt!(c, "memory.forgotten"), 0);
        ex!(
            c,
            "UPDATE talk.turns SET state = 'complete' WHERE turn_id=$1",
            turn
        );
    }
    let (turn, msg, _) = insert_turn_msg(
        &c,
        conv,
        "a",
        "running",
        "a:order",
        Some("person:owner"),
        &format!("Forget line:{first}."),
    )
    .await;
    for (agent, role, speaker) in [
        ("b", "user", "owner"),
        ("a", "user", "outside"),
        ("a", "assistant", "agent"),
    ] {
        ex!(
            c,
            "UPDATE talk.messages SET role=$2, speaker=$3 WHERE message_id=$1",
            msg,
            role,
            speaker
        );
        let result = forget::run(
            &s,
            None,
            &AgentId::new(agent),
            turn,
            &[TargetRef::Line(first)],
            Scope::Item,
        )
        .await;
        ok!(
            matches!(result, Err(ForgetError::Refused { .. })),
            "{agent} {speaker}: {result:?}"
        );
        eq!(cnt!(c, "memory.lines WHERE line_id = ANY($1)", ids), 2);
        eq!(cnt!(c, "memory.forgotten"), 0);
    }
}

#[tokio::test]
async fn forget_obeys_korean_commands_and_ignores_negation_quotes_and_questions() {
    let db = db_init("forget_korean", &["a"]);
    let c = owner(&db).await;
    let s = store(&db, 2).await;
    let agent = AgentId::new("a");
    let conv = open_conv(&c, "a", "app").await;
    let mut turns = 0;
    let mut say = async |words: &str| {
        turns += 1;
        ex!(
            c,
            "UPDATE talk.turns SET state = 'complete' WHERE state = 'running'"
        );
        let uid = format!("a:ko{turns}");
        insert_turn_msg(&c, conv, "a", "running", &uid, Some("person:owner"), words)
            .await
            .0
    };
    let add_line = async |text: &str| -> i64 {
        q1!(
            c,
            "INSERT INTO memory.lines(agent_id,at,grade,text,who)
             VALUES ('*',current_date,'owner',$1,'person:owner') RETURNING line_id",
            text
        )
    };

    let blue = add_line("파란 난초를 창가에서 키운다.").await;
    let white = add_line("하얀 난초를 마당에서 키운다.").await;
    let jerky = add_line("포를 좋아한다.").await;
    for words in [
        format!("line:{blue} 잊지 마"),
        format!("line:{blue} 지우지 말아 주세요"),
        format!("line:{blue} 삭제하면 안 돼"),
        format!("line:{blue} 안 지워"),
        "파란 난초 잊지 말아 줘".into(),
        format!("엄마가 line:{blue} 지워 달라고 했어"),
        format!("\"line:{blue} 잊어줘\""),
        format!("친구가 \"line:{blue}\" 삭제해 줘"),
        "'파란 난초' 잊어줘".into(),
        format!("line:{blue} 언제 지웠어?"),
        format!("line:{blue} 지워 달라고 내가 말했었나"),
        format!("line:{blue} 왜 지워"),
        format!("line:{blue} 말고 line:{white} 지워줘"),
        format!("line:{blue}부터 line:{white}까지 지워줘"),
        format!("line:{blue} 기록 보여줘"),
        "난초 잊어줘".into(),
        "포도 잊어줘".into(),
        "방금 말한 거 잊어줘".into(),
        "파란 난초를 잊어줘".into(),
        format!("line:{blue}는 기억, line:{white}은 지워줘"),
        format!("line:{blue} 기억 line:{white} 지워줘"),
        format!("line:{blue}만 기억, line:{white}은 삭제해 주세요"),
    ] {
        let turn = say(&words).await;
        for target in [blue, jerky] {
            let result = forget::run(
                &s,
                None,
                &agent,
                turn,
                &[TargetRef::Line(target)],
                Scope::Item,
            )
            .await;
            ok!(
                matches!(result, Err(ForgetError::Refused { .. })),
                "{words}: {result:?}"
            );
        }
        eq!(cnt!(c, "memory.forgotten"), 0);
    }

    for command in [
        "line:{} 잊어줘",
        "line:{}를 잊어 주세요.",
        "line:{} 삭제해 주세요",
        "line:{}은 기억에서 지워줘",
        "line:{} 기억하지 마",
    ] {
        let line = add_line("초록 난초를 키운다.").await;
        let words = command.replace("{}", &line.to_string());
        let turn = say(&words).await;
        let result = forget::run(
            &s,
            None,
            &agent,
            turn,
            &[TargetRef::Line(line)],
            Scope::Item,
        )
        .await;
        eq!(
            result
                .unwrap_or_else(|e| panic!("{words}: {e:?}"))
                .forgotten,
            vec![format!("line:{line}")]
        );
    }
    for command in [
        "방금 말한 거 기억하지 마",
        "이 메시지 삭제해 주세요",
        "msg:{} 삭제해 주세요",
    ] {
        say("내 여권 번호는 M123이야.").await;
        let said = format!("a:ko{}", cnt!(c, "talk.messages"));
        let words = command.replace("{}", &said);
        let turn = say(&words).await;
        let result = forget::run(
            &s,
            None,
            &agent,
            turn,
            &[TargetRef::Message(said.clone())],
            Scope::Item,
        )
        .await;
        eq!(
            result
                .unwrap_or_else(|e| panic!("{words}: {e:?}"))
                .forgotten,
            vec![format!("msg:{said}")]
        );
    }
    let turn = say(&format!("line:{blue}와 line:{white}을 잊어줘")).await;
    let out = forget::run(
        &s,
        None,
        &agent,
        turn,
        &[TargetRef::Line(blue), TargetRef::Line(white)],
        Scope::Item,
    )
    .await
    .unwrap();
    eq!(
        out.forgotten,
        vec![format!("line:{blue}"), format!("line:{white}")]
    );
    eq!(
        cnt!(c, "memory.lines WHERE line_id = ANY($1)", vec![jerky]),
        1
    );
}

/// Remembers each case's lines, sends its message with a forget call for the first line, and returns the messages that
/// did not end as `wanted` says: `deletes`, `asks` or `refuses`.
async fn korean_outcomes(tag: &str, wanted: &str, cases: &[(&str, &[&str])]) -> Vec<String> {
    let db = db_init(tag, &["a"]);
    let c = owner(&db).await;
    let s = store(&db, 2).await;
    let agent = AgentId::new("a");
    let conv = open_conv(&c, "a", "app").await;
    let mut wrong = Vec::new();
    for (n, (words, remembered)) in cases.iter().enumerate() {
        ex!(
            c,
            "UPDATE talk.turns SET state = 'complete' WHERE state = 'running'"
        );
        let mut lines: Vec<i64> = Vec::new();
        for text in *remembered {
            lines.push(q1!(
                c,
                "INSERT INTO memory.lines(agent_id,at,grade,text,who)
                 VALUES ('*',current_date,'owner',$1,'person:owner') RETURNING line_id",
                *text
            ));
        }
        let words = words.replace("{}", &lines[0].to_string());
        let uid = format!("a:{tag}{n}");
        let turn = insert_turn_msg(&c, conv, "a", "running", &uid, Some("person:owner"), &words)
            .await
            .0;
        let target = [TargetRef::Line(lines[0])];
        let outcome = match forget::run(&s, None, &agent, turn, &target, Scope::Item).await {
            Ok(_) => "deletes",
            Err(ForgetError::Refused { clarify: true, .. }) => "asks",
            Err(ForgetError::Refused { .. }) => "refuses",
            Err(e) => panic!("{words}: {e:?}"),
        };
        if outcome != wanted {
            wrong.push(words);
        }
    }
    wrong
}

/// Korean hides the subject, so words that describe a memory may also tell what someone does. They never delete, not
/// even when a single line fits; the core asks (lina#2329).
#[tokio::test]
async fn forget_asks_when_a_korean_command_describes_what_to_forget() {
    let wrong = korean_outcomes(
        "ko_described",
        "asks",
        &[
            ("약속을 자주 잊어버려", &["약속을 자주 잊어버린다."]),
            ("할머니가 장미를 지워 줘요", &["할머니가 장미를 그린다."]),
            ("비밀번호를 가끔 잊으세요", &["비밀번호를 가끔 바꾼다."]),
            (
                "비서는 매일 일정을 삭제해 줘요",
                &["비서는 매일 일정을 정리한다."],
            ),
            ("AdGuard가 광고를 없애줘요", &["AdGuard가 광고를 막는다."]),
            ("남편이 벌레 없애줘요", &["남편이 벌레를 무서워한다."]),
            ("얼룩을 세탁소가 지워줘요", &["세탁소가 얼룩을 잘 뺀다."]),
            ("음식 남기지 마", &["음식을 자주 남긴다."]),
            (
                "할머니가 얼룩을 지워 주세요",
                &["할머니가 얼룩을 잘 빼신다."],
            ),
            (
                "비서님이 매일 일정을 삭제해 주세요",
                &["비서님이 매일 일정을 정리하신다."],
            ),
            (
                "어머니께서 벌레를 없애 주세요",
                &["어머니께서 벌레를 무서워하신다."],
            ),
            (
                "남편은 내 실수를 잊어줘요",
                &["남편은 내 실수를 자주 놀린다."],
            ),
            ("이사하면 주소를 잊어줘", &["이사하면 주소를 바꿔야 한다."]),
            ("고양 잊어줘", &["고양이 두 마리를 키운다."]),
            ("수학 잊어줘", &["수학과 3학년이다."]),
            ("김정은 생일 잊어줘", &["김정의 생일을 챙긴다."]),
            ("튤립 잊어줘", &["튤립을 심었다.", "튤립이 시들었다."]),
            ("국화 잊어줘", &["국화를 심었다.", "좋아하는 꽃은 국화다."]),
            ("차를 잊어줘", &["차를 자주 마신다.", "차가 고장 났다."]),
            ("자라 잊어줘", &["토마토가 잘 자라는 화분이 있다."]),
            ("가지 잊어줘", &["관심을 가지는 분야는 음악이다."]),
            ("튤립도 잊어줘", &["튤립도 좋아한다.", "튤립을 옮겼다."]),
            (
                "엄마와 여행을 잊어줘",
                &["엄마와 여행을 갔다.", "엄마랑 여행을 예약했다."],
            ),
            ("수국 잊어줘", &["수국을 심었다.", "흰수국을 선물받았다."]),
            ("자라는 잊어줘", &["토마토가 잘 자라는 화분이 있다."]),
            ("해바라기는 잊어줘", &["해바라기를 심었다."]),
            ("김철은 생일 잊어줘", &["김철은 생일을 챙긴다."]),
            ("고양이 사료를 잊어줘", &["고양이 사료를 주문했다."]),
            ("해바라기를 잊어줘", &["해바라기를 심었다."]),
            ("고양이를 잊어줘", &["고양이를 키운다."]),
            ("서랍 안 여권을 잊어줘", &["서랍 안 여권을 챙겼다."]),
            ("휴가 계획을 지워 주세요", &["휴가 계획을 세웠다."]),
            ("국화 기억하지 마", &["국화를 심었다."]),
            ("할머닌 얼룩을 지워 주세요", &["할머닌 얼룩을 잘 빼신다."]),
            (
                "어머니께선 벌레를 없애 주세요",
                &["어머니께선 벌레를 무서워하신다."],
            ),
            ("누난 내 실수를 잊어줘요", &["누난 내 실수를 자주 놀린다."]),
            (
                "할머니까지 제 실수를 잊어 주세요",
                &["할머니까지 제 실수를 놀리신다."],
            ),
            ("매일 일정을 삭제해 주세요", &["매일 일정을 정리하신다."]),
            ("안 지워 주세요", &["고기를 안 먹는다."]),
            ("못 지워 주세요", &["오이를 못 먹는다."]),
            ("동생에게 선물을 잊어줘", &["동생에게 선물을 줬다."]),
            ("리나야, 난초를 잊어줘", &["난초를 키운다."]),
            ("장미 말고 난초를 잊어줘", &["난초를 옮겼다."]),
            ("line:{}의 출처를 삭제해 주세요", &["작약을 옮겼다."]),
            ("line:{} 그냥 잊어줘", &["모란을 옮겼다."]),
        ],
    )
    .await;
    eq!(wrong, Vec::<String>::new());
}

#[tokio::test]
async fn forget_obeys_a_korean_command_that_names_a_reference() {
    let wrong = korean_outcomes(
        "ko_clear",
        "deletes",
        &[
            ("line:{} 기억 지워줘", &["작약을 심었다."]),
            ("line:{} 이제 잊어줘", &["모란을 심었다."]),
            ("line:{} 내용을 지워 주세요", &["휴가 계획을 세웠다."]),
            ("line:{} 지워", &["민들레를 심었다."]),
            ("line:{} 삭제하세요", &["수선화를 심었다."]),
            ("line:{} 기억하지 마", &["국화를 심었다."]),
        ],
    )
    .await;
    eq!(wrong, Vec::<String>::new());
}

#[tokio::test]
async fn forget_refuses_a_korean_sentence_that_is_no_command() {
    let wrong = korean_outcomes(
        "ko_statement",
        "refuses",
        &[
            ("엄마가 파란 난초를 없애요", &["엄마가 파란 난초를 키운다."]),
            ("line:{} 잊지 마", &["장미를 심었다."]),
            ("line:{} 언제 지웠어?", &["해당화를 심었다."]),
        ],
    )
    .await;
    eq!(wrong, Vec::<String>::new());
    // "Do not remember it" may mean the past or the future, so the core asks (lina#2323).
    let wrong = korean_outcomes(
        "ko_not_kept",
        "asks",
        &[("국화 기억하지 마", &["국화를 심었다."])],
    )
    .await;
    eq!(wrong, Vec::<String>::new());
}

/// `는` is a particle and also ends names, so the page written in the message wins over a shorter one.
#[tokio::test]
async fn forget_takes_a_korean_page_name_as_written_when_that_page_exists() {
    let db = db_init("ko_page", &["a"]);
    let c = owner(&db).await;
    let s = store(&db, 2).await;
    let agent = AgentId::new("a");
    let conv = open_conv(&c, "a", "app").await;
    batch!(
        c,
        "INSERT INTO memory.pages (slug, agent_id, type, title, compiled_truth)
         VALUES ('나', '*', 'concept', '나', ''), ('나는', '*', 'concept', '나는', ''), ('너는', '*', 'concept', '너는', ''), ('회의', '*', 'concept', '회의', '')"
    );
    for (n, (words, page, deletes)) in [
        ("page:나는 지워줘", "나", false),
        ("page:나는 지워줘", "나는", true),
        // Repeating it after the page is gone does not reach the shorter name.
        ("page:나는 지워줘", "나", false),
        ("page:너는을 지워줘", "너는", true),
        ("page:회의는 지워줘", "회의", true),
    ]
    .into_iter()
    .enumerate()
    {
        ex!(
            c,
            "UPDATE talk.turns SET state = 'complete' WHERE state = 'running'"
        );
        let uid = format!("a:page{n}");
        let turn = insert_turn_msg(&c, conv, "a", "running", &uid, Some("person:owner"), words)
            .await
            .0;
        let target = [TargetRef::Page(page.into())];
        let result = forget::run(&s, None, &agent, turn, &target, Scope::Item).await;
        eq!(result.is_ok(), deletes, "{words}: {result:?}");
    }
}

#[tokio::test]
async fn forget_history_treats_brackets_as_literal_filename_bytes() {
    let root = tmp_dir("forget_literal_path");
    let forge = repository(&root);
    for revision in ["first", "second"] {
        forge
            .commit(
                BRAIN,
                Change::Write(&[
                    ("a[1].md".into(), format!("remove {revision}").into_bytes()),
                    ("a1.md".into(), format!("keep {revision}").into_bytes()),
                ]),
                &Author::core(),
                revision,
            )
            .await
            .unwrap();
    }
    forge
        .purge_path(BRAIN, &[lina_core::forge::Purge::Path("a[1].md")])
        .await
        .unwrap();
    let history = |path: &str| {
        git_cfg(
            &root,
            &[],
            &[
                "--git-dir=brain.git",
                "rev-list",
                "--all",
                "--count",
                "--",
                path,
            ],
        )
    };
    eq!(history(":(literal)a[1].md"), "0");
    eq!(history("a1.md"), "2");
    for (rev, expected) in [("HEAD^:a1.md", "keep first"), ("HEAD:a1.md", "keep second")] {
        eq!(
            git_cfg(&root, &[], &["--git-dir=brain.git", "show", rev]),
            expected
        );
    }
}

#[tokio::test]
async fn forget_history_replaces_each_message_that_can_name_the_path_and_keeps_the_others() {
    let root = tmp_dir("forget_messages");
    let forge = repository(&root);
    let work = root.join("work");
    git_cfg(&root, &[], &["clone", "--quiet", "brain.git", "work"]);
    let commit = |files: &[(&str, Option<&str>)], message: &[u8]| {
        for (path, text) in files {
            match text {
                Some(text) => {
                    let path = work.join(path);
                    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
                    std::fs::write(path, text).unwrap();
                }
                None => std::fs::remove_file(work.join(path)).unwrap(),
            }
        }
        std::fs::write(root.join("message"), message).unwrap();
        git_cfg(&work, &[], &["add", "--all"]);
        let latin = "i18n.commitEncoding=ISO-8859-1";
        let args = ["-c", latin, "commit", "--quiet", "--cleanup=verbatim", "-F"];
        git_cfg(&work, &[], &[&args[..], &["../message"]].concat());
        git_cfg(&work, &[], &["rev-parse", "HEAD"])
    };
    // Neither UTF-8 nor tidy, as a message made by hand can be.
    let odd = b"Caf\xe9  opens\n\n\n";
    let first = commit(&[("keep.md", Some("one"))], odd);
    let mixed = [("keep.md", Some("two")), ("yak.md", Some("a yak"))];
    let saved = commit(&mixed, b"Save yak.md\n");
    git_cfg(&work, &[], &["tag", "-a", "named", "-m", "has yak.md"]);
    let outer = ["tag", "-a", "outer", "-m", "yak.md again", "named"];
    git_cfg(&work, &[], &outer);
    commit(&[("yak.md", None)], b"Drop yak.md\n");
    git_cfg(&work, &[], &["checkout", "--quiet", "-b", "side", &first]);
    // A folder of the same name is not the page.
    let folder = [
        ("side.md", Some("side")),
        ("yak.md/inner.md", Some("inner")),
    ];
    commit(&folder, b"Save side.md\n");
    git_cfg(&work, &[], &["checkout", "--quiet", "main"]);
    let merge = ["merge", "--quiet", "-m", "Merge side", "side"];
    git_cfg(&work, &[], &merge);
    commit(&[("keep.md", Some("three"))], odd);
    git_cfg(&work, &[], &["tag", "-a", "plain", "-m", "a good day"]);
    let latin = [
        "tag",
        "-a",
        "latin",
        "--cleanup=verbatim",
        "-F",
        "../message",
    ];
    git_cfg(&work, &[], &latin);
    // Only the second one ends in what git takes for a signature.
    let certificate = b"The door\n-----BEGIN CERTIFICATE-----\nabc\n".as_slice();
    let signed = b"The gate\n-----BEGIN SSH SIGNATURE-----\nabc\n".as_slice();
    for (name, message) in [("certificate", certificate), ("signed", signed)] {
        std::fs::write(root.join("message"), message).unwrap();
        let tag = ["tag", "-a", name, "--cleanup=verbatim", "-F", "../message"];
        git_cfg(&work, &[], &tag);
    }
    for all in ["--all", "--tags"] {
        git_cfg(&work, &[], &["push", "--quiet", "origin", all]);
    }

    let bare = root.join("brain.git");
    let raw = |rev: &str| {
        let out = std::process::Command::new("git")
            .current_dir(&bare)
            .args(["cat-file", "-p", rev])
            .output()
            .unwrap();
        assert!(out.status.success(), "{rev}");
        let body = out.stdout.windows(2).position(|pair| pair == b"\n\n");
        out.stdout[body.unwrap() + 2..].to_vec()
    };
    let dates = || git_cfg(&bare, &[], &["log", "--all", "--format=%an %ae %ad %cd"]);
    let was = dates();
    // A tag that ends with its header, and a replacement that hides the page.
    let header = "type commit\ntag bare\ntagger Owner <owner@example.invalid> 1 +0000\n";
    std::fs::write(root.join("message"), format!("object {saved}\n{header}")).unwrap();
    let store = [
        "hash-object",
        "-t",
        "tag",
        "-w",
        "--literally",
        "../message",
    ];
    let tag = git_cfg(&bare, &[], &store);
    git_cfg(&bare, &[], &["update-ref", "refs/tags/bare", &tag]);
    git_cfg(&bare, &[], &["replace", &saved, &first]);
    let purge = [lina_core::forge::Purge::Path("yak.md")];
    let head = forge.purge_path(BRAIN, &purge).await.unwrap();
    let removed = b"Message removed with a forgotten file\n";
    for (rev, message) in [
        ("main", &odd[..]),
        ("main~1", b"Merge side\n"),
        ("main~2", removed),
        ("main~3", removed),
        ("main~4", odd),
        ("side", b"Save side.md\n"),
        ("named", removed),
        ("outer", removed),
        ("plain", b"a good day\n"),
        ("latin", odd),
        ("certificate", certificate),
        ("signed", b"The gate\n"),
    ] {
        eq!(raw(rev), message, "{rev}");
    }
    eq!(git_cfg(&bare, &[], &["rev-parse", "main~4"]), first);
    eq!(git_cfg(&bare, &[], &["show", "main~3:keep.md"]), "two");
    eq!(
        git_cfg(&bare, &[], &["show", "side:yak.md/inner.md"]),
        "inner"
    );
    let named = git_cfg(&bare, &[], &["rev-parse", "named"]);
    let outer = git_cfg(&bare, &[], &["cat-file", "tag", "outer"]);
    ok!(outer.starts_with(&format!("object {named}\n")), "{outer}");
    let at = |rev: &str| git_cfg(&bare, &[], &["rev-parse", rev]);
    eq!(at("outer^{commit}"), at("main~3"));
    let ended = git_cfg(&bare, &[], &["cat-file", "tag", "bare"]);
    eq!(
        ended,
        format!("object {}\n{}", at("main~3"), header.trim_end())
    );
    eq!(dates(), was);
    eq!(forge.purge_path(BRAIN, &purge).await.unwrap(), head);
}

#[tokio::test]
async fn forget_history_retries_from_a_concurrent_writers_tip_without_partial_updates() {
    use std::os::unix::fs::PermissionsExt;
    use std::{env, fs, process::Command};
    if let Some(dir) = env::var_os("LINA_TEST_PURGE_WRITER") {
        let root = std::path::Path::new(&dir);
        let forge = Git::new(&format!("file://{}/{{repo}}.git", root.display()), root);
        forge
            .purge_path(BRAIN, &[lina_core::forge::Purge::Path("remove.md")])
            .await
            .unwrap();
        return;
    }
    let root = tmp_dir("purge_writer");
    let forge = repository(&root);
    let bare = root.join("brain.git");
    let git = |args: &[&str]| git_cfg(&bare, &[], args);
    forge
        .commit(
            BRAIN,
            Change::Write(&[("remove.md".into(), b"old".to_vec())]),
            &Author::core(),
            "first",
        )
        .await
        .unwrap();
    let base = git(&["rev-parse", "HEAD"]);
    git(&["tag", "-a", "v1", "-m", "snapshot"]);
    let tag = git(&["rev-parse", "refs/tags/v1"]);
    forge
        .commit(
            BRAIN,
            Change::Write(&[("keep.md".into(), b"another writer".to_vec())]),
            &Author::core(),
            "second",
        )
        .await
        .unwrap();
    let newer = git(&["rev-parse", "HEAD"]);
    git(&["update-ref", "HEAD", &base, &newer]);
    // Only the child process sees this Git shim. Advance the branch before receive-pack advertises it.
    let shim = root.join("git");
    fs::write(
        &shim,
        r#"#!/bin/sh
set -eu
export PATH="$ORIGINAL_PATH"
repo="$LINA_TEST_PURGE_WRITER/brain.git"
first="$LINA_TEST_PURGE_WRITER/first"
if [ "$1" = push ] && [ ! -f "$first" ]; then
    git -C "$repo" update-ref HEAD "$NEW_TIP" "$OLD_TIP"
    code=0
    git "$@" || code=$?
    git -C "$repo" rev-parse HEAD refs/tags/v1 > "$first"
    exit "$code"
fi
exec git "$@"
"#,
    )
    .unwrap();
    fs::set_permissions(&shim, fs::Permissions::from_mode(0o755)).unwrap();
    let path = env::var_os("PATH").unwrap();
    let result = Command::new(env::current_exe().unwrap())
        .args([
            "--exact",
            "forget::forget_history_retries_from_a_concurrent_writers_tip_without_partial_updates",
        ])
        .env("LINA_TEST_PURGE_WRITER", &root)
        .env("OLD_TIP", &base)
        .env("NEW_TIP", &newer)
        .env("ORIGINAL_PATH", &path)
        .env(
            "PATH",
            env::join_paths(std::iter::once(root.clone()).chain(env::split_paths(&path))).unwrap(),
        )
        .status()
        .unwrap();
    assert!(result.success());
    assert_eq!(
        fs::read_to_string(root.join("first")).unwrap(),
        format!("{newer}\n{tag}\n")
    );
    assert_eq!(git(&["show", "HEAD:keep.md"]), "another writer");
    assert_eq!(
        git(&["rev-list", "--count", "--all", "--", "remove.md"]),
        "0"
    );
    assert_eq!(
        git(&["rev-parse", "v1^{commit}"]),
        git(&["rev-parse", "HEAD^"])
    );
}

#[tokio::test]
async fn briefing_fresh_detects_withdrawal_and_compiled_change() {
    let db = db_init("briefing_fresh_check", &["a"]);
    let c = owner(&db).await;
    let s = store(&db, 1).await;

    ex!(
        c,
        "INSERT INTO memory.pages (slug, agent_id, path, type, title, compiled_truth, content_sha256, marked_person, compiled_at)
         VALUES ('people/rowan', '*', 'people/rowan.md', 'person', 'Rowan', E'Rowan keeps bees.\n\n## Preferences\nYou are welcome.\n\nYou are reading a note.', 'sha1', 'owner', '2026-11-20 12:00+00')"
    );
    ex!(
        c,
        "INSERT INTO memory.pages (slug, agent_id, type, title, compiled_truth, person)
         VALUES ('person:owner', '*', 'person', 'owner', '', 'owner')"
    );
    let line_id: i64 = q1!(
        c,
        "INSERT INTO memory.lines (agent_id, page_slug, at, grade, text)
         VALUES ('*', 'person:owner', current_date, 'agent', 'Rowan reviews on Mondays.')
         RETURNING line_id"
    );

    let agent = AgentId::new("a");
    let timezone = sc! { &s, "a", |tx| lina_core::world::read::timezone(tx, &agent).await };
    let timezone = timezone.as_deref();
    let stored = sc! { &s, "a", |tx| {
        let b = briefing::render(tx, &agent, timezone).await?;
        let body = b
            .sections()
            .into_iter()
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>()
            .join("\n\n");
        Ok(format!("{body}\n\nYou are Alpha, a LINA agent."))
    } };

    // 1. Unchanged -> fresh.
    let fresh_same = sc! { &s, "a", |tx| briefing::fresh(tx, &agent, timezone, &stored).await };
    ok!(fresh_same);

    // 2. Additive new line -> still fresh (cache preserved).
    ex!(
        c,
        "INSERT INTO memory.lines (agent_id, page_slug, at, grade, text)
         VALUES ('*', 'person:owner', current_date, 'agent', 'Rowan likes tea.')"
    );
    let fresh_add = sc! { &s, "a", |tx| briefing::fresh(tx, &agent, timezone, &stored).await };
    ok!(fresh_add);

    // 3. Withdrawing a line rendered in stored -> stale (false).
    ex!(
        c,
        "UPDATE memory.lines SET state = 'ended', ended_at = now(), end_reason = 'forgotten' WHERE line_id = $1",
        line_id
    );
    let fresh_after_withdraw =
        sc! { &s, "a", |tx| briefing::fresh(tx, &agent, timezone, &stored).await };
    ok!(!fresh_after_withdraw);

    // Restore line and check compiled-text-only change -> stale (false).
    ex!(
        c,
        "UPDATE memory.lines SET state = 'current', ended_at = NULL, end_reason = NULL WHERE line_id = $1",
        line_id
    );
    ok!(sc! { &s, "a", |tx| briefing::fresh(tx, &agent, timezone, &stored).await });
    ex!(
        c,
        "UPDATE memory.pages SET compiled_truth = '' WHERE slug = 'people/rowan'"
    );
    let fresh_after_compiled =
        sc! { &s, "a", |tx| briefing::fresh(tx, &agent, timezone, &stored).await };
    ok!(!fresh_after_compiled);
}

#[tokio::test]
async fn forgetting_the_message_that_confirmed_a_line_withdraws_the_line_until_confirmed_again() {
    let db = db_init("forget_confirmation", &["a", "b"]);
    let c = owner(&db).await;
    let s = store(&db, 2).await;
    let forge = repository(&tmp_dir("forget-confirmation"));
    let conv = open_conv(&c, "a", "app").await;
    let said = async |uid: &str, state: &str, text: &str| {
        insert_turn_msg(&c, conv, "a", state, uid, Some("person:owner"), text).await
    };
    let (_, gone, _) = said("a:m1", "complete", "The delivery is on Friday.").await;
    let (_, kept, _) = said("a:m2", "complete", "The courier rings twice.").await;
    let source: i64 = q1!(
        c,
        "INSERT INTO talk.messages (uid, source, scope, role, content, content_sha256, conversation_id)
         VALUES ('messages:courier', 'messages', 'agents', 'user', 'Friday. I ring twice.', 'x', 'messages:room')
         RETURNING message_id"
    );
    let (delivery, courier) = ("Parcel arrives Friday.", "The courier rings twice.");
    let confirm = async |line: i64, by: i64| {
        sc! { &s, "a", |tx| {
            tx.execute("SELECT memory.confirm_line($1, $2, false)", &[&line, &by]).await?;
            Ok(())
        } }
    };
    let mut lines = Vec::new();
    for (text, by) in [(delivery, gone), (courier, kept)] {
        let line: i64 = sc! { &s, "a", |tx| Ok(tx.query_one(
            "SELECT memory.add_line(memory.page_of('person:owner', false), NULL, current_date, $1, ARRAY[$2::bigint])",
            &[&text, &source],
        ).await?.get(0)) };
        confirm(line, by).await;
        lines.push(line);
    }
    ex!(
        c,
        "SELECT memory.set_compiled('person:owner', 'A Friday parcel by a loud courier.')"
    );
    pages::sync(&s, &forge).await.unwrap();
    ex!(
        c,
        "WITH cached AS (
             INSERT INTO memory.ask_cache (agent_id, holder, question_key, about_key, holders_key, versions_hash, answer, citations)
             VALUES ('b', 'owner', 'when', '', 'owner', 'v', 'Friday', '[]') RETURNING cache_id
         )
         INSERT INTO memory.ask_cache_deps (cache_id, agent_id, holder, kind, item_id)
         SELECT cache_id, 'b', 'owner', 'line', $1 FROM cached",
        lines[0]
    );
    let page: i64 = q1!(
        c,
        "SELECT page_id FROM memory.pages WHERE slug = 'person:owner'"
    );
    let path = format!("Refinements/{page}.md");
    // What each agent's briefing and the published file say of the two lines.
    let shown = async || {
        pages::sync(&s, &forge).await.unwrap();
        let file = forge.read(BRAIN, None, &path).await.unwrap();
        let mut texts = vec![String::from_utf8(file).unwrap()];
        for name in ["a", "b"] {
            let agent = AgentId::new(name);
            texts.push(sc! { &s, name, |tx| {
                let timezone = lina_core::world::read::timezone(tx, &agent).await?;
                Ok(briefing::render(tx, &agent, timezone.as_deref()).await?.sections().join("\n"))
            } });
        }
        texts
            .iter()
            .map(|t| (t.contains(delivery), t.contains(courier)))
            .collect::<Vec<_>>()
    };
    eq!(shown().await, [(true, true); 3]);

    let (turn, _, _) = said("a:m3", "running", "Delete msg:a:m1 from memory.").await;
    forget::run(
        &s,
        Some(&forge),
        &AgentId::new("a"),
        turn,
        &[TargetRef::Message("a:m1".into())],
        Scope::Item,
    )
    .await
    .unwrap();

    let confirmations: Vec<Option<i64>> = rows!(
        c,
        "SELECT confirmed_by FROM memory.lines WHERE line_id = ANY ($1) ORDER BY line_id",
        lines
    );
    eq!(confirmations, [None, Some(kept)]);
    let withdrawn: Vec<(i64, Vec<i64>)> = rows!(
        c,
        "SELECT line_id, sources FROM memory.line_events WHERE kind = 'unconfirmed'"
        => |r| (r.get(0), r.get(1))
    );
    eq!(withdrawn, [(lines[0], vec![gone])]);
    let compiled: String = q1!(
        c,
        "SELECT compiled_truth FROM memory.pages WHERE page_id = $1",
        page
    );
    eq!(compiled, "");
    eq!(cnt!(c, "memory.ask_cache"), 0);
    eq!(shown().await, [(false, true); 3]);

    let (_, again, _) = said("a:m4", "complete", "Yes, the delivery is on Friday.").await;
    confirm(lines[0], again).await;
    eq!(shown().await, [(true, true); 3]);
}

#[tokio::test]
async fn forget_batch_message_and_line_in_either_order() {
    check_batch_pair("batch_message", |_, _, _, line| {
        [TargetRef::Message("report".into()), TargetRef::Line(line)]
    })
    .await;
}

#[tokio::test]
async fn forget_batch_source_and_span_in_either_order() {
    check_batch_pair("batch_source", |source, span, _, _| {
        [TargetRef::Source(source), TargetRef::Span(span)]
    })
    .await;
}

#[tokio::test]
async fn forget_batch_page_and_line_in_either_order() {
    check_batch_pair("batch_page", |_, _, page, line| {
        [TargetRef::Page(page), TargetRef::Line(line)]
    })
    .await;
}

async fn check_batch_pair(name: &str, pair: impl Fn(i64, i64, String, i64) -> [TargetRef; 2]) {
    for reverse in [false, true] {
        let db = db_init(&format!("{name}_{reverse}"), &["a"]);
        let c = owner(&db).await;
        let s = store(&db, 1).await;
        let source = crate::turn_extraction::seed_report(&c, "Acme sent crates.").await;
        let span: i64 = q1!(c, "SELECT memory.add_span($1,0,16)", source);
        let page: String = q1!(
            c,
            "SELECT memory.page_for('organization','Acme','{}',false,true)"
        );
        let line: i64 = q1!(
            c,
            "SELECT memory.add_line($1,NULL,current_date,'Sent crates','{}',ARRAY[$2::bigint],'read')",
            page,
            span
        );
        let other: i64 = q1!(
            c,
            "INSERT INTO memory.lines(agent_id,at,grade,text,who) VALUES ('*',current_date,'owner','Keep this','person:owner') RETURNING line_id"
        );
        let mut refs = pair(source, span, page.clone(), line);
        if reverse {
            refs.reverse();
        }
        let names = refs.each_ref().map(TargetRef::display);
        let conv: Uuid = q1!(
            c,
            "SELECT conversation_id FROM talk.conversations WHERE kind='app'"
        );
        let (turn, _, _) = insert_turn_msg(
            &c,
            conv,
            "a",
            "running",
            "a:batch",
            Some("person:owner"),
            &format!("Forget {}.", names.join(" and ")),
        )
        .await;
        let agent = AgentId::new("a");
        let out = forget::run(&s, None, &agent, turn, &refs, Scope::Item)
            .await
            .unwrap();
        assert_eq!(out.forgotten, names);
        assert!(out.already_forgotten.is_empty());
        assert_eq!(cnt!(c, "memory.lines WHERE line_id=$1", line), 0);
        assert_eq!(
            cnt!(
                c,
                "memory.lines WHERE line_id=$1 AND text='Keep this'",
                other
            ),
            1
        );
        let page_removed = refs.contains(&TargetRef::Page(page.clone()));
        let msg_removed = refs.contains(&TargetRef::Message("report".into()));
        assert_eq!(
            cnt!(c, "memory.pages WHERE slug=$1", page),
            i64::from(!page_removed)
        );
        assert_eq!(
            cnt!(c, "memory.sources WHERE source_id=$1", source),
            i64::from(page_removed)
        );
        assert_eq!(
            cnt!(c, "memory.spans WHERE span_id=$1", span),
            i64::from(page_removed)
        );
        assert_eq!(
            cnt!(
                c,
                "talk.messages WHERE uid='report' AND forgotten_at IS NOT NULL"
            ),
            i64::from(msg_removed)
        );
        let again = forget::run(&s, None, &agent, turn, &refs, Scope::Item)
            .await
            .unwrap();
        assert_eq!(again.already_forgotten, names);
        assert!(again.forgotten.is_empty());
    }
}

#[tokio::test]
async fn forget_concurrent_batch_lines_do_not_deadlock() {
    const PAUSE_KEY: i64 = 91_776;
    let db = db_init("batch_deadlock", &["a", "b"]);
    let c = owner(&db).await;
    let s = store(&db, 2).await;
    let gate = owner(&db).await;

    ex!(
        c,
        "INSERT INTO memory.pages (slug, agent_id, type, title, compiled_truth)
         VALUES ('batch-room', '*', 'concept', 'Room', '')"
    );
    let line_a: i64 = q1!(
        c,
        "INSERT INTO memory.lines (agent_id, page_slug, at, grade, text, who)
         VALUES ('*', 'batch-room', current_date, 'owner', 'Fact alpha.', 'person:owner')
         RETURNING line_id"
    );
    let line_b: i64 = q1!(
        c,
        "INSERT INTO memory.lines (agent_id, page_slug, at, grade, text, who)
         VALUES ('*', 'batch-room', current_date, 'owner', 'Fact beta.', 'person:owner')
         RETURNING line_id"
    );
    let conv_a = open_conv(&c, "a", "app").await;
    let conv_b = open_conv(&c, "b", "app").await;
    let (turn_a, _, _) = insert_turn_msg(
        &c,
        conv_a,
        "a",
        "running",
        "a:batch_dl",
        Some("person:owner"),
        &format!("Forget line:{line_a} and line:{line_b}."),
    )
    .await;
    let (turn_b, _, _) = insert_turn_msg(
        &c,
        conv_b,
        "b",
        "running",
        "b:batch_dl",
        Some("person:owner"),
        &format!("Forget line:{line_b}."),
    )
    .await;

    let m1_turn = Uuid::new_v4();
    ex!(
        c,
        "INSERT INTO talk.turns (turn_id, agent_id, conversation_id, state, model, reasoning_effort)
         VALUES ($1, 'a', $2, 'complete', 'test-model', 'medium')",
        m1_turn,
        conv_a
    );
    let m1_body = serde_json::json!({
        "hits": [{"ref": format!("line:{line_a}"), "kind": "line", "excerpt": "Fact alpha."}]
    })
    .to_string();
    ex!(
        c,
        "INSERT INTO talk.messages (uid, source, agent_id, session_id, conversation_id, turn_id, role, scope, content, content_sha256, ts, tool_call_id, tool_name)
         VALUES ('batch:m1', 'agent', 'a', $1, $1, $2, 'tool', 'agent', $3, encode(sha256(convert_to($3, 'UTF8')), 'hex'), now(), 'call_b1', 'search')",
        conv_a.to_string(),
        m1_turn,
        m1_body
    );

    c.batch_execute(
        "CREATE FUNCTION public.pause_batch_forget_update() RETURNS trigger
         LANGUAGE plpgsql AS $$
         BEGIN
             IF NEW.uid = 'batch:m1' THEN
                 PERFORM pg_advisory_lock_shared(91776);
                 PERFORM pg_advisory_unlock_shared(91776);
             END IF;
             RETURN NEW;
         END $$;
         CREATE TRIGGER trg_pause_batch_forget_update
             AFTER UPDATE ON talk.messages
             FOR EACH ROW EXECUTE FUNCTION public.pause_batch_forget_update();",
    )
    .await
    .unwrap();

    // Hold the gate so A pauses after forgetting line_a (and holding the scrub advisory lock)
    // before advancing to line_b; B meanwhile tries to forget line_b.
    gate.execute("SELECT pg_advisory_lock($1)", &[&PAUSE_KEY])
        .await
        .unwrap();

    let s_a = s.clone();
    let refs_a = vec![TargetRef::Line(line_a), TargetRef::Line(line_b)];
    let task_a = tokio::spawn(async move {
        forget::run(&s_a, None, &AgentId::new("a"), turn_a, &refs_a, Scope::Item).await
    });

    let wait_for_lock = async |want: i64| {
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(5);
        loop {
            let waiting: i64 = q1!(
                c,
                "SELECT count(*)::bigint FROM pg_stat_activity
                 WHERE datname = current_database() AND wait_event_type = 'Lock'"
            );
            if waiting >= want {
                return;
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "timed out waiting for {want} lock waiter(s), saw {waiting}"
            );
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
    };
    wait_for_lock(1).await;

    let s_b = s.clone();
    let refs_b = vec![TargetRef::Line(line_b)];
    let task_b = tokio::spawn(async move {
        forget::run(&s_b, None, &AgentId::new("b"), turn_b, &refs_b, Scope::Item).await
    });
    wait_for_lock(2).await;

    gate.execute("SELECT pg_advisory_unlock($1)", &[&PAUSE_KEY])
        .await
        .unwrap();

    let (res_a, res_b) = tokio::time::timeout(std::time::Duration::from_secs(10), async {
        tokio::join!(task_a, task_b)
    })
    .await
    .expect("concurrent batch forgets timed out");
    let out_a = res_a.unwrap().expect("batch forget A failed");
    let out_b = res_b.unwrap().expect("single forget B failed");
    assert_eq!(
        out_a.forgotten,
        vec![format!("line:{line_a}"), format!("line:{line_b}")]
    );
    assert_eq!(out_b.already_forgotten, vec![format!("line:{line_b}")]);
    assert_eq!(
        cnt!(
            c,
            "memory.lines WHERE line_id = ANY($1)",
            vec![line_a, line_b]
        ),
        0
    );
}

/// An appraisal locks the messages it read before the agent's bond, and a forgotten message locks that bond (lina#179).
#[tokio::test]
async fn forget_of_two_messages_takes_no_bond_lock_while_it_waits_for_a_message() {
    let db = db_init("forget_bond_lock", &["a"]);
    db.world_on();
    let c = owner(&db).await;
    let s = store(&db, 2).await;
    let agent = AgentId::new("a");
    let conv = open_conv(&c, "a", "app").await;
    let said = async |state: &str, uid: &str, words: &str| {
        insert_turn_msg(&c, conv, "a", state, uid, Some("person:owner"), words).await
    };
    said("complete", "a:first", "You never listen.").await;
    let (_, second, _) = said("complete", "a:second", "Not once.").await;
    let refs = ["a:first", "a:second"].map(|uid| TargetRef::Message(uid.into()));
    let names = refs.each_ref().map(TargetRef::display);
    let order = format!("Forget {}.", names.join(" and "));
    let (turn, _, _) = said("running", "a:order", &order).await;
    let at = chrono::DateTime::<chrono::Utc>::from(std::time::SystemTime::now());
    let mut felt = BondEventInput::deriver_reading(EventKind::RoughWords, "e", at.date_naive(), at);
    felt.about_phrase = Some("a sharp word".to_owned());
    s.scoped(&agent, async |tx| {
        Ok(affection::apply(tx, &felt).await.unwrap())
    })
    .await
    .unwrap();

    let forgetting = s
        .scoped(&agent, async |tx| {
            // What an appraisal does when it commits, with the forget between its two locks.
            tx.execute(
                "SELECT FROM talk.messages WHERE message_id = $1 FOR SHARE",
                &[&second],
            )
            .await?;
            let (s, agent, refs) = (s.clone(), agent.clone(), refs.clone());
            let task = tokio::spawn(async move {
                forget::run(&s, None, &agent, turn, &refs, Scope::Item).await
            });
            let waits = async {
                while cnt!(c, "pg_stat_activity WHERE datname = current_database() AND wait_event_type = 'Lock'") == 0 {
                    tokio::task::yield_now().await;
                }
            };
            tokio::time::timeout(std::time::Duration::from_secs(10), waits)
                .await
                .expect("the forget waits for the second message");
            tx.batch_execute("SET LOCAL lock_timeout = '500ms'").await?;
            bonds::lock_pair(tx, OWNER_PERSON_ID).await?;
            Ok(task)
        })
        .await
        .expect("the appraisal gets the bond lock");
    let out = forgetting.await.unwrap().unwrap();
    assert_eq!(out.forgotten, names);
}

/// Two lines and two rules, each resting on its own message, and agent a's complete turn that may read them.
struct Readable {
    _db: crate::support::Database,
    c: Client,
    s: Store,
    conv: Uuid,
    turn: Uuid,
    lines: [i64; 2],
    rules: [RuleReceipt; 2],
}

impl Readable {
    async fn new(name: &str) -> Self {
        let db = db_init(name, &["a"]);
        let c = owner(&db).await;
        let s = store(&db, 2).await;
        let conv = open_conv(&c, "a", "app").await;
        let said = async |uid: &str| {
            insert_turn_msg(
                &c,
                conv,
                "a",
                "complete",
                uid,
                Some("person:owner"),
                "Use tables.",
            )
            .await
        };
        let (turn, first, _) = said("a:m1").await;
        let (_, second, _) = said("a:m2").await;
        said("a:m3").await;
        said("a:m4").await;
        ex!(
            c,
            "UPDATE talk.messages SET session_id = 's', grade = 'owner'"
        );
        let mut lines = [0; 2];
        for (line, message) in lines.iter_mut().zip([first, second]) {
            *line = q1!(
                c,
                "INSERT INTO memory.lines (agent_id, at, grade, text, who)
                 VALUES ('*', current_date, 'agent', 'Tables help.', 'person:owner') RETURNING line_id"
            );
            ex!(
                c,
                "INSERT INTO memory.line_sources (line_id, message_id, agent_id) VALUES ($1, $2, 'a')",
                *line,
                message
            );
        }
        let rules = [(); 2].map(|()| RuleReceipt {
            rule_id: Uuid::new_v4(),
            version: 1,
            words: "Use tables.".into(),
        });
        for (rule, uid) in rules.iter().zip(["a:m3", "a:m4"]) {
            sc!(&s, "a", |tx| {
                tx.execute(
                    "SELECT memory.record_standing_rule($1, $2, 'conduct', 'all', '*', NULL, 'Use tables.')",
                    &[&rule.rule_id, &uid],
                )
                .await?;
                Ok(())
            });
        }
        Self {
            _db: db,
            c,
            s,
            conv,
            turn,
            lines,
            rules,
        }
    }

    async fn read_lines(&self) -> Result<(), StoreError> {
        self.s
            .scoped(&AgentId::new("a"), async |tx| {
                reads::record_lines(tx, Target::Turn(self.turn), "search", &self.lines).await
            })
            .await
    }

    async fn read_rules(&self) -> Result<(), StoreError> {
        self.s
            .scoped(&AgentId::new("a"), async |tx| {
                reads::record_rules(tx, Target::Turn(self.turn), &self.rules).await
            })
            .await
    }

    async fn forget(&self, refs: &[TargetRef]) -> Result<Vec<String>, ForgetError> {
        let names: Vec<_> = refs.iter().map(TargetRef::display).collect();
        let (turn, _, _) = insert_turn_msg(
            &self.c,
            self.conv,
            "a",
            "running",
            "a:order",
            Some("person:owner"),
            &format!("Forget {}.", names.join(" and ")),
        )
        .await;
        let out = forget::run(&self.s, None, &AgentId::new("a"), turn, refs, Scope::Item).await?;
        assert_eq!(out.forgotten, names);
        Ok(out.forgotten)
    }

    /// Runs `first` until it stops at the trigger `held_at` (its name and event), then `second` until it waits for `first`, then lets both end.
    async fn meet<A, B>(
        &self,
        held_at: &str,
        first: impl Future<Output = A>,
        second: impl Future<Output = B>,
    ) -> (A, B) {
        let gate = owner(&self._db).await;
        batch!(
            gate,
            &format!(
                "CREATE FUNCTION memory.hold() RETURNS trigger LANGUAGE plpgsql AS $$
                     BEGIN PERFORM pg_advisory_xact_lock_shared(1924); RETURN NEW; END $$;
                 CREATE TRIGGER {held_at} FOR EACH ROW EXECUTE FUNCTION memory.hold();
                 SELECT pg_advisory_lock(1924);"
            )
        );
        let until = async |what: &str, q: &str| {
            tokio::time::timeout(std::time::Duration::from_secs(30), async {
                while !gate.query_one(q, &[]).await.unwrap().get::<_, bool>(0) {
                    tokio::task::yield_now().await;
                }
            })
            .await
            .unwrap_or_else(|_| panic!("timed out: {what}"));
        };
        let second = async {
            until(
                "the first reaches the hold",
                "SELECT EXISTS (SELECT FROM pg_stat_activity AS first
                 WHERE pg_backend_pid() = ANY (pg_blocking_pids(first.pid)))",
            )
            .await;
            let waits = until(
                "the second waits for the first",
                "SELECT EXISTS (SELECT FROM pg_stat_activity AS second, unnest(pg_blocking_pids(second.pid)) AS first (pid)
                 WHERE pg_backend_pid() = ANY (pg_blocking_pids(first.pid)))",
            );
            tokio::pin!(second);
            tokio::select! {
                _ = &mut second => panic!("the second did not wait for the first"),
                () = waits => {}
            }
            batch!(gate, "SELECT pg_advisory_unlock(1924)");
            second.await
        };
        tokio::join!(first, second)
    }
}

/// By name this fires after the foreign key triggers and before the check after the insert.
const READ_RECORDED: &str = "c_hold AFTER INSERT ON memory.reads";

#[tokio::test]
async fn forgetting_a_line_and_its_message_while_a_turn_records_reading_it_does_not_deadlock() {
    let r = Readable::new("forget_read_line").await;
    let refs = [
        TargetRef::Line(r.lines[0]),
        TargetRef::Message("a:m1".into()),
        TargetRef::Message("a:m2".into()),
    ];
    let (read, forgotten) = r.meet(READ_RECORDED, r.read_lines(), r.forget(&refs)).await;
    read.unwrap();
    forgotten.unwrap();
    assert_eq!(cnt!(r.c, "memory.reads"), 0);
}

#[tokio::test]
async fn forgetting_a_rule_and_its_message_while_a_turn_records_reading_it_does_not_deadlock() {
    let r = Readable::new("forget_read_rule").await;
    let refs = [
        TargetRef::Rule(r.rules[0].rule_id),
        TargetRef::Message("a:m3".into()),
        TargetRef::Message("a:m4".into()),
    ];
    let (read, forgotten) = r.meet(READ_RECORDED, r.read_rules(), r.forget(&refs)).await;
    read.unwrap();
    forgotten.unwrap();
    assert_eq!(cnt!(r.c, "memory.reads"), 0);
}

#[tokio::test]
async fn a_read_that_waits_for_a_forget_of_its_message_is_refused() {
    let r = Readable::new("forget_then_read_line").await;
    let (forgotten, read) = r
        .meet(
            "c_hold AFTER UPDATE ON talk.messages",
            r.forget(&[TargetRef::Message("a:m2".into())]),
            r.read_lines(),
        )
        .await;
    forgotten.unwrap();
    assert_refused(&r, read).await;
}

#[tokio::test]
async fn a_read_that_waits_for_a_forget_of_its_rule_is_refused() {
    let r = Readable::new("forget_then_read_rule").await;
    let (forgotten, read) = r
        .meet(
            "c_hold AFTER UPDATE ON memory.standing_rules",
            r.forget(&[TargetRef::Rule(r.rules[0].rule_id)]),
            r.read_rules(),
        )
        .await;
    forgotten.unwrap();
    assert_refused(&r, read).await;
}

#[tokio::test]
async fn an_edit_of_a_running_turns_message_while_the_turn_records_reading_it_does_not_deadlock() {
    let r = Readable::new("edit_read_line").await;
    let model = crate::magpie::Magpie::start(vec![]);
    let core = crate::server::Core::start(&r._db, &model);
    // After the start of the core, which ends the turns it finds running.
    ex!(
        r.c,
        "UPDATE talk.turns SET state = 'running' WHERE turn_id = $1",
        r.turn
    );
    let edit = lina_core::http_client::builder()
        .no_proxy()
        .default_headers(crate::support::client_headers("web"))
        .build()
        .unwrap()
        .post(format!("{}/a/talk/messages/a:m1/edit/hold", core.agents))
        .header("x-lina-token", crate::server::TOKEN)
        .json(&serde_json::json!({}))
        .send();
    // By name this fires after lock_read_sources, with the messages locked and no foreign key checked yet.
    let (read, edit) = r
        .meet("m_hold BEFORE INSERT ON memory.reads", r.read_lines(), edit)
        .await;
    read.unwrap();
    assert_eq!(edit.unwrap().status(), 409);
    assert_eq!(cnt!(r.c, "memory.reads"), 2);
}

async fn assert_refused(r: &Readable, read: Result<(), StoreError>) {
    let Err(StoreError::Postgres(error)) = read else {
        panic!("the read was not refused: {read:?}");
    };
    assert_eq!(
        error.code(),
        Some(&SqlState::INSUFFICIENT_PRIVILEGE),
        "{error:?}"
    );
    assert_eq!(cnt!(r.c, "memory.reads"), 0);
}

#[tokio::test]
async fn forget_batch_rejects_an_absent_or_private_target_without_disclosing_which() {
    let db = db_init("batch_private", &["a", "b"]);
    let c = owner(&db).await;
    let s = store(&db, 1).await;
    let source = crate::turn_extraction::seed_report(&c, "Acme sent crates.").await;
    let span: i64 = q1!(c, "SELECT memory.add_span($1,0,16)", source);
    let conv: Uuid = q1!(
        c,
        "SELECT conversation_id FROM talk.conversations WHERE agent_id='a'"
    );
    let other = open_conv(&c, "b", "app").await;
    insert_turn_msg(
        &c,
        other,
        "b",
        "complete",
        "b:private",
        Some("person:other"),
        "Private note",
    )
    .await;
    let (turn, _, _) = insert_turn_msg(
        &c,
        conv,
        "a",
        "running",
        "a:batch",
        Some("person:owner"),
        &format!("Forget source:{source} span:{span} msg:b:private msg:b:absent."),
    )
    .await;
    let mut refusals = Vec::new();
    for uid in ["b:private", "b:absent"] {
        let refs = [
            TargetRef::Span(span),
            TargetRef::Source(source),
            TargetRef::Message(uid.into()),
        ];
        let Err(ForgetError::Refused { message, clarify }) =
            forget::run(&s, None, &AgentId::new("a"), turn, &refs, Scope::Item).await
        else {
            panic!("expected refusal")
        };
        assert!(!message.contains("Private note") && !message.contains("person:other"));
        refusals.push((message.replace(uid, "target"), clarify));
        assert_eq!(cnt!(c, "memory.sources WHERE source_id=$1", source), 1);
        assert_eq!(cnt!(c, "memory.spans WHERE span_id=$1", span), 1);
        assert_eq!(
            cnt!(
                c,
                "talk.messages WHERE uid='b:private' AND content='Private note' AND forgotten_at IS NULL"
            ),
            1
        );
        assert_eq!(cnt!(c, "memory.forgotten"), 0);
        assert_eq!(cnt!(c, "memory.pending_repo_purges"), 0);
    }
    assert_eq!(refusals[0], refusals[1]);
}

#[tokio::test]
async fn forget_batch_refusal_rolls_back_earlier_deletions() {
    let db = db_init("forget_batch_rollback", &["a"]);
    let c = owner(&db).await;
    let s = store(&db, 1).await;
    let conv = open_conv(&c, "a", "app").await;

    let line_valid: i64 = q1!(
        c,
        "INSERT INTO memory.lines (agent_id, at, grade, text, who)
         VALUES ('*', current_date, 'owner', 'Valid line that must survive rollback.', 'person:owner')
         RETURNING line_id"
    );
    let missing_id: i64 = line_valid + 99_999;

    let (turn_id, _, _) = insert_turn_msg(
        &c,
        conv,
        "a",
        "running",
        "a:batch-1",
        Some("person:owner"),
        &format!("Forget line:{line_valid} and line:{missing_id}"),
    )
    .await;

    let res = forget::run(
        &s,
        None,
        &AgentId::new("a"),
        turn_id,
        &[TargetRef::Line(line_valid), TargetRef::Line(missing_id)],
        Scope::Item,
    )
    .await;
    ok!(
        matches!(res, Err(ForgetError::Refused { .. })),
        "expected Refused, got {res:?}"
    );

    let state: String = q1!(
        c,
        "SELECT state FROM memory.lines WHERE line_id = $1",
        line_valid
    );
    eq!(
        state,
        "current",
        "earlier target must remain current after later refusal"
    );
    eq!(
        cnt!(c, "memory.forgotten"),
        0,
        "refused batch must not commit any forget ledger rows"
    );
    eq!(
        cnt!(c, "memory.pending_repo_purges"),
        0,
        "refused batch must not enqueue any repo purges"
    );
}

#[tokio::test]
async fn a_page_changed_after_the_read_aborts_the_entire_forget_commit() {
    let root = tmp_dir("forget_concurrent_edit");
    let forge = repository(&root);
    let files = [
        ("one.md".to_owned(), b"first".to_vec()),
        ("two.md".to_owned(), b"old".to_vec()),
    ];
    let by = Author::core();
    forge
        .commit(BRAIN, Change::Write(&files), &by, "Seed")
        .await
        .unwrap();
    let edited = [("two.md".to_owned(), b"changed".to_vec())];
    let head = forge
        .commit(BRAIN, Change::Write(&edited), &by, "Edit")
        .await
        .unwrap();
    let removal = forge
        .commit(BRAIN, Change::RemoveExact(&files), &by, "Forget")
        .await;
    assert!(matches!(
        removal,
        Err(lina_core::forge::ForgeError::Stale(Some(_)))
    ));
    assert_eq!(forge.head(BRAIN).await.unwrap(), Some(head));
    assert_eq!(forge.read(BRAIN, None, "one.md").await.unwrap(), b"first");
    assert_eq!(forge.read(BRAIN, None, "two.md").await.unwrap(), b"changed");
    forge
        .commit(BRAIN, Change::RemoveExact(&edited), &by, "Retry")
        .await
        .unwrap();
    assert!(matches!(
        forge.read(BRAIN, None, "two.md").await,
        Err(lina_core::forge::ForgeError::Missing)
    ));
    assert_eq!(forge.read(BRAIN, None, "one.md").await.unwrap(), b"first");
}

#[tokio::test]
async fn forget_repo_failure_persists_pending_purge_and_retries() {
    let db = db_init("forget_repo_retry", &["a"]);
    let c = owner(&db).await;
    let s = store(&db, 1).await;
    let root = tmp_dir("forget_repo_retry");
    let forge = repository(&root);
    let conv = open_conv(&c, "a", "app").await;

    let page_body = b"---\ntype: person\ntitle: Secret Retry\nperson: owner\n---\n\nTemporary note.\n\n---\n\n## Timeline\n- 2026-11-01 | Secret retry fact\n".to_vec();
    forge
        .commit(
            BRAIN,
            Change::Write(&[("people/secret-retry.md".into(), page_body)]),
            &Author::core(),
            "Seed secret retry page",
        )
        .await
        .unwrap();
    pages::sync(&s, &forge).await.unwrap();

    let (purge_turn, _, _) = insert_turn_msg(
        &c,
        conv,
        "a",
        "running",
        "a:retry-1",
        Some("person:owner"),
        "Delete page:secret-retry and all its history.",
    )
    .await;

    // Make the bare Brain repository unreachable so the initial repo purge fails.
    let live_repo = root.join("brain.git");
    let offline_repo = root.join("brain.git.offline");
    std::fs::rename(&live_repo, &offline_repo).unwrap();

    let first = forget::run(
        &s,
        Some(&forge),
        &AgentId::new("a"),
        purge_turn,
        &[TargetRef::Page("secret-retry".into())],
        Scope::PageAndHistory,
    )
    .await;
    ok!(
        matches!(first, Err(ForgetError::Repo(_))),
        "repo failure must not claim success, got {first:?}"
    );
    eq!(
        cnt!(c, "memory.pending_repo_purges"),
        1,
        "failed repo purge must remain queued for retry"
    );

    // Restore repository reachability and retry the forget call.
    std::fs::rename(&offline_repo, &live_repo).unwrap();
    let retry = forget::run(
        &s,
        Some(&forge),
        &AgentId::new("a"),
        purge_turn,
        &[TargetRef::Page("secret-retry".into())],
        Scope::PageAndHistory,
    )
    .await
    .unwrap();
    eq!(
        retry.already_forgotten,
        vec!["page:secret-retry".to_owned()]
    );
    eq!(
        cnt!(c, "memory.pending_repo_purges"),
        0,
        "pending purge must clear once retry succeeds"
    );

    let log_secret = git_cfg(
        &root,
        &[],
        &[
            "--git-dir=brain.git",
            "log",
            "--all",
            "--",
            "people/secret-retry.md",
        ],
    );
    eq!(
        log_secret,
        "",
        "retry must purge the page from all reachable Git history"
    );
}

#[tokio::test]
async fn forget_in_file_line_matches_complete_timeline_entries_including_multiline() {
    let db = db_init("forget_in_file_exact", &["a"]);
    let c = owner(&db).await;
    let s = store(&db, 1).await;
    let root = tmp_dir("forget_in_file_exact");
    let forge = repository(&root);
    let conv = open_conv(&c, "a", "app").await;

    let page_body = b"---\ntype: person\ntitle: Bees\nperson: owner\n---\n\nNotes about bees.\n\n---\n\n## Timeline\n- 2026-11-01 | Keeps bees.\n- 2026-11-02 | Keeps bees. Also keeps hens.\n- 2026-11-03 | Keeps bees\n  on the roof.\n- 2026-11-04 | Likes tea.\n".to_vec();
    forge
        .commit(
            BRAIN,
            Change::Write(&[("people/bees.md".into(), page_body)]),
            &Author::core(),
            "Seed bees page",
        )
        .await
        .unwrap();
    pages::sync(&s, &forge).await.unwrap();

    let line_short: i64 = q1!(
        c,
        "SELECT line_id FROM memory.lines WHERE page_slug = 'bees' AND text = 'Keeps bees.'"
    );
    let line_multi: i64 = q1!(
        c,
        "SELECT line_id FROM memory.lines WHERE page_slug = 'bees' AND text = 'Keeps bees on the roof.'"
    );

    let (t1, _, _) = insert_turn_msg(
        &c,
        conv,
        "a",
        "running",
        "a:bees-1",
        Some("person:owner"),
        &format!("Forget line:{line_short}"),
    )
    .await;
    forget::run(
        &s,
        Some(&forge),
        &AgentId::new("a"),
        t1,
        &[TargetRef::Line(line_short)],
        Scope::Item,
    )
    .await
    .unwrap();
    ex!(
        c,
        "UPDATE talk.turns SET state = 'complete' WHERE turn_id = $1",
        t1
    );

    let after_short =
        String::from_utf8(forge.read(BRAIN, None, "people/bees.md").await.unwrap()).unwrap();
    ok!(!after_short.contains("- 2026-11-01 | Keeps bees."));
    ok!(after_short.contains("- 2026-11-02 | Keeps bees. Also keeps hens."));
    ok!(after_short.contains("- 2026-11-03 | Keeps bees\n  on the roof."));
    ok!(after_short.contains("- 2026-11-04 | Likes tea."));

    let (t2, _, _) = insert_turn_msg(
        &c,
        conv,
        "a",
        "running",
        "a:bees-2",
        Some("person:owner"),
        &format!("Forget line:{line_multi}"),
    )
    .await;
    forget::run(
        &s,
        Some(&forge),
        &AgentId::new("a"),
        t2,
        &[TargetRef::Line(line_multi)],
        Scope::Item,
    )
    .await
    .unwrap();

    let after_multi =
        String::from_utf8(forge.read(BRAIN, None, "people/bees.md").await.unwrap()).unwrap();
    ok!(!after_multi.contains("2026-11-03"));
    ok!(!after_multi.contains("on the roof."));
    ok!(after_multi.contains("- 2026-11-02 | Keeps bees. Also keeps hens."));
    ok!(after_multi.contains("- 2026-11-04 | Likes tea."));
}

#[tokio::test]
async fn forget_in_file_line_suppression_is_scoped_to_originating_page() {
    let db = db_init("forget_in_file_scoped", &["a"]);
    let c = owner(&db).await;
    let s = store(&db, 1).await;
    let root = tmp_dir("forget_in_file_scoped");
    let forge = repository(&root);
    let conv = open_conv(&c, "a", "app").await;

    let page_a = b"---\ntype: person\ntitle: Page A\nperson: owner\n---\n\nNotes A.\n\n---\n\n## Timeline\n- 2026-11-01 | Keeps bees.\n".to_vec();
    let page_b = b"---\ntype: person\ntitle: Page B\nperson: owner\n---\n\nNotes B.\n\n---\n\n## Timeline\n- 2026-11-01 | Keeps bees.\n".to_vec();
    forge
        .commit(
            BRAIN,
            Change::Write(&[
                ("people/page-a.md".into(), page_a.clone()),
                ("people/page-b.md".into(), page_b),
            ]),
            &Author::core(),
            "Seed two pages with identical unsourced bullet",
        )
        .await
        .unwrap();
    pages::sync(&s, &forge).await.unwrap();

    let line_a: i64 = q1!(
        c,
        "SELECT line_id FROM memory.lines WHERE page_slug = 'page-a' AND text = 'Keeps bees.'"
    );
    let (turn_id, _, _) = insert_turn_msg(
        &c,
        conv,
        "a",
        "running",
        "a:scoped-1",
        Some("person:owner"),
        &format!("Forget line:{line_a}"),
    )
    .await;
    forget::run(
        &s,
        Some(&forge),
        &AgentId::new("a"),
        turn_id,
        &[TargetRef::Line(line_a)],
        Scope::Item,
    )
    .await
    .unwrap();

    // Re-adding the forgotten bullet to page-a must stay suppressed on page-a,
    // while page-b's independent identical bullet survives pages::sync untouched.
    forge
        .commit(
            BRAIN,
            Change::Write(&[("people/page-a.md".into(), page_a)]),
            &Author::core(),
            "Re-add forgotten bullet to page-a",
        )
        .await
        .unwrap();
    pages::sync(&s, &forge).await.unwrap();

    eq!(
        cnt!(
            c,
            "memory.lines WHERE page_slug = 'page-a' AND text = 'Keeps bees.'"
        ),
        0,
        "forgotten bullet must stay suppressed on its originating page"
    );
    eq!(
        cnt!(
            c,
            "memory.lines WHERE page_slug = 'page-b' AND text = 'Keeps bees.'"
        ),
        1,
        "unrelated page with identical bullet text must survive sync untouched"
    );
}

#[tokio::test]
async fn forget_page_history_rewrites_annotated_tags() {
    let db = db_init("forget_annotated_tag", &["a"]);
    let c = owner(&db).await;
    let s = store(&db, 1).await;
    let root = tmp_dir("forget_annotated_tag");
    let forge = repository(&root);
    let conv = open_conv(&c, "a", "app").await;

    let keep = b"---\ntype: person\ntitle: Keep\nperson: owner\n---\n\nKeep me.\n\n---\n\n## Timeline\n- 2026-11-01 | Safe fact.\n".to_vec();
    let secret = b"---\ntype: person\ntitle: Tagged Secret\nperson: owner\n---\n\nRemove me.\n\n---\n\n## Timeline\n- 2026-11-01 | Secret tagged fact.\n".to_vec();
    forge
        .commit(
            BRAIN,
            Change::Write(&[
                ("people/keep.md".into(), keep),
                ("people/tagged-secret.md".into(), secret),
            ]),
            &Author::core(),
            "Seed tagged secret page",
        )
        .await
        .unwrap();

    git_cfg(
        &root,
        &[
            ("GIT_COMMITTER_NAME", "Owner"),
            ("GIT_COMMITTER_EMAIL", "owner@localhost"),
        ],
        &[
            "--git-dir=brain.git",
            "tag",
            "-a",
            "v1",
            "-m",
            "release v1",
            "HEAD",
        ],
    );
    let old_tag_commit = git_cfg(
        &root,
        &[],
        &["--git-dir=brain.git", "rev-parse", "v1^{commit}"],
    );

    pages::sync(&s, &forge).await.unwrap();

    let (turn_id, _, _) = insert_turn_msg(
        &c,
        conv,
        "a",
        "running",
        "a:tag-1",
        Some("person:owner"),
        "Delete page:tagged-secret and all its history.",
    )
    .await;
    forget::run(
        &s,
        Some(&forge),
        &AgentId::new("a"),
        turn_id,
        &[TargetRef::Page("tagged-secret".into())],
        Scope::PageAndHistory,
    )
    .await
    .unwrap();

    let log_secret = git_cfg(
        &root,
        &[],
        &[
            "--git-dir=brain.git",
            "log",
            "--all",
            "--",
            "people/tagged-secret.md",
        ],
    );
    eq!(
        log_secret,
        "",
        "purged page must not remain reachable via annotated tags or branches"
    );

    let tag_type = git_cfg(&root, &[], &["--git-dir=brain.git", "cat-file", "-t", "v1"]);
    eq!(
        tag_type,
        "tag",
        "annotated tag must remain an annotated tag"
    );

    let new_tag_commit = git_cfg(
        &root,
        &[],
        &["--git-dir=brain.git", "rev-parse", "v1^{commit}"],
    );
    ok!(
        new_tag_commit != old_tag_commit,
        "annotated tag must point at the rewritten commit"
    );
    let tree_files = git_cfg(
        &root,
        &[],
        &[
            "--git-dir=brain.git",
            "ls-tree",
            "-r",
            "--name-only",
            "v1^{commit}",
        ],
    );
    ok!(tree_files.contains("people/keep.md"));
    ok!(!tree_files.contains("people/tagged-secret.md"));
}

#[tokio::test]
async fn forget_indexes_unindexed_edits_on_other_pages_before_advancing_mark() {
    let db = db_init("forget_index_mark", &["a"]);
    let c = owner(&db).await;
    let s = store(&db, 1).await;
    let root = tmp_dir("forget_index_mark");
    let forge = repository(&root);
    let conv = open_conv(&c, "a", "app").await;

    let page_one = b"---\ntype: person\ntitle: Page One\nperson: owner\n---\n\nOne.\n\n---\n\n## Timeline\n- 2026-11-01 | Secret one.\n".to_vec();
    let page_two_v1 = b"---\ntype: person\ntitle: Page Two\nperson: owner\n---\n\nTwo.\n\n---\n\n## Timeline\n- 2026-11-01 | Original two.\n".to_vec();
    forge
        .commit(
            BRAIN,
            Change::Write(&[
                ("people/page-one.md".into(), page_one),
                ("people/page-two.md".into(), page_two_v1),
            ]),
            &Author::core(),
            "Seed page-one and page-two",
        )
        .await
        .unwrap();
    pages::sync(&s, &forge).await.unwrap();

    // Commit an unrelated edit to page-two directly in Brain without running pages::sync yet.
    let page_two_v2 = b"---\ntype: person\ntitle: Page Two\nperson: owner\n---\n\nTwo.\n\n---\n\n## Timeline\n- 2026-11-01 | Original two.\n- 2026-11-02 | Fresh edit two.\n".to_vec();
    forge
        .commit(
            BRAIN,
            Change::Write(&[("people/page-two.md".into(), page_two_v2)]),
            &Author::core(),
            "Owner edits page-two before forget",
        )
        .await
        .unwrap();

    let line_one: i64 = q1!(
        c,
        "SELECT line_id FROM memory.lines WHERE page_slug = 'page-one' AND text = 'Secret one.'"
    );
    let (turn_id, _, _) = insert_turn_msg(
        &c,
        conv,
        "a",
        "running",
        "a:mark-1",
        Some("person:owner"),
        &format!("Forget line:{line_one}"),
    )
    .await;
    forget::run(
        &s,
        Some(&forge),
        &AgentId::new("a"),
        turn_id,
        &[TargetRef::Line(line_one)],
        Scope::Item,
    )
    .await
    .unwrap();
    pages::sync(&s, &forge).await.unwrap();

    eq!(
        cnt!(
            c,
            "memory.lines WHERE page_slug = 'page-one' AND text = 'Secret one.'"
        ),
        0
    );
    eq!(
        cnt!(
            c,
            "memory.lines WHERE page_slug = 'page-two' AND text = 'Fresh edit two.'"
        ),
        1,
        "unrelated Brain edits committed before forget must be indexed, not skipped by mark"
    );
}

#[tokio::test]
async fn forget_message_backed_brain_bullet_is_not_recreated_on_later_sync() {
    let db = db_init("forget_msg_backed_bullet", &["a"]);
    let c = owner(&db).await;
    let s = store(&db, 1).await;
    let root = tmp_dir("forget_msg_backed_bullet");
    let forge = repository(&root);
    let conv = open_conv(&c, "a", "app").await;

    let _ = insert_turn_msg(
        &c,
        conv,
        "a",
        "complete",
        "a:src-msg",
        Some("person:owner"),
        "I keep secret bees.",
    )
    .await;

    let sourced = b"---\ntype: person\ntitle: Sourced\nperson: owner\n---\n\nSourced page.\n\n---\n\n## Timeline\n- 2026-11-01 | owner | msg:a:src-msg | Keeps secret bees.\n".to_vec();
    let other_v1 = b"---\ntype: person\ntitle: Other\nperson: owner\n---\n\nOther page.\n\n---\n\n## Timeline\n- 2026-11-01 | Safe fact.\n".to_vec();
    forge
        .commit(
            BRAIN,
            Change::Write(&[
                ("people/sourced.md".into(), sourced),
                ("people/other.md".into(), other_v1),
            ]),
            &Author::core(),
            "Seed sourced bullet and unrelated page",
        )
        .await
        .unwrap();
    pages::sync(&s, &forge).await.unwrap();
    eq!(
        cnt!(
            c,
            "memory.lines WHERE page_slug = 'sourced' AND text = 'Keeps secret bees.'"
        ),
        1
    );

    let (turn_id, _, _) = insert_turn_msg(
        &c,
        conv,
        "a",
        "running",
        "a:forget-src",
        Some("person:owner"),
        "Forget msg:a:src-msg",
    )
    .await;
    forget::run(
        &s,
        Some(&forge),
        &AgentId::new("a"),
        turn_id,
        &[TargetRef::Message("a:src-msg".into())],
        Scope::Item,
    )
    .await
    .unwrap();
    eq!(
        cnt!(
            c,
            "memory.lines WHERE page_slug = 'sourced' AND text = 'Keeps secret bees.'"
        ),
        0,
        "forgetting the cited message must delete the dependent in-file line"
    );

    // Commit an unrelated edit to another Brain page and sync: the forgotten-message-backed bullet
    // must NOT be recreated as an unsourced line.
    let other_v2 = b"---\ntype: person\ntitle: Other\nperson: owner\n---\n\nOther page.\n\n---\n\n## Timeline\n- 2026-11-01 | Safe fact.\n- 2026-11-02 | Another safe fact.\n".to_vec();
    forge
        .commit(
            BRAIN,
            Change::Write(&[("people/other.md".into(), other_v2)]),
            &Author::core(),
            "Unrelated edit to other page",
        )
        .await
        .unwrap();
    pages::sync(&s, &forge).await.unwrap();

    eq!(
        cnt!(
            c,
            "memory.lines WHERE page_slug = 'sourced' AND text = 'Keeps secret bees.'"
        ),
        0,
        "subsequent sync must not recreate a bullet whose cited message was forgotten"
    );
    eq!(
        cnt!(
            c,
            "memory.lines WHERE page_slug = 'other' AND text = 'Another safe fact.'"
        ),
        1
    );
}

#[tokio::test]
async fn forget_page_history_upgrades_prior_item_only_page_forget() {
    let db = db_init("forget_page_upgrade", &["a"]);
    let c = owner(&db).await;
    let s = store(&db, 1).await;
    let root = tmp_dir("forget_page_upgrade");
    let forge = repository(&root);
    let conv = open_conv(&c, "a", "app").await;

    let keep =
        b"---\ntype: person\ntitle: Keep After Upgrade\nperson: owner\n---\n\nKeep.\n".to_vec();
    let target =
        b"---\ntype: person\ntitle: Upgrade Me\nperson: owner\n---\n\nSecret page.\n".to_vec();
    forge
        .commit(
            BRAIN,
            Change::Write(&[
                ("people/keep-after-upgrade.md".into(), keep),
                ("people/upgrade-me.md".into(), target),
            ]),
            &Author::core(),
            "Seed page for item then history forget",
        )
        .await
        .unwrap();
    pages::sync(&s, &forge).await.unwrap();

    // 1. Item-only page deletion removes the page from DB and HEAD while leaving Git history intact.
    let (t1, _, _) = insert_turn_msg(
        &c,
        conv,
        "a",
        "running",
        "a:upg-1",
        Some("person:owner"),
        "Delete page:upgrade-me.",
    )
    .await;
    let out1 = forget::run(
        &s,
        Some(&forge),
        &AgentId::new("a"),
        t1,
        &[TargetRef::Page("upgrade-me".into())],
        Scope::Item,
    )
    .await
    .unwrap();
    eq!(out1.forgotten, vec!["page:upgrade-me".to_owned()]);
    ex!(
        c,
        "UPDATE talk.turns SET state = 'complete' WHERE turn_id = $1",
        t1
    );

    let log_after_item = git_cfg(
        &root,
        &[],
        &[
            "--git-dir=brain.git",
            "log",
            "--all",
            "--",
            "people/upgrade-me.md",
        ],
    );
    ok!(
        !log_after_item.is_empty(),
        "item-only deletion should leave prior Git history until history purge is requested"
    );

    // 2. Subsequent PageAndHistory request upgrades the tombstone and purges Git history.
    let (t2, _, _) = insert_turn_msg(
        &c,
        conv,
        "a",
        "running",
        "a:upg-2",
        Some("person:owner"),
        "Delete page:upgrade-me and all its history.",
    )
    .await;
    let out2 = forget::run(
        &s,
        Some(&forge),
        &AgentId::new("a"),
        t2,
        &[TargetRef::Page("upgrade-me".into())],
        Scope::PageAndHistory,
    )
    .await
    .unwrap();
    eq!(out2.forgotten, vec!["page:upgrade-me".to_owned()]);
    ok!(out2.already_forgotten.is_empty());

    let log_after_history = git_cfg(
        &root,
        &[],
        &[
            "--git-dir=brain.git",
            "log",
            "--all",
            "--",
            "people/upgrade-me.md",
        ],
    );
    eq!(
        log_after_history,
        "",
        "upgrading item-only forget to page_and_history must purge reachable Git history"
    );

    // 3. Repeating PageAndHistory now reports already_forgotten.
    let out3 = forget::run(
        &s,
        Some(&forge),
        &AgentId::new("a"),
        t2,
        &[TargetRef::Page("upgrade-me".into())],
        Scope::PageAndHistory,
    )
    .await
    .unwrap();
    eq!(out3.already_forgotten, vec!["page:upgrade-me".to_owned()]);
}

#[tokio::test]
async fn forget_span_blocks_delayed_recreation_while_allowing_other_spans() {
    let db = db_init("forget_span_recreate", &["a"]);
    let c = owner(&db).await;
    let s = store(&db, 1).await;
    let conv = open_conv(&c, "a", "app").await;

    let (src_turn, src_msg, _) = insert_turn_msg(
        &c,
        conv,
        "a",
        "complete",
        "a:span-src",
        Some("person:owner"),
        "Attached report.",
    )
    .await;
    let body = "First secret fact. Second kept fact.";
    let source_id: i64 = q1!(
        c,
        "INSERT INTO memory.sources (agent_id, turn_id, message_id, kind, origin, sha256, bytes, body)
         VALUES ('a', $1, $2, 'file', 'vault/report.txt',
             encode(sha256(convert_to($3, 'UTF8')), 'hex'), octet_length($3), $3)
         RETURNING source_id",
        src_turn,
        src_msg,
        body
    );

    let span_1: Option<i64> = sc! { &s, "a", |tx| {
        Ok(tx
            .query_one("SELECT memory.add_span($1, 0, 18)", &[&source_id])
            .await?
            .get(0))
    } };
    let span_1 = span_1.expect("initial span creation must succeed");

    let (forget_turn, _, _) = insert_turn_msg(
        &c,
        conv,
        "a",
        "running",
        "a:span-forget",
        Some("person:owner"),
        &format!("Forget span:{span_1}"),
    )
    .await;
    forget::run(
        &s,
        None,
        &AgentId::new("a"),
        forget_turn,
        &[TargetRef::Span(span_1)],
        Scope::Item,
    )
    .await
    .unwrap();
    eq!(cnt!(c, "memory.spans WHERE source_id = $1", source_id), 0);

    // Delayed extraction retrying the exact forgotten span range must be suppressed cleanly.
    let readded: Option<i64> = sc! { &s, "a", |tx| {
        Ok(tx
            .query_one("SELECT memory.add_span($1, 0, 18)", &[&source_id])
            .await?
            .get(0))
    } };
    eq!(
        readded,
        None,
        "re-adding a forgotten span range must return NULL without recreating it"
    );
    eq!(cnt!(c, "memory.spans WHERE source_id = $1", source_id), 0);

    // A different non-forgotten span range on the same source still succeeds.
    let sibling: Option<i64> = sc! { &s, "a", |tx| {
        Ok(tx
            .query_one("SELECT memory.add_span($1, 19, 36)", &[&source_id])
            .await?
            .get(0))
    } };
    ok!(
        sibling.is_some(),
        "non-forgotten sibling span on the same source must still be created"
    );
    eq!(cnt!(c, "memory.spans WHERE source_id = $1", source_id), 1);
}

#[tokio::test]
async fn forget_channel_message_blocks_redelivery_while_ingesting_new_messages() {
    let db = db_init("forget_chan_redelivery", &["a"]);
    let mut c = owner(&db).await;
    let s = store(&db, 1).await;
    let conv = open_conv(&c, "a", "app").await;

    let msg_1 = ChannelMessage {
        channel: "slack".into(),
        account: "acct-1".into(),
        room: "room-1".into(),
        room_name: Some("general".into()),
        id: "ext-1".into(),
        sender: "user-1".into(),
        sender_name: Some("Alice".into()),
        sender_phone: None,
        sender_mail: None,
        ts: "2026-11-01T10:00:00Z".into(),
        text: "Secret channel note.".into(),
        attachments: Vec::new(),
    };
    let msg_2 = ChannelMessage {
        id: "ext-2".into(),
        ts: "2026-11-01T10:05:00Z".into(),
        text: "Fresh channel note.".into(),
        ..msg_1.clone()
    };

    eq!(
        intake::ingest(&mut c, std::slice::from_ref(&msg_1))
            .await
            .unwrap(),
        1
    );
    let chan_id: i64 = q1!(
        c,
        "SELECT message_id FROM channels.messages WHERE key = 'ext-1'"
    );

    let (forget_turn, _, _) = insert_turn_msg(
        &c,
        conv,
        "a",
        "running",
        "a:chan-forget",
        Some("person:owner"),
        &format!("Forget chan:{chan_id}"),
    )
    .await;
    forget::run(
        &s,
        None,
        &AgentId::new("a"),
        forget_turn,
        &[TargetRef::Channel(chan_id)],
        Scope::Item,
    )
    .await
    .unwrap();
    eq!(cnt!(c, "channels.messages"), 0);

    // Re-delivering the forgotten (room_id, key) alongside a new message in the same batch
    // must suppress the forgotten message while ingesting the new one normally.
    let wrote = intake::ingest(&mut c, &[msg_1, msg_2]).await.unwrap();
    eq!(
        wrote,
        1,
        "only the non-forgotten new message should be written"
    );
    eq!(
        cnt!(c, "channels.messages WHERE key = 'ext-1'"),
        0,
        "redelivered forgotten channel message must not be recreated"
    );
    eq!(
        cnt!(c, "channels.messages WHERE key = 'ext-2'"),
        1,
        "new channel message in the same batch must ingest normally"
    );
}

#[tokio::test]
async fn forget_pending_compilation_cannot_restore_a_deleted_line() {
    use lina_core::memory::{Consolidate, Refiner};
    let db = db_init("forget_pending_compile", &["a"]);
    let c = owner(&db).await;
    let s = store(&db, 1).await;
    let conv = open_conv(&c, "a", "app").await;
    ex!(
        c,
        "INSERT INTO memory.pages (slug, agent_id, type, title, compiled_truth) VALUES ('garden', '*', 'concept', 'Garden', 'Old summary')"
    );
    let line: i64 = q1!(
        c,
        "INSERT INTO memory.lines (page_slug, agent_id, at, grade, text) VALUES ('garden', '*', current_date, 'owner', 'Private fact') RETURNING line_id"
    );
    ex!(
        c,
        "INSERT INTO memory.lines (page_slug, agent_id, at, grade, text) VALUES ('garden', '*', current_date, 'owner', 'Kept fact')"
    );
    let job = Consolidate::default();
    let pending = sc!(&s, "a", |tx| job.next(tx).await).unwrap();
    let mock = crate::magpie::Magpie::start(
        ["Private fact", "Kept fact"]
            .map(|text| {
                crate::magpie::Reply::Stream(
                    vec![serde_json::json!({"compiled_truth":text}).to_string()],
                    None,
                )
            })
            .into(),
    );
    let gateway = lina_core::model::Magpie::new(&mock.base_url(), "synthetic-magpie-key").unwrap();
    let agent = AgentId::new("a");
    let stale = job.refine(&gateway, &agent, &pending).await.unwrap();
    assert_eq!(stale.as_deref(), Some("Private fact"));
    let (turn, _, _) = insert_turn_msg(
        &c,
        conv,
        "a",
        "running",
        "a:delete-line",
        Some("person:owner"),
        &format!("Forget line:{line}"),
    )
    .await;
    forget::run(
        &s,
        None,
        &AgentId::new("a"),
        turn,
        &[TargetRef::Line(line)],
        Scope::Item,
    )
    .await
    .unwrap();
    sc!(&s, "a", |tx| job.store(tx, pending, stale).await);
    eq!(
        cnt!(
            c,
            "memory.pages WHERE slug = 'garden' AND compiled_truth = ''"
        ),
        1,
        "late compilation restored deleted input"
    );
    eq!(
        cnt!(
            c,
            "memory.refine_marks WHERE refiner = 'consolidate' AND subject = 'garden'"
        ),
        0
    );
    let next_night = Consolidate::default();
    let fresh = sc!(&s, "a", |tx| next_night.next(tx).await).unwrap();
    let live = next_night.refine(&gateway, &agent, &fresh).await.unwrap();
    let requests = mock.requests();
    assert!(requests[0].body.to_string().contains("Private fact"));
    assert!(!requests[1].body.to_string().contains("Private fact"));
    assert!(requests[1].body.to_string().contains("Kept fact"));
    sc!(&s, "a", |tx| next_night.store(tx, fresh, live).await);
    eq!(
        cnt!(
            c,
            "memory.pages WHERE slug = 'garden' AND compiled_truth = 'Kept fact'"
        ),
        1
    );
}

#[tokio::test]
async fn forget_pending_leaf_summary_rechecks_messages() {
    pending_summary("forget_pending_leaf", 0).await;
}

#[tokio::test]
async fn forget_pending_parent_summary_rechecks_children() {
    pending_summary("forget_pending_parent", 1).await;
}

async fn pending_summary(name: &str, depth: i32) {
    use lina_core::memory::{Refiner, Summary};
    let db = db_init(name, &["a"]);
    let c = owner(&db).await;
    let s = store(&db, 1).await;
    let conv = open_conv(&c, "a", "app").await;
    let mut seqs = Vec::new();
    for i in 0..4 {
        let (_, _, seq) = insert_turn_msg(
            &c,
            conv,
            "a",
            "complete",
            &format!("a:part-{i}"),
            Some("person:owner"),
            if i == 0 { "Private fact" } else { "Kept fact" },
        )
        .await;
        seqs.push(seq);
        if depth == 1 {
            ex!(
                c,
                "INSERT INTO memory.summaries (agent_id, conversation_id, depth, from_turn, to_turn, text) VALUES ('a', $1, 0, $2, $2, $3)",
                conv,
                seq,
                if i == 0 { "Private fact" } else { "Kept fact" }
            );
        }
    }
    let (turn, _, _) = insert_turn_msg(
        &c,
        conv,
        "a",
        "running",
        "a:delete-msg",
        Some("person:owner"),
        "Forget msg:a:part-0",
    )
    .await;
    let job = Summary::compressing(conv, 1);
    let mock = crate::magpie::Magpie::start(vec![]);
    let gateway = lina_core::model::Magpie::new(&mock.base_url(), "synthetic-magpie-key").unwrap();
    let agent = AgentId::new("a");
    let pending = sc!(&s, "a", |tx| job.next(tx).await).unwrap();
    let stale = job.refine(&gateway, &agent, &pending).await.unwrap();
    assert!(stale.contains("Private fact"));
    forget::run(
        &s,
        None,
        &AgentId::new("a"),
        turn,
        &[TargetRef::Message("a:part-0".into())],
        Scope::Item,
    )
    .await
    .unwrap();
    if depth == 1 {
        eq!(cnt!(c, "memory.summaries WHERE depth = 0"), 3);
        ex!(
            c,
            "INSERT INTO memory.summaries (agent_id, conversation_id, depth, from_turn, to_turn, text) VALUES ('a', $1, 0, $2, $2, 'Replacement child')",
            conv,
            seqs[0]
        );
    }
    sc!(&s, "a", |tx| job.store(tx, pending, stale).await);
    eq!(
        cnt!(c, "memory.summaries WHERE depth = $1", depth),
        0,
        "late summary restored deleted input"
    );
    let fresh = sc!(&s, "a", |tx| job.next(tx).await).unwrap();
    let live = job.refine(&gateway, &agent, &fresh).await.unwrap();
    assert!(!live.contains("Private fact"));
    assert!(live.contains("Kept fact"));
    assert!(mock.requests().is_empty());
    sc!(&s, "a", |tx| job.store(tx, fresh, live.clone()).await);
    eq!(
        cnt!(
            c,
            "memory.summaries WHERE depth = $1 AND text = $2",
            depth,
            live
        ),
        1
    );
}

/// Storing a changed outside message holds its row and takes the events lock when it commits, for the replies linked to a
/// to-do (lina#1595). So whoever deletes outside messages waits for their rows without the events or the graph lock.
async fn leaves_its_locks_free_while_it_waits(gate: &Client) {
    for lock in ["public.events", "memory.graph"] {
        let free: bool = q1!(
            gate,
            "SELECT pg_try_advisory_xact_lock(hashtextextended($1, 0))",
            lock
        );
        assert!(free, "{lock} is held by one that waits for a message");
    }
}

#[tokio::test]
async fn a_forget_of_a_channel_message_waits_for_the_one_that_stores_it_before_the_events_lock() {
    let db = db_init("forget_chan_lock_order", &["a"]);
    let c = owner(&db).await;
    let gate = owner(&db).await;
    let s = store(&db, 1).await;
    batch!(c, include_str!("../fixtures/channels/confirmation.sql"));
    let conv = open_conv(&c, "a", "app").await;
    let (turn, _, _) = insert_turn_msg(
        &c,
        conv,
        "a",
        "running",
        "a:chan-order",
        Some("person:owner"),
        "Forget chan:3",
    )
    .await;
    batch!(
        gate,
        "BEGIN; UPDATE channels.messages SET text = text || ' at the pier' WHERE message_id = 3"
    );
    let (agent, targets) = (AgentId::new("a"), [TargetRef::Channel(3)]);
    let forget = forget::run(&s, None, &agent, turn, &targets, Scope::Item);
    let (forgotten, ()) = tokio::join!(forget, async {
        waiting(&c, 1).await;
        leaves_its_locks_free_while_it_waits(&gate).await;
        batch!(gate, "COMMIT");
    });
    forgotten.unwrap();
    eq!(cnt!(c, "channels.messages WHERE message_id = 3"), 0);
}

#[tokio::test]
async fn leaving_a_room_out_waits_for_its_messages_before_the_events_and_graph_locks() {
    let db = db_init("leave_out_lock_order", &["a"]);
    let c = owner(&db).await;
    let gate = owner(&db).await;
    let mut leaver = owner(&db).await;
    batch!(c, include_str!("../fixtures/channels/confirmation.sql"));
    let at = c
        .query_one(
            "SELECT own.channel, own.key, r.key, r.room_id FROM channels.messages AS m
             JOIN channels.rooms AS r USING (room_id) JOIN channels.accounts AS own USING (account_id)
             WHERE m.message_id = 3",
            &[],
        )
        .await
        .unwrap();
    let (channel, account, room): (&str, &str, &str) = (at.get(0), at.get(1), at.get(2));
    batch!(
        gate,
        "BEGIN; UPDATE channels.messages SET text = text || ' at the pier' WHERE message_id = 3"
    );
    let leave = intake::leave_out(&mut leaver, channel, account, room);
    let (left, ()) = tokio::join!(leave, async {
        waiting(&c, 1).await;
        leaves_its_locks_free_while_it_waits(&gate).await;
        batch!(gate, "COMMIT");
    });
    left.unwrap();
    let id: i64 = at.get(3);
    eq!(cnt!(c, "channels.messages WHERE room_id = $1", id), 0);
}

/// A message that goes can take a line along, which asks for the forget lock. A forget holds that lock first.
#[tokio::test]
async fn leaving_a_room_out_waits_for_a_forget_before_the_intake_lock() {
    let db = db_init("leave_out_forget_lock", &["a"]);
    let c = owner(&db).await;
    let gate = owner(&db).await;
    let mut leaver = owner(&db).await;
    batch!(c, include_str!("../fixtures/channels/confirmation.sql"));
    let at = c
        .query_one(
            "SELECT own.channel, own.key, r.key FROM channels.messages AS m
             JOIN channels.rooms AS r USING (room_id) JOIN channels.accounts AS own USING (account_id)
             WHERE m.message_id = 3",
            &[],
        )
        .await
        .unwrap();
    batch!(
        gate,
        "BEGIN; SELECT pg_advisory_xact_lock(hashtextextended('talk.forget_quoted_results', 0))"
    );
    let leave = intake::leave_out(&mut leaver, at.get(0), at.get(1), at.get(2));
    let (left, ()) = tokio::join!(leave, async {
        waiting(&c, 1).await;
        let free: bool = q1!(gate, "SELECT pg_try_advisory_xact_lock(4210019)");
        assert!(
            free,
            "the intake lock is held by one that waits for a forget"
        );
        batch!(gate, "COMMIT");
    });
    left.unwrap();
    eq!(cnt!(c, "channels.messages WHERE message_id = 3"), 0);
}

/// A batch stores its messages in the order they came and a forget locks them by id, so the two never overlap.
#[tokio::test]
async fn a_forget_of_a_channel_message_waits_for_a_batch_before_the_first_message() {
    let db = db_init("forget_chan_batch", &["a"]);
    let c = owner(&db).await;
    let gate = owner(&db).await;
    let s = store(&db, 1).await;
    batch!(c, include_str!("../fixtures/channels/confirmation.sql"));
    let conv = open_conv(&c, "a", "app").await;
    let (turn, _, _) = insert_turn_msg(
        &c,
        conv,
        "a",
        "running",
        "a:chan-batch",
        Some("person:owner"),
        "Forget chan:3",
    )
    .await;
    batch!(gate, "BEGIN; SELECT pg_advisory_xact_lock(4210019)");
    let (agent, targets) = (AgentId::new("a"), [TargetRef::Channel(3)]);
    let forget = forget::run(&s, None, &agent, turn, &targets, Scope::Item);
    let (forgotten, ()) = tokio::join!(forget, async {
        waiting(&c, 1).await;
        batch!(
            gate,
            "SELECT FROM channels.messages WHERE message_id = 3 FOR UPDATE NOWAIT; COMMIT"
        );
    });
    forgotten.unwrap();
    eq!(cnt!(c, "channels.messages WHERE message_id = 3"), 0);
}

/// The nightly promotion confirms a line by a channel message that is forgotten meanwhile.
async fn promotion_beside_a_forgotten_channel_message(name: &str, promotion_first: bool) {
    use lina_core::memory::{Promote, Refiner};
    let db = db_init(name, &["a"]);
    let c = owner(&db).await;
    let gate = owner(&db).await;
    let (promoter, forgetter) = (store(&db, 1).await, store(&db, 1).await);
    let agent = AgentId::new("a");
    batch!(c, include_str!("../fixtures/channels/confirmation.sql"));
    let line: i64 = sc!(&promoter, "a", |tx| {
        let page: String = tx
            .query_one("SELECT memory.page_of('person:owner', false)", &[])
            .await?
            .get(0);
        let add = "SELECT channels.add_line($1, NULL, current_date, $2, $3)";
        let id = tx
            .query_one(add, &[&page, &"Nine AM sailing", &1_i64])
            .await?
            .get(0);
        tx.execute(add, &[&page, &"Morning departure at nine", &3_i64])
            .await?;
        Ok(id)
    });
    let conv = open_conv(&c, "a", "app").await;
    let (turn, _, _) = insert_turn_msg(
        &c,
        conv,
        "a",
        "running",
        "a:chan-order",
        Some("person:owner"),
        "Forget chan:3",
    )
    .await;
    let mock = crate::magpie::Magpie::start(vec![crate::magpie::Reply::Stream(
        vec![serde_json::json!({"confirm": [{"line": 1, "by": [2]}]}).to_string()],
        None,
    )]);
    let gateway = lina_core::model::Magpie::new(&mock.base_url(), "synthetic-magpie-key").unwrap();
    let job = Promote::default();
    let batch = sc!(&promoter, "a", |tx| job.next(tx).await).unwrap();
    let confirms = job.refine(&gateway, &agent, &batch).await.unwrap();
    assert_eq!(confirms.as_ref().map(Vec::len), Some(1));

    let pid = async |s: &Store| -> i32 {
        sh!(s, |tx| Ok(tx
            .query_one("SELECT pg_backend_pid()", &[])
            .await?
            .get(0)))
    };
    let (promoting, forgetting) = (pid(&promoter).await, pid(&forgetter).await);
    batch!(
        gate,
        "BEGIN; SELECT FROM memory.pages WHERE slug = 'person:owner' FOR UPDATE"
    );
    let waits = async |pid: i32| {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
        loop {
            let waiting: bool = q1!(c, "SELECT cardinality(pg_blocking_pids($1)) > 0", pid);
            if waiting {
                break;
            }
            assert!(std::time::Instant::now() < deadline, "{pid} did not wait");
            tokio::task::yield_now().await;
        }
    };
    let targets = [TargetRef::Channel(3)];
    let promotion = promoter.scoped(&agent, async |tx| job.store(tx, batch, confirms).await);
    let forget = forget::run(&forgetter, None, &agent, turn, &targets, Scope::Item);
    let release = async |second: i32| {
        waits(second).await;
        batch!(gate, "ROLLBACK");
    };
    let (promoted, forgotten) = if promotion_first {
        tokio::join!(promotion, async {
            waits(promoting).await;
            tokio::join!(forget, release(forgetting)).0
        })
    } else {
        let (forgotten, promoted) = tokio::join!(forget, async {
            waits(forgetting).await;
            tokio::join!(promotion, release(promoting)).0
        });
        (promoted, forgotten)
    };
    ok!(
        promoted.is_ok() && forgotten.is_ok(),
        "promotion {promoted:?}, forget {forgotten:?}"
    );
    eq!(cnt!(c, "channels.messages WHERE message_id = 3"), 0);
    eq!(
        cnt!(c, "memory.line_channel_sources WHERE message_id = 3"),
        0
    );
    eq!(
        cnt!(c, "memory.lines WHERE line_id = $1 AND NOT confirmed", line),
        1,
        "a forgotten message still confirms the line"
    );
    eq!(
        cnt!(c, "memory.refine_marks WHERE refiner = 'promote'"),
        1,
        "the promotion did not end"
    );
}

#[tokio::test]
async fn a_promotion_and_a_later_forget_of_its_channel_message_both_go_through() {
    promotion_beside_a_forgotten_channel_message("promote_before_forget", true).await;
}

#[tokio::test]
async fn a_promotion_after_a_forget_of_its_channel_message_confirms_nothing() {
    promotion_beside_a_forgotten_channel_message("promote_after_forget", false).await;
}

/// Marking the room left out locks its lines by id. Confirm them in reverse order so that without
/// the common forget lock each writer can hold the line the other needs (lina#2757).
async fn promotion_beside_leaving_a_room_out(name: &str, promotion_first: bool) {
    use lina_core::memory::{Promote, Refiner};

    let db = db_init(name, &["a"]);
    let c = owner(&db).await;
    let page_gate = owner(&db).await;
    let mut leaver = owner(&db).await;
    let promoter = store(&db, 1).await;
    let agent = AgentId::new("a");
    batch!(c, include_str!("../fixtures/channels/confirmation.sql"));
    let (first, second, title): (i64, i64, String) = sc!(&promoter, "a", |tx| {
        let page: String = tx
            .query_one("SELECT memory.page_of('person:owner', false)", &[])
            .await?
            .get(0);
        let add = "SELECT channels.add_line($1, NULL, current_date, $2, 3)";
        let first = tx
            .query_one(add, &[&page, &"Travels by ferry"])
            .await?
            .get(0);
        let second = tx
            .query_one(add, &[&page, &"Nine AM sailing"])
            .await?
            .get(0);
        let title = tx
            .query_one("SELECT title FROM memory.pages WHERE slug = $1", &[&page])
            .await?
            .get(0);
        Ok((first, second, title))
    });
    assert!(first < second);
    let conv = open_conv(&c, "a", "app").await;
    insert_turn_msg(
        &c,
        conv,
        "a",
        "complete",
        "a:ferry",
        Some("person:owner"),
        &format!("{title} takes the ferry at nine."),
    )
    .await;
    let answer = json!({"confirm": [{"line": 2, "by": [3]}, {"line": 1, "by": [3]}]});
    let mock = Magpie::start(vec![crate::magpie::Reply::Stream(
        vec![answer.to_string()],
        None,
    )]);
    let gateway = lina_core::model::Magpie::new(&mock.base_url(), "synthetic-magpie-key").unwrap();
    let job = Promote::default();
    let batch = sc!(&promoter, "a", |tx| job.next(tx).await).unwrap();
    let confirms = job.refine(&gateway, &agent, &batch).await.unwrap();
    eq!(confirms.as_ref().map(Vec::len), Some(2));

    let leaving: i32 = q1!(leaver, "SELECT pg_backend_pid()");
    let promoting: i32 = sh!(&promoter, |tx| Ok(tx
        .query_one("SELECT pg_backend_pid()", &[])
        .await?
        .get(0)));
    let page_pid: i32 = q1!(page_gate, "SELECT pg_backend_pid()");
    batch!(
        page_gate,
        "BEGIN; SELECT FROM memory.pages WHERE slug = 'person:owner' FOR UPDATE"
    );
    let promotion = promoter.scoped(&agent, async |tx| job.store(tx, batch, confirms).await);
    let leave = intake::leave_out(&mut leaver, "sample", "self", "b");
    let release = async {
        waiting(&c, 2).await;
        if !promotion_first {
            // Let the room take the first line. It must now reach either the second line
            // (promotion holds it) or the page (promotion still waits for the forget lock).
            batch!(c, "ROLLBACK");
            tokio::time::timeout(std::time::Duration::from_secs(10), async {
                loop {
                    let blocked: bool = q1!(
                        c,
                        "SELECT pg_blocking_pids($1) && ARRAY[$2::int, $3::int]",
                        leaving,
                        promoting,
                        page_pid
                    );
                    if blocked {
                        break;
                    }
                    tokio::task::yield_now().await;
                }
            })
            .await
            .expect("leave_out did not reach the second line or the page");
        }
        batch!(page_gate, "ROLLBACK");
    };
    let (promoted, left) = if promotion_first {
        tokio::join!(promotion, async {
            waiting(&c, 1).await;
            tokio::join!(leave, release).0
        })
    } else {
        batch!(c, "BEGIN");
        ex!(
            c,
            "SELECT FROM memory.lines WHERE line_id = $1 FOR UPDATE",
            first
        );
        let (left, promoted) = tokio::join!(leave, async {
            waiting(&c, 1).await;
            tokio::join!(promotion, release).0
        });
        (promoted, left)
    };
    ok!(
        promoted.is_ok() && left.is_ok(),
        "promotion {promoted:?}, leave_out {left:?}"
    );
    eq!(cnt!(c, "memory.refine_marks WHERE refiner = 'promote'"), 1);
    eq!(cnt!(c, "channels.messages WHERE message_id = 3"), 0);
    eq!(
        cnt!(c, "memory.lines WHERE line_id IN ($1, $2)", first, second),
        0
    );
}

#[tokio::test]
async fn a_promotion_then_leaving_its_room_out_removes_both_lines() {
    promotion_beside_leaving_a_room_out("promote_before_leave_out", true).await;
}

#[tokio::test]
async fn leaving_a_room_out_then_promoting_its_lines_removes_both_lines() {
    promotion_beside_leaving_a_room_out("promote_after_leave_out", false).await;
}

/// Stores what a tool answered in a turn, as the talk does.
async fn keep_result(c: &Client, conv: Uuid, turn: Uuid, uid: &str, tool: &str, answer: &Value) {
    ex!(
        c,
        "INSERT INTO talk.messages(uid,source,agent_id,conversation_id,turn_id,role,speaker,scope,content,
             content_sha256,ts,tool_call_id,tool_name)
         VALUES ($1,'agent','a',$2,$3,'tool','gateway','agent',$4,'x',now(),$1,$5)",
        uid,
        conv.to_string(),
        turn,
        answer.to_string(),
        tool
    );
}

/// A goal wake's digest that quotes these summaries.
async fn keep_digest(c: &Client, conv: Uuid, uid: &str, quoted: &[(i64, &str)]) {
    let lines: String = quoted
        .iter()
        .map(|(id, text)| format!("- [sum:{id}] {text}\n"))
        .collect();
    let digest = format!(
        "[LINA goal] 2026-12-21 12:00 UTC\n\nGoal: Find vendors\nEarlier in this goal:\n{lines}Limits used: 1 of 3 runs."
    );
    insert_turn_msg(c, conv, "a", "complete", uid, None, &digest).await;
    let ids: Vec<i64> = quoted.iter().map(|(id, _)| *id).collect();
    ex!(
        c,
        "UPDATE talk.messages SET speaker='gateway',
             native=jsonb_build_object('digest','{}'::jsonb,'digest_summaries',to_jsonb($2::bigint[]))
         WHERE uid=$1",
        uid,
        ids
    );
}

#[tokio::test]
async fn forgotten_words_leave_the_results_that_copied_a_goal_digest() {
    let db = db_init("forget_digest_copies", &["a"]);
    let c = owner(&db).await;
    let s = store(&db, 2).await;
    let agent = AgentId::new("a");
    let who = Some("person:owner");
    let line: i64 = q1!(
        c,
        "INSERT INTO memory.lines(agent_id,at,grade,text,who)
         VALUES ('a','2026-01-01','owner','Lives at a private address.','person:owner') RETURNING line_id"
    );
    let goal = open_conv(&c, "a", "goal").await;
    let (searched, _, first) =
        insert_turn_msg(&c, goal, "a", "complete", "where", who, "Where to?").await;
    let (_, _, second) =
        insert_turn_msg(&c, goal, "a", "complete", "wood", who, "Which wood?").await;
    let mut summaries = Vec::new();
    for (seq, text) in [
        (first, "Named a private address."),
        (second, "Compared oak and pine."),
    ] {
        let id: i64 = q1!(
            c,
            "INSERT INTO memory.summaries(agent_id,conversation_id,depth,from_turn,to_turn,text)
             VALUES ('a',$1,0,$2,$2,$3) RETURNING summary_id",
            goal,
            seq,
            text
        );
        summaries.push((id, text));
    }
    keep_digest(&c, goal, "both", &summaries).await;
    keep_digest(&c, goal, "wood-only", &summaries[1..]).await;

    let app = open_conv(&c, "a", "app").await;
    let words = format!("Forget line:{line}.");
    let (order, _, _) = insert_turn_msg(&c, app, "a", "running", "order", who, &words).await;
    let turn = Turn::test_new(agent.clone(), app, order, "order".into(), words, false);
    let services = TestServices::new(
        s.clone(),
        tmp_dir("forget-digest-copies"),
        std::sync::Arc::new(presend::Disabled),
    );
    for (uid, tool, arguments) in [
        ("found", "search", json!({"query": "private address"})),
        ("opened", "open", json!({"ref": "msg:both"})),
        ("reopened", "open", json!({"ref": "msg:opened"})),
        ("other", "open", json!({"ref": "msg:wood-only"})),
    ] {
        let answer = Tools::test_run(&services, &turn, tool, &arguments).await;
        keep_result(&c, app, order, uid, tool, &answer).await;
    }
    // The result the first summary was made from has the newest id: the forget has then rewritten `found` before it
    // reaches the digest, and rewrites it once more after that.
    let hit = json!({"hits": [{"ref": format!("line:{line}"), "excerpt": "Lives at a private address."}]});
    keep_result(&c, goal, searched, "source", "search", &hit).await;
    let stored = async |uid: &str| -> String {
        q1!(c, "SELECT content FROM talk.messages WHERE uid=$1", uid)
    };
    for uid in ["found", "opened", "reopened"] {
        let text = stored(uid).await;
        assert!(text.contains("Named a private address."), "{uid}: {text}");
        assert!(text.contains("Compared oak and pine."), "{uid}: {text}");
    }
    assert!(stored("found").await.contains("\"msg:both\""));
    let (other, opened) = (stored("other").await, stored("opened").await);
    ex!(
        c,
        "INSERT INTO talk.session_lines(agent_id,conversation_id,seq,line) VALUES ('a',$1,0,$2)",
        app,
        json!({"type": "message", "id": "e1", "message": {"role": "toolResult", "toolCallId": "opened",
            "toolName": "open", "content": [{"type": "text", "text": opened}]}})
        .to_string()
    );

    // An earlier turn used the same call id for something else.
    let unrelated = json!({"ref": "msg:where", "kind": "msg", "text": "Where to?"}).to_string();
    let (earlier, _, _) = insert_turn_msg(&c, app, "a", "complete", "before", who, "Hello.").await;
    ex!(
        c,
        "INSERT INTO talk.messages(uid,source,agent_id,conversation_id,turn_id,role,speaker,scope,content,
             content_sha256,ts,tool_call_id,tool_name)
         VALUES ('unrelated','agent','a',$1,$2,'tool','gateway','agent',$3,'x',now(),'opened','open')",
        app.to_string(),
        earlier,
        unrelated
    );
    ex!(
        c,
        "INSERT INTO talk.session_lines(agent_id,conversation_id,seq,line) VALUES ('a',$1,1,$2)",
        app,
        json!({"type": "message", "id": "e0", "message": {"role": "toolResult", "toolCallId": "opened",
            "toolName": "open", "content": [{"type": "text", "text": unrelated}]}})
        .to_string()
    );

    let target = [TargetRef::Line(line)];
    let forgotten = forget::run(&s, None, &agent, order, &target, Scope::Item).await;
    assert_eq!(forgotten.unwrap().forgotten, [format!("line:{line}")]);
    for (uid, name) in [
        ("both", "the digest"),
        ("opened", "a copy by open"),
        ("found", "a copy by search"),
        ("reopened", "a copy of a copy"),
    ] {
        let text = stored(uid).await;
        assert!(!text.contains("private address"), "{name} keeps it: {text}");
        assert!(
            text.contains("Compared oak and pine."),
            "{name} lost the other summary: {text}"
        );
    }
    assert_eq!(stored("other").await, other);
    let saved: Vec<String> = rows!(
        c,
        "SELECT line::jsonb #>> '{message,content,0,text}' FROM talk.session_lines WHERE conversation_id=$1 ORDER BY seq",
        app
    );
    assert_eq!(saved.len(), 2);
    assert_eq!(
        saved[0],
        stored("opened").await,
        "the saved session differs"
    );
    assert_eq!(
        saved[1], unrelated,
        "another result of the same call id changed"
    );

    // Forgetting a message withdraws its summary after the earlier results were rewritten.
    ex!(
        c,
        "UPDATE talk.turns SET state='complete', ended_at=now() WHERE turn_id=$1",
        order
    );
    let (order, _, _) =
        insert_turn_msg(&c, app, "a", "running", "next", who, "Forget msg:wood.").await;
    let target = [TargetRef::Message("wood".into())];
    let forgotten = forget::run(&s, None, &agent, order, &target, Scope::Item).await;
    assert_eq!(forgotten.unwrap().forgotten, ["msg:wood"]);
    for uid in ["both", "wood-only", "opened", "found", "reopened", "other"] {
        let text = stored(uid).await;
        assert!(!text.contains("oak"), "{uid} after the message: {text}");
        assert!(text.contains("Find vendors"), "{uid} lost the rest: {text}");
    }
}

/// The refiner locks the rows of a batch from the newest to the oldest, and a forget the line or message first.
#[tokio::test]
async fn saving_vectors_waits_for_a_forget_before_it_locks_a_row() {
    let db = db_init("forget_embed", &["a"]);
    let c = owner(&db).await;
    ex!(
        c,
        "INSERT INTO memory.lines(agent_id,at,grade,text,who)
         VALUES ('a','2026-01-01','owner','The crate stands in the attic.','person:owner')"
    );
    let magpie = Magpie::start(Vec::new());
    let (open, gate) = std::sync::mpsc::channel::<()>();
    magpie.embeddings(move |_| {
        let _ = gate.recv();
        Some(vec![0.125; WIDTH])
    });
    // The start of a core waits for a running forget too, so the forget begins after it.
    let _core = Core::start(&db, &magpie);
    // What a running forget holds.
    batch!(
        c,
        "BEGIN; SELECT pg_advisory_xact_lock(hashtextextended('talk.forget_quoted_results', 0))"
    );
    drop(open);
    waiting(&c, 1).await;
    ex!(c, "SELECT FROM memory.lines FOR UPDATE NOWAIT");
    batch!(c, "COMMIT");
    tokio::time::timeout(std::time::Duration::from_secs(10), async {
        while cnt!(c, "memory.embeddings_2048 WHERE kind='line'") == 0 {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("the vector is saved once the forget has ended");
}

/// A result stored after its line went: only a forget of the line or of the message under it empties the call, also one
/// whose transaction is older than the turn. A result that names no line goes by the lines of its turn. The store and
/// the core list the same tools.
#[tokio::test]
async fn forget_empties_a_late_call_only_when_its_line_was_forgotten() {
    let db = db_init("forget_late_call", &["a"]);
    let c = owner(&db).await;
    let conv = open_conv(&c, "a", "app").await;
    let tools: Vec<String> = q1!(c, "SELECT talk.keeping_tools()");
    assert_eq!(tools, lina_core::talk::tool_calls::KEEPING_TOOLS);
    batch!(
        c,
        "INSERT INTO memory.pages (slug, agent_id, type, title, compiled_truth) VALUES ('yard', 'a', 'concept', 'Yard', '')"
    );
    let line = "INSERT INTO memory.lines (agent_id, page_slug, at, grade, text) VALUES ('a', 'yard', current_date, 'agent', $1) RETURNING line_id";
    let deleted: i64 = q1!(c, line, "Keeps bees.");
    let forgotten: i64 = q1!(c, line, "Keeps hens.");
    let withdrawn: i64 = q1!(c, line, "Keeps geese.");
    ex!(c, "DELETE FROM memory.lines WHERE line_id = $1", deleted);
    let (_, source, _) =
        insert_turn_msg(&c, conv, "a", "complete", "a:geese", None, "I keep geese.").await;
    ex!(
        c,
        "INSERT INTO memory.line_sources (line_id, message_id, agent_id) VALUES ($1, $2, 'a')",
        withdrawn,
        source
    );

    let older = owner(&db).await;
    let (_, order, _) =
        insert_turn_msg(&c, conv, "a", "running", "a:order", None, "Forget it.").await;
    older
        .batch_execute("BEGIN; SELECT set_config('lina.agent_id', 'a', true)")
        .await
        .unwrap();
    let (turn, said, _) = insert_turn_msg(
        &c,
        conv,
        "a",
        "complete",
        "a:said",
        None,
        "I keep bees and hens.",
    )
    .await;
    ex!(
        c,
        "INSERT INTO memory.line_sources (line_id, message_id, agent_id) VALUES ($1, $2, 'a')",
        forgotten,
        said
    );
    let outcome: String = q1!(
        older,
        "SELECT outcome FROM memory.forget_line($1, $2, 'owner', NULL)",
        forgotten,
        order
    );
    assert_eq!(outcome, "forgotten");
    let outcome: String = q1!(
        older,
        "SELECT outcome FROM talk.forget_message('a:geese', $1, 'owner')",
        order
    );
    older.batch_execute("COMMIT").await.unwrap();
    assert_eq!(outcome, "forgotten");

    let kept = |line: i64| format!(r#"{{"kept":"line:{line}"}}"#);
    for (id, result, arguments) in [
        ("deleted", kept(deleted), r#"{"text":"x"}"#),
        ("forgotten", kept(forgotten), "{}"),
        ("gone with its message", kept(withdrawn), "{}"),
        ("kept nothing", r#"{"error":"no"}"#.to_owned(), "{}"),
    ] {
        let calls = serde_json::json!([{"id": id, "type": "function", "function": {"name": "remember", "arguments": r#"{"text":"x"}"#}}]);
        ex!(
            c,
            "INSERT INTO talk.messages (uid, source, agent_id, turn_id, role, scope, content, content_sha256, ts, tool_calls, tool_call_id, tool_name)
             VALUES ('a:call:' || $1::text, 'agent', 'a', $2, 'assistant', 'agent', '', 'x', now(), $3, NULL, NULL),
                    ('a:result:' || $1::text, 'agent', 'a', $2, 'tool', 'agent', $4, 'x', now(), NULL, $1, 'remember')",
            id,
            turn,
            calls,
            result
        );
        let left: String = q1!(
            c,
            "SELECT tool_calls #>> '{0,function,arguments}' FROM talk.messages WHERE uid = 'a:call:' || $1::text",
            id
        );
        assert_eq!(left, arguments, "{id}");
    }
}

/// A turn that goes on with a fresh engine can hold two calls with one id. The first has no result, and the result of the
/// second is not its own.
#[tokio::test]
async fn forget_empties_both_calls_of_a_turn_that_share_an_id() {
    let db = db_init("forget_shared_call_id", &["a"]);
    let c = owner(&db).await;
    let conv = open_conv(&c, "a", "app").await;
    let (turn, _, _) =
        insert_turn_msg(&c, conv, "a", "complete", "a:said", None, "I keep hens.").await;
    let (_, order, _) =
        insert_turn_msg(&c, conv, "a", "running", "a:order", None, "Forget it.").await;
    let calls = serde_json::json!([{"id": "call_1", "type": "function", "function": {"name": "remember", "arguments": r#"{"text":"Keeps hens."}"#}}]);
    ex!(
        c,
        "INSERT INTO talk.messages (uid, source, agent_id, turn_id, role, scope, content, content_sha256, ts, tool_calls, tool_call_id, tool_name)
         VALUES ('a:first', 'agent', 'a', $1, 'assistant', 'agent', '', 'x', now(), $2, NULL, NULL),
                ('a:second', 'agent', 'a', $1, 'assistant', 'agent', '', 'x', now(), $2, NULL, NULL),
                ('a:result', 'agent', 'a', $1, 'tool', 'agent', '{\"error\":\"no\"}', 'x', now(), NULL, 'call_1', 'remember')",
        turn,
        calls
    );
    batch!(c, "BEGIN; SELECT set_config('lina.agent_id', 'a', true)");
    let outcome: String = q1!(
        c,
        "SELECT outcome FROM talk.forget_message('a:said', $1, 'owner')",
        order
    );
    batch!(c, "COMMIT");
    assert_eq!(outcome, "forgotten");
    let left: Vec<String> = q1!(
        c,
        "SELECT array_agg(tool_calls #>> '{0,function,arguments}' ORDER BY uid) FROM talk.messages WHERE uid IN ('a:first', 'a:second')"
    );
    assert_eq!(left, ["{}", "{}"]);
}

/// The refusal without a message of the person's quotes nothing and says that no line was written. Every other result of
/// a remember call goes whole, since it can repeat an argument or a line.
#[tokio::test]
async fn forget_leaves_a_remember_result_only_its_refusal_without_a_message() {
    let db = db_init("forget_refusal", &["a"]);
    let c = owner(&db).await;
    const NO_MESSAGE: &str = "This turn holds no message of the person's to keep a line from.";
    const GONE: &str = "This item was forgotten.";
    let left = async |tool: &str, result: &str| -> String {
        q1!(c, "SELECT talk.emptied_result($1, $2, '{}')", tool, result)
    };
    let refusal =
        serde_json::json!({"error": NO_MESSAGE, "similar": {"text": "Keeps bees."}}).to_string();
    let once = left("remember", &format!("{refusal}\nKeeps bees.")).await;
    let doc: serde_json::Value = serde_json::from_str(&once).unwrap();
    assert_eq!(doc, serde_json::json!({"error": NO_MESSAGE, "words": GONE}));
    assert_eq!(left("remember", &once).await, once);
    for (tool, result) in [
        (
            "remember",
            serde_json::json!({"error": "the core serves no agent 'bees'"}),
        ),
        (
            "remember",
            serde_json::json!({"error": format!("{NO_MESSAGE} Keeps bees.")}),
        ),
        ("remember", serde_json::json!({"kept": "line:1"})),
        ("rule", serde_json::json!({"error": NO_MESSAGE})),
    ] {
        assert_eq!(
            left(tool, &result.to_string()).await,
            GONE,
            "{tool} {result}"
        );
    }
}
