//! A run's web result at one short-lived address (lina#601, docs/core/preview.md), over a real `lina-node` and a
//! stand-in tool that serves a page on the port the node gives it.

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;

use lina_core::goals::{self, Needs, RunId, TaskId, TaskKind};
use lina_core::permissions;
use reqwest::header::{CONTENT_SECURITY_POLICY, COOKIE, SET_COOKIE};
use reqwest::{Response, StatusCode};
use serde_json::{Value, json};

use super::lina_node;
use super::server::{self, Core, OWNER_ADDRESS};
use super::{Harness, LEASE, TaskOpts, eventually};

/// Serves `site/` on the preview port under `LINA_PREVIEW_BASE` in the background, as the notice asks a run's dev
/// server to, and ends the run when
/// `../stop` appears. It never stops the server itself: ending the run must.
const SERVES: &str = "echo $LINA_PREVIEW_PORT > ../preview.port\necho $LINA_PREVIEW_BASE > ../preview.base\nmkdir -p \"site$LINA_PREVIEW_BASE\"; echo '<p>hello preview</p>' > \"site${LINA_PREVIEW_BASE}index.html\"\npython3 -m http.server \"$LINA_PREVIEW_PORT\" --bind 127.0.0.1 --directory site >/dev/null 2>&1 &\nuntil [ -e ../stop ]; do sleep 0.2; done\nprintf 'result: done\\nstands: It was served.\\nnext: Nothing.\\n\\nDone.\\n' > RESULT.md\n";
/// The representative multi-file app of lina#601, served under `LINA_PREVIEW_BASE` like `SERVES`: a page wired by
/// relative paths and one by paths under the base, each with an entry module, a nested import and shared state.
const MODULES: &str = r#"echo $LINA_PREVIEW_PORT > ../preview.port
S="site${LINA_PREVIEW_BASE}"; mkdir -p "$S/app" "$S/abs"
cat > "$S/index.html" <<'EOF'
<!doctype html><title>relative app</title>
<p id="status">modules not loaded</p>
<input id="name" value="">
<button id="greet">greet</button>
<p id="out">no greeting yet</p>
<script type="module" src="./app/main.js"></script>
EOF
cat > "$S/app/main.js" <<'EOF'
import { greet } from './greet.js';
import { state } from './state.js';
document.getElementById('status').textContent = 'relative modules loaded';
document.getElementById('greet').addEventListener('click', () => {
  state.count += 1;
  document.getElementById('out').textContent = greet(document.getElementById('name').value) + ' #' + state.count;
});
EOF
cat > "$S/app/greet.js" <<'EOF'
import { state } from './state.js';
export function greet(name) { return 'hello ' + (name || 'nobody') + (state.count > 1 ? ' again' : ''); }
EOF
echo "export const state = { count: 0 };" > "$S/app/state.js"
cat > "$S/abs.html" <<EOF
<!doctype html><title>absolute app</title>
<p id="status">modules not loaded</p>
<input id="name" value="">
<button id="greet">greet</button>
<p id="out">no greeting yet</p>
<script type="module" src="${LINA_PREVIEW_BASE}abs/main.js"></script>
EOF
cat > "$S/abs/main.js" <<EOF
import { greet } from '${LINA_PREVIEW_BASE}abs/greet.js';
import { state } from '${LINA_PREVIEW_BASE}abs/state.js';
document.getElementById('status').textContent = 'absolute modules loaded';
document.getElementById('greet').addEventListener('click', () => {
  state.count += 1;
  document.getElementById('out').textContent = greet(document.getElementById('name').value) + ' #' + state.count;
});
EOF
cat > "$S/abs/greet.js" <<EOF
import { state } from '${LINA_PREVIEW_BASE}abs/state.js';
export function greet(name) { return 'hello ' + (name || 'nobody') + (state.count > 1 ? ' again' : ''); }
EOF
echo "export const state = { count: 0 };" > "$S/abs/state.js"
python3 -m http.server "$LINA_PREVIEW_PORT" --bind 127.0.0.1 --directory site >/dev/null 2>&1 &
until [ -e ../stop ]; do sleep 0.2; done
printf 'result: done\nstands: It was served.\nnext: Nothing.\n\nDone.\n' > RESULT.md
"#;
/// Serves nothing: the port is left to whoever takes it.
const IDLES: &str = "echo $LINA_PREVIEW_PORT > ../preview.port\nuntil [ -e ../stop ]; do sleep 0.2; done\nprintf 'result: done\\nstands: Nothing was served.\\nnext: Nothing.\\n\\nDone.\\n' > RESULT.md\n";

struct Owner {
    client: reqwest::Client,
    base: String,
}

impl Owner {
    fn of(core: &Core) -> Self {
        Self {
            client: lina_core::http_client::builder()
                .redirect(reqwest::redirect::Policy::none())
                .build()
                .unwrap(),
            base: lina_node::base(core).to_owned(),
        }
    }

    async fn api(&self, method: reqwest::Method, path: &str, token: Option<&str>) -> Response {
        let mut req = self
            .client
            .request(method, format!("{}/api/lina{path}", self.base));
        if let Some(token) = token {
            req = req.header("x-lina-token", token);
        }
        req.send().await.unwrap()
    }

    async fn previews(&self) -> Vec<String> {
        let resp = self
            .api(reqwest::Method::GET, "/previews", Some(server::TOKEN))
            .await;
        assert_eq!(resp.status(), StatusCode::OK);
        let body: Value = resp.json().await.unwrap();
        body["previews"]
            .as_array()
            .unwrap()
            .iter()
            .map(|p| p["run"].as_str().unwrap().to_owned())
            .collect()
    }

    /// The address of `run` and its cookie, as a signed-in client gets them.
    async fn open(&self, run: RunId, token: &str) -> (String, String) {
        let resp = self
            .api(
                reqwest::Method::POST,
                &format!("/runs/{}/preview", run.0),
                Some(token),
            )
            .await;
        assert_eq!(resp.status(), StatusCode::OK);
        let set = resp.headers()[SET_COOKIE].to_str().unwrap().to_owned();
        let body: Value = resp.json().await.unwrap();
        let address = body["address"].as_str().unwrap().to_owned();
        for part in [
            format!("Path={address}"),
            "HttpOnly".into(),
            "Secure".into(),
            "SameSite=None".into(),
        ] {
            assert!(set.split("; ").any(|p| p == part), "{part} in {set}");
        }
        let cookie = set.split_once(';').unwrap().0.to_owned();
        (address, cookie)
    }

    async fn page(&self, address: &str, cookie: Option<&str>) -> Response {
        let mut req = self.client.get(format!("{}{address}", self.base));
        if let Some(cookie) = cookie {
            req = req.header(COOKIE, cookie);
        }
        req.send().await.unwrap()
    }
}

/// A task, asking for a preview or not, queued under a goal of its own.
async fn task(h: &Harness, brief: &str, preview: bool) -> (goals::GoalId, TaskId, RunId) {
    h.queue_one(
        "ship",
        TaskOpts {
            kind: TaskKind::Other { doer: None },
            brief,
            needs: Needs {
                preview,
                ..Needs::NONE
            },
            ..Default::default()
        },
    )
    .await
}

/// A task that asked for a preview, and a node to run it.
async fn serving(h: &Harness, brief: &str) -> (TaskId, RunId, lina_node::Runner) {
    let (_, task, run) = task(h, brief, true).await;
    let (_, token) = h.join("previewer").await;
    let runner = h.runner("machine", &token, 1, &[]);
    (task, run, runner)
}

async fn offered(owner: &Owner, run: RunId) {
    let run = run.0.to_string();
    eventually("the node never offered the preview", async || {
        owner.previews().await.contains(&run).then_some(())
    })
    .await;
}

/// Lets the run's tool end on its own and waits until the run has ended, so no test returns with the tool still
/// waiting in a folder the harness then removes, where `../stop` never appears and the tool outlives the test.
async fn stop(h: &Harness, task: TaskId, run: RunId) {
    fs::write(h.task_dir("machine", task).join("stop"), "").unwrap();
    eventually("the run did not end after its stop", async || {
        (h.run_state(run).await != "running").then_some(())
    })
    .await;
}

#[tokio::test]
async fn a_run_s_web_result_answers_only_its_signed_in_owner_and_closes_when_the_run_ends() {
    let h = Harness::with_args("preview_open", &["--lease", LEASE]).await;
    let owner = Owner::of(&h.core);
    let (task, run, _runner) = serving(&h, SERVES).await;
    offered(&owner, run).await;
    let path = format!("/runs/{}/preview", run.0);
    for (method, path) in [
        (reqwest::Method::GET, "/previews"),
        (reqwest::Method::POST, path.as_str()),
    ] {
        let resp = owner.api(method, path, None).await;
        assert_eq!(
            resp.status(),
            StatusCode::UNAUTHORIZED,
            "{path} without the app's token"
        );
    }

    let (address, cookie) = owner.open(run, server::TOKEN).await;
    assert_eq!(
        address,
        format!("/preview/{}/", run.0),
        "the address holds no secret"
    );
    let base = fs::read_to_string(h.task_dir("machine", task).join("preview.base")).unwrap();
    assert_eq!(base.trim(), address, "the run knows its address ahead");
    let page = owner.page(&address, Some(&cookie)).await;
    assert_eq!(page.status(), StatusCode::OK);
    let policy = page.headers()[CONTENT_SECURITY_POLICY]
        .to_str()
        .unwrap()
        .to_owned();
    assert!(
        policy.starts_with("sandbox ") && !policy.contains("allow-same-origin"),
        "{policy}"
    );
    assert_eq!(page.text().await.unwrap(), "<p>hello preview</p>\n");
    let file = owner
        .page(&format!("{address}index.html"), Some(&cookie))
        .await;
    assert_eq!(file.status(), StatusCode::OK);

    // The address alone, a wrong cookie, or the cookie on another run's address open nothing.
    let other_run = format!("/preview/{}/", uuid::Uuid::new_v4());
    for (address, cookie) in [
        (address.as_str(), None),
        (address.as_str(), Some("lina-preview=0")),
        (other_run.as_str(), Some(cookie.as_str())),
    ] {
        assert_eq!(
            owner.page(address, cookie).await.status(),
            StatusCode::NOT_FOUND,
            "{cookie:?}"
        );
    }

    let (second, second_cookie) = owner.open(run, server::TOKEN).await;
    assert_eq!(
        owner.page(&address, Some(&cookie)).await.status(),
        StatusCode::NOT_FOUND,
        "the first closed"
    );
    assert_eq!(
        owner.page(&second, Some(&second_cookie)).await.status(),
        StatusCode::OK
    );

    let port: u16 = fs::read_to_string(h.task_dir("machine", task).join("preview.port"))
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    stop(&h, task, run).await;
    eventually("the run's server outlived the run", async || {
        std::net::TcpStream::connect(("127.0.0.1", port))
            .is_err()
            .then_some(())
    })
    .await;
    eventually("the address still answers after the run", async || {
        (owner.page(&second, Some(&second_cookie)).await.status() == StatusCode::NOT_FOUND)
            .then_some(())
    })
    .await;
    eventually("the preview is still listed after the run", async || {
        owner.previews().await.is_empty().then_some(())
    })
    .await;
    let secret = second_cookie.split_once('=').unwrap().1;
    assert!(
        !h.core.stderr().iter().any(|l| l.contains(secret)),
        "the core logged a preview's cookie"
    );
}

/// The modules a page carries, by key, decoded; each is a JavaScript `data:` URL.
fn carried_modules(html: &str) -> HashMap<String, String> {
    let open = "<script type=\"importmap\">";
    let start = html
        .find(open)
        .unwrap_or_else(|| panic!("no import map in {html}"))
        + open.len();
    let end = start + html[start..].find("</script>").unwrap();
    let map: Value = serde_json::from_str(&html[start..end]).unwrap();
    map["imports"]
        .as_object()
        .unwrap()
        .iter()
        .map(|(key, data)| {
            let b64 = data
                .as_str()
                .unwrap()
                .strip_prefix("data:text/javascript;charset=utf-8;base64,")
                .unwrap_or_else(|| panic!("{key} is not a JavaScript data URL"));
            (
                key.clone(),
                String::from_utf8(STANDARD.decode(b64).unwrap()).unwrap(),
            )
        })
        .collect()
}

#[tokio::test]
async fn a_page_s_modules_come_inside_it_so_the_browser_asks_the_core_for_none() {
    let h = Harness::with_args("preview_modules", &["--lease", LEASE]).await;
    let owner = Owner::of(&h.core);
    let (task, run, _runner) = serving(&h, MODULES).await;
    offered(&owner, run).await;
    let (address, cookie) = owner.open(run, server::TOKEN).await;
    for (page, dir) in [("", "app"), ("abs.html", "abs")] {
        let resp = owner.page(&format!("{address}{page}"), Some(&cookie)).await;
        assert_eq!(resp.status(), StatusCode::OK, "{page}");
        let html = resp.text().await.unwrap();
        assert!(
            !html.contains(" src="),
            "{page} still loads a module from the core: {html}"
        );
        for kept in [
            "<p id=\"status\">modules not loaded</p>",
            "<button id=\"greet\">greet</button>",
        ] {
            assert!(html.contains(kept), "{page}: {kept}");
        }
        let key = |m: &str| format!("@lina-preview{address}{dir}/{m}.js");
        let named = |m: &str| serde_json::to_string(&key(m)).unwrap();
        assert!(
            html.contains(&format!("import {};", named("main"))),
            "{html}"
        );
        let modules = carried_modules(&html);
        let mut keys: Vec<&String> = modules.keys().collect();
        keys.sort();
        let mut want = [key("greet"), key("main"), key("state")];
        want.sort();
        assert_eq!(keys, want.iter().collect::<Vec<_>>(), "{page}");
        let (main, greet) = (&modules[&key("main")], &modules[&key("greet")]);
        assert!(
            main.contains(&named("greet")) && main.contains(&named("state")),
            "{main}"
        );
        assert!(
            greet.contains(&named("state")),
            "one state for both importers: {greet}"
        );
        for text in modules.values() {
            assert!(
                !text.contains("from '"),
                "an import still names a path: {text}"
            );
        }
    }
    // A file of the run that is not a page goes as it is.
    let file = owner
        .page(&format!("{address}app/main.js"), Some(&cookie))
        .await;
    assert_eq!(file.status(), StatusCode::OK);
    assert!(file.text().await.unwrap().contains("from './greet.js'"));
    stop(&h, task, run).await;
}

/// Answers each request the core hands the node for `run` with `served by run <name>`, counting them, until aborted.
fn answering(
    node: &super::ScriptedRunner,
    run: &str,
    claim: &str,
    name: &'static str,
    asks: Arc<AtomicUsize>,
) -> tokio::task::JoinHandle<()> {
    let (client, base, token) = (node.client.clone(), node.base.clone(), node.token.clone());
    let (run, claim) = (run.to_owned(), claim.to_owned());
    tokio::spawn(async move {
        loop {
            let resp = client
                .post(format!("{base}/runs/{run}/preview/next"))
                .bearer_auth(&token)
                .header("x-lina-claim", &claim)
                .timeout(Duration::from_secs(40))
                .send()
                .await
                .unwrap();
            if resp.status() == StatusCode::NO_CONTENT {
                continue;
            }
            assert_eq!(resp.status(), StatusCode::OK);
            let ask: Value = resp.json().await.unwrap();
            asks.fetch_add(1, Ordering::SeqCst);
            let body = STANDARD.encode(format!("served by run {name}"));
            let answered = client
                .post(format!(
                    "{base}/runs/{run}/preview/answers/{}",
                    ask["ask"].as_str().unwrap()
                ))
                .bearer_auth(&token)
                .header("x-lina-claim", &claim)
                .json(&json!({"status": 200, "headers": [["content-type", "text/plain"]], "body": body}))
                .send()
                .await
                .unwrap();
            assert_eq!(answered.status(), StatusCode::NO_CONTENT);
        }
    })
}

#[tokio::test]
async fn while_two_runs_serve_each_address_answers_only_its_own_cookie() {
    // A lease long enough that both runs keep running on their claims for the whole test without renewal.
    let h = Harness::with_args("preview_two", &["--lease", "120"]).await;
    let owner = Owner::of(&h.core);
    let (_, _, a) = task(&h, "true", true).await;
    let (_, _, b) = task(&h, "true", true).await;
    let (_, token) = h.join("scripted").await;
    let node = h.scripted(&token);
    let mut held: Vec<(String, String)> = Vec::new();
    for _ in 0..2 {
        let claims: Vec<(&str, &str)> =
            held.iter().map(|(r, c)| (r.as_str(), c.as_str())).collect();
        let given = node.poll(1, &claims).await["run"].clone();
        assert_eq!(given["preview"], Value::Bool(true), "{given}");
        held.push((
            given["run"].as_str().unwrap().to_owned(),
            given["claim"].as_str().unwrap().to_owned(),
        ));
    }
    let claim_of = |run: RunId| {
        let run = run.0.to_string();
        held.iter().find(|(r, _)| *r == run).unwrap().1.clone()
    };
    let runs = [(a, "A"), (b, "B")];
    let asks = [Arc::new(AtomicUsize::new(0)), Arc::new(AtomicUsize::new(0))];
    let answerers: Vec<_> = runs
        .iter()
        .zip(&asks)
        .map(|(&(run, name), count)| {
            answering(
                &node,
                &run.0.to_string(),
                &claim_of(run),
                name,
                Arc::clone(count),
            )
        })
        .collect();
    offered(&owner, a).await;
    offered(&owner, b).await;
    let mut opened = Vec::new();
    for &(run, _) in &runs {
        opened.push(owner.open(run, server::TOKEN).await);
    }

    let both_valid = async || {
        let listed = owner.previews().await;
        for &(run, name) in &runs {
            assert!(listed.contains(&run.0.to_string()), "run {name} is offered");
            assert_eq!(h.run_state(run).await, "running", "run {name}");
        }
    };
    let own = async || {
        for (i, &(_, name)) in runs.iter().enumerate() {
            let (address, cookie) = &opened[i];
            let page = owner.page(address, Some(cookie)).await;
            assert_eq!(
                page.status(),
                StatusCode::OK,
                "run {name}'s cookie on its address"
            );
            assert_eq!(page.text().await.unwrap(), format!("served by run {name}"));
        }
    };
    both_valid().await;
    own().await;
    let before: Vec<usize> = asks.iter().map(|n| n.load(Ordering::SeqCst)).collect();
    for (cookie_of, address_of) in [(0, 1), (1, 0)] {
        let status = owner
            .page(&opened[address_of].0, Some(&opened[cookie_of].1))
            .await
            .status();
        assert_eq!(
            status,
            StatusCode::NOT_FOUND,
            "run {}'s cookie on run {}'s address",
            runs[cookie_of].1,
            runs[address_of].1
        );
    }
    let after: Vec<usize> = asks.iter().map(|n| n.load(Ordering::SeqCst)).collect();
    assert_eq!(after, before, "a refused request reaches neither run");
    // Still open and still running: the refusals were the cookies', not an end or an expiry.
    own().await;
    both_valid().await;
    for answerer in answerers {
        answerer.abort();
    }
}

#[tokio::test]
async fn an_address_refuses_once_its_time_runs_out() {
    let h = Harness::with_args("preview_life", &["--lease", LEASE, "--preview-life", "2"]).await;
    let owner = Owner::of(&h.core);
    let (task, run, _runner) = serving(&h, SERVES).await;
    offered(&owner, run).await;
    let (address, cookie) = owner.open(run, server::TOKEN).await;
    assert_eq!(
        owner.page(&address, Some(&cookie)).await.status(),
        StatusCode::OK
    );
    tokio::time::sleep(Duration::from_secs(3)).await;
    assert_eq!(
        owner.page(&address, Some(&cookie)).await.status(),
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        owner.previews().await,
        [run.0.to_string()],
        "the run still offers it"
    );
    stop(&h, task, run).await;
}

#[tokio::test]
async fn a_port_another_process_holds_is_never_offered() {
    let h = Harness::with_args("preview_taken", &["--lease", LEASE]).await;
    let owner = Owner::of(&h.core);
    let (task, run, _runner) = serving(&h, IDLES).await;
    let file = h.task_dir("machine", task).join("preview.port");
    let port: u16 = eventually("the run never got a port", async || {
        fs::read_to_string(&file).ok()?.trim().parse().ok()
    })
    .await;
    // This test's own process is outside the run's group.
    let _taken = std::net::TcpListener::bind(("127.0.0.1", port)).unwrap();
    tokio::time::sleep(Duration::from_secs(6)).await;
    assert!(owner.previews().await.is_empty());
    let resp = owner
        .api(
            reqwest::Method::POST,
            &format!("/runs/{}/preview", run.0),
            Some(server::TOKEN),
        )
        .await;
    assert_eq!(resp.status(), StatusCode::NOT_FOUND);
    stop(&h, task, run).await;
}

fn owner_folder(name: &str) -> PathBuf {
    let folder =
        Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("{name}-{}", std::process::id()));
    fs::create_dir_all(&folder).unwrap();
    folder
}

#[tokio::test]
async fn removing_a_paired_device_closes_the_address_it_was_given() {
    let gate = server::owner_args(&owner_folder("preview_revoke"));
    let mut args: Vec<&str> = gate.iter().map(String::as_str).collect();
    args.extend(["--lease", LEASE]);
    let h = Harness::start("preview_revoke", |d, m| Core::start_with_args(d, m, &args)).await;
    let owner = Owner::of(&h.core);
    let pairing = h
        .shared(async |tx| {
            permissions::pairing_start(tx, "phone", "ABCDEFGHJK", Duration::from_secs(60)).await
        })
        .await;
    let paired: Value = owner
        .client
        .post(format!("{}/api/lina/pair", owner.base))
        .json(&json!({"code": "abcde-fghjk"}))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let device = paired["token"].as_str().unwrap().to_owned();
    let (task, run, _runner) = serving(&h, SERVES).await;
    offered(&owner, run).await;
    let (address, cookie) = owner.open(run, &device).await;
    assert_eq!(
        owner.page(&address, Some(&cookie)).await.status(),
        StatusCode::OK
    );
    let removed = owner
        .client
        .post(format!(
            "{}/api/lina/pairings/{}/remove",
            owner.base, pairing.0
        ))
        .header("x-lina-token", server::TOKEN)
        .header("x-forwarded-for", OWNER_ADDRESS)
        .send()
        .await
        .unwrap();
    assert_eq!(removed.status(), StatusCode::OK);
    assert_eq!(
        owner.page(&address, Some(&cookie)).await.status(),
        StatusCode::NOT_FOUND
    );
    stop(&h, task, run).await;
}

/// Writes what the run was given of the preview into `../env.txt`, then waits like a run serving it.
const RECORDS: &str = "env | grep '^LINA_PREVIEW' | sort > ../env.tmp; mv ../env.tmp ../env.txt\nuntil [ -e ../stop ]; do sleep 0.2; done\nprintf 'result: done\\nstands: Recorded.\\nnext: Nothing.\\n\\nDone.\\n' > RESULT.md\n";
const NOTICE: &str =
    "For this requested preview, you may run one server at 127.0.0.1:$LINA_PREVIEW_PORT";

#[tokio::test]
async fn only_a_task_that_asked_gets_a_port_a_base_and_the_notice() {
    let h = Harness::with_args("preview_asked", &["--lease", LEASE]).await;
    let (_, plain, plain_run) = task(&h, RECORDS, false).await;
    let (_, asked, asked_run) = task(&h, RECORDS, true).await;
    let (_, token) = h.join("previewer").await;
    let _runner = h.runner("machine", &token, 2, &[]);
    let read = |task: TaskId, name: &str| {
        let path = h.task_dir("machine", task).join(name);
        async move {
            eventually("the run wrote nothing", async || {
                fs::read_to_string(&path).ok()
            })
            .await
        }
    };
    let (plain_env, asked_env) = (read(plain, "env.txt").await, read(asked, "env.txt").await);
    assert_eq!(
        plain_env, "",
        "a task that did not ask gets no preview variable"
    );
    let lines: Vec<&str> = asked_env.lines().collect();
    assert_eq!(lines.len(), 2, "{asked_env}");
    assert_eq!(
        lines[0],
        format!("LINA_PREVIEW_BASE=/preview/{}/", asked_run.0)
    );
    assert!(
        lines[1]
            .strip_prefix("LINA_PREVIEW_PORT=")
            .is_some_and(|p| p.parse::<u16>().is_ok())
    );
    // The brief file the tool reads: the same task text gives the same brief, the notice once and only when asked.
    let (plain_brief, asked_brief) = (read(plain, "brief.md").await, read(asked, "brief.md").await);
    assert!(
        !plain_brief.contains(NOTICE),
        "a task that did not ask gets no notice"
    );
    assert_eq!(asked_brief.matches(NOTICE).count(), 1);
    let notice_start = asked_brief.find("\n\nFor this requested preview").unwrap();
    let without = format!(
        "{}{}",
        &asked_brief[..notice_start],
        asked_brief[notice_start..]
            .split_once("still apply.\n")
            .unwrap()
            .1
    );
    // The last line names each run's own answers file (lina#573).
    let shared_part = |brief: &str| {
        brief
            .rsplit_once("\n\nAnswers file: ")
            .unwrap()
            .0
            .to_owned()
    };
    assert_eq!(shared_part(&without), shared_part(&plain_brief));
    stop(&h, plain, plain_run).await;
    stop(&h, asked, asked_run).await;
}

#[tokio::test]
async fn a_node_cannot_offer_a_preview_its_task_did_not_ask_for() {
    let h = Harness::with_args("preview_unasked", &["--lease", LEASE]).await;
    let (_, token) = h.join("scripted").await;
    let node = h.scripted(&token);
    for asked in [false, true] {
        task(&h, "true", asked).await;
        let answer = node.poll(1, &[]).await;
        let given = &answer["run"];
        assert_eq!(
            given.get("preview"),
            asked.then_some(&Value::Bool(true)),
            "{given}"
        );
        let next = node
            .client
            .post(format!(
                "{}/runs/{}/preview/next",
                node.base,
                given["run"].as_str().unwrap()
            ))
            .bearer_auth(&node.token)
            .header("x-lina-claim", given["claim"].as_str().unwrap())
            .timeout(Duration::from_secs(40))
            .send()
            .await
            .unwrap();
        let expected = if asked {
            StatusCode::NO_CONTENT
        } else {
            StatusCode::CONFLICT
        };
        assert_eq!(next.status(), expected, "asked: {asked}");
    }
}

#[tokio::test]
async fn stopping_the_goal_ends_the_run_s_server_and_closes_its_address() {
    let h = Harness::with_args("preview_cancel", &["--lease", LEASE]).await;
    let owner = Owner::of(&h.core);
    let (goal, task, run) = task(&h, SERVES, true).await;
    let (_, token) = h.join("previewer").await;
    let _runner = h.runner("machine", &token, 1, &[]);
    offered(&owner, run).await;
    let (address, cookie) = owner.open(run, server::TOKEN).await;
    assert_eq!(
        owner.page(&address, Some(&cookie)).await.status(),
        StatusCode::OK
    );
    let port: u16 = fs::read_to_string(h.task_dir("machine", task).join("preview.port"))
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    assert!(
        h.shared(async |tx| goals::goal_stop(tx, goal, "no").await)
            .await
    );
    eventually("the run's server outlived the stop", async || {
        std::net::TcpStream::connect(("127.0.0.1", port))
            .is_err()
            .then_some(())
    })
    .await;
    assert_eq!(
        owner.page(&address, Some(&cookie)).await.status(),
        StatusCode::NOT_FOUND
    );
    eventually("the preview is still listed after the stop", async || {
        owner.previews().await.is_empty().then_some(())
    })
    .await;
}
