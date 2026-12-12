//! A run's web result at one short-lived address (lina#601, docs/core/preview.md), over a real `lina-node` and a
//! stand-in tool that serves a page on the port the node gives it.

use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;

use lina_core::goals::{RunId, TaskId, TaskKind};
use lina_core::permissions;
use reqwest::header::{CONTENT_SECURITY_POLICY, COOKIE, SET_COOKIE};
use reqwest::{Response, StatusCode};
use serde_json::{Value, json};

use super::lina_node;
use super::server::{self, Core, OWNER_ADDRESS};
use super::{Harness, LEASE, TaskOpts, eventually};

/// Serves `site/` on the preview port in the background, the way a run starts a dev server, and ends the run when
/// `../stop` appears. It never stops the server itself: ending the run must.
const SERVES: &str = "echo $LINA_PREVIEW_PORT > ../preview.port\necho $LINA_PREVIEW_BASE > ../preview.base\nmkdir site; echo '<p>hello preview</p>' > site/index.html\npython3 -m http.server \"$LINA_PREVIEW_PORT\" --bind 127.0.0.1 --directory site >/dev/null 2>&1 &\nuntil [ -e ../stop ]; do sleep 0.2; done\nprintf 'result: done\\nstands: It was served.\\nnext: Nothing.\\n\\nDone.\\n' > RESULT.md\n";
/// Serves nothing: the port is left to whoever takes it.
const IDLES: &str = "echo $LINA_PREVIEW_PORT > ../preview.port\nuntil [ -e ../stop ]; do sleep 0.2; done\nprintf 'result: done\\nstands: Nothing was served.\\nnext: Nothing.\\n\\nDone.\\n' > RESULT.md\n";

struct Owner {
    client: reqwest::Client,
    base: String,
}

impl Owner {
    fn of(core: &Core) -> Self {
        Self {
            client: reqwest::Client::builder()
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

async fn serving(h: &Harness, brief: &str) -> (TaskId, RunId, lina_node::Runner) {
    let (_, task, run) = h
        .queue_one(
            "ship",
            TaskOpts {
                kind: TaskKind::Other { doer: None },
                brief,
                ..Default::default()
            },
        )
        .await;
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

fn stop(h: &Harness, task: TaskId) {
    fs::write(h.task_dir("machine", task).join("stop"), "").unwrap();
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
    stop(&h, task);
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
    stop(&h, task);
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
    stop(&h, task);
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
    stop(&h, task);
}
