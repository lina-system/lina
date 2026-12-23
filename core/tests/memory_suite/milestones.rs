use crate::{db_init, forget::insert_turn_msg, owner, store, turn_extraction::seed_report};
use lina_core::memory::forget::{self, Scope, TargetRef};
use lina_core::memory::milestones::{self, Due, MilestoneId};
use lina_core::store::AgentId;
use tokio_postgres::{Client, error::SqlState};
use uuid::Uuid;

#[path = "milestones/locking.rs"]
pub(crate) mod locking;

pub(crate) async fn project_named(c: &Client, title: &str) -> i64 {
    let slug: String = q1!(
        c,
        "SELECT memory.page_for('project',$1,'{}',false,true)",
        title
    );
    q1!(c, "SELECT page_id FROM memory.pages WHERE slug=$1", slug)
}

pub(crate) async fn project(c: &Client, private: bool) -> i64 {
    let slug: String = q1!(
        c,
        "SELECT memory.page_for('project','Album','{}',$1,true)",
        private
    );
    q1!(c, "SELECT page_id FROM memory.pages WHERE slug=$1", slug)
}

pub(crate) async fn line(c: &Client, scope: &str) -> i64 {
    q1!(
        c,
        "INSERT INTO memory.lines(agent_id,at,grade,text,who)
           VALUES ($1,'2026-01-01','owner','Delivery','person:owner') RETURNING line_id",
        scope
    )
}

pub(crate) const MAKE: &str = "SELECT memory.milestone_for($1,$2,$3,1,true)";
pub(crate) const WRITE: &str = "SELECT claim,replayed FROM memory.correct_milestone(
    $1,NULL,$2::text::date,NULL,$3,'original',$4)";

#[tokio::test]
async fn replacement_and_replay_preserve_the_other_deliveries_and_history() {
    let db = db_init("milestone_history", &["a"]);
    let c = owner(&db).await;
    let page = project(&c, false).await;
    let evidence = line(&c, "*").await;
    let mut ids = Vec::new();
    for (name, kind) in [
        ("Original", "demo"),
        ("Original", "final_delivery"),
        ("Remix", "final_delivery"),
    ] {
        let id: Uuid = q1!(c, MAKE, page, name, kind);
        let claim: Uuid = q1!(c, WRITE, id, "2026-03-06", evidence, "first");
        ids.push((id, claim));
    }
    let (id, old) = ids[1];
    let new: Uuid = q1!(c, WRITE, id, "2026-03-04", evidence, "second");
    let replay = c
        .query_one(WRITE, &[&id, &"2026-03-06", &evidence, &"first"])
        .await
        .unwrap();
    assert_eq!(replay.get::<_, Uuid>(0), old);
    assert!(replay.get::<_, bool>(1));
    assert_eq!(cnt!(c, "memory.claims"), 4);
    let s = store(&db, 1).await;
    let cutoff = q1!(
        c,
        "SELECT recorded_at FROM memory.claims WHERE claim_id=$1",
        new
    );
    for (milestone, first) in ids {
        let current: Uuid = q1!(
            c,
            "SELECT claim_id FROM memory.milestone_due($1,'infinity')",
            milestone
        );
        assert_eq!(current, if milestone == id { new } else { first });
        let value = sh!(&s, |tx| milestones::due_at(
            tx,
            MilestoneId(milestone),
            cutoff
        )
        .await)
        .unwrap();
        assert_eq!(value.id.0, current);
        assert_eq!(
            value.due,
            Due::Date(
                if milestone == id {
                    "2026-03-04"
                } else {
                    "2026-03-06"
                }
                .into()
            )
        );
    }
    for (offset, date) in [(0, "2026-03-04"), (-1, "2026-03-06")] {
        let value: String = q1!(c,"SELECT due_date::text FROM memory.milestone_due($1,
            (SELECT recorded_at FROM memory.claims WHERE claim_id=$2) + $3::int * interval '1 microsecond')",id,new,offset);
        assert_eq!(value, date);
    }
}

#[tokio::test]
async fn a_due_time_needs_a_zone_and_excludes_a_date() {
    let db = db_init("milestone_types", &["a"]);
    let c = owner(&db).await;
    let id: Uuid = q1!(c, MAKE, project(&c, false).await, "Original", "demo");
    for (date, zone) in [(Some("2026-03-06"), Some("UTC")), (None, None)] {
        let error = c
            .execute(
                "INSERT INTO memory.claims(milestone_id,due_at,due_date,zone,source_key)
            VALUES ($1,'2026-03-06 12:00Z',$2::text::date,$3,'bad')",
                &[&id, &date, &zone],
            )
            .await
            .unwrap_err();
        assert_eq!(error.code(), Some(&SqlState::CHECK_VIOLATION));
    }
}

#[tokio::test]
async fn private_claims_hide_from_peers_and_reject_foreign_lines() {
    let db = db_init("milestone_access", &["a", "b"]);
    let c = owner(&db).await;
    batch!(c, "SET lina.agent_id='a'");
    let page = project(&c, true).await;
    let app = crate::connect_pg(&db.app_dsn()).await;
    batch!(app, "SET lina.agent_id='a'");
    let id: Uuid = q1!(app, MAKE, page, "Original", "demo");
    let foreign = line(&c, "b").await;
    let error = app
        .query_one(WRITE, &[&id, &"2026-03-06", &foreign, &"bad"])
        .await
        .unwrap_err();
    assert_eq!(error.code(), Some(&SqlState::INSUFFICIENT_PRIVILEGE));
    let claim: Uuid = q1!(app, WRITE, id, "2026-03-06", line(&c, "a").await, "own");
    let support = "SELECT memory.support_claim($1,$2,'foreign')";
    let added: bool = q1!(app, support, claim, foreign);
    assert!(!added);
    batch!(app, "SET lina.agent_id='b'");
    let added: bool = q1!(app, support, claim, foreign);
    assert!(!added);
    let hidden: Option<Uuid> = q1!(app, MAKE, page, "Original", "demo");
    assert_eq!(hidden, None);
    assert_eq!(cnt!(app, "memory.milestone_due($1,'infinity')", id), 0);
    for table in [
        "memory.milestones",
        "memory.claims",
        "memory.claim_evidence",
    ] {
        let writable: bool = q1!(
            app,
            "SELECT has_table_privilege(current_user,$1::text,'INSERT,UPDATE,DELETE')",
            table
        );
        assert!(!writable);
        assert_eq!(cnt!(app, table), 0);
        assert_eq!(cnt!(c, table), 1);
    }
}

#[tokio::test]
async fn forgetting_any_source_removes_its_claim_without_reviving_the_previous_one() {
    for path in ["line", "message", "source", "span", "page"] {
        let db = db_init(&format!("milestone_{path}"), &["a"]);
        let c = owner(&db).await;
        let source = seed_report(&c, "Acme sent crates.").await;
        let span: i64 = q1!(c, "SELECT memory.add_span($1,0,16)", source);
        let page = project(&c, false).await;
        let slug: String = q1!(c, "SELECT slug FROM memory.pages WHERE page_id=$1", page);
        let cited: i64 = q1!(
            c,
            "SELECT memory.add_line($1,NULL,'2026-01-01','Sent crates','{}',ARRAY[$2::bigint],'read')",
            slug,
            span
        );
        let id: Uuid = q1!(c, MAKE, page, "Original", "demo");
        let _: Uuid = q1!(c, WRITE, id, "2026-03-06", line(&c, "*").await, "old");
        let claim: Uuid = q1!(c, WRITE, id, "2026-03-04", cited, "new");
        let target = match path {
            "line" => TargetRef::Line(cited),
            "message" => TargetRef::Message("report".into()),
            "source" => TargetRef::Source(source),
            "span" => TargetRef::Span(span),
            "page" => TargetRef::Page(slug),
            _ => unreachable!(),
        };
        let conv = q1!(
            c,
            "SELECT conversation_id FROM talk.conversations WHERE kind='app'"
        );
        let name = target.display();
        let (turn, _, _) = insert_turn_msg(
            &c,
            conv,
            "a",
            "running",
            "a:forget",
            Some("person:owner"),
            &format!("Forget {name}."),
        )
        .await;
        let out = forget::run(
            &store(&db, 1).await,
            None,
            &AgentId::new("a"),
            turn,
            &[target],
            Scope::Item,
        )
        .await
        .unwrap();
        assert_eq!(out.forgotten, [name]);
        assert_eq!(
            cnt!(c, "memory.claims WHERE claim_id=$1", claim),
            0,
            "{path}"
        );
        assert_eq!(
            cnt!(c, "memory.milestone_due($1,'infinity')", id),
            0,
            "{path}"
        );
        assert_eq!(cnt!(c, "memory.claims"), i64::from(path != "page"));
    }
}
