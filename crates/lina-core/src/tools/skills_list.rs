//! skills_list: the name and description of every skill the agent can load (crate::skills), in name order. A name
//! that two folders of one tier share is left out: skill_view refuses it, so listing it would only lead to a refusal.

use std::path::{Path, PathBuf};

use serde_json::{Value, json};

use super::{Entry, Needs, Sharing, Tools};
use crate::skills::{self, Found};
use crate::store::AgentId;

pub fn register(tools: &mut Tools, needs: &Needs) {
    tools.register(
        "skills_list",
        entry(needs.services.home.clone(), needs.agent.clone()),
    );
}

fn entry(home: PathBuf, agent: AgentId) -> Entry {
    let folders = skills::folders(&home, &agent);
    Entry {
        description:
            "List the skills you can load (name and description). Load one with skill_view(name)."
                .into(),
        parameters: json!({"type": "object", "properties": {}}),
        preview: Box::new(|_| String::new()),
        sharing: Box::new(move |_| Sharing {
            paths: folders.to_vec(),
            writes: false,
        }),
        budget: Some(100_000),
        ask: Box::new(|_| None),
        body: Box::new(move |_, _, _, _| {
            let (home, agent) = (home.clone(), agent.clone());
            Box::pin(async move { list(&home, &agent) })
        }),
    }
}

fn list(home: &Path, agent: &AgentId) -> Value {
    let skills: Vec<Value> = skills::resolve(home, agent)
        .into_values()
        .filter_map(|found| match found {
            Found::One(skill) => {
                Some(json!({"name": skill.name, "description": skill.description}))
            }
            Found::Many(_) => None,
        })
        .collect();
    json!({"skills": skills})
}
