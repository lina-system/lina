//! CORS for one origin on the talk route, the events ticket and the events socket.

use axum::extract::{Request, State};
use axum::http::{HeaderValue, Method, StatusCode, header};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};

/// One browser origin, stored as the `Origin` header it sends.
#[derive(Clone)]
pub struct Origin(HeaderValue);

impl Origin {
    /// `http` or `https`, an ASCII host, and a port only when it is not the default. The text must
    /// be the origin the browser sends, so a path, a query, a fragment, userinfo, a trailing slash,
    /// a Unicode host or `*` is none.
    pub fn parse(text: &str) -> Option<Self> {
        let url = url::Url::parse(text).ok()?;
        if url.scheme() != "http" && url.scheme() != "https" {
            return None;
        }
        // The Origin header is the ASCII serialization, punycode included.
        let origin = url.origin().ascii_serialization();
        if origin != text {
            return None;
        }
        HeaderValue::from_str(&origin).ok().map(Self)
    }
}

/// The paths a browser calls. The nest has already stripped `/api/lina`.
fn covers(path: &str) -> bool {
    matches!(path, "/events" | "/events/ticket") || talk(path)
}

/// `/agents/{one segment}/talk` and `/agents/{one segment}/talk/stop`.
fn talk(path: &str) -> bool {
    let Some(rest) = path.strip_prefix("/agents/") else {
        return false;
    };
    let mut parts = rest.split('/');
    match (parts.next(), parts.next(), parts.next(), parts.next()) {
        (Some(agent), Some("talk"), None, None) if !agent.is_empty() => true,
        (Some(agent), Some("talk"), Some("stop"), None) if !agent.is_empty() => true,
        _ => false,
    }
}

pub(super) async fn layer(State(origin): State<Origin>, request: Request, next: Next) -> Response {
    if !covers(request.uri().path()) {
        return next.run(request).await;
    }
    let matched = request
        .headers()
        .get(header::ORIGIN)
        .is_some_and(|sent| sent.as_bytes() == origin.0.as_bytes());
    if !matched {
        return next.run(request).await;
    }
    if request.method() == Method::OPTIONS {
        // The token gate must not see a preflight. A real request still goes through that gate.
        return preflight(&origin);
    }
    let mut response = next.run(request).await;
    set_origin(&mut response, &origin);
    response
}

fn preflight(origin: &Origin) -> Response {
    let mut response = StatusCode::NO_CONTENT.into_response();
    set_origin(&mut response, origin);
    let headers = response.headers_mut();
    headers.insert(
        header::ACCESS_CONTROL_ALLOW_METHODS,
        HeaderValue::from_static("GET, POST, OPTIONS"),
    );
    headers.insert(
        header::ACCESS_CONTROL_ALLOW_HEADERS,
        HeaderValue::from_static("content-type, x-hermes-session-token"),
    );
    response
}

fn set_origin(response: &mut Response, origin: &Origin) {
    let headers = response.headers_mut();
    headers.insert(header::ACCESS_CONTROL_ALLOW_ORIGIN, origin.0.clone());
    headers.insert(header::VARY, HeaderValue::from_static("Origin"));
}
