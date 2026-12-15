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
    memory::readers::Endpoints,
    permissions::secrets::{Field, Secret, Secrets as _, StandIn, Vault},
    store::{OwnerStore, Store},
};
use serde_json::{Value, json};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};
use tokio::net::TcpListener;

const GET: &str = "GET /notices/{id}/mail-recovery";
const POST: &str = "POST /notices/{id}/mail-recovery";

pub(super) const OPERATIONS: [(&str, &str); 2] = [("talk", GET), ("talk", POST)];

struct Source {
    account: &'static str,
    readable: bool,
    lists: usize,
}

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
    let source = Arc::new(Mutex::new(Source {
        account,
        readable: false,
        lists: 0,
    }));
    let app = Router::new()
        .fallback(get(
            async |State(source): State<Arc<Mutex<Source>>>, method: Method, uri: Uri| {
                assert_eq!(method, Method::GET);
                let mut state = source.lock().unwrap();
                match uri.path() {
                    "/gmail/v1/users/me/profile" => {
                        if state.account.is_empty() {
                            return refused();
                        }
                        axum::Json(json!({"emailAddress":state.account})).into_response()
                    }
                    "/gmail/v1/users/me/messages" => {
                        state.lists += 1;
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
                    _ => StatusCode::NOT_FOUND.into_response(),
                }
            },
        ))
        .with_state(source.clone());
    let mock = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let mail = format!("http://{}", mock.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(mock, app).await.unwrap() });
    let args = server::owner_args(&home);
    let model = Magpie::start(vec![]);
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
        owner: serve::Owner::new(args[1].clone(), vec![args[3].clone()], args[5].clone()).unwrap(),
        owner_store: owner_store.clone(),
        secrets: Some(Arc::new(vault)),
        spool: None,
        stall: lina_core::goals::STALL,
        store: s.clone(),
        preview_life: Duration::from_secs(1800),
        ticket_life: Duration::from_secs(30),
        tool_limit: Duration::from_secs(60),
        token: server::TOKEN.into(),
    };
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let root = format!("http://{}/api/lina/notices", listener.local_addr().unwrap());
    tokio::spawn(serve::serve_with_readers(
        listener,
        core,
        Endpoints {
            mail,
            ..Default::default()
        },
    ));
    let notice = "SELECT notice_id::text FROM talk.notices
        WHERE kind = 'channel_failing' AND data->>'machine' = 'core'";
    let id = tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            lina_core::memory::channel_notices(&s, DateTime::from(SystemTime::now())).await;
            if let Some(row) = c.query_opt(notice, &[]).await.unwrap() {
                break row.get::<_, String>(0);
            }
            tokio::time::sleep(Duration::from_millis(30)).await;
        }
    })
    .await
    .unwrap();
    Fixture {
        _model: model,
        source,
        store: owner_store,
        root,
        id,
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
    let http = reqwest::Client::new();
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
            "SELECT node FROM memory.channel_passes WHERE held_at IS NOT NULL",
            &[],
        )
        .await
        .unwrap();
    assert_eq!(row.get::<_, String>(0), "other");
    let held = c.query_one("SELECT held_at IS NULL AND good_at > failed_at FROM memory.channel_passes WHERE channel='mail' AND node='core'", &[]).await.unwrap();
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
    async fn call(&self, answer: Option<&Value>) -> crate::Answer {
        let url = format!("{}/{}/mail-recovery", self.root, self.id);
        let client = reqwest::Client::new();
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
            FROM memory.channel_passes WHERE channel = 'mail' AND node = 'core'",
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
            "memory.channel_passes",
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
