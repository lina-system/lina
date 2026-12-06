//! skills_list: the name and description of every skill the agent's stored role may load (crate::skills), in name
//! order; the call's arguments cannot name another role. A goal turn lists the library skills a worker is given, by
//! folder name, and names those on a task. A name that two folders of one tier share is left out: skill_view refuses
//! it, and the claim refuses a folder name two library folders share, so listing it would only lead to a refusal.

use std::path::{Path, PathBuf};

use serde_json::{Value, json};

use super::{Entry, Needs, Sharing, Step, Tools};
use crate::skills::{self, Found};
use crate::store::AgentId;
use crate::turn::Kind;

pub fn register(tools: &mut Tools, needs: &Needs) {
    let goal = needs.kind == Kind::Goal;
    tools.register(
        "skills_list",
        entry(
            needs.services.home.clone(),
            needs.agent.clone(),
            needs.role.to_owned(),
            goal,
        ),
    );
}

fn entry(home: PathBuf, agent: AgentId, role: String, goal: bool) -> Entry {
    let folders = if goal {
        vec![home.join("skills")]
    } else {
        skills::folders(&home, &agent).to_vec()
    };
    let description = if goal {
        "List the skills a worker is given from the library, each as its folder name and one line. Name them on a \
         task in plan. A name that is not here is refused, and no run is made. A subagent task names none."
    } else {
        "List the skills you can load (name and description). Load one with skill_view(name)."
    };
    Entry {
        description: description.into(),
        parameters: json!({"type": "object", "properties": {}}),
        step: Step::Other,
        preview: Box::new(|_| String::new()),
        sharing: Box::new(move |_| Sharing {
            paths: folders.to_vec(),
            writes: false,
        }),
        budget: Some(100_000),
        ask: Box::new(|_| None),
        body: Box::new(move |_, _, _, _| {
            let (home, agent, role) = (home.clone(), agent.clone(), role.clone());
            Box::pin(async move { list(&home, &agent, &role, goal) })
        }),
    }
}

fn list(home: &Path, agent: &AgentId, role: &str, one_line: bool) -> Value {
    let skills: Vec<Value> = if one_line {
        skills::worker_index(home, role)
            .into_iter()
            .map(|(name, description)| {
                let description = description.split_whitespace().collect::<Vec<_>>().join(" ");
                json!({"name": name, "description": description})
            })
            .collect()
    } else {
        skills::resolve(home, agent, role)
            .into_values()
            .filter_map(|found| match found {
                Found::One(skill) => {
                    Some(json!({"name": skill.name, "description": skill.description}))
                }
                Found::Many(_) => None,
            })
            .collect()
    };
    json!({"skills": skills})
}
