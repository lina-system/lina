//! skills_list: lists skills available to the agent's role or library skills for a goal turn.

use std::future;

use serde_json::{Value, json};

use super::{Needs, Step, Tools};
use crate::skills::{self, Found};
use crate::talk::Kind;

pub fn register(tools: &mut Tools, needs: &Needs) {
    let goal = needs.kind == Kind::Goal;
    let description = if goal {
        "List the skills a worker is given from the library, each as its folder name and one line. Name them on a task in plan. A name that is not here is refused, and no run is made. A subagent task names none."
    } else {
        "List the skills you can load (name and description). Load one with skill_view(name)."
    };
    let ctx = (
        needs.services.home.clone(),
        needs.agent.clone(),
        needs.role.to_owned(),
    );
    tools.add(
        "skills_list",
        description,
        json!({"type": "object", "properties": {}}),
        Step::Other,
        Some(100_000),
        |_| String::new(),
        ctx,
        move |(home, agent, role), _, _| {
            let item = |name, description| json!({"name": name, "description": description});
            let skills: Vec<Value> = if goal {
                skills::worker_index(&home, &role)
                    .into_iter()
                    .map(|(n, d)| item(n, d))
                    .collect()
            } else {
                let one = |f| match f {
                    Found::One(s) => Some(item(s.name, s.description)),
                    Found::Many(_) => None,
                };
                skills::resolve(&home, &agent, &role)
                    .into_values()
                    .filter_map(one)
                    .collect()
            };
            future::ready(Ok(json!({"skills": skills})))
        },
    );
}
