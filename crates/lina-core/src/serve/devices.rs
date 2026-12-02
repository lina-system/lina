//! What the owner asks of a work machine: a restart of one of its services or a sign-in of one of its runners.

use std::sync::Arc;

use axum::Router;

use super::App;

pub(super) fn routes() -> Router<Arc<App>> {
    Router::new()
}
