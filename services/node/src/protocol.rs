//! Node protocol client (contracts/openapi/platform-node.yaml) and direct large-file store transfers.

use std::collections::BTreeMap;
use std::io;
use std::time::Duration;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use futures_util::stream;
use lina_core::artifacts;
use lina_core::goals::contract::activity::Line;
use lina_core::goals::contract::browser::Closing;
use lina_core::goals::contract::check::{Request, Submission};
use lina_core::large_files::{Sha256, Threshold, transfer_address};
use lina_core::nodes::{Facts, Failure};
use reqwest::header::CONTENT_LENGTH;
use reqwest::{Body, Method, RequestBuilder, Response, StatusCode, Url};
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::{Value, json};
use sha2::{Digest as _, Sha256 as Hasher};
use tokio::fs::File;
use tokio::io::{AsyncReadExt as _, AsyncSeekExt as _};
use uuid::Uuid;

const CALL_TIMEOUT: Duration = Duration::from_secs(30);
/// Polls wait longer: the core reads up to 2 minutes of `after` task files before answering.
const POLL_TIMEOUT: Duration = Duration::from_secs(300);
/// Upload timeout grows by 1s per 64 KiB so slow links do not cut off retries.
const SLOWEST_UPLOAD: u64 = 64 * 1024;
const CHUNK: usize = 1024 * 1024;

#[derive(Clone, Copy, Serialize)]
pub struct Held {
    pub run: Uuid,
    pub claim: Uuid,
}

#[derive(Serialize, Deserialize)]
pub struct Exited {
    pub run: Uuid,
    pub claim_hash: String,
}

#[derive(PartialEq, Serialize)]
pub struct Failing {
    pub tool: &'static str,
    #[serde(flatten)]
    pub failure: Failure,
}

#[derive(Deserialize)]
pub struct Answer {
    pub queue_epoch: Option<Uuid>,
    #[serde(default)]
    pub reclaim_check: bool,
    pub prepare: Option<Given>,
    #[serde(default)]
    pub protected: lina_core::goals::contract::runtime::ProtectedVersions,
    pub sign_in: Option<lina_core::nodes::SignIn>,
    pub active_sign_ins: Option<Vec<Uuid>>,
    pub run: Option<Given>,
    pub stop: Vec<Uuid>,
    pub lease: f64,
    #[serde(default)]
    pub notes: Vec<Noted>,
    #[serde(default)]
    pub probe: Option<Probe>,
    /// Profile generations whose run is over, asked again on every poll until this node says each is closed.
    #[serde(default)]
    pub close_profiles: Vec<Closing>,
}

/// A harmless, deterministic check the owner asked of this node; the core gives each one exactly once.
#[derive(Deserialize)]
pub struct Probe {
    pub probe: Uuid,
    pub tools: Vec<String>,
}

#[derive(Serialize)]
pub struct ProbeReport {
    pub passed: bool,
    /// Null exactly when the probe passed.
    pub reason: Option<String>,
    pub elapsed_ms: u64,
}

#[derive(Deserialize)]
pub struct Noted {
    pub note_id: Option<Uuid>,
    pub run: Uuid,
    pub words: String,
    /// The receipt of the version of the person's answer the note carries: once the note is in the tool's input, the
    /// end report gives it back in `read`.
    #[serde(default)]
    pub answer: Option<Uuid>,
    /// The answer the note hands: it is in the run's answers file before the note reaches the tool (lina#573).
    #[serde(default)]
    pub answered: Option<lina_core::goals::contract::RunAnswer>,
}

#[derive(Deserialize)]
pub struct Given {
    #[serde(skip)]
    pub samples: std::sync::Arc<std::sync::OnceLock<std::fs::File>>,
    pub reservation: Option<lina_core::goals::contract::sizing::capacity::Reservation>,
    pub workspace_head: Option<String>,
    pub setup: Option<String>,
    pub kit: Option<String>,
    pub pinned: Option<lina_core::goals::contract::runtime::Runtime>,
    #[serde(default)]
    pub supports_end_report: bool,
    pub checkpoint: Option<lina_core::goals::contract::resume::Assignment>,
    #[serde(default)]
    pub supports_command_until: bool,
    /// The last activity sequence number the core has for the run; the next row is one more.
    #[serde(default)]
    pub activity_after: i64,
    #[serde(default)]
    pub activity_usage: BTreeMap<String, u64>,
    pub engine: Option<lina_core::goals::contract::worker::Engine>,
    /// The signed-in browser profile this claim holds (lina#168).
    pub browser: Option<lina_core::goals::contract::browser::Lease>,
    pub run: Uuid,
    pub claim: Uuid,
    #[serde(default)]
    pub claim_generation: i64,
    pub task: Uuid,
    /// The goal this run belongs to, used to label every object the run creates (lina#1035).
    #[serde(default)]
    pub goal: Option<Uuid>,
    pub tool: Option<String>,
    #[serde(default)]
    pub brief: String,
    /// The person's answers on the task, which the node writes to the run's answers file (lina#573).
    #[serde(default)]
    pub answers: Vec<lina_core::goals::contract::RunAnswer>,
    pub worker: Option<lina_core::goals::contract::worker::Worker>,
    pub repo: Option<String>,
    /// The core serves the repository itself, and `repo` is only its name (lina#2084).
    #[serde(default)]
    pub repo_from_core: bool,
    pub base: Option<String>,
    #[serde(default)]
    pub skills: Option<lina_core::goals::contract::run_skills::Skills>,
    #[serde(default)]
    pub after: Vec<lina_core::goals::contract::run_after::AfterFile>,
    #[serde(default)]
    pub secrets: Vec<Handed>,
    #[serde(default)]
    pub gpu: Option<u32>,
    /// The branch the run works on, `lina/<task id>` when the core names none (lina#600).
    #[serde(default)]
    pub branch: Option<String>,
    /// The branch was the person's: the run starts only from it on origin, as the person pushed it.
    #[serde(default)]
    pub branch_pushed: bool,
    /// The commit the person handed their branch back at: the run starts only when origin's branch is there.
    #[serde(default)]
    pub branch_at: Option<String>,
    /// The task asked for a preview of its web result (docs/core/preview.md).
    #[serde(default)]
    pub preview: bool,
    /// The one path outside its folders the person allowed this run to write (lina#403).
    #[serde(default)]
    pub write: Option<String>,
    /// Destinations this run may send to besides the core (lina#619).
    #[serde(default)]
    pub outbound: lina_core::nodes::outbound::Outbound,
}

/// Vault secret handed to a run. No Debug, Clone, or Serialize so values never leak via formatting.
#[derive(Deserialize)]
pub struct Handed {
    pub item: String,
    pub env: String,
    pub file: bool,
    #[serde(deserialize_with = "decode_b64")]
    pub value: Vec<u8>,
}

fn decode_b64<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Vec<u8>, D::Error> {
    STANDARD
        .decode(String::deserialize(deserializer)?)
        .map_err(serde::de::Error::custom)
}

#[derive(Serialize)]
pub struct Leak {
    pub item: String,
    pub file: String,
}

pub use lina_core::goals::contract::recovery::ReportCause as Cause;

#[derive(Serialize)]
pub struct Resources {
    pub class_key: String,
    pub peak_anon_mib: i32,
    pub cpu_secs: f64,
    pub wall_secs: f64,
}

#[derive(Serialize)]
pub struct Report {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub resources: Option<Resources>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub checkpoint: Option<lina_core::goals::contract::resume::Save>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub resume_error: Option<lina_core::goals::contract::resume::Failure>,
    pub cause: Cause,
    pub exit_code: Option<i32>,
    pub result: Option<String>,
    pub head: Option<String>,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub incomplete_checkout: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub limit_until: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub leak: Option<Leak>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub line: Option<String>,
    /// The receipts of the answer notes written into the tool's input before its result.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub read: Vec<Uuid>,
}

/// One request of the owner's client for the run's preview (docs/core/preview.md).
#[derive(Deserialize)]
pub struct PreviewAsk {
    pub ask: Uuid,
    pub method: String,
    pub path: String,
    pub headers: Vec<(String, String)>,
    #[serde(deserialize_with = "decode_b64")]
    pub body: Vec<u8>,
}

#[derive(Serialize)]
pub struct PreviewAnswer {
    pub status: u16,
    pub headers: Vec<(String, String)>,
    #[serde(serialize_with = "encode_b64")]
    pub body: Vec<u8>,
}

fn encode_b64<S: serde::Serializer>(bytes: &[u8], s: S) -> Result<S::Ok, S::Error> {
    s.serialize_str(&STANDARD.encode(bytes))
}

pub enum Next {
    Ask(PreviewAsk),
    Idle,
    /// The claim no longer holds the run.
    Stale,
}

#[derive(Deserialize)]
pub struct Joined {
    pub node: Uuid,
    pub token: String,
}

#[derive(Debug, thiserror::Error)]
pub enum CallError {
    #[error("end report storage unavailable")]
    Storage(#[from] io::Error),
    #[error("the core could not be reached: {0}")]
    Unreachable(#[from] reqwest::Error),
    #[error("the core answered {0}")]
    Status(StatusCode),
    /// 426: the core does not work with this node's version, and says which side to upgrade.
    #[error("the core refused this node: {0}")]
    Refused(String),
    #[error("the core's address is not a URL: {0}")]
    Address(#[from] url::ParseError),
    #[error("the core does not take the end report under this claim now")]
    StaleEnd,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Posted {
    /// 204: the core has the rows (a resent row it already has counts).
    Taken,
    /// 409 `stale_claim`: the run is no longer this node's.
    Stale,
}

impl CallError {
    pub fn away(&self) -> bool {
        match self {
            Self::Unreachable(_) | Self::Storage(_) => true,
            Self::Status(status) => status.is_server_error(),
            Self::Refused(_) | Self::Address(_) | Self::StaleEnd => false,
        }
    }

    /// How the core refuses a file sent to the wrong side of its threshold: 413 `large_file` or 422 `small_file`.
    pub fn refused_size(&self) -> bool {
        matches!(
            self,
            Self::Status(StatusCode::PAYLOAD_TOO_LARGE | StatusCode::UNPROCESSABLE_ENTITY)
        )
    }
}

pub enum Large {
    Stored,
    ByCore,
}

#[derive(Debug, thiserror::Error)]
pub enum LargeError {
    #[error(transparent)]
    Core(#[from] CallError),
    #[error("the file could not be read: {0}")]
    Read(#[from] io::Error),
    #[error("the large-file store could not be reached: {0}")]
    Unreachable(reqwest::Error),
    #[error("the large-file store answered {0}")]
    Status(StatusCode),
}

#[derive(Deserialize)]
struct SignedUpload {
    url: String,
    headers: BTreeMap<String, String>,
}

enum Asked {
    Recorded,
    Upload(SignedUpload),
}

/// Strips signed URLs from reqwest errors so signatures never reach task logs.
pub fn unreachable(error: reqwest::Error) -> LargeError {
    LargeError::Unreachable(error.without_url())
}

fn client() -> Result<reqwest::Client, reqwest::Error> {
    lina_core::http_client::builder()
        .timeout(CALL_TIMEOUT)
        .build()
}

fn api_url(core: &str) -> String {
    format!("{}/api/lina", core.trim_end_matches('/'))
}

fn base_url(core: &str) -> String {
    format!("{}/node", api_url(core))
}

async fn check_status(req: RequestBuilder, allow_4xx: bool) -> Result<Response, CallError> {
    let resp = req.send().await?;
    let s = resp.status();
    if s.is_success() || (allow_4xx && s.is_client_error()) {
        Ok(resp)
    } else if s == StatusCode::UPGRADE_REQUIRED {
        let body: Value = resp.json().await?;
        Err(body["error"]["message"]
            .as_str()
            .map_or(CallError::Status(s), |reason| {
                CallError::Refused(reason.to_owned())
            }))
    } else {
        Err(CallError::Status(s))
    }
}

/// The version this node reports to the core. A test build of the node can stand in for another release.
pub fn build() -> String {
    #[cfg(feature = "test-tools")]
    if let Ok(build) = std::env::var("LINA_NODE_BUILD") {
        return build;
    }
    lina_core::VERSION.to_owned()
}

pub async fn join(core: &str, code: &str) -> Result<Joined, CallError> {
    let url = format!("{}/join", base_url(core));
    let req = client()?
        .post(url)
        .json(&json!({"code": code, "build": build()}));
    Ok(check_status(req, false).await?.json().await?)
}

#[derive(Deserialize)]
pub struct SendAnswer {
    pub answer: lina_core::nodes::outbound::Answer,
    #[allow(
        dead_code,
        reason = "deserialized from the core outbound-send response"
    )]
    pub reason: String,
}

/// A machine whose roster entry names this node as its reader.
#[derive(Deserialize)]
pub struct MachineToCheck {
    pub name: String,
    pub host: String,
}

#[derive(Debug, Serialize)]
pub struct MachineReport {
    pub ok: bool,
    pub line: String,
}

/// The repository of a run as the core serves it to git over HTTP, to the node that holds the run (lina#2084).
pub struct ServedRepository {
    pub url: String,
    /// The headers that say so. Both are credentials, for git alone.
    pub headers: [String; 2],
}

#[derive(Clone)]
pub struct Core {
    client: reqwest::Client,
    api: String,
    base: String,
    token: String,
}

pub enum Release {
    Disk,
    Unavailable,
    MissingCommit(String),
    NotHanded,
    CheckoutFailed,
}

impl Core {
    pub fn new(core: &str, token: String) -> Result<Self, reqwest::Error> {
        Ok(Self {
            client: client()?,
            api: api_url(core),
            base: base_url(core),
            token,
        })
    }

    pub fn base_url(&self) -> &str {
        &self.base
    }

    /// The run's repository when the core serves it.
    pub fn repository(&self, given: &Given) -> Option<ServedRepository> {
        given.repo_from_core.then(|| ServedRepository {
            url: format!("{}/runs/{}/repository", self.base, given.run),
            headers: [
                format!("Authorization: Bearer {}", self.token),
                format!("x-lina-claim: {}", given.claim),
            ],
        })
    }

    pub async fn ask_send(
        &self,
        held: Held,
        host: &str,
        size: Option<u64>,
        page: bool,
        timeout: Duration,
    ) -> Result<SendAnswer, CallError> {
        let mut asked = json!({"host": host, "size": size});
        if page {
            asked["page"] = json!(true);
        }
        let url = Url::parse(&format!("{}/runs/{}/sends", self.base, held.run))?;
        let resp = self
            .req(Method::POST, url)
            .timeout(timeout)
            .header("x-lina-claim", held.claim.to_string())
            .json(&asked)
            .send()
            .await?;
        let status = resp.status();
        if status.is_success() {
            Ok(resp.json().await?)
        } else {
            Err(CallError::Status(status))
        }
    }

    fn req(&self, method: Method, url: Url) -> RequestBuilder {
        self.client.request(method, url).bearer_auth(&self.token)
    }

    fn run_url(&self, held: Held, kind: &str, name: &str) -> Result<Url, CallError> {
        let mut url = Url::parse(&self.base)?;
        if let Ok(mut segs) = url.path_segments_mut() {
            segs.extend(["runs", &held.run.to_string(), kind])
                .extend(name.split('/'));
        }
        Ok(url)
    }

    pub async fn retention(
        &self,
        inventory: &lina_core::permissions::keep::remote::Inventory,
    ) -> Result<lina_core::permissions::keep::remote::Retention, CallError> {
        let url = Url::parse(&format!("{}/snapshots/retention", self.base))?;
        let req = self.req(Method::POST, url).json(inventory);
        Ok(check_status(req, false).await?.json().await?)
    }

    pub async fn forge_check(
        &self,
        request: &lina_core::forge::jobs::Request,
    ) -> Result<Option<lina_core::forge::jobs::Job>, CallError> {
        let url = Url::parse(&format!("{}/forge/check", self.base))?;
        let req = self
            .req(Method::POST, url)
            .timeout(CALL_TIMEOUT)
            .json(request);
        Ok(check_status(req, false).await?.json().await?)
    }

    pub async fn machines_to_check(&self) -> Result<Vec<MachineToCheck>, CallError> {
        let url = Url::parse(&format!("{}/machine-reports", self.base))?;
        let req = self.req(Method::GET, url).timeout(CALL_TIMEOUT);
        Ok(check_status(req, false).await?.json().await?)
    }

    pub async fn machine_report(
        &self,
        name: &str,
        report: &MachineReport,
    ) -> Result<(), CallError> {
        let mut url = Url::parse(&self.base)?;
        if let Ok(mut segs) = url.path_segments_mut() {
            segs.extend(["machine-reports", name]);
        }
        let req = self
            .req(Method::PUT, url)
            .timeout(CALL_TIMEOUT)
            .json(report);
        check_status(req, false).await?;
        Ok(())
    }

    pub async fn snapshot(
        &self,
        reply: &Option<lina_core::nodes::copies::Reply>,
    ) -> Result<Option<lina_core::nodes::copies::Request>, CallError> {
        let url = Url::parse(&format!("{}/snapshots/next", self.base))?;
        let req = self.req(Method::POST, url).json(reply);
        Ok(check_status(req, false).await?.json().await?)
    }

    pub async fn wait(&self, epoch: Uuid, interval: Duration) -> Result<Option<Uuid>, CallError> {
        let url = Url::parse(&format!("{}/wait", self.base))?;
        let req = self.req(Method::POST, url).timeout(interval).json(&epoch);
        Ok(check_status(req, false).await?.json().await?)
    }

    pub async fn poll(
        &self,
        facts: &Facts,
        room: u32,
        capacity: (
            &[u32],
            Option<&lina_core::goals::contract::sizing::capacity::Live>,
        ),
        (tools, failing): (&[&str], &[Failing]),
        (claims, reclaims, exited, closed_profiles): (
            &[Held],
            &[crate::reclaim::CleanupReport],
            &[Exited],
            &[Closing],
        ),
    ) -> Result<Answer, CallError> {
        let (free_gpus, live) = capacity;
        let mut body = json!({
            "build": build(), "facts": facts, "room": room, "free_gpus": free_gpus,
            "accepts_wait": room > 0,
            "tools": tools, "failing": failing, "claims": claims, "exited": exited,
            "accepts_sign_in": true, "accepts_device_sign_in":true,
            "accepts_core_repository": true,
        });
        if !reclaims.is_empty() {
            body["reclaims"] = json!(reclaims);
        }
        if !closed_profiles.is_empty() {
            body["closed_profiles"] = json!(closed_profiles);
        }
        if let Some(live) = live {
            body["live"] = json!(live);
        }
        let url = Url::parse(&format!("{}/poll", self.base))?;
        let req = self
            .req(Method::POST, url)
            .timeout(POLL_TIMEOUT)
            .json(&body);
        Ok(check_status(req, false).await?.json().await?)
    }

    pub async fn release(&self, held: Held, reason: Release) -> Result<(), CallError> {
        let body = match reason {
            Release::Disk => json!({"disk_refused":held}),
            Release::Unavailable => json!({"release":held}),
            Release::MissingCommit(commit) => {
                json!({"release":held,"missing_commit":commit})
            }
            Release::NotHanded => json!({"release":held,"not_handed":true}),
            Release::CheckoutFailed => json!({"checkout_failed":held}),
        };
        let url = Url::parse(&format!("{}/poll", self.base))?;
        let req = self
            .req(Method::POST, url)
            .timeout(CALL_TIMEOUT)
            .json(&body);
        check_status(req, false).await?;
        Ok(())
    }
    pub async fn accept(
        &self,
        held: Held,
        observed: &lina_core::goals::contract::runtime::Runtime,
    ) -> Result<Option<Given>, CallError> {
        let body = json!({"start":{"run":held.run,"claim":held.claim,"observed":observed}});
        let url = Url::parse(&format!("{}/poll", self.base))?;
        let req = self
            .req(Method::POST, url)
            .header("x-lina-write-policy", "2")
            .timeout(POLL_TIMEOUT)
            .json(&body);
        Ok(check_status(req, false).await?.json::<Answer>().await?.run)
    }

    /// Posts activity rows, oldest first. The same rows may be posted again until the core takes them.
    pub async fn activity(&self, held: Held, lines: &[Line]) -> Result<Posted, CallError> {
        let url = Url::parse(&format!("{}/runs/{}/activity", self.base, held.run))?;
        let req = self
            .req(Method::POST, url)
            .json(&json!({"claim": held.claim, "lines": lines}));
        match req.send().await?.status() {
            StatusCode::NO_CONTENT => Ok(Posted::Taken),
            StatusCode::CONFLICT => Ok(Posted::Stale),
            status => Err(CallError::Status(status)),
        }
    }

    pub async fn restored(
        &self,
        held: Held,
        ack: lina_core::goals::contract::resume::Restored,
    ) -> Result<(), CallError> {
        let url = Url::parse(&format!("{}/runs/{}/activity", self.base, held.run))?;
        let req = self
            .req(Method::POST, url)
            .json(&json!({"claim":held.claim,"lines":[],"restored":ack}));
        check_status(req, false).await?;
        Ok(())
    }

    pub fn model_url(&self, run: Uuid) -> String {
        format!("{}/runs/{run}/model", self.base)
    }

    pub async fn worker_read(
        &self,
        held: Held,
        name: &str,
        args: &Value,
    ) -> Result<Value, CallError> {
        let url = Url::parse(&format!("{}/runs/{}/read", self.base, held.run))?;
        let req = self
            .req(Method::POST, url)
            .json(&json!({"claim":held.claim,"name":name,"args":args}));
        Ok(check_status(req, false).await?.json().await?)
    }

    /// Asks the core about an outward act of the run (`lina_act`), once: a `begin` the core took may have come back lost,
    /// and asking again would be read as a second attempt.
    pub async fn worker_act(&self, held: Held, args: &Value) -> Result<Value, CallError> {
        let url = Url::parse(&format!("{}/runs/{}/act", self.base, held.run))?;
        let req = self
            .req(Method::POST, url)
            .json(&json!({"claim":held.claim,"args":args}));
        Ok(check_status(req, false).await?.json().await?)
    }

    pub async fn usage(
        &self,
        held: Held,
        request: &lina_core::wire::worker::Request,
    ) -> Result<(), CallError> {
        #[derive(Serialize)]
        struct Delivery<'a> {
            claim: Uuid,
            #[serde(flatten)]
            request: &'a lina_core::wire::worker::Request,
        }
        let url = Url::parse(&format!("{}/runs/{}/usage", self.base, held.run))?;
        let body = Delivery {
            claim: held.claim,
            request,
        };
        let response = check_status(self.req(Method::POST, url).json(&body), false).await?;
        match response.status() {
            StatusCode::NO_CONTENT => Ok(()),
            status => Err(CallError::Status(status)),
        }
    }

    pub fn end_body(held: Held, report: &Report, checks: bool) -> Vec<u8> {
        #[derive(Serialize)]
        struct End<'a> {
            claim: Uuid,
            checks: bool,
            #[serde(flatten)]
            report: &'a Report,
        }
        let end = End {
            claim: held.claim,
            checks,
            report,
        };
        let bytes = serde_json::to_vec(&end).expect("serializable worker end report");
        if report.checkpoint.is_some()
            && bytes.len() > lina_core::goals::contract::resume::REPORT_LIMIT
        {
            let mut failure = json!({"claim":held.claim,"cause":"exit","exit_code":null,"head":null,"result":null,"resume_error":lina_core::goals::contract::resume::Failure::Snapshot});
            if let Some(resources) = &report.resources {
                failure["resources"] = json!(resources);
            }
            return serde_json::to_vec(&failure).unwrap();
        }
        bytes
    }

    pub async fn send_end(
        &self,
        held: Held,
        body: &[u8],
        checks: bool,
        durable: bool,
    ) -> Result<Option<Request>, CallError> {
        use lina_core::goals::contract::delivery::{DIGEST, OUTCOME};
        let digest = lina_core::goals::contract::resume::hash(body);
        let routes: &[&str] = if durable {
            &["end-report", "end"]
        } else {
            &["end"]
        };
        for route in routes {
            let url = Url::parse(&format!("{}/runs/{}/{route}", self.base, held.run))?;
            let mut req = self
                .req(Method::POST, url)
                .header(reqwest::header::CONTENT_TYPE, "application/json")
                .body(body.to_vec());
            if durable {
                req = req.header("x-lina-claim", held.claim.to_string());
            }
            let response = check_status(req, true).await?;
            let status = response.status();
            if durable {
                if status == StatusCode::CONFLICT {
                    return Err(
                        if response.json::<Value>().await?["error"]["code"] == "stale_claim" {
                            CallError::StaleEnd
                        } else {
                            CallError::Status(status)
                        },
                    );
                }
                if response.headers().get(DIGEST).and_then(|v| v.to_str().ok())
                    != Some(digest.as_str())
                {
                    return Err(CallError::Status(status));
                }
                match (
                    status,
                    response
                        .headers()
                        .get(OUTCOME)
                        .and_then(|v| v.to_str().ok()),
                ) {
                    (StatusCode::ACCEPTED, Some("pending")) if *route == "end-report" => continue,
                    (StatusCode::NO_CONTENT, Some("unknown" | "recorded")) => return Ok(None),
                    (StatusCode::OK, Some("recorded")) if checks => {
                        return Ok(Some(response.json().await?));
                    }
                    _ => return Err(CallError::Status(status)),
                }
            }
            if status == StatusCode::UNPROCESSABLE_ENTITY {
                return Err(CallError::Status(status));
            }
            if status == StatusCode::OK && checks {
                return Ok(Some(response.json().await?));
            }
            return Ok(None);
        }
        unreachable!()
    }

    pub async fn submit_check(&self, run: Uuid, result: &Submission) -> Result<(), CallError> {
        let url = Url::parse(&format!("{}/runs/{run}/check", self.base))?;
        check_status(self.req(Method::POST, url).json(result), false).await?;
        Ok(())
    }

    /// Delivers a probe report; 409 means the probe is no longer open (timed out or not this node's), so the
    /// node stops instead of retrying.
    pub async fn probe_end(&self, probe: Uuid, report: &ProbeReport) -> Result<(), CallError> {
        self.finish_request(&format!("probes/{probe}"), report)
            .await
    }

    pub async fn device_prompt(&self, id: Uuid, code: &str) -> Result<(), CallError> {
        let url = Url::parse(&format!("{}/sign-ins/{id}/prompt", self.base))?;
        let req = self.req(Method::POST, url).json(&json!({"code":code}));
        check_status(req, false).await?;
        Ok(())
    }

    pub async fn finish_request(
        &self,
        path: &str,
        report: &impl Serialize,
    ) -> Result<(), CallError> {
        let url = Url::parse(&format!("{}/{path}/end", self.base))?;
        let status = self
            .req(Method::POST, url)
            .json(report)
            .send()
            .await?
            .status();
        if status.is_success() || status == StatusCode::CONFLICT {
            Ok(())
        } else {
            Err(CallError::Status(status))
        }
    }

    /// Whether the run may push `pushing` to its branch now; `head` is the commit origin's branch was at last
    /// (lina#600).
    pub async fn may_push(
        &self,
        held: Held,
        head: Option<&str>,
        pushing: Option<&str>,
    ) -> Result<bool, CallError> {
        let url = Url::parse(&format!("{}/runs/{}/push", self.base, held.run))?;
        let req = self
            .req(Method::POST, url)
            .json(&json!({"claim": held.claim, "head": head, "pushing": pushing}));
        Ok(check_status(req, true).await?.status().is_success())
    }

    pub async fn upload(&self, held: Held, name: &str, bytes: Vec<u8>) -> Result<(), CallError> {
        let url = self.run_url(held, "artifacts", name)?;
        let sha = base16ct::lower::encode_string(&artifacts::sha256(&bytes));
        let timeout = CALL_TIMEOUT + Duration::from_secs(bytes.len() as u64 / SLOWEST_UPLOAD);
        let req = self
            .req(Method::PUT, url)
            .header("x-lina-claim", held.claim.to_string())
            .header("x-lina-sha256", sha)
            .timeout(timeout)
            .body(bytes);
        check_status(req, false).await?;
        Ok(())
    }

    /// Offers the run's preview and waits for the next request of the owner's client.
    pub async fn preview_next(&self, held: Held) -> Result<Next, CallError> {
        let url = self.run_url(held, "preview", "next")?;
        let resp = self
            .req(Method::POST, url)
            .header("x-lina-claim", held.claim.to_string())
            .send()
            .await?;
        match resp.status() {
            StatusCode::OK => Ok(Next::Ask(resp.json().await?)),
            StatusCode::NO_CONTENT => Ok(Next::Idle),
            StatusCode::CONFLICT => Ok(Next::Stale),
            status => Err(CallError::Status(status)),
        }
    }

    /// Sends what the run's server answered; a `404` means the owner's client no longer waits, which ends it too.
    pub async fn preview_answer(
        &self,
        held: Held,
        ask: Uuid,
        answer: &PreviewAnswer,
    ) -> Result<(), CallError> {
        let url = self.run_url(held, "preview", &format!("answers/{ask}"))?;
        let timeout = CALL_TIMEOUT + Duration::from_secs(answer.body.len() as u64 / SLOWEST_UPLOAD);
        let req = self
            .req(Method::POST, url)
            .header("x-lina-claim", held.claim.to_string())
            .timeout(timeout)
            .json(answer);
        check_status(req, true).await?;
        Ok(())
    }

    pub async fn large_file_url(&self, sha256: Sha256) -> Result<Url, CallError> {
        let url = Url::parse(&format!("{}/large-files/{sha256}", self.base))?;
        let answer: Value = check_status(self.req(Method::GET, url), false)
            .await?
            .json()
            .await?;
        Ok(transfer_address(
            &self.api,
            answer["url"].as_str().unwrap_or_default(),
        )?)
    }

    async fn ask_large(&self, held: Held, name: &str, ask: &Value) -> Result<Asked, CallError> {
        let url = self.run_url(held, "large-artifacts", name)?;
        let req = self
            .req(Method::POST, url)
            .header("x-lina-claim", held.claim.to_string());
        let resp = req.json(ask).send().await?;
        match resp.status() {
            StatusCode::NO_CONTENT => Ok(Asked::Recorded),
            StatusCode::ACCEPTED => Ok(Asked::Upload(resp.json().await?)),
            status => Err(CallError::Status(status)),
        }
    }

    /// Read before each upload, since the core can come back with another setting while a run works.
    pub async fn threshold(&self) -> Result<Threshold, CallError> {
        let url = Url::parse(&format!("{}/large-files", self.base))?;
        match check_status(self.req(Method::GET, url), false).await {
            Err(CallError::Status(StatusCode::NOT_FOUND)) => Ok(Threshold::DEFAULT),
            answer => Ok(answer?.json().await?),
        }
    }

    pub async fn upload_large(
        &self,
        held: Held,
        name: &str,
        file: &File,
        threshold: Threshold,
    ) -> Result<Large, LargeError> {
        if file.metadata().await?.len() <= threshold.bytes() {
            return Ok(Large::ByCore);
        }
        let (sha256, size) = hash_file(from_start(file).await?.into_std().await).await?;
        let ask = json!({"sha256": sha256.to_string(), "size": size});
        let upload = match self.ask_large(held, name, &ask).await? {
            Asked::Recorded => return Ok(Large::Stored),
            Asked::Upload(upload) => upload,
        };
        let to = transfer_address(&self.api, &upload.url).map_err(CallError::from)?;
        put_large(to, &upload.headers, from_start(file).await?, size).await?;
        match self.ask_large(held, name, &ask).await? {
            Asked::Recorded => Ok(Large::Stored),
            Asked::Upload(_) => Err(CallError::Status(StatusCode::ACCEPTED).into()),
        }
    }
}

/// The same open file, read from its start. Its path is never opened again: a worker may have put a link there.
pub async fn from_start(file: &File) -> io::Result<File> {
    let mut file = file.try_clone().await?;
    file.rewind().await?;
    Ok(file)
}

/// Hashes `file` off the runtime's threads. Each chunk is a job of its own, so a caller that stops leaves no long one.
pub async fn hash_file(mut file: impl io::Read + Send + 'static) -> io::Result<(Sha256, u64)> {
    let (mut hasher, mut chunk, mut size) = (Hasher::new(), vec![0; CHUNK], 0);
    loop {
        let read;
        (file, hasher, chunk, read) = tokio::task::spawn_blocking(move || {
            let read = file.read(&mut chunk)?;
            hasher.update(&chunk[..read]);
            io::Result::Ok((file, hasher, chunk, read))
        })
        .await
        .map_err(io::Error::other)??;
        if read == 0 {
            return Ok((Sha256(hasher.finalize().into()), size));
        }
        size += read as u64;
    }
}

async fn put_large(
    to: Url,
    headers: &BTreeMap<String, String>,
    file: File,
    size: u64,
) -> Result<(), LargeError> {
    let chunks = stream::try_unfold(file, |mut file| async move {
        let mut chunk = vec![0; CHUNK];
        let read = file.read(&mut chunk).await?;
        chunk.truncate(read);
        Ok::<_, io::Error>((read > 0).then_some((chunk, file)))
    });
    let mut req = lina_core::http_client::new()
        .put(to)
        .header(CONTENT_LENGTH, size)
        .body(Body::wrap_stream(chunks));
    for (k, v) in headers {
        req = req.header(k, v);
    }
    let resp = req.send().await.map_err(unreachable)?;
    if resp.status().is_success() {
        Ok(())
    } else {
        Err(LargeError::Status(resp.status()))
    }
}
