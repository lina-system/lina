//! Background work on what agents feel. It runs at start, when a turn ends, after a refiner pass
//! and when an event comes due, never on the reply path.

use chrono::{DateTime, Utc};

use crate::application::display_rule::{self, Reading};
use crate::application::inner_deriver::AppraisalConfig;
use crate::application::{inner_events, relationship_line};
use crate::services::Services;
use crate::store::{self, StoreError};
use crate::world::context::system_clock;
use crate::world::{agent, bonds};

pub async fn run(services: &Services) {
    loop {
        let due = match pass(services).await {
            Ok(due) => due,
            Err(error) => {
                store::report(&error);
                None
            }
        };
        let woken = services.inner_life.notified();
        match due {
            Some(due) => {
                let wait = (due - system_clock()()).to_std().unwrap_or_default();
                let _ = tokio::time::timeout(wait, woken).await;
            }
            None => woken.await,
        }
    }
}

/// Returns when the next event of any agent is due.
async fn pass(services: &Services) -> Result<Option<DateTime<Utc>>, StoreError> {
    let agents = services
        .store
        .shared(async |tx| agent::with_model(tx).await)
        .await?;
    let (store, model) = (&services.store, &services.model);
    let mut due = None;
    for agent in &agents {
        let config = AppraisalConfig::default();
        match inner_events::pass(store, model, agent, system_clock()(), config).await {
            Ok(next) => due = due.into_iter().chain(next).min(),
            Err(error) => eprintln!(
                "lina-core: the events of agent {} wait for the next pass: {error}",
                agent.as_str()
            ),
        }
    }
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
    Ok(due)
}
