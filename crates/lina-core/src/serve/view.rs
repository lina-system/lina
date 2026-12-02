//! The answer of a read whose contract declares an ETag. The tag leaves out the view's top-level `at`, the time of the
//! read, so a view that reads again on every event gets a 304 while nothing it shows changed.

use std::hash::{DefaultHasher, Hash as _, Hasher as _};
use std::time::{SystemTime, UNIX_EPOCH};

use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};
use serde_json::{Value, json};

/// The contract's `version` of every view.
pub(super) const VERSION: u32 = 1;

/// Seconds since the epoch, as the views' `at`.
pub(super) fn now() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs_f64()
}

/// `fields` with the view's `version` and `at` in front.
pub(super) fn stamped(fields: Value) -> Value {
    let mut view = json!({"version": VERSION, "at": now()});
    if let (Some(view), Value::Object(fields)) = (view.as_object_mut(), fields) {
        view.extend(fields);
    }
    view
}

/// The tag of `body` without its top-level `at`.
pub(super) fn etag(body: &Value) -> String {
    let mut tagged = body.clone();
    if let Some(fields) = tagged.as_object_mut() {
        fields.remove("at");
    }
    let mut hasher = DefaultHasher::new();
    tagged.to_string().hash(&mut hasher);
    format!("\"{:016x}\"", hasher.finish())
}

/// Whether the request already holds `etag`.
pub(super) fn holds(headers: &HeaderMap, etag: &str) -> bool {
    headers
        .get(header::IF_NONE_MATCH)
        .is_some_and(|held| held.as_bytes() == etag.as_bytes())
}

/// `body` as JSON with its ETag, or 304 with no body when the request already holds that ETag.
pub(super) fn tagged(headers: &HeaderMap, body: &Value) -> Response {
    let etag = etag(body);
    if holds(headers, &etag) {
        return (StatusCode::NOT_MODIFIED, [(header::ETAG, etag)]).into_response();
    }
    (
        [
            (header::CONTENT_TYPE, "application/json".to_owned()),
            (header::ETAG, etag),
        ],
        body.to_string(),
    )
        .into_response()
}
