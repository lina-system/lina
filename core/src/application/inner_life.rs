//! Background work on what agents feel. It runs at start, when a turn ends and after
//! a refiner pass, never on the reply path.

use std::collections::HashMap;

use crate::application::display_rule::{self, Reading};
use crate::application::relationship_line;
use crate::model::Magpie;
use crate::services::Services;
use crate::store::{self, AgentId, Store, StoreError};
use crate::world::context::system_clock;
use crate::world::{agent, bonds};

/// How often one input is asked in one process when each answer is refused.
const ASKS: u32 = 3;

/// The answers refused since the process started, by agent, model and digest of the input. A model that cannot answer
/// one input well is not asked it after every turn. No answer at all is not a refused one.
#[derive(Default)]
pub struct Refusals(HashMap<(String, String, String), u32>);

impl Refusals {
    pub(super) fn spent(&self, agent: &AgentId, model: &str, input: &str) -> bool {
        self.0
            .get(&Self::key(agent, model, input))
            .is_some_and(|refused| *refused >= ASKS)
    }

    pub(super) fn count(&mut self, agent: &AgentId, model: &str, input: &str) {
        *self.0.entry(Self::key(agent, model, input)).or_default() += 1;
    }

    fn key(agent: &AgentId, model: &str, input: &str) -> (String, String, String) {
        (
            agent.as_str().to_owned(),
            model.to_owned(),
            input.to_owned(),
        )
    }
}

pub(crate) async fn run(services: &Services) {
    let mut refusals = Refusals::default();
    loop {
        if let Err(error) = pass(&services.store, &services.model, &mut refusals).await {
            store::report(&error);
        }
        services.inner_life.notified().await;
    }
}

/// One round over every agent with a model. What fails for one agent is reported, and the others still get theirs.
pub async fn pass(
    store: &Store,
    model: &Magpie,
    refusals: &mut Refusals,
) -> Result<(), StoreError> {
    let agents = store.shared(async |tx| agent::with_model(tx).await).await?;
    for agent in &agents {
        let dropped = store
            .scoped(agent, async |tx| {
                bonds::drop_ended_phrases(tx, system_clock()()).await
            })
            .await;
        if let Err(error) = dropped {
            store::report(&error);
        }
        let made = [
            (
                "display rule",
                display_rule::read(store, model, agent, refusals).await,
            ),
            (
                "relationship line",
                relationship_line::write(store, model, agent, refusals).await,
            ),
        ];
        for (what, made) in made {
            match made {
                Ok(Reading::Refused(reason)) => eprintln!(
                    "lina-core: agent {} keeps no new {what}: {reason}",
                    agent.as_str()
                ),
                Ok(Reading::NotDue | Reading::Stored) => {}
                Err(error) => store::report(&error),
            }
        }
    }
    Ok(())
}
