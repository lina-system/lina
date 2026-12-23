use std::collections::{BTreeMap, BTreeSet};
use std::time::Instant;

use crate::milestones::{MAKE, WRITE, line, project};
use crate::{db_init, forget::insert_turn_msg, open_conv, owner, store};
use futures_util::future::join_all;
use lina_core::memory::forget::{self, Scope, TargetRef};
use lina_core::memory::impact::{self, Input, Root, Scope as ImpactScope};
use lina_core::memory::keep::channels;
use lina_core::memory::milestones::MilestoneId;
use lina_core::memory::ontology::{Comparison, Consumer};
use lina_core::store::{AgentId, Store};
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
    let db = db_init("impact_race", &["a"]);
    let c = owner(&db).await;
    let s = store(&db, 4).await;
    let conv = open_conv(&c, "a", "app").await;
    let page = project(&c, false).await;
    let writers = join_all((0..2).map(|_| owner(&db))).await;
    for round in 0..20 {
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
        let mut held = Vec::new();
        for part in ["first", "second"] {
            let cited = line(&c, "*").await;
            ex!(
                c,
                "INSERT INTO memory.line_sources(line_id,message_id) VALUES ($1,$2)",
                cited,
                message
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
        let (forgotten, corrections) = tokio::join!(
            forget::run(&s, None, &agent, turn, &targets, Scope::Item),
            join_all(
                writers
                    .iter()
                    .zip(&held)
                    .map(async |(writer, (id, cited))| {
                        writer
                            .query_one(SEQ, &[id, &"2026-03-09", cited, &"again"])
                            .await
                    })
            )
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
        let selector = depend(&s, task(work), described).await;
        let on_task = depend(&s, reminder(alert), Input::Task(work)).await;
        let id: Uuid = q1!(c, MAKE, page, "Remix", "demo");
        let (seq, claim) = correct(&c, id, "2026-12-20", evidence, "start").await;
        let both = [task(work), reminder(alert)];
        for consumer in both {
            sc!(&s, "a", |tx| impact::settle(tx, SHARED, consumer).await);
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
        assert_numbered(&c).await;
    }
}

/// A forget that removes one claim's evidence and then touches a line a correction cites. The scope
/// is held until both wait, so a forget that did not lock that line first deadlocks.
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
async fn deleting_a_line_never_deadlocks_with_a_correction_that_cites_a_line_pointing_at_it() {
    let db = db_init("impact_linked", &["a"]);
    let c = owner(&db).await;
    let (writer, forgetter) = (owner(&db).await, owner(&db).await);
    let pid: i32 = q1!(forgetter, "SELECT pg_backend_pid()");
    let page = project(&c, false).await;
    for (state, column) in [("contested", "contested_with"), ("replaced", "replaced_by")] {
        let (gone, cited) = (line(&c, "*").await, line(&c, "*").await);
        ex!(
            c,
            &format!("UPDATE memory.lines SET state='{state}', {column}=$1 WHERE line_id=$2"),
            gone,
            cited
        );
        let supported: Uuid = q1!(c, MAKE, page, &format!("Supported {state}"), "demo");
        let moved: Uuid = q1!(c, MAKE, page, &format!("Moved {state}"), "demo");
        correct(&c, supported, "2026-03-06", gone, "start").await;
        let forget = async {
            ex!(forgetter, "DELETE FROM memory.lines WHERE line_id=$1", gone);
        };
        let corrected = correct_during(&c, &writer, forget, pid, moved, cited).await;
        assert!(corrected.is_ok(), "{column}: {corrected:?}");
    }
    assert_eq!(cnt!(c, "memory.claims"), 2);
    assert_numbered(&c).await;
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
        "INSERT INTO memory.channel_accounts(channel,key) VALUES ('mail','rin@example.test');
         INSERT INTO memory.channel_rooms(account_id,key) SELECT account_id,'inbox' FROM memory.channel_accounts;
         INSERT INTO memory.channel_messages(room_id,key,sender,ts,text,live)
             SELECT room_id,n::text,account_id,now(),'Delivery',true FROM memory.channel_rooms, generate_series(1,2) n"
    );
    let mut held = Vec::new();
    for key in ["1", "2"] {
        let cited = line(&c, "*").await;
        ex!(
            c,
            "INSERT INTO memory.line_channel_sources(line_id,message_id)
             SELECT $1,message_id FROM memory.channel_messages WHERE key=$2",
            cited,
            key
        );
        let id: Uuid = q1!(c, MAKE, page, key, "demo");
        held.push((id, cited));
    }
    correct(&c, held[0].0, "2026-03-06", held[0].1, "start").await;
    let forget = async {
        channels::leave_out(&mut operator, "mail", "rin@example.test", "inbox")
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
        Root::Milestone(id)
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
        Root::Milestone(a)
    )
    .await);
    let (seq, claim) = correct(&c, b, "2026-12-11", evidence, "b again").await;
    let both = Some(uses(&[(task(work), &[first, second])]));
    assert_eq!(found(&s, seq, Root::Claim(claim)).await, both);

    let settled = sc!(&s, "a", |tx| impact::settle(tx, SHARED, task(work)).await);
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
