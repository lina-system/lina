//! Channel source notices go to the person's LINA agent.

use chrono::{DateTime, Utc};

use crate::channels::notice;
use crate::goals::cards;
use crate::store::{self, Store, StoreError};

/// Writes due channel notices for the agent that keeps the person's cards (no-op if unset so nothing is marked told).
pub async fn channel_notices(store: &Store, now: DateTime<Utc>) {
    if let Err(error) = write(store, now).await {
        store::report(&error);
    }
}

async fn write(store: &Store, now: DateTime<Utc>) -> Result<(), StoreError> {
    let Some(keeper) = store.shared(async |tx| cards::keeper(tx).await).await? else {
        return Ok(());
    };
    notice::write(store, &keeper, now).await
}
