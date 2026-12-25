use lina_core::store::Store;
use reqwest::Method;
use serde_json::{Value, json};

use crate::magpie::Magpie;
use crate::server::{Core, OTHER_ADDRESS, OWNER_ADDRESS, TOKEN};
use crate::{api_req, db_init, events_after, start_gated, store};

struct Answer {
    status: u16,
    etag: Option<String>,
    body: Value,
}

async fn send(core: &Core, from: Option<&str>, change: Option<(Option<&str>, Value)>) -> Answer {
    let method = if change.is_some() {
        Method::PUT
    } else {
        Method::GET
    };
    let mut request = api_req(method, core, "/settings/world", Some(TOKEN), from);
    if let Some((etag, body)) = change {
        request = request.json(&body);
        if let Some(etag) = etag {
            request = request.header("if-match", etag);
        }
    }
    let answer = request.send().await.unwrap();
    let etag = answer
        .headers()
        .get("etag")
        .map(|e| e.to_str().unwrap().to_owned());
    Answer {
        status: answer.status().as_u16(),
        etag,
        body: answer.json().await.unwrap(),
    }
}

async fn settings_events(s: &Store) -> usize {
    let events = events_after(s, 0).await;
    events
        .iter()
        .filter(|(source, _, id)| source == "settings" && id == "world")
        .count()
}

#[tokio::test(flavor = "multi_thread")]
async fn the_owners_world_switch_is_versioned_guarded_and_survives_a_restart() {
    let db = db_init("world_switch_api", &["alpha"]);
    let s = store(&db, 2).await;
    let gateway = Magpie::start(Vec::new());
    let (core, _) = start_gated(&db, &gateway, "world_switch_api");
    let owner = Some(OWNER_ADDRESS);
    let on = || json!({"enabled": true});

    let first = send(&core, owner, None).await;
    assert_eq!(
        (
            first.status,
            &first.body["enabled"],
            &first.body["writable"]
        ),
        (200, &json!(false), &json!(true))
    );
    let etag = first.etag.unwrap();
    assert_eq!(etag, format!("\"w{}\"", first.body["version"]));

    // Another device reads the switch and cannot change it.
    let other = send(&core, Some(OTHER_ADDRESS), None).await;
    assert_eq!(
        (other.status, &other.body["writable"]),
        (200, &json!(false))
    );
    let refused = send(&core, Some(OTHER_ADDRESS), Some((Some(&etag), on()))).await;
    assert_eq!(refused.status, 403, "{}", refused.body);
    assert_eq!(send(&core, owner, Some((None, on()))).await.status, 428);
    for body in [
        json!({}),
        json!({"enabled": "yes"}),
        json!({"enabled": true, "at": "2020-01-01T00:00:00Z"}),
    ] {
        assert_eq!(
            send(&core, owner, Some((Some(&etag), body))).await.status,
            400
        );
    }
    assert_eq!(settings_events(&s).await, 0);
    assert_eq!(send(&core, owner, None).await.body, first.body);

    let turned = send(&core, owner, Some((Some(&etag), on()))).await;
    assert_eq!(
        (turned.status, &turned.body["enabled"]),
        (200, &json!(true))
    );
    assert_eq!(
        turned.body["version"].as_i64().unwrap(),
        first.body["version"].as_i64().unwrap() + 1
    );
    assert_eq!(settings_events(&s).await, 1);
    let newest = turned.etag.unwrap();

    // A client that read the older version changes nothing and learns the newer one.
    let stale = send(&core, owner, Some((Some(&etag), json!({"enabled": false})))).await;
    assert_eq!(
        (stale.status, stale.etag.as_deref()),
        (412, Some(newest.as_str()))
    );
    // The same choice again is no new version.
    let same = send(&core, owner, Some((Some(&newest), on()))).await;
    assert_eq!(
        (same.status, same.etag.as_deref()),
        (200, Some(newest.as_str()))
    );
    assert_eq!(settings_events(&s).await, 1);

    drop(core);
    let (core, _) = start_gated(&db, &gateway, "world_switch_api");
    let kept = send(&core, owner, None).await;
    assert_eq!((kept.status, kept.body), (200, turned.body));

    let off = send(
        &core,
        owner,
        Some((Some(&newest), json!({"enabled": false}))),
    )
    .await;
    assert_eq!((off.status, &off.body["enabled"]), (200, &json!(false)));
    drop(core);
    let (core, _) = start_gated(&db, &gateway, "world_switch_api");
    assert_eq!(send(&core, owner, None).await.body, off.body);
}
