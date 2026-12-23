use super::*;
use lina_core::{
    scheduler::{RoutineChange, cron},
    store::AgentId,
};
#[test]
fn owner_mail_report() {
    let db = support::database("owner_mail_report");
    let runtime = || {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
    };
    let b = "other-period@example.test";
    runtime().block_on(async {
        let _fixture = launch(&db, home(), b, true).await;
    });
    runtime().block_on(report(&db, b));
}

async fn report(db: &support::Database, b: &'static str) {
    let account = "report-period@example.test";
    let mut f = launch(db, home(), account, false).await;
    let store = Store::connect(&db.app_dsn(), 4).await.unwrap();
    let id = cron::set(
        &store,
        &AgentId::new("alpha"),
        "mail report",
        RoutineChange {
            cron: Some("0 0 * * *"),
            zone: Some("UTC"),
            prompt: Some("Mail count"),
            ..Default::default()
        },
        DateTime::from(SystemTime::now()),
    )
    .await
    .unwrap()
    .unwrap()
    .0;
    assert_eq!(
        f.declaration(
            "alpha",
            id,
            true,
            Method::PUT,
            json!({"revision":f.revision(id).await,"account":account})
        )
        .await,
        204
    );
    let client = f.store.client().await.unwrap();
    let hold = async |f: &mut Fixture| {
        f.source.lock().unwrap().readable = false;
        tokio::time::pause();
        tokio::time::advance(Duration::from_secs(605)).await;
        tokio::time::resume();
        f.id=tokio::time::timeout(Duration::from_secs(10),async{loop{
            lina_core::memory::channel_notices(&store,DateTime::from(SystemTime::now())).await;
            if let Some(row)=client.query_opt("SELECT notice_id::text,p.failed_code FROM talk.notices n JOIN memory.channel_passes p ON p.channel='mail' AND p.node='core' AND n.at>=p.held_at WHERE n.kind='channel_failing' AND n.data->>'machine'='core' ORDER BY n.at DESC LIMIT 1",&[]).await.unwrap(){println!("CASE held {}",row.get::<_,String>(1));break row.get(0);}
            tokio::time::sleep(Duration::from_millis(80)).await;
        }}).await.unwrap();
    };
    hold(&mut f).await;
    let question = f.call(None).await;
    assert_eq!(question.status, 200);
    let expired = json!({"attempt":question.json()["attempt"],"retry":true});
    tokio::time::pause();
    tokio::time::advance(Duration::from_secs(301)).await;
    tokio::time::resume();
    assert_eq!(f.call(Some(&expired)).await.status, 409);
    let root = f.root.clone();
    let owner_talk = async |phase: &str| {
        let base = root.strip_suffix("/api/lina/notices").unwrap();
        let reply = lina_core::http::client()
            .build()
            .unwrap()
            .get(format!("{base}/api/lina/agents/alpha/talk"))
            .header("x-lina-token", server::TOKEN)
            .header("x-forwarded-for", server::OWNER_ADDRESS)
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .json::<Value>()
            .await
            .unwrap();
        let rows = reply["messages"].as_array().unwrap();
        let hits = [
            "Mail access refused",
            "Recovered one mail message",
            "Quiet draft must stay hidden",
        ]
        .map(|text| rows.iter().filter(|r| r.to_string().contains(text)).count());
        println!("CASE API {phase} hits={hits:?} rows={}", rows.len());
        hits
    };
    let fire = async |id: uuid::Uuid, n: i64| {
        let url = format!(
            "{}/agents/alpha/automations/{id}/run",
            root.strip_suffix("/notices").unwrap()
        );
        if n > 1 {
            let advanced=client.execute("UPDATE public.fires SET fired_at=fired_at-interval '16 minutes' WHERE routine_id=$1",&[&id]).await.unwrap();
            assert_eq!(advanced, n as u64 - 1);
        }
        let res = lina_core::http::client()
            .build()
            .unwrap()
            .post(&url)
            .header("x-lina-token", server::TOKEN)
            .header("x-forwarded-for", server::OWNER_ADDRESS)
            .send()
            .await
            .unwrap();
        assert!(res.status().is_success(), "{}", res.status());
        tokio::time::timeout(Duration::from_secs(30), async {
            loop {
                let rows=client.query("SELECT t.state, f.outcome, f.reason FROM public.fires f JOIN talk.turns t USING(turn_id) WHERE f.routine_id=$1 ORDER BY f.slot", &[&id]).await.unwrap();
                if rows.len() == n as usize && rows.iter().all(|r| matches!(r.get::<_,String>(0).as_str(),"complete"|"failed"|"stopped")) {
                    let row=rows.last().unwrap();
                    println!("CASE run {n} state={} outcome={:?}", row.get::<_,String>(0),row.get::<_,Option<String>>(1));
                    assert_eq!(row.get::<_,String>(0),"complete");
                    if n != 6 && n != 10 {
                        assert_eq!(row.get::<_,Option<String>>(1).as_deref(),Some("failed"));
                    }
                    break;
                }
                tokio::time::sleep(Duration::from_millis(80)).await;
            }
        }).await.unwrap();
    };
    for (n, phase, expected) in [
        (1, "failure1", [0, 0, 0]),
        (2, "failure2", [0, 0, 0]),
        (3, "failure3", [0, 0, 0]),
        (4, "wrong", [1, 0, 0]),
        (5, "unbound", [2, 0, 0]),
        (6, "normal", [2, 1, 0]),
    ] {
        fire(id, n).await;
        let actual = owner_talk(phase).await;
        assert_eq!(actual, expected);
        if n <= 3 {
            let row = client.query_one("SELECT (SELECT count(*) FROM talk.notices WHERE kind='channel_failing' AND data->>'machine'='core'), (SELECT count(*) FROM public.outgoing WHERE kind='question'), (SELECT count(*) FROM public.fires WHERE routine_id=$1 AND outcome='failed' AND quiet)", &[&id]).await.unwrap();
            assert_eq!(row.get::<_, i64>(0), 1);
            assert_eq!(row.get::<_, i64>(1), 0);
            assert_eq!(row.get::<_, i64>(2), n);
        }
    }
    let retry = json!({"attempt":f.call(None).await.json()["attempt"],"retry":true});
    f.source.lock().unwrap().readable = true;
    assert_eq!(f.call(Some(&retry)).await.status, 200);
    let prior = f.id.clone();
    assert_eq!(f.call(None).await.status, 409);
    hold(&mut f).await;
    assert_ne!(prior, f.id);
    let request = async |method, id: &str| {
        send(
            lina_core::http::client()
                .build()
                .unwrap()
                .request(method, format!("{root}/{id}/mail-recovery"))
                .header("x-lina-token", server::TOKEN)
                .header("x-forwarded-for", server::OWNER_ADDRESS),
        )
        .await
    };
    assert_eq!(request(Method::GET, &prior).await.status, 409);
    let empty = request(Method::HEAD, &f.id).await;
    assert_eq!(empty.status, 200);
    assert!(empty.body.is_empty());
    assert_eq!(f.call(Some(&retry)).await.status, 409);
    fire(id, 7).await;
    assert_eq!(owner_talk("changed").await, [3, 1, 0]);
    let second_question = f.call(None).await;
    assert_eq!(second_question.status, 200);
    for (n, phase) in [(8, "same"), (9, "again"), (10, "quiet")] {
        fire(id, n).await;
        assert_eq!(owner_talk(phase).await, [3, 1, 0]);
    }
    fire(id, 11).await;
    assert_eq!(owner_talk("mixed").await, [4, 1, 0]);
    let other = cron::set(
        &store,
        &AgentId::new("alpha"),
        "other report",
        RoutineChange {
            cron: Some("0 0 * * *"),
            zone: Some("UTC"),
            prompt: Some("Other"),
            ..Default::default()
        },
        DateTime::from(SystemTime::now()),
    )
    .await
    .unwrap()
    .unwrap()
    .0;
    fire(other, 1).await;
    assert_eq!(owner_talk("other").await, [5, 1, 0]);
    let second_retry = json!({"attempt":second_question.json()["attempt"],"retry":true});
    f.source.lock().unwrap().readable = true;
    assert_eq!(f.call(Some(&second_retry)).await.status, 200);
    assert_eq!(
        f.declaration(
            "alpha",
            id,
            true,
            Method::DELETE,
            json!({"revision":f.revision(id).await,"account":account})
        )
        .await,
        204
    );
    f.source.lock().unwrap().account = b;
    assert_eq!(
        f.declaration(
            "alpha",
            id,
            true,
            Method::PUT,
            json!({"revision":f.revision(id).await,"account":b})
        )
        .await,
        204
    );
    f.source.lock().unwrap().account = account;
    let previous = f.id.clone();
    hold(&mut f).await;
    assert_ne!(previous, f.id);
    assert_eq!(f.call(None).await.status, 200);
    assert_eq!(f.call(Some(&second_retry)).await.status, 409);
    fire(id, 12).await;
    assert_eq!(owner_talk("account").await, [6, 1, 0]);
    assert_eq!(
        client
            .query_one("SELECT count(*) FROM memory.routine_periods", &[])
            .await
            .unwrap()
            .get::<_, i64>(0),
        0
    );
    println!("CASE manual period writes 0");
}
