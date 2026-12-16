use super::*;
use chrono::Utc;
use lina_core::{
    scheduler::{RoutineChange, cron},
    store::AgentId,
};
use uuid::Uuid;

const ACCOUNT: &str = "report-period@example.test";
fn due(n: i64) -> DateTime<Utc> {
    "2096-04-01T00:00:00Z".parse::<DateTime<Utc>>().unwrap() + chrono::Duration::days(n)
}
async fn advance(seconds: u64) {
    tokio::time::pause();
    tokio::time::advance(Duration::from_secs(seconds)).await;
    tokio::time::resume();
}
async fn outage(f: &mut Fixture, store: &Store) {
    f.source.lock().unwrap().readable = false;
    advance(605).await;
    f.id=tokio::time::timeout(Duration::from_secs(10),async{loop{
        lina_core::memory::channel_notices(store,DateTime::from(SystemTime::now())).await;
        let c=f.store.client().await.unwrap();
        if let Some(row)=c.query_opt("SELECT notice_id::text FROM talk.notices n JOIN memory.channel_passes p ON p.channel='mail' AND p.node='core' AND n.at>=p.held_at WHERE n.kind='channel_failing' AND n.data->>'machine'='core' AND notice_id::text<>$1 ORDER BY n.at DESC LIMIT 1",&[&f.id]).await.unwrap(){break row.get(0);}
        tokio::time::sleep(Duration::from_millis(60)).await;
    }}).await.unwrap();
}
async fn prepare(db: &support::Database, model: Magpie) -> (Fixture, Store, Uuid, Value) {
    let mut f = launch_with_model(db, home(), ACCOUNT, true, Some(model)).await;
    let store = Store::connect(&db.app_dsn(), 4).await.unwrap();
    let id = cron::set(
        &store,
        &AgentId::new("alpha"),
        "scheduled mail",
        RoutineChange {
            cron: Some("0 0 * * *"),
            zone: Some("UTC"),
            prompt: Some("Check the daily inbox count."),
            ..Default::default()
        },
        due(0),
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
            json!({"revision":f.revision(id).await,"account":ACCOUNT})
        )
        .await,
        204
    );
    outage(&mut f, &store).await;
    let question = f.call(None).await;
    assert_eq!(question.status, 200);
    (f, store, id, question.json()["attempt"].clone())
}
async fn run(f: &Fixture, id: Uuid, n: i64, phase: &str) -> [i64; 5] {
    let reads = || {
        let s = f.source.lock().unwrap();
        (s.profiles, s.lists)
    };
    let (profiles, lists) = reads();
    f.source.lock().unwrap().routine_now = Some(due(n).into());
    advance(11).await;
    let c = f.store.client().await.unwrap();
    tokio::time::timeout(Duration::from_secs(25),async {
        while !c.query_one("SELECT EXISTS(SELECT FROM public.fires JOIN talk.turns USING(turn_id) WHERE routine_id=$1 AND slot=$2 AND dispatch='ended' AND talk.turns.state='complete')",&[&id,&SystemTime::from(due(n))]).await.unwrap().get::<_,bool>(0){tokio::time::sleep(Duration::from_millis(60)).await;}
    }).await.unwrap();
    let r=c.query_one("SELECT count(*),count(*) FILTER(WHERE outcome='failed'),count(*) FILTER(WHERE quiet AND outcome='failed'),(SELECT count(*) FROM talk.notices WHERE kind='channel_failing'),(SELECT count(*) FROM public.outgoing WHERE kind='question') FROM public.fires WHERE routine_id=$1 AND dispatch='ended'",&[&id]).await.unwrap();
    let stats = [0, 1, 2, 3, 4].map(|i| r.get::<_, i64>(i));
    let base = f.root.strip_suffix("/api/lina/notices").unwrap();
    let reply = reqwest::Client::new()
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
    let hits = ["Mail access refused", "Recovered one mail message"]
        .map(|text| rows.iter().filter(|r| r.to_string().contains(text)).count() as i64);
    println!(
        "SCHEDULE {phase} slot={} [ended,failed,quiet,alerts,questions]={stats:?} replies={hits:?} rows={}",
        due(n),
        rows.len()
    );
    let (p, l) = reads();
    println!("READ {phase} profiles={} lists={}", p - profiles, l - lists);
    assert_eq!(
        (p - profiles, l - lists),
        if phase == "mailbox" { (1, 0) } else { (2, 1) }
    );
    assert!(f.source.lock().unwrap().fail_profile_after.is_none());
    assert_eq!(stats[0], n);
    assert_eq!(stats[4], 0);
    [stats[1], stats[2], stats[3], hits[0], hits[1]]
}

#[tokio::test]
async fn scheduled_failure_needs_this_reads_cause() {
    let db = support::database("scheduled_mail_cause");
    let mut replies = Vec::new();
    for n in 1..=8 {
        if n == 7 {
            replies.push(crate::Reply::Stream(
                vec!["Recovered one mail message".into()],
                None,
            ));
            continue;
        }
        let mut calls = vec![(
            format!("failure-{n}"),
            "routine_report_failure".into(),
            json!({"source":"mail_count","reason":"sign_in_refused"}),
        )];
        if n == 8 {
            calls.push((
                "independent".into(),
                "routine_report_failure".into(),
                json!({"reason":"Other check failed"}),
            ));
        }
        replies.push(crate::Reply::Calls(calls));
        replies.push(crate::Reply::Stream(
            vec!["Mail access refused".into()],
            None,
        ));
    }
    let (f, _store, id, _attempt) = prepare(&db, Magpie::start(replies)).await;
    let mut results = Vec::new();
    for (i, phase) in [
        "same1",
        "same2",
        "same3",
        "different",
        "mailbox",
        "unconfirmed",
        "ordinary",
        "mixed",
    ]
    .into_iter()
    .enumerate()
    {
        {
            let mut s = f.source.lock().unwrap();
            s.account = if phase == "mailbox" {
                "other-period@example.test"
            } else {
                ACCOUNT
            };
            s.list_error = (phase == "different").then_some(StatusCode::FORBIDDEN);
            s.fail_profile_after = (phase == "unconfirmed").then_some(1);
        }
        results.push(run(&f, id, i as i64 + 1, phase).await);
    }
    assert_eq!(
        results,
        [
            [1, 1, 1, 0, 0],
            [2, 2, 1, 0, 0],
            [3, 3, 1, 0, 0],
            [4, 3, 1, 1, 0],
            [5, 3, 1, 2, 0],
            [6, 3, 1, 3, 0],
            [6, 3, 1, 3, 1],
            [7, 3, 1, 4, 1]
        ]
    );
}
