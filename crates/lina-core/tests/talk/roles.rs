//! Skills by role (lina#567): an agent is told only the skills its stored role may start, in the "[LINA skills]"
//! note; a skill with `roles: []` or `disable-model-invocation: true` is the person's alone.

use std::collections::BTreeSet;
use std::fs;
use std::path::Path;

use crate::magpie::{Magpie, Reply};
use crate::server::Core;
use crate::support::{self, Database};
use serde_json::Value;

use super::{post, text_of};

/// Each fixture skill with the `roles` line of its frontmatter.
const SKILLS: [(&str, &str); 7] = [
    ("plan-outline", "roles: [planner]"),
    ("build-steps", "roles: [builder]"),
    ("check-list", "roles: [checker]"),
    ("shared-review", "roles: [planner, checker]"),
    ("open-notes", ""),
    ("critique-plan", "roles: []"),
    ("audit-plan", "disable-model-invocation: true"),
];

/// Each role, the agent that holds it, and the skills it is offered.
const OFFERED: [(&str, &str, &[&str]); 3] = [
    (
        "planner",
        "alpha",
        &["open-notes", "plan-outline", "shared-review"],
    ),
    ("builder", "bravo", &["build-steps", "open-notes"]),
    (
        "checker",
        "charlie",
        &["check-list", "open-notes", "shared-review"],
    ),
];

/// A core whose library holds [`SKILLS`], with one agent for each role of [`OFFERED`].
fn start(database: &Database, magpie: &Magpie) -> Core {
    for (role, agent, _) in OFFERED {
        database.lina_core(&[
            "agent",
            "set",
            agent,
            "--model",
            "test-model",
            "--role",
            role,
        ]);
    }
    let core = Core::start(database, magpie);
    for (name, roles) in SKILLS {
        skill(&core.home.join("skills").join(name), name, roles);
    }
    core
}

fn skill(folder: &Path, name: &str, roles: &str) {
    fs::create_dir_all(folder).unwrap();
    fs::write(
        folder.join("SKILL.md"),
        format!("---\nname: {name}\ndescription: The {name} skill.\n{roles}\n---\n# {name}\n"),
    )
    .unwrap();
}

/// The names the "- name: description (path)" lines of a request's "[LINA skills]" note hold.
fn noted(request: &Value) -> BTreeSet<String> {
    request["messages"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|message| message["role"] == "user")
        .flat_map(|message| {
            let text = text_of(message);
            let Some(at) = text.find("[LINA skills]") else {
                return Vec::new();
            };
            text[at..]
                .lines()
                .filter_map(|line| line.strip_prefix("- ")?.split_once(':'))
                .map(|(name, _)| name.to_owned())
                .collect()
        })
        .collect()
}

#[tokio::test]
async fn each_role_is_told_exactly_its_skills() {
    let database = support::database("talk_roles_told");
    let magpie = Magpie::start(
        OFFERED
            .iter()
            .map(|_| Reply::Stream(vec!["Hello.".into()], None))
            .collect(),
    );
    let core = start(&database, &magpie);

    for (role, agent, offered) in OFFERED {
        let before = magpie.requests().len();

        post(&core, agent, "What can you do?").await;

        let offered: BTreeSet<String> = offered.iter().map(|name| (*name).to_owned()).collect();
        assert_eq!(noted(&magpie.requests()[before].body), offered, "{role}");
    }
}
