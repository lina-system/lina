//! The events socket of `lina-core serve` (lina#1109) and the token on every path: the real binary against a test
//! store and a mock magpie, every socket message validated against `ChangeMessage` of docs/api/board-client.yaml.

#[expect(
    dead_code,
    reason = "these tests only end turns; they hold no reply and read no recorded request"
)]
mod magpie;
mod server;
mod support;

use std::sync::OnceLock;
use std::time::Duration;

use futures_util::StreamExt as _;
use magpie::{Magpie, Reply};
use serde_json::{Value, json};
use server::{Core, TOKEN};
use support::Database;
use tokio::net::TcpStream;
use tokio::time::timeout;
use tokio_tungstenite::tungstenite::client::IntoClientRequest as _;
use tokio_tungstenite::tungstenite::http::HeaderValue;
use tokio_tungstenite::tungstenite::{Error, Message};
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream, connect_async};

type Socket = WebSocketStream<MaybeTlsStream<TcpStream>>;

/// Long enough for any message the core sends, so a broken build fails instead of hanging.
const WAIT: Duration = Duration::from_secs(10);

/// A cursor kept from the Python server, which encoded one position for each of its eight sources.
const PYTHON_CURSOR: &str = "c6.MC4wLjAuMC4wLjAuMC4wLi0uLS4tLi0uLS4tLi0uLQ";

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

fn client() -> reqwest::Client {
    reqwest::Client::builder().no_proxy().build().unwrap()
}

fn alpha(database: &Database) {
    database.lina_core(&["agent", "set", "alpha", "--model", "test-model"]);
}

/// The socket's address, beside the agents' paths.
fn events_url(core: &Core, scheme: &str, query: &str) -> String {
    let base = core.agents.strip_suffix("/agents").unwrap();
    let base = base.strip_prefix("http").unwrap();
    format!("{scheme}{base}/events{query}")
}

/// Posts a message to alpha and reads the whole response, so the turn has ended when this returns.
async fn post(core: &Core, message: &str) -> String {
    let response = client()
        .post(format!("{}/alpha/talk", core.agents))
        .header("x-hermes-session-token", TOKEN)
        .json(&json!({"message": message}))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 200);
    response.text().await.unwrap()
}

async fn handshake(url: String, token: Option<&str>) -> Result<Socket, Error> {
    let mut request = url.into_client_request().unwrap();
    if let Some(token) = token {
        request.headers_mut().insert(
            "x-hermes-session-token",
            HeaderValue::from_str(token).unwrap(),
        );
    }
    let (socket, _) = timeout(WAIT, connect_async(request))
        .await
        .expect("no handshake answer")?;
    Ok(socket)
}

/// Opens the socket with the token in its header.
async fn connect(core: &Core, since: Option<&str>) -> Socket {
    let query = since.map_or(String::new(), |since| format!("?since={since}"));
    handshake(events_url(core, "ws", &query), Some(TOKEN))
        .await
        .unwrap()
}

/// The next message, valid against the contract.
async fn next(socket: &mut Socket) -> Value {
    loop {
        let message = timeout(WAIT, socket.next())
            .await
            .expect("no message")
            .expect("the socket ended")
            .unwrap();
        if let Message::Text(text) = message {
            let message: Value = serde_json::from_str(text.as_str()).unwrap();
            if let Err(error) = validator().validate(&message) {
                panic!("{message} is not a ChangeMessage: {error}");
            }
            return message;
        }
    }
}

/// The next batch that holds a change; an idle socket sends an empty batch at its cursor at any time.
async fn next_change(socket: &mut Socket) -> Value {
    let change = async {
        loop {
            let message = next(socket).await;
            assert!(message.get("resync").is_none(), "{message}");
            if message["events"] != json!([]) {
                return message;
            }
        }
    };
    timeout(WAIT, change).await.expect("no change")
}

/// The one event of a batch: the talk change of alpha.
fn assert_talk_change(batch: &Value) {
    let events = batch["events"].as_array().unwrap();
    assert_eq!(events.len(), 1, "{batch}");
    let mut event = events[0].clone();
    let at = event.as_object_mut().unwrap().remove("at").unwrap();
    assert!(at.is_i64(), "{batch}");
    assert_eq!(
        event,
        json!({"source": "talk", "kind": "message", "id": "alpha"})
    );
}

/// A handshake answered 401.
fn assert_refused(handshake: Result<Socket, Error>) {
    match handshake {
        Err(Error::Http(response)) => assert_eq!(response.status(), 401),
        Err(error) => panic!("{error}"),
        Ok(_) => panic!("the socket opened"),
    }
}

#[tokio::test]
async fn every_path_needs_the_token() {
    let database = support::database("events_token");
    alpha(&database);
    let magpie = Magpie::start(Vec::new());
    let core = Core::start(&database, &magpie);
    let talk = format!("{}/alpha/talk", core.agents);
    let events = events_url(&core, "http", "");

    for token in [None, Some("wrong-token")] {
        let requests = [
            client().post(&talk).json(&json!({"message": "Hi."})),
            client().get(&talk),
            client().get(&events),
            client().post(events_url(&core, "http", "/ticket")),
        ];
        for request in requests {
            let request = match token {
                Some(token) => request.header("x-hermes-session-token", token),
                None => request,
            };
            let response = request.send().await.unwrap();
            assert_eq!(response.status(), 401);
            let body: Value = response.json().await.unwrap();
            assert_eq!(body["error"]["code"], "unauthorized");
        }
        assert_refused(handshake(events_url(&core, "ws", ""), token).await);
    }
    assert_refused(handshake(events_url(&core, "ws", "?token=wrong-token"), None).await);

    let in_query = format!("{talk}?token={TOKEN}");
    for request in [
        client().post(&in_query).json(&json!({"message": "Hi."})),
        client().get(&in_query),
    ] {
        assert_eq!(request.send().await.unwrap().status(), 401);
    }

    let mut by_header = connect(&core, None).await;
    assert_eq!(next(&mut by_header).await["events"], json!([]));
    assert_refused(handshake(events_url(&core, "ws", &format!("?token={TOKEN}")), None).await);
}

/// `POST /events/ticket` with the session token, and the ticket it answers.
async fn issue(core: &Core) -> (String, u64) {
    let response = client()
        .post(events_url(core, "http", "/ticket"))
        .header("x-hermes-session-token", TOKEN)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 200);
    let body: Value = response.json().await.unwrap();
    (
        body["ticket"].as_str().unwrap().to_owned(),
        body["expires_in"].as_u64().unwrap(),
    )
}

fn ticket_socket(core: &Core, ticket: &str) -> String {
    events_url(core, "ws", &format!("?ticket={ticket}"))
}

#[tokio::test]
async fn a_new_ticket_gets_the_first_batch_and_a_second_use_is_refused() {
    let database = support::database("events_ticket");
    alpha(&database);
    let magpie = Magpie::start(Vec::new());
    let core = Core::start(&database, &magpie);

    let (ticket, expires_in) = issue(&core).await;
    assert_eq!(expires_in, 30);
    let mut socket = handshake(ticket_socket(&core, &ticket), None)
        .await
        .unwrap();
    assert_eq!(next(&mut socket).await["events"], json!([]));

    assert_refused(handshake(ticket_socket(&core, &ticket), None).await);
    assert_refused(handshake(events_url(&core, "ws", ""), None).await);
    assert_refused(handshake(events_url(&core, "ws", &format!("?token={TOKEN}")), None).await);
}

#[tokio::test]
async fn a_ticket_is_refused_after_its_life() {
    let database = support::database("events_ticket_life");
    alpha(&database);
    let magpie = Magpie::start(Vec::new());
    let core = Core::start_with_args(&database, &magpie, &["--ticket-life", "1"]);

    let (fresh, expires_in) = issue(&core).await;
    assert_eq!(expires_in, 1);
    let mut socket = handshake(ticket_socket(&core, &fresh), None).await.unwrap();
    assert_eq!(next(&mut socket).await["events"], json!([]));

    let (stale, _) = issue(&core).await;
    tokio::time::sleep(Duration::from_secs(2)).await;
    assert_refused(handshake(ticket_socket(&core, &stale), None).await);
}

#[tokio::test]
async fn a_socket_gets_each_ended_turn_and_a_reconnect_gets_what_it_missed() {
    let database = support::database("events_changes");
    alpha(&database);
    let magpie = Magpie::start(vec![
        Reply::Stream(vec!["Done.".into()], None),
        Reply::Status(400, json!({"error": {"message": "refused"}}).to_string()),
    ]);
    let core = Core::start(&database, &magpie);
    let mut socket = connect(&core, None).await;
    let tail = next(&mut socket).await;
    assert_eq!(tail["events"], json!([]));

    assert!(
        post(&core, "Finish this.")
            .await
            .contains("event: run.completed")
    );
    let completed = next_change(&mut socket).await;
    assert_talk_change(&completed);
    assert!(post(&core, "Fail this.").await.contains("event: error"));
    let failed = next_change(&mut socket).await;
    assert_talk_change(&failed);

    let mut missed = connect(&core, tail["cursor"].as_str()).await;
    let replayed = next(&mut missed).await;
    assert_eq!(
        replayed["events"],
        json!([completed["events"][0], failed["events"][0]])
    );
    assert_eq!(replayed["cursor"], failed["cursor"]);

    let mut caught_up = connect(&core, failed["cursor"].as_str()).await;
    assert_eq!(
        next(&mut caught_up).await,
        json!({"cursor": failed["cursor"], "events": []})
    );
}

#[tokio::test]
async fn an_unreadable_cursor_gets_one_resync_and_the_stream_goes_on() {
    let database = support::database("events_resync");
    alpha(&database);
    let magpie = Magpie::start(
        (0..3)
            .map(|_| Reply::Stream(vec!["Done.".into()], None))
            .collect(),
    );
    let core = Core::start(&database, &magpie);

    // Each round ends one turn, so the highest seq before round n is n.
    for (ended, since) in ["abc", "99", PYTHON_CURSOR].into_iter().enumerate() {
        let mut socket = connect(&core, Some(since)).await;
        assert_eq!(
            next(&mut socket).await,
            json!({"cursor": ended.to_string(), "resync": true}),
            "since={since}"
        );
        post(&core, "Finish this.").await;
        let batch = next_change(&mut socket).await;
        assert_talk_change(&batch);
        assert_eq!(batch["cursor"], json!((ended + 1).to_string()));
    }
}

/// The report id a turn's frames point at.
fn pointed_report(body: &str) -> String {
    body.lines()
        .filter_map(|line| line.strip_prefix("data: "))
        .map(|data| serde_json::from_str::<Value>(data).unwrap())
        .find_map(|data| data["message"]["ref"]["id"].as_str().map(str::to_owned))
        .unwrap_or_else(|| panic!("no message points in {body}"))
}

#[tokio::test]
async fn a_report_is_one_reports_event_among_its_turns_talk_events() {
    let database = support::database("events_report");
    alpha(&database);
    let plan = json!({
        "title": "Plan for the calendar move",
        "summary": "Three steps move the calendar to the new server.",
        "body": "# Plan\n\n1. Copy.\n2. Check.\n3. Switch.",
        "line": "Read the plan and tell me yes or no.",
    });
    let magpie = Magpie::start(vec![
        Reply::Calls(vec![("call_report".into(), "report".into(), plan)]),
        Reply::Stream(vec!["Done.".into()], None),
    ]);
    let core = Core::start(&database, &magpie);
    let mut socket = connect(&core, None).await;
    let tail = next(&mut socket).await;
    assert_eq!(tail["events"], json!([]));

    let report = pointed_report(&post(&core, "Write the plan.").await);

    // The pointing message and the turn's end each append one talk event.
    let mut events: Vec<Value> = Vec::new();
    while events
        .iter()
        .filter(|event| event["source"] == "talk")
        .count()
        < 2
    {
        let batch = next_change(&mut socket).await;
        events.extend(batch["events"].as_array().unwrap().iter().cloned());
    }
    let changes: Vec<Value> = events
        .iter()
        .map(|event| json!([event["source"], event["kind"], event["id"]]))
        .collect();
    assert_eq!(
        changes,
        [
            json!(["reports", "created", report]),
            json!(["talk", "message", "alpha"]),
            json!(["talk", "message", "alpha"]),
        ]
    );

    let mut missed = connect(&core, tail["cursor"].as_str()).await;
    assert_eq!(next(&mut missed).await["events"], json!(events));
}
