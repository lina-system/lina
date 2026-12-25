use crate::{magpie::Magpie, send, server, support};
use axum::{
    Router,
    extract::State,
    http::{Method, StatusCode, Uri},
    response::IntoResponse,
    routing::get,
};
use chrono::DateTime;
use lina_core::{
    channels::readers::Endpoints,
    permissions::secrets::{Field, Secret, Secrets as _, StandIn, Vault},
    store::{OwnerStore, Store},
};
use serde_json::{Value, json};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};
use tokio::{net::TcpListener, sync::watch};

const GET: &str = "GET /notices/{id}/mail-recovery";
const POST: &str = "POST /notices/{id}/mail-recovery";

pub(super) const OPERATIONS: [(&str, &str); 2] = [("talk", GET), ("talk", POST)];

struct Source {
    routine_now: Option<SystemTime>,
    list_error: Option<StatusCode>,
    account: &'static str,
    readable: bool,
    lists: usize,
    profiles: usize,
    partial: Option<i64>,
    fail_profile_after: Option<usize>,
    bulk: bool,
    range_calls: Vec<String>,
    gate: Option<Arc<tokio::sync::Barrier>>,
    gate_query: String,
}

const PASS_LIMIT: Duration = Duration::from_secs(30);
// The scheduler can take ten seconds to start a turn, and many tests run turns side by side.
const TURN_LIMIT: Duration = Duration::from_secs(120);
const CREDENTIAL: &str = "fixture-mail-recovery-value";
const SIGN_IN: &str = "https://identity.example.test/authorize";
const CODE: &str = "fixture-mail-recovery-code";

fn refused() -> axum::response::Response {
    (
        StatusCode::UNAUTHORIZED,
        axum::Json(json!({"login":SIGN_IN,"code":CODE,"detail":CREDENTIAL})),
    )
        .into_response()
}

struct Fixture {
    _model: Magpie,
    source: Arc<Mutex<Source>>,
    reader_passes: watch::Receiver<u64>,
    store: OwnerStore,
    root: String,
    id: String,
}

fn home() -> std::path::PathBuf {
    let home = std::path::Path::new(env!("CARGO_TARGET_TMPDIR"))
        .join(format!("mail-recovery-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&home).unwrap();
    home
}

async fn launch(
    db: &support::Database,
    home: std::path::PathBuf,
    account: &'static str,
    initialize: bool,
) -> Fixture {
    launch_with_model(db, home, account, initialize, None).await
}

async fn launch_with_model(
    db: &support::Database,
    home: std::path::PathBuf,
    account: &'static str,
    initialize: bool,
    model: Option<Magpie>,
) -> Fixture {
    use lina_core::serve;
    let s = Store::connect(&db.app_dsn(), 8).await.unwrap();
    let owner_store = OwnerStore::connect(db.owner_dsn().parse().unwrap(), 2)
        .await
        .unwrap();
    let c = owner_store.client().await.unwrap();
    if initialize {
        let settings =
            json!({"channels":{"mail":true},"channel_readers":{"mail":{"item":"Mail Reader"}}});
        c.execute("INSERT INTO public.settings (rev,at,by,base,settings) VALUES (1,now(),'{\"kind\":\"cli\"}',0,$1)",&[&settings]).await.unwrap();
        db.lina_core(&["agent", "set", "alpha", "--model", "test-model"]);
        db.lina_core(&["person", "set", "--lina-agent", "alpha"]);
        if model.is_none() {
            db.lina_core(&[
                "keep",
                "channels",
                "failed",
                "mail",
                "other",
                "2026-01-01T00:00:00Z",
                "grant_refused",
            ]);
        }
    }
    let period = account.ends_with("period@example.test");
    let source = Arc::new(Mutex::new(Source {
        routine_now: None,
        list_error: None,
        account,
        readable: period,
        lists: 0,
        profiles: 0,
        partial: None,
        fail_profile_after: None,
        bulk: false,
        range_calls: Vec::new(),
        gate: None,
        gate_query: String::new(),
    }));
    let app = Router::new()
        .fallback(get(
            async |State(source): State<Arc<Mutex<Source>>>, method: Method, uri: Uri, headers:axum::http::HeaderMap| {
                assert_eq!(headers["Authorization"],format!("Bearer {CREDENTIAL}"));
                assert_eq!(method, Method::GET);
                if uri.query().is_some_and(|q|q.contains("after%3A") && q.contains("INBOX")) {
                    let gate={
                        let mut s=source.lock().unwrap();
                        if uri.query().unwrap_or_default().contains(&s.gate_query) {s.gate.take()} else {None}
                    };
                    if let Some(gate)=gate {gate.wait().await;gate.wait().await;}
                }
                let mut state = source.lock().unwrap();
                match uri.path() {
                    "/gmail/v1/users/me/profile" => {
                        state.profiles += 1;
                        if let Some(left) = state.fail_profile_after.take() {
                            if left == 0 {return StatusCode::SERVICE_UNAVAILABLE.into_response();}
                            state.fail_profile_after=Some(left-1);
                        }
                        if state.account.is_empty() {
                            return refused();
                        }
                        axum::Json(json!({"emailAddress":state.account})).into_response()
                    }
                    "/gmail/v1/users/me/messages" => {
                        state.lists += 1;
                        if state.account.ends_with("period@example.test") {
                            if let Some(error)=state.list_error {return error.into_response();}
                            if !state.readable {return refused();}
                            let query=uri.query().unwrap_or_default();
                            if query.contains("after%3A") && query.contains("INBOX") {
                                state.range_calls.push(query.to_owned());
                                if state.bulk {return axum::Json(json!({"messages":(0..47).map(|i|json!({"id":format!("bulk{i}")})).collect::<Vec<_>>()})).into_response();}
                                if let Some(after)=state.partial && query.contains(&format!("after%3A{after}")) {return axum::Json(json!({"nextPageToken":"missing"})).into_response();}
                            }
                            if query.contains("SENT") {return axum::Json(json!({"resultSizeEstimate":0})).into_response();}
                            return axum::Json(json!({"messages":[{"id":"daily"}]})).into_response();
                        }
                        if state.lists > 1 {
                            let mut params = uri.query().unwrap().split('&');
                            assert!(params.any(|param| param == "maxResults=1"));
                        }
                        if state.readable {
                            axum::Json(json!({"messages":[]})).into_response()
                        } else {
                            refused()
                        }
                    }
                    path if path=="/gmail/v1/users/me/messages/daily" || path.starts_with("/gmail/v1/users/me/messages/bulk") => {
                        let id=path.rsplit('/').next().unwrap();
                        let yesterday=DateTime::<chrono::Utc>::from(SystemTime::now()).date_naive().and_hms_opt(0,0,0).unwrap().and_utc()-chrono::Duration::hours(12);
                        axum::Json(json!({"id":id,"threadId":"thread","labelIds":["INBOX"],"internalDate":yesterday.timestamp_millis().to_string(),"payload":{"mimeType":"text/plain","headers":[{"name":"From","value":"Sender <sender@example.test>"},{"name":"Subject","value":"Daily"}],"body":{"data":"SGVsbG8"}}})).into_response()
                    }
                    _ => StatusCode::NOT_FOUND.into_response(),
                }
            },
        ))
        .with_state(source.clone());
    let mock = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let mail = format!("http://{}", mock.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(mock, app).await.unwrap() });
    let args = server::owner_args(&home);
    let model = model
        .unwrap_or_else(|| Magpie::start_with_background(replies(account, period), source_facts));
    let items = StandIn::default();
    items
        .add(
            "Mail Reader",
            vec![Field {
                label: "credential".into(),
                value: Secret::from(CREDENTIAL.to_owned()),
                concealed: true,
            }],
        )
        .await
        .unwrap();
    let vault = Vault::StandIn {
        name: "tests".into(),
        items,
    };
    let core = serve::Core {
        app: None,
        cors: None,
        engine: server::engine(),
        engine_limit: lina_core::serve::DEFAULT_ENGINE_LIMIT,
        forge: None,
        forge_sync: None,
        goal_driver: false,
        hold: Duration::from_secs(1800),
        large_files: lina_core::large_files::LargeFiles::built_in(home.join("large-files")),
        home,
        lease: Duration::from_secs(90),
        model: lina_core::model::Magpie::new(&model.base_url(), server::KEY).unwrap(),
        owner: serve::Owner::new(args[1].clone(), vec![args[3].clone()], args[5].clone())
            .unwrap()
            .with_local_proxy(args[7].parse().unwrap()),
        owner_store: owner_store.clone(),
        secrets: Some(Arc::new(vault)),
        spool: None,
        stall: lina_core::goals::STALL,
        store: s.clone(),
        preview_life: Duration::from_secs(1800),
        public_url: None,
        screen_summaries: None,
        ticket_life: Duration::from_secs(30),
        tool_limit: Duration::from_secs(60),
        token: server::TOKEN.into(),
    };
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let root = format!("http://{}/api/lina/notices", listener.local_addr().unwrap());
    let clock_source = source.clone();
    let (finished, mut reader_passes) = watch::channel(0);
    tokio::spawn(serve::serve_with_routine_clock(
        listener,
        core,
        Endpoints {
            mail,
            ..Default::default()
        },
        move || {
            clock_source
                .lock()
                .unwrap()
                .routine_now
                .unwrap_or_else(SystemTime::now)
        },
        finished,
    ));
    let notice = "SELECT notice_id::text FROM talk.notices
        WHERE kind = 'channel_failing' AND data->>'machine' = 'core'";
    let id = tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            if period
                && c.query_one("SELECT EXISTS(SELECT FROM channels.messages JOIN channels.rooms USING(room_id) JOIN channels.accounts a USING(account_id) WHERE a.channel='mail' AND a.key=$1)", &[&account])
                    .await
                    .unwrap()
                    .get::<_, bool>(0)
            {
                break String::new();
            }
            lina_core::upkeep::channel_notices(&s, DateTime::from(SystemTime::now())).await;
            if let Some(row) = c.query_opt(notice, &[]).await.unwrap() {
                break row.get::<_, String>(0);
            }
            tokio::time::sleep(Duration::from_millis(30)).await;
        }
    })
    .await
    .unwrap();
    // The messages or the notice above can appear while the first pass still runs.
    tokio::time::timeout(PASS_LIMIT, reader_passes.wait_for(|passes| *passes > 0))
        .await
        .unwrap()
        .unwrap();
    Fixture {
        _model: model,
        source,
        reader_passes,
        store: owner_store,
        root,
        id,
    }
}

/// Answers the extract refiner's request for a read source with no facts, so it takes no reply of a turn.
fn source_facts(req: &crate::magpie::Request) -> Option<crate::Reply> {
    let session = req.headers.get("session-id")?;
    session.strip_prefix("source:")?.parse::<i64>().ok()?;
    Some(crate::Reply::Stream(vec![r#"{"facts":[]}"#.into()], None))
}

fn replies(account: &str, period: bool) -> Vec<crate::Reply> {
    if account == "report-period@example.test" {
        let mut replies = Vec::new();
        for n in 1..=9 {
            if n == 6 {
                replies.push(crate::Reply::Stream(
                    vec!["Recovered one mail message".into()],
                    None,
                ));
                continue;
            }
            let args = match n {
                4 => json!({"reason":"grant_refused","source":"mail_count"}),
                5 => json!({"reason":"sign_in_refused"}),
                _ => json!({"reason":"sign_in_refused","source":"mail_count"}),
            };
            replies.push(crate::Reply::Calls(vec![(
                format!("fail-{n}"),
                "routine_report_failure".into(),
                args,
            )]));
            replies.push(crate::Reply::Stream(
                vec!["Mail access refused".into()],
                None,
            ));
        }
        replies.push(crate::Reply::Calls(vec![(
            "quiet".into(),
            "routine_no_update".into(),
            json!({}),
        )]));
        replies.push(crate::Reply::Stream(
            vec!["Quiet draft must stay hidden".into()],
            None,
        ));
        replies.push(crate::Reply::Calls(vec![
            (
                "mail-side".into(),
                "routine_report_failure".into(),
                json!({"source":"mail_count","reason":"sign_in_refused"}),
            ),
            (
                "other-side".into(),
                "routine_report_failure".into(),
                json!({"reason":"Other check failed"}),
            ),
        ]));
        replies.push(crate::Reply::Stream(
            vec!["Mail access refused".into()],
            None,
        ));
        replies.push(crate::Reply::Calls(vec![(
            "other-routine".into(),
            "routine_report_failure".into(),
            json!({"source":"mail_count","reason":"sign_in_refused"}),
        )]));
        replies.push(crate::Reply::Stream(
            vec!["Mail access refused".into()],
            None,
        ));
        replies.push(crate::Reply::Calls(vec![(
            "other-account".into(),
            "routine_report_failure".into(),
            json!({"source":"mail_count","reason":"sign_in_refused"}),
        )]));
        replies.push(crate::Reply::Stream(
            vec!["Mail access refused".into()],
            None,
        ));
        replies
    } else if period {
        (0..8)
            .map(|_| crate::Reply::Stream(vec!["Checked".to_owned()], None))
            .collect()
    } else {
        vec![]
    }
}

#[tokio::test]
async fn only_the_owner_can_retry_the_held_mail_read_once_per_answer() {
    let db = support::database("owner_mail_retry");
    let Fixture {
        _model,
        source,
        store,
        root,
        id,
        ..
    } = launch(&db, home(), "a@example.test", true).await;
    let c = store.client().await.unwrap();
    let other: String = c
        .query_one(
            "SELECT notice_id::text FROM talk.notices WHERE data->>'machine'='other'",
            &[],
        )
        .await
        .unwrap()
        .get(0);
    let http = lina_core::http_client::new();
    let request = |method, id: &str, addr: &str| {
        http.request(method, format!("{root}/{id}/mail-recovery"))
            .header("X-Lina-Token", server::TOKEN)
            .header("X-Forwarded-For", addr)
    };
    let question = async || {
        let r = send(request(reqwest::Method::GET, &id, server::OWNER_ADDRESS)).await;
        assert_eq!(r.status, 200);
        assert_eq!(r.headers["cache-control"], "no-store");
        let body = r.conforms("talk", GET).json();
        assert!(!body.to_string().contains("example.test"));
        assert!(body["question"].is_string());
        json!({"attempt":body["attempt"],"retry":true})
    };
    let answer = async |notice: &str, addr: &str, body: &Value| {
        send(request(reqwest::Method::POST, notice, addr).json(body))
            .await
            .conforms("talk", POST)
            .status
    };
    for (method, op) in [(reqwest::Method::GET, GET), (reqwest::Method::POST, POST)] {
        let refused = send(http.request(method, format!("{root}/{id}/mail-recovery"))).await;
        assert_eq!(refused.conforms("talk", op).status, 401);
    }
    let refused = send(request(reqwest::Method::GET, &id, server::OTHER_ADDRESS)).await;
    assert_eq!(refused.conforms("talk", GET).status, 403);
    let first = question().await;
    assert_eq!(question().await, first);
    assert_eq!(answer(&id, server::OTHER_ADDRESS, &first).await, 403);
    let other_login = "100.64.0.3";
    assert_eq!(answer(&id, other_login, &first).await, 403);
    assert_eq!(answer(&other, server::OWNER_ADDRESS, &first).await, 409);
    let declined = json!({"attempt": first["attempt"], "retry": false});
    assert_eq!(answer(&id, server::OWNER_ADDRESS, &declined).await, 409);
    assert_eq!(source.lock().unwrap().lists, 1);
    assert_eq!(answer(&id, server::OWNER_ADDRESS, &first).await, 409);
    assert_eq!(answer(&id, server::OWNER_ADDRESS, &first).await, 409);
    assert_eq!(source.lock().unwrap().lists, 2);
    let expired = question().await;
    tokio::time::pause();
    tokio::time::advance(Duration::from_secs(301)).await;
    tokio::time::resume();
    assert_eq!(answer(&id, server::OWNER_ADDRESS, &expired).await, 409);
    let next = question().await;
    source.lock().unwrap().account = "b@example.test";
    source.lock().unwrap().readable = true;
    assert_eq!(answer(&id, server::OWNER_ADDRESS, &next).await, 409);
    assert_eq!(source.lock().unwrap().lists, 2);
    source.lock().unwrap().account = "a@example.test";
    let last = question().await;
    assert_eq!(answer(&id, server::OWNER_ADDRESS, &first).await, 409);
    let (a, b) = tokio::join!(
        answer(&id, server::OWNER_ADDRESS, &last),
        answer(&id, server::OWNER_ADDRESS, &last)
    );
    assert!(matches!((a, b), (200, 409) | (409, 200)));
    assert_eq!(source.lock().unwrap().lists, 3);
    let row = c
        .query_one(
            "SELECT node FROM channels.passes WHERE held_at IS NOT NULL",
            &[],
        )
        .await
        .unwrap();
    assert_eq!(row.get::<_, String>(0), "other");
    let held = c.query_one("SELECT held_at IS NULL AND good_at > failed_at FROM channels.passes WHERE channel='mail' AND node='core'", &[]).await.unwrap();
    assert!(held.get::<_, bool>(0));
    assert_eq!(answer(&id, server::OWNER_ADDRESS, &last).await, 409);
    let saved = c
        .query_one(
            "SELECT data::text FROM talk.notices WHERE data->>'machine'='core'",
            &[],
        )
        .await
        .unwrap();
    assert!(!saved.get::<_, String>(0).contains("example.test"));
}

impl Fixture {
    /// Runs the next reader pass to its end, backfills included. The reader must be idle.
    async fn reader_pass(&self) {
        let mut passes = self.reader_passes.clone();
        passes.mark_unchanged();
        tokio::time::pause();
        tokio::time::advance(Duration::from_secs(605)).await;
        tokio::time::resume();
        tokio::time::timeout(PASS_LIMIT, passes.changed())
            .await
            .unwrap()
            .unwrap();
    }

    async fn call(&self, answer: Option<&Value>) -> crate::Answer {
        let url = format!("{}/{}/mail-recovery", self.root, self.id);
        let client = lina_core::http_client::new();
        let request = match answer {
            None => client.get(url),
            Some(body) => client.post(url).json(body),
        };
        let response = send(
            request
                .header("X-Lina-Token", server::TOKEN)
                .header("X-Forwarded-For", server::OWNER_ADDRESS),
        )
        .await;
        response.conforms("talk", if answer.is_some() { POST } else { GET });
        assert_private(&response.body);
        response
    }

    async fn check_hold(&self) {
        let client = self.store.client().await.unwrap();
        let row = client
            .query_one(
                "SELECT held_at IS NOT NULL, good_at IS NULL,
            (SELECT count(*) FROM talk.notices WHERE data->>'machine' = 'core'),
            (SELECT count(*) FROM goals.todos),
            (SELECT count(*) FROM public.outgoing WHERE kind = 'question')
            FROM channels.passes WHERE channel = 'mail' AND node = 'core'",
                &[],
            )
            .await
            .unwrap();
        assert!(row.get::<_, bool>(0) && row.get::<_, bool>(1));
        assert_eq!(row.get::<_, i64>(2), 1);
        assert_eq!(row.get::<_, i64>(3), 0);
        assert_eq!(row.get::<_, i64>(4), 0);
        for table in [
            "talk.notices",
            "talk.messages",
            "public.outgoing",
            "public.events",
            "channels.passes",
            "public.intake_decisions",
        ] {
            for row in client
                .query(&format!("SELECT to_jsonb(r)::text FROM {table} r"), &[])
                .await
                .unwrap()
            {
                assert_private(row.get(0));
            }
        }
    }
}

fn assert_private(text: &str) {
    for marker in [CREDENTIAL, SIGN_IN, CODE, "unlisted@example.test"] {
        assert!(!text.contains(marker), "mail recovery exposed private data");
    }
}

#[test]
fn unverified_reconfigured_and_restarted_mail_stays_held() {
    let run = || {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
    };
    let db = support::database("mail_restart");
    let folder = home();
    let (id, answer) = run().block_on(async {
        let f = launch(&db, folder.clone(), "unlisted@example.test", true).await;
        let initial = f.call(None).await;
        let retry = json!({"retry":true,"attempt":initial.json()["attempt"]});
        assert_eq!(f.call(Some(&retry)).await.status, 409);
        assert_eq!(f.source.lock().unwrap().lists, 2);
        let question = f.call(None).await;
        assert_eq!(question.status, 200);
        let answer = json!({"retry":true,"attempt":question.json()["attempt"]});
        f.check_hold().await;
        (f.id, answer)
    });
    run().block_on(async {
        let f = launch(&db, folder.clone(), "unlisted@example.test", false).await;
        assert_eq!(f.id, id);
        assert_eq!(f.call(Some(&answer)).await.status, 409);
        assert_eq!(f.call(None).await.status, 409);
        assert_eq!(f.source.lock().unwrap().lists, 0);
        f.check_hold().await;
        if let Ok(state) = std::fs::read_to_string(folder.join("channel-readers-state.json")) {
            assert_private(&state);
        }
    });
    run().block_on(async {
        let db = support::database("mail_unverified");
        let f = launch(&db, home(), "", true).await;
        assert_eq!(f.call(None).await.status, 409);
        assert_eq!(f.source.lock().unwrap().lists, 0);
        f.check_hold().await;
    });
    run().block_on(async {
        let db=support::database("mail_reconfigured");
        let f=launch(&db,home(),"unlisted@example.test",true).await;
        let question=f.call(None).await;
        assert_eq!(question.status,200);
        let answer=json!({"retry":true,"attempt":question.json()["attempt"]});
        let c=f.store.client().await.unwrap();
        c.execute("INSERT INTO public.settings (rev,at,by,base,settings)
             SELECT rev+1,clock_timestamp(),by,rev,jsonb_set(settings,'{channel_readers,mail,item}',to_jsonb('Replacement'::text))
             FROM public.settings ORDER BY rev DESC LIMIT 1", &[]).await.unwrap();
        assert_eq!(f.call(Some(&answer)).await.status,409);
        assert_eq!(f.call(None).await.status,409);
        assert_eq!(f.source.lock().unwrap().lists,1);
        f.check_hold().await;
    });
}

pub(super) const COUNT_OPERATIONS: [&str; 2] = [
    "PUT /agents/{agent}/automations/{id}/mail-count",
    "DELETE /agents/{agent}/automations/{id}/mail-count",
];

impl Fixture {
    async fn revision(&self, id: uuid::Uuid) -> i64 {
        let url = format!(
            "{}/agents/alpha/automations",
            self.root.strip_suffix("/notices").unwrap()
        );
        let response = send(
            lina_core::http_client::new()
                .get(url)
                .header("x-lina-token", server::TOKEN),
        )
        .await;
        response.conforms("platform", "GET /agents/{agent}/automations");
        assert!(!response.body.contains("@example.test"));
        response.json()["automations"]
            .as_array()
            .unwrap()
            .iter()
            .find(|a| a["id"] == id.to_string())
            .unwrap()["revision"]
            .as_i64()
            .unwrap()
    }
    async fn declaration(
        &self,
        agent: &str,
        id: uuid::Uuid,
        owner: bool,
        method: Method,
        body: Value,
    ) -> u16 {
        let op = COUNT_OPERATIONS[usize::from(method == Method::DELETE)];
        let url = format!(
            "{}/agents/{agent}/automations/{id}/mail-count",
            self.root.strip_suffix("/notices").unwrap()
        );
        let req = lina_core::http_client::new()
            .request(method, url)
            .header("x-lina-token", server::TOKEN)
            .json(&body);
        let response = send(if owner {
            req.header("x-forwarded-for", server::OWNER_ADDRESS)
        } else {
            req
        })
        .await;
        response.conforms("platform", op);
        assert!(!response.body.contains("@example.test"));
        response.status
    }
}

#[path = "mail_check.rs"]
mod mail_check;
#[path = "owner_report.rs"]
mod owner_report;
#[path = "period_restart.rs"]
mod period_restart;
#[path = "scheduled_report.rs"]
mod scheduled_report;

#[tokio::test]
async fn scheduled_mail_output_requires_live_account_and_turn() {
    use lina_core::{
        scheduler::{RoutineChange, cron},
        store::AgentId,
    };
    let db = support::database("scheduled_mail_output");
    let mut f = launch(&db, home(), "period@example.test", true).await;
    let store = Store::connect(&db.app_dsn(), 4).await.unwrap();
    let client = f.store.client().await.unwrap();
    let start = DateTime::<chrono::Utc>::from(SystemTime::now()) - chrono::Duration::days(3);
    let set = async |name: &str| {
        cron::set(
            &store,
            &AgentId::new("alpha"),
            name,
            RoutineChange {
                cron: Some("0 0 * * *"),
                zone: Some("UTC"),
                prompt: Some("Read the daily count."),
                ..Default::default()
            },
            start,
        )
        .await
        .unwrap()
        .unwrap()
        .0
    };
    let bind = async |f: &Fixture, agent: &str, id: uuid::Uuid, owner: bool| {
        let status = f
            .declaration(
                agent,
                id,
                owner,
                Method::PUT,
                json!({"revision":f.revision(id).await,"account":"period@example.test"}),
            )
            .await;
        if !owner {
            assert_eq!(status, 403);
        }
        status == 204
    };
    let wait = async |id: uuid::Uuid| {
        tokio::time::timeout(TURN_LIMIT,async{
        loop {
            if let Some(row)=client.query_opt("SELECT t.state FROM talk.turns t JOIN public.fires f USING(turn_id) WHERE f.routine_id=$1 AND f.dispatch='ended'",&[&id]).await.unwrap(){assert_eq!(row.get::<_,String>(0),"complete"); break;}
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }).await.unwrap()
    };
    let id = set("daily").await;
    assert!(!bind(&f, "alpha", id, false).await);
    assert!(!bind(&f, "beta", id, true).await);
    assert!(bind(&f, "alpha", id, true).await);
    wait(id).await;
    let inspect = "SELECT count(*),count(o.id),count(*) FILTER(WHERE p.gap='missing_value'),count(*) FILTER (WHERE o.value=1 AND o.turn_id=t.turn_id AND o.source_id=s.source_id AND memory.source_is_live(s.source_id) AND s.body='1' AND f.routine_revision=b.revision AND f.slot=p.ends_at AND m.turn_id=t.turn_id AND m.agent_id=t.agent_id) FROM memory.routine_bindings b JOIN memory.routine_periods p ON p.binding_id=b.id LEFT JOIN memory.routine_records o ON o.period_id=p.id LEFT JOIN memory.sources s ON s.source_id=o.source_id LEFT JOIN talk.messages m ON m.message_id=s.message_id LEFT JOIN talk.turns t ON t.turn_id=s.turn_id LEFT JOIN public.fires f ON f.turn_id=t.turn_id WHERE b.routine_id=$1";
    let summary = async |id: uuid::Uuid| {
        let row = client.query_one(inspect, &[&id]).await.unwrap();
        [0, 1, 2, 3].map(|i| row.get::<_, i64>(i))
    };
    let counts = summary(id).await;
    println!("PERIOD scheduled {counts:?}");
    assert_eq!(counts, [3, 1, 2, 1]);
    let replay = async || {
        let row=client.query_one("SELECT count(*),count(*) FILTER (WHERE o.backfilled AND o.value=0 AND s.body='0' AND memory.source_is_live(o.source_id) AND t.state='complete' AND m.native->>'mail_period'=p.id::text),count(DISTINCT o.turn_id) FROM memory.routine_records o JOIN memory.routine_periods p ON p.id=o.period_id JOIN memory.routine_bindings b ON b.id=p.binding_id JOIN memory.sources s ON s.source_id=o.source_id JOIN talk.messages m ON m.message_id=s.message_id JOIN talk.turns t ON t.turn_id=o.turn_id WHERE b.routine_id=$1",&[&id]).await.unwrap();
        [0, 1, 2].map(|n| row.get::<_, i64>(n))
    };
    f.source.lock().unwrap().readable = false;
    f.reader_pass().await;
    f.id=tokio::time::timeout(Duration::from_secs(8),async {
        loop {
            lina_core::upkeep::channel_notices(&store,DateTime::from(SystemTime::now())).await;
            if let Some(r)=client.query_opt("SELECT notice_id::text FROM talk.notices WHERE kind='channel_failing' AND data->>'machine'='core'",&[]).await.unwrap(){break r.get(0);}
            tokio::time::sleep(Duration::from_millis(80)).await;
        }
    }).await.unwrap();
    let answer = f.call(None).await.json();
    let retry = json!({"attempt":answer["attempt"],"retry":true});
    assert_eq!(replay().await, [1, 0, 1]);
    f.source.lock().unwrap().readable = true;
    let (one, two) = tokio::join!(f.call(Some(&retry)), f.call(Some(&retry)));
    assert!(matches!((one.status, two.status), (200, 409) | (409, 200)));
    assert_eq!(replay().await, [1, 0, 1]);
    println!("PERIOD provider refused, concurrent owner retry 200/409, immediate +0");
    f.reader_pass().await;
    let filled = replay().await;
    println!("PERIOD backfilled {filled:?}");
    assert_eq!(filled, [3, 2, 3]);
    let before = f.source.lock().unwrap().lists;
    f.reader_pass().await;
    assert_eq!(f.source.lock().unwrap().lists, before + 2);
    assert_eq!(replay().await, filled);
    println!("PERIOD second pass +0 records, +0 range calls");
    let changed = set("switch").await;
    assert!(bind(&f, "alpha", changed, true).await);
    f.source.lock().unwrap().account = "different-period@example.test";
    wait(changed).await;
    let counts = summary(changed).await;
    println!("PERIOD wrong account {counts:?}");
    assert_eq!(counts, [0; 4]);
}
