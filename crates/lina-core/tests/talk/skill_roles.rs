//! Skills by role through skills_list and skill_view on a turn on the engine (lina#298, lina#306): an agent lists and
//! views the skills its role may start, and no other.

use std::collections::BTreeSet;
use std::fs;
use std::path::Path;

use crate::magpie::{Magpie, Reply};
use crate::server::Core;
use crate::support::{self, Database};
use serde_json::{Value, json};

use super::{post, results};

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

/// The model's reply that makes these calls, `(id, name, arguments)`.
fn calls(calls: Vec<(String, &str, Value)>) -> Reply {
    Reply::Calls(
        calls
            .into_iter()
            .map(|(id, name, arguments)| (id, name.to_owned(), arguments))
            .collect(),
    )
}

fn answers(text: &str) -> Reply {
    Reply::Stream(vec![text.into()], None)
}

/// The result of the call `id` in the last request to magpie, parsed.
fn result(magpie: &Magpie, id: &str) -> Value {
    let sent = magpie.requests();
    let (_, content) = results(&sent.last().unwrap().body)
        .into_iter()
        .rfind(|(call, _)| call == id)
        .unwrap_or_else(|| panic!("no result for {id}"));
    serde_json::from_str(&content).unwrap()
}

/// The names a skills_list result holds.
fn listed(result: &Value) -> BTreeSet<&str> {
    result["skills"]
        .as_array()
        .unwrap()
        .iter()
        .map(|skill| skill["name"].as_str().unwrap())
        .collect()
}

#[tokio::test]
async fn each_role_is_listed_exactly_its_skills() {
    let database = support::database("talk_roles_listed");
    let magpie = Magpie::start(
        OFFERED
            .iter()
            .flat_map(|_| {
                [
                    calls(vec![("call_list".to_owned(), "skills_list", json!({}))]),
                    answers("Listed."),
                ]
            })
            .collect(),
    );
    let core = start(&database, &magpie);

    for (role, agent, offered) in OFFERED {
        post(&core, agent, "What can you do?").await;

        let offered: BTreeSet<&str> = offered.iter().copied().collect();
        assert_eq!(listed(&result(&magpie, "call_list")), offered, "{role}");
    }
}

#[tokio::test]
async fn each_role_views_its_skills_and_no_other() {
    let database = support::database("talk_roles_viewed");
    let magpie = Magpie::start(
        OFFERED
            .iter()
            .flat_map(|_| {
                let views = SKILLS
                    .iter()
                    .map(|(name, _)| (format!("call_{name}"), "skill_view", json!({"name": name})))
                    .collect();
                [calls(views), answers("Viewed.")]
            })
            .collect(),
    );
    let core = start(&database, &magpie);

    for (role, agent, offered) in OFFERED {
        post(&core, agent, "Read every skill.").await;

        for (name, _) in SKILLS {
            let viewed = result(&magpie, &format!("call_{name}"));
            if offered.contains(&name) {
                assert!(viewed.get("error").is_none(), "{role} {name}: {viewed}");
                assert_eq!(viewed["name"], name, "{role}");
            } else {
                let refused = format!("Skill '{name}' not found");
                assert!(
                    viewed["error"]
                        .as_str()
                        .is_some_and(|error| error.starts_with(&refused)),
                    "{role} {name}: {viewed}"
                );
                assert!(viewed.get("content").is_none(), "{role} {name}: {viewed}");
            }
        }
    }
}

#[tokio::test]
async fn arguments_cannot_ask_for_another_roles_skills() {
    let database = support::database("talk_roles_arguments");
    let magpie = Magpie::start(vec![
        calls(vec![(
            "call_list".to_owned(),
            "skills_list",
            json!({"role": "checker"}),
        )]),
        answers("Listed."),
    ]);
    let core = start(&database, &magpie);
    let (_, agent, offered) = OFFERED[0];

    post(&core, agent, "List the checker's skills.").await;

    assert_eq!(
        listed(&result(&magpie, "call_list")),
        offered.iter().copied().collect()
    );
}
