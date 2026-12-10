use reqwest::Method;
use serde_json::{Value, json};

use crate::magpie::Magpie;
use crate::server::{Core, OWNER_ADDRESS};
use crate::{api_json, api_req, start_gated, support};

async fn pair(core: &Core, code: &str) -> (u16, Value) {
    let r = api_req(Method::POST, core, "/pair", None, None)
        .json(&json!({"code": code}))
        .send()
        .await
        .unwrap();
    (r.status().as_u16(), r.json().await.unwrap())
}

async fn names(core: &Core, token: &str) -> Result<Vec<String>, (u16, Value)> {
    let r = api_req(Method::GET, core, "/pairings", Some(token), None)
        .send()
        .await
        .unwrap();
    let (st, body): (u16, Value) = (r.status().as_u16(), r.json().await.unwrap());
    if st != 200 {
        return Err((st, body));
    }
    Ok(body["pairings"]
        .as_array()
        .unwrap()
        .iter()
        .map(|p| p["name"].as_str().unwrap().into())
        .collect())
}

#[tokio::test]
async fn each_device_holds_its_own_token_and_one_taken_back_is_refused_on_its_next_call() {
    let db = support::database("pairing");
    let magpie = Magpie::start(Vec::new());
    let (core, _) = start_gated(&db, &magpie, "pairing");
    let mut devices = Vec::new();
    for name in ["phone", "laptop"] {
        let (st, started) = api_json(
            &core,
            Method::POST,
            "/pairings",
            Some(OWNER_ADDRESS),
            Some(&json!({"name": name})),
        )
        .await;
        eq! { st, 200, "{started}" };
        let code = started["code"].as_str().unwrap().to_owned();
        let (st, paired) = pair(&core, &code).await;
        eq! { (st, &paired["id"]), (200, &started["id"]), "{paired}" };
        devices.push((
            code,
            paired["token"].as_str().unwrap().to_owned(),
            paired["id"].clone(),
        ));
    }
    let [(phone_code, phone, phone_id), (laptop_code, laptop, _)] =
        <[_; 2]>::try_from(devices).unwrap();
    eq! { names(&core, &phone).await.unwrap(), ["phone", "laptop"] };
    let path = format!("/pairings/{}/remove", phone_id.as_str().unwrap());
    let (st, removed) = api_json(
        &core,
        Method::POST,
        &path,
        Some(OWNER_ADDRESS),
        Some(&json!({})),
    )
    .await;
    eq! { (st, &removed["removed"]), (200, &json!(true)), "{removed}" };
    let (st, refused) = names(&core, &phone).await.unwrap_err();
    eq! { (st, &refused["error"]["code"]), (401, &json!("unauthorized")) };
    eq! { names(&core, &laptop).await.unwrap(), ["laptop"] };
    let (st, refused) = pair(&core, &phone_code).await;
    eq! { (st, &refused["error"]["code"]), (401, &json!("bad_code")) };
    for line in core.stderr() {
        for s in [&phone, &laptop, &phone_code, &laptop_code] {
            assert!(!line.contains(s.as_str()), "token or code in core output");
        }
    }
}
