//! The outside checks of one merge candidate, asked of a provider that lives in this process (lina#1139).

use super::outside::{hook, refs};
use super::*;
use axum::extract::{Path as At, State};
use axum::http::{HeaderMap, StatusCode as Code};
use axum::routing::{get, post};
use axum::{Json, Router};
use lina_core::forge::ci::Ci;
use lina_core::forge::sync::Scope;
use serde_json::json;
use std::sync::{Arc, Mutex};
use tokio::sync::Notify;

const POLICY: &str =
    r#"{"checks":[{"name":"build","platform":"macos","command":"make","github_app":"builder"}]}"#;
const TOKEN: &str = "synthetic-provider-token";

#[derive(Clone, Copy, PartialEq)]
enum Reply {
    Named,
    Bare,
    /// The run starts and the answer never comes.
    Lost,
    Refused,
}

struct Provider {
    outside: PathBuf,
    reply: Mutex<Reply>,
    /// The commit shown for every branch instead of its own.
    shows: Mutex<Option<String>>,
    asked: Mutex<Vec<String>>,
    runs: Mutex<Vec<Value>>,
    /// Runs the provider does not list yet.
    hidden: Mutex<bool>,
    green: Mutex<bool>,
    dispatched: Notify,
}

type Shared = State<Arc<Provider>>;

impl Provider {
    fn run(&self, event: &str, branch: &str) -> Value {
        let mut runs = self.runs.lock().unwrap();
        let run = json!({"id": 900 + runs.len(), "event": event, "head_branch": branch,
            "head_sha": tip(&self.outside, "album", branch), "path": ".github/workflows/ci.yml", "run_attempt": 1});
        runs.push(run.clone());
        run
    }

    fn asked(&self) -> Vec<String> {
        self.asked.lock().unwrap().clone()
    }
}

async fn dispatch(
    State(p): Shared,
    At(workflow): At<String>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> (Code, Json<Value>) {
    assert_eq!(headers["authorization"], format!("Bearer {TOKEN}"));
    assert_eq!(workflow, "ci.yml");
    let reply = *p.reply.lock().unwrap();
    if reply == Reply::Refused {
        return (Code::UNPROCESSABLE_ENTITY, Json(Value::Null));
    }
    let branch = body["ref"].as_str().unwrap().to_owned();
    let run = p.run("workflow_dispatch", &branch);
    p.asked.lock().unwrap().push(branch);
    p.dispatched.notify_one();
    match reply {
        Reply::Lost => std::future::pending().await,
        Reply::Bare => (Code::NO_CONTENT, Json(Value::Null)),
        _ => (Code::OK, Json(json!({"workflow_run_id": run["id"]}))),
    }
}

async fn shown(State(p): Shared, At(branch): At<String>) -> Json<Value> {
    let sha = p.shows.lock().unwrap().clone();
    let sha = sha.or_else(|| tip(&p.outside, "album", &branch));
    Json(json!({"ref": format!("refs/heads/{branch}"), "object": {"sha": sha}}))
}

async fn list(State(p): Shared) -> Json<Value> {
    let hidden = *p.hidden.lock().unwrap();
    let runs = p.runs.lock().unwrap().clone();
    let runs: Vec<_> = runs
        .into_iter()
        .filter(|run| !hidden || run["event"] != "workflow_dispatch")
        .collect();
    Json(json!({"total_count": runs.len(), "workflow_runs": runs}))
}

async fn one(State(p): Shared, At(id): At<u64>) -> Json<Value> {
    let runs = p.runs.lock().unwrap();
    Json(runs.iter().find(|run| run["id"] == id).unwrap().clone())
}

async fn commit(State(p): Shared, At(revision): At<String>) -> Json<Value> {
    let dir = p.outside.join("album.git");
    let tree = git(&dir, &["rev-parse", &format!("{revision}^{{tree}}")]);
    Json(json!({"sha": git(&dir, &["rev-parse", &revision]), "commit": {"tree": {"sha": tree}}}))
}

async fn check_runs(State(p): Shared, At(sha): At<String>) -> Json<Value> {
    let green = *p.green.lock().unwrap();
    let runs = p.runs.lock().unwrap();
    // Every workflow run on the commit has a check run of its own, as at the provider.
    let checks: Vec<_> = runs
        .iter()
        .filter(|run| green && run["event"] == "workflow_dispatch" && run["head_sha"] == sha)
        .map(|run| {
            json!({"id": run["id"], "name": "build", "head_sha": sha, "status": "completed",
                "conclusion": "success", "app": {"slug": "builder"}})
        })
        .collect();
    Json(json!({"total_count": checks.len(), "check_runs": checks}))
}

struct Ready {
    c: Ctx,
    provider: Arc<Provider>,
    api: String,
    run: RunId,
    head: String,
    tip: String,
}

const SCOPE: &str = "refs/heads/main,refs/tags/v*:refs/lina/tags/v*";

impl Ready {
    /// An approved branch of two commits whose one required check no node can run.
    async fn setup(name: &str) -> Self {
        Self::setup_with(name, POLICY).await
    }

    async fn setup_with(name: &str, policy: &str) -> Self {
        let mut c = Ctx::setup(name).await;
        let outside = c.forge_dir.parent().unwrap().join("outside");
        bare(&outside, "album", "sha1");
        let first = c.push_branch("origin/main", "main", "forge-checks.json", policy);
        git(
            &c.work,
            &["tag", "--annotate", "v1", "--message", "First", &first],
        );
        git(&c.work, &["push", "--quiet", "origin", "v1"]);
        let start = c.push_branch(&first, "scratch", "first.txt", "in the first commit");
        // The target moves on, so the candidate is a tree neither side has.
        let tip = c.push_branch(&first, "main", "target.txt", "on the target");
        let provider = Arc::new(Provider {
            outside,
            reply: Mutex::new(Reply::Named),
            shows: Mutex::default(),
            asked: Mutex::default(),
            runs: Mutex::default(),
            hidden: Mutex::default(),
            green: Mutex::default(),
            dispatched: Notify::new(),
        });
        let routes = Router::new()
            .route("/git/ref/heads/{branch}", get(shown))
            .route("/actions/workflows/{workflow}/dispatches", post(dispatch))
            .route("/actions/workflows/{workflow}/runs", get(list))
            .route("/actions/runs/{id}", get(one))
            .route("/commits/{revision}", get(commit))
            .route("/commits/{sha}/check-runs", get(check_runs))
            .with_state(Arc::clone(&provider));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let api = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, routes).await.unwrap() });
        c.forge = Git::new(&forge_url(&c.forge_dir), &c.forge_dir)
            .with_checks(HashMap::from([("album".into(), api.clone())]));
        let (run, head, _) = c.checked_run(&start, "second.txt", "in the second").await;
        c.accept(run).await;
        c.drive().await;
        Self {
            c,
            provider,
            api,
            run,
            head,
            tip,
        }
    }

    /// The copy as a core that just started has it.
    fn sender(&self, scope: &str) -> OutsideSync {
        let workflows = HashMap::from([("album".to_owned(), "ci.yml".to_owned())]);
        let apis = HashMap::from([("album".to_owned(), self.api.clone())]);
        let url = forge_url(&self.provider.outside);
        OutsideSync::new(Some(&url), vec!["album".to_owned()], true)
            .unwrap()
            .unwrap()
            .with_refs(Scope::parse(scope).unwrap())
            .with_ci(Ci::new(workflows, &apis, TOKEN.to_owned()).unwrap())
    }

    /// One pass of a core that just started, once every request may be asked about again.
    async fn pass(&self) {
        let q = "UPDATE goals.forge_ci_requests SET asked_at = NULL";
        self.c
            .shared(async |tx| Ok(tx.execute(q, &[]).await?))
            .await;
        self.sender(SCOPE).drive(&self.c.store, &self.c.forge).await;
    }

    /// Each attempt: its state, the provider's run and why it waits.
    async fn attempts(&self) -> Vec<(String, Option<i64>, Option<String>)> {
        let q = "SELECT state, provider_run, detail FROM goals.forge_ci_requests ORDER BY attempt";
        let rows = self.c.shared(async |tx| Ok(tx.query(q, &[]).await?)).await;
        rows.iter()
            .map(|r| (r.get(0), r.get(1), r.get(2)))
            .collect()
    }

    fn candidate(&self) -> Option<String> {
        let there = refs(&self.provider.outside);
        let named = there
            .iter()
            .find(|r| r.starts_with("refs/heads/lina-checks-"));
        named.map(|r| r.split(' ').nth(1).unwrap().to_owned())
    }
}

#[tokio::test]
async fn one_candidate_is_published_and_its_run_starts_on_that_commit() {
    let mut r = Ready::setup("ci_one").await;
    r.pass().await;

    let commit = r.candidate().unwrap();
    let tree = git(
        &r.provider.outside.join("album.git"),
        &["rev-parse", &format!("{commit}^{{tree}}")],
    );
    let branch = format!("lina-checks-{tree}");
    let names: Vec<_> = refs(&r.provider.outside)
        .iter()
        .map(|line| line.split(' ').next().unwrap().to_owned())
        .collect();
    let published = format!("refs/heads/{branch}");
    assert_eq!(
        names,
        [published.as_str(), "refs/heads/main", "refs/lina/tags/v1"]
    );
    assert_eq!(r.provider.asked(), [branch.as_str()]);
    assert_eq!(
        r.attempts().await,
        [("attached".to_owned(), Some(900), None)]
    );
    let asked =
        r.c.shared(async |tx| forge_ci::requested(tx, r.run, &r.tip, &r.head).await)
            .await
            .unwrap();
    assert_eq!(asked.commit.as_ref(), Some(&commit));
    assert_eq!(
        (
            asked.branch.as_str(),
            asked.workflow.as_str(),
            asked.attempt
        ),
        (branch.as_str(), "ci.yml", 1)
    );
    assert_eq!(
        (asked.api, asked.provider_attempt),
        (r.api.clone(), Some(1))
    );

    // CI compares a two-deep checkout with its first parent: that is the target's tip, and the comparison holds the
    // branch's first commit too.
    let checkout = r.c.forge_dir.parent().unwrap().join("checkout");
    let from = format!("file://{}/album.git", r.provider.outside.display());
    let to = checkout.display().to_string();
    let clone = [
        "clone",
        "--quiet",
        "--depth=2",
        "--branch",
        &branch,
        &from,
        &to,
    ];
    git(&r.c.forge_dir, &clone);
    assert_eq!(git(&checkout, &["rev-parse", "HEAD"]), commit);
    assert_eq!(git(&checkout, &["rev-parse", "HEAD^1"]), r.tip);
    let changed = git(&checkout, &["diff", "--name-only", "HEAD^1", "HEAD"]);
    assert_eq!(changed, "first.txt\nsecond.txt");

    // Neither the request nor the started run merges; the required check's own pass on that commit does.
    r.pass().await;
    r.c.drive().await;
    assert_eq!(r.c.main_tip(), r.tip);
    assert_eq!(r.provider.asked().len(), 1);
    *r.provider.green.lock().unwrap() = true;
    r.c.drive().await;
    assert_ne!(r.c.main_tip(), r.tip);
    assert_eq!(r.c.main_file("first.txt"), "in the first commit");
}

#[tokio::test]
async fn a_candidate_that_is_not_outside_as_it_should_be_starts_no_check() {
    let r = Ready::setup("ci_unpublished").await;
    let detail = async || r.attempts().await[0].2.clone().unwrap();

    // Its target is not among the copied refs, so the candidate would carry history nobody named.
    let mut narrow = r.sender("refs/tags/v*");
    narrow.drive(&r.c.store, &r.c.forge).await;
    assert!(
        detail()
            .await
            .contains("refs/heads/main is not copied outside")
    );
    assert_eq!(r.candidate(), None);

    // The baseline tag is refused, then the candidate itself.
    hook(
        &r.provider.outside,
        "update",
        "[ \"$1\" != refs/lina/tags/v1 ]",
    );
    r.pass().await;
    assert!(detail().await.contains("refs/tags/v1 is not outside yet"));
    hook(
        &r.provider.outside,
        "update",
        "case \"$1\" in */lina-checks-*) exit 1;; esac",
    );
    r.pass().await;
    assert!(detail().await.contains("the outside host refused it"));
    assert_eq!(r.candidate(), None);

    // The provider shows another commit under the name.
    fs::remove_file(r.provider.outside.join("album.git/hooks/update")).unwrap();
    *r.provider.shows.lock().unwrap() = Some(r.head.clone());
    r.pass().await;
    assert!(detail().await.contains("does not show the candidate"));
    assert!(r.candidate().is_some());
    assert!(r.provider.asked().is_empty());

    // A provider that refuses the request started nothing, so it is asked again.
    *r.provider.shows.lock().unwrap() = None;
    *r.provider.reply.lock().unwrap() = Reply::Refused;
    r.pass().await;
    assert_eq!(r.attempts().await[0].0, "recorded");
    assert_eq!(detail().await, "the provider answered 422");
    *r.provider.reply.lock().unwrap() = Reply::Bare;
    r.pass().await;
    assert_eq!(r.attempts().await[0].0, "sending");
    r.pass().await;
    assert_eq!(
        r.attempts().await,
        [("attached".to_owned(), Some(900), None)]
    );
    assert_eq!(r.provider.asked().len(), 1);
}

#[tokio::test]
async fn a_candidate_no_outside_result_would_count_for_stays_inside() {
    let policy = r#"{"checks":[{"name":"build","platform":"macos","command":"make"}]}"#;
    let r = Ready::setup_with("ci_no_app", policy).await;
    // Its node has been away for longer than an offer counts.
    let q = "INSERT INTO goals.forge_offers (node_id, platform, seen_at) VALUES ($1, 'macos', now() - interval '6 minutes')";
    r.c.shared(async |tx| Ok(tx.execute(q, &[&r.c.machine.0]).await?))
        .await;
    r.pass().await;
    assert_eq!(r.candidate(), None);
    assert!(r.provider.asked().is_empty());
    let (state, _, why) = r.attempts().await.remove(0);
    assert_eq!(state, "recorded");
    assert!(why.unwrap().contains("no waiting check names a github_app"));
}

#[tokio::test]
async fn an_earlier_pass_does_not_count_once_somebody_asked_again() {
    let mut r = Ready::setup("ci_again").await;
    r.pass().await;
    *r.provider.green.lock().unwrap() = true;
    r.c.database
        .lina_core(&["forge", "recheck", &r.run.0.to_string()]);
    r.c.drive().await;
    assert_eq!(r.attempts().await[1].0, "recorded");
    assert_eq!(r.c.main_tip(), r.tip);
    // Asking once more says what the attempt that was never sent waits for and what sends it.
    let held = "the provider answered 422";
    let q = "UPDATE goals.forge_ci_requests SET detail = $1 WHERE state = 'recorded'";
    r.c.shared(async |tx| Ok(tx.execute(q, &[&held]).await?))
        .await;
    let again = Command::new(env!("CARGO_BIN_EXE_lina-core"))
        .args(["forge", "recheck", &r.run.0.to_string()])
        .env("LINA_STORE_DSN", r.c.database.app_dsn())
        .output()
        .unwrap();
    assert!(!again.status.success());
    let said = String::from_utf8(again.stderr).unwrap();
    assert!(said.contains(held) && said.contains("--forge-ci"), "{said}");
    assert_eq!(r.attempts().await.len(), 2);
    // The provider does not name the new run yet.
    *r.provider.reply.lock().unwrap() = Reply::Bare;
    r.pass().await;
    assert_eq!(r.attempts().await[1].0, "sending");
    r.c.drive().await;
    assert_eq!(r.c.main_tip(), r.tip);
    r.pass().await;
    assert_eq!(r.attempts().await[1].0, "attached");
    r.c.drive().await;
    assert_ne!(r.c.main_tip(), r.tip);
}

#[tokio::test]
async fn a_lost_answer_is_settled_with_the_provider_and_never_sent_again() {
    let mut r = Ready::setup("ci_lost").await;
    *r.provider.reply.lock().unwrap() = Reply::Lost;
    *r.provider.hidden.lock().unwrap() = true;
    {
        let mut sender = r.sender(SCOPE);
        tokio::select! {
            () = sender.drive(&r.c.store, &r.c.forge) => panic!("the answer never comes"),
            () = r.provider.dispatched.notified() => (),
        }
    }
    // The core is gone with the answer. A push run on the same commit is not the run that was asked for.
    r.provider.run("push", &r.provider.asked()[0]);
    r.pass().await;
    r.pass().await;
    let (state, run, why) = r.attempts().await.remove(0);
    assert_eq!((state.as_str(), run), ("sending", None));
    assert!(why.unwrap().contains("no run of this request yet"));
    let pending = async |tx: &Transaction<'_>| forge_ci::attempts(tx, r.run, &r.tip, &r.head).await;
    assert_eq!(r.c.shared(pending).await[0].state, forge_ci::State::Sending);
    assert_eq!(r.provider.asked().len(), 1);

    // Two runs that both fit leave it open, and one settles it.
    *r.provider.hidden.lock().unwrap() = false;
    r.provider.run("workflow_dispatch", &r.provider.asked()[0]);
    r.pass().await;
    assert_eq!(r.attempts().await[0].0, "sending");
    r.provider.runs.lock().unwrap().pop();
    r.pass().await;
    assert_eq!(
        r.attempts().await[0],
        ("attached".to_owned(), Some(900), None)
    );
    assert_eq!(r.provider.asked().len(), 1);

    // A rerun somebody asks for is another attempt with a branch, a commit and a run of its own.
    *r.provider.reply.lock().unwrap() = Reply::Named;
    r.c.database
        .lina_core(&["forge", "recheck", &r.run.0.to_string()]);
    r.pass().await;
    let attempts = r.attempts().await;
    assert_eq!(attempts[0].1, Some(900));
    assert_eq!(attempts[1], ("attached".to_owned(), Some(902), None));
    let asked = r.provider.asked();
    assert_eq!(asked.len(), 2);
    assert_eq!(asked[1], format!("{}-2", asked[0]));
    let at = |branch: &str| tip(&r.provider.outside, "album", branch);
    assert_ne!(at(&asked[0]), at(&asked[1]));
    let all = async |tx: &Transaction<'_>| forge_ci::attempts(tx, r.run, &r.tip, &r.head).await;
    let all = r.c.shared(all).await;
    let numbers: Vec<_> = all.iter().map(|a| (a.attempt, a.state, a.event)).collect();
    let attached = forge_ci::State::Attached;
    assert_eq!(
        numbers,
        [
            (2, attached, "workflow_dispatch"),
            (1, attached, "workflow_dispatch")
        ]
    );
    // Its own result settles the check, though the earlier attempt has one of the same name.
    *r.provider.green.lock().unwrap() = true;
    r.c.drive().await;
    assert_ne!(r.c.main_tip(), r.tip);
}
