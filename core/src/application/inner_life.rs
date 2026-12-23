//! Background work on what agents feel. It runs at start, when a turn ends and after
//! a refiner pass, never on the reply path.

use crate::application::display_rule::{self, Reading};
use crate::application::relationship_line;
use crate::services::Services;
use crate::store::{self, StoreError};
use crate::world::context::system_clock;
use crate::world::{agent, bonds};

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
    let (store, model) = (&services.store, &services.model);
    for agent in &agents {
        store
            .scoped(agent, async |tx| {
                bonds::drop_ended_phrases(tx, system_clock()()).await
            })
            .await?;
        let made = [
            (
                "display rule",
                display_rule::read(store, model, agent).await?,
            ),
            (
                "relationship line",
                relationship_line::write(store, model, agent).await?,
            ),
        ];
        for (what, made) in made {
            if let Reading::Refused(reason) = made {
                eprintln!(
                    "lina-core: agent {} keeps no new {what}: {reason}",
                    agent.as_str()
                );
            }
        }
    }
    Ok(())
}
