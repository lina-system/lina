//! The owner has the provider revoke the old access of an ended sign-in.

use super::ending::{Check, Ended, Outcome, Revocation, Revoked};
use super::turns::{Account, ask, soon};
use super::*;
use crate::services::mcp::{NotEnded, disconnect, ended, revoke};
use crate::store::Store;
use futures_util::future::join;
use std::{net::SocketAddr, pin::Pin};
use uuid::Uuid;

/// What a revocation of `token` sends for `client`, which has no secret.
fn sent(token: &str, client: &str) -> String {
    format!("token={token}&token_type_hint=refresh_token&client_id={client}")
}

/// Changes the servers in `mcp.json`.
fn configure(a: &Account, change: impl FnOnce(&mut Value)) {
    let path = a.home.join("mcp.json");
    let mut file: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    change(&mut file["mcpServers"]);
    fs::write(path, file.to_string()).unwrap();
}

/// An account whose provider offers a revocation. It is signed in with `access`, which the server refuses if it is
/// `first-access`.
async fn account(access: &str) -> Account {
    let mut a = Account::start().await;
    let endpoint = a.record.token_endpoint.as_ref().unwrap();
    let endpoint = endpoint.replace("/token", "/revoke");
    configure(&a, |servers| {
        servers["mail"]["oauth"]["revocation_endpoint"] = json!(endpoint);
    });
    a.record.revocation_endpoint = Some(endpoint);
    a.record.tokens.access_token = access.into();
    a.record.tokens.expires_at = (access != "first-access").then_some(i64::MAX);
    a.rt.store.commit(&a.record).unwrap();
    a
}

/// Signs the account out, waits for the check that follows and returns the ending.
async fn sign_out(a: &Account) -> Uuid {
    assert!(a.rt.proxy.revoke_grant(a.record.grant_id).await.unwrap());
    soon(a.rt.proxy.checked.notified()).await;
    a.stored().ended.unwrap().id
}

/// The rows of a revocation that was not refused.
async fn revoked(a: &Account, id: Uuid) -> Vec<Value> {
    let Ok(answer) = soon(revoke(&a.rt, id)).await else {
        panic!("the revocation is not refused");
    };
    answer["ended"].as_array().unwrap().clone()
}

async fn refused_as_signed_in_again(a: &Account, id: Uuid) -> bool {
    matches!(soon(revoke(&a.rt, id)).await, Err(NotEnded::SignedInAgain))
}

/// Signs in to the account of `record` with tokens of their own, as the same client.
async fn sign_in_again(a: &Account, record: &GrantRecord) {
    let stored = a.rt.store.get_by_id(record.grant_id).unwrap();
    let previous = stored.map_or(0, |grant| grant.generation);
    let mut again = record.clone();
    again.sign_in = Some(Uuid::new_v4());
    again.generation = previous + 1;
    again.tokens.access_token = "again-access".into();
    again.tokens.refresh_token = Some("again-token".into());
    a.rt.proxy.publish(again, previous).await.unwrap();
}

#[tokio::test]
async fn a_late_refresh_is_not_published_and_is_what_the_provider_is_asked_to_revoke() {
    let a = account("first-access").await;
    let route = a.route().await.unwrap();
    let answering = a.provider.held.lock().await;
    let asking = ask(&route);
    soon(a.provider.reached.notified()).await;
    assert!(a.rt.proxy.revoke_grant(a.record.grant_id).await.unwrap());
    drop(answering);
    assert_eq!(soon(asking).await.unwrap()["error"]["code"], -32001);
    assert!(a.route().await.is_err());
    assert!(a.stored().tokens.access_token.is_empty());

    let id = a.stored().ended.unwrap().id;
    assert_eq!(revoked(&a, id).await[0]["revoke"]["outcome"], "taken");
    assert_eq!(a.provider.revoked(), [sent("refresh-token", "mail")]);
    a.end();
}

#[tokio::test]
async fn a_late_sign_in_is_revoked_with_its_own_client() {
    let mut a = account("working-access").await;
    a.record.client_secret = Some("first-secret".into());
    a.rt.store.commit(&a.record).unwrap();
    configure(&a, |servers| {
        servers["mail"]["oauth"]["client_id"] = json!("second");
    });
    let flow = a.begin_sign_in().await;
    let answering = a.provider.held.lock().await;
    let signing_in = a.finish_sign_in(&flow);
    soon(a.provider.reached.notified()).await;
    assert!(a.rt.proxy.revoke_grant(a.record.grant_id).await.unwrap());
    drop(answering);
    let late = soon(signing_in).await.unwrap().unwrap_err();
    assert_eq!(late.code, "grant_commit_failed");
    soon(a.rt.proxy.checked.notified()).await;
    assert_eq!(a.provider.last_used(), "Bearer working-access");

    let id = a.stored().ended.unwrap().id;
    *a.provider.server_fails.lock().unwrap() = Some(StatusCode::UNAUTHORIZED);
    let rows = revoked(&a, id).await;
    assert_eq!(rows[0]["revoke"]["outcome"], "taken");
    assert_eq!(rows[0]["remaining"], json!([]));
    let first = format!("{}&client_secret=first-secret", sent("first-token", "mail"));
    assert_eq!(
        a.provider.revoked(),
        [first, sent("sign-in-token", "second")]
    );
    assert_eq!(a.provider.last_used(), "Bearer working-access");
    a.end();
}

#[tokio::test]
async fn a_late_sign_in_opens_a_revoked_ending_again() {
    let a = account("working-access").await;
    let id = sign_out(&a).await;
    // The server still takes the old token, so the core goes on holding it for another check.
    let rows = revoked(&a, id).await;
    assert_eq!(rows[0]["remaining"], json!(["check", "at_provider"]));

    let flow = a.begin_sign_in().await;
    let answering = a.provider.held.lock().await;
    // The permit of the revocation above.
    soon(a.provider.reached.notified()).await;
    let signing_in = a.finish_sign_in(&flow);
    soon(a.provider.reached.notified()).await;
    assert!(a.rt.proxy.revoke_grant(a.record.grant_id).await.unwrap());
    drop(answering);
    assert!(soon(signing_in).await.unwrap().is_err());
    let Ok(rows) = ended(&a.rt, &[]) else {
        panic!("the list is readable");
    };
    assert_eq!(rows[0]["revoke"], Value::Null);
    assert_eq!(rows[0]["remaining"], json!(["revoke"]));

    assert_eq!(revoked(&a, id).await[0]["revoke"]["outcome"], "taken");
    assert_eq!(
        a.provider.revoked(),
        [sent("first-token", "mail"), sent("sign-in-token", "mail")]
    );
    a.end();
}

#[tokio::test]
async fn a_late_sign_in_can_be_revoked_only_at_an_address_of_its_own() {
    let a = account("working-access").await;
    sign_out(&a).await;
    let endpoint = a.record.revocation_endpoint.clone();
    for (endpoint, revocable) in [(None, false), (endpoint, true)] {
        let mut late = a.record.clone();
        late.sign_in = Some(Uuid::new_v4());
        late.revocation_endpoint = endpoint;
        let refused = a.rt.proxy.publish(late, a.record.generation).await;
        assert!(
            matches!(refused, Err(proxy::Unpublished::SignedOut { held }) if held == revocable),
            "{refused:?}"
        );
    }
    a.end();
}

#[tokio::test]
async fn a_failed_revocation_stays_open_and_a_repeat_finishes_it() {
    let a = account("working-access").await;
    let id = sign_out(&a).await;
    *a.provider.revocation_fails.lock().unwrap() = Some(StatusCode::SERVICE_UNAVAILABLE);
    let rows = revoked(&a, id).await;
    assert_eq!(rows[0]["revoke"]["outcome"], "failed");
    assert_eq!(rows[0]["check"]["outcome"], "accepted");
    assert_eq!(rows[0]["remaining"], json!(["revoke"]));

    *a.provider.revocation_fails.lock().unwrap() = None;
    *a.provider.server_fails.lock().unwrap() = Some(StatusCode::UNAUTHORIZED);
    let rows = revoked(&a, id).await;
    assert_eq!(rows[0]["revoke"]["outcome"], "taken");
    assert_eq!(rows[0]["check"]["outcome"], "refused");
    assert_eq!(rows[0]["remaining"], json!([]));

    // Nothing is held any more, and a repeat only shows the result.
    assert!(!a.rt.proxy.holds(id, a.record.grant_id));
    assert!(revoked(&a, id).await == rows);
    let request = sent("first-token", "mail");
    assert_eq!(a.provider.revoked(), [request.clone(), request]);
    a.end();
}

#[tokio::test]
async fn a_refused_revocation_is_not_repeated() {
    let a = account("working-access").await;
    let id = sign_out(&a).await;
    *a.provider.revocation_fails.lock().unwrap() = Some(StatusCode::BAD_REQUEST);
    for _ in 0..2 {
        let rows = revoked(&a, id).await;
        assert_eq!(rows[0]["revoke"]["outcome"], "refused");
        assert_eq!(rows[0]["remaining"], json!(["at_provider"]));
    }
    assert_eq!(a.provider.revoked().len(), 1);
    a.end();
}

#[tokio::test]
async fn a_revocation_after_one_agent_signed_in_again_is_refused_and_sends_nothing() {
    let a = account("working-access").await;
    let mut beta = a.record.clone();
    beta.key.agent = "beta".into();
    beta.grant_id = a.rt.store.ensure_grant_id(&beta.key).unwrap();
    // No client in common, so only the ending links the two.
    beta.client_id = Some("beta".into());
    beta.tokens.refresh_token = Some("beta-token".into());
    a.rt.store.commit(&beta).unwrap();
    // The checks find out nothing, so the core goes on holding the old access.
    *a.provider.server_fails.lock().unwrap() = Some(StatusCode::SERVICE_UNAVAILABLE);
    let store = Store::unconnected();
    let end = async || {
        let done = soon(disconnect(&a.rt, &store, "mail", "default")).await;
        assert!(done.is_ok());
        a.stored().ended.unwrap().id
    };
    let id = end().await;
    sign_in_again(&a, &a.record).await;
    assert!(refused_as_signed_in_again(&a, id).await);
    let Ok(rows) = ended(&a.rt, &[]) else {
        panic!("the list is readable");
    };
    assert_eq!(rows[0]["agent"], "beta");
    assert_eq!(rows[0]["remaining"], json!(["check", "at_provider"]));
    assert!(a.provider.revoked().is_empty());

    // Once that sign-in is ended too, nothing is left to protect.
    assert_eq!(end().await, id);
    assert_eq!(revoked(&a, id).await.len(), 2);
    let mut asked = a.provider.revoked();
    asked.sort();
    assert_eq!(
        asked,
        [sent("again-token", "mail"), sent("beta-token", "beta")]
    );
    a.end();
}

#[tokio::test]
async fn a_revocation_is_refused_after_another_sign_in_of_the_same_client() {
    let a = account("working-access").await;
    configure(&a, |servers| servers["calendar"] = servers["mail"].clone());
    let id = sign_out(&a).await;
    let mut calendar = a.record.clone();
    calendar.key.route = "calendar".into();
    calendar.grant_id = a.rt.store.ensure_grant_id(&calendar.key).unwrap();
    sign_in_again(&a, &calendar).await;
    assert!(refused_as_signed_in_again(&a, id).await);
    assert!(a.provider.revoked().is_empty());
    a.end();

    // The only account of the ending: no file names the ending any more.
    let a = account("working-access").await;
    let id = sign_out(&a).await;
    sign_in_again(&a, &a.record).await;
    assert!(refused_as_signed_in_again(&a, id).await);
    assert!(a.provider.revoked().is_empty());
    a.end();
}

#[tokio::test]
async fn a_late_sign_in_of_a_client_that_is_signed_in_elsewhere_is_not_revoked() {
    let a = account("working-access").await;
    configure(&a, |servers| {
        servers["mail"]["oauth"]["client_id"] = json!("second");
    });
    let flow = a.begin_sign_in().await;
    let answering = a.provider.held.lock().await;
    let signing_in = a.finish_sign_in(&flow);
    soon(a.provider.reached.notified()).await;
    // The check finds out nothing, so the core goes on holding the old access.
    *a.provider.server_fails.lock().unwrap() = Some(StatusCode::SERVICE_UNAVAILABLE);
    assert!(a.rt.proxy.revoke_grant(a.record.grant_id).await.unwrap());
    let id = a.stored().ended.unwrap().id;

    let mut beta = a.record.clone();
    beta.key.agent = "beta".into();
    beta.grant_id = a.rt.store.ensure_grant_id(&beta.key).unwrap();
    beta.client_id = Some("second".into());
    sign_in_again(&a, &beta).await;
    // Until the late tokens come, the ending has nothing in common with that sign-in.
    assert!(!a.rt.proxy.made_again(id));
    drop(answering);
    assert!(soon(signing_in).await.unwrap().is_err());
    soon(a.rt.proxy.checked.notified()).await;
    assert!(refused_as_signed_in_again(&a, id).await);
    assert!(a.provider.revoked().is_empty());

    // Once that sign-in is ended too, nothing is left to protect.
    assert!(a.rt.proxy.revoke_grant(beta.grant_id).await.unwrap());
    soon(a.rt.proxy.checked.notified()).await;
    assert_eq!(revoked(&a, id).await[0]["revoke"]["outcome"], "taken");
    assert_eq!(
        a.provider.revoked(),
        [sent("first-token", "mail"), sent("sign-in-token", "second")]
    );
    a.end();
}

#[tokio::test]
async fn a_sign_in_between_two_requests_of_a_revocation_keeps_the_second_from_being_sent() {
    let a = account("working-access").await;
    configure(&a, |servers| {
        servers["mail"]["oauth"]["client_id"] = json!("second");
    });
    let flow = a.begin_sign_in().await;
    let answering = a.provider.held.lock().await;
    let signing_in = a.finish_sign_in(&flow);
    soon(a.provider.reached.notified()).await;
    // The check finds out nothing, so the core goes on holding the old access.
    *a.provider.server_fails.lock().unwrap() = Some(StatusCode::SERVICE_UNAVAILABLE);
    assert!(a.rt.proxy.revoke_grant(a.record.grant_id).await.unwrap());
    drop(answering);
    assert!(soon(signing_in).await.unwrap().is_err());
    soon(a.rt.proxy.checked.notified()).await;
    let id = a.stored().ended.unwrap().id;

    let mut beta = a.record.clone();
    beta.key.agent = "beta".into();
    beta.grant_id = a.rt.store.ensure_grant_id(&beta.key).unwrap();
    beta.client_id = Some("second".into());
    let answering = a.provider.held.lock().await;
    let meanwhile = async {
        soon(a.provider.reached.notified()).await;
        sign_in_again(&a, &beta).await;
        drop(answering);
    };
    let (rows, ()) = soon(join(revoked(&a, id), meanwhile)).await;
    assert_eq!(a.provider.revoked(), [sent("first-token", "mail")]);
    assert_eq!(rows[0]["revoke"]["outcome"], "failed");
    assert!(refused_as_signed_in_again(&a, id).await);
    a.end();
}

#[tokio::test]
async fn no_revocation_starts_after_the_ten_minutes() {
    let a = account("working-access").await;
    let flow = a.begin_sign_in().await;
    let answering = a.provider.held.lock().await;
    let signing_in = a.finish_sign_in(&flow);
    soon(a.provider.reached.notified()).await;
    assert!(a.rt.proxy.revoke_grant(a.record.grant_id).await.unwrap());
    drop(answering);
    assert!(soon(signing_in).await.unwrap().is_err());
    soon(a.rt.proxy.checked.notified()).await;
    let id = a.stored().ended.unwrap().id;

    // The time runs out while the provider answers for the first of the two sign-ins.
    let answering = a.provider.held.lock().await;
    let mut revoking = Box::pin(revoke(&a.rt, id));
    tokio::select! {
        _ = &mut revoking => panic!("the provider has not answered yet"),
        () = soon(a.provider.reached.notified()) => {}
    }
    tokio::time::pause();
    tokio::time::advance(std::time::Duration::from_secs(601)).await;
    tokio::time::resume();
    drop(answering);
    let Ok(answer) = soon(revoking).await else {
        panic!("the revocation is not refused");
    };
    assert_eq!(a.provider.revoked(), [sent("first-token", "mail")]);
    assert_eq!(answer["ended"][0]["revoke"]["outcome"], "failed");
    assert_eq!(answer["ended"][0]["remaining"], json!(["at_provider"]));
    a.end();
}

#[tokio::test]
async fn an_answer_about_a_replaced_copy_is_not_kept_for_the_new_one() {
    let a = account("working-access").await;
    let id = sign_out(&a).await;
    let answering = a.provider.held.lock().await;
    let meanwhile = async {
        a.provider.reached.notified().await;
        // What a sign-in leaves whose file is in place while the folder could not be synced.
        let mut new = a.record.clone();
        new.sign_in = Some(Uuid::new_v4());
        new.generation = 5;
        new.tokens.access_token = "new-access".into();
        new.tokens.refresh_token = Some("new-token".into());
        a.rt.store.commit(&new).unwrap();
        assert!(a.rt.proxy.revoke_grant(new.grant_id).await.unwrap());
        assert!(a.stored().ended.unwrap().id == id);
        drop(answering);
    };
    let (rows, ()) = soon(join(revoked(&a, id), meanwhile)).await;
    assert_eq!(rows[0]["revoke"], Value::Null);
    assert_eq!(rows[0]["remaining"], json!(["revoke"]));
    assert_eq!(revoked(&a, id).await[0]["revoke"]["outcome"], "taken");
    assert_eq!(
        a.provider.revoked(),
        [sent("first-token", "mail"), sent("new-token", "mail")]
    );
    a.end();
}

#[tokio::test]
async fn a_revocation_needs_an_address_and_the_old_access() {
    let a = Account::start().await;
    let id = sign_out(&a).await;
    assert!(matches!(
        soon(revoke(&a.rt, id)).await,
        Err(NotEnded::NotOffered)
    ));
    assert!(matches!(
        soon(revoke(&a.rt, Uuid::new_v4())).await,
        Err(NotEnded::UnknownEnding)
    ));
    a.end();

    let a = account("working-access").await;
    let id = sign_out(&a).await;
    tokio::time::pause();
    tokio::time::advance(std::time::Duration::from_secs(601)).await;
    tokio::time::resume();
    assert!(matches!(
        soon(revoke(&a.rt, id)).await,
        Err(NotEnded::AccessGone)
    ));
    assert!(a.provider.revoked().is_empty());
    a.end();
}

#[test]
fn remaining_is_empty_only_after_a_proved_revocation() {
    let left = |held,
                revocable,
                revoke: Option<(Revoked, bool)>,
                check: Option<(Outcome, Option<bool>)>| {
        let ended = Ended {
            id: Uuid::nil(),
            at: 0,
            access_expires_at: None,
            revoke: revoke.map(|(outcome, checked)| Revocation {
                at: 0,
                outcome,
                checked,
            }),
            check: check.map(|(outcome, expired)| Check {
                at: 0,
                outcome,
                why: None,
                expired,
            }),
        };
        ended.remaining(held, revocable).join(" ")
    };
    let refused = |expired| Some((Outcome::Refused, expired));
    let accepted = Some((Outcome::Accepted, None));
    let unchecked = Some((Outcome::Unchecked, None));
    // The times are all the same, as for a check in the same second. Only the flag says that it came after.
    let taken = Some((Revoked::Taken, true));
    let taken_unchecked = Some((Revoked::Taken, false));
    let failed = Some((Revoked::Failed, true));
    let final_refusal = Some((Revoked::Refused, true));
    for (held, revocable, revoke, check, steps) in [
        (true, true, None, None, "revoke check"),
        (true, true, None, refused(Some(false)), "revoke"),
        (true, true, None, accepted, "revoke"),
        (true, true, failed, unchecked, "revoke check"),
        (true, true, final_refusal, accepted, "at_provider"),
        (true, false, None, None, "check at_provider"),
        (true, false, failed, accepted, "at_provider"),
        (false, false, None, unchecked, "at_provider"),
        (true, true, taken, None, "check at_provider"),
        (true, true, taken, accepted, "check at_provider"),
        (false, false, taken, accepted, "at_provider"),
        (true, true, taken, refused(None), "at_provider"),
        (true, true, taken, refused(Some(true)), "at_provider"),
        (true, true, taken, refused(Some(false)), ""),
        (false, false, taken, refused(Some(false)), ""),
        (
            true,
            true,
            taken_unchecked,
            refused(Some(false)),
            "at_provider",
        ),
        (
            false,
            false,
            taken_unchecked,
            refused(Some(false)),
            "at_provider",
        ),
        (false, false, None, refused(Some(false)), "at_provider"),
    ] {
        assert_eq!(left(held, revocable, revoke, check), steps);
    }
}

struct Public;

impl DnsResolver for Public {
    fn resolve<'a>(
        &'a self,
        _host: &'a str,
        _port: u16,
    ) -> Pin<Box<dyn Future<Output = Result<Vec<SocketAddr>, String>> + Send + 'a>> {
        Box::pin(async { Ok(vec!["93.184.215.14:443".parse().unwrap()]) })
    }
}

#[tokio::test]
async fn an_unsafe_revocation_address_counts_as_not_offered() {
    let url = "https://mcp.example.com/v1";
    let good = "https://login.example.com/revoke";
    let offered = async |value: Value| relay::offered_revocation(url, &value, &Public).await;
    assert_eq!(offered(json!(good)).await.as_deref(), Some(good));
    let home = std::env::temp_dir().join(Uuid::new_v4().to_string());
    fs::create_dir_all(&home).unwrap();
    let rt = McpOAuthRuntime::new(home.clone());
    let relay = OAuthRelay::with_resolver(rt.store, rt.proxy, Arc::new(Public));
    for unsafe_or_wrong in [
        json!("https://127.0.0.1/revoke"),
        json!("http://login.example.com/revoke"),
        json!("https://login.example.com/revoke?token=sample"),
        json!("revoke"),
        json!(7),
        json!({"url": good}),
        Value::Null,
    ] {
        assert_eq!(
            offered(unsafe_or_wrong.clone()).await,
            None,
            "{unsafe_or_wrong}"
        );
        // The sign-in works all the same.
        let mail = json!({"url":url, "auth":"oauth", "oauth":{
            "authorization_endpoint":"https://login.example.com/authorize",
            "token_endpoint":"https://login.example.com/token",
            "revocation_endpoint":unsafe_or_wrong, "client_id":"mail"
        }});
        let file = json!({"mcpServers":{"mail":mail}}).to_string();
        fs::write(home.join("mcp.json"), file).unwrap();
        let request = serde_json::from_value(json!({"agent":"alpha","route":"mail"})).unwrap();
        assert!(relay.start("owner", request).await.is_ok());
    }
    fs::remove_dir_all(home).unwrap();
}

#[test]
fn a_card_and_a_grant_from_before_the_revocation_still_read_and_match() {
    let card = json!({
        "route":"mail", "account":"default", "url":"https://mcp.example.com/v1", "scopes":[], "costs":null,
        "oauth":{
            "authorization_endpoint":"https://login.example.com/authorize",
            "token_endpoint":"https://login.example.com/token",
            "registration_endpoint":"https://login.example.com/register"
        }
    });
    // The approval is found by comparing the whole card.
    let read: registration::Registration = serde_json::from_value(card.clone()).unwrap();
    assert_eq!(json!(read), card);

    let grant = json!({
        "grant_id":Uuid::nil(), "key":{"agent":"alpha", "route":"mail", "account":"default"},
        "upstream_url":"https://mcp.example.com/v1", "generation":2, "tokens":{"access_token":""},
        "active":false, "ended":{"id":Uuid::nil(), "at":1}
    });
    let read: GrantRecord = serde_json::from_value(grant.clone()).unwrap();
    assert_eq!(json!(read), grant);
}
