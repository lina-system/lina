use crate::{db_init, milestones, owner, store};
use lina_core::memory::impact::{self, Input, Request, Scope};
use lina_core::memory::milestones::{ClaimId, Correction, Due, MilestoneId};
use lina_core::memory::ontology::{Comparison, Consumer, Unavailable};
use lina_core::store::Store;
use serde_json::{Value, json};
use std::collections::BTreeSet;
use std::time::{Duration, Instant};
use tokio_postgres::{Client, error::SqlState};
use uuid::Uuid;

const ORIGINAL: (&str, &str) = ("Original", "final_delivery");
const SHARED: &str = "agent_id = '*' AND holder = 'owner'";

fn shared() -> Scope {
    Scope {
        agent: "*".into(),
        holder: "owner".into(),
    }
}

fn task(id: Uuid) -> Consumer {
    Consumer::Task(id.as_u128())
}

fn reminder(id: Uuid) -> Consumer {
    Consumer::Reminder(id.as_u128())
}

fn on(milestone: Uuid) -> Input {
    Input::Milestone(MilestoneId(milestone))
}

async fn milestone(c: &Client, page: i64, (name, kind): (&str, &str)) -> Uuid {
    q1!(c, milestones::MAKE, page, name, kind)
}

/// Correct through the public API and return the event's number and the new claim.
async fn correct(s: &Store, id: Uuid, line: i64, key: &str) -> (i64, ClaimId) {
    let change = sh!(s, |tx| {
        let correction = Correction {
            due: Due::Date("2030-01-23".into()),
            line_id: line,
            origin_key: "owner",
            source_key: key,
        };
        lina_core::memory::milestones::correct(tx, MilestoneId(id), correction).await
    });
    (change.seq.unwrap(), change.claim)
}

/// Bind a new task to the milestone and a new reminder to the task.
async fn bound(s: &Store, milestone: Uuid) -> (Uuid, Uuid) {
    let (t, r) = (Uuid::new_v4(), Uuid::new_v4());
    sh!(s, |tx| {
        assert_eq!(impact::depend(tx, task(t), &on(milestone)).await?.len(), 1);
        let by_task = impact::depend(tx, reminder(r), &Input::Task(t)).await?;
        assert_eq!(by_task.len(), 1);
        Ok(())
    });
    (t, r)
}

async fn affected(
    s: &Store,
    scope: Scope,
    milestone: Uuid,
    seq: i64,
) -> Result<BTreeSet<Consumer>, Unavailable> {
    let request = Request {
        scope,
        milestone: MilestoneId(milestone),
        seq,
    };
    sh!(s, |tx| impact::impact(tx, &request).await)
        .map(|impact| impact.consumers().keys().copied().collect())
}

async fn captures(c: &Client, seq: i64) -> BTreeSet<(String, Uuid)> {
    rows!(c, &format!("SELECT consumer_kind, consumer_id FROM memory.impact_captures WHERE {SHARED} AND seq = $1"), seq
        => |r| (r.get(0), r.get(1)))
    .into_iter()
    .collect()
}

async fn ops(c: &Client, seq: i64) -> Vec<String> {
    rows!(
        c,
        &format!(
            "SELECT e->>'op' FROM memory.graph_events, jsonb_array_elements(changes) WITH ORDINALITY AS x(e, n)
             WHERE {SHARED} AND seq = $1 ORDER BY n"
        ),
        seq
    )
}

/// Every number up to the counter has exactly one event.
async fn assert_contiguous(c: &Client) {
    let broken: i64 = q1!(
        c,
        "SELECT count(*) FROM memory.graph_scopes s WHERE s.last_seq <> (SELECT count(*) FROM memory.graph_events e
             WHERE e.agent_id = s.agent_id AND e.holder = s.holder AND e.seq BETWEEN 1 AND s.last_seq)
         OR EXISTS (SELECT FROM memory.graph_events e
             WHERE e.agent_id = s.agent_id AND e.holder = s.holder AND e.seq > s.last_seq)"
    );
    assert_eq!(broken, 0);
}

#[tokio::test]
async fn a_correction_captures_only_the_consumers_of_its_own_milestone() {
    let db = db_init("impact_example", &["a"]);
    let c = owner(&db).await;
    let s = store(&db, 2).await;
    let page = milestones::project(&c, false).await;
    let line = milestones::line(&c, "*").await;
    let mut ids = Vec::new();
    for key in [("Original", "demo"), ORIGINAL, ("Remix", "final_delivery")] {
        let id = milestone(&c, page, key).await;
        let (seq, _) = correct(&s, id, line, "first").await;
        assert_eq!(ops(&c, seq).await, ["link"]);
        ids.push(id);
    }
    let (demo, last, remix) = (ids[0], ids[1], ids[2]);
    bound(&s, demo).await;
    let (t, r) = bound(&s, last).await;
    // The remix task has the same id as the final milestone, and a reminder of its own.
    sh!(&s, |tx| {
        impact::depend(tx, task(last), &on(remix)).await?;
        impact::depend(tx, reminder(Uuid::new_v4()), &Input::Task(last)).await
    });

    let (seq, _) = correct(&s, last, line, "second").await;
    assert_eq!(ops(&c, seq).await, ["unlink", "link"]);
    let both = BTreeSet::from([("task".to_owned(), t), ("reminder".to_owned(), r)]);
    assert_eq!(captures(&c, seq).await, both);
    let request = Request {
        scope: shared(),
        milestone: MilestoneId(last),
        seq,
    };
    let current = sh!(&s, |tx| impact::current(tx, &request).await).unwrap();
    let consumers: BTreeSet<_> = current.bindings.iter().map(|b| b.consumer).collect();
    assert_eq!(consumers, BTreeSet::from([task(t), reminder(r)]));
    assert_eq!(affected(&s, shared(), last, seq).await.unwrap(), consumers);

    // A replay finds the same event and writes none.
    assert_eq!(correct(&s, last, line, "second").await.0, seq);
    assert_contiguous(&c).await;
    let error = c
        .execute(
            "INSERT INTO memory.graph_events(agent_id, holder, seq, changes) VALUES ('*', 'owner', 99, '[null]')",
            &[],
        )
        .await
        .unwrap_err();
    assert_eq!(error.code(), Some(&SqlState::CHECK_VIOLATION));
}

#[tokio::test]
async fn concurrent_and_failed_corrections_leave_no_gap() {
    let db = db_init("impact_numbers", &["a"]);
    let c = owner(&db).await;
    let s = store(&db, 20).await;
    let page = milestones::project(&c, false).await;
    let line = milestones::line(&c, "*").await;
    let id = milestone(&c, page, ORIGINAL).await;
    let (t, r) = bound(&s, id).await;
    let mut tasks = tokio::task::JoinSet::new();
    for n in 0..20 {
        let s = s.clone();
        tasks.spawn(async move {
            let (seq, _) = correct(&s, id, line, &format!("round-{n}")).await;
            (seq, affected(&s, shared(), id, seq).await)
        });
    }
    let mut seqs = BTreeSet::new();
    while let Some(done) = tasks.join_next().await {
        let (seq, found) = done.unwrap();
        seqs.insert(seq);
        // A read that another correction overtakes may give up, and never returns a partial set.
        match found {
            Ok(found) => assert_eq!(found, BTreeSet::from([task(t), reminder(r)])),
            Err(_) => assert_ne!(seq, 22, "nothing overtakes the last one"),
        }
    }
    assert_eq!(seqs, (3..=22).collect());

    batch!(c, "BEGIN");
    let _: Uuid = q1!(c, milestones::WRITE, id, "2030-02-01", line, "failed");
    batch!(c, "ROLLBACK");
    assert_eq!(correct(&s, id, line, "after").await.0, 23);
    assert_contiguous(&c).await;
}

#[tokio::test]
async fn a_correction_racing_a_forget_never_deadlocks() {
    let db = db_init("impact_race", &["a"]);
    let c = owner(&db).await;
    let other = owner(&db).await;
    let s = store(&db, 2).await;
    let page = milestones::project(&c, false).await;
    let kept = milestones::line(&c, "*").await;
    let id = milestone(&c, page, ORIGINAL).await;
    bound(&s, id).await;
    for n in 0..20 {
        let doomed = milestones::line(&c, "*").await;
        correct(&s, id, doomed, &format!("old-{n}")).await;
        let key = format!("new-{n}");
        tokio::time::timeout(Duration::from_secs(20), async {
            tokio::join!(correct(&s, id, kept, &key), async {
                ex!(other, "DELETE FROM memory.lines WHERE line_id = $1", doomed)
            })
        })
        .await
        .expect("both finish");
        assert_contiguous(&c).await;
        let links: i64 = cnt!(
            c,
            "memory.dependencies d JOIN memory.claims c ON c.claim_id = d.input_id AND c.replaced_at IS NULL
             WHERE d.consumer_id = $1 AND d.ended_seq IS NULL",
            id
        );
        assert_eq!(links, 1);
    }
}

#[tokio::test]
async fn an_open_forget_blocks_no_other_milestone_and_no_bind() {
    let db = db_init("impact_open_forget", &["a"]);
    let c = owner(&db).await;
    let s = store(&db, 1).await;
    let page = milestones::project(&c, false).await;
    let (first, second) = (
        milestones::line(&c, "*").await,
        milestones::line(&c, "*").await,
    );
    let forgotten = milestone(&c, page, ORIGINAL).await;
    let other = milestone(&c, page, ("Remix", "final_delivery")).await;
    correct(&s, forgotten, first, "only").await;
    let (t, r) = bound(&s, forgotten).await;
    let gone = milestones::project_named(&c, "Single").await;
    let on_gone = milestone(&c, gone, ORIGINAL).await;
    let (_, kept) = correct(&s, on_gone, milestones::line(&c, "*").await, "only").await;

    // A forget of several items holds its first ones while it reaches for the next, and for the event lock.
    batch!(c, "BEGIN");
    ex!(c, "DELETE FROM memory.lines WHERE line_id = $1", first);
    ex!(c, "DELETE FROM memory.pages WHERE page_id = $1", gone);
    let current = tokio::time::timeout(Duration::from_secs(20), async {
        correct(&s, other, second, "meanwhile").await;
        bound(&s, other).await;
        sh!(&s, |tx| {
            lina_core::memory::milestones::current(tx, MilestoneId(on_gone)).await
        })
    })
    .await
    .expect("nothing waits for the open forget");
    assert_eq!(current.unwrap().id, kept);
    ex!(c, "DELETE FROM memory.lines WHERE line_id = $1", second);
    batch!(c, "COMMIT");

    assert_eq!(cnt!(c, "memory.claims"), 0);
    let waiting = sh!(&s, |tx| impact::unsettled(tx).await);
    let waiting: BTreeSet<_> = waiting.into_iter().map(|(who, ..)| who).collect();
    assert!(waiting.is_superset(&BTreeSet::from([task(t), reminder(r)])));
    assert_eq!(waiting.len(), 4);
    assert_contiguous(&c).await;
}

#[tokio::test]
async fn losing_the_last_evidence_captures_the_consumers_and_ends_the_link() {
    let db = db_init("impact_forget", &["a"]);
    let c = owner(&db).await;
    let s = store(&db, 1).await;
    let page = milestones::project(&c, false).await;
    let line = milestones::line(&c, "*").await;
    let id = milestone(&c, page, ORIGINAL).await;
    let (_, claim) = correct(&s, id, line, "only").await;
    let (t, r) = bound(&s, id).await;
    let both = BTreeSet::from([("task".to_owned(), t), ("reminder".to_owned(), r)]);
    let before: i64 = q1!(
        c,
        &format!("SELECT last_seq FROM memory.graph_scopes WHERE {SHARED}")
    );
    ex!(c, "DELETE FROM memory.lines WHERE line_id = $1", line);
    assert_eq!(ops(&c, before + 1).await, ["unlink"]);
    assert_eq!(captures(&c, before + 1).await, both);
    assert_eq!(
        cnt!(
            c,
            "memory.dependencies WHERE input_id = $1 AND ended_seq IS NULL",
            claim.0
        ),
        0
    );
    assert_eq!(cnt!(c, "memory.graph_events WHERE seq > $1", before), 1);

    // A new claim has no old one to walk from and still reaches both.
    let again = milestones::line(&c, "*").await;
    let (seq, _) = correct(&s, id, again, "again").await;
    assert_eq!(ops(&c, seq).await, ["link"]);
    assert_eq!(captures(&c, seq).await, both);

    // Deleting the page removes the milestone before its claim's evidence.
    ex!(c, "DELETE FROM memory.pages WHERE page_id = $1", page);
    let last: BTreeSet<(String, Uuid)> = rows!(
        c,
        "SELECT consumer_kind, consumer_id FROM memory.impact_captures WHERE seq > $1", seq
        => |r| (r.get(0), r.get(1)))
    .into_iter()
    .collect();
    assert_eq!(last, both);
    assert_eq!(
        cnt!(
            c,
            "memory.dependencies WHERE ended_seq IS NULL AND input_kind <> 'task'"
        ),
        0
    );
    assert_contiguous(&c).await;
}

#[tokio::test]
async fn a_claim_forgotten_and_recorded_again_in_one_transaction_survives() {
    let db = db_init("impact_again", &["a"]);
    let c = owner(&db).await;
    let s = store(&db, 1).await;
    let page = milestones::project(&c, false).await;
    let id = milestone(&c, page, ORIGINAL).await;
    let (old, new) = (
        milestones::line(&c, "*").await,
        milestones::line(&c, "*").await,
    );
    correct(&s, id, old, "same").await;
    let (t, r) = bound(&s, id).await;
    batch!(c, "BEGIN");
    ex!(c, "DELETE FROM memory.lines WHERE line_id = $1", old);
    let claim: Uuid = q1!(c, milestones::WRITE, id, "2030-02-01", new, "same");
    batch!(c, "COMMIT");
    // One replacement after the first claim and two links. The deletion at commit has nothing left to end.
    assert_eq!(ops(&c, 4).await, ["unlink", "link"]);
    assert_eq!(ops(&c, 5).await, Vec::<String>::new());
    let current = sh!(&s, |tx| {
        lina_core::memory::milestones::current(tx, MilestoneId(id)).await
    });
    assert_eq!(current.unwrap().id, ClaimId(claim));
    let waiting = sh!(&s, |tx| impact::unsettled(tx).await);
    let waiting: BTreeSet<_> = waiting.into_iter().map(|(who, ..)| who).collect();
    assert_eq!(waiting, BTreeSet::from([task(t), reminder(r)]));
    let links: Vec<Uuid> = rows!(
        c,
        "SELECT input_id FROM memory.dependencies WHERE consumer_id = $1 AND ended_seq IS NULL",
        id
    );
    assert_eq!(links, [claim]);
    assert_contiguous(&c).await;
}

#[tokio::test]
async fn a_revision_without_its_run_is_unavailable_and_an_empty_one_is_not() {
    let db = db_init("impact_zero", &["a"]);
    let c = owner(&db).await;
    let s = store(&db, 1).await;
    let page = milestones::project(&c, false).await;
    let line = milestones::line(&c, "*").await;
    let id = milestone(&c, page, ORIGINAL).await;
    let (seq, _) = correct(&s, id, line, "first").await;
    let captured: i32 = q1!(
        c,
        "SELECT captured FROM memory.impact_runs WHERE seq = $1",
        seq
    );
    assert_eq!(captured, 0);
    assert_eq!(
        affected(&s, shared(), id, seq).await.unwrap(),
        BTreeSet::new()
    );
    ex!(c, "DELETE FROM memory.impact_runs WHERE seq = $1", seq);
    let missing = affected(&s, shared(), id, seq).await.unwrap_err();
    assert_eq!(missing.comparison, Comparison::PostgresOnly);
}

#[tokio::test]
async fn a_selector_that_matched_nothing_is_captured_by_the_first_match() {
    let db = db_init("impact_selector", &["a"]);
    let c = owner(&db).await;
    let s = store(&db, 1).await;
    let page = milestones::project(&c, false).await;
    let line = milestones::line(&c, "*").await;
    let earlier = milestone(&c, page, ORIGINAL).await;
    let (used, waiting) = (Uuid::new_v4(), Uuid::new_v4());
    let remix = Input::Matching {
        project_page_id: page,
        deliverable: "Remix".into(),
        kind: "final_delivery".into(),
    };
    sh!(&s, |tx| {
        impact::depend(tx, task(used), &on(earlier)).await?;
        let kept = impact::depend(tx, task(waiting), &remix).await?;
        // Asking again returns the same row and writes no event.
        assert_eq!(impact::depend(tx, task(waiting), &remix).await?, kept);
        Ok(())
    });
    assert_eq!(ops(&c, 2).await, Vec::<String>::new());
    let (first, _) = correct(&s, earlier, line, "first").await;
    assert_eq!(
        captures(&c, first).await,
        BTreeSet::from([("task".to_owned(), used)])
    );
    sh!(&s, |tx| impact::undepend(tx, task(used), &on(earlier))
        .await);

    let id = milestone(&c, page, ("Remix", "final_delivery")).await;
    let (seq, _) = correct(&s, id, line, "match").await;
    let request = Request {
        scope: shared(),
        milestone: MilestoneId(id),
        seq,
    };
    let (prior, current, matches) = sh!(&s, |tx| Ok((
        impact::prior(tx, &request).await?.unwrap(),
        impact::current(tx, &request).await?.unwrap(),
        impact::new_matches(tx, &request).await?.unwrap(),
    )));
    let counts = [&prior, &current, &matches].map(|uses| uses.bindings.len());
    assert_eq!(counts, [1, 0, 1]);
    assert_eq!(
        affected(&s, shared(), id, seq).await.unwrap(),
        BTreeSet::from([task(used), task(waiting)])
    );
    // A later revision keeps the unsettled match, now as an earlier use.
    let (next, _) = correct(&s, earlier, line, "later").await;
    assert_eq!(
        affected(&s, shared(), earlier, next).await.unwrap(),
        BTreeSet::from([task(used), task(waiting)])
    );
}

#[tokio::test]
async fn a_forgotten_page_takes_its_descriptions_along() {
    let db = db_init("impact_described", &["a"]);
    let c = owner(&db).await;
    let s = store(&db, 1).await;
    let page = milestones::project(&c, false).await;
    let (waiting, gone, r) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
    let secret = Input::Matching {
        project_page_id: page,
        deliverable: "Secret".into(),
        kind: "other".into(),
    };
    sh!(&s, |tx| {
        impact::depend(tx, task(waiting), &secret).await?;
        impact::depend(tx, reminder(r), &Input::Task(waiting)).await?;
        impact::depend(tx, task(gone), &secret).await?;
        impact::undepend(tx, task(gone), &secret).await
    });
    ex!(c, "DELETE FROM memory.pages WHERE page_id = $1", page);
    assert_eq!(cnt!(c, "memory.dependencies WHERE selector IS NOT NULL"), 0);
    let open = sh!(&s, |tx| impact::unsettled(tx).await);
    let open: BTreeSet<_> = open.into_iter().map(|(who, ..)| who).collect();
    assert_eq!(open, BTreeSet::from([task(waiting), reminder(r)]));
    assert_contiguous(&c).await;
}

#[tokio::test]
async fn another_person_registers_no_task_or_reminder() {
    let db = db_init("impact_person", &["a"]);
    let c = owner(&db).await;
    let person: i64 = q1!(
        c,
        "INSERT INTO memory.people(name) VALUES ('Mina') RETURNING person_id"
    );
    batch!(c, &format!("SET lina.holder = 'roster:{person}'"));
    let page = milestones::project(&c, false).await;
    let id = milestone(&c, page, ORIGINAL).await;
    for (kind, field) in [("task", "due"), ("reminder", "deliver_at")] {
        let registered: i64 = q1!(
            c,
            "SELECT count(*) FROM memory.depend($1, gen_random_uuid(), $2, 'milestone', $3, NULL)",
            kind,
            field,
            id
        );
        assert_eq!(registered, 0, "{kind}");
    }
}

#[tokio::test]
async fn a_page_that_stopped_being_a_project_waits_for_an_open_description() {
    let db = db_init("impact_retyped", &["a"]);
    let c = owner(&db).await;
    let other = owner(&db).await;
    let s = store(&db, 1).await;
    let page = milestones::project(&c, false).await;
    let waiting = Uuid::new_v4();
    let pid: i32 = q1!(other, "SELECT pg_backend_pid()");
    batch!(c, "BEGIN");
    ex!(
        c,
        "SELECT memory.depend('task', $1, 'due', 'milestone', NULL,
             jsonb_build_object('page_id', $2::bigint, 'deliverable', 'Secret', 'kind', 'other'))",
        waiting,
        page
    );
    ex!(
        other,
        "UPDATE memory.pages SET type = 'concept' WHERE page_id = $1",
        page
    );
    tokio::join!(
        async {
            milestones::locking::wait_for_lock(&c, pid).await;
            batch!(c, "COMMIT");
        },
        async {
            ex!(other, "DELETE FROM memory.pages WHERE page_id = $1", page);
        }
    );
    assert_eq!(cnt!(c, "memory.dependencies WHERE selector IS NOT NULL"), 0);
    let open = sh!(&s, |tx| impact::unsettled(tx).await);
    let open: BTreeSet<_> = open.into_iter().map(|(who, ..)| who).collect();
    assert_eq!(open, BTreeSet::from([task(waiting)]));
}

#[tokio::test]
async fn the_shared_scope_is_locked_before_an_agent_that_sorts_first() {
    let db = db_init("impact_lock_order", &["a"]);
    let c = owner(&db).await;
    let writer = owner(&db).await;
    const LOCK: &str = "SELECT memory.lock_graph_scopes('{}', '{}')";
    batch!(writer, "SET lina.agent_id = '#a'");
    batch!(writer, LOCK);
    let pid: i32 = q1!(writer, "SELECT pg_backend_pid()");
    batch!(
        c,
        "BEGIN; SELECT FROM memory.graph_scopes WHERE agent_id = '*' FOR UPDATE"
    );
    let (locked, own) = tokio::join!(writer.batch_execute(LOCK), async {
        milestones::locking::wait_for_lock(&c, pid).await;
        let own = c
            .batch_execute(
                "SELECT FROM memory.graph_scopes WHERE agent_id = '#a' FOR UPDATE NOWAIT",
            )
            .await;
        batch!(c, "ROLLBACK");
        own
    });
    locked.unwrap();
    own.expect("a waiting writer holds no scope of its own yet");
}

#[tokio::test]
async fn unsettled_captures_outlive_their_link_until_the_applied_revision_settles_them() {
    let db = db_init("impact_unsettled", &["a"]);
    let c = owner(&db).await;
    let s = store(&db, 1).await;
    let page = milestones::project(&c, false).await;
    let line = milestones::line(&c, "*").await;
    let (a, b) = (
        milestone(&c, page, ORIGINAL).await,
        milestone(&c, page, ("Remix", "final_delivery")).await,
    );
    let t = Uuid::new_v4();
    let (by_a, by_b) = sh!(&s, |tx| Ok((
        impact::depend(tx, task(t), &on(a)).await?[0],
        impact::depend(tx, task(t), &on(b)).await?[0],
    )));
    let (first, _) = correct(&s, a, line, "a-1").await;
    sh!(&s, |tx| impact::undepend(tx, task(t), &on(a)).await);
    let (second, _) = correct(&s, a, line, "a-2").await;
    assert_eq!(captures(&c, second).await, BTreeSet::new());
    assert_eq!(
        affected(&s, shared(), a, second).await.unwrap(),
        BTreeSet::from([task(t)])
    );
    // Binding A is gone and B is current: one task, both bindings.
    let (third, _) = correct(&s, b, line, "b-1").await;
    let request = Request {
        scope: shared(),
        milestone: MilestoneId(b),
        seq: third,
    };
    let found = sh!(&s, |tx| impact::impact(tx, &request).await).unwrap();
    let both = BTreeSet::from([by_a.0.as_u128(), by_b.0.as_u128()]);
    assert_eq!(
        found.consumers().iter().collect::<Vec<_>>(),
        [(&task(t), &both)]
    );

    // Applying the first revision leaves the later one's fence up.
    let (one, still, two, open) = sh!(&s, |tx| Ok((
        impact::settle(tx, &shared(), task(t), first).await?,
        impact::fenced(tx, task(t)).await?,
        impact::settle(tx, &shared(), task(t), third).await?,
        impact::fenced(tx, task(t)).await?,
    )));
    assert_eq!((one, still, two, open), (1, true, 1, false));
}

#[tokio::test]
async fn the_fence_waits_for_a_correction_that_is_still_open() {
    let db = db_init("impact_fence", &["a"]);
    let c = owner(&db).await;
    let s = store(&db, 1).await;
    let page = milestones::project(&c, false).await;
    let line = milestones::line(&c, "*").await;
    let id = milestone(&c, page, ORIGINAL).await;
    let (_, r) = bound(&s, id).await;
    batch!(c, "BEGIN");
    let _: Uuid = q1!(c, milestones::WRITE, id, "2030-02-01", line, "open");
    let (started, pid) = tokio::sync::oneshot::channel();
    let check = s.shared(async |tx| {
        started
            .send(tx.query_one("SELECT pg_backend_pid()", &[]).await?.get(0))
            .unwrap();
        impact::fenced(tx, reminder(r)).await
    });
    let (fenced, ()) = tokio::join!(check, async {
        milestones::locking::wait_for_lock(&c, pid.await.unwrap()).await;
        batch!(c, "COMMIT");
    });
    assert!(fenced.unwrap());
}

#[tokio::test]
async fn one_transaction_checks_its_reminders_in_any_order() {
    let db = db_init("impact_fences", &["a"]);
    let c = owner(&db).await;
    let s = store(&db, 1).await;
    let page = milestones::project(&c, false).await;
    let line = milestones::line(&c, "*").await;
    let id = milestone(&c, page, ORIGINAL).await;
    for _ in 0..2 {
        bound(&s, id).await;
    }
    let ids: Vec<Uuid> = rows!(
        c,
        "SELECT consumer_id FROM memory.dependencies WHERE consumer_kind = 'reminder' ORDER BY dep_id DESC"
    );
    let writer = owner(&db).await;
    let writer_pid: i32 = q1!(writer, "SELECT pg_backend_pid()");
    let (checked, start) = tokio::sync::oneshot::channel();
    let dispatcher = s.shared(async |tx| {
        let first = impact::fenced(tx, reminder(ids[0])).await?;
        checked.send(()).unwrap();
        milestones::locking::wait_for_lock(&**tx, writer_pid).await;
        Ok((first, impact::fenced(tx, reminder(ids[1])).await?))
    });
    let (fenced, _) = tokio::join!(dispatcher, async {
        start.await.unwrap();
        let _: Uuid = q1!(writer, milestones::WRITE, id, "2030-02-01", line, "waits");
    });
    assert_eq!(fenced.unwrap(), (false, false));
    let after = sh!(&s, |tx| impact::fenced(tx, reminder(ids[1])).await);
    assert!(after);
}

#[tokio::test]
async fn an_impact_read_that_the_scope_moved_under_is_repeated() {
    let db = db_init("impact_retry", &["a"]);
    let c = owner(&db).await;
    let s = store(&db, 1).await;
    let page = milestones::project(&c, false).await;
    let line = milestones::line(&c, "*").await;
    let id = milestone(&c, page, ORIGINAL).await;
    let (t, r) = bound(&s, id).await;
    let (seq, _) = correct(&s, id, line, "first").await;
    let request = Request {
        scope: shared(),
        milestone: MilestoneId(id),
        seq,
    };
    // Only the walk reads the links, so this stops the reader after its first pin.
    batch!(c, "BEGIN; LOCK memory.dependencies");
    let (started, pid) = tokio::sync::oneshot::channel();
    let read = s.shared(async |tx| {
        started
            .send(tx.query_one("SELECT pg_backend_pid()", &[]).await?.get(0))
            .unwrap();
        impact::impact(tx, &request).await
    });
    let late = Uuid::new_v4();
    let (found, ()) = tokio::join!(read, async {
        milestones::locking::wait_for_lock(&c, pid.await.unwrap()).await;
        ex!(
            c,
            "SELECT memory.depend('task', $1, 'due', 'milestone', $2, NULL)",
            late,
            id
        );
        batch!(c, "COMMIT");
    });
    let found = found.unwrap().unwrap();
    assert_eq!(
        found.consumers().keys().copied().collect::<BTreeSet<_>>(),
        BTreeSet::from([task(t), reminder(r), task(late)])
    );
}

type Node<'a> = (&'a str, Uuid);

/// Insert current links straight into the table, to build shapes that no public writer makes yet.
async fn link(c: &Client, edges: &[(Node<'_>, Node<'_>)]) {
    let edges: Value = edges
        .iter()
        .map(|((ck, consumer), (ik, input))| json!({"ck": ck, "c": consumer, "ik": ik, "i": input}))
        .collect();
    ex!(c, "INSERT INTO memory.dependencies(agent_id, holder, consumer_kind, consumer_id, field, input_kind, input_id, from_seq)
        SELECT '*', 'owner', e->>'ck', (e->>'c')::uuid, 'due', e->>'ik', (e->>'i')::uuid, 1
        FROM jsonb_array_elements($1::jsonb) AS e", edges);
}

#[tokio::test]
async fn a_walk_returns_exact_bindings_or_reports_that_it_cannot() {
    let db = db_init("impact_walk", &["a"]);
    let c = owner(&db).await;
    let s = store(&db, 1).await;
    let page = milestones::project(&c, false).await;
    let line = milestones::line(&c, "*").await;
    let mut roots = Vec::new();
    for name in ["cycle", "ladder", "deepest", "deeper", "widest", "wider"] {
        let id = milestone(&c, page, (name, "other")).await;
        roots.push((id, correct(&s, id, line, "first").await.0));
    }
    let ids = |n: usize| (0..n).map(|_| Uuid::new_v4()).collect::<Vec<_>>();
    let chain = |root: Uuid, nodes: &[Uuid]| {
        let mut edges = vec![(("task", nodes[0]), ("milestone", root))];
        edges.extend(nodes.windows(2).map(|n| (("task", n[1]), ("task", n[0]))));
        edges
    };
    let current = async |(id, seq): (Uuid, i64)| {
        let request = Request {
            scope: shared(),
            milestone: MilestoneId(id),
            seq,
        };
        let start = Instant::now();
        let found = sh!(&s, |tx| impact::current(tx, &request).await);
        (found.map(|uses| uses.bindings.len()), start.elapsed())
    };

    let ring = ids(3);
    let mut edges = chain(roots[0].0, &ring);
    edges.push((("task", ring[0]), ("task", ring[2])));
    link(&c, &edges).await;
    assert_eq!(current(roots[0]).await.0, Some(4));

    // Each of 14 levels has two tasks, and each depends on both tasks of the level above.
    let rungs: Vec<_> = (0..14).map(|_| ids(2)).collect();
    let mut edges: Vec<_> = rungs[0]
        .iter()
        .map(|t| (("task", *t), ("milestone", roots[1].0)))
        .collect();
    for pair in rungs.windows(2) {
        for (lower, upper) in pair[1]
            .iter()
            .flat_map(|l| pair[0].iter().map(move |u| (l, u)))
        {
            edges.push((("task", *lower), ("task", *upper)));
        }
    }
    link(&c, &edges).await;
    let (found, took) = current(roots[1]).await;
    println!("14-level ladder: {took:?}");
    assert_eq!(found, Some(2 + 13 * 4));

    for (root, depth, expected) in [(roots[2], 32, Some(32)), (roots[3], 33, None)] {
        link(&c, &chain(root.0, &ids(depth))).await;
        assert_eq!(current(root).await.0, expected);
    }
    for (root, width, expected) in [(roots[4], 10_000, Some(10_000)), (roots[5], 10_001, None)] {
        let fan: Vec<_> = ids(width)
            .into_iter()
            .map(|t| (("task", t), ("milestone", root.0)))
            .collect();
        link(&c, &fan).await;
        let (found, took) = current(root).await;
        println!("{width} direct consumers: {took:?}");
        assert_eq!(found, expected);
    }
    // The limits bound a read. A correction still captures everyone.
    let start = Instant::now();
    let (seq, _) = correct(&s, roots[5].0, line, "second").await;
    println!("correction with 10001 consumers: {:?}", start.elapsed());
    assert_eq!(captures(&c, seq).await.len(), 10_001);
    affected(&s, shared(), roots[5].0, seq).await.unwrap_err();
}

#[tokio::test]
async fn a_task_used_in_two_scopes_is_captured_only_where_the_milestone_changed() {
    let db = db_init("impact_two_scopes", &["a"]);
    let c = owner(&db).await;
    let s = store(&db, 1).await;
    batch!(c, "SET lina.agent_id = 'a'");
    let private = milestone(&c, milestones::project(&c, true).await, ORIGINAL).await;
    let page = milestones::project_named(&c, "Single").await;
    let open = milestone(&c, page, ORIGINAL).await;
    let (t, r) = (Uuid::new_v4(), Uuid::new_v4());
    sc!(&s, "a", |tx| {
        impact::depend(tx, task(t), &on(private)).await?;
        impact::depend(tx, task(t), &on(open)).await?;
        let reminders = impact::depend(tx, reminder(r), &Input::Task(t)).await?;
        assert_eq!(reminders.len(), 2);
        Ok(())
    });
    let line = milestones::line(&c, "*").await;
    let (seq, _) = correct(&s, open, line, "first").await;
    let captured: i32 = q1!(
        c,
        &format!("SELECT captured FROM memory.impact_runs WHERE {SHARED} AND seq = $1"),
        seq
    );
    assert_eq!(captured, 2);
}

#[tokio::test]
async fn projects_with_one_name_in_two_scopes_never_share_consumers() {
    let db = db_init("impact_scopes", &["a", "b"]);
    let c = owner(&db).await;
    let s = store(&db, 1).await;
    let mut seen = Vec::new();
    for agent in ["a", "b"] {
        batch!(c, &format!("SET lina.agent_id = '{agent}'"));
        let page = milestones::project(&c, true).await;
        let line = milestones::line(&c, agent).await;
        let id = milestone(&c, page, ORIGINAL).await;
        let t = Uuid::new_v4();
        let seq = sc!(&s, agent, |tx| {
            assert_eq!(impact::depend(tx, task(t), &on(id)).await?.len(), 1);
            let correction = Correction {
                due: Due::Unknown,
                line_id: line,
                origin_key: "owner",
                source_key: "first",
            };
            let change =
                lina_core::memory::milestones::correct(tx, MilestoneId(id), correction).await?;
            Ok(change.seq.unwrap())
        });
        // Each scope counts for itself.
        assert_eq!(seq, 2);
        seen.push((agent, id, t, seq));
    }
    for (reader, other) in [(&seen[0], &seen[1]), (&seen[1], &seen[0])] {
        let request = |of: &(&str, Uuid, Uuid, i64)| Request {
            scope: Scope {
                agent: of.0.into(),
                holder: "owner".into(),
            },
            milestone: MilestoneId(of.1),
            seq: of.3,
        };
        let (waiting, own, foreign, scope, bound) = sc!(&s, reader.0, |tx| Ok((
            impact::unsettled(tx).await?,
            impact::impact(tx, &request(reader)).await?,
            impact::impact(tx, &request(other)).await?,
            impact::scope(tx, MilestoneId(other.1)).await?,
            impact::depend(tx, task(reader.2), &on(other.1)).await?,
        )));
        assert_eq!(waiting, [(task(reader.2), request(reader).scope, reader.3)]);
        assert_eq!(
            own.unwrap().consumers().keys().collect::<Vec<_>>(),
            [&task(reader.2)]
        );
        foreign.unwrap_err();
        assert_eq!((scope, bound), (None, vec![]));
    }
}
