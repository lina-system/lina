use super::*;
use chrono::Utc;
use lina_core::{
    memory::routine_outputs::{self, Expectation, Gap, Status},
    scheduler::{RoutineChange, cron},
    store::AgentId,
};
use uuid::Uuid;

pub(super) async fn declare(f: &Fixture, id: Uuid) {
    let body = json!({"revision":f.revision(id).await,"account":"period@example.test"});
    assert_eq!(
        f.declaration("alpha", id, true, Method::PUT, body).await,
        204
    );
}

pub(super) async fn pass(f: &Fixture) {
    let before = f.source.lock().unwrap().lists;
    tokio::time::pause();
    tokio::time::advance(Duration::from_secs(605)).await;
    tokio::time::resume();
    tokio::time::timeout(Duration::from_secs(5), async {
        while f.source.lock().unwrap().lists < before + 2 {
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    })
    .await
    .unwrap();
    tokio::time::sleep(Duration::from_millis(650)).await;
}

pub(super) async fn counts(f: &Fixture) -> [i64; 4] {
    let c = f.store.client().await.unwrap();
    let row=c.query_one("SELECT count(*),count(r.id),count(*) FILTER(WHERE p.gap='unrecoverable' AND r.id IS NULL),count(*) FILTER(WHERE r.value=0 AND r.backfilled AND memory.source_is_live(r.source_id)) FROM memory.routine_periods p LEFT JOIN memory.routine_records r ON p.id=r.period_id",&[]).await.unwrap();
    [0, 1, 2, 3].map(|n| row.get(n))
}

#[tokio::test]
async fn a_large_period_resumes_without_relisting_the_inbox() {
    let db = support::database("period_progress");
    let f = launch(&db, home(), "period@example.test", true).await;
    let store = Store::connect(&db.app_dsn(), 3).await.unwrap();
    let now = DateTime::<Utc>::from(SystemTime::now());
    let id = cron::set(
        &store,
        &AgentId::new("alpha"),
        "daily",
        RoutineChange {
            cron: Some("0 0 * * *"),
            zone: Some("UTC"),
            prompt: Some("Daily count"),
            ..Default::default()
        },
        now - chrono::Duration::days(1),
    )
    .await
    .unwrap()
    .unwrap()
    .0;
    f.source.lock().unwrap().bulk = true;
    declare(&f, id).await;
    let c = f.store.client().await.unwrap();
    tokio::time::timeout(Duration::from_secs(24), async {
        while !c
            .query_one(
                "SELECT EXISTS(SELECT FROM public.fires WHERE routine_id=$1 AND dispatch='ended')",
                &[&id],
            )
            .await
            .unwrap()
            .get::<_, bool>(0)
        {
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    })
    .await
    .unwrap();
    assert_eq!(counts(&f).await, [1, 0, 0, 0]);
    pass(&f).await;
    let row = c
        .query_one("SELECT r.value,r.backfilled,p.starts_at FROM memory.routine_records r JOIN memory.routine_periods p ON p.id=r.period_id", &[])
        .await
        .unwrap();
    assert_eq!(row.get::<_, i64>(0), 47);
    assert!(row.get::<_, bool>(1));
    let after = DateTime::<Utc>::from(row.get::<_, SystemTime>(2)).timestamp() - 1;
    let source = f.source.lock().unwrap();
    let listings = source
        .range_calls
        .iter()
        .filter(|q| q.contains(&format!("after%3A{after}")))
        .count();
    assert_eq!(listings, 1, "{:?}", source.range_calls);
    println!(
        "PERIOD 47 messages, one backfill, inbox queries {:?}",
        source.range_calls
    );
}

#[test]
fn period_claims_after_restart() {
    let runtime = || {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
    };
    let db = support::database("period_restart");
    let folder = home();
    let (id,permanent,retry)=runtime().block_on(async{
        let f=launch(&db,folder.clone(),"period@example.test",true).await;
        let store=Store::connect(&db.app_dsn(),3).await.unwrap();
        let now=DateTime::<Utc>::from(SystemTime::now());
        let keeper=AgentId::new("alpha");
        let id=cron::set(&store,&keeper,"daily",RoutineChange{cron:Some("0 0 * * *"),zone:Some("UTC"),prompt:Some("Daily count"),..Default::default()},now-chrono::Duration::days(3)).await.unwrap().unwrap().0;
        declare(&f,id).await;
        let c=f.store.client().await.unwrap();
        tokio::time::timeout(Duration::from_secs(24),async{
            while !c.query_one("SELECT EXISTS(SELECT FROM public.fires WHERE routine_id=$1 AND dispatch='ended')",&[&id]).await.unwrap().get::<_,bool>(0){tokio::time::sleep(Duration::from_millis(100)).await;}
        }).await.unwrap();
        assert_eq!(counts(&f).await,[3,1,0,0]);
        let rows=c.query("SELECT b.account_id,b.revision,p.starts_at,p.ends_at FROM memory.routine_periods p JOIN memory.routine_bindings b ON b.id=p.binding_id WHERE p.gap='missing_value' ORDER BY p.starts_at",&[]).await.unwrap();
        let at=|i:usize,j:usize| DateTime::<Utc>::from(rows[i].get::<_,SystemTime>(j));
        let e=Expectation{keeper:keeper.clone(),routine_id:id,account_id:rows[0].get(0),revision:rows[0].get(1),start:at(0,2),end:at(0,3),zone:"UTC".into(),output:"mail_count".into()};
        // The fixture's retention cutoff covers only the first period. Gmail supplies no such guarantee.
        let cutoff=at(1,2);
        assert!(e.end<=cutoff && at(1,3)>cutoff);
        assert_eq!(store.scoped(&keeper,async |tx|routine_outputs::mark_missing(tx,&e,Gap::Unrecoverable).await).await.unwrap(),Status::Unrecoverable);
        println!("PROOF synthetic retention cutoff covers 1 of 2 gaps");
        (id,e.start.timestamp()-1,cutoff.timestamp()-1)
    });
    runtime().block_on(async {
        let f = launch(&db, folder.clone(), "period@example.test", false).await;
        let calls = |at: i64| {
            f.source
                .lock()
                .unwrap()
                .range_calls
                .iter()
                .filter(|q| q.contains(&format!("after%3A{at}")))
                .count()
        };
        pass(&f).await;
        assert_eq!(counts(&f).await, [3, 1, 1, 0]);
        assert_eq!(calls(retry), 0);
        println!("PROOF restarted without owner declaration: 0 retries");
        declare(&f, id).await;
        f.source.lock().unwrap().partial = Some(retry);
        pass(&f).await;
        assert_eq!(counts(&f).await, [3, 1, 1, 0]);
        assert_eq!(calls(retry), 1);
        println!("PROOF partial list: 1 range request, 0 writes");
        f.source.lock().unwrap().partial = None;
        pass(&f).await;
        assert_eq!(counts(&f).await, [3, 2, 1, 1]);
        assert_eq!(calls(retry), 2);
        assert_eq!(calls(permanent), 0);
        println!("PROOF recovery: 1 range request, 1 backfill, permanent 0 requests");
    });
    runtime().block_on(async {
        let f = launch(&db, folder, "period@example.test", false).await;
        declare(&f, id).await;
        pass(&f).await;
        assert_eq!(counts(&f).await, [3, 2, 1, 1]);
        assert!(!f.source.lock().unwrap().range_calls.iter().any(|q| {
            [permanent, retry]
                .iter()
                .any(|at| q.contains(&format!("after%3A{at}")))
        }));
        println!("PROOF second restart with declaration: 0 replays");
    });
}

#[test]
fn owner_mail_count_lifecycle() {
    const A: &str = "period@example.test";
    const B: &str = "other-period@example.test";
    let db = support::database("period_lifecycle");
    let runtime = || {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
    };
    let set = async |cron: &str| {
        let store = Store::connect(&db.app_dsn(), 3).await.unwrap();
        cron::set(
            &store,
            &AgentId::new("alpha"),
            "cross",
            RoutineChange {
                cron: Some(cron),
                zone: Some("UTC"),
                prompt: Some("Daily count"),
                ..Default::default()
            },
            DateTime::<Utc>::from(SystemTime::now()) - chrono::Duration::days(3),
        )
        .await
        .unwrap()
        .unwrap()
        .0
    };
    let verify = async |f: &Fixture, id: Uuid, revision: i64, account: &str| {
        let c = f.store.client().await.unwrap();
        let sql = "SELECT count(*) FROM memory.routine_bindings b JOIN memory.channel_accounts a USING(account_id) JOIN memory.routine_periods p ON p.binding_id=b.id JOIN memory.routine_records o ON o.period_id=p.id JOIN public.fires f ON f.turn_id=o.turn_id WHERE b.routine_id=$1 AND b.revision=$2 AND a.key=$3 AND f.routine_revision=b.revision AND f.slot=p.ends_at AND f.dispatch='ended' AND memory.source_is_live(o.source_id) AND NOT o.backfilled";
        println!("OWNER checking revision {revision}");
        let outcome = tokio::time::timeout(Duration::from_secs(22), async {
            while c
                .query_one(sql, &[&id, &revision, &account])
                .await
                .unwrap()
                .get::<_, i64>(0)
                != 1
            {
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
        })
        .await;
        if outcome.is_err() {
            let rows=c.query("SELECT b.revision,f.dispatch,count(p.id),count(o.id) FROM memory.routine_bindings b LEFT JOIN public.fires f ON f.routine_id=b.routine_id AND f.routine_revision=b.revision LEFT JOIN memory.routine_periods p ON p.binding_id=b.id LEFT JOIN memory.routine_records o ON o.period_id=p.id GROUP BY 1,2",&[]).await.unwrap();
            for row in rows {
                println!(
                    "OWNER revision {} fire {:?} periods {} records {}",
                    row.get::<_, i64>(0),
                    row.get::<_, Option<String>>(1),
                    row.get::<_, i64>(2),
                    row.get::<_, i64>(3)
                );
            }
            panic!("missing revision {revision}");
        }
    };
    let body = |revision: i64, account: &str| json!({"revision":revision,"account":account});
    let (id, first) = runtime().block_on(async {
        let f = launch(&db, home(), A, true).await;
        let id = set("0 0 * * *").await;
        let rev = f.revision(id).await;
        for invalid in [
            json!({}),
            json!({"revision":rev,"account":null}),
            json!({"account":A}),
        ] {
            assert_eq!(
                f.declaration("alpha", id, true, Method::PUT, invalid).await,
                400
            );
        }
        assert_eq!(
            f.declaration("alpha", id, true, Method::PUT, body(rev, B))
                .await,
            409
        );
        for _ in 0..2 {
            declare(&f, id).await;
        }
        verify(&f, id, rev, A).await;
        assert_eq!(counts(&f).await, [3, 1, 0, 0]);
        println!("OWNER A repeated PUT 204, 3 periods, 1 live record");
        (id, rev)
    });
    runtime().block_on(async{
        let f=launch(&db,home(),B,false).await;
        let call=async |method,rev,account:&str|f.declaration("alpha",id,true,method,body(rev,account)).await;
        assert_eq!(call(Method::PUT,first,A).await,409);
        assert_eq!(call(Method::PUT,first,B).await,409);
        assert_eq!(call(Method::DELETE,first,B).await,409);
        for _ in 0..2 {assert_eq!(call(Method::DELETE,first,A).await,204);}
        let second=f.revision(id).await;
        assert_eq!(second,first+1);
        assert_eq!(call(Method::PUT,second,B).await,204);
        assert_eq!(call(Method::DELETE,first,A).await,409);
        let action=async |agent:&str,op:&str| {
            let url=format!("{}/agents/{agent}/automations/{id}/{op}",f.root.strip_suffix("/notices").unwrap());
            let response=send(lina_core::http::client().build().unwrap().post(url).header("x-lina-token",server::TOKEN).header("x-forwarded-for",server::OWNER_ADDRESS)).await;
            response.conforms("platform",&format!("POST /agents/{{agent}}/automations/{{id}}/{op}"));
            response
        };
        assert_eq!(action("beta","pause").await.status,404);
        assert_eq!(f.revision(id).await,second);
        for (op,delta) in [("resume",0),("pause",1),("pause",1),("resume",2),("resume",2)] {
            let response=action("alpha",op).await;
            assert_eq!(response.status,200);
            assert_eq!(response.json()["revision"],second+delta);
            assert_eq!(f.revision(id).await,second+delta);
            if delta>0 {for method in [Method::PUT,Method::DELETE]{assert_eq!(call(method,second,B).await,409);}}
        }
        println!("OWNER rejected pause +0, resume +0, pause +1, repeat +0, resume +1, repeat +0");
        let resumed=f.revision(id).await;
        assert_eq!(resumed,second+2);
        assert_eq!(call(Method::PUT,resumed,B).await,204);
        // The scheduler uses wall time for the minimum interval between two real fires.
        assert_eq!(f.store.client().await.unwrap().execute("UPDATE public.fires SET fired_at=fired_at-interval '1 hour' WHERE routine_id=$1 AND dispatch='ended'",&[&id]).await.unwrap(),1);
        assert_eq!(id,set("1 0 * * *").await);
        let latest=f.revision(id).await;
        assert_eq!(latest,resumed+1);
        for method in [Method::PUT,Method::DELETE]{assert_eq!(call(method,resumed,B).await,409);}
        assert_eq!(call(Method::PUT,latest,B).await,204);
        verify(&f,id,latest,B).await;
        verify(&f,id,first,A).await;
        let missing="SELECT extract(epoch FROM p.starts_at)::bigint-1 FROM memory.routine_periods p JOIN memory.routine_bindings b ON b.id=p.binding_id WHERE b.routine_id=$1 AND b.revision=$2 AND p.gap='missing_value' ORDER BY p.starts_at LIMIT 1";
        let after=f.store.client().await.unwrap().query_one(missing,&[&id,&latest]).await.unwrap().get::<_,i64>(0);
        f.source.lock().unwrap().partial=Some(after);
        let totals=async |account:&str| {
            let row=f.store.client().await.unwrap().query_one("SELECT count(*),count(o.id),count(*) FILTER (WHERE o.backfilled AND memory.source_is_live(o.source_id) AND p.ends_at>p.starts_at AND m.native->>'mail_period'=p.id::text AND s.turn_id=o.turn_id) FROM memory.routine_periods p JOIN memory.routine_bindings b ON b.id=p.binding_id JOIN memory.channel_accounts a USING(account_id) LEFT JOIN memory.routine_records o ON o.period_id=p.id LEFT JOIN memory.sources s ON s.source_id=o.source_id LEFT JOIN talk.messages m ON m.message_id=s.message_id WHERE a.key=$1",&[&account]).await.unwrap();
            [0,1,2].map(|i|row.get::<_,i64>(i))
        };
        assert_eq!(totals(B).await,[3,1,0]);
        for _ in 0..2 {
            pass(&f).await;
            assert_eq!(totals(A).await,[3,1,0]);
            assert_eq!(totals(B).await,[3,2,1]);
        }
        assert_eq!(call(Method::DELETE,latest,B).await,204);
        f.source.lock().unwrap().partial=None;
        let calls=f.source.lock().unwrap().range_calls.clone();
        pass(&f).await;
        assert!(!f.source.lock().unwrap().range_calls[calls.len()..].iter().any(|q|q.contains(&format!("after%3A{after}"))));
        assert_eq!(totals(A).await,[3,1,0]);
        assert_eq!(totals(B).await,[3,2,1]);
        assert_eq!(action("alpha","run").await.json()["revision"],latest+1);
        assert_eq!(f.revision(id).await,latest+1);
        println!("OWNER A to B restart, duplicate DELETE, pause resume edit, stale writes rejected, periods/records/backfills A 3/1/0 B 3/2/1, second pass +0, released retries 0, manual run revision +0");
    });
}

#[tokio::test]
async fn release_during_mail_read() {
    let db = support::database("release_during_mail_read");
    let f = launch(&db, home(), "period@example.test", true).await;
    let store = Store::connect(&db.app_dsn(), 3).await.unwrap();
    let gate = Arc::new(tokio::sync::Barrier::new(2));
    f.source.lock().unwrap().gate = Some(gate.clone());
    let id = cron::set(
        &store,
        &AgentId::new("alpha"),
        "racing",
        RoutineChange {
            cron: Some("0 0 * * *"),
            zone: Some("UTC"),
            prompt: Some("Daily count"),
            ..Default::default()
        },
        DateTime::<Utc>::from(SystemTime::now()) - chrono::Duration::days(3),
    )
    .await
    .unwrap()
    .unwrap()
    .0;
    let body = json!({"revision":f.revision(id).await,"account":"period@example.test"});
    declare(&f, id).await;
    tokio::time::timeout(Duration::from_secs(20), gate.wait())
        .await
        .unwrap();
    assert_eq!(
        f.declaration("alpha", id, true, Method::DELETE, body.clone())
            .await,
        204
    );
    assert_eq!(
        f.declaration("alpha", id, true, Method::PUT, body).await,
        409
    );
    declare(&f, id).await;
    gate.wait().await;
    let c = f.store.client().await.unwrap();
    tokio::time::timeout(Duration::from_secs(20), async {
        while !c
            .query_one(
                "SELECT EXISTS(SELECT FROM public.fires WHERE routine_id=$1 AND dispatch='ended')",
                &[&id],
            )
            .await
            .unwrap()
            .get::<_, bool>(0)
        {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .unwrap();
    drop(c);
    pass(&f).await;
    assert_eq!(counts(&f).await, [0; 4]);
    println!(
        "OWNER release during range read, old PUT rejected, re-declared, late periods and writes 0"
    );
}
