// SPDX-License-Identifier: LicenseRef-LINA-Module-1.1
//! Background work on what agents feel. It runs at start, when a turn ends and after
//! a refiner pass, never on the reply path.

use std::collections::HashMap;

use crate::application::display_rule::{self, Reading};
use crate::application::relationship_line;
use crate::application::self_refiner::Stated;
use crate::model::Magpie;
use crate::services::Services;
use crate::store::{self, AgentId, Store, StoreError};
use crate::world::agent;

/// How often one input is asked in one process when each answer is refused.
const ASKS: u32 = 3;

/// The answers refused since the process started, by agent, model and digest of the input. A model that cannot answer
/// one input well is not asked it after every turn. No answer at all is not a refused one. Beside them stands what each
/// agent's persona states outright, so that a changed rule alone does not ask for it again.
#[derive(Default)]
pub struct Refusals {
    refused: HashMap<(String, String, String), u32>,
    stated: HashMap<String, (String, Stated)>,
}

impl Refusals {
    pub(super) fn spent(&self, agent: &AgentId, model: &str, input: &str) -> bool {
        self.refused
            .get(&Self::key(agent, model, input))
            .is_some_and(|refused| *refused >= ASKS)
    }

    pub(super) fn count(&mut self, agent: &AgentId, model: &str, input: &str) {
        *self
            .refused
            .entry(Self::key(agent, model, input))
            .or_default() += 1;
    }

    pub(super) fn stated(&self, agent: &AgentId, persona: &str) -> Option<Stated> {
        let (asked, stated) = self.stated.get(agent.as_str())?;
        (asked == persona).then(|| stated.clone())
    }

    pub(super) fn keep_stated(&mut self, agent: &AgentId, persona: &str, stated: Stated) {
        self.stated
            .insert(agent.as_str().to_owned(), (persona.to_owned(), stated));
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
