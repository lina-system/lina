//! The person's information feed (`crate::memory::feed`).

mod preferences;

use std::sync::Arc;

use axum::Router;

use super::App;

pub(super) fn routes() -> Router<Arc<App>> {
    preferences::routes()
}
