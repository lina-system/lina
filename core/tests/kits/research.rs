//! The research kit's contract, on synthetic files only: no network, paid source or signed-in site.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;

use lina_core::goals::kit::Verdict;
use lina_core::goals::kit::research::{self, Config, RERUN_LIMIT};
use lina_core::goals::run_skills::{Folder, GatherError};
use serde_json::{Value, json};
use uuid::Uuid;

const SAMPLE: &str = include_str!("../../../toolbox/kits/research/config.sample.yaml");
const ENTRY: &str = include_str!("../../../toolbox/skills/research-report/SKILL.md");

fn library() -> Folder {
    Folder::read(&Path::new(env!("CARGO_MANIFEST_DIR")).join("../toolbox/skills")).unwrap()
}

fn names(kit: &lina_core::goals::kit::Kit) -> Vec<&str> {
    let mut names: Vec<&str> = kit.skills.skills.iter().map(|s| s.name.as_str()).collect();
    names.sort_unstable();
    names
}

#[test]
fn the_research_kit_is_its_entry_skill_and_the_two_it_lists() {
    let kit = research::research(&library(), &[], Config::sample()).unwrap();
    assert_eq!(names(&kit), ["factchk", "research-report", "sourcechk"]);
    let body = ENTRY.splitn(3, "---\n").nth(2).unwrap();
    assert_eq!(kit.prompt.trim_end(), body.trim_end());
    assert!(kit.agents.is_empty());
    let named = ["research-report", "sourcechk"].map(String::from);
    assert_eq!(
        names(&research::research(&library(), &named, Config::sample()).unwrap()),
        ["factchk", "research-report", "sourcechk"]
    );
}

#[test]
fn a_named_skill_the_research_kit_does_not_give_is_refused() {
    for other in ["follow-playbook", "image-generate", "transcribe", "tdd"] {
        let named = ["research-report", other].map(String::from);
        let err = research::research(&library(), &named, Config::sample()).err();
        assert!(
            matches!(&err, Some(GatherError::Role(n)) if n == other),
            "{other}: {err:?}"
        );
    }
    let named = ["research-report", "no-such-skill"].map(String::from);
    assert!(matches!(
        research::research(&library(), &named, Config::sample()),
        Err(GatherError::Missing(n)) if n == "no-such-skill"
    ));
    assert!(research::asked(&["research-report".into()]));
    assert!(!research::asked(&["sourcechk".into(), "factchk".into()]));
}

#[test]
fn a_folder_without_a_skill_the_kit_lists_is_refused() {
    let root = std::env::temp_dir().join(format!("lina-skills-{}", Uuid::new_v4().simple()));
    fs::create_dir_all(root.join("research-report")).unwrap();
    fs::write(root.join("research-report/SKILL.md"), ENTRY).unwrap();
    let kit = research::research(&Folder::read(&root).unwrap(), &[], Config::sample());
    fs::remove_dir_all(&root).unwrap();
    assert!(matches!(kit, Err(GatherError::Missing(n)) if n == "sourcechk"));
}

#[test]
fn the_sample_config_parses_and_names_no_preferred_source() {
    let config = Config::parse(SAMPLE).unwrap();
    assert!(config.sources.preferred.is_empty());
    assert_eq!(&config, Config::sample());
}

#[test]
fn preferred_sources_follow_the_entry_skill_in_the_prompt() {
    let config = Config::parse(
        "sources:\n  preferred: [\"Harbor Town annual water report\", \"WHO: world water\", \"https://stats.example/water\"]\n",
    )
    .unwrap();
    let kit = research::research(&library(), &[], &config).unwrap();
    assert!(kit.prompt.ends_with(
        "The owner's preferred sources, to search first:\n- Harbor Town annual water report\n- WHO: world water\n- https://stats.example/water\n"
    ));
}

#[test]
fn a_config_adds_nothing_the_manifest_does_not_declare() {
    for config in [
        "sources: {preferred: []}\noutbound: [stats.example]\n",
        "sources: {preferred: []}\nsecrets: [STATS_KEY]\n",
        "sources: {preferred: []}\npaid_tools: [{tool: stats.query}]\n",
        "sources: {preferred: []}\npermissions: [sign_in]\n",
        "sources: {preferred: [], paid: [stats.example]}\n",
        "sources: {preferred: [\"https://owner:secret@stats.example/water\"]}\n",
        "sources: {preferred: [\"ftp://stats.example/water\"]}\n",
        "sources: {preferred: [\"two\\nlines\"]}\n",
        "sources: {preferred: [\"  \"]}\n",
        "sources: {preferred: [false]}\n",
        "sources: {preferred: [42]}\n",
        "sources: {preferred: [null]}\n",
        "sources: {preferred: [\"file:/private/document\"]}\n",
        "sources: {preferred: [\"http:/owner:secret@stats.example\"]}\n",
        "sources: {preferred: [\"ssh://stats.example\"]}\n",
        "sources: {}\n",
        "{}\n",
    ] {
        assert!(Config::parse(config).is_err(), "{config}");
    }
}

/// A made-up town report and field notes, and a sources file whose three claims rest on them: a quoted value, a
/// computed difference and a value from a plain-text source.
fn bundle() -> BTreeMap<String, Vec<u8>> {
    let page = "<html><head><script>var total = \"9,999 mm\";</script></head><body><h1>Harbor Town Water Report</h1>\
        <p>Rainfall in 2024 was <b>1,240</b>&nbsp;mm, up from 1,100 mm in 2023.</p></body></html>";
    let notes = "Field notes.\nThe survey counted   412 wells\nacross the district.\n";
    let report = "# Harbor Town water\n\nRainfall in 2024 was 1,240 mm (Harbor Town Water Report, date unknown, \
        read 2026-12-10), 140 mm more than in 2023. The survey counted 412 wells (Field notes, read 2026-12-10).\n\n\
        | Source | Published | Covers | Read |\n| --- | --- | --- | --- |\n\
        | Harbor Town Water Report | unknown | unknown | 2026-12-10 |\n\
        | Field notes | unknown | unknown | 2026-12-10 |\n";
    [
        ("report.md", report.as_bytes().to_vec()),
        ("sources.json", sources_file(|_| {}).into_bytes()),
        ("sources/water.html", page.as_bytes().to_vec()),
        ("sources/notes.txt", notes.as_bytes().to_vec()),
    ]
    .into_iter()
    .map(|(name, bytes)| (name.to_owned(), bytes))
    .collect()
}

fn sources_file(edit: impl FnOnce(&mut Value)) -> String {
    let source = |id: &str, title: &str, url: &str, capture: &str| {
        json!({"id": id, "title": title, "url": url, "published_on": null, "period_start": null,
            "period_end": null, "read_at": "2026-12-10T09:30:00+09:00", "capture": capture})
    };
    let mut file = json!({
        "sources": [
            source("s1", "Harbor Town Water Report", "https://reports.example/water", "sources/water.html"),
            source("s2", "Field notes", "https://reports.example/notes", "sources/notes.txt"),
        ],
        "claims": [
            {"id": "c1", "evidence": [{"source": "s1", "quote": "Rainfall in 2024 was 1,240 mm, up from 1,100 mm in 2023", "value": "1,240"}]},
            {"id": "c2", "value": "140", "calc": {"expr": "a - b", "digits": 0}, "evidence": [
                {"source": "s1", "quote": "Rainfall in 2024 was 1,240 mm", "value": "1,240", "name": "a"},
                {"source": "s1", "quote": "up from 1,100 mm in 2023", "value": "1,100", "name": "b"}]},
            {"id": "c3", "evidence": [{"source": "s2", "quote": "The survey counted 412 wells", "value": "412"}]}
        ]
    });
    edit(&mut file);
    file.to_string()
}

fn with(name: &str, bytes: Option<&[u8]>) -> BTreeMap<String, Vec<u8>> {
    let mut uploaded = bundle();
    match bytes {
        Some(bytes) => uploaded.insert(name.to_owned(), bytes.to_vec()),
        None => uploaded.remove(name),
    };
    uploaded
}

async fn rerun(uploaded: BTreeMap<String, Vec<u8>>) -> Verdict {
    research::rerun(&library(), uploaded, RERUN_LIMIT).await
}

#[tokio::test]
async fn a_report_whose_claims_hold_in_its_kept_sources_passes() {
    assert_eq!(rerun(bundle()).await, Verdict::Passed);
}

#[tokio::test]
async fn a_bundle_without_a_required_artifact_is_refused() {
    for name in ["report.md", "sources.json"] {
        assert_eq!(
            rerun(with(name, None)).await,
            Verdict::Refused(vec![format!("{name} was not uploaded")])
        );
    }
}

#[tokio::test]
async fn a_report_that_passes_the_read_day_off_as_the_publication_date_is_refused() {
    let report = String::from_utf8(bundle().remove("report.md").unwrap()).unwrap();
    let passed_off = report.replace("| Field notes | unknown |", "| Field notes | 2026-12-10 |");
    assert_ne!(passed_off, report);
    let Verdict::Refused(problems) = rerun(with("report.md", Some(passed_off.as_bytes()))).await
    else {
        panic!("a source's unknown publication date must read as unknown");
    };
    assert_eq!(problems.len(), 1, "{problems:?}");
    assert!(problems[0].starts_with("s2: "), "{problems:?}");
}

#[tokio::test]
async fn a_tampered_quote_fails_its_claim() {
    let tampered = sources_file(|file| {
        file["claims"][0]["evidence"][0]["quote"] = json!("Rainfall in 2024 was 1,420 mm");
        file["claims"][0]["evidence"][0]["value"] = json!("1,420");
    });
    assert_eq!(
        rerun(with("sources.json", Some(tampered.as_bytes()))).await,
        Verdict::Failed(vec!["c1 on s1: the quote is not in the source".into()])
    );
    let page = "<p>Rainfall in 2024 was 1,420 mm, up from 1,100 mm in 2023.</p>";
    assert_eq!(
        rerun(with("sources/water.html", Some(page.as_bytes()))).await,
        Verdict::Failed(vec![
            "c1 on s1: the quote is not in the source".into(),
            "c2 on s1: the quote is not in the source".into(),
        ])
    );
}

#[tokio::test]
async fn a_computed_value_that_differs_fails_its_claim() {
    let wrong = sources_file(|file| file["claims"][1]["value"] = json!("150"));
    assert_eq!(
        rerun(with("sources.json", Some(wrong.as_bytes()))).await,
        Verdict::Failed(vec![
            "c2: the value 150 differs from the computed 140".into()
        ])
    );
}

#[tokio::test]
async fn a_key_claim_that_rests_on_one_origin_fails_unless_it_is_first_hand() {
    let key = |first_hand: bool| {
        sources_file(|file| {
            file["sources"][0]["origin"] = json!("Harbor Town");
            file["sources"][0]["first_hand"] = json!(first_hand);
            file["claims"][0]["key"] = json!(true);
            file["claims"][0]["counter"] =
                json!({"search": "Harbor Town 2024 rainfall wrong", "read": ["s2"], "holds": true});
        })
    };
    assert_eq!(
        rerun(with("sources.json", Some(key(false).as_bytes()))).await,
        Verdict::Failed(vec![
            "c1: its sources share one origin, and none is first-hand".into()
        ])
    );
    assert_eq!(
        rerun(with("sources.json", Some(key(true).as_bytes()))).await,
        Verdict::Passed
    );
}

#[tokio::test]
async fn a_source_without_its_kept_copy_does_not_open() {
    assert_eq!(
        rerun(with("sources/notes.txt", None)).await,
        Verdict::Failed(vec![
            "c3 on s2: did not open: the copy sources/notes.txt was not uploaded".into()
        ])
    );
    let unkept = sources_file(|file| {
        file["sources"][1]
            .as_object_mut()
            .unwrap()
            .remove("capture");
    });
    assert_eq!(
        rerun(with("sources.json", Some(unkept.as_bytes()))).await,
        Verdict::Failed(vec![
            "c3 on s2: did not open: the run kept no copy of this source".into()
        ])
    );
}

#[tokio::test]
async fn a_kept_copy_outside_the_result_folder_does_not_open() {
    for capture in [
        "../rerun.mjs",
        "/etc/hosts",
        "sources/../sources/notes.txt",
        "sources\\notes.txt",
    ] {
        let escaping = sources_file(|file| file["sources"][1]["capture"] = json!(capture));
        assert_eq!(
            rerun(with("sources.json", Some(escaping.as_bytes()))).await,
            Verdict::Failed(vec![
                "c3 on s2: did not open: the copy is not a path inside the result folder".into()
            ]),
            "{capture}"
        );
    }
}

#[tokio::test]
async fn a_claim_cannot_rest_on_the_result_s_own_files() {
    for capture in ["sources.json", "report.md"] {
        let circular = sources_file(|file| file["sources"][1]["capture"] = json!(capture));
        assert_eq!(
            rerun(with("sources.json", Some(circular.as_bytes()))).await,
            Verdict::Failed(vec![
                "c3 on s2: did not open: the copy is one of the result's own artifacts".into()
            ]),
            "{capture}"
        );
    }
}

#[tokio::test]
async fn a_sources_file_that_does_not_parse_is_refused() {
    let Verdict::Refused(problems) = rerun(with("sources.json", Some(b"{\"sources\": ["))).await
    else {
        panic!("a broken sources file is refused");
    };
    assert!(
        problems[0].starts_with("cannot read sources.json"),
        "{problems:?}"
    );
}

#[tokio::test]
async fn an_upload_named_outside_the_result_folder_is_refused_before_anything_runs() {
    for name in [
        "../escape.html",
        "/etc/passwd",
        "sources/../../escape",
        "a\0b",
        "sources//notes.txt",
        "",
        "..\\up",
    ] {
        assert_eq!(
            rerun(with(name, Some(b"<p>x</p>"))).await,
            Verdict::Refused(vec![format!(
                "{name:?} is not a path inside the result folder"
            )]),
            "{name:?}"
        );
    }
}

#[tokio::test]
async fn an_uploaded_script_is_never_the_one_that_runs() {
    let passes =
        b"export async function main() { return { code: 0, out: { result: 'passed' } }; }\n\
        process.stdout.write('{\"result\":\"passed\"}'); process.exitCode = 0;\n";
    let tampered = sources_file(|file| file["claims"][2]["evidence"][0]["value"] = json!("413"));
    let mut uploaded = with("sources.json", Some(tampered.as_bytes()));
    for name in [
        "check.mjs",
        "rerun.mjs",
        "scripts/check.mjs",
        "sourcechk/scripts/check.mjs",
        "skill/scripts/check.mjs",
    ] {
        uploaded.insert(name.to_owned(), passes.to_vec());
    }
    let Verdict::Refused(problems) = rerun(uploaded).await else {
        panic!("the pinned check judged the uploads");
    };
    assert_eq!(
        problems,
        ["c3.evidence[0]: the value is not inside its quote"]
    );
}

/// A skills folder whose `sourcechk` check is the given module, to see how the core reads a check that misbehaves.
struct Skills(PathBuf);

impl Skills {
    fn with_check(module: &str) -> Self {
        let root = std::env::temp_dir().join(format!("lina-skills-{}", Uuid::new_v4().simple()));
        fs::create_dir_all(root.join("sourcechk/scripts")).unwrap();
        fs::write(
            root.join("sourcechk/SKILL.md"),
            "---\nname: sourcechk\ndescription: \"A stand-in.\"\n---\nA stand-in.\n",
        )
        .unwrap();
        fs::write(root.join("sourcechk/scripts/check.mjs"), module).unwrap();
        Skills(root)
    }
}

impl Drop for Skills {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[tokio::test]
async fn an_unsafe_upload_is_refused_before_the_check_runs() {
    let marker = std::env::temp_dir().join(format!("lina-ran-{}", Uuid::new_v4().simple()));
    let skills = Skills::with_check(&format!(
        "import {{ writeFileSync }} from 'node:fs';\nwriteFileSync({:?}, 'ran');\n\
         export async function main() {{ return {{ code: 0, out: {{ result: 'passed' }} }}; }}\n",
        marker.to_str().unwrap()
    ));
    let folder = Folder::read(&skills.0).unwrap();
    let unsafe_name = with("../escape.html", Some(b"<p>x</p>"));
    assert!(matches!(
        research::rerun(&folder, unsafe_name, RERUN_LIMIT).await,
        Verdict::Refused(_)
    ));
    assert!(!marker.exists(), "the check ran on a refused upload");
    assert_eq!(
        research::rerun(&folder, bundle(), RERUN_LIMIT).await,
        Verdict::Passed
    );
    assert!(marker.exists(), "the stand-in check marks each run");
    fs::remove_file(&marker).unwrap();
}

#[tokio::test]
async fn a_check_that_crashes_overruns_or_disagrees_is_never_a_pass() {
    for (module, limit, found) in [
        (
            "export async function main() { throw new Error('crash'); }\n",
            RERUN_LIMIT,
            "the check exited 1 with no result that agrees",
        ),
        (
            "export async function main() { return { code: 0, out: { result: 'failed' } }; }\n",
            RERUN_LIMIT,
            "the check exited 0 with no result that agrees",
        ),
        (
            "export async function main() { return { code: 1, out: { result: 'passed' } }; }\n",
            RERUN_LIMIT,
            "the check exited 1 with no result that agrees",
        ),
        (
            "export async function main() { setInterval(() => {}, 1000); return new Promise(() => {}); }\n",
            Duration::from_secs(2),
            "the check did not end within 2s",
        ),
    ] {
        let skills = Skills::with_check(module);
        let folder = Folder::read(&skills.0).unwrap();
        assert_eq!(
            research::rerun(&folder, bundle(), limit).await,
            Verdict::Broken(found.into()),
            "{module}"
        );
    }
}
