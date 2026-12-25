//! The code kit (#538): every library skill a worker may hold but the ones another kit enters through, chosen by the
//! task's kind of work and never by the goal agent's role, so `disable-model-invocation` does not keep a skill out.

pub mod browser;
pub mod image;
pub mod operations;
pub(crate) mod rerun;
pub mod research;
pub mod steps;
pub mod timetable;

use std::sync::LazyLock;

use serde::Deserialize;

use super::guidance::Task;
use super::run_skills::{Folder, GatherError, Skills};
use crate::kits;
use crate::skills::frontmatter_yaml;
use crate::wire::frame::Agent;

pub use rerun::Verdict;

const ADAPTER: &str = include_str!("../../../toolbox/kits/code/adapter.md");
const AGENT: &str = include_str!("../../../toolbox/kits/code/agent.md");
/// Every agent the kit defines ends with these rules, kept once in `follow-playbook`.
const AGENT_RULES: &str = include_str!("../../../toolbox/skills/follow-playbook/worker.md");

pub struct Kit {
    pub skills: Skills,
    pub agents: Vec<Agent>,
    /// The entry skills, then the adapter page that overrides them: the worker prompt carries both.
    pub prompt: String,
}

#[derive(Debug, PartialEq, Eq, thiserror::Error)]
pub enum AgentError {
    #[error("an agent page has no name and description in its frontmatter")]
    Malformed,
    #[error("two agents are named {0}")]
    Twice(String),
}

#[derive(Deserialize)]
struct AgentFront {
    name: String,
    description: String,
}

fn agents(pages: &[&str]) -> Result<Vec<Agent>, AgentError> {
    let mut agents: Vec<Agent> = Vec::new();
    for page in pages {
        let front: AgentFront = frontmatter_yaml(page)
            .and_then(|yaml| serde_norway::from_str(&yaml).ok())
            .ok_or(AgentError::Malformed)?;
        let name = front.name;
        if agents.iter().any(|a| a.name == name) {
            return Err(AgentError::Twice(name));
        }
        agents.push(Agent {
            prompt: format!("{}\n\n{AGENT_RULES}", body(page).trim()),
            name,
            description: front.description,
            route: None,
        });
    }
    Ok(agents)
}

static AGENTS: LazyLock<Vec<Agent>> = LazyLock::new(|| {
    agents(&[AGENT])
        .expect("toolbox/kits/code/agent.md is compiled in and checked by the kit tests")
});

fn manifest(kind: &str) -> &'static kits::Manifest {
    kits::bundled()
        .iter()
        .find(|kit| kit.kind.as_str() == kind)
        .expect("every toolbox/kits folder is compiled in and checked by the kit tests")
}

fn lists() -> &'static kits::Skills {
    &manifest("code").skills
}

/// The bundled kit manifest selected for a worker run of `task` requesting `named`, or `None` for generic `other` work.
pub(crate) fn selected(task: Task, named: &[String]) -> Option<&'static kits::Manifest> {
    if task == Task::Code {
        return Some(manifest("code"));
    }
    let enters = |kit: &kits::Manifest| {
        kit.skills
            .entry
            .iter()
            .any(|entry| named.iter().any(|n| n == entry.as_str()))
    };
    // Check research before operations so a task naming both reports the same refusal in either order.
    ["research", "operations"]
        .into_iter()
        .map(manifest)
        .chain(
            kits::bundled()
                .iter()
                .filter(|kit| !matches!(kit.kind.as_str(), "code" | "research" | "operations")),
        )
        .find(|kit| enters(kit))
}

/// Assembles a bundled kit directly from its manifest when it has no extra owner config or agents.
pub(crate) fn from_manifest(
    manifest: &kits::Manifest,
    folder: &Folder,
    named: &[String],
) -> Result<Kit, GatherError> {
    let (skills, prompt) = assemble(&manifest.skills, folder, named)?;
    Ok(Kit {
        skills,
        agents: Vec::new(),
        prompt,
    })
}

/// Whether a generic `other` run may include `name`: excludes `never`, unasked `on_request`, and every kit's entry.
pub(crate) fn other_allows(name: &str, requested: &[String]) -> bool {
    let code = &manifest("code").skills;
    if code.never.iter().any(|n| n.as_str() == name) {
        return false;
    }
    if code.on_request.iter().any(|n| n.as_str() == name) && !requested.iter().any(|r| r == name) {
        return false;
    }
    !kits::bundled()
        .iter()
        .any(|kit| kit.skills.entry.iter().any(|entry| entry.as_str() == name))
}

/// Refuses a kit whose manifest says it may not be used yet.
pub(crate) fn check_available(manifest: &kits::Manifest) -> Result<(), GatherError> {
    match &manifest.unavailable {
        None => Ok(()),
        Some(why) => Err(GatherError::Unavailable {
            kind: manifest.kind.as_str().to_owned(),
            code: why.code.as_str().to_owned(),
            reason: why.reason.clone(),
        }),
    }
}

/// Refuses secret env names that the selected kit manifest does not declare.
pub(crate) fn check_secrets(manifest: &kits::Manifest, envs: &[&str]) -> Result<(), String> {
    if let Some(env) = envs
        .iter()
        .find(|env| !manifest.secrets.iter().any(|name| name.as_str() == **env))
    {
        return Err(format!(
            "secrets: {env} is not declared by the {} kit",
            manifest.kind.as_str()
        ));
    }
    Ok(())
}

/// `named` is the task's `skills`: the gated multi-model skills its brief asks for.
pub fn code(folder: &Folder, named: &[String]) -> Result<Kit, GatherError> {
    let (skills, mut prompt) = assemble(lists(), folder, named)?;
    prompt.push_str(ADAPTER);
    Ok(Kit {
        skills,
        agents: AGENTS.clone(),
        prompt,
    })
}

/// The skills a kit with `lists` gives a task that names `named`, and the prompt its entry skills open with.
pub(crate) fn assemble(
    lists: &kits::Skills,
    folder: &Folder,
    named: &[String],
) -> Result<(Skills, String), GatherError> {
    let bundled = kits::bundled();
    if let Some(name) = named
        .iter()
        .find(|n| lists.never.iter().any(|v| v.as_str() == n.as_str()))
    {
        return Err(GatherError::Withheld(name.clone()));
    }
    // A skill the kit lists by name is gathered by name, so a folder without it fails instead of leaving it out.
    let listed = match &lists.listed {
        kits::Listed::Names(names) => names.as_slice(),
        kits::Listed::All => &[],
    };
    let wanted: Vec<String> = lists
        .entry
        .iter()
        .chain(listed)
        .map(kits::Name::as_str)
        .chain(folder.names().filter(|n| lists.gives(n, named, bundled)))
        .chain(named.iter().map(String::as_str))
        .map(str::to_owned)
        .collect();
    let skills = folder.gather(&wanted, |name, _| lists.gives(name, named, bundled))?;
    let mut prompt = String::new();
    for name in lists.entry.iter().map(kits::Name::as_str) {
        let entry = skills
            .skills
            .iter()
            .find(|s| s.name == name)
            .and_then(|s| s.files.iter().find(|f| f.path == "SKILL.md"))
            .ok_or_else(|| GatherError::Missing(name.to_owned()))?;
        prompt.push_str(body(&String::from_utf8_lossy(&entry.content)).trim_end());
        prompt.push_str("\n\n");
    }
    Ok((skills, prompt))
}

fn body(text: &str) -> &str {
    text.strip_prefix("---\n")
        .and_then(|rest| rest.split_once("\n---\n"))
        .map_or(text, |(_, body)| body)
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;
    use std::path::Path;

    use super::*;
    use crate::goals::run_result::{Outcome, RunResult};

    fn library() -> Folder {
        Folder::read(&Path::new(env!("CARGO_MANIFEST_DIR")).join("../toolbox/skills")).unwrap()
    }

    fn names(kit: &Kit) -> Vec<&str> {
        kit.skills.skills.iter().map(|s| s.name.as_str()).collect()
    }

    #[test]
    fn a_code_run_gets_every_library_skill_but_the_withheld_and_unasked_ones() {
        let folder = library();
        let kit = code(&folder, &[]).unwrap();
        let got = names(&kit);
        for name in [
            "follow-playbook",
            "tdd",
            "principle-prove-it-works",
            "unslop",
            "sourcechk",
            "factchk",
        ] {
            assert!(got.contains(&name), "{name} is missing from the code kit");
        }
        for name in [
            "arena",
            "swarm",
            "interrogate",
            "which-skill",
            "automate-me",
            "ketchup-video",
            "recall",
            "reflect",
        ] {
            assert!(
                !got.contains(&name),
                "{name} is in a code kit whose brief names none"
            );
        }
        let entered_elsewhere: BTreeSet<&str> = kits::bundled()
            .iter()
            .filter(|kit| kit.kind.as_str() != "code")
            .flat_map(|kit| &kit.skills.entry)
            .map(kits::Name::as_str)
            .collect();
        assert_eq!(
            got.len(),
            folder.names().count() - 8 - entered_elsewhere.len()
        );
    }

    #[test]
    fn a_code_run_never_gets_the_skill_another_kit_enters_through() {
        let folder = library();
        let kit = code(&folder, &[]).unwrap();
        let got = names(&kit);
        for name in [
            "browser-work",
            "computer-work",
            "transcribe",
            "image-generate",
            "image-rent-gpu",
            "image-judge",
            "research-report",
            "operations-change",
            "timetable-lookup",
        ] {
            assert!(
                !got.contains(&name),
                "{name} is in a code kit, and another kit enters through it"
            );
            let err = code(&folder, &[name.to_owned()]).err().unwrap();
            assert!(
                matches!(&err, GatherError::Role(n) if n == name),
                "{name}: {err}"
            );
        }
    }

    #[test]
    fn a_skill_marked_for_no_model_still_reaches_a_code_run() {
        let kit = code(&library(), &[]).unwrap();
        let entry = kit
            .skills
            .skills
            .iter()
            .find(|s| lists().entry.iter().any(|e| e.as_str() == s.name))
            .unwrap();
        let text = String::from_utf8_lossy(
            &entry
                .files
                .iter()
                .find(|f| f.path == "SKILL.md")
                .unwrap()
                .content,
        );
        assert!(
            text.contains("disable-model-invocation: true"),
            "pick a marked skill for this test"
        );
    }

    #[test]
    fn a_gated_skill_comes_only_when_the_brief_names_it() {
        let kit = code(&library(), &["arena".to_owned()]).unwrap();
        let got = names(&kit);
        assert!(got.contains(&"arena"));
        assert!(!got.contains(&"swarm") && !got.contains(&"interrogate"));
    }

    #[test]
    fn a_skill_for_the_human_user_is_refused_even_when_named() {
        let err = code(&library(), &["recall".to_owned()]).err().unwrap();
        assert!(matches!(err, GatherError::Withheld(n) if n == "recall"));
    }

    #[test]
    fn every_name_on_the_kit_lists_is_a_library_skill() {
        let folder = library();
        let lists = lists();
        let unknown: Vec<&str> = lists
            .on_request
            .iter()
            .chain(&lists.never)
            .chain(&lists.entry)
            .map(kits::Name::as_str)
            .filter(|n| !folder.names().any(|f| f == *n))
            .collect();
        assert!(
            unknown.is_empty(),
            "toolbox/kits/code/manifest.yaml names no skill folder in toolbox/skills: {unknown:?}"
        );
    }

    /// A synthetic library where `plan` calls `called` through `related_skills`.
    fn calling(called: &str, named: &[&str]) -> Result<Vec<String>, GatherError> {
        let root = std::env::temp_dir().join(format!("lina-kit-{}", uuid::Uuid::new_v4().simple()));
        let write = |skill: &str, text: &str| {
            std::fs::create_dir_all(root.join(skill)).unwrap();
            std::fs::write(root.join(skill).join("SKILL.md"), text).unwrap();
        };
        write("follow-playbook", "# Follow a playbook\n");
        write(
            "plan",
            &format!("---\nmetadata:\n  hermes:\n    related_skills: [{called}]\n---\n"),
        );
        write(called, "# Called\n");
        let named: Vec<String> = named.iter().map(|n| (*n).to_owned()).collect();
        let kit = code(&Folder::read(&root).unwrap(), &named);
        std::fs::remove_dir_all(&root).unwrap();
        kit.map(|k| k.skills.skills.into_iter().map(|s| s.name).collect())
    }

    #[test]
    fn a_related_skill_cannot_bring_back_a_withheld_or_unasked_skill() {
        assert!(matches!(calling("recall", &[]), Err(GatherError::Role(n)) if n == "recall"));
        assert!(matches!(calling("arena", &[]), Err(GatherError::Role(n)) if n == "arena"));
        assert!(
            calling("arena", &["arena"])
                .unwrap()
                .contains(&"arena".to_owned())
        );
        assert_eq!(
            calling("tdd", &[]).unwrap(),
            ["follow-playbook", "plan", "tdd"]
        );
    }

    #[test]
    fn a_related_skill_cannot_bring_in_the_skill_another_kit_enters_through() {
        for named in [&[][..], &["transcribe"][..]] {
            assert!(
                matches!(calling("transcribe", named), Err(GatherError::Role(n)) if n == "transcribe"),
                "{named:?}"
            );
        }
        assert_eq!(
            calling("sourcechk", &[]).unwrap(),
            ["follow-playbook", "plan", "sourcechk"]
        );
    }

    #[test]
    fn a_code_run_offers_the_code_agent_with_the_shared_worker_rules() {
        let kit = code(&library(), &[]).unwrap();
        let [agent] = kit.agents.as_slice() else {
            panic!("the code kit defines one agent: {:?}", kit.agents);
        };
        assert_eq!(agent.name, "code");
        // The engine's own agents; the core refuses a kit agent of either name before a run starts (#163).
        assert!(!["task", "sonic"].contains(&agent.name.as_str()));
        assert!(!agent.description.is_empty() && !agent.prompt.starts_with("---"));
        assert!(
            agent.prompt.ends_with(AGENT_RULES),
            "the prompt ends with follow-playbook/worker.md"
        );
    }

    #[test]
    fn a_second_agent_of_the_same_name_is_refused() {
        let page = |name: &str| format!("---\nname: {name}\ndescription: \"Helps.\"\n---\nHelp.\n");
        let one = page("one");
        assert_eq!(agents(&[&one, &one]), Err(AgentError::Twice("one".into())));
        assert_eq!(agents(&["Help.\n"]), Err(AgentError::Malformed));
        assert_eq!(agents(&[]), Ok(Vec::new()));
        assert_eq!(agents(&[&one]).unwrap()[0].name, "one");
    }

    /// Tools a conversation, a goal session or another harness has and a code run does not: the run has the
    /// engine's own tools and the core's `lina_recall` and `lina_open`. Host tools named like plain words
    /// (`open`, `search`, `plan`, `verify`, `report`) are left out, since skills use those words for other things.
    const NOT_IN_A_CODE_RUN: &[&str] = &[
        "cache_breaks",
        "day_start",
        "notifications_set",
        "skill_view",
        "skills_list",
        "clarify",
        "todo_open",
        "todo_close",
        "goal_set",
        "goal_open",
        "goal_tell",
        "run_note",
        "work_list",
        "recorded_failure",
        "routine_set",
        "checklist",
        "update_goal",
        "create_goal",
        "get_goal",
        "read_file",
        "terminal",
        "TodoWrite",
        "AskUserQuestion",
        "WebFetch",
    ];

    #[test]
    fn no_kit_skill_names_a_tool_a_code_run_does_not_have() {
        let every = ["arena", "swarm", "interrogate"].map(String::from);
        let kit = code(&library(), &every).unwrap();
        let mut found = Vec::new();
        for skill in &kit.skills.skills {
            for file in skill.files.iter().filter(|f| f.path.ends_with(".md")) {
                let text = String::from_utf8_lossy(&file.content);
                for quoted in text.split('`').skip(1).step_by(2) {
                    if NOT_IN_A_CODE_RUN.contains(&quoted) {
                        found.push(format!("{}/{}: `{quoted}`", skill.name, file.path));
                    }
                }
            }
        }
        assert!(
            found.is_empty(),
            "kit skills name tools a code run does not have:\n{}",
            found.join("\n")
        );
    }

    #[test]
    fn the_prompt_holds_follow_playbook_then_the_adapter_page() {
        let kit = code(&library(), &[]).unwrap();
        let playbook = kit
            .prompt
            .find("# Follow a playbook")
            .expect("follow-playbook is in the prompt");
        let adapter = kit
            .prompt
            .find(ADAPTER)
            .expect("the adapter page is in the prompt");
        assert!(playbook < adapter && !kit.prompt.starts_with("---"));
    }

    #[test]
    fn the_adapter_memo_examples_pass_the_core_verification() {
        let examples: Vec<&str> = ADAPTER
            .split("```text\n")
            .skip(1)
            .filter_map(|block| block.split_once("```").map(|(memo, _)| memo))
            .collect();
        assert_eq!(
            examples.len(),
            2,
            "the adapter page shows a done memo and a blocked memo"
        );
        let results: Vec<Outcome> = examples
            .iter()
            .map(|memo| {
                RunResult::parse(memo)
                    .expect("the example memo parses")
                    .result
            })
            .collect();
        assert_eq!(results, [Outcome::Done, Outcome::Blocked]);
    }

    #[test]
    fn synthetic_manifest_checks_secrets_and_sample_configs_grant_no_extra_authority() {
        let synthetic = kits::parse(
            "synth",
            "kind: synth\n\
             skills: {entry: [start], listed: [], on_request: [], never: []}\n\
             tools: [read]\n\
             machine: {gpu_memory: 16000}\n\
             outbound: [api.synth.example]\n\
             writes: [upload]\n\
             secrets: [SYNTH_KEY]\n\
             spend_limit: budget\n\
             paid_tools: [{tool: gpu.rent, service: rental, kind: metered, price: {per_gpu_minute: 5000}}]\n\
             ask_first: [rent_gpu]\n\
             checks: {proof: [artifacts], judged: []}\n\
             result: {artifacts: [out.txt]}\n\
             origin: {source: lina, commit: lina, approval: merge, sandbox: true}\n",
        )
        .unwrap();
        assert_eq!(check_secrets(&synthetic, &[]), Ok(()));
        assert_eq!(check_secrets(&synthetic, &["SYNTH_KEY"]), Ok(()));
        assert!(
            check_secrets(&synthetic, &["OTHER_KEY"])
                .unwrap_err()
                .contains("OTHER_KEY")
        );
        assert!(
            check_secrets(manifest("transcribe"), &["RENTAL_KEY"])
                .unwrap_err()
                .contains("transcribe")
        );
        assert_eq!(check_secrets(manifest("image"), &["RENTAL_KEY"]), Ok(()));

        // Sample configs for browser, code and transcribe are empty mappings and carry no authority.
        for sample in [
            include_str!("../../../toolbox/kits/browser/config.sample.yaml"),
            include_str!("../../../toolbox/kits/code/config.sample.yaml"),
            include_str!("../../../toolbox/kits/transcribe/config.sample.yaml"),
        ] {
            let parsed: serde_norway::Value = serde_norway::from_str(sample).unwrap();
            assert_eq!(parsed, serde_norway::Value::Mapping(Default::default()));
        }
        // Research and operations configs reject keys that would expand manifest authority.
        assert!(
            research::Config::from_settings(&serde_json::json!({
                "kits": {"research": {"sources": {"preferred": []}, "outbound": ["evil.example"]}}
            }))
            .is_err()
        );
        assert!(
            operations::Config::from_settings(&serde_json::json!({
                "kits": {"operations": {
                    "machines": [],
                    "services": [],
                    "thresholds": {"recover_within_seconds": 60},
                    "secrets": ["EXTRA_KEY"]
                }}
            }))
            .is_err()
        );
        // Image adapter reads paid_tools strictly from the bundled manifest, never from config extras.
        let mut image_cfg: serde_json::Value = serde_json::from_str(include_str!(
            "../../../toolbox/kits/image/config.sample.yaml"
        ))
        .unwrap();
        image_cfg["tool"] = serde_json::json!("unlisted.free");
        image_cfg["outbound"] = serde_json::json!(["evil.example"]);
        image_cfg["secrets"] = serde_json::json!(["EXTRA_KEY"]);
        image_cfg["paid_tools"] = serde_json::json!([
            {"tool": "unlisted.free", "service": "evil", "kind": "metered", "price": {"per_call": 1}}
        ]);
        let cfg: image::Config = serde_json::from_value(image_cfg).unwrap();
        let adapter = image::Adapter::new(cfg, std::env::temp_dir());
        use crate::goals::spend::PaidTool as _;
        assert!(adapter.manifest().quote("unlisted.free", 1).is_err());
        assert_eq!(
            adapter
                .manifest()
                .quote(image::GPU_RENT, 1)
                .unwrap()
                .estimate,
            Some(20_000)
        );
    }
}
