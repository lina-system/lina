//! The repository of a code run on the core's own Forge, which its node reads and pushes over Git's smart HTTP protocol
//! (lina#2084). The address names the run and never a repository or a path: the core finds both from the claim, afresh
//! for each request, so a node reaches the repository of a run it holds now and moves only that run's branch.

use std::io::Read as _;
use std::path::PathBuf;
use std::time::Duration;

use axum::body::{Body, to_bytes};
use axum::extract::Request;
use axum::http::{HeaderValue, Uri};
use axum::response::{IntoResponse as _, Response};
use axum::routing::get;
use flate2::read::GzDecoder;

use super::super::desk::{forge, refused};
use super::super::query;
use super::{
    App, AppState, Arc, Claim, HeaderMap, Machine, MachineId, Path, Refusal, Res, Router, RunId,
    State, StatusCode, Uuid, goals, header, header_claim, post, stale_claim,
};
use crate::forge::Forge as _;
use crate::forge::serving::{self, PushError, Service};

/// A fetch names the commits it wants and has: git's own server stops reading one at this size too.
const FETCH_LIMIT: usize = 10 * 1024 * 1024;
/// How often the core asks again whether the claim holds the run while a push comes in.
const CLAIM_AGAIN: Duration = Duration::from_secs(5);

pub(super) fn routes() -> Router<Arc<App>> {
    Router::new()
        .route("/runs/{run}/repository/info/refs", get(refs))
        .route("/runs/{run}/repository/git-upload-pack", post(upload))
        .route("/runs/{run}/repository/git-receive-pack", post(receive))
}

#[derive(Clone, Copy)]
struct Holder {
    machine: MachineId,
    run: Uuid,
    claim: Claim,
}

enum Wants<'a> {
    Read,
    /// Whether the run may push at all: only after its node started it.
    Push,
    /// Moving the run's branch to this commit, which the core keeps as the one the run was let push.
    Move(&'a str),
}

impl Holder {
    /// The folder of the run's repository and the run's branch, while the claim holds the running run for this node,
    /// also after its lease ([`goals::runtime::claimed`]).
    async fn reaches(self, app: &App, wants: Wants<'_>) -> Result<(PathBuf, String), Refusal> {
        self.holds(app, wants, async |folder, branch| (folder, branch))
            .await
    }

    /// Does `work` with them before the run can end: the claim is asked for in the transaction `work` runs in.
    async fn holds<R>(
        self,
        app: &App,
        wants: Wants<'_>,
        work: impl AsyncFnOnce(PathBuf, String) -> R,
    ) -> Result<R, Refusal> {
        let (machine, run) = (self.machine.0, self.run);
        let forge = app.services.forge.as_deref();
        let found = app
            .shared(async |tx| {
                let Some(code) = goals::runtime::code(tx, machine, run, self.claim).await? else {
                    return Ok(None);
                };
                let may = match wants {
                    Wants::Read => true,
                    Wants::Push => goals::runtime::claimed(tx, machine, run, self.claim.0).await?,
                    Wants::Move(commit) => {
                        goals::runtime::claimed(tx, machine, run, self.claim.0).await?
                            && goals::run_may_push(tx, RunId(run), self.claim, None, Some(commit))
                                .await?
                    }
                };
                if !may {
                    return Ok(None);
                }
                let served = goals::runtime::served(tx, forge, Some(&code.repo)).await?;
                let folder = served.map(|s| s.folder).filter(|folder| folder.is_dir());
                Ok(Some(match folder {
                    Some(folder) => Some(work(folder, code.branch).await),
                    None => None,
                }))
            })
            .await?;
        found
            .ok_or_else(stale_claim)?
            .ok_or_else(unknown_repository)
    }

    /// Ends when the claim no longer holds the run, with the refusal that says so.
    async fn ended(self, app: &App) -> Refusal {
        loop {
            tokio::time::sleep(CLAIM_AGAIN).await;
            if let Err(refusal) = self.reaches(app, Wants::Read).await {
                return refusal;
            }
        }
    }
}

fn unknown_repository() -> Refusal {
    Refusal::not_found(
        "unknown_repository",
        "the run's repository is not one the core's Forge holds",
    )
}

/// The second version of git's protocol, when the client asks for it; any other is answered in the first.
fn protocol(headers: &HeaderMap) -> Option<&'static str> {
    let asked = headers.get("git-protocol")?;
    (asked == "version=2").then_some("version=2")
}

fn answer(service: Service, kind: &str, body: Body) -> Response {
    let kind = format!("application/x-{}-{kind}", service.name());
    let kind = HeaderValue::from_str(&kind).expect("a media type the core wrote");
    let mut answer = body.into_response();
    let headers = answer.headers_mut();
    headers.insert(header::CONTENT_TYPE, kind);
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    answer
}

async fn refs(
    State(app): AppState,
    Machine(machine): Machine,
    Path(run): Path<Uuid>,
    headers: HeaderMap,
    uri: Uri,
) -> Res {
    let claim = header_claim(&headers)?;
    let service = query(&uri, "service")
        .and_then(|name| Service::parse(&name))
        .ok_or_else(|| {
            Refusal::bad_request(
                "invalid_service",
                "service must be git-upload-pack or git-receive-pack",
            )
        })?;
    let wants = match service {
        Service::UploadPack => Wants::Read,
        Service::ReceivePack => Wants::Push,
    };
    let holder = Holder {
        machine,
        run,
        claim,
    };
    let (folder, _) = holder.reaches(&app, wants).await?;
    let refs = serving::advertise(&folder, service, protocol(&headers))
        .await
        .map_err(refused)?;
    Ok(answer(service, "advertisement", refs.into()))
}

/// The request git compresses once it names many commits, held to [`FETCH_LIMIT`] before and after.
async fn fetch_request(request: Request) -> Result<Vec<u8>, Refusal> {
    let too_large = || Refusal::too_large("too_large", "a fetch request is at most 10 MiB");
    let zipped =
        request.headers().get(header::CONTENT_ENCODING) == Some(&HeaderValue::from_static("gzip"));
    let sent = to_bytes(request.into_body(), FETCH_LIMIT)
        .await
        .map_err(|_| too_large())?;
    if !zipped {
        return Ok(sent.into());
    }
    let mut plain = Vec::new();
    GzDecoder::new(&sent[..])
        .take(FETCH_LIMIT as u64 + 1)
        .read_to_end(&mut plain)
        .map_err(|_| Refusal::bad_request("invalid_request", "the request is not gzip"))?;
    if plain.len() > FETCH_LIMIT {
        return Err(too_large());
    }
    Ok(plain)
}

async fn upload(
    State(app): AppState,
    Machine(machine): Machine,
    Path(run): Path<Uuid>,
    headers: HeaderMap,
    request: Request,
) -> Res {
    let holder = Holder {
        machine,
        run,
        claim: header_claim(&headers)?,
    };
    holder.reaches(&app, Wants::Read).await?;
    let request = fetch_request(request).await?;
    // Asked again: the claim may have ended while the request came in.
    let (folder, _) = holder.reaches(&app, Wants::Read).await?;
    let pack = serving::upload(&folder, protocol(&headers), request)
        .map_err(|error| refused(error.into()))?;
    Ok(answer(
        Service::UploadPack,
        "result",
        Body::from_stream(pack),
    ))
}

fn push_refused(error: PushError) -> Refusal {
    match error {
        PushError::Refused(_) => {
            Refusal::new(StatusCode::FORBIDDEN, "push_refused", error.to_string())
        }
        PushError::TooLarge => Refusal::too_large("too_large", error.to_string()),
        PushError::Interrupted => Refusal::bad_request("interrupted", error.to_string()),
        PushError::Forge(error) => refused(error),
    }
}

async fn receive(
    State(app): AppState,
    Machine(machine): Machine,
    Path(run): Path<Uuid>,
    headers: HeaderMap,
    request: Request,
) -> Res {
    let holder = Holder {
        machine,
        run,
        claim: header_claim(&headers)?,
    };
    let (_, branch) = holder.reaches(&app, Wants::Push).await?;
    let body = request.into_body().into_data_stream();
    let git = forge(&app)?;
    let read = async {
        let turn = git.turn(run).await;
        let push = git.read_push(body, &branch).await?;
        Ok(push.map(|push| (turn, push)))
    };
    let read = tokio::select! {
        read = read => read.map_err(push_refused)?,
        refusal = holder.ended(&app) => return Err(refusal),
    };
    let Some((turn, push)) = read else {
        return Ok(answer(Service::ReceivePack, "result", Body::empty()));
    };
    // Its own task: a node that hangs up does not kill git between taking the pack and moving the branch.
    let taken = tokio::spawn(async move {
        let _turn = turn;
        let forge = forge(&app)?;
        let writes = forge.lock().await;
        // The claim may have ended since the push began, and the commit is kept before the Forge can hold it.
        let commit = push.commit().to_owned();
        let (folder, branch) = holder.reaches(&app, Wants::Move(&commit)).await?;
        let checked = forge
            .check_push(&writes, &folder, &branch, push)
            .await
            .map_err(refused)?;
        // It may have ended while git took the pack, so it is asked for once more as the branch moves.
        let land = async |_, branch: String| forge.land(&writes, &branch, &checked).await;
        holder
            .holds(&app, Wants::Move(&commit), land)
            .await?
            .map_err(refused)?;
        Ok(checked.answer)
    });
    let said = taken.await.map_err(|error| {
        eprintln!("lina-core: run {run}: taking its push: {error}");
        Refusal::new(
            StatusCode::INTERNAL_SERVER_ERROR,
            "forge_error",
            "the push was not taken",
        )
    })??;
    Ok(answer(Service::ReceivePack, "result", said.into()))
}
