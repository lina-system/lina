use std::time::Duration;

use reqwest::{Method, Response};
use serde_json::Value;
use tokio::time::timeout;
use tokio_tungstenite::connect_async;
use tokio_tungstenite::tungstenite::client::IntoClientRequest as _;
use tokio_tungstenite::tungstenite::http::HeaderValue;

use crate::magpie::Magpie;
use crate::server::{Core, TOKEN};
use crate::{api_req, api_url, db_init, support};

const GLASSES: &str = "http://glasses.invalid";
const OTHER: &str = "http://other.invalid";
const PUNY: &str = "http://xn--bcher-kva.invalid";

fn hdr<'a>(r: &'a Response, name: &str) -> &'a str {
    r.headers().get(name).unwrap().to_str().unwrap()
}

struct Cors {
    _db: support::Database,
    _m: Magpie,
    core: Core,
}
impl Cors {
    fn start(name: &str, origin: Option<&str>) -> Self {
        let db = db_init(name, &["alpha"]);
        let m = Magpie::start(Vec::new());
        let core = match origin {
            Some(o) => Core::start_with_args(&db, &m, &["--cors-origin", o]),
            None => Core::start(&db, &m),
        };
        Self {
            _db: db,
            _m: m,
            core,
        }
    }
    async fn opts(&self, p: &str, orig: &str, m: &str, hdrs: bool) -> Response {
        let mut r = api_req(Method::OPTIONS, &self.core, p, None, None)
            .header("origin", orig)
            .header("access-control-request-method", m);
        if hdrs {
            r = r.header(
                "access-control-request-headers",
                "content-type, x-lina-token, x-lina-client",
            );
        }
        r.send().await.unwrap()
    }
    async fn get(&self, tok: Option<&str>, orig: &str) -> Response {
        api_req(Method::GET, &self.core, "/agents/alpha/talk", tok, None)
            .header("origin", orig)
            .send()
            .await
            .unwrap()
    }
}

fn check_origin(r: &Response, st: u16, origin: &str) {
    eq! { (r.status().as_u16(), hdr(r, "access-control-allow-origin")), (st, origin) };
}

#[tokio::test]
async fn a_matching_origin_is_answered_on_talk_and_the_socket() {
    let c = Cors::start("cors_match", Some(GLASSES));
    let opts = c.opts("/agents/alpha/talk", GLASSES, "POST", true).await;
    check_origin(&opts, 204, GLASSES);
    eq! { hdr(&opts, "access-control-allow-methods"), "GET, POST, OPTIONS" };
    eq! { hdr(&opts, "access-control-allow-headers"), "content-type, x-lina-token, x-lina-client" };
    eq! { hdr(&opts, "vary"), "Origin" };
    check_origin(&c.get(Some(TOKEN), GLASSES).await, 200, GLASSES);
    check_origin(
        &c.opts("/events", GLASSES, "GET", false).await,
        204,
        GLASSES,
    );
    let ws = format!(
        "ws{}",
        api_url(&c.core, "/events").strip_prefix("http").unwrap()
    );
    let mut req = ws.into_client_request().unwrap();
    req.headers_mut()
        .insert("origin", HeaderValue::from_static(GLASSES));
    req.headers_mut()
        .insert("x-lina-token", HeaderValue::from_static(TOKEN));
    let (_sock, resp) = timeout(Duration::from_secs(10), connect_async(req))
        .await
        .expect("no handshake")
        .unwrap();
    eq! { resp.headers().get("access-control-allow-origin").unwrap().to_str().unwrap(), GLASSES };
}

#[tokio::test]
async fn a_punycode_origin_is_the_one_the_browser_sends() {
    check_origin(
        &Cors::start("cors_puny", Some(PUNY))
            .opts("/agents/alpha/talk", PUNY, "POST", false)
            .await,
        204,
        PUNY,
    );
}

#[tokio::test]
async fn a_matching_get_without_a_token_is_unauthorized() {
    let r = Cors::start("cors_unauthorized", Some(GLASSES))
        .get(None, GLASSES)
        .await;
    check_origin(&r, 401, GLASSES);
    eq! { r.json::<Value>().await.unwrap()["error"]["code"], "unauthorized" };
}

#[tokio::test]
async fn the_app_token_under_the_header_s_earlier_name_is_unauthorized() {
    let c = Cors::start("cors_earlier_header", Some(GLASSES));
    let r = api_req(Method::GET, &c.core, "/agents/alpha/talk", None, None)
        .header("x-hermes-session-token", TOKEN)
        .send()
        .await
        .unwrap();
    eq! { r.status().as_u16(), 401 };
    eq! { c.get(Some(TOKEN), GLASSES).await.status().as_u16(), 200 };
}

#[tokio::test]
async fn unset_flag_or_other_origin_sends_no_cors_header() {
    for (db, flag, req) in [
        ("cors_unset", None, GLASSES),
        ("cors_other", Some(GLASSES), OTHER),
    ] {
        let c = Cors::start(db, flag);
        ok! { c.opts("/agents/alpha/talk", req, "POST", true).await.headers().get("access-control-allow-origin").is_none() };
        ok! { c.get(Some(TOKEN), req).await.headers().get("access-control-allow-origin").is_none() };
    }
}
