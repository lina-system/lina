//! The official scenarios of this release (`crate::scenarios`), read only: a definition changes with the release alone,
//! so there is no route that writes one.

use std::sync::Arc;

use axum::extract::Path;
use axum::http::StatusCode;
use axum::routing::get;
use axum::{Json, Router};
use serde_json::{Value, json};

use super::{App, JsonRes, Refusal};
use crate::scenarios::{self, Catalog, Missing};

pub(super) fn routes() -> Router<Arc<App>> {
    Router::new()
        .route("/scenarios", get(list))
        .route("/scenarios/{id}", get(detail))
}

/// `field` with the release and the catalog's digest, by which a reader tells answers of two releases apart.
fn of_release(catalog: &Catalog, field: &str, value: Value) -> Json<Value> {
    Json(json!({"release": crate::VERSION, "digest": catalog.digest(), field: value}))
}

async fn list() -> Json<Value> {
    let catalog = scenarios::catalog();
    of_release(catalog, "scenarios", json!(catalog.scenarios()))
}

async fn detail(Path(id): Path<String>) -> JsonRes {
    found(scenarios::catalog(), &id)
}

fn found(catalog: &Catalog, id: &str) -> JsonRes {
    match catalog.find(id) {
        Ok(scenario) => Ok(of_release(catalog, "scenario", json!(scenario))),
        Err(Missing::Retired) => Err(Refusal::new(
            StatusCode::GONE,
            "retired_scenario",
            "this release no longer offers this scenario",
        )),
        Err(Missing::Unknown) => Err(Refusal::not_found(
            "unknown_scenario",
            "no official scenario has this id",
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_retired_id_and_an_unknown_one_are_answered_apart() {
        let catalog = Catalog::parse(&[], "old").unwrap();
        let refused = |id: &str| {
            let refusal = found(&catalog, id).unwrap_err();
            (refusal.status, refusal.code)
        };
        assert_eq!(refused("old"), (StatusCode::GONE, "retired_scenario"));
        assert_eq!(
            refused("never"),
            (StatusCode::NOT_FOUND, "unknown_scenario")
        );
    }
}
