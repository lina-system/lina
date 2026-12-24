//! The checks an outside workflow runs on a merge candidate (lina#1139). A candidate whose required check no node can
//! run is published outside as one branch of its own, and the configured workflow is asked to run on exactly that
//! commit. The request is kept before it is sent, so a lost answer is settled by asking the provider which run it
//! started and never by sending again. Nothing here passes a check or merges: [`requested`] only says which run
//! belongs to which candidate.

use std::collections::HashMap;
use std::time::Duration;

use reqwest::{Method, StatusCode, redirect};
use serde_json::{Value, json};

use super::pulls::settled_outside;
use super::sync::{BadSync, Change, Scope, Took, listed, push, scratch_for};
use super::{
    CommitError, ForgeError, GIT_LIMIT, Git, ScratchDir, cause, git, git_in, line, trim_lossy,
};
use crate::goals::forge_outside as kept;
pub use crate::goals::forge_outside::{
    EVENT, Requested, State, attempts, newest, requested, rerun,
};
use crate::store::{Store, StoreError};

const API_VERSION: &str = "2026-03-10";

pub struct Ci {
    /// The API address and the workflow file of each repository.
    repos: HashMap<String, (String, String)>,
    token: String,
    http: reqwest::Client,
}

/// What the provider made of a dispatch.
enum Sent {
    /// It answered. The run is named unless the provider left it out.
    Taken(Option<i64>),
    /// It started nothing.
    Refused(String),
    /// Nobody knows: the answer was lost or says nothing about a run.
    Lost(String),
}

/// A candidate stays where it is, for this reason.
struct Held(String);

impl From<ForgeError> for Held {
    fn from(error: ForgeError) -> Self {
        Self(cause(&CommitError::Forge(error)))
    }
}

impl Ci {
    /// `workflows` names a workflow file for each repository, and `apis` the API address of each repository that has
    /// one ([`super::sync::OutsideSync::checks`]).
    pub fn new(
        workflows: HashMap<String, String>,
        apis: &HashMap<String, String>,
        token: String,
    ) -> Result<Self, BadSync> {
        let repos = workflows
            .into_iter()
            .map(|(repo, workflow)| {
                let file = (workflow.ends_with(".yml") || workflow.ends_with(".yaml"))
                    && workflow
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b));
                match apis.get(&repo) {
                    Some(api) if file => Ok((repo, (api.clone(), workflow))),
                    _ => Err(BadSync::Ci(format!("{repo}={workflow}"))),
                }
            })
            .collect::<Result<_, _>>()?;
        let http = crate::http_client::builder()
            .user_agent("lina-forge")
            .timeout(Duration::from_secs(10))
            .redirect(redirect::Policy::none())
            .build()
            .expect("a client with no certificate of its own");
        Ok(Self { repos, token, http })
    }

    /// Records a request for each candidate of `repo` that waits for one, then takes each open request one step on.
    /// `to` is the outside repository's git address.
    pub(super) async fn drive(
        &self,
        store: &Store,
        forge: &Git,
        repo: &str,
        to: &str,
        scope: &Scope,
    ) -> Result<(), StoreError> {
        let Some((api, workflow)) = self.repos.get(repo) else {
            return Ok(());
        };
        let open = store
            .shared(async |tx| kept::requests_due(tx, repo, api, workflow).await)
            .await?;
        for request in open {
            if request.state == State::Recorded {
                self.send(store, forge, &request, to, scope).await?;
            } else {
                self.reconcile(store, &request).await?;
            }
        }
        Ok(())
    }

    fn call(&self, method: Method, url: String) -> reqwest::RequestBuilder {
        self.http
            .request(method, url)
            .bearer_auth(&self.token)
            .header("accept", "application/vnd.github+json")
            .header("x-github-api-version", API_VERSION)
    }

    async fn read(&self, url: String, query: &[(&str, &str)]) -> Result<Value, Held> {
        let answer = self.call(Method::GET, url).query(query).send().await;
        let answer = answer.map_err(|_| Held("the provider cannot be reached".to_owned()))?;
        if answer.status() != StatusCode::OK {
            return Err(Held(format!(
                "the provider answered {}",
                answer.status().as_u16()
            )));
        }
        let read = answer.json().await;
        read.map_err(|_| Held("the provider's answer cannot be read".to_owned()))
    }

    async fn send(
        &self,
        store: &Store,
        forge: &Git,
        request: &Requested,
        to: &str,
        scope: &Scope,
    ) -> Result<(), StoreError> {
        let commit = match self.publish(store, forge, request, to, scope).await {
            Ok(commit) => commit,
            Err(Unpublished::Held(Held(why))) => return waiting(store, request, &why).await,
            Err(Unpublished::Store(error)) => return Err(error),
        };
        // Kept as sent before it is sent: a core that stops in between never sends it a second time.
        let sending = store
            .shared(async |tx| kept::request_sending(tx, request.request).await)
            .await?;
        if !sending {
            return Ok(());
        }
        match self.dispatch(request).await {
            Sent::Refused(why) => {
                store
                    .shared(async |tx| kept::request_unsent(tx, request.request).await)
                    .await?;
                waiting(store, request, &why).await
            }
            Sent::Lost(why) => waiting(store, request, &why).await,
            Sent::Taken(None) => Ok(()),
            Sent::Taken(Some(run)) => {
                store
                    .shared(async |tx| kept::request_named(tx, request.request, run).await)
                    .await?;
                let request = Requested {
                    commit: Some(commit),
                    provider_run: Some(run),
                    ..request.clone()
                };
                self.reconcile(store, &request).await
            }
        }
    }

    /// Builds the candidate again from the Forge, puts it outside under the request's own branch and nothing else,
    /// and has the provider confirm the full commit id there.
    async fn publish(
        &self,
        store: &Store,
        forge: &Git,
        request: &Requested,
        to: &str,
        scope: &Scope,
    ) -> Result<String, Unpublished> {
        let base = format!("refs/heads/{}", request.base);
        if scope.outside(&base).is_none() {
            return Err(Held(format!(
                "{base} is not copied outside, so its history stays inside"
            ))
            .into());
        }
        let scratch = ScratchDir::new(&forge.scratch)
            .await
            .map_err(|error| Held::from(ForgeError::Io(error)))?;
        let from = forge.url(&request.repo);
        let dir = scratch_for(&scratch.0, &request.base_tip)
            .await
            .map_err(Held::from)?;
        let (tip, head) = (request.base_tip.as_str(), request.head.as_str());
        let fetch = ["fetch", "--quiet", "--no-tags", "--", &from, tip, head];
        git(&dir, &fetch).await.map_err(Held::from)?;
        // What is published cannot be taken back, so nothing goes out for a check that no outside result settles.
        let settled = settled_outside(&dir, tip).await.map_err(Held::from)?;
        let waiting = store
            .shared(async |tx| kept::waiting_checks(tx, request).await)
            .await?;
        if !waiting.iter().any(|name| settled.contains(name)) {
            let why = "no waiting check names a github_app, so no outside result would count";
            return Err(Held(why.to_owned()).into());
        }
        let inside = listed(&scratch.0, &from).await.map_err(Held::from)?;
        let outside = listed(&scratch.0, to).await.map_err(Held::from)?;
        // The checks read the tags a release left, so they never run without one the Forge has.
        for name in inside.keys().filter(|name| name.starts_with("refs/tags/")) {
            if scope
                .outside(name)
                .is_some_and(|name| !outside.contains_key(&name))
            {
                return Err(Held(format!("{name} is not outside yet")).into());
            }
        }
        let merge = [
            "merge-tree",
            "--write-tree",
            "--allow-unrelated-histories",
            tip,
            head,
        ];
        let tree = line(&dir, &merge).await.map_err(Held::from)?;
        // Dated by the head, so every pass and every restart builds the same commit. The message names no branch. It
        // names the attempt, so that a check run on one attempt's commit is never read for another's.
        let dated = ["show", "--no-patch", "--format=@%ct +0000", head];
        let date = line(&dir, &dated).await.map_err(Held::from)?;
        let message = format!(
            "Merge candidate for {}, attempt {}",
            request.base, request.attempt
        );
        let commit = ["commit-tree", &tree, "-p", tip, "-p", head, "-m", &message];
        let dates = [
            ("GIT_AUTHOR_DATE", date.as_ref()),
            ("GIT_COMMITTER_DATE", date.as_ref()),
        ];
        let built = git_in(&dir, &commit, None, &dates)
            .await
            .map_err(Held::from)?;
        let commit = trim_lossy(&built);
        if tree != request.tree || request.commit.as_ref().is_some_and(|was| *was != commit) {
            return Err(Held("the candidate cannot be built again as it was".to_owned()).into());
        }
        store
            .shared(async |tx| kept::request_built(tx, request.request, &commit).await)
            .await?;
        let name = format!("refs/heads/{}", request.branch);
        match outside.get(&name) {
            Some(there) if *there == commit => (),
            Some(_) => {
                return Err(
                    Held(format!("the outside host holds another commit as {name}")).into(),
                );
            }
            None => {
                let change = Change {
                    name: name.clone(),
                    object: Some(commit.clone()),
                    lease: None,
                };
                let (took, pushed) = push(&dir, to, &[change], GIT_LIMIT).await;
                pushed.map_err(|error| Held(cause(&error)))?;
                if let Some(Took::Refused(why)) = took.get(&name) {
                    return Err(Held(format!("{name}: {why}")).into());
                }
            }
        }
        let shown = format!("{}/git/ref/heads/{}", request.api, request.branch);
        let shown = self.read(shown, &[]).await?;
        if shown["ref"] != name || shown["object"]["sha"] != commit {
            return Err(Held(format!(
                "the provider does not show the candidate as {name}"
            ))
            .into());
        }
        Ok(commit)
    }

    async fn dispatch(&self, request: &Requested) -> Sent {
        let url = format!(
            "{}/actions/workflows/{}/dispatches",
            request.api, request.workflow
        );
        let body = json!({"ref": request.branch});
        let answer = match self.call(Method::POST, url).json(&body).send().await {
            Ok(answer) => answer,
            Err(error) if error.is_connect() => {
                return Sent::Refused("the provider cannot be reached".to_owned());
            }
            Err(_) => return Sent::Lost("the provider's answer was lost".to_owned()),
        };
        let status = answer.status();
        if status.is_success() {
            let read: Option<Value> = answer.json().await.ok();
            return Sent::Taken(read.and_then(|run| run["workflow_run_id"].as_i64()));
        }
        let said = format!("the provider answered {}", status.as_u16());
        // A server's own failure, and a request it gave up on, can come after the run was started.
        if status.is_server_error() || status == StatusCode::REQUEST_TIMEOUT {
            Sent::Lost(said)
        } else {
            Sent::Refused(said)
        }
    }

    /// Finds the run a sent request started: the one the provider named, or else the only run of the workflow that
    /// a dispatch started on the attempt's own branch at the candidate's commit. Anything else leaves it pending.
    async fn reconcile(&self, store: &Store, request: &Requested) -> Result<(), StoreError> {
        match self.started(request).await {
            Ok(run) => attach(store, request, &run).await,
            Err(Held(why)) => waiting(store, request, &why).await,
        }
    }

    async fn started(&self, request: &Requested) -> Result<Value, Held> {
        if let Some(run) = request.provider_run {
            return self
                .read(format!("{}/actions/runs/{run}", request.api), &[])
                .await;
        }
        let commit = request.commit.as_deref().unwrap_or_default();
        let url = format!(
            "{}/actions/workflows/{}/runs",
            request.api, request.workflow
        );
        let query = [
            ("event", EVENT),
            ("branch", &request.branch),
            ("head_sha", commit),
            ("per_page", "100"),
        ];
        let page = self.read(url, &query).await?;
        let runs = page["workflow_runs"].as_array();
        let ours: Vec<_> = runs
            .into_iter()
            .flatten()
            .filter(|run| belongs(request, run) && run["head_sha"] == commit)
            .collect();
        match ours[..] {
            [run] => Ok(run.clone()),
            [] => Err(Held(
                "the provider shows no run of this request yet".to_owned(),
            )),
            _ => Err(Held(format!(
                "the provider shows {} runs that could be this request's",
                ours.len()
            ))),
        }
    }
}

enum Unpublished {
    Held(Held),
    Store(StoreError),
}

impl From<Held> for Unpublished {
    fn from(held: Held) -> Self {
        Self::Held(held)
    }
}

impl From<StoreError> for Unpublished {
    fn from(error: StoreError) -> Self {
        Self::Store(error)
    }
}

/// Whether a dispatch of the request's workflow on the request's own branch started `run`.
fn belongs(request: &Requested, run: &Value) -> bool {
    let file = run["path"].as_str().map(|path| {
        let path = path.split('@').next().unwrap_or(path);
        path.rsplit('/').next().unwrap_or(path)
    });
    run["event"] == EVENT
        && run["head_branch"] == request.branch
        && file == Some(request.workflow.as_str())
}

async fn attach(store: &Store, request: &Requested, run: &Value) -> Result<(), StoreError> {
    let (Some(id), Some(attempt)) = (
        run["id"].as_i64(),
        run["run_attempt"]
            .as_i64()
            .and_then(|n| i32::try_from(n).ok()),
    ) else {
        return waiting(store, request, "the provider's answer cannot be read").await;
    };
    let commit = request.commit.as_deref().unwrap_or_default();
    let wrong = (!belongs(request, run) || run["head_sha"] != commit)
        .then(|| format!("run {id} did not start from this request on {commit}"));
    store
        .shared(async |tx| {
            kept::request_settled(tx, request.request, (id, attempt), wrong.as_deref()).await
        })
        .await?;
    let said = wrong.unwrap_or_else(|| format!("attempt {} is run {id}", request.attempt));
    eprintln!(
        "lina-core: run {}: its outside checks: {said}",
        request.run.0
    );
    Ok(())
}

/// Keeps why the request has not come further, and says it once for as long as it stays the same.
async fn waiting(store: &Store, request: &Requested, why: &str) -> Result<(), StoreError> {
    store
        .shared(async |tx| kept::request_waiting(tx, request.request, why).await)
        .await?;
    if request.detail.as_deref() != Some(why) {
        eprintln!(
            "lina-core: run {}: its outside checks: {why}",
            request.run.0
        );
    }
    Ok(())
}
