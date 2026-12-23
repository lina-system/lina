//! Background work on what agents feel. It runs at start and when a turn ends, never on the reply path.

use crate::application::display_rule::{self, Reading};
use crate::services::Services;
use crate::store::{self, StoreError};
use crate::world::agent;

pub async fn run(services: &Services) {
    loop {
        if let Err(error) = pass(services).await {
            store::report(&error);
        }
        services.inner_life.notified().await;
    }
}

async fn pass(services: &Services) -> Result<(), StoreError> {
    let agents = services
        .store
        .shared(async |tx| agent::with_model(tx).await)
        .await?;
    for agent in &agents {
        if let Reading::Refused(reason) =
            display_rule::read(&services.store, &services.model, agent).await?
        {
            eprintln!(
                "lina-core: the display rule of agent {} was not read: {reason}",
                agent.as_str()
            );
        }
    }
    Ok(())
}
