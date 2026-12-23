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
use lina_core::goals::{self, EndedBy, NewTodo, Revision, TodoId};
use lina_core::outgoing::{self, Attention, DndState, Kind, NewOutgoing, NewRisk, Purpose};
use lina_core::push;
use lina_core::store::{AgentId, Store};
use p256::ecdsa::signature::Verifier as _;
use p256::ecdsa::{Signature, VerifyingKey};
use p256::elliptic_curve::Generate as _;
use p256::elliptic_curve::sec1::ToSec1Point as _;
use p256::{PublicKey, SecretKey};
use serde_json::{Value, json};
use sha2::Sha256;
use tokio::net::TcpListener;

use crate::magpie::Magpie;
use crate::server::Core;
use crate::support::{self, Database};
use crate::{api_get, close_todo, new_todo, open_todo, store};

const WAIT: Duration = Duration::from_secs(20);
const IDLE: Duration = Duration::from_millis(3500);

#[derive(Clone)]
struct Pushed {
    device: String,
    headers: HeaderMap,
    body: Bytes,
}
type Taken = Arc<Mutex<Vec<Pushed>>>;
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
    let st = match device.as_str() {
        "gone" => StatusCode::GONE,
        "missing" => StatusCode::NOT_FOUND,
        "broken" => StatusCode::INTERNAL_SERVER_ERROR,
        _ => StatusCode::CREATED,
    };
    taken.lock().unwrap().push(Pushed {
        device,
        headers,
        body,
    });
    st
}

impl PushService {
    async fn start() -> Self {
        let taken = Taken::default();
        let app = Router::new()
            .route("/{device}", post(take))
            .with_state(Arc::clone(&taken));
        let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let origin = format!("http://{}", l.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(l, app).await.unwrap() });
        Self { origin, taken }
    }
    fn taken(&self) -> Vec<Pushed> {
        self.taken.lock().unwrap().clone()
    }
    async fn after(&self, n: usize) -> Vec<Pushed> {
        until(&format!("the push service took {n}"), async || {
            self.taken().len() >= n
        })
        .await;
        let t = self.taken();
        eq! { t.len(), n, "a push was sent twice" };
        t
    }
}

async fn until(what: &str, mut check: impl AsyncFnMut() -> bool) {
    let deadline = Instant::now() + WAIT;
    while !check().await {
        ok! { Instant::now() < deadline, "not in time: {what}" };
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

fn conforms(schema: &str, msg: &Value) {
    static CONTRACT: OnceLock<Value> = OnceLock::new();
    let c = CONTRACT.get_or_init(|| {
        serde_norway::from_str(include_str!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../contracts/openapi/platform.yaml"
        )))
        .unwrap()
    });
    let schema =
        json!({"$ref": format!("#/components/schemas/{schema}"), "components": c["components"]});
    if let Err(err) = jsonschema::draft7::new(&schema).unwrap().validate(msg) {
        panic!("{msg} does not conform: {err}");
    }
}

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
    async fn sub(&self, s: &Store, svc: &PushService) {
        let (ep, pk) = (
            format!("{}/{}", svc.origin, self.name),
            self.key.public_key().to_sec1_point(false),
        );
        sh! { s, |tx| push::push_subscribe(tx, &ep, pk.as_bytes(), &self.auth, None, None).await };
    }
    fn read(&self, pushed: &Pushed) -> Value {
        eq! { pushed.device, self.name };
        let (salt, rest) = pushed.body.split_at(16);
        let (rsz, rest) = rest.split_at(4);
        eq! { rsz, 4096u32.to_be_bytes() };
        let (len, rest) = rest.split_first().unwrap();
        let (sender, sealed) = rest.split_at(usize::from(*len));
        let dev = self.key.public_key().to_sec1_point(false);
        let info = [b"WebPush: info\0".as_slice(), dev.as_bytes(), sender].concat();
        let mut ikm = [0u8; 32];
        self.key
            .diffie_hellman(&PublicKey::from_sec1_bytes(sender).unwrap())
            .extract::<Sha256>(Some(&self.auth))
            .expand(&info, &mut ikm)
            .unwrap();
        let keys = Hkdf::<Sha256>::new(Some(salt), &ikm);
        let (mut cek, mut nonce) = (Key::<Aes128Gcm>::default(), Nonce::<Aes128Gcm>::default());
        keys.expand(b"Content-Encoding: aes128gcm\0", &mut cek)
            .unwrap();
        keys.expand(b"Content-Encoding: nonce\0", &mut nonce)
            .unwrap();
        let rec = Aes128Gcm::new(&cek).decrypt(&nonce, sealed).unwrap();
        let (delim, text) = rec.split_last().unwrap();
        eq! { *delim, 2, "one record, the last" };
        let msg: Value = serde_json::from_slice(text).unwrap();
        conforms("PushMessage", &msg);
        msg
    }
    /// What the device shows: it reads the wake-up's message from the core.
    async fn read_shown(&self, core: &Core, p: &Pushed) -> Value {
        shown(content(core, &self.read(p)).await)
    }
}

async fn content(core: &Core, wake: &Value) -> Value {
    eq! { wake["type"], "show", "{wake}" };
    let path = format!("/push/messages/{}", wake["tag"].as_str().unwrap());
    let res = api_get(core, &path).await;
    eq! { res.status().as_u16(), 200, "{wake}" };
    eq! { res.headers()["cache-control"], "no-store" };
    let msg: Value = res.json().await.unwrap();
    conforms("ShowMessage", &msg);
    msg
}

fn assert_signed(pushed: &Pushed, public: &str, svc: &PushService) {
    eq! { pushed.headers["content-encoding"], "aes128gcm" };
    ok! { pushed.headers.contains_key("topic") };
    let (tok, key) = pushed.headers["authorization"]
        .to_str()
        .unwrap()
        .strip_prefix("vapid t=")
        .and_then(|v| v.split_once(", k="))
        .unwrap();
    eq! { key, public };
    let (signed, sig) = tok.rsplit_once('.').unwrap();
    let sig = Signature::from_slice(&URL_SAFE_NO_PAD.decode(sig).unwrap()).unwrap();
    VerifyingKey::from_sec1_bytes(&URL_SAFE_NO_PAD.decode(public).unwrap())
        .unwrap()
        .verify(signed.as_bytes(), &sig)
        .unwrap();
    let claims: Value = serde_json::from_slice(
        &URL_SAFE_NO_PAD
            .decode(signed.split_once('.').unwrap().1)
            .unwrap(),
    )
    .unwrap();
    eq! { claims["aud"], svc.origin };
}

struct Setup {
    db: Database,
    magpie: Magpie,
    s: Store,
    key: String,
    svc: PushService,
}
impl Setup {
    async fn start(name: &str, devs: &[&'static str]) -> (Self, Vec<Device>, Core) {
        let db = support::database(name);
        db.lina_core(&[
            "agent",
            "set",
            "alpha",
            "--model",
            "test-model",
            "--display-name",
            "Alpha",
        ]);
        let st = Self {
            s: store(&db, 1).await,
            db,
            magpie: Magpie::start(Vec::new()),
            key: URL_SAFE_NO_PAD.encode(SecretKey::generate().to_bytes()),
            svc: PushService::start().await,
        };
        let ds: Vec<_> = devs.iter().map(|n| Device::new(n)).collect();
        for d in &ds {
            d.sub(&st.s, &st.svc).await;
        }
        let core = st.core();
        (st, ds, core)
    }
    fn core(&self) -> Core {
        Core::start_with(
            &self.db,
            &self.magpie,
            &[("LINA_PUSH_VAPID_PRIVATE_KEY", self.key.as_str())],
        )
    }
    async fn open(&self, w: &str) -> TodoId {
        open_todo(&self.s, "alpha", new_todo(None, None, w))
            .await
            .unwrap()
    }
    async fn answer(&self, todo: TodoId) {
        ok! { close_todo(&self.s, todo, Some("yes"), EndedBy::Person).await };
    }
}

fn shown(mut msg: Value) -> Value {
    ok! { msg["at"].is_i64(), "{msg}" };
    msg.as_object_mut().unwrap().remove("at");
    msg
}
/// Each push names the card in its agent's chat, the address the app opens it at (lina#33).
fn show(todo: TodoId, title: &str) -> Value {
    json!({"v": 1, "type": "show", "tag": format!("todo:{}", todo.0), "kind": "ask", "target": todo.0.to_string(), "title": title, "body": "Alpha",
        "navigate": format!("#/talk/alpha?card={}", todo.0)})
}
/// Closes what the wake-up `shown` showed.
fn close(shown: &Value) -> Value {
    json!({"v": 1, "type": "close", "tag": shown["tag"]})
}

#[tokio::test(flavor = "multi_thread")]
async fn a_question_is_shown_once_shown_again_when_it_changes_and_closed_when_answered() {
    let (st, ds, core) = Setup::start("push_one_wait", &["phone"]).await;
    let phone = &ds[0];
    let pub_key = api_get(&core, "/push/key")
        .await
        .json::<Value>()
        .await
        .unwrap()["publicKey"]
        .as_str()
        .unwrap()
        .to_owned();
    let todo = st.open("Pick the venue").await;
    let first = st.svc.after(1).await[0].clone();
    eq! { phone.read_shown(&core, &first).await, show(todo, "Pick the venue") };
    let rev = Revision {
        what: "Pick the venue by Friday",
        why: "",
        recommend: "",
        material: "",
        options: &[],
    };
    ok! { sh! { &st.s, |tx| goals::todo_revise(tx, todo, rev).await } };
    let again = st.svc.after(2).await[1].clone();
    eq! { phone.read_shown(&core, &again).await, show(todo, "Pick the venue by Friday") };
    eq! { phone.read(&again), phone.read(&first), "the second push replaces the first" };
    st.answer(todo).await;
    let answered = st.svc.after(3).await;
    eq! { phone.read(&answered[2]), close(&phone.read(&first)) };
    tokio::time::sleep(IDLE).await;
    eq! { st.svc.taken().len(), 3, "a push was sent twice" };
    for pushed in &answered {
        assert_signed(pushed, &pub_key, &st.svc);
    }
    drop(core);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_device_whose_service_answers_404_or_410_is_removed_and_the_other_still_gets_its_push() {
    let (st, ds, core) = Setup::start("push_gone", &["gone", "missing", "phone"]).await;
    let todo = st.open("Pick the venue").await;
    let taken = st.svc.after(3).await;
    let names: BTreeSet<_> = taken.iter().map(|p| p.device.as_str()).collect();
    eq! { names, BTreeSet::from(["gone", "missing", "phone"]) };
    let to_phone = taken.iter().find(|p| p.device == "phone").unwrap();
    eq! { ds[2].read_shown(&core, to_phone).await, show(todo, "Pick the venue") };
    let phone_ep = format!("{}/phone", st.svc.origin);
    until("the gone devices are removed", async || {
        let got: Vec<String> = sh! { &st.s, |tx| Ok(tx.query("SELECT endpoint FROM public.push_subscriptions", &[]).await?.iter().map(|r| r.get(0)).collect()) };
        got == [phone_ep.clone()]
    }).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn after_a_restart_a_device_gets_what_changed_while_the_core_was_down_and_nothing_twice() {
    let (st, ds, core) = Setup::start("push_restart", &["phone"]).await;
    let phone = &ds[0];
    let first = st.open("Pick the venue").await;
    let shown_first = st.svc.after(1).await[0].clone();
    eq! { phone.read_shown(&core, &shown_first).await, show(first, "Pick the venue") };
    until("core recorded first push", async || {
        let n: i64 = q1! { &st.s, "SELECT count(*) FROM public.pushes WHERE message IS NOT NULL" };
        n == 1
    })
    .await;
    drop(core);
    let second = st.open("Book the band").await;
    st.answer(first).await;
    let core = st.core();
    let after = st.svc.after(3).await;
    tokio::time::sleep(IDLE).await;
    eq! { st.svc.taken().len(), 3, "a push was sent twice" };
    let (closed, shown): (Vec<Value>, Vec<Value>) = after[1..]
        .iter()
        .map(|p| phone.read(p))
        .partition(|m| m["type"] == "close");
    eq! { closed, vec![close(&phone.read(&shown_first))] };
    eq! { shown.len(), 1 };
    eq! { self::shown(content(&core, &shown[0]).await), show(second, "Book the band") };
}

/// lina#2146: a core that stops after it reserved its pushes sends them on the next start, under the same ids.
#[tokio::test(flavor = "multi_thread")]
async fn a_push_reserved_before_a_stop_is_sent_once_after_it_and_not_for_an_item_that_closed() {
    let (st, ds, core) = Setup::start("push_reserved", &["phone", "tablet"]).await;
    drop(core);
    let kept = st.open("Pick the venue").await;
    let closed = st.open("Book the band").await;
    let owed = sh! { &st.s, |tx| push::push_owed(tx).await };
    eq! { owed.len(), 4 };
    let rows: i64 = q1! { &st.s, "SELECT count(*) FROM public.pushes WHERE message IS NULL" };
    eq! { rows, 4, "reserved, unsent" };
    st.answer(closed).await;
    let _core = st.core();
    let sent = st.svc.after(2).await;
    tokio::time::sleep(IDLE).await;
    eq! { st.svc.taken().len(), 2, "one show per device, nothing for the closed item" };
    for d in &ds {
        let p = sent.iter().find(|p| p.device == d.name).unwrap();
        let o = owed
            .iter()
            .find(|o| {
                o.tag == format!("todo:{}", kept.0) && o.subscription.endpoint.ends_with(d.name)
            })
            .unwrap();
        let wake = d.read(p);
        eq! { wake["type"], "show" };
        eq! { wake["tag"].as_str().unwrap(), o.wake };
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn an_approval_is_pushed_in_the_core_s_words_and_a_question_with_its_recommended_option() {
    let (st, ds, core) = Setup::start("push_words", &["phone"]).await;
    let fixtures: Value = serde_json::from_str(include_str!(
        "../../../apps/web/src/fixtures/approvals.json"
    ))
    .unwrap();
    let share = &fixtures["secret-share"];
    let decide: Vec<String> = vec!["approve".into(), "reject".into()];
    let approval = json!({"target": share["target"], "code": share["code"], "data": share["data"]});
    let asked = sh! { &st.s, |tx| {
        let todo = goals::todo_open(tx, &AgentId::new("alpha"), NewTodo { options: &decide, ..new_todo(None, None, "secret_share") }).await?.unwrap();
        goals::todo_approval(tx, todo, &approval).await?;
        Ok(todo)
    } };
    let keep: Vec<String> = vec!["30일".into(), "90일".into()];
    let question = open_todo(
        &st.s,
        "alpha",
        NewTodo {
            options: &keep,
            recommend: "90일",
            ..new_todo(None, None, "오래된 스냅숏은 얼마나 남길까요?")
        },
    )
    .await
    .unwrap();
    let mut pushed = Vec::new();
    for p in st.svc.after(2).await {
        pushed.push(ds[0].read_shown(&core, &p).await);
    }
    let of = |todo: TodoId| {
        pushed
            .iter()
            .find(|m| m["target"] == todo.0.to_string())
            .cloned()
            .unwrap_or_else(|| panic!("{pushed:?}"))
    };
    // The title is the same line the to-do read and the app's fixtures hold (lina#323), with no rule code.
    let mut want = show(asked, share["words"]["text"].as_str().unwrap());
    want["worded"] = json!(true);
    eq! { of(asked), want };
    ok! { !of(asked).to_string().contains("secret_share") };
    let read = api_get(&core, &format!("/goals/items/{}", asked.0))
        .await
        .json::<Value>()
        .await
        .unwrap();
    eq! { read["todo"]["approval"]["words"], share["words"] };
    let mut want = show(question, "오래된 스냅숏은 얼마나 남길까요?");
    want["recommend"] = json!("90일");
    eq! { of(question), want };
}

const CANARY: &str = "canary-7f3a9c";

/// One notification of each kind the outgoing log sends, each saying `CANARY`.
fn saying(kind: Kind, item: &'static str) -> NewOutgoing<'static> {
    NewOutgoing {
        agent: "alpha",
        kind,
        purpose: Some(Purpose::Answer),
        item_kind: Some("conversation"),
        item_id: Some(item),
        title: CANARY,
        body: CANARY,
        attention: Some(Attention {
            question: CANARY.into(),
            options: vec![CANARY.into()],
            recommended: CANARY.into(),
        }),
        due_at: None,
        deliver_after: None,
        once_key: Some(item),
        blocking: true,
        irreversible_loss_on_wait: true,
        monitor_exceeded: true,
        failed_or_stopped_run: false,
    }
}

/// lina#2146: whatever a push is about, its payload, its headers and the core's log say nothing of it, and the device
/// reads it from the core.
#[tokio::test(flavor = "multi_thread")]
async fn no_push_of_any_kind_carries_its_content_and_the_device_reads_it_from_the_core() {
    let (st, ds, core) = Setup::start("push_content_free", &["phone", "broken"]).await;
    drop(core);
    let phone = &ds[0];
    let utc = |hour: u32| {
        chrono::DateTime::parse_from_rfc3339(&format!("2026-12-14T{hour:02}:00:00Z"))
            .unwrap()
            .with_timezone(&chrono::Utc)
    };
    let quiet = DndState {
        enabled: true,
        until: Some(outgoing::dnd::format_rfc3339(utc(11))),
        daily_start: None,
        daily_end: None,
        zone: Some("UTC".into()),
        override_until_next_window: None,
    };
    sh! { &st.s, |tx| {
        for (kind, item) in [
            (Kind::Question, "question"),
            (Kind::Approval, "approval"),
            (Kind::HandOver, "hand-over"),
            (Kind::Monitor, "monitor"),
            (Kind::ReachOut, "reach-out"),
            (Kind::Report, "report"),
            (Kind::GoalEnd, "goal-end"),
        ] {
            outgoing::record(tx, saying(kind, item), utc(8), "UTC").await.unwrap();
        }
        let risk = NewRisk { agent: "alpha", purpose: Purpose::Answer, item_kind: Some("storage"), item_id: Some("disk"),
            title: CANARY, body: CANARY, attention: None, once_key: Some("risk") };
        outgoing::record_risk(tx, risk, utc(8)).await.unwrap();
        // 09:00 is the first default set time, so the digest leaves here and nothing is left for the running core to batch.
        outgoing::dispatch_due(tx, utc(9), "UTC", None).await?;
        outgoing::write_dnd(tx, &quiet, &json!({"kind": "app"}), utc(10), "UTC").await.unwrap();
        outgoing::record(tx, saying(Kind::ReachOut, "quiet"), utc(10), "UTC").await.unwrap();
        outgoing::dispatch_due(tx, utc(10), "UTC", None).await?;
        outgoing::dispatch_due(tx, utc(11), "UTC", None).await
    } };
    let ask = st.open(CANARY).await;
    let approval = st.open("find_delete").await;
    let target = format!("find /tmp/{CANARY} -delete");
    sh! { &st.s, |tx| goals::todo_approval(tx, approval, &json!({"target": target, "code": "find_delete"})).await };

    let mut core = st.core();
    let to_phone = async |n: usize| {
        let sent = || -> Vec<Pushed> {
            let taken = st.svc.taken();
            taken.into_iter().filter(|p| p.device == "phone").collect()
        };
        until(&format!("the phone took {n}"), async || sent().len() >= n).await;
        sent()
    };
    let silent = |p: &Pushed| {
        let wake = phone.read(p);
        ok! { !wake.to_string().contains(CANARY) && !format!("{:?}", p.headers).contains(CANARY), "{wake}" };
        wake
    };
    let mut seen = BTreeSet::new();
    let mut asked = Value::Null;
    for p in to_phone(10).await {
        let wake = silent(&p);
        let id = wake["tag"].as_str().unwrap();
        ok! { uuid::Uuid::parse_str(id).is_ok(), "{wake}" };
        eq! { wake, json!({"v": 1, "type": "show", "kind": "ask", "tag": id, "wake": 2}) };
        let said = content(&core, &wake).await;
        ok! { said.to_string().contains(CANARY), "{said}" };
        let tag = said["tag"].as_str().unwrap();
        if tag == format!("todo:{}", ask.0) {
            asked = wake.clone();
        }
        let (kind, item) = tag.split_once(':').unwrap();
        seen.insert(if kind == "conversation" {
            item.to_owned()
        } else {
            kind.to_owned()
        });
    }
    let kinds = [
        "question",
        "approval",
        "hand-over",
        "monitor",
        "reach-out",
        "storage",
        "later-digest",
        "dnd-summary",
        "todo",
    ];
    eq! { seen, BTreeSet::from(kinds.map(String::from)) };

    st.answer(ask).await;
    let closing = silent(&to_phone(11).await[10]);
    eq! { closing, close(&asked) };
    let gone = api_get(
        &core,
        &format!("/push/messages/{}", asked["tag"].as_str().unwrap()),
    )
    .await;
    eq! { gone.status().as_u16(), 404 };
    core.logged("answered 500").await;
    let log = core.stop_reading();
    ok! { !log.iter().any(|line| line.contains(CANARY)), "{log:?}" };
}
