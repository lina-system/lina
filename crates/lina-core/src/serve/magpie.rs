//! The reads of magpie: the models it lists, the quota of its accounts, the usage it counted, and the work settings'
//! model check. Each reads magpie when asked, keeps nothing, and answers with an ETag. A magpie that cannot be read
//! is a 200 whose values are null and whose `errors` name it: unknown is never 0 or an empty list.

mod quota;
mod settings;
mod usage;

use std::sync::Arc;

use axum::Router;
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode, Uri};
use axum::response::Response;
use axum::routing::get;
use serde_json::{Value, json};
use sha2::{Digest as _, Sha256};

use super::view::{stamped, tagged};
use super::{App, Refusal, query};
use crate::model::ModelError;

use settings::models;

pub(super) fn routes() -> Router<Arc<App>> {
    Router::new()
        .route("/models/state", get(models_state))
        .route("/quota", get(quota))
        .route("/usage", get(usage))
        .route("/work/settings/models", get(models))
}

fn invalid_range() -> Refusal {
    Refusal::new(
        StatusCode::BAD_REQUEST,
        "invalid_range",
        "range must be today, 7d or 30d",
    )
}

/// What `route` answers, an object, or the sentence saying why it cannot be read.
async fn fetch(app: &App, route: &str) -> Result<Value, String> {
    let data = app
        .services
        .model
        .read(route)
        .await
        .map_err(ModelError::into_message)?;
    if data.is_object() {
        Ok(data)
    } else {
        let path = route.split('?').next().unwrap_or(route);
        Err(format!("magpie GET {path}: answered no object"))
    }
}

/// The contract's `errors` for a magpie that could not be read.
fn unread(message: String) -> Value {
    json!([{"source": "magpie", "message": message}])
}

/// The object elements of the array under `name`.
fn rows<'a>(data: &'a Value, name: &str) -> impl Iterator<Item = &'a Value> {
    data[name]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|row| row.is_object())
}

/// The string under `field` when it holds any character.
fn text<'a>(row: &'a Value, field: &str) -> Option<&'a str> {
    row[field].as_str().filter(|text| !text.is_empty())
}

/// A hash that stands for a name that may be an address, so the address never leaves the host.
fn digest(text: &str) -> String {
    let mut hash = format!("{:x}", Sha256::digest(text.as_bytes()));
    hash.truncate(12);
    hash
}

/// The ids `/models` lists, each as magpie names it: `<provider>/<model>`.
fn listed(data: &Value) -> Vec<&str> {
    rows(data, "data")
        .filter_map(|model| text(model, "id"))
        .collect()
}

async fn models_state(State(app): State<Arc<App>>, headers: HeaderMap) -> Response {
    let fields = match fetch(&app, "/models").await {
        Ok(data) => {
            let models: Vec<Value> = listed(&data)
                .into_iter()
                .map(|id| {
                    let provider = id.split_once('/').map(|(provider, _)| provider);
                    json!({"provider": provider.filter(|provider| !provider.is_empty()), "model": id})
                })
                .collect();
            json!({"enabled": models.len(), "disabled": 0, "enabledModels": models, "errors": []})
        }
        Err(message) => json!({
            "enabled": null, "disabled": null, "enabledModels": null, "errors": unread(message),
        }),
    };
    tagged(&headers, &stamped(fields))
}

async fn quota(State(app): State<Arc<App>>, headers: HeaderMap) -> Response {
    let fields = match fetch(&app, "/magpie/quotas?kept=1").await {
        Ok(data) => quota::view(&data),
        Err(message) => json!({"quota": null, "missing": null, "errors": unread(message)}),
    };
    tagged(&headers, &stamped(fields))
}

async fn usage(
    State(app): State<Arc<App>>,
    uri: Uri,
    headers: HeaderMap,
) -> Result<Response, Refusal> {
    let range = query(&uri, "range").unwrap_or_else(|| "today".to_owned());
    if !["today", "7d", "30d"].contains(&range.as_str()) {
        return Err(invalid_range());
    }
    let fields = match fetch(&app, &format!("/magpie/usage?period={range}")).await {
        Ok(data) => usage::view(&data, &range),
        Err(message) => usage::unknown(&range, message),
    };
    Ok(tagged(&headers, &stamped(fields)))
}
