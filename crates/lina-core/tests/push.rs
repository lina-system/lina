//! Push to the owner's devices (lina#1107): the real `lina-core serve` with a VAPID key against a test store, and a
//! mock push service on loopback that records each message it takes. The test makes each device's keys, so it reads
//! every message as the device's browser would (RFC 8291) and checks it against `PushMessage` of
//! docs/api/push-client.yaml.

use lina_mock_magpie as magpie;
#[expect(dead_code, reason = "every core here starts with the push key")]
mod server;
mod support;

use std::collections::BTreeSet;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use aes_gcm::aead::{Aead as _, Nonce};
use aes_gcm::{Aes128Gcm, Key, KeyInit as _};
use axum::Router;
use axum::body::Bytes;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode};
use axum::routing::post;
use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use hkdf::Hkdf;
use lina_core::store::{AgentId, Store};
use lina_core::work::{self, EndedBy, NewTodo, OpenedBy, Revision, TodoId};
use magpie::Magpie;
use p256::ecdsa::signature::Verifier as _;
use p256::ecdsa::{Signature, VerifyingKey};
use p256::elliptic_curve::Generate as _;
use p256::elliptic_curve::sec1::ToSec1Point as _;
use p256::{PublicKey, SecretKey};
use serde_json::{Value, json};
use server::{Core, TOKEN};
use sha2_0_11::Sha256;
use support::Database;
use tokio::net::TcpListener;

/// Long enough for the sender, which reads the record every 3 s, so a broken build fails instead of hanging.
const WAIT: Duration = Duration::from_secs(20);
/// One idle read of the sender and a margin: a message it still owed would have gone out by then.
const IDLE: Duration = Duration::from_millis(3500);

/// One message the mock push service took.
#[derive(Clone)]
struct Pushed {
    device: String,
    headers: HeaderMap,
    body: Bytes,
}

type Taken = Arc<Mutex<Vec<Pushed>>>;

/// A push service on loopback. A device named `gone` is answered 410, one named `missing` 404, any other 201.
struct PushService {
    origin: String,
    taken: Taken,
}

async fn take(
    State(taken): State<Taken>,
    Path(device): Path<String>,
    headers: HeaderMap,
    body: Bytes,
) -> StatusCode {
    let status = match device.as_str() {
        "gone" => StatusCode::GONE,
        "missing" => StatusCode::NOT_FOUND,
        _ => StatusCode::CREATED,
    };
    taken.lock().unwrap().push(Pushed {
        device,
        headers,
        body,
    });
    status
}

impl PushService {
    async fn start() -> Self {
        let taken = Taken::default();
        let router = Router::new()
            .route("/{device}", post(take))
            .with_state(Arc::clone(&taken));
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let origin = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        Self { origin, taken }
    }

    fn taken(&self) -> Vec<Pushed> {
        self.taken.lock().unwrap().clone()
    }

    /// What it took once it took `count`; more than `count` fails.
    async fn after(&self, count: usize) -> Vec<Pushed> {
        until(&format!("the push service took {count}"), async || {
            self.taken().len() >= count
        })
        .await;
        let taken = self.taken();
        assert_eq!(taken.len(), count, "a push was sent twice");
        taken
    }
}

/// Polls `check` until it holds, for at most [`WAIT`].
async fn until(what: &str, mut check: impl AsyncFnMut() -> bool) {
    let deadline = Instant::now() + WAIT;
    while !check().await {
        assert!(Instant::now() < deadline, "not in time: {what}");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

fn validator() -> &'static jsonschema::Validator {
    static VALIDATOR: OnceLock<jsonschema::Validator> = OnceLock::new();
    VALIDATOR.get_or_init(|| {
        let contract: Value =
            serde_norway::from_str(include_str!("../../../docs/api/push-client.yaml")).unwrap();
        let schema = json!({
            "$ref": "#/components/schemas/PushMessage",
            "components": contract["components"],
        });
        jsonschema::draft7::new(&schema).unwrap()
    })
}

/// A browser's subscription: its key pair and auth secret.
struct Device {
    name: &'static str,
    key: SecretKey,
    auth: [u8; 16],
}

impl Device {
    fn new(name: &'static str) -> Self {
        let mut auth = [0u8; 16];
        getrandom::fill(&mut auth).unwrap();
        Self {
            name,
            key: SecretKey::generate(),
            auth,
        }
    }

    /// Subscribes at the service, as `POST /push/subscriptions` does after its checks.
    async fn subscribe(&self, store: &Store, service: &PushService) {
        let endpoint = format!("{}/{}", service.origin, self.name);
        let public = self.key.public_key().to_sec1_point(false);
        store
            .shared(async |transaction| {
                work::push_subscribe(transaction, &endpoint, public.as_bytes(), &self.auth, None)
                    .await
            })
            .await
            .unwrap();
    }

    /// The message of `pushed` as the device reads it: decrypted (RFC 8291 receiver side) and valid against
    /// `PushMessage`.
    fn read(&self, pushed: &Pushed) -> Value {
        assert_eq!(pushed.device, self.name);
        let (salt, rest) = pushed.body.split_at(16);
        let (record_size, rest) = rest.split_at(4);
        assert_eq!(record_size, 4096u32.to_be_bytes());
        let (length, rest) = rest.split_first().unwrap();
        let (sender, sealed) = rest.split_at(usize::from(*length));
        let device = self.key.public_key().to_sec1_point(false);
        let info = [b"WebPush: info\0".as_slice(), device.as_bytes(), sender].concat();
        let mut ikm = [0u8; 32];
        self.key
            .diffie_hellman(&PublicKey::from_sec1_bytes(sender).unwrap())
            .extract::<Sha256>(Some(&self.auth))
            .expand(&info, &mut ikm)
            .unwrap();
        let keys = Hkdf::<Sha256>::new(Some(salt), &ikm);
        let mut cek = Key::<Aes128Gcm>::default();
        let mut nonce = Nonce::<Aes128Gcm>::default();
        keys.expand(b"Content-Encoding: aes128gcm\0", &mut cek)
            .unwrap();
        keys.expand(b"Content-Encoding: nonce\0", &mut nonce)
            .unwrap();
        let record = Aes128Gcm::new(&cek).decrypt(&nonce, sealed).unwrap();
        let (delimiter, text) = record.split_last().unwrap();
        assert_eq!(*delimiter, 2, "one record, the last");
        let message: Value = serde_json::from_slice(text).unwrap();
        if let Err(error) = validator().validate(&message) {
            panic!("{message} is not a PushMessage: {error}");
        }
        message
    }
}

/// The core's public key, from `GET /push/key`.
async fn push_key(core: &Core) -> String {
    let base = core.agents.strip_suffix("/agents").unwrap();
    let view: Value = reqwest::Client::builder()
        .no_proxy()
        .build()
        .unwrap()
        .get(format!("{base}/push/key"))
        .header("x-hermes-session-token", TOKEN)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    view["publicKey"].as_str().unwrap().to_owned()
}

/// The headers of a pushed message, and its VAPID JWT verified against the core's public key.
fn assert_signed(pushed: &Pushed, public: &str, service: &PushService) {
    assert_eq!(pushed.headers["content-encoding"], "aes128gcm");
    assert!(pushed.headers.contains_key("topic"));
    let authorization = pushed.headers["authorization"].to_str().unwrap();
    let (token, key) = authorization
        .strip_prefix("vapid t=")
        .and_then(|vapid| vapid.split_once(", k="))
        .unwrap();
    assert_eq!(key, public);
    let (signed, signature) = token.rsplit_once('.').unwrap();
    let signature = Signature::from_slice(&URL_SAFE_NO_PAD.decode(signature).unwrap()).unwrap();
    VerifyingKey::from_sec1_bytes(&URL_SAFE_NO_PAD.decode(public).unwrap())
        .unwrap()
        .verify(signed.as_bytes(), &signature)
        .unwrap();
    let claims = URL_SAFE_NO_PAD
        .decode(signed.split_once('.').unwrap().1)
        .unwrap();
    let claims: Value = serde_json::from_slice(&claims).unwrap();
    assert_eq!(claims["aud"], service.origin);
}

/// A store with the agent alpha, a core started on it with a new VAPID key, and the key to start it again with.
struct Setup {
    database: Database,
    magpie: Magpie,
    store: Store,
    key: String,
}

impl Setup {
    async fn new(name: &str) -> Self {
        let database = support::database(name);
        database.lina_core(&[
            "agent",
            "set",
            "alpha",
            "--model",
            "test-model",
            "--display-name",
            "Alpha",
        ]);
        let store = Store::connect(&database.app_dsn(), 1).await.unwrap();
        Self {
            database,
            magpie: Magpie::start(Vec::new()),
            store,
            key: URL_SAFE_NO_PAD.encode(SecretKey::generate().to_bytes()),
        }
    }

    fn core(&self) -> Core {
        let vars = [("LINA_PUSH_VAPID_PRIVATE_KEY", self.key.as_str())];
        Core::start_with(&self.database, &self.magpie, &vars)
    }

    /// An open to-do on the person, kept by alpha.
    async fn open(&self, what: &str) -> TodoId {
        let new = NewTodo {
            goal: None,
            task: None,
            what,
            why: "",
            recommend: "",
            material: "",
            once_key: None,
            options: &[],
            due: None,
            judgement: false,
            held: false,
            opened_by: OpenedBy::Person,
        };
        self.store
            .shared(async |transaction| {
                work::todo_open(transaction, &AgentId::new("alpha"), new).await
            })
            .await
            .unwrap()
            .unwrap()
    }

    async fn answer(&self, todo: TodoId) {
        let closed = self
            .store
            .shared(async |transaction| {
                work::todo_close(transaction, todo, Some("yes"), EndedBy::Person, None).await
            })
            .await
            .unwrap();
        assert!(closed);
    }
}

/// `message` without its `at`, which is the to-do's time.
fn shown(mut message: Value) -> Value {
    assert!(message["at"].is_i64(), "{message}");
    message.as_object_mut().unwrap().remove("at");
    message
}

fn show(todo: TodoId, title: &str) -> Value {
    json!({
        "v": 1, "type": "show", "tag": format!("todo:{}", todo.0), "kind": "ask",
        "target": todo.0.to_string(), "title": title, "body": "Alpha",
    })
}

fn close(todo: TodoId) -> Value {
    json!({"v": 1, "type": "close", "tag": format!("todo:{}", todo.0)})
}

#[tokio::test(flavor = "multi_thread")]
async fn a_question_is_shown_once_shown_again_when_it_changes_and_closed_when_answered() {
    let setup = Setup::new("push_one_wait").await;
    let service = PushService::start().await;
    let phone = Device::new("phone");
    phone.subscribe(&setup.store, &service).await;
    let core = setup.core();
    let public = push_key(&core).await;

    let todo = setup.open("Pick the venue").await;
    let opened = service.after(1).await;
    assert_eq!(shown(phone.read(&opened[0])), show(todo, "Pick the venue"));

    let revision = Revision {
        what: "Pick the venue by Friday",
        why: "",
        recommend: "",
        material: "",
        options: &[],
    };
    let revised = setup
        .store
        .shared(async |transaction| work::todo_revise(transaction, todo, revision).await)
        .await
        .unwrap();
    assert!(revised);
    let changed = service.after(2).await;
    assert_eq!(
        shown(phone.read(&changed[1])),
        show(todo, "Pick the venue by Friday")
    );

    setup.answer(todo).await;
    let answered = service.after(3).await;
    assert_eq!(phone.read(&answered[2]), close(todo));

    tokio::time::sleep(IDLE).await;
    assert_eq!(service.taken().len(), 3, "a push was sent twice");
    for pushed in &answered {
        assert_signed(pushed, &public, &service);
    }
    drop(core);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_device_whose_service_answers_404_or_410_is_removed_and_the_other_still_gets_its_push() {
    let setup = Setup::new("push_gone").await;
    let service = PushService::start().await;
    let devices = [
        Device::new("gone"),
        Device::new("missing"),
        Device::new("phone"),
    ];
    for device in &devices {
        device.subscribe(&setup.store, &service).await;
    }
    let _core = setup.core();

    let todo = setup.open("Pick the venue").await;
    let taken = service.after(3).await;
    let names: BTreeSet<&str> = taken.iter().map(|pushed| pushed.device.as_str()).collect();
    assert_eq!(names, BTreeSet::from(["gone", "missing", "phone"]));
    let to_phone = taken
        .iter()
        .find(|pushed| pushed.device == "phone")
        .unwrap();
    assert_eq!(
        shown(devices[2].read(to_phone)),
        show(todo, "Pick the venue")
    );

    let endpoints = async || -> Vec<String> {
        setup
            .store
            .shared(async |transaction| {
                let rows = transaction
                    .query("SELECT endpoint FROM work.push_subscriptions", &[])
                    .await?;
                Ok(rows.iter().map(|row| row.get(0)).collect())
            })
            .await
            .unwrap()
    };
    let phone_endpoint = format!("{}/phone", service.origin);
    until("the gone devices are removed", async || {
        endpoints().await == [phone_endpoint.clone()]
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn after_a_restart_a_device_gets_what_changed_while_the_core_was_down_and_nothing_twice() {
    let setup = Setup::new("push_restart").await;
    let service = PushService::start().await;
    let phone = Device::new("phone");
    phone.subscribe(&setup.store, &service).await;
    let core = setup.core();
    let first = setup.open("Pick the venue").await;
    let before = service.after(1).await;
    assert_eq!(shown(phone.read(&before[0])), show(first, "Pick the venue"));
    // The sender records a push only once its service has answered. A core killed before that has no record of the
    // `show`, so after the restart it owes the device no `close` for it.
    until("the core recorded the first push", async || {
        setup
            .store
            .shared(async |transaction| {
                let row = transaction
                    .query_one("SELECT count(*) FROM work.pushes", &[])
                    .await?;
                Ok(row.get::<_, i64>(0))
            })
            .await
            .unwrap()
            == 1
    })
    .await;
    drop(core);

    let second = setup.open("Book the band").await;
    setup.answer(first).await;
    let _core = setup.core();

    let after = service.after(3).await;
    tokio::time::sleep(IDLE).await;
    assert_eq!(service.taken().len(), 3, "a push was sent twice");
    let got: Vec<Value> = after[1..]
        .iter()
        .map(|pushed| {
            let message = phone.read(pushed);
            if message["type"] == "show" {
                shown(message)
            } else {
                message
            }
        })
        .collect();
    // A sweep sends each device its messages in tag order.
    let mut want = vec![close(first), show(second, "Book the band")];
    want.sort_by_key(|message| message["tag"].as_str().unwrap().to_owned());
    assert_eq!(got, want);
}
