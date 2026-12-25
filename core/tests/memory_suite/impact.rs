use std::collections::{BTreeMap, BTreeSet};
use std::time::Instant;

use crate::forget::{insert_turn_msg, repository};
use crate::milestones::{MAKE, WRITE, line, project};
use crate::{cli_ok, db_init, lina_cli, open_conv, owner, store, tmp_dir};
use chrono::TimeDelta;
use futures_util::future::join_all;
use lina_core::Tools;
use lina_core::channels::intake;
use lina_core::forge::{Author, BRAIN, Change, Forge};
use lina_core::goals::{self, DeadlineError, DeadlineSpec, GoalId, NewTask, TaskKind};
use lina_core::memory::briefing;
use lina_core::memory::forget::{self, Scope, TargetRef};
use lina_core::memory::impact::{self, Input, Root, Scope as ImpactScope};
use lina_core::memory::milestones::{self, MilestoneId};
use lina_core::memory::ontology::{Comparison, Consumer};
use lina_core::memory::pages;
use lina_core::store::{AgentId, Store};
use lina_core::talk::background::{self, Background};
use lina_core::talk::{self, TestServices, Turn, presend};
use serde_json::{Value, json};
use tokio_postgres::{Client, error::SqlState};
use uuid::Uuid;

const SHARED: ImpactScope = ImpactScope {
    agent_id: "*",
    holder: "owner",
};

type Consumers = BTreeMap<Consumer, BTreeSet<u128>>;

const SEQ: &str =
    "SELECT seq,claim FROM memory.correct_milestone($1,NULL,$2::text::date,NULL,$3,'original',$4)";
const LINK: &str = "INSERT INTO memory.dependencies
    (agent_id,holder,consumer_kind,consumer_id,field,input_kind,input_id,from_seq)
    VALUES ('*','owner',$1,$2,'due',$3,$4,1) RETURNING dep_id";

fn task(id: Uuid) -> Consumer {
    Consumer::Task(id.as_u128())
}

fn reminder(id: Uuid) -> Consumer {
    Consumer::Reminder(id.as_u128())
}

fn uses(expected: &[(Consumer, &[Uuid])]) -> Consumers {
    expected
        .iter()
        .map(|(consumer, deps)| (*consumer, deps.iter().map(Uuid::as_u128).collect()))
        .collect()
}

async fn correct(c: &Client, milestone: Uuid, due: &str, evidence: i64, key: &str) -> (i64, Uuid) {
    let row = c
        .query_one(SEQ, &[&milestone, &due, &evidence, &key])
        .await
        .unwrap();
    (row.get(0), row.get(1))
}

async fn depend(s: &Store, consumer: Consumer, input: Input) -> Uuid {
    sc!(s, "a", |tx| impact::depend(tx, consumer, &input).await).unwrap()
}

async fn found(s: &Store, seq: i64, root: Root) -> Option<Consumers> {
    let read = sc!(s, "a", |tx| impact::impact(tx, SHARED, seq, root).await);
    read.ok().map(|impact| {
        assert_eq!(impact.comparison(), Comparison::PostgresOnly);
        impact.consumers().clone()
    })
}

async fn fenced(s: &Store, agent: &str, consumers: &[Consumer]) -> BTreeSet<Consumer> {
    sc!(s, agent, |tx| impact::fenced(tx, consumers).await)
}

/// Waits until any transaction blocks the backend `pid`.
async fn blocked(c: &Client, pid: i32) {
    tokio::time::timeout(std::time::Duration::from_secs(10), async {
        loop {
            let waits: bool = q1!(c, "SELECT cardinality(pg_blocking_pids($1)) > 0", pid);
            if waits {
                break;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("the backend must wait for a lock");
}

/// Waits until `n` backends of this database wait for a lock.
pub(crate) async fn waiting(c: &Client, n: i64) {
    tokio::time::timeout(std::time::Duration::from_secs(10), async {
        loop {
            // A transaction keeps the first list of backends it read.
            ex!(c, "SELECT pg_stat_clear_snapshot()");
            let waits: i64 = q1!(
                c,
                "SELECT count(*) FROM pg_stat_activity
                 WHERE datname=current_database() AND cardinality(pg_blocking_pids(pid)) > 0"
            );
            if waits >= n {
                break;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("the backends must wait for a lock");
}

async fn captured(c: &Client, seq: i64) -> Vec<(String, Uuid)> {
    rows!(c, "SELECT consumer_kind,consumer_id FROM memory.impact_captures
        WHERE agent_id='*' AND seq=$1 ORDER BY 1 DESC,2", seq => |r| (r.get(0), r.get(1)))
}

async fn operations(c: &Client, seq: i64) -> Vec<String> {
    let changes: Value = q1!(
        c,
        "SELECT changes FROM memory.graph_events WHERE agent_id='*' AND seq=$1",
        seq
    );
    changes
        .as_array()
        .unwrap()
        .iter()
        .map(|change| change["op"].as_str().unwrap().to_owned())
        .collect()
}

async fn assert_numbered(c: &Client) {
    let (events, last): (Vec<i64>, i64) = (
        rows!(
            c,
            "SELECT seq FROM memory.graph_events WHERE agent_id='*' ORDER BY seq"
        ),
        q1!(
            c,
            "SELECT last_seq FROM memory.graph_scopes WHERE agent_id='*'"
        ),
    );
    assert_eq!(events, (1..=last).collect::<Vec<_>>());
}

#[tokio::test]
async fn each_change_writes_one_numbered_event_and_a_failure_or_replay_takes_none() {
    let db = db_init("impact_events", &["a"]);
    let c = owner(&db).await;
    let evidence = line(&c, "*").await;
    let id: Uuid = q1!(c, MAKE, project(&c, false).await, "Original", "demo");

    let first = correct(&c, id, "2026-03-06", evidence, "first").await;
    assert_eq!((first.0, operations(&c, 1).await), (1, vec!["link".into()]));
    let (seq, _) = correct(&c, id, "2026-03-07", evidence, "second").await;
    assert_eq!(
        (seq, operations(&c, 2).await),
        (2, vec!["unlink".into(), "link".into()])
    );
    let error = c
        .execute(
            "INSERT INTO memory.graph_events(agent_id,holder,seq,changes) VALUES ('*','owner',3,'[null]')",
            &[],
        )
        .await
        .unwrap_err();
    assert_eq!(error.code(), Some(&SqlState::CHECK_VIOLATION));

    // A time without a zone fails after the number is taken.
    c.query_one(
        "SELECT FROM memory.correct_milestone($1,now(),NULL,NULL,$2,'original','bad')",
        &[&id, &evidence],
    )
    .await
    .unwrap_err();
    assert_eq!(
        correct(&c, id, "2026-03-06", evidence, "first").await,
        first
    );
    let (seq, _) = correct(&c, id, "2026-03-08", evidence, "third").await;
    assert_eq!(seq, 3);

    let clients = join_all((0..20).map(|_| owner(&db))).await;
    let mut seqs: Vec<i64> = join_all(clients.iter().enumerate().map(async |(n, client)| {
        correct(client, id, "2026-04-01", evidence, &format!("race {n}"))
            .await
            .0
    }))
    .await;
    seqs.sort_unstable();
    assert_eq!(seqs, (4..24).collect::<Vec<_>>());
    assert_numbered(&c).await;
    assert_eq!(cnt!(c, "memory.impact_runs WHERE captured=0"), 23);
}

#[tokio::test]
async fn corrections_racing_a_forget_of_the_same_evidence_never_deadlock_or_skip_a_number() {
    let db = db_init("impact_race", &["a", "b"]);
    let c = owner(&db).await;
    let s = store(&db, 4).await;
    let conv = open_conv(&c, "a", "app").await;
    let page = project(&c, false).await;
    let writers = join_all((0..2).map(|_| owner(&db))).await;
    for client in writers.iter().chain([&c]) {
        batch!(client, "SET lina.agent_id='b'");
    }
    let private = project(&c, true).await;
    for round in 0..20 {
        // The later rounds forget a message of agent a that lines of agent b cite.
        let (scope, page) = if round < 10 {
            ("*", page)
        } else {
            ("b", private)
        };
        let (_, message, _) = insert_turn_msg(
            &c,
            conv,
            "a",
            "complete",
            &format!("said-{round}"),
            Some("person:owner"),
            "Delivery moved.",
        )
        .await;
        ex!(
            c,
            "UPDATE talk.messages SET scope='agents' WHERE message_id=$1",
            message
        );
        let mut held = Vec::new();
        for part in ["first", "second"] {
            let cited = line(&c, scope).await;
            // Deleting a line of a page also locks that page, which a correction of its milestone reads.
            ex!(
                c,
                "UPDATE memory.lines SET page_slug=(SELECT slug FROM memory.pages WHERE page_id=$1) WHERE line_id=$2",
                page,
                cited
            );
            ex!(
                c,
                "INSERT INTO memory.line_sources(line_id,message_id,agent_id) VALUES ($1,$2,$3)",
                cited,
                message,
                scope
            );
            let id: Uuid = q1!(c, MAKE, page, &format!("{part} {round}"), "demo");
            correct(&c, id, "2026-03-06", cited, "start").await;
            held.push((id, cited));
        }
        let target = TargetRef::Message(format!("said-{round}"));
        let (turn, _, _) = insert_turn_msg(
            &c,
            conv,
            "a",
            "running",
            &format!("order-{round}"),
            Some("person:owner"),
            &format!("Forget {}.", target.display()),
        )
        .await;
        let agent = AgentId::new("a");
        let targets = [target];
        // Every other round holds the scopes until all three wait, the forget first.
        let forced = round % 2 == 0;
        if forced {
            batch!(c, "BEGIN; SELECT 1 FROM memory.graph_scopes FOR UPDATE");
        }
        let (forgotten, corrections, ()) = tokio::join!(
            forget::run(&s, None, &agent, turn, &targets, Scope::Item),
            join_all(
                writers
                    .iter()
                    .zip(&held)
                    .map(async |(writer, (id, cited))| {
                        if forced {
                            waiting(&c, 1).await;
                        }
                        writer
                            .query_one(SEQ, &[id, &"2026-03-09", cited, &"again"])
                            .await
                    })
            ),
            async {
                if forced {
                    waiting(&c, 3).await;
                    batch!(c, "COMMIT");
                }
            }
        );
        assert_eq!(forgotten.unwrap().forgotten.len(), 1, "round {round}");
        for error in corrections.into_iter().filter_map(Result::err) {
            // The line it cites is already gone.
            assert_eq!(
                error.code(),
                Some(&SqlState::INSUFFICIENT_PRIVILEGE),
                "round {round}: {error:?}"
            );
        }
        ex!(
            c,
            "UPDATE talk.turns SET state='complete' WHERE turn_id=$1",
            turn
        );
    }
    assert_eq!(cnt!(c, "memory.claims"), 0);
    assert_eq!(
        cnt!(
            c,
            "memory.dependencies WHERE input_kind='claim' AND ended_seq IS NULL"
        ),
        0
    );
    assert_numbered(&c).await;
}

#[tokio::test]
async fn forgetting_the_last_evidence_captures_the_consumers_and_unlinks_the_claim() {
    for whole_page in [false, true] {
        let db = db_init(&format!("impact_forget_{whole_page}"), &["a"]);
        let c = owner(&db).await;
        let s = store(&db, 1).await;
        let page = project(&c, false).await;
        let evidence = line(&c, "*").await;
        let id: Uuid = q1!(c, MAKE, page, "Original", "final_delivery");
        let (_, claim) = correct(&c, id, "2026-12-18", evidence, "start").await;
        let (work, alert) = (Uuid::new_v4(), Uuid::new_v4());
        depend(&s, task(work), Input::Milestone(MilestoneId(id))).await;
        depend(&s, reminder(alert), Input::Task(work)).await;

        if whole_page {
            ex!(c, "DELETE FROM memory.pages WHERE page_id=$1", page);
        } else {
            ex!(c, "DELETE FROM memory.lines WHERE line_id=$1", evidence);
        }
        assert_eq!(cnt!(c, "memory.claims"), 0);
        assert_eq!(operations(&c, 4).await, ["unlink"]);
        assert_eq!(
            captured(&c, 4).await,
            [("task".to_owned(), work), ("reminder".to_owned(), alert)]
        );
        let current = cnt!(
            c,
            "memory.dependencies WHERE input_id=$1 AND ended_seq IS NULL",
            claim
        );
        assert_eq!(current, 0);
        assert_eq!(
            fenced(&s, "a", &[reminder(alert)]).await,
            [reminder(alert)].into()
        );
        assert_numbered(&c).await;
    }
}

#[tokio::test]
async fn forgetting_a_claim_captures_the_consumers_bound_by_its_description() {
    for whole_page in [false, true] {
        let db = db_init(&format!("impact_described_{whole_page}"), &["a"]);
        let c = owner(&db).await;
        let s = store(&db, 1).await;
        let page = project(&c, false).await;
        let evidence = line(&c, "*").await;
        let (work, alert) = (Uuid::new_v4(), Uuid::new_v4());
        let described = Input::Described {
            page_id: page,
            deliverable: "Remix".into(),
            kind: "demo".into(),
        };
        let past = task(Uuid::new_v4());
        depend(&s, past, described.clone()).await;
        sc!(&s, "a", |tx| impact::undepend(tx, past, &described).await);
        let selector = depend(&s, task(work), described).await;
        let on_task = depend(&s, reminder(alert), Input::Task(work)).await;
        let id: Uuid = q1!(c, MAKE, page, "Remix", "demo");
        let (seq, claim) = correct(&c, id, "2026-12-20", evidence, "start").await;
        let both = [task(work), reminder(alert)];
        for consumer in both {
            sc!(&s, "a", |tx| impact::settle(tx, consumer).await);
        }
        // Settled captures are gone. The description still matches the current claim.
        assert_eq!(
            found(&s, seq, Root::Claim(claim)).await,
            Some(uses(&[(both[0], &[selector]), (both[1], &[on_task])]))
        );
        assert_eq!(fenced(&s, "a", &both).await, BTreeSet::new());

        if whole_page {
            ex!(c, "DELETE FROM memory.pages WHERE page_id=$1", page);
        } else {
            ex!(c, "DELETE FROM memory.lines WHERE line_id=$1", evidence);
        }
        assert_eq!(cnt!(c, "memory.claims"), 0);
        assert_eq!(fenced(&s, "a", &both).await, both.into());
        // The name goes with its page, also from the link that ended before.
        let named: i64 = q1!(
            c,
            "SELECT count(*) FROM memory.dependencies WHERE selector->>'deliverable' = 'Remix'"
        );
        assert_eq!(named, if whole_page { 0 } else { 2 });
        assert_numbered(&c).await;
    }
}

/// A delete that removes one claim's evidence and then touches a line a correction cites. The scope is held until both
/// wait, so a delete that did not keep corrections out first deadlocks.
async fn correct_during(
    c: &Client,
    writer: &Client,
    forget: impl Future<Output = ()>,
    forget_pid: i32,
    milestone: Uuid,
    cited: i64,
) -> Result<(), tokio_postgres::Error> {
    batch!(c, "BEGIN; SELECT 1 FROM memory.graph_scopes FOR UPDATE");
    let writer_pid: i32 = q1!(writer, "SELECT pg_backend_pid()");
    let ((), corrected, ()) = tokio::join!(
        forget,
        async {
            blocked(c, forget_pid).await;
            writer
                .query_one(SEQ, &[&milestone, &"2026-03-09", &cited, &"moved"])
                .await
                .map(drop)
        },
        async {
            blocked(c, forget_pid).await;
            blocked(c, writer_pid).await;
            batch!(c, "COMMIT");
        }
    );
    corrected
}

#[tokio::test]
async fn deleting_two_lines_never_deadlocks_with_a_correction_that_cites_a_line_pointing_at_one() {
    let db = db_init("impact_linked", &["a"]);
    let c = owner(&db).await;
    let (writer, forgetter) = (owner(&db).await, owner(&db).await);
    let pid: i32 = q1!(forgetter, "SELECT pg_backend_pid()");
    let page = project(&c, false).await;
    for (state, column) in [("contested", "contested_with"), ("replaced", "replaced_by")] {
        // The first delete takes a claim's evidence and so the scope, the second changes the cited line.
        let (evidence, gone) = (line(&c, "*").await, line(&c, "*").await);
        let cited = line(&c, "*").await;
        ex!(
            c,
            &format!("UPDATE memory.lines SET state='{state}', {column}=$1 WHERE line_id=$2"),
            gone,
            cited
        );
        let supported: Uuid = q1!(c, MAKE, page, &format!("Supported {state}"), "demo");
        let moved: Uuid = q1!(c, MAKE, page, &format!("Moved {state}"), "demo");
        correct(&c, supported, "2026-03-06", evidence, "start").await;
        let forget = async {
            batch!(forgetter, "BEGIN; SELECT memory.lock_graph()");
            for id in [evidence, gone] {
                ex!(forgetter, "DELETE FROM memory.lines WHERE line_id=$1", id);
            }
            batch!(forgetter, "COMMIT");
        };
        let corrected = correct_during(&c, &writer, forget, pid, moved, cited).await;
        assert!(corrected.is_ok(), "{column}: {corrected:?}");
    }
    assert_eq!(cnt!(c, "memory.claims"), 2);
    assert_numbered(&c).await;
}

#[tokio::test]
async fn dropping_the_voice_checks_lines_never_deadlocks_with_a_forget_of_a_page_they_support() {
    let db = db_init("impact_voice", &["a"]);
    let c = owner(&db).await;
    let s = store(&db, 1).await;
    let voice = owner(&db).await;
    let page = project(&c, false).await;
    let slug: String = q1!(c, "SELECT slug FROM memory.pages WHERE page_id=$1", page);
    batch!(
        c,
        "INSERT INTO memory.pages(slug,agent_id,type,title,compiled_truth)
             VALUES ('person:owner','*','person','Owner','') ON CONFLICT DO NOTHING"
    );
    let evidence = line(&c, "*").await;
    ex!(
        c,
        "UPDATE memory.lines SET page_slug='person:owner' WHERE line_id=$1",
        evidence
    );
    let id: Uuid = q1!(c, MAKE, page, "Original", "demo");
    correct(&c, id, "2026-03-06", evidence, "start").await;
    let work = task(Uuid::new_v4());
    depend(&s, work, Input::Milestone(MilestoneId(id))).await;
    let conv = open_conv(&c, "a", "app").await;
    let who = Some("person:owner");
    let (agent, targets) = (AgentId::new("a"), [TargetRef::Page(slug)]);
    let words = format!("Forget {}.", targets[0].display());
    let (order, _, _) = insert_turn_msg(&c, conv, "a", "running", "order", who, &words).await;
    // The forget reaches the scope first. The delete must not take the claim's evidence before it waits.
    batch!(c, "BEGIN; SELECT 1 FROM memory.graph_scopes FOR UPDATE");
    let (forgotten, dropped, ()) = tokio::join!(
        forget::run(&s, None, &agent, order, &targets, Scope::Item),
        async {
            waiting(&c, 1).await;
            briefing::drop_voice_person_lines(&voice, &[evidence]).await
        },
        async {
            waiting(&c, 2).await;
            batch!(c, "COMMIT");
        }
    );
    assert_eq!(forgotten.unwrap().forgotten.len(), 1);
    dropped.unwrap();
    assert_eq!(cnt!(c, "memory.lines WHERE line_id=$1", evidence), 0);
    assert_eq!(cnt!(c, "memory.claims"), 0);
    assert_eq!(fenced(&s, "a", &[work]).await, [work].into());
    assert_numbered(&c).await;
}

#[tokio::test]
async fn forgetting_two_pages_never_deadlocks_with_a_correction_or_loses_a_capture() {
    for reversed in [false, true] {
        let db = db_init(&format!("impact_two_pages_{reversed}"), &["a"]);
        let c = owner(&db).await;
        let writer = owner(&db).await;
        let s = store(&db, 1).await;
        let mut held = Vec::new();
        for title in ["Album", "Tour"] {
            let slug: String = q1!(
                c,
                "SELECT memory.page_for('project',$1,'{}',false,true)",
                title
            );
            let page: i64 = q1!(c, "SELECT page_id FROM memory.pages WHERE slug=$1", slug);
            let cited = line(&c, "*").await;
            ex!(
                c,
                "UPDATE memory.lines SET page_slug=$1 WHERE line_id=$2",
                slug,
                cited
            );
            let id: Uuid = q1!(c, MAKE, page, title, "demo");
            correct(&c, id, "2026-03-06", cited, "start").await;
            let work = task(Uuid::new_v4());
            depend(&s, work, Input::Milestone(MilestoneId(id))).await;
            held.push((slug, id, cited, work));
        }
        let mut targets: Vec<TargetRef> = held
            .iter()
            .map(|(slug, ..)| TargetRef::Page(slug.clone()))
            .collect();
        if reversed {
            targets.reverse();
        }
        let conv = open_conv(&c, "a", "app").await;
        let who = Some("person:owner");
        let words = format!(
            "Forget {} and {}.",
            targets[0].display(),
            targets[1].display()
        );
        let (order, _, _) = insert_turn_msg(&c, conv, "a", "running", "order", who, &words).await;
        let agent = AgentId::new("a");
        let pid = s
            .shared(async |tx| {
                let row = tx.query_one("SELECT pg_backend_pid()", &[]).await?;
                Ok(row.get::<_, i32>(0))
            })
            .await
            .unwrap();
        let forget = async {
            let done = forget::run(&s, None, &agent, order, &targets, Scope::Item).await;
            assert_eq!(done.unwrap().forgotten.len(), 2);
        };
        // A milestone of the first page, moved by a line of the second.
        let corrected = correct_during(&c, &writer, forget, pid, held[0].1, held[1].2).await;
        assert_eq!(
            corrected.unwrap_err().code(),
            Some(&SqlState::INSUFFICIENT_PRIVILEGE),
            "reversed {reversed}"
        );
        assert_eq!(cnt!(c, "memory.claims"), 0);
        let both = [held[0].3, held[1].3];
        assert_eq!(fenced(&s, "a", &both).await, both.into());
        assert_numbered(&c).await;
    }
}

#[tokio::test]
async fn leaving_a_room_out_never_deadlocks_with_a_correction_that_cites_one_of_its_lines() {
    let db = db_init("impact_room", &["a"]);
    let c = owner(&db).await;
    let writer = owner(&db).await;
    let mut operator = owner(&db).await;
    let pid: i32 = q1!(operator, "SELECT pg_backend_pid()");
    let page = project(&c, false).await;
    batch!(
        c,
        "INSERT INTO channels.accounts(channel,key) VALUES ('mail','rin@example.test');
         INSERT INTO channels.rooms(account_id,key) SELECT account_id,'inbox' FROM channels.accounts;
         INSERT INTO channels.messages(room_id,key,sender,ts,text,live)
             SELECT room_id,n::text,account_id,now(),'Delivery',true FROM channels.rooms, generate_series(1,2) n"
    );
    let mut held = Vec::new();
    for key in ["1", "2"] {
        let cited = line(&c, "*").await;
        ex!(
            c,
            "INSERT INTO memory.line_channel_sources(line_id,message_id)
             SELECT $1,message_id FROM channels.messages WHERE key=$2",
            cited,
            key
        );
        let id: Uuid = q1!(c, MAKE, page, key, "demo");
        held.push((id, cited));
    }
    correct(&c, held[0].0, "2026-03-06", held[0].1, "start").await;
    let forget = async {
        intake::leave_out(&mut operator, "mail", "rin@example.test", "inbox")
            .await
            .unwrap();
    };
    let corrected = correct_during(&c, &writer, forget, pid, held[1].0, held[1].1).await;
    // The line it cites left with the room.
    assert_eq!(
        corrected.unwrap_err().code(),
        Some(&SqlState::INSUFFICIENT_PRIVILEGE)
    );
    assert_eq!(cnt!(c, "memory.claims"), 0);
    assert_numbered(&c).await;
}

#[tokio::test]
async fn indexing_never_deadlocks_with_a_correction_that_cites_a_line_of_an_edited_page() {
    let db = db_init("impact_index", &["a"]);
    let c = owner(&db).await;
    let writer = owner(&db).await;
    let s = store(&db, 1).await;
    let forge = repository(&tmp_dir("impact-index"));
    let commit = async |change: Change<'_>| {
        forge
            .commit(BRAIN, change, &Author::core(), "Notes")
            .await
            .unwrap()
    };
    commit(Change::Write(&[("kept.md".into(), b"Kept.\n".to_vec())])).await;
    let page = project(&c, false).await;
    let files = ["removed", "edited"].map(|name| {
        let body = format!("Notes.\n---\n## Timeline\n- Delivery {name}\n");
        (format!("{name}.md"), body.into_bytes())
    });
    commit(Change::Write(&files)).await;
    pages::sync(&s, &forge).await.unwrap();
    let mut held = Vec::new();
    for name in ["removed", "edited"] {
        let cited: i64 = q1!(
            c,
            "SELECT line_id FROM memory.lines WHERE page_slug=$1",
            name
        );
        let id: Uuid = q1!(c, MAKE, page, name, "demo");
        held.push((id, cited));
    }
    // The index removes the page and its claim in one statement, and the other page's line in a later one.
    correct(&c, held[0].0, "2026-03-06", held[0].1, "start").await;
    commit(Change::RemoveExact(&files[..1])).await;
    commit(Change::Write(&[("edited.md".into(), b"Notes.\n".to_vec())])).await;

    let pid = s
        .shared(async |tx| {
            let row = tx.query_one("SELECT pg_backend_pid()", &[]).await?;
            Ok(row.get::<_, i32>(0))
        })
        .await
        .unwrap();
    let index = async { pages::sync(&s, &forge).await.unwrap() };
    let corrected = correct_during(&c, &writer, index, pid, held[1].0, held[1].1).await;
    // The line it cites left its page.
    assert_eq!(
        corrected.unwrap_err().code(),
        Some(&SqlState::INSUFFICIENT_PRIVILEGE)
    );
    assert_eq!(cnt!(c, "memory.claims"), 0);
    assert_numbered(&c).await;
}

#[tokio::test]
async fn splitting_a_person_never_deadlocks_with_a_delete_of_its_page() {
    let db = db_init("impact_split", &["a"]);
    let c = owner(&db).await;
    let deleter = owner(&db).await;
    batch!(
        c,
        "INSERT INTO memory.people(name) VALUES ('Rin');
         INSERT INTO channels.accounts(channel,key) VALUES ('mail','rin'),('chat','rin');
         INSERT INTO memory.person_links(account_id,person_id)
             SELECT account_id,person_id FROM channels.accounts, memory.people WHERE people.name='Rin';
         INSERT INTO channels.rooms(account_id,key)
             SELECT account_id,'inbox' FROM channels.accounts WHERE channel='mail';
         INSERT INTO channels.messages(room_id,key,sender,ts,text,live)
             SELECT room_id,a.channel,a.account_id,now(),'Delivery',true
             FROM channels.rooms, channels.accounts a;
         INSERT INTO memory.pages(slug,agent_id,type,title,compiled_truth,person)
             SELECT 'rin','*','person','Rin','','roster:'||person_id FROM memory.people WHERE name='Rin'"
    );
    let page = project(&c, false).await;
    let cross = line(&c, "*").await;
    ex!(
        c,
        "INSERT INTO memory.line_channel_sources(line_id,message_id)
         SELECT $1,message_id FROM channels.messages",
        cross
    );
    let on_page: i64 = q1!(
        c,
        "INSERT INTO memory.lines(agent_id,page_slug,at,grade,text,who)
         VALUES ('*','rin','2026-01-01','owner','Delivery','person:owner') RETURNING line_id"
    );
    for (name, cited) in [("Cross", cross), ("Page", on_page)] {
        let id: Uuid = q1!(c, MAKE, page, name, "demo");
        correct(&c, id, "2026-03-06", cited, "start").await;
    }

    let dsn = db.owner_dsn();
    batch!(c, "BEGIN; SELECT 1 FROM memory.graph_scopes FOR UPDATE");
    let split = tokio::task::spawn_blocking(move || {
        lina_cli(
            &[("LINA_STORE_OWNER_DSN", &dsn)],
            &["roster", "split", "mail", "rin"],
        )
    });
    let (split, deleted, ()) = tokio::join!(
        split,
        async {
            waiting(&c, 1).await;
            batch!(deleter, "BEGIN; SELECT memory.lock_graph()");
            let gone = deleter
                .execute("DELETE FROM memory.pages WHERE slug='rin'", &[])
                .await;
            batch!(deleter, "COMMIT");
            gone
        },
        async {
            waiting(&c, 2).await;
            batch!(c, "COMMIT");
        }
    );
    cli_ok(&split.unwrap());
    assert_eq!(deleted.unwrap(), 1);
    assert_eq!(cnt!(c, "memory.people WHERE name='Rin'"), 0);
    assert_eq!(cnt!(c, "memory.claims"), 0);
    assert_numbered(&c).await;
}

#[tokio::test]
async fn a_page_delete_waits_for_a_worker_that_then_reads_the_milestone() {
    let db = db_init("impact_page_worker", &["a"]);
    let c = owner(&db).await;
    let deleter = owner(&db).await;
    let s = store(&db, 1).await;
    let pid: i32 = q1!(deleter, "SELECT pg_backend_pid()");
    let page = project(&c, false).await;
    let id: Uuid = q1!(c, MAKE, page, "Original", "demo");
    correct(&c, id, "2026-03-06", line(&c, "*").await, "start").await;
    let work = Uuid::new_v4();
    depend(&s, task(work), Input::Milestone(MilestoneId(id))).await;

    let held = tokio::sync::Notify::new();
    let worker = async {
        sc!(&s, "a", |tx| {
            impact::lock_bindings(tx, &[work], &[]).await?;
            held.notify_one();
            blocked(&c, pid).await;
            milestones::current(tx, MilestoneId(id)).await
        })
    };
    let (read, deleted) = tokio::join!(worker, async {
        held.notified().await;
        batch!(deleter, "BEGIN; SELECT memory.lock_graph()");
        let gone = deleter
            .execute("DELETE FROM memory.pages WHERE page_id=$1", &[&page])
            .await;
        batch!(deleter, "COMMIT");
        gone
    });
    assert!(read.is_some());
    assert_eq!(deleted.unwrap(), 1);
    assert_eq!(fenced(&s, "a", &[task(work)]).await, [task(work)].into());
}

#[tokio::test]
async fn a_shared_worker_binds_and_settles_private_uses_and_a_rebind_leaves_nothing_fenced() {
    let db = db_init("impact_shared_worker", &["a"]);
    let c = owner(&db).await;
    let s = store(&db, 1).await;
    let open: Uuid = q1!(c, MAKE, project(&c, false).await, "Open", "demo");
    batch!(c, "SET lina.agent_id='a'");
    let private: Uuid = q1!(c, MAKE, project(&c, true).await, "Private", "demo");
    let evidence = line(&c, "a").await;
    let (work, alert) = (Uuid::new_v4(), Uuid::new_v4());
    let both = [task(work), reminder(alert)];
    let bound = s
        .shared(async |tx| {
            let on = Input::Milestone(MilestoneId(private));
            let first = impact::depend(tx, both[0], &on).await?;
            Ok((
                first,
                impact::depend(tx, both[1], &Input::Task(work)).await?,
            ))
        })
        .await
        .unwrap();
    assert!(matches!(bound, (Some(_), Some(_))), "{bound:?}");

    correct(&c, private, "2026-03-06", evidence, "start").await;
    assert_eq!(fenced(&s, "a", &both).await, both.into());
    for consumer in both {
        let settled = s
            .shared(async |tx| impact::settle(tx, consumer).await)
            .await;
        assert_eq!(settled.unwrap(), 1);
    }
    assert_eq!(fenced(&s, "a", &both).await, BTreeSet::new());

    // The capture stays in the old milestone's scope when the task moves to one in another scope.
    correct(&c, private, "2026-03-07", evidence, "moved").await;
    let settled = sc!(&s, "a", |tx| {
        impact::undepend(tx, both[1], &Input::Task(work)).await?;
        impact::undepend(tx, both[0], &Input::Milestone(MilestoneId(private))).await?;
        impact::depend(tx, both[0], &Input::Milestone(MilestoneId(open))).await?;
        impact::depend(tx, both[1], &Input::Task(work)).await?;
        Ok(impact::settle(tx, both[0]).await? + impact::settle(tx, both[1]).await?)
    });
    assert_eq!(settled, 2);
    assert_eq!(fenced(&s, "a", &both).await, BTreeSet::new());
}

#[tokio::test]
async fn forgetting_a_line_and_a_message_never_deadlocks_with_a_binding() {
    let db = db_init("impact_forget_binding", &["a"]);
    let c = owner(&db).await;
    let s = store(&db, 1).await;
    let forgetter = store(&db, 1).await;
    let conv = open_conv(&c, "a", "app").await;
    let evidence = line(&c, "*").await;
    let id: Uuid = q1!(c, MAKE, project(&c, false).await, "Original", "demo");
    correct(&c, id, "2026-03-06", evidence, "start").await;
    let who = Some("person:owner");
    insert_turn_msg(&c, conv, "a", "complete", "said", who, "Hello.").await;
    // The line goes first and its claim needs the scope. The message then needs the events lock.
    let targets = [TargetRef::Line(evidence), TargetRef::Message("said".into())];
    let order = format!(
        "Forget {} and {}.",
        targets[0].display(),
        targets[1].display()
    );
    let (turn, _, _) = insert_turn_msg(&c, conv, "a", "running", "order", who, &order).await;
    let agent = AgentId::new("a");
    batch!(c, "BEGIN; SELECT 1 FROM memory.graph_scopes FOR UPDATE");
    let (forgotten, bound, ()) = tokio::join!(
        forget::run(&forgetter, None, &agent, turn, &targets, Scope::Item),
        async {
            waiting(&c, 1).await;
            s.shared(async |tx| {
                tx.execute(
                    "SELECT pg_advisory_xact_lock(hashtextextended('public.events', 0))",
                    &[],
                )
                .await?;
                impact::lock_bindings(tx, &[], &[MilestoneId(id)]).await
            })
            .await
        },
        async {
            waiting(&c, 2).await;
            batch!(c, "COMMIT");
        }
    );
    assert_eq!(forgotten.unwrap().forgotten.len(), 2);
    bound.unwrap();
    assert_eq!(cnt!(c, "memory.claims"), 0);
}

#[tokio::test]
async fn a_forget_never_deadlocks_with_a_turn_that_replaces_its_line_or_withdraws_a_result_that_quotes_it()
 {
    let db = db_init("impact_forget_turn", &["a"]);
    let c = owner(&db).await;
    let s = store(&db, 2).await;
    let agent = AgentId::new("a");
    let who = Some("person:owner");
    ex!(
        c,
        "INSERT INTO memory.pages(slug,agent_id,type,title,compiled_truth,person)
         VALUES ('person:owner','*','person','owner','','owner')"
    );
    let services = TestServices::new(
        s.clone(),
        tmp_dir("impact-forget-turn"),
        std::sync::Arc::new(presend::Disabled),
    );
    let app = open_conv(&c, "a", "app").await;
    let words = "The crate stands in the cellar now.";
    let (id, _, _) = insert_turn_msg(&c, app, "a", "running", "said", who, words).await;
    let turn = Turn::test_new(agent.clone(), app, id, "said".into(), words.into(), false);
    for replaces in [true, false] {
        let gone: i64 = q1!(
            c,
            "INSERT INTO memory.lines(agent_id,page_slug,at,grade,text,who)
             VALUES ('*','person:owner','2026-01-01','owner','The crate stands in the attic.','person:owner')
             RETURNING line_id"
        );
        let uid = format!("result-{replaces}");
        ex!(
            c,
            "INSERT INTO talk.messages(uid,source,agent_id,conversation_id,turn_id,role,speaker,scope,content,
                 content_sha256,ts,tool_call_id,tool_name)
             VALUES ($1,'agent','a',$2,$3,'tool','gateway','agent',$4,'x',now(),$1,'search')",
            uid,
            app.to_string(),
            id,
            json!({"hits": [{"ref": format!("line:{gone}"), "excerpt": "The crate stands in the attic."}]})
                .to_string()
        );
        let mut targets = vec![TargetRef::Line(gone)];
        if replaces {
            targets.push(TargetRef::Message("said".into()));
        }
        let named: Vec<String> = targets.iter().map(TargetRef::display).collect();
        let conv = open_conv(&c, "a", "goal").await;
        let order = format!("Forget {}.", named.join(" and "));
        let (order, _, _) = insert_turn_msg(&c, conv, "a", "running", &named[0], who, &order).await;
        let forgetting = forget::run(&s, None, &agent, order, &targets, Scope::Item);
        // Both reach the line or wait before it. The one that waits longer must hold nothing the other needs.
        batch!(c, "BEGIN");
        ex!(
            c,
            "SELECT 1 FROM memory.lines WHERE line_id=$1 FOR UPDATE",
            gone
        );
        let release = async {
            waiting(&c, 2).await;
            batch!(c, "COMMIT");
        };
        let forgotten = if replaces {
            let arguments = json!({"text": "The crate stands in the cellar.", "replaces": format!("line:{gone}")});
            let (kept, forgotten, ()) = tokio::join!(
                Tools::test_run(&services, &turn, "remember", &arguments),
                async {
                    waiting(&c, 1).await;
                    forgetting.await
                },
                release
            );
            assert!(kept["kept"].is_string(), "{kept}");
            forgotten
        } else {
            let (forgotten, withdrawn, ()) = tokio::join!(
                forgetting,
                async {
                    waiting(&c, 1).await;
                    talk::test_scrub_tool_result(&s, &turn, &uid).await
                },
                release
            );
            withdrawn.unwrap();
            forgotten
        };
        assert_eq!(forgotten.unwrap().forgotten, named);
        let left: String = q1!(c, "SELECT content FROM talk.messages WHERE uid=$1", uid);
        assert!(!left.contains("attic"), "{left}");
    }
}

#[tokio::test]
async fn indexing_a_new_citation_never_deadlocks_with_a_forget_of_its_message() {
    let db = db_init("impact_index_message", &["a"]);
    let c = owner(&db).await;
    let s = store(&db, 1).await;
    let forgetter = store(&db, 1).await;
    let forge = repository(&tmp_dir("impact-index-message"));
    let conv = open_conv(&c, "a", "app").await;
    insert_turn_msg(
        &c,
        conv,
        "a",
        "complete",
        "said",
        Some("person:owner"),
        "Delivery moved.",
    )
    .await;
    let write = async |entries: &str| {
        let body = format!("Notes.\n---\n## Timeline\n{entries}");
        let file = [("notes.md".to_owned(), body.into_bytes())];
        forge
            .commit(BRAIN, Change::Write(&file), &Author::core(), "Notes")
            .await
            .unwrap();
    };
    write("- 2026-01-01 | owner | msg:said | Kept\n").await;
    pages::sync(&s, &forge).await.unwrap();
    assert_eq!(cnt!(c, "memory.line_sources"), 1);
    write("- 2026-01-01 | owner | msg:said | Kept\n- 2026-01-01 | owner | msg:said | Added\n")
        .await;

    let target = TargetRef::Message("said".into());
    let (turn, _, _) = insert_turn_msg(
        &c,
        conv,
        "a",
        "running",
        "order",
        Some("person:owner"),
        &format!("Forget {}.", target.display()),
    )
    .await;
    let (agent, targets) = (AgentId::new("a"), [target]);
    // The forget gets the message first. An index that already holds the kept line would then stop it.
    batch!(
        c,
        "BEGIN; SELECT FROM talk.messages WHERE uid='said' FOR UPDATE"
    );
    let (forgotten, indexed, ()) = tokio::join!(
        forget::run(&forgetter, None, &agent, turn, &targets, Scope::Item),
        async {
            waiting(&c, 1).await;
            pages::sync(&s, &forge).await
        },
        async {
            waiting(&c, 2).await;
            batch!(c, "COMMIT");
        }
    );
    assert_eq!(forgotten.unwrap().forgotten.len(), 1);
    indexed.unwrap();
    assert_eq!(cnt!(c, "memory.line_sources"), 0);
}

#[tokio::test]
async fn naming_another_agents_message_never_deadlocks_with_a_change_of_it() {
    let db = db_init("impact_forget_foreign", &["a", "b"]);
    let c = owner(&db).await;
    let s = store(&db, 1).await;
    let who = Some("person:owner");
    let theirs = open_conv(&c, "b", "app").await;
    insert_turn_msg(&c, theirs, "b", "complete", "theirs", who, "Before.").await;
    let target = TargetRef::Message("theirs".into());
    let words = format!("Forget {}.", target.display());
    let conv = open_conv(&c, "a", "app").await;
    let (order, _, _) = insert_turn_msg(&c, conv, "a", "running", "order", who, &words).await;
    let (agent, targets) = (AgentId::new("a"), [target]);
    // An edit holds the message before the events lock, which its update takes. Opening a goal takes them the other way.
    for (first, held) in [
        (
            "edit",
            "SELECT FROM talk.messages WHERE uid='theirs' FOR UPDATE",
        ),
        (
            "goal",
            "SELECT pg_advisory_xact_lock(hashtextextended('public.events',0))",
        ),
    ] {
        batch!(c, &format!("BEGIN; {held}"));
        let (ended, end) = tokio::sync::oneshot::channel();
        let (forgotten, changed) = tokio::join!(
            async {
                let result = forget::run(&s, None, &agent, order, &targets, Scope::Item).await;
                // Nobody listens any more if the forget had to wait.
                let _ = ended.send(());
                result
            },
            async {
                // The forget waits for the change only if it takes one of the two locks.
                tokio::select! {
                    () = waiting(&c, 1) => {}
                    ended = end => ended.unwrap(),
                }
                let change = format!(
                    "UPDATE talk.messages SET content='{first}' WHERE uid='theirs'; COMMIT"
                );
                c.batch_execute(&change).await
            }
        );
        changed.unwrap();
        let refused = format!("{:?}", forgotten.unwrap_err());
        assert!(
            refused.contains("Cannot forget msg:theirs"),
            "{first}: {refused}"
        );
        let kept: String = q1!(c, "SELECT content FROM talk.messages WHERE uid='theirs'");
        assert_eq!(kept, first);
    }
}

#[tokio::test]
async fn a_forget_never_deadlocks_with_a_job_or_a_goal_turn_that_ends() {
    let db = db_init("impact_forget_ends", &["a"]);
    let c = owner(&db).await;
    let s = store(&db, 2).await;
    let agent = AgentId::new("a");
    let who = Some("person:owner");
    let app = open_conv(&c, "a", "app").await;
    let (said, _, _) = insert_turn_msg(&c, app, "a", "complete", "said", who, "Look it up.").await;
    let job = background::start_job(&s, &agent, app, said, None, "call", "Look up")
        .await
        .unwrap();
    let (goal, conv) = (Uuid::new_v4(), open_conv(&c, "a", "goal").await);
    ex!(
        c,
        "INSERT INTO goals.goals(goal_id,agent,conversation_id,title,direction) VALUES ($1,'a',$2,'Goal','Do it')",
        goal,
        conv
    );
    let (id, _, _) = insert_turn_msg(&c, conv, "a", "running", "goal", who, "Go on.").await;
    let turn = Turn::test_new(
        agent.clone(),
        conv,
        id,
        "goal".into(),
        "Go on.".into(),
        false,
    );
    let source: i64 = q1!(
        c,
        "INSERT INTO memory.sources(agent_id,turn_id,message_id,kind,origin,sha256,bytes,body)
         SELECT 'a',$1,message_id,'file','notes',encode(sha256(convert_to(content,'UTF8')),'hex'),6,content
         FROM talk.messages WHERE uid='goal'
         RETURNING source_id",
        id
    );
    let ordering = open_conv(&c, "a", "goal").await;
    let targets = [TargetRef::Message("said".into()), TargetRef::Source(source)];
    for (target, held) in targets.iter().zip([
        format!("SELECT FROM talk.conversations WHERE conversation_id='{app}' FOR UPDATE"),
        format!("SELECT FROM goals.goals WHERE goal_id='{goal}' FOR UPDATE"),
    ]) {
        let named = target.display();
        let words = format!("Forget {named}.");
        let (order, _, _) =
            insert_turn_msg(&c, ordering, "a", "running", &named, who, &words).await;
        // The end of the job or turn gets the row first. It must not wait for the events lock after that.
        batch!(c, &format!("BEGIN; {held}"));
        let ((), forgotten, ()) = tokio::join!(
            async {
                match target {
                    TargetRef::Message(_) => {
                        let found = Ok("Found.".into());
                        let live = Background::default();
                        let queued = background::observe_and_queue(&s, &live, &agent, job, found);
                        assert!(queued.await.unwrap());
                    }
                    _ => talk::test_rounds_spent(&s, &turn).await.unwrap(),
                }
            },
            async {
                waiting(&c, 1).await;
                let only = std::slice::from_ref(target);
                forget::run(&s, None, &agent, order, only, Scope::Item).await
            },
            async {
                waiting(&c, 2).await;
                batch!(c, "COMMIT");
            }
        );
        assert_eq!(forgotten.unwrap().forgotten, [named]);
        ex!(
            c,
            "UPDATE talk.turns SET state='complete', ended_at=now() WHERE turn_id=$1",
            order
        );
    }
    let limit: String = q1!(
        c,
        "SELECT limit_reason FROM goals.goals WHERE goal_id=$1",
        goal
    );
    assert_eq!(limit, "rounds");
}

#[tokio::test]
async fn a_plan_with_a_deadline_never_deadlocks_with_an_index_that_drops_a_line_its_goal_read() {
    let db = db_init("impact_index_plan", &["a"]);
    let c = owner(&db).await;
    let s = store(&db, 1).await;
    let indexer = store(&db, 1).await;
    let forge = repository(&tmp_dir("impact-index-plan"));
    let write = async |entries: &str| {
        let body = format!("Notes.\n---\n## Timeline\n{entries}");
        let file = [("notes.md".to_owned(), body.into_bytes())];
        forge
            .commit(BRAIN, Change::Write(&file), &Author::core(), "Notes")
            .await
            .unwrap();
    };
    write("- 2026-01-01 | owner | | Kept\n- 2026-01-01 | owner | | Dropped\n").await;
    pages::sync(&s, &forge).await.unwrap();
    let (goal, conv) = (Uuid::new_v4(), open_conv(&c, "a", "goal").await);
    ex!(
        c,
        "INSERT INTO goals.goals(goal_id,agent,conversation_id,title,direction) VALUES ($1,'a',$2,'Goal','Do it')",
        goal,
        conv
    );
    let who = Some("person:owner");
    let (turn, _, _) = insert_turn_msg(&c, conv, "a", "running", "goal", who, "Go on.").await;
    let read = ex!(
        c,
        "INSERT INTO memory.reads(agent_id,turn_id,line_id,line_spans,via)
         SELECT 'a',$1,line_id,'{}','open' FROM memory.lines WHERE text='Dropped'",
        turn
    );
    assert_eq!(read, 1);
    let evidence = line(&c, "*").await;
    let id: Uuid = q1!(c, MAKE, project(&c, false).await, "Original", "demo");
    correct(&c, id, "2030-03-06", evidence, "start").await;
    write("- 2026-01-01 | owner | | Kept\n").await;

    let tasks = [NewTask {
        title: "Mix".into(),
        purpose: "Mix".into(),
        done_when: "The mix is done".into(),
        kind: TaskKind::Other { doer: None },
        brief: "Mix it".into(),
        skills: vec![],
        tool: None,
        after: vec![],
        needs: Default::default(),
        secrets: vec![],
        proof: vec![],
        outward: vec![],
    }];
    let deadlines = [Some(DeadlineSpec::new(MilestoneId(id), TimeDelta::days(2)))];
    // The index has the graph lock and waits for the line. The plan must not hold its goal while it waits for that lock.
    batch!(
        c,
        "BEGIN; SELECT FROM memory.lines WHERE text='Dropped' FOR UPDATE"
    );
    let (indexed, (), ()) = tokio::join!(
        pages::sync(&indexer, &forge),
        async {
            waiting(&c, 1).await;
            sc!(&s, "a", |tx| {
                let added =
                    goals::plan_change_in(tx, GoalId(goal), &tasks, &[], None, &deadlines).await;
                match added {
                    Err(DeadlineError::Store(error)) => Err(error),
                    added => {
                        assert_eq!(added.unwrap().len(), 1);
                        Ok(())
                    }
                }
            });
        },
        async {
            waiting(&c, 2).await;
            batch!(c, "COMMIT");
        }
    );
    indexed.unwrap();
    assert_eq!(cnt!(c, "goals.task_deadlines"), 1);
    assert_eq!(cnt!(c, "memory.reads"), 0);
}

#[tokio::test]
async fn a_forget_never_deadlocks_with_a_wake_that_quotes_the_message() {
    let db = db_init("forget_wake", &["a"]);
    let c = owner(&db).await;
    let s = store(&db, 2).await;
    let agent = AgentId::new("a");
    let who = Some("person:owner");
    let (app, conv) = (
        open_conv(&c, "a", "app").await,
        open_conv(&c, "a", "goal").await,
    );
    sh!(&s, |tx| goals::goal_open(
        tx, &agent, conv, "Goal", "Do it.", None, None
    )
    .await);
    let ordering = open_conv(&c, "a", "goal").await;
    // The wake writes the first on the message as it tells it, and only reads the second.
    for (uid, said_in) in [("told", app), ("own", conv)] {
        let words = format!("The crate of {uid} stands in the attic.");
        insert_turn_msg(&c, said_in, "a", "complete", uid, who, &words).await;
        ex!(
            c,
            "UPDATE talk.messages SET session_id=$2::uuid::text, conversation_id=$2::uuid::text,
                 native=(SELECT jsonb_build_object('ref', jsonb_build_object('kind','item','id',goal_id))
                     FROM goals.goals WHERE conversation_id=$3)
             WHERE uid=$1",
            uid,
            said_in,
            conv
        );
        let order = format!("Forget msg:{uid}.");
        let (order, _, _) =
            insert_turn_msg(&c, ordering, "a", "running", &order, who, &order).await;
        let target = [TargetRef::Message(uid.into())];
        // The wake has the events lock and waits for its conversation. The forget has the message and waits for the wake.
        batch!(
            c,
            &format!(
                "BEGIN; SELECT FROM talk.conversations WHERE conversation_id='{conv}' FOR UPDATE"
            )
        );
        let (woken, forgotten, ()) = tokio::join!(
            s.scoped(&agent, async |tx| goals::test_admit_wake(tx, &agent, conv)
                .await),
            async {
                waiting(&c, 1).await;
                forget::run(&s, None, &agent, order, &target, Scope::Item).await
            },
            async {
                waiting(&c, 2).await;
                batch!(c, "COMMIT");
            }
        );
        assert_eq!(forgotten.unwrap().forgotten, [target[0].display()]);
        assert_eq!(woken.unwrap().contains(&words), uid == "own");
        assert_eq!(
            cnt!(c, "talk.messages WHERE strpos(content,$1)>0", words),
            0
        );
        ex!(
            c,
            "UPDATE talk.turns SET state='complete', ended_at=now() WHERE turn_id=$1",
            order
        );
    }
}

#[tokio::test]
async fn the_end_of_a_job_never_deadlocks_with_the_start_of_a_turn_in_its_conversation() {
    let db = db_init("impact_job_turn", &["a"]);
    db.lina_core(&["person", "set", "--watch-agent", "a"]);
    let c = owner(&db).await;
    let s = store(&db, 2).await;
    let agent = AgentId::new("a");
    let who = Some("person:owner");
    let app = open_conv(&c, "a", "app").await;
    let (said, _, _) = insert_turn_msg(&c, app, "a", "complete", "said", who, "Look it up.").await;
    let job = background::start_job(&s, &agent, app, said, None, "call", "Look up")
        .await
        .unwrap();
    ex!(
        c,
        "INSERT INTO goals.goals(agent,goal_id,conversation_id,title,direction)
         VALUES ('a',gen_random_uuid(),$1,'Goal','Do it')",
        open_conv(&c, "a", "goal").await
    );
    let words = "And the weather?";
    let (id, _, _) = insert_turn_msg(&c, app, "a", "running", "next", who, words).await;
    let turn = Turn::test_new(agent.clone(), app, id, "next".into(), words.into(), false);
    let services = TestServices::new(
        s.clone(),
        tmp_dir("impact-job-turn"),
        std::sync::Arc::new(presend::Disabled),
    );
    // The job is first in line for the events lock and then needs the conversation, whose prompt the turn writes.
    batch!(
        c,
        "BEGIN; SELECT pg_advisory_xact_lock(hashtextextended('public.events', 0))"
    );
    let idle = Background::default();
    let (queued, started, ()) = tokio::join!(
        background::observe_and_queue(&s, &idle, &agent, job, Ok("Found.".into())),
        async {
            waiting(&c, 1).await;
            talk::test_setup(&services, &turn).await
        },
        async {
            waiting(&c, 2).await;
            batch!(c, "COMMIT");
        }
    );
    assert!(queued.unwrap());
    started.unwrap();
    let prompt: String = q1!(
        c,
        "SELECT system_prompt FROM talk.conversations WHERE conversation_id=$1",
        app
    );
    assert_ne!(prompt, "");
}

#[tokio::test]
async fn a_binding_can_be_ended_by_description_and_repeated_after_its_milestone_is_gone() {
    let db = db_init("impact_binding_ends", &["a"]);
    let c = owner(&db).await;
    let s = store(&db, 1).await;
    let page = project(&c, false).await;
    let evidence = line(&c, "*").await;
    let id: Uuid = q1!(c, MAKE, page, "Original", "demo");
    let (described, bound) = (Uuid::new_v4(), Uuid::new_v4());
    let remix = || Input::Described {
        page_id: page,
        deliverable: "Remix".into(),
        kind: "demo".into(),
    };
    depend(&s, task(described), remix()).await;
    sc!(&s, "a", |tx| impact::undepend(
        tx,
        task(described),
        &remix()
    )
    .await);
    let other: Uuid = q1!(c, MAKE, page, "Remix", "demo");
    correct(&c, other, "2026-03-06", evidence, "remix").await;
    assert_eq!(fenced(&s, "a", &[task(described)]).await, BTreeSet::new());

    // A task has one scope, which its reminder follows.
    let on = || Input::Milestone(MilestoneId(id));
    let dep = depend(&s, task(bound), on()).await;
    batch!(c, "SET lina.agent_id='a'");
    let private: Uuid = q1!(c, MAKE, project(&c, true).await, "Original", "demo");
    let app = crate::connect_pg(&db.app_dsn()).await;
    batch!(app, "SET lina.agent_id='a'");
    let second = app
        .query_one(
            "SELECT memory.depend('task',$1,'milestone',$2,NULL)",
            &[&bound, &private],
        )
        .await;
    assert_eq!(second.unwrap_err().code(), Some(&SqlState::CHECK_VIOLATION));

    ex!(c, "DELETE FROM memory.pages WHERE page_id=$1", page);
    assert_eq!(depend(&s, task(bound), on()).await, dep);
}

#[tokio::test]
async fn a_description_that_could_never_match_is_refused() {
    let db = db_init("impact_description", &["a"]);
    let c = owner(&db).await;
    let page = project(&c, false).await;
    let app = crate::connect_pg(&db.app_dsn()).await;
    batch!(app, "SET lina.agent_id='a'");
    let bind = "SELECT memory.depend('task',gen_random_uuid(),'milestone',NULL,$1)";
    let good = json!({"page_id": page, "deliverable": "Remix", "kind": "demo"});
    let dep: Option<Uuid> = q1!(app, bind, good);
    assert!(dep.is_some());
    for bad in [
        json!({"page_id": page.to_string(), "deliverable": "Remix", "kind": "demo"}),
        json!({"page_id": page, "deliverable": "Remix", "kind": "demo", "occurrence": 1}),
        json!({"page_id": page, "deliverable": "Remix"}),
        json!({"page_id": page, "deliverable": "Remix", "kind": "mastering"}),
    ] {
        let refused = app.query_one(bind, &[&bad]).await.unwrap_err();
        assert_eq!(refused.code(), Some(&SqlState::CHECK_VIOLATION), "{bad}");
    }
}

#[tokio::test]
async fn a_capture_of_zero_is_complete_and_a_missing_one_is_unavailable() {
    let db = db_init("impact_zero", &["a"]);
    let c = owner(&db).await;
    let s = store(&db, 1).await;
    let id: Uuid = q1!(c, MAKE, project(&c, false).await, "Original", "demo");
    let (seq, claim) = correct(&c, id, "2026-03-06", line(&c, "*").await, "first").await;
    assert_eq!(
        cnt!(c, "memory.impact_runs WHERE seq=$1 AND captured=0", seq),
        1
    );
    assert_eq!(found(&s, seq, Root::Claim(claim)).await, Some(uses(&[])));
    ex!(c, "DELETE FROM memory.impact_runs WHERE seq=$1", seq);
    assert_eq!(found(&s, seq, Root::Claim(claim)).await, None);
}

#[tokio::test]
async fn a_revision_of_another_milestone_is_unavailable() {
    let db = db_init("impact_other_revision", &["a"]);
    let c = owner(&db).await;
    let s = store(&db, 1).await;
    let page = project(&c, false).await;
    let mut made = Vec::new();
    for name in ["Original", "Remix"] {
        let id: Uuid = q1!(c, MAKE, page, name, "demo");
        let evidence = line(&c, "*").await;
        let work = task(Uuid::new_v4());
        let dep = depend(&s, work, Input::Milestone(MilestoneId(id))).await;
        let (seq, claim) = correct(&c, id, "2026-03-06", evidence, "start").await;
        sc!(&s, "a", |tx| impact::settle(tx, work).await);
        made.push((id, seq, claim, evidence, uses(&[(work, &[dep])])));
    }
    for (n, (id, _, claim, _, used)) in made.iter().enumerate() {
        for root in [Root::Milestone(*id), Root::Claim(*claim)] {
            assert_eq!(found(&s, made[n].1, root).await.as_ref(), Some(used));
            assert_eq!(found(&s, made[1 - n].1, root).await, None);
        }
    }
    assert_eq!(
        found(&s, made[0].1, Root::Claim(Uuid::new_v4())).await,
        None
    );

    // The claim is gone. Its last change still belongs to its milestone alone.
    ex!(c, "DELETE FROM memory.lines WHERE line_id=$1", made[0].3);
    let last: i64 = q1!(c, "SELECT max(seq) FROM memory.impact_runs");
    assert!(found(&s, last, Root::Claim(made[0].2)).await.is_some());
    assert_eq!(found(&s, last, Root::Claim(made[1].2)).await, None);
}

#[tokio::test]
async fn a_selector_that_matched_nothing_is_kept_and_captured_as_a_new_match() {
    let db = db_init("impact_selector", &["a"]);
    let c = owner(&db).await;
    let s = store(&db, 1).await;
    let page = project(&c, false).await;
    let evidence = line(&c, "*").await;
    let id: Uuid = q1!(c, MAKE, page, "Original", "final_delivery");
    let (earlier, waiting, alert) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
    let described = || Input::Described {
        page_id: page,
        deliverable: "Remix".into(),
        kind: "final_delivery".into(),
    };
    let selector = depend(&s, task(waiting), described()).await;
    assert_eq!(depend(&s, task(waiting), described()).await, selector);
    let used = depend(&s, task(earlier), Input::Milestone(MilestoneId(id))).await;
    correct(&c, id, "2026-12-18", evidence, "original").await;
    sc!(&s, "a", |tx| impact::undepend(
        tx,
        task(earlier),
        &Input::Milestone(MilestoneId(id))
    )
    .await);

    let remix: Uuid = q1!(c, MAKE, page, "Remix", "final_delivery");
    let (seq, claim) = correct(&c, remix, "2026-12-20", evidence, "remix").await;
    let expected = uses(&[(task(earlier), &[used]), (task(waiting), &[selector])]);
    assert_eq!(found(&s, seq, Root::Claim(claim)).await, Some(expected));

    // What depends on a newly matched task is captured with it.
    depend(&s, reminder(alert), Input::Task(waiting)).await;
    let (seq, _) = correct(&c, remix, "2026-12-21", evidence, "remix again").await;
    assert_eq!(
        captured(&c, seq).await,
        [("task".to_owned(), waiting), ("reminder".to_owned(), alert)]
    );
}

#[tokio::test]
async fn a_removed_binding_and_its_unsettled_capture_come_back_with_the_current_one() {
    let db = db_init("impact_bindings", &["a"]);
    let c = owner(&db).await;
    let s = store(&db, 1).await;
    let page = project(&c, false).await;
    let evidence = line(&c, "*").await;
    let a: Uuid = q1!(c, MAKE, page, "Original", "final_delivery");
    let b: Uuid = q1!(c, MAKE, page, "Original", "review");
    let work = Uuid::new_v4();
    correct(&c, a, "2026-12-18", evidence, "a").await;
    correct(&c, b, "2026-12-10", evidence, "b").await;
    let first = depend(&s, task(work), Input::Milestone(MilestoneId(a))).await;
    let second = depend(&s, task(work), Input::Milestone(MilestoneId(b))).await;

    correct(&c, a, "2026-12-23", evidence, "a again").await;
    sc!(&s, "a", |tx| impact::undepend(
        tx,
        task(work),
        &Input::Milestone(MilestoneId(a))
    )
    .await);
    let (seq, claim) = correct(&c, b, "2026-12-11", evidence, "b again").await;
    let both = Some(uses(&[(task(work), &[first, second])]));
    assert_eq!(found(&s, seq, Root::Claim(claim)).await, both);

    let settled = sc!(&s, "a", |tx| impact::settle(tx, task(work)).await);
    assert_eq!(settled, 2);
    assert_eq!(
        found(&s, seq, Root::Claim(claim)).await,
        Some(uses(&[(task(work), &[second])]))
    );
    assert_eq!(fenced(&s, "a", &[task(work)]).await, BTreeSet::new());
}

#[tokio::test]
async fn a_walk_returns_every_binding_once_and_is_unavailable_past_its_limits() {
    let db = db_init("impact_walk", &["a"]);
    let c = owner(&db).await;
    let s = store(&db, 1).await;
    let page = project(&c, false).await;
    let evidence = line(&c, "*").await;
    let start = async |name: &str| {
        let id: Uuid = q1!(c, MAKE, page, name, "demo");
        (id, correct(&c, id, "2026-03-06", evidence, "start").await.0)
    };

    let (id, seq) = start("Cycle").await;
    let (one, two) = (Uuid::new_v4(), Uuid::new_v4());
    let into: Uuid = q1!(c, LINK, "task", one, "milestone", id);
    let forth: Uuid = q1!(c, LINK, "task", two, "task", one);
    let back: Uuid = q1!(c, LINK, "task", one, "task", two);
    let expected = uses(&[(task(one), &[into, back]), (task(two), &[forth])]);
    assert_eq!(found(&s, seq, Root::Milestone(id)).await, Some(expected));

    let (id, seq) = start("Ladder").await;
    let (mut below, mut expected) = (vec![("milestone", id)], Consumers::new());
    for _ in 0..14 {
        let level = [Uuid::new_v4(), Uuid::new_v4()];
        for (consumer, (kind, input)) in
            level.iter().flat_map(|c| below.iter().map(move |i| (c, i)))
        {
            let dep: Uuid = q1!(c, LINK, "task", consumer, kind, input);
            expected
                .entry(task(*consumer))
                .or_default()
                .insert(dep.as_u128());
        }
        below = level.map(|id| ("task", id)).to_vec();
    }
    let began = Instant::now();
    assert_eq!(found(&s, seq, Root::Milestone(id)).await, Some(expected));
    eprintln!("14-level diamond ladder: {:?}", began.elapsed());

    let (id, seq) = start("Chain").await;
    let mut input = ("milestone", id);
    for _ in 0..32 {
        let next = Uuid::new_v4();
        let _: Uuid = q1!(c, LINK, "task", next, input.0, input.1);
        input = ("task", next);
    }
    let deep = found(&s, seq, Root::Milestone(id)).await;
    assert_eq!(deep.map(|found| found.len()), Some(32));
    let _: Uuid = q1!(c, LINK, "task", Uuid::new_v4(), input.0, input.1);
    assert_eq!(found(&s, seq, Root::Milestone(id)).await, None);

    let (id, seq) = start("Wide").await;
    let widen = "INSERT INTO memory.dependencies
        (agent_id,holder,consumer_kind,consumer_id,field,input_kind,input_id,from_seq)
        SELECT '*','owner','task',gen_random_uuid(),'due','milestone',$1,1 FROM generate_series(1,$2::int)";
    ex!(c, widen, id, 10_000);
    let began = Instant::now();
    let wide = found(&s, seq, Root::Milestone(id)).await;
    eprintln!("10,000 rows: {:?}", began.elapsed());
    assert_eq!(wide.map(|found| found.len()), Some(10_000));
    ex!(c, widen, id, 1);
    assert_eq!(found(&s, seq, Root::Milestone(id)).await, None);
}

#[tokio::test]
async fn scopes_and_kinds_never_share_consumers() {
    let db = db_init("impact_scopes", &["a", "b"]);
    let c = owner(&db).await;
    let s = store(&db, 1).await;
    let mut made = Vec::new();
    for agent in ["a", "b"] {
        batch!(c, &format!("SET lina.agent_id='{agent}'"));
        let page = project(&c, true).await;
        let id: Uuid = q1!(c, MAKE, page, "Original", "final_delivery");
        let evidence = line(&c, agent).await;
        correct(&c, id, "2026-12-18", evidence, "start").await;
        let work = Uuid::new_v4();
        let dep = sc!(&s, agent, |tx| impact::depend(
            tx,
            task(work),
            &Input::Milestone(MilestoneId(id))
        )
        .await)
        .unwrap();
        // A task that happens to carry the milestone's own id is a different record.
        let twin: Uuid = q1!(
            c,
            &LINK.replace("'*'", &format!("'{agent}'")),
            "reminder",
            Uuid::new_v4(),
            "task",
            id
        );
        assert_ne!(twin, dep);
        let (seq, claim) = correct(&c, id, "2026-12-23", evidence, "moved").await;
        made.push((agent, id, seq, claim, uses(&[(task(work), &[dep])])));
    }
    // An agent learns nothing about another's private consumer. The dispatcher sends for everyone.
    let theirs: Vec<_> = made[1].4.keys().copied().collect();
    assert_eq!(fenced(&s, "a", &theirs).await, BTreeSet::new());
    assert_eq!(fenced(&s, "b", &theirs).await.len(), 1);
    let shared = s.shared(async |tx| impact::fenced(tx, &theirs).await);
    assert_eq!(shared.await.unwrap().len(), 1);
    for (agent, id, seq, claim, expected) in &made {
        for root in [Root::Claim(*claim), Root::Milestone(*id)] {
            let read = sc!(&s, agent, |tx| impact::impact(
                tx,
                ImpactScope {
                    agent_id: agent,
                    holder: "owner"
                },
                *seq,
                root
            )
            .await);
            assert_eq!(read.unwrap().consumers(), expected);
        }
    }
    let (_, foreign, seq, claim, _) = &made[1];
    let hidden = sc!(&s, "a", |tx| impact::impact(
        tx,
        ImpactScope {
            agent_id: "b",
            holder: "owner"
        },
        *seq,
        Root::Claim(*claim)
    )
    .await);
    assert!(hidden.is_err());
    for input in [*foreign, Uuid::new_v4()] {
        let dep = sc!(&s, "a", |tx| impact::depend(
            tx,
            task(Uuid::new_v4()),
            &Input::Milestone(MilestoneId(input))
        )
        .await);
        assert_eq!(dep, None);
    }
    assert_eq!(
        json!(
            rows!(c, "SELECT last_seq FROM memory.graph_scopes ORDER BY agent_id" => |r| r.get::<_, i64>(0))
        ),
        json!([3, 3])
    );
}

#[tokio::test]
async fn an_impact_and_its_records_never_name_a_private_line_of_another_agent() {
    let db = db_init("impact_private_line", &["a", "b"]);
    let c = owner(&db).await;
    let s = store(&db, 1).await;
    // Numbers that cannot turn up in an id or a date by chance.
    batch!(
        c,
        "ALTER TABLE memory.lines ALTER COLUMN line_id RESTART WITH 900000000000001"
    );
    let id: Uuid = q1!(c, MAKE, project(&c, false).await, "Original", "demo");
    let (shared, private) = (line(&c, "*").await, line(&c, "b").await);
    // The row of a shared line can point to another agent's own line (lina#2561).
    ex!(
        c,
        "UPDATE memory.lines SET state='contested', contested_with=$1 WHERE line_id=$2",
        private,
        shared
    );
    let work = Uuid::new_v4();
    let dep = depend(&s, task(work), Input::Milestone(MilestoneId(id))).await;

    let app = crate::connect_pg(&db.app_dsn()).await;
    batch!(app, "SET lina.agent_id='a'; SET lina.holder='owner'");
    // A line of another agent is refused in the same words as one that does not exist.
    let mut refused = Vec::new();
    for cited in [private, private + 1] {
        let error = app
            .query_one(SEQ, &[&id, &"2026-03-06", &cited, &"start"])
            .await
            .unwrap_err();
        let error = error.as_db_error().unwrap();
        assert_eq!(error.code(), &SqlState::INSUFFICIENT_PRIVILEGE);
        refused.push((
            error.message().to_owned(),
            error.detail().map(str::to_owned),
        ));
    }
    assert_eq!(refused[0], refused[1]);
    assert!(!format!("{refused:?}").contains(&private.to_string()));

    let (seq, claim) = correct(&app, id, "2026-03-06", shared, "start").await;
    for cited in [private, private + 1] {
        let added: bool = q1!(
            app,
            "SELECT memory.support_claim($1,$2,'other')",
            claim,
            cited
        );
        assert!(!added);
    }
    assert_eq!(
        found(&s, seq, Root::Claim(claim)).await,
        Some(uses(&[(task(work), &[dep])]))
    );

    let mut seen = String::new();
    for table in [
        "graph_scopes",
        "dependencies",
        "impact_runs",
        "impact_captures",
        "milestones",
        "claims",
        "claim_evidence",
    ] {
        let rows: Option<String> = q1!(
            app,
            &format!("SELECT string_agg(to_jsonb(t)::text, ' ') FROM memory.{table} t")
        );
        seen += &rows.unwrap();
    }
    assert!(seen.contains(&shared.to_string()), "{seen}");
    assert!(!seen.contains(&private.to_string()), "{seen}");
}

#[tokio::test]
async fn a_send_check_waits_for_a_correction_in_flight_and_then_sees_its_capture() {
    let db = db_init("impact_fence", &["a"]);
    let c = owner(&db).await;
    let s = store(&db, 1).await;
    let evidence = line(&c, "*").await;
    let id: Uuid = q1!(c, MAKE, project(&c, false).await, "Original", "demo");
    let _: Uuid = q1!(c, WRITE, id, "2026-03-06", evidence, "start");
    let mut alerts = Vec::new();
    for _ in 0..2 {
        let (work, alert) = (Uuid::new_v4(), Uuid::new_v4());
        depend(&s, task(work), Input::Milestone(MilestoneId(id))).await;
        let dep = depend(&s, reminder(alert), Input::Task(work)).await;
        alerts.push((dep, alert));
    }
    alerts.sort_unstable();
    let checker = owner(&db).await;
    let pid: i32 = q1!(checker, "SELECT pg_backend_pid()");
    let backwards: Vec<Uuid> = alerts.iter().rev().map(|(_, alert)| *alert).collect();
    let check = async || {
        let mut held: Vec<Uuid> = rows!(
            checker,
            "SELECT consumer_id FROM memory.fenced_consumers(
            ARRAY['reminder','reminder'],$1)",
            backwards
        );
        held.sort_unstable();
        held
    };
    assert_eq!(check().await, Vec::<Uuid>::new());

    // It takes the rows in the order a capture does, whatever order it is asked in.
    let row = "SELECT FROM memory.dependencies WHERE dep_id=$1 FOR UPDATE NOWAIT";
    batch!(c, "BEGIN");
    ex!(c, row, alerts[0].0);
    let (_, ()) = tokio::join!(check(), async {
        blocked(&c, pid).await;
        ex!(c, row, alerts[1].0);
        batch!(c, "ROLLBACK");
    });

    batch!(c, "BEGIN");
    let _: Uuid = q1!(c, WRITE, id, "2026-03-07", evidence, "moved");
    let (held, ()) = tokio::join!(check(), async {
        blocked(&c, pid).await;
        batch!(c, "COMMIT");
    });
    let mut both = backwards.clone();
    both.sort_unstable();
    assert_eq!(held, both);
}

#[tokio::test]
async fn holders_of_one_shared_scope_number_and_read_only_their_own_changes() {
    let db = db_init("impact_holders", &["a"]);
    let c = owner(&db).await;
    let other: i64 = q1!(
        c,
        "INSERT INTO memory.people(name) VALUES ('Second') RETURNING person_id"
    );
    let roster = format!("roster:{other}");
    let app = crate::connect_pg(&db.app_dsn()).await;
    batch!(app, "SET lina.agent_id='a'");
    let mut made = Vec::new();
    for (holder, corrections) in [("owner", 3), (roster.as_str(), 1)] {
        for client in [&c, &app] {
            batch!(client, &format!("SET lina.holder='{holder}'"));
        }
        let id: Uuid = q1!(c, MAKE, project(&c, false).await, "Original", "demo");
        let evidence = line(&c, "*").await;
        for n in 1..=corrections {
            let (seq, _) = correct(&c, id, "2026-03-06", evidence, &format!("{n}")).await;
            assert_eq!(seq, n, "{holder}");
        }
        made.push((holder, id, corrections));
    }
    for (n, (holder, id, last)) in made.iter().enumerate() {
        batch!(app, &format!("SET lina.holder='{holder}'"));
        let seen: Vec<(String, i64)> = rows!(app, "SELECT holder,last_seq FROM memory.graph_scopes" => |r| (r.get(0), r.get(1)));
        assert_eq!(seen, [((*holder).to_owned(), *last)]);
        assert_eq!(cnt!(app, "memory.impact_runs"), *last);
        let bind = "SELECT memory.depend('task',gen_random_uuid(),'milestone',$1,NULL)";
        let own: Option<Uuid> = q1!(app, bind, id);
        assert!(own.is_some());
        let foreign: Option<Uuid> = q1!(app, bind, made[1 - n].1);
        assert_eq!(foreign, None);
    }

    // The last holder names the first one's task. That scope stays free.
    let theirs: Uuid = q1!(
        c,
        "SELECT consumer_id FROM memory.dependencies WHERE consumer_kind='task' AND holder='owner'"
    );
    batch!(app, "BEGIN");
    ex!(
        app,
        "SELECT memory.lock_bindings(ARRAY[$1::uuid],'{}')",
        theirs
    );
    let free = c
        .execute(
            "SELECT FROM memory.graph_scopes WHERE holder='owner' FOR UPDATE NOWAIT",
            &[],
        )
        .await;
    assert_eq!(free.unwrap(), 1);
}

#[tokio::test]
async fn joining_two_people_never_deadlocks_with_a_forget_of_the_page_of_one() {
    let db = db_init("join_forget_page", &["a"]);
    let c = owner(&db).await;
    let s = store(&db, 1).await;
    batch!(
        c,
        "INSERT INTO memory.people(name) VALUES ('Kim'),('Kim K');
         INSERT INTO channels.accounts(channel,key) VALUES ('mail','kim'),('chat','kim');
         INSERT INTO memory.person_links(account_id,person_id)
             SELECT account_id,person_id FROM channels.accounts JOIN memory.people
                 ON people.name = CASE channel WHEN 'mail' THEN 'Kim' ELSE 'Kim K' END;
         INSERT INTO memory.link_proposals(n,account_a,account_b,evidence)
             SELECT 1,min(account_id),max(account_id),'{\"name\":\"Kim\"}' FROM channels.accounts;
         INSERT INTO memory.pages(slug,agent_id,type,title,compiled_truth,person)
             SELECT 'kim','*','person','Kim','','roster:'||max(person_id) FROM memory.people WHERE name LIKE 'Kim%';
         INSERT INTO goals.todos(todo_id,keeper,what,once_key,opened_by)
             VALUES (gen_random_uuid(),'a','Same person?','linking','agent')"
    );
    let conv = open_conv(&c, "a", "app").await;
    let who = Some("person:owner");
    let (order, _, _) =
        insert_turn_msg(&c, conv, "a", "running", "order", who, "Forget page:kim.").await;
    let (agent, targets) = (AgentId::new("a"), [TargetRef::Page("kim".into())]);
    let dsn = db.owner_dsn();
    // The command reaches the page first. It must not wait for the events lock after that.
    batch!(
        c,
        "BEGIN; SELECT FROM memory.pages WHERE slug='kim' FOR UPDATE"
    );
    let joined = tokio::task::spawn_blocking(move || {
        lina_cli(
            &[("LINA_STORE_OWNER_DSN", &dsn)],
            &["roster", "answer", "1", "same"],
        )
    });
    let (joined, forgotten, ()) = tokio::join!(
        joined,
        async {
            waiting(&c, 1).await;
            forget::run(&s, None, &agent, order, &targets, Scope::Item).await
        },
        async {
            waiting(&c, 2).await;
            batch!(c, "COMMIT");
        }
    );
    cli_ok(&joined.unwrap());
    assert_eq!(forgotten.unwrap().forgotten, ["page:kim"]);
    assert_eq!(cnt!(c, "memory.pages WHERE slug='kim'"), 0);
    assert_eq!(cnt!(c, "memory.people_joined"), 1);
    assert_eq!(cnt!(c, "goals.todos WHERE state='open'"), 0);
}
