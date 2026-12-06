use lina_mock_magpie as magpie;
#[expect(dead_code, reason = "these tests start the core only behind the gate")]
mod server;
mod support;

use std::fs;
use std::path::Path;
use std::process;
use std::sync::OnceLock;
use std::time::Duration;

use futures_util::StreamExt as _;
use magpie::{Magpie, Reply};
use reqwest::Method;
use serde_json::{Value, json};
use server::{Core, OTHER_ADDRESS, OWNER_ADDRESS, TOKEN, owner_args};
use support::Database;
use tokio::net::TcpStream;
use tokio::time::timeout;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::client::IntoClientRequest as _;
use tokio_tungstenite::tungstenite::http::HeaderValue;
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream, connect_async};

type Socket = WebSocketStream<MaybeTlsStream<TcpStream>>;

const WAIT: Duration = Duration::from_secs(10);

const MODELS: &[(&str, &[&str])] = &[
    ("picky", &["low", "high", "xhigh"]),
    ("plain", &[]),
    ("other", &["low", "medium"]),
];

fn alpha(database: &Database) {
    database.lina_core(&[
        "agent",
        "set",
        "alpha",
        "--model",
        "picky",
        "--reasoning-effort",
        "high",
        "--display-name",
        "Alpha",
        "--specialty",
        "Keeps the calendar.",
        "--persona",
        "Calm.",
    ]);
}

fn started(database: &Database, magpie: &Magpie, name: &str) -> Core {
    let folder = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("{name}-{}", process::id()));
    fs::create_dir_all(&folder).unwrap();
    let args = owner_args(&folder);
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    Core::start_with_args(database, magpie, &args)
}

fn gateway(replies: Vec<Reply>) -> Magpie {
    let magpie = Magpie::start(replies);
    magpie.models_with_levels(MODELS);
    magpie
}

fn client() -> reqwest::Client {
    reqwest::Client::builder().no_proxy().build().unwrap()
}

async fn send(
    core: &Core,
    method: Method,
    path: &str,
    from: &str,
    body: Option<&Value>,
) -> (u16, Value) {
    let mut request = client()
        .request(method, format!("{}{path}", core.agents))
        .header("x-hermes-session-token", TOKEN)
        .header("x-forwarded-for", from);
    if let Some(body) = body {
        request = request.json(body);
    }
    let response = request.send().await.unwrap();
    (response.status().as_u16(), response.json().await.unwrap())
}

async fn patch(core: &Core, body: &Value) -> (u16, Value) {
    send(core, Method::PATCH, "/alpha", OWNER_ADDRESS, Some(body)).await
}

async fn shown(core: &Core) -> Value {
    let (status, body) = send(core, Method::GET, "", OWNER_ADDRESS, None).await;
    assert_eq!(status, 200);
    body["agents"]
        .as_array()
        .unwrap()
        .iter()
        .find(|agent| agent["id"] == "alpha")
        .unwrap()
        .clone()
}

fn assert_refused(answer: &(u16, Value), field: &str) {
    let (status, body) = answer;
    assert_eq!(*status, 400, "{body}");
    assert_eq!(body["error"]["code"], "invalid_agent", "{body}");
    let message = body["error"]["message"].as_str().unwrap();
    assert!(message.contains(field), "{message} does not name {field}");
}

#[tokio::test]
async fn a_patch_of_any_subset_returns_the_agent_and_leaves_the_rest() {
    let database = support::database("agent_settings_subset");
    alpha(&database);
    let magpie = gateway(Vec::new());
    let core = started(&database, &magpie, "agent_settings_subset");
    assert_eq!(
        shown(&core).await,
        json!({"id": "alpha", "name": "Alpha", "specialty": "Keeps the calendar.", "model": "picky",
               "reasoning_effort": "high", "color": null}),
    );

    let (status, body) = patch(&core, &json!({"color": "#1a2B3c"})).await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["color"], "#1a2B3c");
    assert_eq!(body["name"], "Alpha");
    assert_eq!(body["model"], "picky");
    assert_eq!(shown(&core).await, body);

    let (status, body) = patch(
        &core,
        &json!({"display_name": "Al", "specialty": "Reads the mail.", "timezone": "Asia/Seoul",
                "model": "other", "reasoning_effort": "low"}),
    )
    .await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(
        body,
        json!({"id": "alpha", "name": "Al", "specialty": "Reads the mail.", "model": "other",
               "reasoning_effort": "low", "color": "#1a2B3c"}),
    );
    assert_eq!(shown(&core).await, body);

    let (status, same) = patch(&core, &json!({})).await;
    assert_eq!(status, 200, "{same}");
    assert_eq!(same, body);
}

#[tokio::test]
async fn a_bad_value_is_refused_naming_its_field_and_nothing_is_written() {
    let database = support::database("agent_settings_refused");
    alpha(&database);
    let magpie = gateway(Vec::new());
    let core = started(&database, &magpie, "agent_settings_refused");
    let before = shown(&core).await;

    assert_refused(&patch(&core, &json!({"model": "missing"})).await, "model");
    let effort = patch(&core, &json!({"reasoning_effort": "max"})).await;
    assert_refused(&effort, "reasoning_effort");
    assert_refused(
        &patch(&core, &json!({"reasoning_effort": "bogus"})).await,
        "reasoning_effort",
    );
    let message = effort.1["error"]["message"].as_str().unwrap();
    assert!(message.contains("low, high, xhigh"), "{message}");
    assert_refused(
        &patch(&core, &json!({"timezone": "Mars/Base"})).await,
        "timezone",
    );
    assert_refused(
        &patch(&core, &json!({"display_name": ""})).await,
        "display_name",
    );
    for color in ["red", "#12345", "#1234567", "1a2b3c", "#12345g", ""] {
        assert_refused(&patch(&core, &json!({"color": color})).await, "color");
    }
    for key in ["persona", "workdir", "role", "context_window", "id"] {
        assert_refused(
            &patch(&core, &json!({"specialty": "Changed.", key: "x"})).await,
            key,
        );
    }
    assert_refused(&patch(&core, &json!({"specialty": 3})).await, "specialty");
    assert_refused(&patch(&core, &json!({"color": null})).await, "color");
    assert_refused(
        &patch(
            &core,
            &json!({"specialty": "Changed.", "timezone": "Mars/Base"}),
        )
        .await,
        "timezone",
    );

    assert_eq!(shown(&core).await, before);
}

#[tokio::test]
async fn only_the_owners_devices_write_and_a_patch_never_adds_an_agent() {
    let database = support::database("agent_settings_gate");
    alpha(&database);
    let magpie = gateway(Vec::new());
    let core = started(&database, &magpie, "agent_settings_gate");
    let before = shown(&core).await;

    let body = json!({"specialty": "Changed."});
    let (status, answer) = send(&core, Method::PATCH, "/alpha", OTHER_ADDRESS, Some(&body)).await;
    assert_eq!(status, 403, "{answer}");
    assert_eq!(shown(&core).await, before);

    let (status, answer) = send(&core, Method::PATCH, "/nobody", OWNER_ADDRESS, Some(&body)).await;
    assert_eq!(status, 404, "{answer}");
    assert_eq!(answer["error"]["code"], "unknown_agent");
    let (_, agents) = send(&core, Method::GET, "", OWNER_ADDRESS, None).await;
    assert_eq!(agents["agents"].as_array().unwrap().len(), 1);
}

#[tokio::test]
async fn the_next_turn_runs_on_the_model_and_effort_that_were_written() {
    let database = support::database("agent_settings_turn");
    alpha(&database);
    let magpie = gateway(vec![Reply::Stream(vec!["Done.".into()], None)]);
    let core = started(&database, &magpie, "agent_settings_turn");

    let (status, body) = patch(
        &core,
        &json!({"model": "other", "reasoning_effort": "medium"}),
    )
    .await;
    assert_eq!(status, 200, "{body}");
    let response = client()
        .post(format!("{}/alpha/talk", core.agents))
        .header("x-hermes-session-token", TOKEN)
        .json(&json!({"message": "Hello."}))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 200);
    response.text().await.unwrap();

    let requests = magpie.requests();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].body["model"], "other");
    assert_eq!(requests[0].body["reasoning_effort"], "medium");
    let system = requests[0].body["messages"][0]["content"].as_str().unwrap();
    assert!(system.contains("Calm."), "{system}");
}

fn validator() -> &'static jsonschema::Validator {
    static VALIDATOR: OnceLock<jsonschema::Validator> = OnceLock::new();
    VALIDATOR.get_or_init(|| {
        let contract: Value =
            serde_norway::from_str(include_str!("../../../docs/api/board-client.yaml")).unwrap();
        let schema = json!({
            "$ref": "#/components/schemas/ChangeMessage",
            "components": contract["components"],
        });
        jsonschema::draft7::new(&schema).unwrap()
    })
}

async fn connect(core: &Core) -> Socket {
    let base = core.agents.strip_suffix("/agents").unwrap();
    let url = format!("ws{}/events", base.strip_prefix("http").unwrap());
    let mut request = url.into_client_request().unwrap();
    request.headers_mut().insert(
        "x-hermes-session-token",
        HeaderValue::from_str(TOKEN).unwrap(),
    );
    let (mut socket, _) = timeout(WAIT, connect_async(request))
        .await
        .expect("no handshake answer")
        .unwrap();
    let message = timeout(WAIT, socket.next())
        .await
        .expect("no opening batch")
        .expect("the socket ended")
        .unwrap();
    let Message::Text(text) = message else {
        panic!("the opening batch was not text");
    };
    let opening: Value = serde_json::from_str(text.as_str()).unwrap();
    assert_eq!(opening["events"], json!([]), "{opening}");
    socket
}

async fn next_change(socket: &mut Socket) -> Value {
    let change = async {
        loop {
            let message = socket.next().await.expect("the socket ended").unwrap();
            let Message::Text(text) = message else {
                continue;
            };
            let message: Value = serde_json::from_str(text.as_str()).unwrap();
            if let Err(error) = validator().validate(&message) {
                panic!("{message} is not a ChangeMessage: {error}");
            }
            if message["events"] != json!([]) {
                return message;
            }
        }
    };
    timeout(WAIT, change).await.expect("no change")
}

#[tokio::test]
async fn one_patch_is_one_agents_event_on_every_socket() {
    let database = support::database("agent_settings_events");
    alpha(&database);
    let magpie = gateway(Vec::new());
    let core = started(&database, &magpie, "agent_settings_events");
    let mut first = connect(&core).await;
    let mut second = connect(&core).await;

    let (status, body) = patch(&core, &json!({"color": "#00ff00"})).await;
    assert_eq!(status, 200, "{body}");

    for socket in [&mut first, &mut second] {
        let batch = next_change(socket).await;
        let events = batch["events"].as_array().unwrap();
        assert_eq!(events.len(), 1, "{batch}");
        let mut event = events[0].clone();
        assert!(
            event
                .as_object_mut()
                .unwrap()
                .remove("at")
                .unwrap()
                .is_i64()
        );
        assert_eq!(
            event,
            json!({"source": "agents", "kind": "agents", "id": "alpha"})
        );
    }

    assert_refused(&patch(&core, &json!({"color": "nope"})).await, "color");
    let (status, _) = patch(&core, &json!({})).await;
    assert_eq!(status, 200);
    let (status, _) = patch(&core, &json!({"specialty": "Next."})).await;
    assert_eq!(status, 200);
    let batch = next_change(&mut first).await;
    assert_eq!(batch["events"].as_array().unwrap().len(), 1, "{batch}");
}
