// SPDX-License-Identifier: LicenseRef-LINA-Module-1.1
//! The self refiner (lina#96): what an agent comes to like and where it spends its time, read each night from its own
//! episodes. One tool-free call finds reactions and what the person says about them; a second checks each finding;
//! code decides what each may count as, and World's adoption gate decides the rest. It runs only for an agent the owner
//! turned it on for (docs/core/world.md).

mod episodes;
mod persona;

pub(super) use persona::{Stated, Values, stated};

use tokio::sync::Notify;

use crate::memory::refine::{self, Night};
use crate::model::{Cause, Magpie, ModelError, Purpose};
use crate::services::Services;
use crate::store::{self, AgentId};
use crate::world::agent;

const UNREADABLE: &str = "the answer could not be read";

/// Reads once for each nightly wake. It is a task of its own, so a night of it never holds up the refine loop.
pub(crate) async fn run(services: &Services, night: &Notify) {
    loop {
        night.notified().await;
        pass(services).await;
    }
}

async fn pass(services: &Services) {
    let agents = services
        .store
        .shared(async |tx| agent::with_model(tx).await)
        .await
        .unwrap_or_else(|error| {
            store::report(&error);
            Vec::new()
        });
    let mut read = Vec::new();
    for agent in &agents {
        match services
            .store
            .scoped(agent, async |tx| agent::self_refining(tx).await)
            .await
        {
            Ok(true) => {}
            Ok(false) => continue,
            Err(error) => {
                store::report(&error);
                continue;
            }
        }
        // Each agent has a night's budget of its own, so one with much to read never starves the next.
        let night = Night::default();
        refine::drain(services, agent, &persona::Persona { night: &night }).await;
        refine::drain(
            services,
            agent,
            &episodes::Episodes {
                night: &night,
                store: &services.store,
            },
        )
        .await;
        read.push(format!("{} {night}", agent.as_str()));
    }
    let read = if read.is_empty() {
        "on for no agent".to_owned()
    } else {
        read.join("; ")
    };
    eprintln!("lina-core: the self refiner ended: {read}");
}

/// What a call came to.
enum Call {
    Text(String),
    /// The model never takes this text, for the reason given: the subject is passed over.
    Never(&'static str),
    /// Failed: the subject waits for a later night.
    Failed,
}

async fn ask(
    model: &Magpie,
    agent: &AgentId,
    spec: &refine::ModelSpec,
    subject: &str,
    system: &str,
    input: &str,
) -> Call {
    let purpose = Purpose::SelfRefinement { agent };
    let send = async |input| {
        refine::ask(
            model,
            purpose,
            &spec.name,
            &spec.effort,
            subject,
            system,
            input,
        )
        .await
    };
    let error = match send(input).await {
        Ok(text) => return Call::Text(text),
        Err(ModelError::TooLong { .. }) => return Call::Never("too long for the model"),
        Err(error) => error,
    };
    // A refusal may also be of the key, the model or its settings, which the owner can put right. It is of this text
    // only when the same request with nothing in it is answered.
    let refused = matches!(
        error,
        ModelError::Final {
            cause: Cause::Refused,
            ..
        }
    );
    if refused && send("{}").await.is_ok() {
        return Call::Never("the provider refuses this text");
    }
    eprintln!(
        "lina-core: the self refiner leaves {subject} for later: {}",
        error.into_message()
    );
    Call::Failed
}
