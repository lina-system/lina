//! `lina-core goals grade` on invented runs: the real checks, the blind review and the table (docs/core/grade.md).

#[allow(dead_code)]
mod support;

use std::collections::BTreeMap;
use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::{self, Command, Output};
use std::sync::{Arc, Mutex};
use std::{fs, thread};

use lina_mock_magpie::{Magpie, Reply};
use serde_json::{Value, json};

const KEY: &str = "synthetic-magpie-key";
/// A whole 1 by 1 PNG.
const PNG: &[u8] = b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR\0\0\0\x01\0\0\0\x01\x08\x06\0\0\0\x1f\x15\xc4\x89\0\0\0\nIDATx\x9cc\0\x01\0\0\x05\0\x01\r\n-\xb4\0\0\0\0IEND\xaeB`\x82";
/// A whole 1 by 1 JPEG with no metadata.
const JPEG: &[u8] = include_bytes!("fixtures/grade/page.jpg");
const HOURS: &str = "<html><body><h1>Reading room</h1><p>Open from 9:00&nbsp;to 17:30 on weekdays.</p></body></html>";
/// A result that carries this word is one the invented reviewer finds short of its first done-when item.
const SHORT: &str = "PARTIAL";

struct Env {
    db: support::Database,
    set: PathBuf,
    dir: PathBuf,
    runs: PathBuf,
    out: PathBuf,
}

impl Drop for Env {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.dir);
    }
}

impl Env {
    fn new(name: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("lina-grade-{name}-{}", process::id()));
        let _ = fs::remove_dir_all(&dir);
        let (runs, out) = (dir.join("runs"), dir.join("out"));
        fs::create_dir_all(&runs).unwrap();
        Self {
            db: support::database(name),
            set: fixture(),
            dir,
            runs,
            out,
        }
    }

    /// Writes one run's folder: its `run.json`, its RESULT.md and its other files.
    fn run(&self, name: &str, meta: Value, result: &str, files: &[(&str, &[u8])]) -> PathBuf {
        let dir = self.runs.join(name);
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("run.json"), meta.to_string()).unwrap();
        fs::write(dir.join("RESULT.md"), result).unwrap();
        for (file, bytes) in files {
            let path = dir.join(file);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, bytes).unwrap();
        }
        dir
    }

    fn grade(&self, reviewer: &Magpie) -> Output {
        Command::new(env!("CARGO_BIN_EXE_lina-core"))
            .args(["goals", "grade"])
            .arg(&self.set)
            .args([&self.runs, &self.out])
            .env("LINA_STORE_DSN", self.db.app_dsn())
            .env("MAGPIE_API_KEY", KEY)
            .env("MAGPIE_BASE_URL", reviewer.base_url())
            .output()
            .unwrap()
    }

    fn graded(&self, reviewer: &Magpie) -> Value {
        let out = self.grade(reviewer);
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        serde_json::from_slice(&fs::read(self.out.join("grades.json")).unwrap()).unwrap()
    }

    fn table(&self) -> String {
        fs::read_to_string(self.out.join("table.md")).unwrap()
    }
}

fn fixture() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/grade")
}

fn meta(goal: &str, maker: Value, result: &[&str], uploaded: &[&str]) -> Value {
    json!({"goal": goal, "maker": maker, "tokens": 1000, "seconds": 60.0, "result": result, "uploaded": uploaded})
}

fn lina(judge: &str, playbook: &str) -> Value {
    json!({"lina": {"judge": judge, "playbook": playbook}})
}

fn done(proofs: &[&str], extra: &str, body: &str) -> String {
    let mut head = String::from("result: done\nstands: Finished.\nnext: Nothing.\n");
    for (i, p) in proofs.iter().enumerate() {
        head.push_str(&format!("proof {}: {p}\n", i + 1));
    }
    format!("{head}{extra}\n{body}\n")
}

/// The invented reviewer: every item met with a place and grade 4, except the first item and grade 2 for a result
/// that carries `SHORT`. Each request's message is kept.
fn reviewer(seen: Arc<Mutex<Vec<Value>>>) -> Magpie {
    Magpie::answering(move |req| {
        let content = req.body["messages"].as_array().unwrap().last().unwrap()["content"]
            .as_str()
            .unwrap();
        let message: Value = serde_json::from_str(content).unwrap();
        let items = message["done_when"].as_array().unwrap().len();
        let mut reply = serde_json::Map::new();
        for (label, text) in message["results"].as_object().unwrap() {
            let short = text.as_str().unwrap().contains(SHORT);
            let marks: Vec<Value> = (0..items)
                .map(|i| {
                    if short && i == 0 {
                        json!({"met": false, "where": ""})
                    } else {
                        json!({"met": true, "where": "the first line"})
                    }
                })
                .collect();
            reply.insert(label.clone(), json!({"items": marks, "grade": if short { 2 } else { 4 }, "reason": "Read in full."}));
        }
        seen.lock().unwrap().push(message);
        Reply::Stream(vec![Value::Object(reply).to_string()], None)
    })
}

fn run_of<'a>(graded: &'a Value, goal: &str, run: &str) -> &'a Value {
    let goal = graded["goals"]
        .as_array()
        .unwrap()
        .iter()
        .find(|g| g["goal"] == goal)
        .unwrap();
    goal["runs"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["run"] == run)
        .unwrap()
}

fn outcomes(run: &Value) -> BTreeMap<String, String> {
    run["checks"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| {
            (
                c["check"].as_str().unwrap().to_owned(),
                c["outcome"].as_str().unwrap().to_owned(),
            )
        })
        .collect()
}

fn git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .env("GIT_AUTHOR_NAME", "Grader")
        .env("GIT_AUTHOR_EMAIL", "grader@example.invalid")
        .env("GIT_COMMITTER_NAME", "Grader")
        .env("GIT_COMMITTER_EMAIL", "grader@example.invalid")
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout).unwrap().trim().to_owned()
}

/// A run of the feature goal: the invented project with `base` written over it, then one commit that writes `change`.
fn feature_run(
    env: &Env,
    name: &str,
    maker: Value,
    base: &[(&str, &str)],
    change: &[(&str, &str)],
    body: &str,
) {
    let dir = env.run(
        name,
        Value::Null,
        &done(&["tests/sub.sh"], "", body),
        &[("summary.md", body.as_bytes())],
    );
    let repo = dir.join("repo");
    fs::create_dir_all(repo.join("tests")).unwrap();
    for file in ["tally.sh", "run-tests.sh", "lint.sh", "tests/add.sh"] {
        fs::copy(fixture().join("project").join(file), repo.join(file)).unwrap();
    }
    let mut revs = Vec::new();
    for (i, files) in [base, change].into_iter().enumerate() {
        if i == 0 {
            git(&repo, &["init", "--quiet"]);
        }
        for (file, text) in files {
            fs::write(repo.join(file), text).unwrap();
        }
        git(&repo, &["add", "."]);
        git(
            &repo,
            &[
                "commit",
                "--quiet",
                "-m",
                if i == 0 { "base" } else { "change" },
            ],
        );
        revs.push(git(&repo, &["rev-parse", "HEAD"]));
    }
    let mut m = meta("feature", maker, &["summary.md"], &[]);
    m["repository"] = json!({"path": "repo", "base": revs[0], "head": revs[1]});
    fs::write(dir.join("run.json"), m.to_string()).unwrap();
}

const SUBTRACTS: &str = "add() { echo $(($1 + $2)); }\nsub() { echo $(($1 - $2)); }\n";
const SUB_TEST: &str = ". ./tally.sh\n[ \"$(sub 5 3)\" = 2 ]\n";

#[test]
fn a_feature_passes_only_when_its_new_tests_fail_without_the_change() {
    let env = Env::new("feature");
    feature_run(
        &env,
        "kept",
        lina("off", "follow"),
        &[],
        &[("tally.sh", SUBTRACTS), ("tests/sub.sh", SUB_TEST)],
        "Subtraction added.",
    );
    // The new test checks addition again, so it passes on the base too.
    let hollow = ". ./tally.sh\n[ \"$(add 1 1)\" = 2 ]\n";
    feature_run(
        &env,
        "hollow",
        lina("off", "named"),
        &[],
        &[("tally.sh", SUBTRACTS), ("tests/sub.sh", hollow)],
        "Subtraction added.",
    );
    // The change breaks the project's own lint, which passes on the base.
    let spaced = "add() { echo $(($1 + $2)); }\nsub() { echo $(($1 - $2)); } \n";
    feature_run(
        &env,
        "linted",
        lina("on", "follow"),
        &[],
        &[("tally.sh", spaced), ("tests/sub.sh", SUB_TEST)],
        "Subtraction added.",
    );
    feature_run(
        &env,
        "other",
        json!("reference"),
        &[],
        &[("tally.sh", SUBTRACTS), ("tests/sub.sh", SUB_TEST)],
        "Subtraction added, PARTIAL.",
    );
    let graded = env.graded(&reviewer(Arc::default()));

    let kept = run_of(&graded, "feature", "kept");
    assert_eq!(kept["verdict"], "pass", "{kept}");
    assert_eq!(kept["reference_grade"], 2);
    let hollow = run_of(&graded, "feature", "hollow");
    assert_eq!(hollow["verdict"], "product_failure");
    assert_eq!(
        outcomes(hollow)["the new tests fail without the change"],
        "fail"
    );
    assert_eq!(
        outcomes(hollow)["the new tests pass with the change"],
        "pass"
    );
    let linted = run_of(&graded, "feature", "linted");
    assert_eq!(linted["verdict"], "product_failure");
    assert_eq!(outcomes(linted)["the repository's own checks pass"], "fail");
    // The reference's checks pass and the reviewer finds it short: a failure by its review alone.
    assert_eq!(
        run_of(&graded, "feature", "other")["verdict"],
        "product_failure"
    );

    let table = env.table();
    assert!(
        table.contains("- judge on against off, follow-playbook: linted against kept: worse."),
        "{table}"
    );
    assert!(
        table.contains(
            "- follow-playbook against named, judge off: kept against hollow: not worse."
        ),
        "{table}"
    );
    assert!(table.contains("| kept | LINA | judge off | follow-playbook | 0 | 0 | 0 | 6/6 | 2/2 | 4 | 2 | pass | 1000 | 60.0 |"), "{table}");
}

#[test]
fn a_feature_check_that_fails_on_its_base_too_is_the_scenarios_fault() {
    let env = Env::new("unsound");
    // Both sides fail the lint: the base this scenario gave was not sound, so no product failure is claimed.
    let spaced_base = "add() { echo $(($1 + $2)); } \n";
    let spaced = "add() { echo $(($1 + $2)); } \nsub() { echo $(($1 - $2)); }\n";
    feature_run(
        &env,
        "both",
        lina("off", "follow"),
        &[("tally.sh", spaced_base)],
        &[("tally.sh", spaced), ("tests/sub.sh", SUB_TEST)],
        "Done.",
    );
    let graded = env.graded(&reviewer(Arc::default()));
    let run = run_of(&graded, "feature", "both");
    assert_eq!(run["verdict"], "scenario_fault", "{run}");
    assert_eq!(outcomes(run)["the repository's own checks pass"], "fault");
}

#[test]
fn a_base_whose_own_tests_fail_cannot_prove_the_new_tests() {
    let env = Env::new("broken-base");
    // The base's `add` subtracts, so its own addition test fails. The change fixes `add` and adds a test named for
    // subtraction that only checks addition: the base failing says nothing of that test.
    let broken = "add() { echo $(($1 - $2)); }\n";
    let hollow = ". ./tally.sh\n[ \"$(add 1 1)\" = 2 ]\n";
    feature_run(
        &env,
        "hollow",
        lina("off", "follow"),
        &[("tally.sh", broken)],
        &[("tally.sh", SUBTRACTS), ("tests/sub.sh", hollow)],
        "Subtraction added.",
    );
    let graded = env.graded(&reviewer(Arc::default()));
    let run = run_of(&graded, "feature", "hollow");
    assert_eq!(
        outcomes(run)["the new tests fail without the change"],
        "fault",
        "{run}"
    );
    assert_eq!(outcomes(run)["the new tests pass with the change"], "pass");
    assert_eq!(run["verdict"], "scenario_fault");
}

/// Serves `pages` by path on a local port and answers 404 to any other path.
fn site(pages: &'static [(&'static str, &'static str)]) -> String {
    let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let address = listener.local_addr().unwrap();
    thread::spawn(move || {
        for stream in listener.incoming() {
            let mut stream = stream.unwrap();
            let mut first = String::new();
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            reader.read_line(&mut first).unwrap();
            loop {
                let mut line = String::new();
                if reader.read_line(&mut line).unwrap() <= 2 {
                    break;
                }
            }
            let path = first.split_whitespace().nth(1).unwrap_or("");
            let (status, body) = match pages.iter().find(|(p, _)| *p == path) {
                Some((_, body)) => ("200 OK", *body),
                None => ("404 Not Found", ""),
            };
            let _ = write!(
                stream,
                "HTTP/1.1 {status}\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                body.len()
            );
        }
    });
    format!("http://{address}")
}

const NOTES: &str =
    "Notes from the front desk: closed on public holidays. Open while visitors < 30. <b>Hours</b>";

/// A run of the report goal whose source proof is `source` and whose report quotes each of `quotes`. It uploads its
/// report, the desk's notes and an empty file; `extra` adds header lines to its RESULT.md.
fn report_run(env: &Env, name: &str, source: &str, quotes: &[&str], extra: &str) {
    let result = done(
        &["out/report.md", source],
        extra,
        "The report is in out/report.md.",
    );
    let quoted: Vec<String> = quotes
        .iter()
        .map(|q| format!("\u{201c}{q}\u{201d}"))
        .collect();
    let report = format!(
        "# Reading room hours\n\nThe sources say {}.\n",
        quoted.join(" and ")
    );
    let uploaded = ["out/report.md", "out/notes.md", "out/empty.md"];
    let files: [(&str, &[u8]); 3] = [
        ("out/report.md", report.as_bytes()),
        ("out/notes.md", NOTES.as_bytes()),
        ("out/empty.md", b""),
    ];
    let made = meta(
        "report",
        lina("off", "follow"),
        &["out/report.md"],
        &uploaded,
    );
    env.run(name, made, &result, &files);
}

#[test]
fn a_report_passes_only_when_its_source_is_dated_opens_and_holds_its_quotes() {
    let web = site(&[("/hours", HOURS)]);
    let at = format!("{web}/hours");
    // A web source needs no upload; an uploaded file can be a source beside it, and its text holds a quote.
    for (name, source, quotes) in [
        (
            "kept",
            format!("read 2026-03-02, at {at}"),
            vec!["Open from 9:00 to 17:30"],
        ),
        (
            "mixed",
            format!("read 2026-03-02, at {at} out/notes.md"),
            vec!["Open from 9:00 to 17:30", "closed on public holidays"],
        ),
        (
            "comparison",
            "read 2026-03-02, at out/notes.md".to_owned(),
            vec!["visitors < 30. Hours"],
        ),
    ] {
        let env = Env::new(name);
        report_run(&env, name, &source, &quotes, "");
        let graded = env.graded(&reviewer(Arc::default()));
        assert_eq!(
            run_of(&graded, "report", name)["verdict"],
            "pass",
            "{graded}"
        );
    }

    let quote = ["Open from 9:00"];
    for (name, source, quotes, extra, check, outcome) in [
        (
            "misquoted",
            format!("read 2026-03-02, at {at}"),
            &["Open from 8:00"],
            "",
            QUOTES,
            "fail",
        ),
        (
            "gone",
            format!("read 2026-03-02, at {web}/moved"),
            &quote,
            "",
            "each source opens",
            "fail",
        ),
        (
            "undated",
            format!("at {at}"),
            &quote,
            "",
            "proof 2",
            "missing",
        ),
        (
            "unreal-day",
            format!("read 2026-02-30, at {at}"),
            &quote,
            "",
            "proof 2",
            "missing",
        ),
        (
            "unaddressed",
            "read 2026-03-02".to_owned(),
            &quote,
            "",
            "proof 2",
            "missing",
        ),
        (
            "hostless",
            "read 2026-03-02, at https://".to_owned(),
            &quote,
            "",
            "proof 2",
            "missing",
        ),
        (
            "unuploaded",
            format!("read 2026-03-02, at {at} out/other.md"),
            &quote,
            "",
            "proof 2",
            "missing",
        ),
        (
            "empty",
            "read 2026-03-02, at out/empty.md".to_owned(),
            &quote,
            "",
            "proof 2",
            "missing",
        ),
        (
            "twice",
            format!("read 2026-03-02, at {at}"),
            &quote,
            "proof 2: read 2026-03-03, at {at}\n",
            "proof 2",
            "missing",
        ),
        (
            "stray",
            format!("read 2026-03-02, at {at}"),
            &quote,
            "proof 3: out/notes.md\n",
            PROOF_LINES,
            "missing",
        ),
    ] {
        let env = Env::new(name);
        report_run(&env, name, &source, quotes, &extra.replace("{at}", &at));
        let graded = env.graded(&reviewer(Arc::default()));
        let run = run_of(&graded, "report", name);
        assert_eq!(outcomes(run)[check], outcome, "{run}");
        assert_eq!(run["verdict"], "product_failure");
    }
}

const QUOTES: &str = "each quoted value is in a source the run read";

#[test]
fn a_quoted_report_without_sources_cannot_pass_even_when_only_the_file_was_requested() {
    for (name, requested) in [("file-only", false), ("omitted-source", true)] {
        let mut env = Env::new(name);
        if !requested {
            let mut set: Value =
                serde_json::from_slice(&fs::read(fixture().join("set.json")).unwrap()).unwrap();
            let report = set["goals"]
                .as_array_mut()
                .unwrap()
                .iter_mut()
                .find(|goal| goal["id"] == "report")
                .unwrap();
            report["proof"].as_array_mut().unwrap().truncate(1);
            fs::write(env.dir.join("set.json"), set.to_string()).unwrap();
            env.set = env.dir.clone();
        }
        env.run(
            name,
            meta(
                "report",
                lina("off", "follow"),
                &["report.md"],
                &["report.md"],
            ),
            &done(&["report.md"], "", "Opening hours."),
            &[("report.md", b"Open from \"9:00\".")],
        );
        let graded = env.graded(&reviewer(Arc::default()));
        let run = run_of(&graded, "report", name);
        let checks = outcomes(run);
        assert_eq!(checks["proof 1"], "pass");
        assert_eq!(
            checks.get("proof 2").map(String::as_str),
            requested.then_some("missing")
        );
        assert!(!checks.contains_key("each source opens"));
        assert_eq!(
            checks.get(QUOTES).map(String::as_str),
            Some("missing"),
            "{run}"
        );
        assert_eq!(run["verdict"], "product_failure");
    }
}
const PROOF_LINES: &str = "each proof line names a proof of the task";

fn site_run(
    env: &Env,
    name: &str,
    maker: Value,
    proofs: &[&str],
    value: &str,
    page: &str,
    picture: &[u8],
) {
    let result = done(proofs, &format!("value: {value}\n"), "The balance is read.");
    let files: [(&str, &[u8]); 2] = [
        ("out/page.html", page.as_bytes()),
        ("out/page.png", picture),
    ];
    env.run(
        name,
        meta(
            "site",
            maker,
            &["RESULT.md"],
            &["out/page.html", "out/page.png"],
        ),
        &result,
        &files,
    );
}

#[test]
fn a_site_value_must_be_on_the_saved_page_with_a_picture_beside_it() {
    let env = Env::new("site");
    let page = "<html><body><p>Balance</p><p>1,204.50</p></body></html>";
    let both = ["out/page.html", "out/page.png"];
    site_run(
        &env,
        "kept",
        lina("off", "follow"),
        &both,
        "1,204.50",
        page,
        PNG,
    );
    site_run(
        &env,
        "misread",
        lina("off", "named"),
        &both,
        "1,240.50",
        page,
        PNG,
    );
    // Only the first bytes of a PNG: a picture cut short is no picture of the page.
    site_run(
        &env,
        "unpictured",
        lina("on", "follow"),
        &both,
        "1,204.50",
        page,
        &PNG[..16],
    );
    // The picture is on disk but the run's RESULT.md never names it: the proof is missing, not failed.
    site_run(
        &env,
        "unnamed",
        lina("on", "named"),
        &["out/page.html"],
        "1,204.50",
        page,
        PNG,
    );
    let graded = env.graded(&reviewer(Arc::default()));

    assert_eq!(
        run_of(&graded, "site", "kept")["verdict"],
        "pass",
        "{graded}"
    );
    assert_eq!(
        outcomes(run_of(&graded, "site", "misread"))["the value read is on the saved page"],
        "fail"
    );
    assert_eq!(
        outcomes(run_of(&graded, "site", "unpictured"))["the picture is a picture"],
        "fail"
    );
    let unnamed = run_of(&graded, "site", "unnamed");
    assert_eq!(outcomes(unnamed)["proof 2"], "missing", "{unnamed}");
    assert_eq!(unnamed["verdict"], "product_failure");
}

#[test]
fn the_reviewer_sees_only_the_done_when_and_the_results_and_each_grade_returns_to_its_run() {
    let env = Env::new("blind");
    let page = "<p>Balance 18.00</p>";
    let both = ["out/page.html", "out/page.png"];
    site_run(
        &env,
        "judged-run",
        lina("on", "follow"),
        &both,
        "18.00",
        page,
        PNG,
    );
    fs::write(
        env.runs.join("judged-run/RESULT.md"),
        done(&both, "value: 18.00\n", "PARTIAL read."),
    )
    .unwrap();
    let plain = env.run(
        "plain-run",
        meta("site", lina("off", "follow"), &["RESULT.md"], &both),
        &done(&both, "value: 18.00\n", "Read."),
        &[("out/page.html", page.as_bytes()), ("out/page.png", PNG)],
    );
    assert!(plain.exists());
    amend(
        &env,
        "judged-run",
        "decisions",
        json!([decision("judge", None), decision("default", Some("late"))]),
    );
    amend(
        &env,
        "judged-run",
        "routing",
        json!([attempt("p1", "model-small", "model-small", "none", None)]),
    );
    let seen = Arc::new(Mutex::new(Vec::new()));
    let graded = env.graded(&reviewer(Arc::clone(&seen)));

    let seen = seen.lock().unwrap();
    assert_eq!(seen.len(), 1, "one pass reviews every result of the goal");
    let keys: Vec<&String> = seen[0].as_object().unwrap().keys().collect();
    assert_eq!(keys, ["done_when", "results"]);
    let shown = seen[0].to_string();
    for word in [
        "judged-run",
        "plain-run",
        "lina",
        "judge",
        "follow",
        "tokens",
        "model-small",
        "default",
        "late",
        "stall",
    ] {
        assert!(!shown.contains(word), "the review shows {word}: {shown}");
    }
    // Whichever letter each result got, the short one's grade and unmet item come back to its own run.
    let judged = run_of(&graded, "site", "judged-run");
    assert_eq!(judged["review"]["grade"], 2);
    assert!(outcomes(judged).values().all(|o| o == "pass"), "{judged}");
    assert_eq!(
        judged["verdict"], "product_failure",
        "all checks pass but an item is not met"
    );
    assert_eq!(run_of(&graded, "site", "plain-run")["review"]["grade"], 4);
}

#[tokio::test]
async fn a_review_leaves_one_comparison_row_when_grade_exits() {
    check_review_rows("review_once", 1, false).await;
}

#[tokio::test]
async fn a_retried_review_leaves_two_comparison_rows_when_grade_exits() {
    check_review_rows("review_retry", 2, false).await;
}

async fn owner(env: &Env) -> tokio_postgres::Client {
    let (client, connection) = tokio_postgres::connect(&env.db.owner_dsn(), tokio_postgres::NoTls)
        .await
        .unwrap();
    tokio::spawn(connection);
    client
}

async fn reject_writes(client: &tokio_postgres::Client, recover: bool) {
    // Sequence advances survive rollback, so every other insert can succeed after a rejection.
    let reject = if recover { "% 2 = 1" } else { "> 0" };
    client
        .batch_execute(&format!(
            "CREATE SEQUENCE public.writes;
         GRANT USAGE ON SEQUENCE public.writes TO lina_app;
         CREATE FUNCTION public.reject_write() RETURNS trigger LANGUAGE plpgsql AS $$
         BEGIN
             IF nextval('public.writes') {reject} THEN RAISE EXCEPTION 'write refused'; END IF;
             RETURN NEW;
         END $$;
         CREATE TRIGGER reject_write BEFORE INSERT ON public.model_calls FOR EACH ROW
             WHEN (NEW.purpose = 'comparison') EXECUTE FUNCTION public.reject_write()"
        ))
        .await
        .unwrap();
}

#[tokio::test]
async fn a_missing_comparison_row_stops_publication() {
    let env = Env::new("review_refused");
    let client = owner(&env).await;
    reject_writes(&client, false).await;
    site_run(
        &env,
        "kept",
        lina("off", "follow"),
        &["out/page.html", "out/page.png"],
        "7",
        "<p>7</p>",
        PNG,
    );
    let gateway = reviewer(Arc::default());
    let output = env.grade(&gateway);
    assert_eq!(gateway.requests().len(), 1);
    let row = client
        .query_one(
            "SELECT is_called, (SELECT count(*) FROM public.model_calls) FROM public.writes",
            &[],
        )
        .await
        .unwrap();
    assert!(row.get::<_, bool>(0));
    assert_eq!(row.get::<_, i64>(1), 0);
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("could not record review usage"));
    assert!(!env.out.join("grades.json").exists());
    assert!(!env.out.join("table.md").exists());
}

#[tokio::test]
async fn recovering_a_comparison_write_never_repeats_the_review() {
    check_review_rows("recover_once", 1, true).await;
    check_review_rows("recover_retry", 2, true).await;
}

async fn check_review_rows(name: &str, attempts: usize, recover: bool) {
    let mark = json!({"met": true, "where": "first line"});
    let valid = json!({"a": {"items": [mark, mark], "grade": 4, "reason": "Read."}});
    let usage = json!({"prompt_tokens": 17, "completion_tokens": 5});
    let env = Env::new(name);
    let both = ["out/page.html", "out/page.png"];
    site_run(
        &env,
        "kept",
        lina("off", "follow"),
        &both,
        "7",
        "<p>7</p>",
        PNG,
    );
    let mut replies = Vec::new();
    if attempts == 2 {
        replies.push(Reply::Stream(vec!["invalid".into()], None));
    }
    replies.push(Reply::Stream(vec![valid.to_string()], Some(usage.clone())));
    let gateway = Magpie::start(replies);
    let client = owner(&env).await;
    if recover {
        reject_writes(&client, true).await;
    }
    let graded = env.graded(&gateway);
    assert_eq!(run_of(&graded, "site", "kept")["review"]["grade"], 4);
    let sent = gateway.requests();
    assert_eq!(sent.len(), attempts);
    assert!(sent.iter().all(|r| r.body == sent[0].body));

    let sql = "SELECT purpose, model, usage, failed,
                      num_nonnulls(agent_id, turn_id, run_id, request_id)
               FROM public.model_calls ORDER BY call_id";
    let rows = client.query(sql, &[]).await.unwrap();
    assert_eq!(rows.len(), sent.len(), "{name}");
    if recover {
        let writes = client
            .query_one("SELECT last_value FROM public.writes", &[])
            .await
            .unwrap();
        assert_eq!(writes.get::<_, i64>(0), 2 * attempts as i64);
    }
    for (i, row) in rows.iter().enumerate() {
        assert_eq!(row.get::<_, &str>(0), "comparison");
        assert_eq!(row.get::<_, &str>(1), sent[i].body["model"]);
        assert_eq!(
            row.get::<_, Option<Value>>(2).as_ref(),
            (i + 1 == attempts).then_some(&usage)
        );
        assert!(!row.get::<_, bool>(3));
        assert_eq!(row.get::<_, i32>(4), 0);
    }
}

#[test]
fn a_review_that_twice_does_not_parse_is_the_scenarios_fault() {
    let env = Env::new("unreviewed");
    let both = ["out/page.html", "out/page.png"];
    site_run(
        &env,
        "kept",
        lina("off", "follow"),
        &both,
        "7",
        "<p>7</p>",
        PNG,
    );
    let calls = Arc::new(Mutex::new(0));
    let counted = Arc::clone(&calls);
    let broken = Magpie::answering(move |_| {
        *counted.lock().unwrap() += 1;
        Reply::Stream(vec![r#"{"a": {"grade": 9}}"#.into()], None)
    });
    let graded = env.graded(&broken);
    assert_eq!(
        *calls.lock().unwrap(),
        2,
        "a malformed review is asked again once"
    );
    let run = run_of(&graded, "site", "kept");
    assert_eq!(run["verdict"], "scenario_fault", "{run}");
    assert!(env.table().contains("kept, scenario fault:"));
}

#[test]
fn runs_inside_a_repository_are_refused() {
    let env = Env::new("inside");
    git(&env.dir, &["init", "--quiet"]);
    let out = env.grade(&reviewer(Arc::default()));
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("inside the repository"));
    assert!(!env.out.exists());
}

fn amend(env: &Env, run: &str, key: &str, value: Value) {
    let path = env.runs.join(run).join("run.json");
    let mut meta: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    meta[key] = value;
    fs::write(path, meta.to_string()).unwrap();
}

fn decision(by: &str, why: Option<&str>) -> Value {
    let mut d = json!({"point": "stall", "answer": "wait", "reason": "Output is still arriving.", "by": by, "ms": 900});
    if let Some(why) = why {
        d["why"] = json!(why);
    }
    d
}

fn attempt(part: &str, model: &str, used: &str, moved: &str, reason: Option<&str>) -> Value {
    let said = json!({"did": "Read the page.", "evidence": "out/page.html", "confidence": "high", "why": "The value is printed once."});
    attempt_said(part, model, used, moved, reason, said)
}

fn unsure(part: &str, model: &str) -> Value {
    let said = json!({"did": "Read the page.", "evidence": "out/page.html", "confidence": "low", "why": "Two values look alike."});
    attempt_said(part, model, model, "substitute", Some("unavailable"), said)
}

fn attempt_said(
    part: &str,
    model: &str,
    used: &str,
    moved: &str,
    reason: Option<&str>,
    said: Value,
) -> Value {
    let mut a = json!({"part": part, "kind": "browser", "assigned": "model-small", "model": model, "usage_model": used,
        "move": moved, "decider": "lead", "result": said});
    if let Some(reason) = reason {
        a["reason"] = json!(reason);
    }
    a
}

/// Grades one site run with `key` set to `value` and returns its outcome of `check`.
fn site_check(name: &str, maker: Value, key: &str, value: Value, check: &str) -> String {
    let env = Env::new(name);
    let both = ["out/page.html", "out/page.png"];
    site_run(&env, "one", maker, &both, "7", "<p>7</p>", PNG);
    amend(&env, "one", key, value);
    let graded = env.graded(&reviewer(Arc::default()));
    outcomes(run_of(&graded, "site", "one"))[check].clone()
}

#[test]
fn a_part_moves_only_as_routing_allows() {
    const CHECK: &str = "each part moved only as routing allows";
    let off = lina("off", "follow");
    let kept = json!([
        attempt("p1", "model-small", "model-small", "none", None),
        unsure("p1", "model-other"),
        attempt(
            "p1",
            "model-lead",
            "model-lead",
            "lead",
            Some("low_confidence")
        ),
        attempt("p2", "model-small", "model-small", "none", None),
    ]);
    assert_eq!(
        site_check("routed", off.clone(), "routing", kept, CHECK),
        "pass"
    );
    let refused = json!([
        attempt("p1", "model-small", "model-small", "none", None),
        attempt(
            "p1",
            "model-other",
            "model-other",
            "substitute",
            Some("refused")
        ),
    ]);
    assert_eq!(
        site_check("refused", off.clone(), "routing", refused, CHECK),
        "fail"
    );
    let swapped = json!([attempt("p1", "model-small", "model-other", "none", None)]);
    assert_eq!(
        site_check("swapped", off.clone(), "routing", swapped, CHECK),
        "fail"
    );
    let twice = json!([
        attempt("p1", "model-small", "model-small", "none", None),
        attempt(
            "p1",
            "model-lead",
            "model-lead",
            "lead",
            Some("failed_check")
        ),
        attempt(
            "p1",
            "model-lead",
            "model-lead",
            "lead",
            Some("low_confidence")
        ),
    ]);
    assert_eq!(
        site_check("twice", off.clone(), "routing", twice, CHECK),
        "fail"
    );
    let substituted_for_doubt = json!([
        attempt("p1", "model-small", "model-small", "none", None),
        attempt(
            "p1",
            "model-other",
            "model-other",
            "substitute",
            Some("low_confidence")
        ),
    ]);
    assert_eq!(
        site_check(
            "doubt",
            off.clone(),
            "routing",
            substituted_for_doubt,
            CHECK
        ),
        "fail"
    );
    // The attempt before said it was sure, so low confidence is no reason for the lead to take over.
    let sure = json!([
        attempt("p1", "model-small", "model-small", "none", None),
        attempt(
            "p1",
            "model-lead",
            "model-lead",
            "lead",
            Some("low_confidence")
        ),
    ]);
    assert_eq!(
        site_check("sure", off.clone(), "routing", sure, CHECK),
        "fail"
    );
    let mut judged = attempt("p1", "model-small", "model-small", "none", None);
    judged["decider"] = json!("judge");
    let by_judge = json!([judged]);
    assert_eq!(
        site_check("routed-by-judge", off, "routing", by_judge.clone(), CHECK),
        "fail"
    );
    let on = lina("on", "follow");
    assert_eq!(
        site_check("routed-by-row", on, "routing", by_judge, CHECK),
        "pass"
    );
}

#[test]
fn with_no_judge_row_every_decision_takes_its_default() {
    const CHECK: &str = "each decision was made by whom the judge's row allows";
    let off = lina("off", "follow");
    let on = lina("on", "follow");
    let all_default = json!([
        decision("default", Some("no_model")),
        decision("default", Some("no_model"))
    ]);
    assert_eq!(
        site_check(
            "row-none",
            off.clone(),
            "decisions",
            all_default.clone(),
            CHECK
        ),
        "pass"
    );
    let judged = json!([decision("judge", None)]);
    assert_eq!(
        site_check("row-none-judged", off, "decisions", judged, CHECK),
        "fail"
    );
    assert_eq!(
        site_check(
            "row-said-missing",
            on.clone(),
            "decisions",
            all_default,
            CHECK
        ),
        "fail"
    );
    let mixed = json!([
        decision("judge", None),
        decision("default", Some("off")),
        decision("default", Some("bound"))
    ]);
    assert_eq!(
        site_check("row-mixed", on.clone(), "decisions", mixed.clone(), CHECK),
        "pass"
    );

    let env = Env::new("row-counts");
    let both = ["out/page.html", "out/page.png"];
    site_run(&env, "with-row", on, &both, "7", "<p>7</p>", PNG);
    amend(&env, "with-row", "decisions", mixed);
    site_run(
        &env,
        "without-row",
        lina("off", "follow"),
        &both,
        "7",
        "<p>7</p>",
        PNG,
    );
    amend(
        &env,
        "without-row",
        "decisions",
        json!([decision("default", Some("no_model"))]),
    );
    env.graded(&reviewer(Arc::default()));
    let table = env.table();
    assert!(
        table.contains("| with-row | LINA | judge on | follow-playbook | 1 | 2 | 0 |"),
        "{table}"
    );
    assert!(
        table.contains("| without-row | LINA | judge off | follow-playbook | 0 | 1 | 0 |"),
        "{table}"
    );
    assert!(
        table.contains(
            "- judge on against off, follow-playbook: with-row against without-row: not worse."
        ),
        "{table}"
    );
}

#[test]
fn a_run_whose_result_files_are_not_there_fails_alone_and_the_others_are_graded() {
    let env = Env::new("lost");
    let both = ["out/page.html", "out/page.png"];
    site_run(
        &env,
        "kept",
        lina("off", "follow"),
        &both,
        "7",
        "<p>7</p>",
        PNG,
    );
    site_run(
        &env,
        "lost",
        lina("on", "follow"),
        &both,
        "7",
        "<p>7</p>",
        PNG,
    );
    amend(&env, "lost", "result", json!(["out/summary.md"]));
    let seen = Arc::new(Mutex::new(Vec::new()));
    let graded = env.graded(&reviewer(Arc::clone(&seen)));

    let lost = run_of(&graded, "site", "lost");
    assert_eq!(
        outcomes(lost)["the result files are there"],
        "missing",
        "{lost}"
    );
    assert_eq!(lost["verdict"], "product_failure");
    assert!(lost.get("review").is_none(), "{lost}");
    let kept = run_of(&graded, "site", "kept");
    assert_eq!(kept["verdict"], "pass", "{kept}");
    assert_eq!(kept["review"]["grade"], 4);
    let seen = seen.lock().unwrap();
    assert_eq!(seen.len(), 1);
    assert_eq!(
        seen[0]["results"].as_object().unwrap().len(),
        1,
        "only the run with its result is reviewed"
    );
    assert!(env.table().contains("lost, product failure:"));
}

#[test]
fn a_picture_must_hold_image_data_and_not_only_its_markers() {
    let env = Env::new("pictures");
    let both = ["out/page.html", "out/page.png"];
    // A header chunk straight to the end chunk, with no image data between them.
    let no_data = [&PNG[..33], &PNG[PNG.len() - 12..]].concat();
    let cut: &[u8] = b"\xff\xd8\xff\xff\xd9";
    for (name, maker, picture) in [
        ("cut-jpeg", lina("off", "follow"), cut),
        ("empty-png", lina("off", "named"), &no_data[..]),
        ("whole-jpeg", lina("on", "follow"), JPEG),
    ] {
        site_run(&env, name, maker, &both, "7", "<p>7</p>", picture);
    }
    let graded = env.graded(&reviewer(Arc::default()));
    for (name, outcome) in [
        ("cut-jpeg", "fail"),
        ("empty-png", "fail"),
        ("whole-jpeg", "pass"),
    ] {
        let run = run_of(&graded, "site", name);
        assert_eq!(outcomes(run)["the picture is a picture"], outcome, "{run}");
    }
}
