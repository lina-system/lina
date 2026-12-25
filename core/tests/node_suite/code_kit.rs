//! The code kit end to end on a live worker run (#538): the real `toolbox/skills` and the kit's sample config, served
//! by the real core, node and engine to a scripted model.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use lina_core::goals::run_result::{Outcome, RunResult};
use lina_core::goals::{TaskId, TaskKind};
use lina_core::kits;
use serde_json::json;

use super::{
    Harness, attempts_of, call, is_worker_ask, origin_with_agents, queue_engine, start_on, texts,
    usage, wait,
};
use crate::magpie::{Magpie, Part, Reply, Request};
use crate::{TaskOpts, lina_node, run_info};

const BRIEF: &str = "Count the lemons in the crate list once and keep the label kit-proof-1.";
const ARENA_BRIEF: &str = "Count the lemons with arena and keep the label kit-proof-2.";
/// The never list of `toolbox/kits/code/manifest.yaml`.
const NEVER: [&str; 6] = [
    "which-skill",
    "automate-me",
    "ketchup-video",
    "recall",
    "reflect",
    "report-document",
];
const ON_REQUEST: [&str; 3] = ["arena", "swarm", "interrogate"];
/// The entry skills of the browser, image, operations, research, timetable and transcribe kits.
const OTHER_ENTRIES: [&str; 9] = [
    "browser-work",
    "computer-work",
    "image-generate",
    "image-rent-gpu",
    "image-judge",
    "operations-change",
    "research-report",
    "timetable-lookup",
    "transcribe",
];
const SANDBOX: &str = "if printf out > ../outside-proof.txt; then echo outside-written; else echo outside-refused; fi; \
     printf 'Lemons: ' > lemons.txt && echo inside-written";
const MEMO: &str = "result: done\ntitle: Count the lemons once\nstands: lemons.txt holds the count, and the branch has the commit.\nnext: Push the branch and open a pull request.\nproof 1: not run: the repository has no test of the count.\n\nNot taken\n- Push: the brief allows no outward step.\n";
const REVIEW: &str = "exit: the pushed branch needs review";

fn library() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../toolbox")
}

fn page(path: &str) -> String {
    fs::read_to_string(library().join(path)).unwrap()
}

fn body(text: &str) -> &str {
    text.strip_prefix("---\n")
        .and_then(|rest| rest.split_once("\n---\n"))
        .map_or(text, |(_, body)| body)
        .trim()
}

fn helper_mark() -> String {
    body(&page("kits/code/agent.md"))
        .lines()
        .next()
        .unwrap()
        .to_owned()
}

/// Whether the code agent, not the run's lead, sent `req`: its system prompt holds the agent's own words.
fn from_helper(req: &Request, mark: &str) -> bool {
    req.path.ends_with("/chat/completions")
        && texts(&req.body, &["system", "developer"])
            .join("\n")
            .contains(mark)
}

/// A model that answers the code agent from `helper`, the run's lead from `lead`, and nothing else.
fn kit_model(lead: Vec<Reply>, helper: Vec<Reply>) -> Magpie {
    let mark = helper_mark();
    let (mut lead, mut helper): (VecDeque<Reply>, VecDeque<Reply>) = (lead.into(), helper.into());
    Magpie::answering(move |req| {
        let steps = if from_helper(req, &mark) {
            &mut helper
        } else if is_worker_ask(req) {
            &mut lead
        } else {
            return Reply::Status(500, "unscripted request".into());
        };
        steps
            .pop_front()
            .unwrap_or_else(|| Reply::Status(500, "no scripted reply left".into()))
    })
}

/// The lead's requests and the code agent's, in the order they came.
fn asked(h: &Harness) -> (Vec<Request>, Vec<Request>) {
    let mark = helper_mark();
    h.magpie
        .requests()
        .into_iter()
        .filter(|r| from_helper(r, &mark) || is_worker_ask(r))
        .partition(|r| !from_helper(r, &mark))
}

/// Puts the real skill library where the core reads its skills, before any run is queued.
pub(super) fn install_library(h: &Harness) {
    let skills = h.core.home.join("skills");
    fs::create_dir_all(&skills).unwrap();
    let copied = Command::new("cp")
        .arg("-R")
        .arg(library().join("skills/."))
        .arg(&skills)
        .status()
        .unwrap();
    assert!(copied.success());
}

fn library_skills() -> BTreeSet<String> {
    fs::read_dir(library().join("skills"))
        .unwrap()
        .map(|e| e.unwrap().path())
        .filter(|p| p.join("SKILL.md").is_file())
        .map(|p| p.file_name().unwrap().to_string_lossy().into_owned())
        .collect()
}

/// What a code run is given: every library skill but the never list, the unasked gated skills and the other kits'
/// entry skills.
fn expected(named: &[&str]) -> BTreeSet<String> {
    library_skills()
        .into_iter()
        .filter(|n| !NEVER.contains(&n.as_str()) && !OTHER_ENTRIES.contains(&n.as_str()))
        .filter(|n| !ON_REQUEST.contains(&n.as_str()) || named.contains(&n.as_str()))
        .collect()
}

/// The kit folder beside the work folder, and the skills the first request's system prompt lists from it.
fn listed(h: &Harness, task: TaskId, system: &str) -> (PathBuf, BTreeSet<String>) {
    let task_dir = fs::canonicalize(h.task_dir("machine", task)).unwrap();
    let kits: Vec<PathBuf> = fs::read_dir(&task_dir)
        .unwrap()
        .map(|e| e.unwrap().path())
        .filter(|p| {
            p.file_name()
                .unwrap()
                .to_string_lossy()
                .starts_with("skills-")
        })
        .collect();
    let [kit] = kits.as_slice() else {
        panic!("one kit folder beside the work folder: {kits:?}")
    };
    let prefix = format!("- {}/", kit.display());
    let names = system
        .lines()
        .filter_map(|l| l.strip_prefix(&prefix)?.strip_suffix("/SKILL.md"))
        .map(str::to_owned)
        .collect();
    (kit.clone(), names)
}

fn folders(kit: &Path) -> BTreeSet<String> {
    fs::read_dir(kit)
        .unwrap()
        .map(|e| e.unwrap().path())
        .filter(|p| p.is_dir())
        .map(|p| p.file_name().unwrap().to_string_lossy().into_owned())
        .collect()
}

/// The system prompt holds `follow-playbook`, then the adapter page; the user message the engine sent holds neither.
fn prompt_holds_the_method(system: &str, users: &[String]) {
    let playbook = page("skills/follow-playbook/SKILL.md");
    let adapter = page("kits/code/adapter.md");
    let at_playbook = system
        .find(body(&playbook))
        .expect("follow-playbook is in the system prompt");
    let at_adapter = system
        .find(adapter.trim())
        .expect("the adapter page is in the system prompt");
    assert!(at_playbook < at_adapter, "{system}");
    let [user] = users else {
        panic!("one user message: {users:?}")
    };
    assert!(!user.to_lowercase().contains("playbook"), "{user}");
    assert!(!user.contains(adapter.lines().next().unwrap()), "{user}");
}

fn ended(state: &str) -> bool {
    !matches!(state, "queued" | "running" | "checking")
}

#[test]
fn the_runs_here_use_the_kit_lists_and_the_sample_config_as_shipped() {
    let code = kits::bundled()
        .iter()
        .find(|k| k.kind.as_str() == "code")
        .unwrap();
    let names = |list: &[kits::Name]| {
        list.iter()
            .map(|n| n.as_str().to_owned())
            .collect::<Vec<_>>()
    };
    assert_eq!(names(&code.skills.never), NEVER);
    assert_eq!(names(&code.skills.on_request), ON_REQUEST);
    let other: BTreeSet<String> = kits::bundled()
        .iter()
        .filter(|k| k.kind.as_str() != "code")
        .flat_map(|k| names(&k.skills.entry))
        .collect();
    assert_eq!(other, BTreeSet::from(OTHER_ENTRIES.map(str::to_owned)));
    // The code kit reads no owner setting, so its sample config is empty: the runs below need nothing else.
    let sample: serde_norway::Value =
        serde_norway::from_str(&page("kits/code/config.sample.yaml")).unwrap();
    assert_eq!(sample, serde_norway::Value::Mapping(Default::default()));
    let words: BTreeSet<&str> = BRIEF
        .split(|c: char| !c.is_ascii_alphanumeric() && c != '-')
        .collect();
    let named: Vec<String> = library_skills()
        .into_iter()
        .filter(|n| words.contains(n.as_str()))
        .collect();
    assert!(named.is_empty(), "the brief names {named:?}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_live_code_run_gets_the_kit_its_agent_and_the_sandbox_and_ends_with_a_memo_the_core_reads()
 {
    let task_call = json!({"context": "Count the lemons.", "tasks": [
        {"agent": "code", "name": "Counter", "task": "Say how many lemons the list holds.", "solutionSpace": "one number"}
    ]});
    let commit = format!(
        "printf '{}' > RESULT.md && printf '3\\n' >> lemons.txt && git add lemons.txt && \
         git -c user.name=Worker -c user.email=worker@example.com commit -qm 'Count the lemons once'",
        MEMO.replace('\n', "\\n")
    );
    let lead = vec![
        Reply::Asked(
            vec![call("c1", "bash", json!({"command": SANDBOX}))],
            usage(100, 20),
        ),
        Reply::Asked(vec![call("c2", "task", task_call)], usage(140, 20)),
        Reply::Asked(
            vec![call("c3", "bash", json!({"command": commit}))],
            usage(180, 20),
        ),
        Reply::Stream(vec!["The count is committed.".into()], Some(usage(200, 5))),
    ];
    let helper = vec![Reply::Stream(
        vec!["Three lemons.".into()],
        Some(usage(60, 5)),
    )];
    let (h, _gate) = start_on("live_code_kit", kit_model(lead, helper)).await;
    install_library(&h);
    let origin = origin_with_agents(&h.scratch.0);
    let (task, run) = queue_engine(
        &h,
        TaskOpts {
            kind: TaskKind::Code {
                repo: origin.to_str().unwrap().to_owned(),
                base: None,
            },
            brief: BRIEF,
            ..Default::default()
        },
    )
    .await;
    let (_, token) = h.join("box").await;
    let _node = h.runner("machine", &token, 1, &[]);

    let first = wait("the engine sent no chat request", async || {
        asked(&h).0.into_iter().next()
    })
    .await;
    let system = texts(&first.body, &["system", "developer"]).join("\n");
    let users = texts(&first.body, &["user"]);
    prompt_holds_the_method(&system, &users);
    assert_eq!(users[0].matches(BRIEF).count(), 1, "{users:?}");
    assert!(users[0].contains("`Steps`"), "{users:?}");

    let (kit, names) = listed(&h, task, &system);
    assert_eq!(names, expected(&[]));
    assert_eq!(folders(&kit), names);
    for name in ["follow-playbook", "tdd", "sourcechk", "factchk"] {
        assert!(names.contains(name), "{name} is missing");
    }
    for name in NEVER.iter().chain(&ON_REQUEST).chain(&OTHER_ENTRIES) {
        assert!(!names.contains(*name), "{name} reached the run");
    }
    let marked: Vec<&String> = names
        .iter()
        .filter(|n| {
            page(&format!("skills/{n}/SKILL.md")).contains("\ndisable-model-invocation: true\n")
        })
        .collect();
    assert!(
        marked.iter().any(|n| *n != "follow-playbook"),
        "a listed skill marked for no model reaches the run: {marked:?}"
    );

    let agent = page("kits/code/agent.md");
    let description = format!(
        "- `code`: {}",
        agent
            .lines()
            .find_map(|l| l.strip_prefix("description: "))
            .unwrap()
            .trim_matches('"')
    );
    let offered = first.body["tools"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|t| t["function"]["name"] == "task")
        .and_then(|t| t["function"]["description"].as_str())
        .unwrap_or_default();
    assert!(
        offered.contains(&description),
        "the task tool does not offer the code agent: {offered}"
    );

    let (state, cause, exit_code, result, head) = wait("the run did not end", async || {
        let info = run_info(&h.store, run).await;
        ended(&info.0).then_some(info)
    })
    .await;
    let (lead, helper) = asked(&h);
    assert_eq!((lead.len(), helper.len()), (4, 1));
    let helper_system = texts(&helper[0].body, &["system", "developer"]).join("\n");
    assert!(helper_system.contains(body(&agent)), "{helper_system}");
    assert!(
        helper_system.contains(page("skills/follow-playbook/worker.md").trim()),
        "the code agent's prompt ends with the shared worker rules: {helper_system}"
    );
    assert!(
        texts(&lead[2].body, &["tool"])
            .join("\n")
            .contains("Three lemons."),
        "the lead did not get the code agent's answer"
    );

    let sandbox = texts(&lead[1].body, &["tool"]).join("\n");
    assert!(
        sandbox.contains("outside-refused") && sandbox.contains("inside-written"),
        "{sandbox}"
    );
    let task_dir = h.task_dir("machine", task);
    assert!(!task_dir.join("outside-proof.txt").exists());
    assert_eq!(
        fs::read_to_string(task_dir.join("work/lemons.txt")).unwrap(),
        "Lemons: 3\n"
    );

    assert_eq!(
        (state.as_str(), cause.as_str(), exit_code),
        ("unverified", REVIEW, Some(0))
    );
    let result = result.expect("the core keeps the memo");
    assert_eq!(result.trim_end(), MEMO.trim_end());
    let memo = RunResult::parse(&result).expect("the core reads the memo");
    assert_eq!(memo.result, Outcome::Done);
    assert_eq!(
        memo.proof,
        [(
            "1".to_owned(),
            "not run: the repository has no test of the count.".to_owned()
        )]
    );
    let head = head.expect("the node pushed the branch");
    assert_eq!(
        lina_node::git(&origin, &["show", &format!("{head}:lemons.txt")]),
        "Lemons: 3"
    );
    assert_eq!(
        lina_node::tip(&origin, &format!("lina/{}", task.0)),
        Some(head)
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_code_handoff_with_proof_rejects_a_pushed_edit_without_steps() {
    use lina_core::goals::{Proof, ProofKind};

    let commit = "printf '3\\n' >> lemons.txt && git add lemons.txt && \
        git -c user.name=Worker -c user.email=worker@example.com commit -qm Count && \
        printf 'result: done\\nstands: Counted\\nnext: Review\\n' > RESULT.md";
    let lead = vec![
        Reply::Asked(
            vec![call("edit", "bash", json!({"command": commit}))],
            usage(100, 20),
        ),
        Reply::Stream(vec!["Committed.".into()], Some(usage(120, 5))),
    ];
    let (h, _gate) = start_on("live_code_steps", kit_model(lead, Vec::new())).await;
    install_library(&h);
    let origin = origin_with_agents(&h.scratch.0);
    let (task, run) = queue_engine(
        &h,
        TaskOpts {
            kind: TaskKind::Code {
                repo: origin.display().to_string(),
                base: None,
            },
            proof: vec![Proof {
                kind: ProofKind::Test,
                what: "the count".into(),
            }],
            done_when: r#"{"command":{"argv":["grep","3","lemons.txt"],"timeout_secs":5}}"#,
            brief: BRIEF,
            ..Default::default()
        },
    )
    .await;
    let (_, token) = h.join("box").await;
    let _node = h.runner("machine", &token, 1, &[]);
    let (state, _, exit, _, head) = wait("the run did not end", async || {
        let info = run_info(&h.store, run).await;
        ended(&info.0).then_some(info)
    })
    .await;
    assert_eq!(exit, Some(0));
    assert!(head.is_some());
    assert_eq!(state, "rejected");
    assert!(
        fs::read_to_string(h.task_dir("machine", task).join("log.txt"))
            .unwrap()
            .contains("missing Steps")
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_live_code_run_whose_task_names_arena_gets_arena_and_no_other_gated_skill() {
    let lead = vec![Reply::Stream(
        vec!["Nothing to report.".into()],
        Some(usage(100, 10)),
    )];
    let (h, _gate) = start_on("live_code_arena", kit_model(lead, Vec::new())).await;
    install_library(&h);
    let origin = origin_with_agents(&h.scratch.0);
    let (task, run) = queue_engine(
        &h,
        TaskOpts {
            kind: TaskKind::Code {
                repo: origin.to_str().unwrap().to_owned(),
                base: None,
            },
            brief: ARENA_BRIEF,
            skills: &["arena"],
            ..Default::default()
        },
    )
    .await;
    let (_, token) = h.join("box").await;
    let _node = h.runner("machine", &token, 1, &[]);

    let first = wait("the engine sent no chat request", async || {
        if let Some(ask) = asked(&h).0.into_iter().next() {
            return Some(Ok(ask));
        }
        let (state, cause, ..) = run_info(&h.store, run).await;
        ended(&state).then(|| Err(format!("{state}: {cause}")))
    })
    .await
    .unwrap_or_else(|ended| panic!("the run ended before it asked: {ended}"));
    let system = texts(&first.body, &["system", "developer"]).join("\n");
    prompt_holds_the_method(&system, &texts(&first.body, &["user"]));
    let (kit, names) = listed(&h, task, &system);
    assert_eq!(names, expected(&["arena"]));
    assert_eq!(folders(&kit), names);
    assert!(names.contains("arena"));
    assert!(!names.contains("swarm") && !names.contains("interrogate"));

    wait("the run did not end", async || {
        ended(&h.run_state(run).await).then_some(())
    })
    .await;
    assert_eq!(asked(&h).0.len(), 1);
}

/// A model whose lead hands out one part per name of `parts`, one after the other, then breaks its answer off; each
/// part's requests are answered by its own name.
fn parts_model(parts: &'static [&'static str], reply: fn(&str, usize) -> Reply) -> Magpie {
    let mark = helper_mark();
    let (mut led, mut tries) = (0, BTreeMap::<&str, usize>::new());
    Magpie::answering(move |req| {
        if from_helper(req, &mark) {
            let asked = texts(&req.body, &["user"]).join("\n");
            let name = parts
                .iter()
                .find(|n| asked.contains(&format!("Part {n}.")))
                .unwrap();
            let n = tries.entry(name).or_default();
            *n += 1;
            return reply(name, *n);
        }
        if !is_worker_ask(req) {
            return Reply::Status(500, "unscripted request".into());
        }
        led += 1;
        match parts.get(led - 1) {
            Some(name) => {
                let args = json!({"context": "Count the lemons.", "tasks": [{"agent": "code", "name": name,
                    "task": format!("Part {name}."), "solutionSpace": "one number"}]});
                Reply::Asked(vec![call(&format!("c{led}"), "task", args)], usage(140, 20))
            }
            None => Reply::Broken(vec!["Half of an answer".into()]),
        }
    })
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_part_whose_model_the_gateway_does_not_serve_is_asked_once_and_ends_failed() {
    let magpie = parts_model(&["unserved"], |_, _| {
        let error = json!({"error": {"message": "synthetic-text", "code": "model_not_found"}});
        Reply::Status(404, error.to_string())
    });
    let (h, _gate) = start_on("live_code_not_served", magpie).await;
    install_library(&h);
    let origin = origin_with_agents(&h.scratch.0);
    let (_, run) = queue_engine(
        &h,
        TaskOpts {
            kind: TaskKind::Code {
                repo: origin.to_str().unwrap().to_owned(),
                base: None,
            },
            brief: BRIEF,
            ..Default::default()
        },
    )
    .await;
    let (_, token) = h.join("box").await;
    let _node = h.runner("machine", &token, 1, &[]);
    wait("the run did not end", async || {
        ended(&h.run_state(run).await).then_some(())
    })
    .await;

    let (lead, part) = asked(&h);
    assert_eq!(part.len(), 1, "the part's model was asked again");
    assert!(lead.len() >= 2, "the lead asked {} times", lead.len());
    let db = super::owner(&h).await;
    let sql = "SELECT model, failed, failure, status FROM public.model_calls
        WHERE run_id = $1 AND purpose = 'subagent'";
    let rows = db
        .query(sql, &[&run.0])
        .await
        .unwrap()
        .iter()
        .map(|r| {
            let kind: Option<String> = r.get(2);
            let status: Option<i16> = r.get(3);
            (r.get::<_, String>(0), r.get::<_, bool>(1), kind, status)
        })
        .collect::<Vec<_>>();
    let model = part[0].body["model"].as_str().unwrap().to_owned();
    let not_served = (model, true, Some("not_served".to_owned()), Some(404));
    assert_eq!(
        rows,
        [not_served],
        "one row of the part, with the gateway's answer"
    );
    let ids =
        "SELECT count(*), count(DISTINCT request_id) FROM public.model_calls WHERE run_id = $1";
    let row = db.query_one(ids, &[&run.0]).await.unwrap();
    let (calls, ids): (i64, i64) = (row.get(0), row.get(1));
    assert_eq!(
        calls,
        i64::try_from(lead.len() + 1).unwrap(),
        "one row per request"
    );
    assert_eq!(ids, calls, "each request has an id of its own");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn each_request_of_a_live_run_is_one_row_with_the_gateways_own_status_and_its_kind() {
    const PARTS: &[&str] = &[
        "overload", "unserved", "absent", "limited", "spent", "denied", "empty", "gone",
    ];
    let magpie = parts_model(PARTS, |name, n| {
        let refusal = |status: u16, code: &str| {
            let error = json!({"error": {"message": "synthetic-text", "code": code}});
            Reply::Status(status, error.to_string())
        };
        match name {
            "overload" if n < 3 => refusal(529, "overloaded_error"),
            "overload" => Reply::Named(
                "model-a-2026-12".into(),
                vec![Part::Text("Three lemons.".into())],
                Some(usage(60, 5)),
            ),
            "unserved" => refusal(404, "model_not_found"),
            "absent" => refusal(404, "no_such_route"),
            "limited" => refusal(429, "slow_down"),
            "spent" => refusal(429, "account_limit"),
            "denied" => refusal(401, "invalid_api_key"),
            "empty" if n == 1 => Reply::Raw("data: [DONE]\n\n".into()),
            "empty" if n == 2 => Reply::Mixed(
                vec![],
                Some(json!({"prompt_tokens": 9, "completion_tokens": 0, "total_tokens": 9})),
            ),
            "empty" => Reply::Mixed(vec![Part::Text("Three lemons.".into())], Some(usage(60, 5))),
            _ => Reply::Gone,
        }
    });
    let (h, _gate) = start_on("live_code_attempts", magpie).await;
    install_library(&h);
    let origin = origin_with_agents(&h.scratch.0);
    let (_, run) = queue_engine(
        &h,
        TaskOpts {
            kind: TaskKind::Code {
                repo: origin.to_str().unwrap().to_owned(),
                base: None,
            },
            brief: BRIEF,
            ..Default::default()
        },
    )
    .await;
    let (_, token) = h.join("box").await;
    let _node = h.runner("machine", &token, 1, &[]);
    wait("the run did not end", async || {
        ended(&h.run_state(run).await).then_some(())
    })
    .await;

    let (lead, helper) = asked(&h);
    let db = super::owner(&h).await;
    let mut rows = attempts_of(&db, run).await;
    assert_eq!(rows.len(), lead.len() + helper.len(), "{rows:?}");
    assert!(
        lead.iter()
            .chain(&helper)
            .all(|r| !r.headers.contains_key("x-lina-request")),
        "the relay passed the engine's request id on to the gateway"
    );
    let failed = |kind: &str, status| (None, Some(kind.to_owned()), status, true);
    let led = (None, None, None, false);
    assert_eq!(
        rows[..4],
        [
            led.clone(),
            failed("transient", Some(529)),
            failed("transient", Some(529)),
            (Some("model-a-2026-12".into()), None, None, false),
        ]
    );
    let (named, failure, status, broke) = rows.pop().unwrap();
    assert_eq!((named, status, broke), (None, None, true));
    assert!(failure.is_some());
    // How often a part asks again is not this test's: its rows all say the same.
    let mut rest = rows.split_off(4);
    rest.dedup();
    let want: Vec<_> = [
        ("not_served", Some(404)),
        ("unknown", Some(404)),
        ("unknown", Some(429)),
        ("quota", Some(429)),
        ("sign_in", Some(401)),
    ]
    .into_iter()
    .flat_map(|(kind, status)| [led.clone(), failed(kind, status)])
    // The empty answer and the one after it read as the lead's own rows do.
    .chain([led.clone(), failed("transient", None)])
    .collect();
    assert_eq!(rest, want);
    let kept: bool = db
        .query_one(
            "SELECT bool_or(to_jsonb(c)::text LIKE '%synthetic-text%') FROM public.model_calls c WHERE run_id = $1",
            &[&run.0],
        )
        .await
        .unwrap()
        .get(0);
    assert!(!kept, "a row keeps the gateway's error text");
}
