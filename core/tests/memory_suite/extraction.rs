use std::time::Duration;

use crate::magpie::{Magpie, Reply};
use crate::server::Core;
use crate::{db_init, open_conv, owner};
use tokio_postgres::Client;

pub(super) async fn wait_for(db: &Client, sql: &str) {
    tokio::time::timeout(Duration::from_secs(30), async {
        while !db.query_one(sql, &[]).await.unwrap().get::<_, bool>(0) {
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    })
    .await
    .expect(sql);
}

const SOURCE: &str = "INSERT INTO memory.sources(agent_id, turn_id, message_id, kind, origin, sha256, bytes, body)
    SELECT 'a', turn_id, message_id, 'file', $1, encode(sha256(convert_to($2::text,'UTF8')),'hex'), octet_length($2::text), $2
    FROM talk.messages WHERE role = 'tool' RETURNING source_id";

#[tokio::test]
async fn forgetting_the_message_while_extraction_finishes_withdraws_the_job_without_deadlock() {
    use lina_core::memory::{Extract, ExtractionOutcome, Refiner};

    let db = db_init("extraction_withdrawal", &["a"]);
    let o = owner(&db).await;
    let s = crate::store(&db, 1).await;
    let conv = open_conv(&o, "a", "app").await;
    ex!(
        o,
        "INSERT INTO talk.turns(turn_id,agent_id,conversation_id,state,model,reasoning_effort)
        VALUES(gen_random_uuid(),'a',$1,'running','test-model','medium')",
        conv
    );
    batch!(
        o,
        "INSERT INTO talk.messages(uid,source,agent_id,role,content,content_sha256,turn_id)
        SELECT 'sample','agent','a','tool','read','x',turn_id FROM talk.turns"
    );
    let id: i64 = q1!(o, SOURCE, "sample", "a withdrawn source");
    batch!(o, "UPDATE talk.turns SET state='complete', ended_at=now()");
    let job = Extract::Remaining;
    let pending = sc!(&s, "a", |tx| job.next(tx).await).unwrap();

    // Pause the forget transaction just before the update triggers cancellation.
    batch!(
        o,
        "BEGIN; SELECT FROM talk.messages WHERE role='tool' FOR UPDATE"
    );
    let forget = async {
        wait_for(
            &o,
            "SELECT EXISTS (SELECT FROM pg_locks WHERE NOT granted
            AND pg_backend_pid() = ANY(pg_blocking_pids(pid)))",
        )
        .await;
        batch!(
            o,
            "UPDATE talk.messages SET forgotten_at=now() WHERE role='tool'; COMMIT"
        );
    };
    let finish = async {
        sc!(&s, "a", |tx| job
            .store(tx, pending, ExtractionOutcome::Facts(Vec::new()))
            .await);
    };
    tokio::join!(forget, finish);
    let withdrawn: bool = q1!(
        o,
        "SELECT outcome='withdrawn' AND claim IS NULL
        FROM memory.extraction_jobs WHERE kind='source' AND item=$1",
        id
    );
    assert!(withdrawn);
}

#[tokio::test]
async fn the_last_call_goes_to_a_verified_citation_and_a_restart_adds_the_second_passage_once() {
    let db = db_init("extraction_priority", &["a"]);
    let o = owner(&db).await;
    let conv = open_conv(&o, "a", "app").await;
    ex!(
        o,
        "INSERT INTO talk.turns(turn_id,agent_id,conversation_id,state,model,reasoning_effort)
        VALUES(gen_random_uuid(),'a',$1,'running','test-model','medium')",
        conv
    );
    batch!(o, "INSERT INTO talk.messages(uid,source,agent_id,role,content,content_sha256,turn_id)
        SELECT 'sample','agent','a','tool','read','x',turn_id FROM talk.turns;
        INSERT INTO talk.messages(uid,source,agent_id,role,content,content_sha256,turn_id,speaker)
        SELECT 'owner','agent','a','user','ok','x',turn_id,'owner' FROM talk.turns;
        SET lina.agent_id = 'a';
        SELECT memory.add_line(memory.page_for('organization','Acme','{}',false,true), NULL, current_date,
            'Already saved', ARRAY[(SELECT message_id FROM talk.messages WHERE role='user')]);");
    let first: i64 = q1!(o, SOURCE, "first", "North \u{00e9} 42 units");
    let cited: i64 = q1!(o, SOURCE, "second", "Acme delivered 42 units");
    let passage: i64 = q1!(o, "SELECT memory.add_span($1,0,23)", cited);
    batch!(o, "CREATE TABLE talk.answer_citations (turn_id uuid, agent_id text, source_id bigint, span_id bigint);
        GRANT SELECT ON talk.answer_citations TO lina_app;
        INSERT INTO memory.extraction_calls SELECT current_date + n, 1999 FROM generate_series(-1,1) n;
        UPDATE talk.turns SET state='complete', ended_at=now();");
    ex!(
        o,
        "INSERT INTO talk.answer_citations SELECT turn_id,'a',$1,$2 FROM talk.turns CROSS JOIN generate_series(1,2)",
        cited,
        passage
    );
    ex!(
        o,
        "INSERT INTO talk.answer_citations SELECT turn_id,'a',$1,$2 FROM talk.turns",
        first,
        passage
    );
    let answer = |quote: &str| {
        Reply::Stream(vec![serde_json::json!({"facts":[
        {"kind":"company","name":"Acme","date":"2026-01-01","fact":"Acme shipped 42 units","quote":quote},
        {"kind":"company","name":"Acme","date":"2026-01-01","fact":"Already saved","quote":quote}
    ]}).to_string()], None)
    };
    let model = Magpie::start(vec![answer("Acme delivered 42 units"), answer("42 units")]);
    {
        let _core = Core::start(&db, &model);
        wait_for(
            &o,
            "SELECT EXISTS(SELECT FROM memory.lines WHERE use_state='used' AND grade='external')",
        )
        .await;
        let requests = model.requests();
        assert_eq!(requests.len(), 1);
        let body = requests[0].body.to_string();
        assert!(
            body.contains("Acme delivered")
                && body.contains("Already saved")
                && !body.contains("North")
        );
        let pending: i64 = q1!(
            o,
            "SELECT count(*) FROM memory.extraction_jobs WHERE outcome IS NULL AND claim IS NULL"
        );
        assert_eq!(pending, 1);
        let spent: i32 = q1!(o, "SELECT max(calls) FROM memory.extraction_calls");
        assert_eq!(spent, 2000);
    }
    batch!(o, "UPDATE memory.extraction_calls SET calls=1");
    let _core = Core::start(&db, &model);
    wait_for(
        &o,
        "SELECT count(*)=2 FROM memory.extraction_jobs WHERE outcome='done'",
    )
    .await;
    let passages: Vec<String> = rows! { o, "SELECT r.text FROM memory.lines l JOIN memory.line_sources s USING(line_id)
    CROSS JOIN LATERAL memory.read_span(s.span_id) r WHERE l.grade='external' AND l.use_state='used' ORDER BY r.text COLLATE \"C\"" };
    assert_eq!(passages, ["42 units", "Acme delivered 42 units"]);
    let repeated: i64 = q1!(
        o,
        "SELECT count(*) FROM memory.line_events WHERE kind='repeated'"
    );
    assert_eq!(repeated, 1);
    let kept: i64 = q1!(
        o,
        "SELECT count(*) FROM memory.lines l JOIN memory.line_sources s USING(line_id) WHERE l.text='Already saved' AND s.span_id IS NULL"
    );
    assert_eq!(kept, 1);
    let extra: i64 = q1!(
        o,
        "SELECT count(*) FROM memory.lines l JOIN memory.line_sources s USING(line_id) WHERE l.text='Already saved' AND s.span_id IS NOT NULL"
    );
    assert_eq!(extra, 0);
    assert_eq!(model.requests().len(), 2);
}

#[tokio::test]
async fn only_a_committed_success_publishes_a_turn_and_a_span_alone_is_not_a_citation() {
    let db = db_init("extraction_success", &["a"]);
    let o = owner(&db).await;
    let conv = open_conv(&o, "a", "app").await;
    for state in ["failed", "interrupted", "complete"] {
        ex!(
            o,
            "INSERT INTO talk.turns(turn_id,agent_id,conversation_id,state,model,reasoning_effort)
            VALUES(gen_random_uuid(),'a',$1,'running','test-model','medium')",
            conv
        );
        batch!(
            o,
            "BEGIN; UPDATE talk.turns SET state='complete' WHERE state='running'; ROLLBACK;"
        );
        ex!(
            o,
            "UPDATE talk.turns SET state=$1 WHERE state='running'",
            state
        );
    }
    batch!(o,"UPDATE talk.turns SET state='complete' WHERE state='complete';
        INSERT INTO talk.messages(uid,source,agent_id,role,content,content_sha256,turn_id)
        SELECT 'sample','agent','a','tool','read','x',turn_id FROM talk.turns WHERE state='complete';
        SET lina.agent_id='a';");
    let id: i64 = q1!(o, SOURCE, "sample", "Acme delivered 42 units");
    ex!(o, "SELECT memory.add_span($1,0,23)", id);
    batch!(
        o,
        "SET ROLE lina_app; SELECT memory.expand_turns(); SELECT memory.expand_turns();"
    );
    let turns: i64 = q1!(o, "SELECT count(*) FROM memory.turn_outbox");
    assert_eq!(turns, 1);
    let jobs: Vec<i64> = rows! { o, "SELECT item FROM memory.extraction_jobs WHERE cited='{}'" };
    assert_eq!(jobs, [id]);
}

/// One tool call can keep several sources on one message, and two of them can state the same fact.
#[tokio::test]
async fn a_forgotten_line_drawn_again_from_another_source_is_asked_for_once() {
    use lina_core::memory::forget::{self, Scope, TargetRef};
    use lina_core::memory::{Extract, Refiner};
    use lina_core::store::AgentId;

    let db = db_init("extraction_forgotten_line", &["a"]);
    let o = owner(&db).await;
    let s = crate::store(&db, 2).await;
    let agent = AgentId::new("a");
    let conv = open_conv(&o, "a", "app").await;
    ex!(
        o,
        "INSERT INTO talk.turns(turn_id,agent_id,conversation_id,state,model,reasoning_effort)
        VALUES(gen_random_uuid(),'a',$1,'running','test-model','medium')",
        conv
    );
    batch!(
        o,
        "INSERT INTO talk.messages(uid,source,agent_id,role,content,content_sha256,turn_id)
        SELECT 'read','agent','a','tool','read','x',turn_id FROM talk.turns; SET lina.agent_id='a'"
    );
    let _: i64 = q1!(o, SOURCE, "report", "Report: Acme shipped 72 crates.");
    let invoice = "Invoice: Acme was billed for 72 crates. The Lisbon office signed it.";
    let second: i64 = q1!(o, SOURCE, "invoice", invoice);
    batch!(o, "UPDATE talk.turns SET state='complete', ended_at=now()");

    let fact = |fact: &str, quote: &str| serde_json::json!({"kind":"company","name":"Acme","date":"2026-01-01","fact":fact,"quote":quote});
    let (forgotten, kept) = ("Acme sent 72 crates", "Acme has an office in Lisbon");
    let answer = |facts: &[serde_json::Value]| {
        Reply::Stream(vec![serde_json::json!({"facts": facts}).to_string()], None)
    };
    let mut replies = vec![answer(&[fact(forgotten, "Acme shipped 72 crates.")])];
    replies.extend((0..3).map(|_| {
        answer(&[
            fact(forgotten, "Acme was billed for 72 crates."),
            fact(kept, "The Lisbon office signed it."),
        ])
    }));
    let mock = Magpie::start(replies);
    let gateway = lina_core::model::Magpie::new(&mock.base_url(), "synthetic-magpie-key").unwrap();
    let job = Extract::Remaining;
    let step = async || {
        let batch = sc!(&s, "a", |tx| job.next(tx).await)?;
        let drawn = job.refine(&gateway, &agent, &batch).await.unwrap();
        let stored = s.scoped(&agent, async |tx| job.store(tx, batch, drawn).await);
        Some(stored.await.map_err(|error| format!("{error:?}")))
    };
    assert_eq!(step().await, Some(Ok(())));
    let line: i64 = q1!(
        o,
        "SELECT line_id FROM memory.lines WHERE text=$1",
        forgotten
    );
    let ordering = open_conv(&o, "a", "goal").await;
    let order = format!("Forget line:{line}.");
    let who = Some("person:owner");
    let (order, _, _) =
        crate::forget::insert_turn_msg(&o, ordering, "a", "running", "order", who, &order).await;
    forget::run(
        &s,
        None,
        &agent,
        order,
        &[TargetRef::Line(line)],
        Scope::Item,
    )
    .await
    .unwrap();

    // A claim that was never settled runs out after ten minutes.
    let mut asked = Vec::new();
    while asked.len() < 3
        && let Some(stored) = step().await
    {
        asked.push(stored);
        batch!(
            o,
            "UPDATE memory.extraction_jobs SET due_at=now() WHERE outcome IS NULL"
        );
    }
    let failures: i32 = q1!(
        o,
        "SELECT failures FROM memory.extraction_jobs WHERE kind='source' AND item=$1",
        second
    );
    assert_eq!(
        asked,
        [Ok(())],
        "the source is asked again, with {failures} failures counted"
    );
    let lines: Vec<String> = rows! { o, "SELECT text FROM memory.lines ORDER BY line_id" };
    assert_eq!(lines, [kept]);
}

pub(super) async fn seed_report(o: &Client, body: &str) -> i64 {
    let conv = open_conv(o, "a", "app").await;
    ex!(
        o,
        "INSERT INTO talk.turns(turn_id,agent_id,conversation_id,state,model,reasoning_effort)
        VALUES(gen_random_uuid(),'a',$1,'running','test-model','medium')",
        conv
    );
    batch!(
        o,
        "INSERT INTO talk.messages(uid,source,agent_id,role,content,content_sha256,turn_id)
        SELECT 'report','agent','a','tool','read','x',turn_id FROM talk.turns;
        SET lina.agent_id='a';"
    );
    let id: i64 = q1!(o, SOURCE, "report", body);
    batch!(o, "UPDATE talk.turns SET state='complete',ended_at=now();");
    id
}

pub(super) async fn extract_report(
    db: &crate::support::Database,
    o: &Client,
) -> (i64, Magpie, Core) {
    let id = seed_report(o, "Report: Acme shipped 72 crates.").await;
    let model = Magpie::start(vec![Reply::Stream(
        vec![
            serde_json::json!({"facts":[{
                "kind":"company","name":"Acme","date":"2026-01-01",
                "fact":"Acme sent 72 crates","quote":"Acme shipped 72 crates."
            }]})
            .to_string(),
        ],
        None,
    )]);
    let core = Core::start(db, &model);
    (id, model, core)
}

#[tokio::test]
async fn an_uncited_passage_is_searchable_before_the_nightly_batch() {
    let db = db_init("extraction_search", &["a"]);
    let o = owner(&db).await;
    let (id, model, _core) = extract_report(&db, &o).await;
    let visible = "SELECT EXISTS(SELECT FROM memory.search(ARRAY['crates'],NULL,NULL,50) h
        JOIN memory.lines l ON h.ref='line:'||l.line_id JOIN memory.line_sources ls USING(line_id)
        JOIN memory.spans p USING(span_id) CROSS JOIN LATERAL memory.read_span(p.span_id) r
        WHERE h.kind='line' AND l.text='Acme sent 72 crates' AND l.grade='external'
            AND NOT l.confirmed AND l.use_state='read' AND p.source_id=$1
            AND r.state='ok' AND r.text='Acme shipped 72 crates.')";
    let found = tokio::time::timeout(Duration::from_secs(30), async {
        while !o
            .query_one(visible, &[&id])
            .await
            .unwrap()
            .get::<_, bool>(0)
        {
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    })
    .await;
    assert!(found.is_ok(), "uncited passage missing from search");
    assert_eq!(model.requests().len(), 1);
    batch!(
        o,
        "UPDATE talk.messages SET forgotten_at=now() WHERE uid='report';"
    );
    let after: bool = q1!(o, visible, id);
    assert!(!after);
}

async fn shared_messages(o: &Client) -> i64 {
    batch!(o,"INSERT INTO talk.messages(uid,source,scope,role,content,content_sha256,conversation_id)
        VALUES('messages:trip','messages','agents','user','The ferry leaves at nine.','x','messages:room');
        INSERT INTO channels.accounts(channel,key) VALUES('talk','local'),('talk','other');
        INSERT INTO channels.rooms(account_id,key) SELECT account_id,'port' FROM channels.accounts WHERE key='local';
        INSERT INTO channels.messages(room_id,key,sender,ts,text,live,history_read)
        SELECT room_id,'first',account_id,now(),'When does it leave?',false,true FROM channels.rooms;");
    q1!(o,"INSERT INTO channels.messages(room_id,key,sender,ts,text,live)
        SELECT room_id,'second',a.account_id,now(),'The train leaves at noon.',true
        FROM channels.rooms CROSS JOIN channels.accounts a WHERE a.key='other' RETURNING message_id")
}

#[tokio::test]
async fn shared_message_withdrawal_cancels_in_flight_extraction_without_deadlock() {
    use lina_core::memory::{Extract, ExtractionOutcome, Refiner};
    use lina_core::store::AgentId;

    let db = db_init("shared_withdrawal", &["a"]);
    let o = owner(&db).await;
    let s = crate::store(&db, 1).await;
    let channel = shared_messages(&o).await;
    let conv = open_conv(&o, "a", "app").await;
    let (_, order, _) = crate::forget::insert_turn_msg(
        &o,
        conv,
        "a",
        "running",
        "a:order",
        Some("owner"),
        "Forget both messages",
    )
    .await;
    batch!(o, "SET lina.agent_id='a'");
    for (kind, reference, lock) in [
        (
            "kept",
            "msg:messages:trip".to_owned(),
            "SELECT FROM talk.messages WHERE source='messages' FOR UPDATE",
        ),
        (
            "channel",
            format!("chan:{channel}"),
            "SELECT FROM channels.messages WHERE live FOR UPDATE",
        ),
    ] {
        let job = Extract::Remaining;
        let pending = sc!(&s, "a", |tx| job.next(tx).await).unwrap();
        let mock = Magpie::start(vec![Reply::Stream(
            vec![serde_json::json!({
            "source_id":reference,"who":"The operator","when":"2026-01-01","what":"New departure"
        }).to_string()],
            None,
        )]);
        let gateway =
            lina_core::model::Magpie::new(&mock.base_url(), "synthetic-magpie-key").unwrap();
        let output = job
            .refine(&gateway, &AgentId::new("a"), &pending)
            .await
            .unwrap();
        assert!(matches!(output, ExtractionOutcome::Line(_)));
        batch!(o, "BEGIN");
        batch!(o, lock);
        let forget = async {
            wait_for(
                &o,
                "SELECT EXISTS (SELECT FROM pg_locks WHERE NOT granted
                AND pg_backend_pid() = ANY(pg_blocking_pids(pid)))",
            )
            .await;
            if kind == "kept" {
                batch!(
                    o,
                    "UPDATE talk.messages SET forgotten_at=now() WHERE source='messages'"
                );
            } else {
                let outcome: String = q1!(
                    o,
                    "SELECT outcome FROM memory.forget_channel($1,$2,'owner')",
                    channel,
                    order
                );
                assert_eq!(outcome, "forgotten");
            }
            batch!(o, "COMMIT");
        };
        let finish = async { sc!(&s, "a", |tx| job.store(tx, pending, output).await) };
        tokio::join!(forget, finish);
        assert_eq!(
            cnt!(
                o,
                "memory.extraction_jobs WHERE kind=$1 AND outcome='withdrawn' AND claim IS NULL",
                kind
            ),
            1
        );
        assert_eq!(cnt!(o, "memory.lines"), 0);
    }
}

#[tokio::test]
async fn kept_and_channel_messages_share_the_extraction_budget_and_queue() {
    let db = db_init("extraction_messages", &["a"]);
    let o = owner(&db).await;
    let channel = shared_messages(&o).await;
    let item = |source: &str, text: &str| {
        Reply::Stream(
            vec![
                serde_json::json!({
                    "source_id":source,"who":"The operator","when":"2026-01-01","what":text
                })
                .to_string(),
            ],
            None,
        )
    };
    let model = Magpie::start(vec![
        item("msg:messages:trip", "Ferry departure is at nine"),
        item(&format!("chan:{channel}"), "Train departure is at noon"),
    ]);
    let _core = Core::start(&db, &model);
    wait_for(
        &o,
        "SELECT count(*)=2 FROM memory.extraction_jobs WHERE outcome='done'",
    )
    .await;
    let kinds: Vec<String> = rows! {o,"SELECT kind FROM memory.extraction_jobs ORDER BY kind"};
    assert_eq!(kinds, ["channel", "kept"]);
    let calls: i64 = q1!(o, "SELECT sum(calls) FROM memory.extraction_calls");
    assert_eq!(calls, 2);
    assert_eq!(model.requests().len(), 2);
    let sources: i64 = q1!(
        o,
        "SELECT (SELECT count(*) FROM memory.line_sources) + (SELECT count(*) FROM memory.line_channel_sources)"
    );
    assert_eq!(sources, 2);
}

#[tokio::test]
async fn deferred_retry_and_expired_claim_wake_an_idle_refiner() {
    let db = db_init("extraction_wake", &["a"]);
    let o = owner(&db).await;
    let conv = open_conv(&o, "a", "app").await;
    ex!(
        o,
        "INSERT INTO talk.turns(turn_id,agent_id,conversation_id,state,model,reasoning_effort)
        VALUES(gen_random_uuid(),'a',$1,'running','test-model','medium')",
        conv
    );
    batch!(
        o,
        "INSERT INTO talk.messages(uid,source,agent_id,role,content,content_sha256,turn_id)
        SELECT 'wake','agent','a','tool','read','x',turn_id FROM talk.turns;
        SET lina.agent_id='a';"
    );
    let sentinel: i64 = q1!(o, SOURCE, "sentinel", "Acme opened depot zero.");
    let deferred: i64 = q1!(o, SOURCE, "deferred", "Acme opened depot one.");
    let claimed: i64 = q1!(o, SOURCE, "claimed", "Acme opened depot two.");
    batch!(
        o,
        "UPDATE talk.turns SET state='complete', ended_at=now();
        SET ROLE lina_app;
        SELECT memory.expand_turns();
        RESET ROLE;"
    );
    ex!(
        o,
        "UPDATE memory.extraction_jobs SET failures=1, claim=NULL, due_at=now()+interval '1 hour'
        WHERE kind='source' AND item=$1",
        deferred
    );
    ex!(
        o,
        "UPDATE memory.extraction_jobs SET claim=gen_random_uuid(), due_at=now()+interval '1 hour'
        WHERE kind='source' AND item=$1",
        claimed
    );
    let kept: i64 = q1!(
        o,
        "INSERT INTO talk.messages(uid,source,scope,role,content,content_sha256,conversation_id)
        VALUES('messages:wake','messages','agents','user','The depot opens at eight.','x','messages:room')
        RETURNING message_id"
    );
    ex!(
        o,
        "INSERT INTO memory.extraction_jobs(kind,item,agent_id,failures,due_at)
        VALUES('kept',$1,'*',1,now()+interval '1 hour')",
        kept
    );
    let source_facts = |fact: &str, quote: &str| {
        serde_json::json!({"facts":[{
            "kind":"company","name":"Acme","date":"2026-01-01","fact":fact,"quote":quote
        }]})
        .to_string()
    };
    let source_reply =
        |fact: &str, quote: &str| Reply::Stream(vec![source_facts(fact, quote)], None);
    let kept_reply = Reply::Stream(
        vec![
            serde_json::json!({
                "source_id":"msg:messages:wake","who":"The operator","when":"2026-01-01","what":"Depot opens at eight"
            })
            .to_string(),
        ],
        None,
    );
    let (release, held) = std::sync::mpsc::channel();
    let model = Magpie::keyed(
        |request| {
            let body = request.body.to_string();
            [
                "Acme opened depot zero.",
                "The depot opens at eight.",
                "Acme opened depot one.",
                "Acme opened depot two.",
            ]
            .into_iter()
            .find(|passage| body.contains(passage))
            .unwrap_or("none")
        },
        vec![
            (
                "Acme opened depot zero.",
                Reply::Gated(
                    vec![source_facts(
                        "Acme opened depot zero",
                        "Acme opened depot zero.",
                    )],
                    held,
                ),
            ),
            ("The depot opens at eight.", kept_reply),
            (
                "Acme opened depot one.",
                source_reply("Acme opened depot one", "Acme opened depot one."),
            ),
            (
                "Acme opened depot two.",
                source_reply("Acme opened depot two", "Acme opened depot two."),
            ),
        ],
    );
    let _core = Core::start(&db, &model);
    // Only the sentinel is due, however long the core takes to start. While its reply is held the refiner is in a pass, so
    // it reads the new due times when it works out how long to sleep. Nothing would wake it for a change made later.
    tokio::time::timeout(Duration::from_secs(30), async {
        while model.requests().is_empty() {
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    })
    .await
    .expect("the refiner did not start on the sentinel");
    let first = model.requests()[0].body.to_string();
    assert!(first.contains("Acme opened depot zero."), "{first}");
    let done: i64 = q1!(
        o,
        "SELECT count(*) FROM memory.extraction_jobs WHERE outcome IS NOT NULL"
    );
    assert_eq!(done, 0);
    let changed = ex!(
        o,
        "UPDATE memory.extraction_jobs SET due_at=now()+CASE
            WHEN kind='kept' AND item=$1 THEN interval '1200 milliseconds'
            WHEN item=$2 THEN interval '1600 milliseconds'
            ELSE interval '2000 milliseconds' END
        WHERE outcome IS NULL AND (kind='kept' AND item=$1 OR kind='source' AND item IN ($2,$3))",
        kept,
        deferred,
        claimed
    );
    assert_eq!(changed, 3);
    release.send(()).unwrap();
    wait_for(
        &o,
        &format!(
            "SELECT coalesce(outcome='done', false) FROM memory.extraction_jobs WHERE kind='source' AND item={sentinel}"
        ),
    )
    .await;
    tokio::time::timeout(Duration::from_secs(10), async {
        while !o
            .query_one(
                "SELECT count(*)=4 FROM memory.extraction_jobs WHERE outcome='done'",
                &[],
            )
            .await
            .unwrap()
            .get::<_, bool>(0)
        {
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    })
    .await
    .expect("deferred retry and expired claim did not wake an idle refiner");
    assert_eq!(model.requests().len(), 4);
}
