//! An agent on the engine reads only the skills of its role (lina#306). skill_view knows the role, and a skill is also
//! a file the engine's `read` opens and its searches walk, so the read rules keep another role's skill from both.

use std::fs;
use std::path::Path;

use crate::magpie::{Magpie, Reply};
use crate::server::Core;
use crate::support;
use serde_json::json;

use super::{events, post, results, workdir};

#[tokio::test]
async fn an_agent_reads_and_searches_its_roles_skills_and_no_other() {
    let database = support::database("engine_skills");
    database.lina_core(&[
        "agent",
        "set",
        "alpha",
        "--model",
        "test-model",
        "--role",
        "planner",
    ]);
    workdir(&database, "engine_skills");
    let home = Path::new(env!("CARGO_TARGET_TMPDIR")).join("engine_skills_home");
    let skills = home.join("skills");
    for (name, roles, marker) in [
        ("plan-outline", "roles: [planner]", "planner-marker-3310"),
        ("build-steps", "roles: [builder]", "builder-marker-8842"),
    ] {
        let folder = skills.join(name);
        fs::create_dir_all(folder.join("steps")).unwrap();
        fs::write(
            folder.join("SKILL.md"),
            format!(
                "---\nname: {name}\ndescription: The {name} skill.\n{roles}\n---\nskill-needle {marker}\n"
            ),
        )
        .unwrap();
        fs::write(
            folder.join("steps/first.md"),
            format!("skill-needle step of {marker}\n"),
        )
        .unwrap();
    }
    let call = |id: &str, tool: &str, arguments| (id.to_owned(), tool.to_owned(), arguments);
    let magpie = Magpie::start(vec![
        Reply::Calls(vec![
            call(
                "call_other",
                "read",
                json!({"path": skills.join("build-steps/SKILL.md")}),
            ),
            call(
                "call_other_file",
                "read",
                json!({"path": skills.join("build-steps/steps/first.md")}),
            ),
            call(
                "call_own",
                "read",
                json!({"path": skills.join("plan-outline/SKILL.md")}),
            ),
            call(
                "call_search",
                "grep",
                json!({"pattern": "skill-needle", "path": skills}),
            ),
        ]),
        Reply::Stream(vec!["Read what is mine.".into()], None),
    ]);
    let core = Core::start_with(&database, &magpie, &[("LINA_HOME", home.to_str().unwrap())]);

    let frames = post(&core, "alpha", "Read the skills.").await;

    assert_eq!(events(&frames).last(), Some(&"done"), "{frames:?}");
    let sent = magpie.requests();
    let results = results(&sent.last().unwrap().body);
    let result = |id: &str| {
        let (_, text) = results.iter().find(|(call, _)| call == id).unwrap();
        text.as_str()
    };
    for refused in ["call_other", "call_other_file"] {
        let text = result(refused);
        assert!(
            text.contains("the skill 'build-steps'") && text.contains("role (planner)"),
            "{refused}: {text}"
        );
    }
    assert!(result("call_own").contains("planner-marker-3310"));
    let found = result("call_search");
    assert!(found.contains("planner-marker-3310"), "{found}");
    assert!(found.contains("2 match(es) in 2 file(s)"), "{found}");
    for (at, request) in sent.iter().enumerate() {
        assert!(
            !request.body.to_string().contains("builder-marker-8842"),
            "request {at} holds the other role's skill"
        );
    }
}
