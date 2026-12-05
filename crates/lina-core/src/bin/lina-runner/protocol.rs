//! The machine's side of the runner protocol (docs/api/runner.yaml).

use std::time::Duration;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use lina_core::artifacts;
use lina_core::work::{Facts, Failure};
use reqwest::{StatusCode, Url};
use serde::{Deserialize, Deserializer, Serialize};
use uuid::Uuid;

/// Bounds a call, so a core that stops answering is a failed call and not a stuck loop.
const CALL_TIMEOUT: Duration = Duration::from_secs(30);

/// A poll's answer may carry a run with the files of the tasks it comes after, which the core reads for up to 2 minutes
/// before it answers and which then travel in the answer, so a poll waits longer than any other call.
const POLL_TIMEOUT: Duration = Duration::from_secs(300);

/// An upload has CALL_TIMEOUT and a second more for each this many bytes: a file that a slow link cannot send in
/// CALL_TIMEOUT would otherwise be cut off on every try, and the end report would never go out.
const SLOWEST_UPLOAD: u64 = 64 * 1024;

/// A run this machine holds, under its claim.
#[derive(Clone, Copy, Serialize)]
pub struct Held {
    pub run: Uuid,
    pub claim: Uuid,
}

/// A tool that failed its proof. It is not among the poll's tools.
#[derive(PartialEq, Serialize)]
pub struct Failing {
    pub tool: &'static str,
    #[serde(flatten)]
    pub failure: Failure,
}

#[derive(Serialize)]
struct Poll<'a> {
    facts: &'a Facts,
    room: u32,
    free_gpus: &'a [u32],
    tools: &'a [&'a str],
    failing: &'a [Failing],
    claims: &'a [Held],
}

#[derive(Deserialize)]
pub struct Answer {
    pub run: Option<Given>,
    pub stop: Vec<Uuid>,
    /// In seconds.
    pub lease: f64,
    /// The notes left for runs this poll renewed, in the order they were left. An older core sends none.
    #[serde(default)]
    pub notes: Vec<Noted>,
}

/// A note for a run that is running.
#[derive(Deserialize)]
pub struct Noted {
    pub run: Uuid,
    pub words: String,
}

#[derive(Deserialize)]
pub struct Given {
    pub run: Uuid,
    pub claim: Uuid,
    pub task: Uuid,
    pub tool: Option<String>,
    pub brief: String,
    pub repo: Option<String>,
    pub base: Option<String>,
    /// The files of the skills the run needs.
    #[serde(default)]
    pub skills: Option<lina_core::run_skills::Skills>,
    /// The files of the tasks the run's task comes after.
    #[serde(default)]
    pub after: Vec<lina_core::run_after::AfterFile>,
    /// The vault items the run needs, each with its value. An older core sends none.
    #[serde(default)]
    pub secrets: Vec<Handed>,
    /// The GPU a batch run holds, by its index on this machine. An older core sends none.
    #[serde(default)]
    pub gpu: Option<u32>,
}

/// One vault item of the run. It has no Debug, Clone or Serialize, so its value goes nowhere the runner does not put
/// it.
#[derive(Deserialize)]
pub struct Handed {
    /// The item's title, which the brief and a leak name.
    pub item: String,
    /// The variable the tool reads.
    pub env: String,
    /// The variable holds the path of a file that holds the value.
    pub file: bool,
    #[serde(deserialize_with = "decode")]
    pub value: Vec<u8>,
}

fn decode<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Vec<u8>, D::Error> {
    let text = String::deserialize(deserializer)?;
    STANDARD.decode(text).map_err(serde::de::Error::custom)
}

/// A value of the run's secrets that the runner found in what it was about to send.
#[derive(Serialize)]
pub struct Leak {
    /// The item's title.
    pub item: String,
    /// What held the value.
    pub file: String,
}

#[derive(Clone, Copy, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Cause {
    Exit,
    Timeout,
}

/// How a run ended, as its end report carries it.
#[derive(Serialize)]
pub struct Report {
    pub cause: Cause,
    /// None when a signal ended the tool or its set-up failed.
    pub exit_code: Option<i32>,
    /// The text of work/RESULT.md.
    pub result: Option<String>,
    /// The commit origin's branch of the task had after this run's last push.
    pub head: Option<String>,
    /// When the tool's usage limit resets, in epoch seconds, for a tool that stopped on it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub limit_until: Option<i64>,
    /// The value the runner found, after which nothing more of the run left the machine.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub leak: Option<Leak>,
    /// The tool's last non-empty line. The core keeps it on a run whose result it cannot read.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub line: Option<String>,
}

#[derive(Serialize)]
struct End<'a> {
    claim: Uuid,
    #[serde(flatten)]
    report: &'a Report,
}

#[derive(Serialize)]
struct Join<'a> {
    code: &'a str,
}

/// What a join gives the machine.
#[derive(Deserialize)]
pub struct Joined {
    pub machine: Uuid,
    pub token: String,
}

#[derive(Debug, thiserror::Error)]
pub enum CallError {
    #[error("the core could not be reached: {0}")]
    Unreachable(#[from] reqwest::Error),
    #[error("the core answered {0}")]
    Status(StatusCode),
    #[error("the core's address is not a URL: {0}")]
    Address(#[from] url::ParseError),
}

fn client() -> Result<reqwest::Client, reqwest::Error> {
    reqwest::Client::builder().timeout(CALL_TIMEOUT).build()
}

/// Where the core at this URL serves the runner protocol.
fn base(core: &str) -> String {
    format!("{}/api/lina/runner", core.trim_end_matches('/'))
}

/// Trades a join code for a machine token. The one call with no bearer: the machine has no token yet.
pub async fn join(core: &str, code: &str) -> Result<Joined, CallError> {
    let response = client()?
        .post(format!("{}/join", base(core)))
        .json(&Join { code })
        .send()
        .await?;
    if response.status() != StatusCode::OK {
        return Err(CallError::Status(response.status()));
    }
    Ok(response.json().await?)
}

/// The core this machine joined, and its machine token.
pub struct Core {
    pub(crate) client: reqwest::Client,
    pub(crate) base: String,
    pub(crate) token: String,
}

impl Core {
    pub fn new(core: &str, token: String) -> Result<Self, reqwest::Error> {
        Ok(Self {
            client: client()?,
            base: base(core),
            token,
        })
    }

    pub async fn poll(
        &self,
        facts: &Facts,
        room: u32,
        free_gpus: &[u32],
        tools: &[&str],
        failing: &[Failing],
        claims: &[Held],
    ) -> Result<Answer, CallError> {
        let response = self
            .client
            .post(format!("{}/poll", self.base))
            .bearer_auth(&self.token)
            .timeout(POLL_TIMEOUT)
            .json(&Poll {
                facts,
                room,
                free_gpus,
                tools,
                failing,
                claims,
            })
            .send()
            .await?;
        if response.status() != StatusCode::OK {
            return Err(CallError::Status(response.status()));
        }
        Ok(response.json().await?)
    }

    /// Delivers the end report. Ok also when the core refused it: under a stale claim the report has nowhere to go,
    /// and any other refusal would be the same on the next try. Then the lease runs out and, after the hold, another poll
    /// takes the run.
    pub async fn end(&self, held: Held, report: &Report) -> Result<(), CallError> {
        let response = self
            .client
            .post(format!("{}/runs/{}/end", self.base, held.run))
            .bearer_auth(&self.token)
            .json(&End {
                claim: held.claim,
                report,
            })
            .send()
            .await?;
        match response.status() {
            status if status.is_success() || status.is_client_error() => Ok(()),
            status => Err(CallError::Status(status)),
        }
    }

    /// Puts one file of the run under its claim, with the sha256 the core checks it against. Anything but success is
    /// an error: the core rejects a run whose result names a file it never got, so the caller tries again while the
    /// core cannot be reached or answers a server error.
    pub async fn upload(&self, held: Held, name: &str, bytes: Vec<u8>) -> Result<(), CallError> {
        let mut url = Url::parse(&self.base)?;
        // A path of the core's own, so it has segments to extend; each part of the name is escaped on its own.
        if let Ok(mut segments) = url.path_segments_mut() {
            segments
                .extend(["runs", &held.run.to_string(), "artifacts"])
                .extend(name.split('/'));
        }
        let sha256: String = artifacts::sha256(&bytes)
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect();
        let response = self
            .client
            .put(url)
            .bearer_auth(&self.token)
            .header("x-lina-claim", held.claim.to_string())
            .header("x-lina-sha256", sha256)
            .timeout(CALL_TIMEOUT + Duration::from_secs(bytes.len() as u64 / SLOWEST_UPLOAD))
            .body(bytes)
            .send()
            .await?;
        match response.status() {
            status if status.is_success() => Ok(()),
            status => Err(CallError::Status(status)),
        }
    }
}
