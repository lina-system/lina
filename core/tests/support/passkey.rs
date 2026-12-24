//! The passkey check on approvals (lina#84) as a client uses it: a test registers a passkey with a key made at run
//! time, turns the check on and signs approvals through the core's routes.

use lina_core::permissions::passkey::stand_in::StandIn;
use reqwest::Method;
use serde_json::{Value, json};
use uuid::Uuid;

use crate::server::{Core, OWNER_ADDRESS, TOKEN};
use crate::support::client_headers;

/// What a core of these tests gets as `--passkey-origin`.
pub const ORIGIN: &str = "https://lina.example.com";
pub const FLAG: [&str; 2] = ["--passkey-origin", ORIGIN];

pub async fn send(
    core: &Core,
    method: Method,
    path: &str,
    from: &str,
    body: Option<&Value>,
) -> (u16, Value) {
    let api = core.agents.strip_suffix("/agents").unwrap();
    let http = lina_core::http_client::builder()
        .no_proxy()
        .default_headers(client_headers("web"))
        .build()
        .unwrap();
    let request = |method: Method, path: &str| {
        http.request(method, format!("{api}{path}"))
            .header("x-lina-token", TOKEN)
            .header("x-forwarded-for", from)
    };
    let mut sending = request(method, path);
    if path.starts_with("/settings") {
        let newest = request(Method::GET, "/settings").send().await.unwrap();
        sending = sending.header("if-match", newest.headers()["etag"].clone());
    }
    if let Some(body) = body {
        sending = sending.json(body);
    }
    let answer = sending.send().await.unwrap();
    (answer.status().as_u16(), answer.json().await.unwrap())
}

pub async fn challenge(core: &Core, wanted: Value) -> String {
    let path = "/passkeys/challenge";
    let (status, issued) = send(core, Method::POST, path, OWNER_ADDRESS, Some(&wanted)).await;
    assert_eq!(status, 200, "{issued}");
    assert_eq!(issued["rp_id"], "lina.example.com");
    issued["challenge"].as_str().unwrap().to_owned()
}

/// Registers `new`; while the check is on, `by` signs the same challenge.
pub async fn register(core: &Core, new: &StandIn, by: Option<&StandIn>) -> (u16, Value) {
    let challenge = challenge(core, json!({"purpose": "register"})).await;
    let mut body = json!({"name": "phone", "created": new.create(&challenge)});
    if let Some(by) = by {
        body["passkey"] = by.sign(&challenge);
    }
    send(core, Method::POST, "/passkeys", OWNER_ADDRESS, Some(&body)).await
}

/// Turns the check on or off; `by` signs that it may be switched.
pub async fn switch(core: &Core, on: bool, by: Option<&StandIn>) -> (u16, Value) {
    let mut body = json!({"on": on});
    if let Some(by) = by {
        body["passkey"] = by.sign(&challenge(core, json!({"purpose": "switch"})).await);
    }
    let path = "/settings/approvals/passkey";
    send(core, Method::PUT, path, OWNER_ADDRESS, Some(&body)).await
}

/// A registered passkey on a core whose approvals need one from now on.
pub async fn turned_on(core: &Core) -> StandIn {
    let passkey = StandIn::new(ORIGIN);
    let (status, said) = register(core, &passkey, None).await;
    assert_eq!(status, 200, "{said}");
    let (status, said) = switch(core, true, Some(&passkey)).await;
    assert_eq!(status, 200, "{said}");
    passkey
}

/// `passkey`'s signature over a new challenge for approving `card` as it is now.
pub async fn sign(core: &Core, passkey: &StandIn, card: Uuid) -> Value {
    passkey.sign(&challenge(core, json!({"purpose": "approve", "item": card})).await)
}

pub async fn approve(core: &Core, card: Uuid, signed: Option<&Value>) -> (u16, Value) {
    let mut body = json!({"option": "approve"});
    if let Some(signed) = signed {
        body["passkey"] = signed.clone();
    }
    let path = format!("/goals/items/{card}/answer");
    send(core, Method::POST, &path, OWNER_ADDRESS, Some(&body)).await
}

pub fn assert_refused(answer: &(u16, Value), status: u16, code: &str) {
    let (got, said) = answer;
    let refused = (*got, said["error"]["code"].as_str());
    assert_eq!(refused, (status, Some(code)), "{said}");
}
