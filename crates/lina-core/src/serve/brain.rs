//! The pass that keeps the brain's index at the head of the brain repository (crate::brain): a task of its own, so
//! nothing of the index runs on a turn or in the refine loop.

use std::sync::Arc;

use super::App;
use super::runner::TICK;
use crate::brain;

/// Indexes the brain repository at once and then every TICK, so a pass that failed is tried again.
pub(super) async fn indexing(app: Arc<App>) {
    let forge = app.forge.as_ref().expect("the core indexes only a forge");
    let mut interval = tokio::time::interval(TICK);
    loop {
        interval.tick().await;
        brain::sync(&app.services.store, forge).await;
    }
}
