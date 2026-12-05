//! A device paired with its own token (lina#1424): the real `lina-core serve` behind the owner-device gate, against a
//! test store and a mock magpie.

use lina_mock_magpie as magpie;
#[expect(dead_code, reason = "this test starts the core only behind the gate")]
mod server;
#[expect(dead_code, reason = "this test reads the store only through the core")]
mod support;

use std::fs;
use std::path::Path;
use std::process;

use magpie::Magpie;
use reqwest::RequestBuilder;
use serde_json::{Value, json};
use server::{Core, OWNER_ADDRESS, TOKEN, owner_args};

fn client() -> reqwest::Client {
    reqwest::Client::builder().no_proxy().build().unwrap()
}

fn url(core: &Core, path: &str) -> String {
    format!("{}{path}", core.agents.strip_suffix("/agents").unwrap())
}

async fn send(request: RequestBuilder) -> (u16, Value) {
    let response = request.send().await.unwrap();
    (response.status().as_u16(), response.json().await.unwrap())
}

/// A write from the owner's phone with the app token.
async fn write(core: &Core, path: &str, body: &Value) -> Value {
    let request = client()
        .post(url(core, path))
        .header("x-hermes-session-token", TOKEN)
        .header("x-forwarded-for", OWNER_ADDRESS)
        .json(body);
    let (status, body) = send(request).await;
    assert_eq!(status, 200, "{body}");
    body
}

/// Trades `code` at `/pair`, which takes no token.
async fn pair(core: &Core, code: &str) -> (u16, Value) {
    send(
        client()
            .post(url(core, "/pair"))
            .json(&json!({"code": code})),
    )
    .await
}

/// The paired devices' names, read with `token`; the status when the read is refused.
async fn names(core: &Core, token: &str) -> Result<Vec<String>, (u16, Value)> {
    let request = client()
        .get(url(core, "/pairings"))
        .header("x-hermes-session-token", token);
    let (status, body) = send(request).await;
    if status != 200 {
        return Err((status, body));
    }
    Ok(body["pairings"]
        .as_array()
        .unwrap()
        .iter()
        .map(|pairing| pairing["name"].as_str().unwrap().to_owned())
        .collect())
}

#[tokio::test]
async fn each_device_holds_its_own_token_and_one_taken_back_is_refused_on_its_next_call() {
    let database = support::database("pairing");
    let magpie = Magpie::start(Vec::new());
    let folder = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("pairing-{}", process::id()));
    fs::create_dir_all(&folder).unwrap();
    let args = owner_args(&folder);
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    let core = Core::start_with_args(&database, &magpie, &args);

    let mut devices = Vec::new();
    for name in ["phone", "laptop"] {
        let started = write(&core, "/pairings", &json!({"name": name})).await;
        let code = started["code"].as_str().unwrap().to_owned();
        let (status, paired) = pair(&core, &code).await;
        assert_eq!(status, 200, "{paired}");
        assert_eq!(paired["id"], started["id"]);
        devices.push((
            code,
            paired["token"].as_str().unwrap().to_owned(),
            paired["id"].clone(),
        ));
    }
    let [(phone_code, phone, phone_id), (laptop_code, laptop, _)] =
        <[_; 2]>::try_from(devices).unwrap();

    assert_eq!(names(&core, &phone).await.unwrap(), ["phone", "laptop"]);

    let removed = write(
        &core,
        &format!("/pairings/{}/remove", phone_id.as_str().unwrap()),
        &json!({}),
    )
    .await;
    assert_eq!(removed["removed"], true);

    let (status, refused) = names(&core, &phone).await.unwrap_err();
    assert_eq!(
        (status, &refused["error"]["code"]),
        (401, &json!("unauthorized"))
    );
    assert_eq!(names(&core, &laptop).await.unwrap(), ["laptop"]);

    let (status, refused) = pair(&core, &phone_code).await;
    assert_eq!(
        (status, &refused["error"]["code"]),
        (401, &json!("bad_code"))
    );

    for line in core.stderr() {
        for secret in [&phone, &laptop, &phone_code, &laptop_code] {
            // A fixed message, so a failure does not print the secret it found.
            assert!(
                !line.contains(secret.as_str()),
                "a token or a code is in the core's output"
            );
        }
    }
}
