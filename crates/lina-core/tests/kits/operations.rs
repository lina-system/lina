//! The operations kit's contract, on synthetic files only: no service is stopped or restarted, and nothing reaches a
//! network or a paid tool.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;

use lina_core::goals::kit::Verdict;
use lina_core::goals::kit::operations::{self, Config, RERUN_LIMIT};
use lina_core::goals::run_skills::{Folder, GatherError};
use serde_json::{Value, json};
use uuid::Uuid;

const SAMPLE: &str = include_str!("../../../../library/kits/operations/config.sample.yaml");
const ENTRY: &str = include_str!("../../../../library/skills/operations-change/SKILL.md");

fn library() -> Folder {
    Folder::read(&Path::new(env!("CARGO_MANIFEST_DIR")).join("../../library/skills")).unwrap()
}

fn names(kit: &lina_core::goals::kit::Kit) -> Vec<&str> {
    let mut names: Vec<&str> = kit.skills.skills.iter().map(|s| s.name.as_str()).collect();
    names.sort_unstable();
    names
}

const GIVEN: [&str; 5] = [
    "blast-radius",
    "operations-change",
    "operations-health",
    "principle-make-operations-idempotent",
    "principle-prove-it-works",
];

#[test]
fn the_operations_kit_is_its_entry_skill_and_the_four_it_lists() {
    let kit = operations::operations(&library(), &[], Config::sample()).unwrap();
    assert_eq!(names(&kit), GIVEN);
    let body = ENTRY.splitn(3, "---\n").nth(2).unwrap();
    assert!(kit.prompt.starts_with(body.trim_end()));
    assert!(
        kit.prompt
            .ends_with("\n\nThe owner's recover_within_seconds: 300\n")
    );
    assert!(kit.agents.is_empty());
    let named = ["operations-change", "operations-health"].map(String::from);
    assert_eq!(
        names(&operations::operations(&library(), &named, Config::sample()).unwrap()),
        GIVEN
    );
}

#[test]
fn a_named_skill_the_operations_kit_does_not_give_is_refused() {
    for other in ["follow-playbook", "research-report", "sourcechk", "tdd"] {
        let named = ["operations-change", other].map(String::from);
        let err = operations::operations(&library(), &named, Config::sample()).err();
        assert!(
            matches!(&err, Some(GatherError::Role(n)) if n == other),
            "{other}: {err:?}"
        );
    }
    let named = ["operations-change", "no-such-skill"].map(String::from);
    assert!(matches!(
        operations::operations(&library(), &named, Config::sample()),
        Err(GatherError::Missing(n)) if n == "no-such-skill"
    ));
    assert!(operations::asked(&["operations-change".into()]));
    assert!(!operations::asked(&[
        "operations-health".into(),
        "blast-radius".into()
    ]));
}

#[test]
fn a_folder_without_a_skill_the_kit_lists_is_refused() {
    let root = std::env::temp_dir().join(format!("lina-skills-{}", Uuid::new_v4().simple()));
    fs::create_dir_all(root.join("operations-change")).unwrap();
    fs::write(root.join("operations-change/SKILL.md"), ENTRY).unwrap();
    let kit = operations::operations(&Folder::read(&root).unwrap(), &[], Config::sample());
    fs::remove_dir_all(&root).unwrap();
    assert!(matches!(kit, Err(GatherError::Missing(_))));
}

#[test]
fn the_sample_config_parses_and_names_no_machine_or_service() {
    let config = Config::parse(SAMPLE).unwrap();
    assert!(config.machines.is_empty() && config.services.is_empty());
    assert_eq!(config.thresholds.recover_within_seconds.get(), 300);
    assert_eq!(&config, Config::sample());
}

#[test]
fn the_owner_s_machines_and_services_follow_the_entry_skill_in_the_prompt() {
    let config = Config::parse(
        "machines: [home-server, nas]\n\
         services: [{name: web, machine: home-server, check: http}, {name: backup, machine: nas, check: last-run}]\n\
         thresholds: {recover_within_seconds: 90}\n",
    )
    .unwrap();
    let kit = operations::operations(&library(), &[], &config).unwrap();
    assert!(kit.prompt.ends_with(
        "The owner's machines: home-server, nas\n\
         The owner's services, each with the health check that shows it is up:\n\
         - web on home-server, checked by http\n\
         - backup on nas, checked by last-run\n\
         The owner's recover_within_seconds: 90\n"
    ));
}

#[test]
fn a_config_adds_nothing_the_manifest_does_not_declare() {
    let base = "machines: [nas]\nservices: [{name: web, machine: nas, check: http}]\n\
                thresholds: {recover_within_seconds: 60}\n";
    assert!(Config::parse(base).is_ok());
    for config in [
        format!("{base}outbound: [status.example]\n"),
        format!("{base}secrets: [NAS_PASSWORD]\n"),
        format!("{base}paid_tools: [{{tool: gpu.rent}}]\n"),
        format!("{base}permissions: [reboot]\n"),
        format!("{base}ask_first: []\n"),
        "machines: [nas]\nservices: [{name: web, machine: nas, check: http, host: status.example}]\n\
         thresholds: {recover_within_seconds: 60}\n"
            .to_owned(),
        "machines: [nas]\nservices: [{name: web, machine: nas, check: http, secret: NAS_KEY}]\n\
         thresholds: {recover_within_seconds: 60}\n"
            .to_owned(),
        "machines: [nas]\nservices: []\nthresholds: {recover_within_seconds: 60, spend: 5}\n".to_owned(),
        "machines: [nas]\nservices: [{name: web, machine: other, check: http}]\n\
         thresholds: {recover_within_seconds: 60}\n"
            .to_owned(),
        "machines: [nas]\nservices: [{name: web, machine: nas, check: http}, {name: web, machine: nas, check: tcp}]\n\
         thresholds: {recover_within_seconds: 60}\n"
            .to_owned(),
        "machines: [\"https://nas.example\"]\nservices: []\nthresholds: {recover_within_seconds: 60}\n".to_owned(),
        "machines: [nas]\nservices: [{name: \"web app\", machine: nas, check: http}]\n\
         thresholds: {recover_within_seconds: 60}\n"
            .to_owned(),
        "machines: [nas]\nservices: [{name: web, machine: nas}]\nthresholds: {recover_within_seconds: 60}\n"
            .to_owned(),
        "machines: [123]\nservices: []\nthresholds: {recover_within_seconds: 60}\n".to_owned(),
        "machines: []\nservices: []\nthresholds: {recover_within_seconds: 0}\n".to_owned(),
        "machines: []\nservices: []\nthresholds: {recover_within_seconds: -1}\n".to_owned(),
        "machines: []\nservices: []\nthresholds: {recover_within_seconds: \"60\"}\n".to_owned(),
        "machines: []\nservices: []\nthresholds: {}\n".to_owned(),
        "machines: []\nservices: []\n".to_owned(),
        "{}\n".to_owned(),
    ] {
        assert!(Config::parse(&config).is_err(), "{config}");
    }
}

fn health(at: &str, checks: Value, rolled_back: Option<bool>) -> Vec<u8> {
    let mut file = json!({"taken_at": at, "checks": checks});
    if let Some(rolled_back) = rolled_back {
        file["rolled_back"] = json!(rolled_back);
    }
    file.to_string().into_bytes()
}

/// A web service whose config was changed: the health before, a short note of the change, and the health after.
fn bundle() -> BTreeMap<String, Vec<u8>> {
    let change = "# Raise the web worker count\n\nOn home-server, web: workers 2 to 4. Restarted web once (this run, \
        for its task) after its two open requests ended. Undo: restore web.conf.bak and restart.\n";
    [
        ("change.md", change.as_bytes().to_vec()),
        (
            "health-before.json",
            health(
                "2026-12-15T10:00:00+09:00",
                json!([{"service": "web", "check": "http", "healthy": true, "detail": "HTTP 200 in 120 ms"}]),
                None,
            ),
        ),
        (
            "health-after.json",
            health(
                "2026-12-15T10:04:30+09:00",
                json!([{"service": "web", "check": "http", "healthy": true, "detail": "HTTP 200 in 85 ms"}]),
                Some(false),
            ),
        ),
    ]
    .into_iter()
    .map(|(name, bytes)| (name.to_owned(), bytes))
    .collect()
}

fn with(name: &str, bytes: Option<Vec<u8>>) -> BTreeMap<String, Vec<u8>> {
    let mut uploaded = bundle();
    match bytes {
        Some(bytes) => uploaded.insert(name.to_owned(), bytes),
        None => uploaded.remove(name),
    };
    uploaded
}

fn after(checks: Value, rolled_back: bool) -> BTreeMap<String, Vec<u8>> {
    with(
        "health-after.json",
        Some(health(
            "2026-12-15T10:04:30+09:00",
            checks,
            Some(rolled_back),
        )),
    )
}

async fn rerun(uploaded: BTreeMap<String, Vec<u8>>) -> Verdict {
    operations::rerun(&library(), uploaded, RERUN_LIMIT).await
}

#[tokio::test]
async fn a_change_whose_service_is_healthy_after_passes() {
    assert_eq!(rerun(bundle()).await, Verdict::Passed);
}

#[tokio::test]
async fn a_bundle_without_a_required_artifact_is_refused() {
    for name in ["change.md", "health-before.json", "health-after.json"] {
        assert_eq!(
            rerun(with(name, None)).await,
            Verdict::Refused(vec![format!("{name} was not uploaded")])
        );
    }
}

#[tokio::test]
async fn a_service_unhealthy_after_the_change_fails() {
    let unhealthy =
        json!([{"service": "web", "check": "http", "healthy": false, "detail": "HTTP 502"}]);
    assert_eq!(
        rerun(after(unhealthy, false)).await,
        Verdict::Failed(vec![
            "web/http: not healthy after the change: HTTP 502".into()
        ])
    );
}

#[tokio::test]
async fn a_rolled_back_change_fails_even_when_healthy_again() {
    let healthy = json!([{"service": "web", "check": "http", "healthy": true}]);
    assert_eq!(
        rerun(after(healthy, true)).await,
        Verdict::Failed(vec![
            "the change was rolled back, so it is not proven".into()
        ])
    );
}

#[tokio::test]
async fn health_files_that_name_other_checks_are_refused() {
    for (service, check) in [("api", "http"), ("web", "tcp")] {
        let other = json!([{"service": service, "check": check, "healthy": true}]);
        assert_eq!(
            rerun(after(other, false)).await,
            Verdict::Refused(vec![
                "web/http is in health-before.json and not in health-after.json".into(),
                format!("{service}/{check} is in health-after.json and not in health-before.json"),
            ]),
            "{service}/{check}"
        );
    }
}

#[tokio::test]
async fn an_after_taken_before_the_before_is_refused() {
    let checks = json!([{"service": "web", "check": "http", "healthy": true}]);
    let earlier = with(
        "health-after.json",
        Some(health("2026-12-15T00:59:59Z", checks.clone(), Some(false))),
    );
    assert_eq!(
        rerun(earlier).await,
        Verdict::Refused(vec![
            "health-after.json: taken_at is earlier than the taken_at of health-before.json".into()
        ])
    );
    let same_instant = with(
        "health-after.json",
        Some(health("2026-12-15T01:00:00Z", checks.clone(), Some(false))),
    );
    assert_eq!(rerun(same_instant).await, Verdict::Passed);
    let no_offset = with(
        "health-after.json",
        Some(health("2026-12-15T10:04:30", checks, Some(false))),
    );
    assert!(matches!(rerun(no_offset).await, Verdict::Refused(_)));
}

#[tokio::test]
async fn a_health_file_that_does_not_parse_is_refused() {
    let Verdict::Refused(problems) =
        rerun(with("health-after.json", Some(b"{\"checks\": [".to_vec()))).await
    else {
        panic!("a broken health file is refused");
    };
    assert_eq!(problems.len(), 1);
    assert!(
        problems[0].starts_with("health-after.json: is not JSON"),
        "{problems:?}"
    );
}

#[tokio::test]
async fn an_upload_named_outside_the_result_folder_is_refused_before_anything_runs() {
    for name in [
        "../health-after.json",
        "/etc/passwd",
        "notes/../../escape",
        "a\0b",
        "notes//change.md",
        "",
        "..\\up",
    ] {
        assert_eq!(
            rerun(with(name, Some(b"{}".to_vec()))).await,
            Verdict::Refused(vec![format!(
                "{name:?} is not a path inside the result folder"
            )]),
            "{name:?}"
        );
    }
    assert_eq!(
        rerun(with("change.md/notes.txt", Some(b"x".to_vec()))).await,
        Verdict::Refused(vec!["\"change.md\" is both a file and a folder".into()])
    );
}

#[tokio::test]
async fn an_uploaded_script_is_never_the_one_that_runs() {
    let passes = b"process.stdout.write('{\"result\":\"passed\"}'); process.exitCode = 0;\n";
    let unhealthy = json!([{"service": "web", "check": "http", "healthy": false}]);
    let mut uploaded = after(unhealthy, false);
    for name in [
        "check.mjs",
        "scripts/check.mjs",
        "operations-health/scripts/check.mjs",
        "skill/scripts/check.mjs",
    ] {
        uploaded.insert(name.to_owned(), passes.to_vec());
    }
    assert_eq!(
        rerun(uploaded).await,
        Verdict::Failed(vec!["web/http: not healthy after the change".into()])
    );
}

#[tokio::test]
async fn the_reasons_of_a_failed_check_are_bounded() {
    let detail = "x".repeat(10_000);
    let checks: Vec<Value> = (0..200)
        .map(|i| json!({"service": format!("s{i}"), "check": "http", "healthy": false, "detail": detail}))
        .collect();
    let mut uploaded = after(Value::Array(checks.clone()), true);
    let before: Vec<Value> = checks
        .iter()
        .map(|c| json!({"service": c["service"], "check": "http", "healthy": true}))
        .collect();
    uploaded.insert(
        "health-before.json".into(),
        health("2026-12-15T10:00:00+09:00", Value::Array(before), None),
    );
    let Verdict::Failed(reasons) = rerun(uploaded).await else {
        panic!("unhealthy checks fail");
    };
    assert_eq!(reasons.len(), 51);
    assert_eq!(
        reasons[0], "the change was rolled back, so it is not proven",
        "the rollback survives the bound"
    );
    assert_eq!(reasons[50], "and 151 more");
    assert!(reasons.iter().all(|r| r.chars().count() <= 303));
}

/// A skills folder whose `operations-health` check is the given module, to see how the core reads a check that
/// misbehaves.
struct Skills(PathBuf);

impl Skills {
    fn with_check(module: &str) -> Self {
        let root = std::env::temp_dir().join(format!("lina-skills-{}", Uuid::new_v4().simple()));
        fs::create_dir_all(root.join("operations-health/scripts")).unwrap();
        fs::write(
            root.join("operations-health/SKILL.md"),
            "---\nname: operations-health\ndescription: \"A stand-in.\"\n---\nA stand-in.\n",
        )
        .unwrap();
        fs::write(root.join("operations-health/scripts/check.mjs"), module).unwrap();
        Skills(root)
    }
}

impl Drop for Skills {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

const PASSES: &str =
    "process.stdout.write(JSON.stringify({ result: 'passed' })); process.exitCode = 0;\n";

#[tokio::test]
async fn the_check_runs_from_the_result_folder_with_no_argument_and_only_path() {
    // macOS CoreFoundation adds __CF_USER_TEXT_ENCODING to every process it starts, even from an empty environment.
    let allowed: &[&str] = if cfg!(target_os = "macos") {
        &["PATH", "__CF_USER_TEXT_ENCODING"]
    } else {
        &["PATH"]
    };
    let parent: Vec<String> = std::env::vars_os()
        .map(|(key, _)| key.to_string_lossy().into_owned())
        .filter(|key| !allowed.contains(&key.as_str()))
        .collect();
    assert!(
        parent.iter().any(|key| key == "CARGO_MANIFEST_DIR"),
        "cargo gives the test process variables the check must not see"
    );
    let skills = Skills::with_check(&format!(
        "import {{ readFileSync }} from 'node:fs';\n\
         const allowed = {allowed};\n\
         const parent = {parent};\n\
         const env = Object.keys(process.env).sort();\n\
         const seen = {{ args: process.argv.slice(2), env, inherited: parent.filter((key) => key in process.env),\n\
           change: readFileSync('change.md', 'utf8').length > 0 }};\n\
         const ok = seen.args.length === 0 && env.includes('PATH') && env.every((key) => allowed.includes(key))\n\
           && seen.inherited.length === 0 && seen.change;\n\
         process.stdout.write(JSON.stringify(ok ? {{ result: 'passed' }} : {{ result: 'invalid', problems: [JSON.stringify(seen)] }}));\n\
         process.exitCode = ok ? 0 : 2;\n",
        allowed = serde_json::to_string(allowed).unwrap(),
        parent = serde_json::to_string(&parent).unwrap(),
    ));
    let folder = Folder::read(&skills.0).unwrap();
    assert_eq!(
        operations::rerun(&folder, bundle(), RERUN_LIMIT).await,
        Verdict::Passed
    );
}

#[tokio::test]
async fn an_unsafe_upload_is_refused_before_the_check_runs() {
    let marker = std::env::temp_dir().join(format!("lina-ran-{}", Uuid::new_v4().simple()));
    let skills = Skills::with_check(&format!(
        "import {{ writeFileSync }} from 'node:fs';\nwriteFileSync({:?}, 'ran');\n{PASSES}",
        marker.to_str().unwrap()
    ));
    let folder = Folder::read(&skills.0).unwrap();
    let unsafe_name = with("../escape.json", Some(b"{}".to_vec()));
    assert!(matches!(
        operations::rerun(&folder, unsafe_name, RERUN_LIMIT).await,
        Verdict::Refused(_)
    ));
    assert!(!marker.exists(), "the check ran on a refused upload");
    assert_eq!(
        operations::rerun(&folder, bundle(), RERUN_LIMIT).await,
        Verdict::Passed
    );
    assert!(marker.exists(), "the stand-in check marks each run");
    fs::remove_file(&marker).unwrap();
}

#[tokio::test]
async fn a_check_that_crashes_overruns_or_disagrees_is_never_a_pass() {
    for (module, limit, found) in [
        (
            "throw new Error('crash');\n",
            RERUN_LIMIT,
            "the check exited 1 with no result that agrees",
        ),
        (
            "process.stdout.write(JSON.stringify({ result: 'failed' })); process.exitCode = 0;\n",
            RERUN_LIMIT,
            "the check exited 0 with no result that agrees",
        ),
        (
            "process.stdout.write(JSON.stringify({ result: 'passed' })); process.exitCode = 1;\n",
            RERUN_LIMIT,
            "the check exited 1 with no result that agrees",
        ),
        (
            "setInterval(() => {}, 1000);\n",
            Duration::from_secs(2),
            "the check did not end within 2s",
        ),
    ] {
        let skills = Skills::with_check(module);
        let folder = Folder::read(&skills.0).unwrap();
        assert_eq!(
            operations::rerun(&folder, bundle(), limit).await,
            Verdict::Broken(found.into()),
            "{module}"
        );
    }
}
