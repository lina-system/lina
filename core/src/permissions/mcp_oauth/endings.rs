//! What ending a sign-in leaves behind.

use super::turns::{Account, soon};
use super::*;
use crate::services::mcp::{NotEnded, disconnect};
use crate::store::Store;
use std::collections::BTreeSet;

/// The status an engine request through `route` is answered with.
async fn status(route: &ProxyRouteGrant) -> StatusCode {
    let request = reqwest::Client::builder()
        .no_proxy()
        .build()
        .unwrap()
        .post(&route.proxy_url)
        .bearer_auth(&route.bearer)
        .json(&json!({"jsonrpc":"2.0","id":7,"method":"ping"}));
    soon(request.send()).await.unwrap().status()
}

#[tokio::test]
async fn a_disconnection_that_cannot_be_written_names_the_agent_and_still_clears_the_others() {
    let a = Account::start().await;
    let alpha = a.record.grant_id;
    // Files are written in the order of the IDs, so this one comes after the one that fails.
    let mut other = a.record.clone();
    other.grant_id = uuid::Uuid::from_u128(u128::MAX);
    other.key.agent = "beta".into();
    a.rt.store.commit(&other).unwrap();
    let mut routes = Vec::new();
    for record in [&a.record, &other] {
        routes.push(a.rt.proxy.issue_session_route_async(record).await.unwrap());
    }
    let begun = a.begin_sign_in().await;

    let failing = alpha.to_string();
    a.rt.store
        .set_write_hook(Some(Box::new(move |path: &std::path::Path| {
            if path.to_str().unwrap().contains(&failing) {
                return Err(std::io::Error::other("disk full"));
            }
            Ok(())
        })));
    let store = Store::unconnected();
    let Err(NotEnded::NotCleared(left)) = disconnect(&a.rt, &store, "mail", "default").await else {
        panic!("a file that is not cleared is no success");
    };
    assert_eq!(left, BTreeSet::from(["alpha".to_owned()]));
    for route in &routes {
        assert_eq!(status(route).await, StatusCode::FORBIDDEN);
    }
    let saved = |id| a.rt.store.get_by_id(id).unwrap().unwrap();
    assert!(saved(alpha).active);
    let cleared = saved(other.grant_id);
    assert!(!cleared.active && cleared.tokens.access_token.is_empty());

    a.rt.store.set_write_hook(None);
    let refused = soon(a.finish_sign_in(&begun)).await.unwrap().unwrap_err();
    assert_eq!(refused.code, "account_conflict");

    let Ok(again) = disconnect(&a.rt, &store, "mail", "default").await else {
        panic!("the repeat clears the file");
    };
    let ended = again["ended"].as_array().unwrap();
    assert_eq!(ended.len(), 2, "{again}");
    // The repeat joins the ending the first call began.
    let id = json!(cleared.ended.unwrap().id);
    assert!(ended.iter().all(|one| one["id"] == id), "{again}");
    let cleared = saved(alpha);
    assert!(!cleared.active && cleared.tokens.refresh_token.is_none());
    a.end();
}

#[tokio::test]
async fn an_ending_leaves_the_list_after_a_new_sign_in_or_thirty_days() {
    const DAY: i64 = 24 * 60 * 60;
    let a = Account::start().await;
    let mut grant = a.record.clone();
    grant.active = false;
    grant.ended = Some(ending::Ended {
        id: uuid::Uuid::new_v4(),
        at: 1_000,
        access_expires_at: None,
    });
    let listed = |signed_in: &[GrantKey], now| ending::listed([&grant], signed_in, now).len();
    assert_eq!(listed(&[], 1_000 + 30 * DAY - 1), 1);
    assert_eq!(listed(&[], 1_000 + 30 * DAY), 0);

    let mut again = grant.key.clone();
    again.registration = Some(uuid::Uuid::new_v4());
    assert_eq!(listed(std::slice::from_ref(&again), 1_000), 0);
    let others = ["agent", "route", "account"].map(|part| {
        let mut other = again.clone();
        match part {
            "agent" => other.agent = "beta".into(),
            "route" => other.route = "calendar".into(),
            _ => other.account = "work".into(),
        }
        other
    });
    assert_eq!(listed(&others, 1_000), 1);
    a.end();
}
