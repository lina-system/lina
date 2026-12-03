//! CORS for one origin on the talk route and the events socket of `lina-core serve` (lina#1496).
//! The real binary, against a test store and a mock magpie.

use lina_mock_magpie as magpie;
mod server;
mod support;

use std::time::Duration;

use magpie::Magpie;
use serde_json::Value;
use server::{Core, TOKEN};
use support::Database;
use tokio::time::timeout;
use tokio_tungstenite::connect_async;
use tokio_tungstenite::tungstenite::client::IntoClientRequest as _;
use tokio_tungstenite::tungstenite::http::HeaderValue;

/// Long enough for a handshake, so a broken build fails instead of hanging.
const WAIT: Duration = Duration::from_secs(10);
const GLASSES: &str = "http://glasses.invalid";
const OTHER: &str = "http://other.invalid";
/// `bücher.invalid` as the browser sends it.
const PUNY: &str = "http://xn--bcher-kva.invalid";

fn client() -> reqwest::Client {
    reqwest::Client::builder().no_proxy().build().unwrap()
}

fn alpha(database: &Database) {
    database.lina_core(&["agent", "set", "alpha", "--model", "test-model"]);
}

/// The socket's address, beside the agents' paths. `events.rs` builds the same path.
fn events_url(core: &Core, scheme: &str) -> String {
    let base = core.agents.strip_suffix("/agents").unwrap();
    let base = base.strip_prefix("http").unwrap();
    format!("{scheme}{base}/events")
}

fn header<'a>(response: &'a reqwest::Response, name: &str) -> &'a str {
    response.headers().get(name).unwrap().to_str().unwrap()
}

fn assert_no_allow_origin(response: &reqwest::Response) {
    assert!(
        response
            .headers()
            .get("access-control-allow-origin")
            .is_none()
    );
}

fn started(database: &Database, magpie: &Magpie, origin: Option<&str>) -> Core {
    match origin {
        Some(origin) => Core::start_with_args(database, magpie, &["--cors-origin", origin]),
        None => Core::start(database, magpie),
    }
}

#[tokio::test]
async fn a_matching_origin_is_answered_on_talk_and_the_socket() {
    let database = support::database("cors_match");
    alpha(&database);
    let magpie = Magpie::start(Vec::new());
    let core = started(&database, &magpie, Some(GLASSES));
    let talk = format!("{}/alpha/talk", core.agents);

    let options = client()
        .request(reqwest::Method::OPTIONS, &talk)
        .header("origin", GLASSES)
        .header("access-control-request-method", "POST")
        .header(
            "access-control-request-headers",
            "content-type, x-hermes-session-token",
        )
        .send()
        .await
        .unwrap();
    assert_eq!(options.status(), 204);
    assert_eq!(header(&options, "access-control-allow-origin"), GLASSES);
    assert_eq!(
        header(&options, "access-control-allow-methods"),
        "GET, POST, OPTIONS"
    );
    assert_eq!(
        header(&options, "access-control-allow-headers"),
        "content-type, x-hermes-session-token"
    );
    assert_eq!(header(&options, "vary"), "Origin");

    let get = client()
        .get(&talk)
        .header("origin", GLASSES)
        .header("x-hermes-session-token", TOKEN)
        .send()
        .await
        .unwrap();
    assert_eq!(get.status(), 200);
    assert_eq!(header(&get, "access-control-allow-origin"), GLASSES);

    let events = client()
        .request(reqwest::Method::OPTIONS, events_url(&core, "http"))
        .header("origin", GLASSES)
        .header("access-control-request-method", "GET")
        .send()
        .await
        .unwrap();
    assert_eq!(events.status(), 204);
    assert_eq!(header(&events, "access-control-allow-origin"), GLASSES);

    let mut request = events_url(&core, "ws").into_client_request().unwrap();
    request
        .headers_mut()
        .insert("origin", HeaderValue::from_static(GLASSES));
    request
        .headers_mut()
        .insert("x-hermes-session-token", HeaderValue::from_static(TOKEN));
    let (_socket, response) = timeout(WAIT, connect_async(request))
        .await
        .expect("no handshake answer")
        .unwrap();
    assert_eq!(
        response
            .headers()
            .get("access-control-allow-origin")
            .unwrap()
            .to_str()
            .unwrap(),
        GLASSES
    );
}

#[tokio::test]
async fn a_punycode_origin_is_the_one_the_browser_sends() {
    let database = support::database("cors_puny");
    alpha(&database);
    let magpie = Magpie::start(Vec::new());
    let core = started(&database, &magpie, Some(PUNY));

    let options = client()
        .request(
            reqwest::Method::OPTIONS,
            format!("{}/alpha/talk", core.agents),
        )
        .header("origin", PUNY)
        .header("access-control-request-method", "POST")
        .send()
        .await
        .unwrap();
    assert_eq!(options.status(), 204);
    assert_eq!(header(&options, "access-control-allow-origin"), PUNY);
}

#[tokio::test]
async fn a_matching_get_without_a_token_is_unauthorized() {
    let database = support::database("cors_unauthorized");
    alpha(&database);
    let magpie = Magpie::start(Vec::new());
    let core = started(&database, &magpie, Some(GLASSES));

    let response = client()
        .get(format!("{}/alpha/talk", core.agents))
        .header("origin", GLASSES)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 401);
    assert_eq!(header(&response, "access-control-allow-origin"), GLASSES);
    let body: Value = response.json().await.unwrap();
    assert_eq!(body["error"]["code"], "unauthorized");
}

#[tokio::test]
async fn an_unset_flag_sends_no_cors_header() {
    let database = support::database("cors_unset");
    alpha(&database);
    let magpie = Magpie::start(Vec::new());
    let core = started(&database, &magpie, None);
    let talk = format!("{}/alpha/talk", core.agents);

    let options = client()
        .request(reqwest::Method::OPTIONS, &talk)
        .header("origin", GLASSES)
        .header("access-control-request-method", "POST")
        .header(
            "access-control-request-headers",
            "content-type, x-hermes-session-token",
        )
        .send()
        .await
        .unwrap();
    assert_no_allow_origin(&options);

    let get = client()
        .get(&talk)
        .header("origin", GLASSES)
        .header("x-hermes-session-token", TOKEN)
        .send()
        .await
        .unwrap();
    assert_no_allow_origin(&get);
}

#[tokio::test]
async fn another_origin_gets_no_cors_header() {
    let database = support::database("cors_other");
    alpha(&database);
    let magpie = Magpie::start(Vec::new());
    let core = started(&database, &magpie, Some(GLASSES));
    let talk = format!("{}/alpha/talk", core.agents);

    let options = client()
        .request(reqwest::Method::OPTIONS, &talk)
        .header("origin", OTHER)
        .header("access-control-request-method", "POST")
        .header(
            "access-control-request-headers",
            "content-type, x-hermes-session-token",
        )
        .send()
        .await
        .unwrap();
    assert_no_allow_origin(&options);

    let get = client()
        .get(&talk)
        .header("origin", OTHER)
        .header("x-hermes-session-token", TOKEN)
        .send()
        .await
        .unwrap();
    assert_no_allow_origin(&get);
}
