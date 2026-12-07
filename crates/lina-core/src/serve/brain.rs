//! The pass that keeps the brain's index at the head of the brain repository (crate::brain): a task of its own, so
//! nothing of the index runs on a turn or in the refine loop.

use std::sync::Arc;

use super::App;
use super::runner::TICK;
use crate::brain;
use crate::store;

/// Indexes the brain repository at once and then every TICK, so a pass that failed is tried again. A failure is
/// reported when it is not the one before it: a forge with no brain repository fails every pass the same way.
pub(super) async fn indexing(app: Arc<App>) {
    let forge = app
        .services
        .forge
        .as_deref()
        .expect("the core indexes only a forge");
    let mut interval = tokio::time::interval(TICK);
    let mut failed = None;
    loop {
        interval.tick().await;
        let failure = brain::sync(&app.services.store, forge)
            .await
            .err()
            .map(|error| store::detail(&error));
        if let Some(failure) = failure.as_ref().filter(|_| failure != failed) {
            eprintln!("lina-core: the brain's index: {failure}");
        }
        failed = failure;
    }
}
