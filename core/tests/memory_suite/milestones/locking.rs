use super::{MAKE, WRITE, db_init, line, owner, project, store};
use lina_core::memory::milestones::{self, ClaimId, Correction, Due, Milestone};
use uuid::Uuid;

pub(crate) async fn wait_for_lock(c: &impl tokio_postgres::GenericClient, pid: i32) {
    tokio::time::timeout(std::time::Duration::from_secs(5), async {
        while !c
            .query_one("SELECT pg_backend_pid()=ANY(pg_blocking_pids($1))", &[&pid])
            .await
            .unwrap()
            .get::<_, bool>(0)
        {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("writer must wait for this transaction");
}

#[tokio::test]
async fn correction_waiting_for_a_line_allows_forget_to_clear_the_page_summary() {
    let db = db_init("milestone_summary", &["a"]);
    let c = owner(&db).await;
    let writer = owner(&db).await;
    let page = project(&c, false).await;
    let evidence: i64 = q1!(
        c,
        "INSERT INTO memory.lines(page_slug,at,grade,text)
         SELECT slug,'2026-01-01','owner','Delivery' FROM memory.pages WHERE page_id=$1 RETURNING line_id",
        page
    );
    let id: Uuid = q1!(c, MAKE, page, "Original", "demo");
    let pid: i32 = q1!(writer, "SELECT pg_backend_pid()");
    batch!(c, "BEGIN");
    ex!(
        c,
        "SELECT FROM memory.lines WHERE line_id=$1 FOR UPDATE",
        evidence
    );
    let (summary, _) = tokio::join!(
        async {
            wait_for_lock(&c, pid).await;
            // A forget goes on from the line to its page, and may delete it. Fail before a deadlock.
            let result = c
                .query_one(
                    "SELECT FROM memory.pages WHERE page_id=$1 FOR UPDATE NOWAIT",
                    &[&page],
                )
                .await;
            batch!(c, "ROLLBACK");
            result
        },
        async {
            let _: Uuid = q1!(writer, WRITE, id, "2026-03-04", evidence, "first");
        }
    );
    summary.unwrap();
}

#[tokio::test]
async fn the_last_of_two_concurrent_deletions_rechecks_evidence_after_locking() {
    let db = db_init("milestone_race", &["a"]);
    let c = owner(&db).await;
    let other = owner(&db).await;
    let id: Uuid = q1!(c, MAKE, project(&c, false).await, "Original", "demo");
    let (a, b) = (line(&c, "*").await, line(&c, "*").await);
    let claim: Uuid = q1!(c, WRITE, id, "2026-03-06", a, "first");
    let s = store(&db, 1).await;
    sh!(&s, |tx| {
        assert!(milestones::support(tx, ClaimId(claim), b, "independent").await?);
        assert!(!milestones::support(tx, ClaimId(claim), b, "duplicate").await?);
        Ok(())
    });
    // At once instead of at commit, so that the other deletion meets this one's lock.
    batch!(c, "BEGIN; SET CONSTRAINTS ALL IMMEDIATE");
    let delete = "DELETE FROM memory.lines WHERE line_id=$1";
    assert_eq!(ex!(c, delete, a), 1);
    assert_eq!(cnt!(c, "memory.claims"), 1);
    let surviving: Uuid = q1!(
        c,
        "SELECT claim_id FROM memory.milestone_due($1,'infinity')",
        id
    );
    assert_eq!(surviving, claim);
    assert_eq!(cnt!(c, "memory.claim_evidence WHERE line_id=$1", b), 1);
    let pid: i32 = q1!(other, "SELECT pg_backend_pid()");
    tokio::join!(
        async {
            wait_for_lock(&c, pid).await;
            batch!(c, "COMMIT");
        },
        async { assert_eq!(ex!(other, delete, b), 1) }
    );
    assert_eq!(cnt!(c, "memory.claims"), 0);
}

#[tokio::test]
async fn evidence_added_while_its_page_is_forgotten_does_not_block_the_forget() {
    let db = db_init("milestone_support", &["a"]);
    let c = owner(&db).await;
    let other = owner(&db).await;
    let page = project(&c, false).await;
    let id: Uuid = q1!(c, MAKE, page, "Original", "demo");
    let (first, second) = (line(&c, "*").await, line(&c, "*").await);
    let claim: Uuid = q1!(c, WRITE, id, "2026-03-06", first, "first");
    let pid: i32 = q1!(other, "SELECT pg_backend_pid()");
    batch!(c, "BEGIN");
    ex!(c, "DELETE FROM memory.pages WHERE page_id=$1", page);
    let ((), supported) = tokio::join!(
        async {
            wait_for_lock(&c, pid).await;
            batch!(c, "COMMIT");
        },
        async {
            let supported: bool = q1!(
                other,
                "SELECT memory.support_claim($1,$2,'independent')",
                claim,
                second
            );
            supported
        }
    );
    assert!(!supported);
    assert_eq!(cnt!(c, "memory.claims"), 0);
}

#[tokio::test]
async fn evidence_added_while_its_line_is_forgotten_leaves_the_page_free() {
    let db = db_init("milestone_support_line", &["a"]);
    let c = owner(&db).await;
    let other = owner(&db).await;
    let page = project(&c, false).await;
    let id: Uuid = q1!(c, MAKE, page, "Original", "demo");
    let (first, second) = (line(&c, "*").await, line(&c, "*").await);
    let claim: Uuid = q1!(c, WRITE, id, "2026-03-06", first, "first");
    let pid: i32 = q1!(other, "SELECT pg_backend_pid()");
    batch!(c, "BEGIN");
    ex!(c, "DELETE FROM memory.lines WHERE line_id=$1", second);
    let (page_lock, supported) = tokio::join!(
        async {
            wait_for_lock(&c, pid).await;
            // A forget goes on to the page. Fail before a deadlock.
            let result = c
                .query_one(
                    "SELECT FROM memory.pages WHERE page_id=$1 FOR UPDATE NOWAIT",
                    &[&page],
                )
                .await;
            let end = if result.is_ok() { "COMMIT" } else { "ROLLBACK" };
            batch!(c, end);
            result
        },
        async {
            let supported: bool = q1!(
                other,
                "SELECT memory.support_claim($1,$2,'independent')",
                claim,
                second
            );
            supported
        }
    );
    page_lock.unwrap();
    assert!(!supported);
}

#[tokio::test]
async fn evidence_added_during_a_forget_of_the_other_line_keeps_the_claim() {
    let db = db_init("milestone_support_kept", &["a"]);
    let c = owner(&db).await;
    let other = owner(&db).await;
    let id: Uuid = q1!(c, MAKE, project(&c, false).await, "Original", "demo");
    let (first, second) = (line(&c, "*").await, line(&c, "*").await);
    let claim: Uuid = q1!(c, WRITE, id, "2026-03-06", first, "first");
    let pid: i32 = q1!(other, "SELECT pg_backend_pid()");
    batch!(c, "BEGIN");
    let supported: bool = q1!(
        c,
        "SELECT memory.support_claim($1,$2,'independent')",
        claim,
        second
    );
    assert!(supported);
    tokio::join!(
        async {
            wait_for_lock(&c, pid).await;
            batch!(c, "COMMIT");
        },
        async {
            ex!(other, "DELETE FROM memory.lines WHERE line_id=$1", first);
        }
    );
    assert_eq!(cnt!(c, "memory.claims WHERE claim_id=$1", claim), 1);
}

#[tokio::test]
async fn current_holds_the_zoned_claim_until_the_readers_transaction_ends() {
    let db = db_init("milestone_current", &["a"]);
    let c = owner(&db).await;
    let s = store(&db, 1).await;
    let page = project(&c, false).await;
    let slug: String = q1!(c, "SELECT slug FROM memory.pages WHERE page_id=$1", page);
    let evidence = line(&c, "*").await;
    let key = || Milestone {
        project_page_id: page,
        deliverable: "Original",
        kind: "demo",
        occurrence: 2,
    };
    let due = || Due::Time {
        at: std::time::UNIX_EPOCH,
        zone: "Asia/Seoul".into(),
    };
    let id = sh!(&s, |tx| {
        assert_eq!(milestones::milestone_for(tx, key(), false).await?, None);
        let id = milestones::milestone_for(tx, key(), true).await?.unwrap();
        let matches = milestones::candidates(tx, &slug, None, Some("demo")).await?;
        assert_eq!(matches.len(), 1);
        assert_eq!((matches[0].id, matches[0].occurrence), (id, 2));
        let change = milestones::correct(
            tx,
            id,
            Correction {
                due: due(),
                line_id: evidence,
                origin_key: "one",
                source_key: "start",
            },
        )
        .await?;
        assert!(!change.replayed);
        Ok(id)
    });
    let pid: i32 = q1!(c, "SELECT pg_backend_pid()");
    let (ready, start) = tokio::sync::oneshot::channel();
    let read = s.shared(async |tx| {
        let value = milestones::current(tx, id).await?.unwrap();
        assert_eq!(value.due, due());
        ready.send(()).unwrap();
        wait_for_lock(&**tx, pid).await;
        Ok(())
    });
    let write = async {
        start.await.unwrap();
        let _: Uuid = q1!(c, WRITE, id.0, None::<&str>, evidence, "unknown");
    };
    let (result, ()) = tokio::join!(read, write);
    result.unwrap();
    let value = sh!(&s, |tx| milestones::current(tx, id).await).unwrap();
    assert_eq!(value.due, Due::Unknown);
}
