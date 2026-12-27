// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! The agents of this LINA. Only the owner adds one or changes its name or persona.

use std::collections::BTreeMap;
use std::fmt;

use crate::holder::Actor;
use crate::id::AgentId;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Agent {
    id: AgentId,
    name: String,
    persona: String,
}

impl Agent {
    pub fn id(&self) -> &AgentId {
        &self.id
    }

    pub fn name(&self) -> &str {
        &self.name
    }

    pub fn persona(&self) -> &str {
        &self.persona
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AgentError {
    NotOwner,
    /// The id belongs to an agent already.
    Taken,
    Unknown,
    /// The name is blank.
    NoName,
}

impl fmt::Display for AgentError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            AgentError::NotOwner => "only the owner changes an agent",
            AgentError::Taken => "this id belongs to an agent already",
            AgentError::Unknown => "there is no agent with this id",
            AgentError::NoName => "an agent needs a name",
        })
    }
}

impl std::error::Error for AgentError {}

#[derive(Clone, Debug, Default)]
pub struct Agents {
    agents: BTreeMap<AgentId, Agent>,
}

impl Agents {
    pub fn add(
        &mut self,
        by: &Actor,
        id: AgentId,
        name: &str,
        persona: &str,
    ) -> Result<(), AgentError> {
        owner_only(by)?;
        if self.agents.contains_key(&id) {
            return Err(AgentError::Taken);
        }
        let agent = Agent {
            id: id.clone(),
            name: named(name)?,
            persona: persona.to_owned(),
        };
        self.agents.insert(id, agent);
        Ok(())
    }

    pub fn rename(&mut self, by: &Actor, id: &AgentId, name: &str) -> Result<(), AgentError> {
        owner_only(by)?;
        let name = named(name)?;
        self.agents.get_mut(id).ok_or(AgentError::Unknown)?.name = name;
        Ok(())
    }

    /// Replaces the persona. An agent cannot do this for itself, whatever it has learned.
    pub fn set_persona(
        &mut self,
        by: &Actor,
        id: &AgentId,
        persona: &str,
    ) -> Result<(), AgentError> {
        owner_only(by)?;
        self.agents.get_mut(id).ok_or(AgentError::Unknown)?.persona = persona.to_owned();
        Ok(())
    }

    pub fn get(&self, id: &AgentId) -> Option<&Agent> {
        self.agents.get(id)
    }
}

fn owner_only(by: &Actor) -> Result<(), AgentError> {
    match by {
        Actor::Owner => Ok(()),
        Actor::Agent(_) | Actor::External(_) => Err(AgentError::NotOwner),
    }
}

fn named(name: &str) -> Result<String, AgentError> {
    let name = name.trim();
    if name.is_empty() {
        return Err(AgentError::NoName);
    }
    Ok(name.to_owned())
}
