//! The image kit's paid steps behind the spend gate (#1163): `gpu.rent` rents a GPU, runs the owner's generation
//! command on it and releases it, and `image.judge` makes one paid judge call. Every command comes from the owner's
//! config (`toolbox/kits/image/config.sample.yaml`), so no vendor or account is named here. The rental commands keep
//! the contract of `image-rent-gpu/scripts/lease.mjs`.

use std::path::PathBuf;
use std::process::Stdio;
use std::time::Duration;

use rustix::process::Pid;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::process::Command;
use uuid::Uuid;

use crate::goals::spend::{Call, Charge, Manifest, PaidTool, Receipt};
use crate::kits;

pub const GPU_RENT: &str = "gpu.rent";
pub const IMAGE_JUDGE: &str = "image.judge";

/// How long a release waits before it asks the service again.
const RETRY: Duration = Duration::from_secs(1);

/// The keys of the owner's config this adapter reads. The skills read the others.
#[derive(Clone, Debug, Deserialize)]
pub struct Config {
    rental: Rental,
    gpu: Value,
    /// Runs on the rented GPU with the lease id in `LEASE_ID`, for at most the minutes the call reserved.
    generate: Argv,
    /// One paid judge call. It prints `{"cost_micros": <n>}`.
    judge: Argv,
}

/// `rent` gets `{"gpu": .., "call": ..}` and prints `{"lease": <id>}`, or `{"refused": true}` when it rented
/// nothing. `status` prints `{"state": "released", "cost_micros": <n>}` once the lease is released.
#[derive(Clone, Debug, Deserialize)]
struct Rental {
    rent: Argv,
    release: Argv,
    status: Argv,
}

/// A program and its arguments, where `{lease}` and `{call}` stand for the lease and call ids.
#[derive(Clone, Debug, Deserialize)]
#[serde(try_from = "Vec<String>")]
struct Argv(Vec<String>);

impl TryFrom<Vec<String>> for Argv {
    type Error = &'static str;

    fn try_from(argv: Vec<String>) -> Result<Self, Self::Error> {
        if argv.first().is_some_and(|program| !program.is_empty()) {
            Ok(Self(argv))
        } else {
            Err("a command is a non-empty list of strings")
        }
    }
}

/// Where one paid call stands at the service, kept on disk so a stop after a restart finds what to release.
#[derive(Debug, Deserialize, Serialize)]
#[serde(tag = "state", rename_all = "snake_case")]
enum Record {
    /// The service was asked for a GPU and named no lease yet, so one may exist that nothing can release.
    Renting,
    Rented {
        lease: String,
    },
    /// The judge was called and has not answered.
    Judging,
    /// Nothing is held at the service. `cost_micros` is `None` when the service reported no cost.
    Ended {
        cost_micros: Option<i64>,
    },
}

/// Ends a command and every process it started when dropped, so nothing it started outlives the rental, also when
/// the spend gate drops the call at its deadline.
struct Tree(Pid);

impl Drop for Tree {
    fn drop(&mut self) {
        crate::process::kill_trees(&[self.0]);
    }
}

pub struct Adapter {
    manifest: Manifest,
    config: Config,
    folder: PathBuf,
}

impl Adapter {
    /// `folder` is the kit's one working folder on this core, the same across restarts: the generation command runs
    /// in it, and `paid/<call id>.json` holds where each paid call stands. A call with no record there never asked a
    /// service for anything, so recovery must use the folder the call started in.
    pub fn new(config: Config, folder: PathBuf) -> Self {
        let manifest = kits::bundled()
            .iter()
            .find(|kit| kit.kind.as_str() == "image")
            .expect("toolbox/kits/image is compiled in and checked by the kit tests")
            .paid_tools
            .clone();
        Self {
            manifest,
            config,
            folder,
        }
    }

    fn record_path(&self, id: Uuid) -> PathBuf {
        self.folder.join("paid").join(format!("{id}.json"))
    }

    async fn read(&self, id: Uuid) -> std::io::Result<Option<Record>> {
        match tokio::fs::read(self.record_path(id)).await {
            Ok(bytes) => Ok(Some(serde_json::from_slice(&bytes)?)),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(error),
        }
    }

    /// Replaces the record whole, so a crash leaves the old one or the new one.
    async fn write(&self, id: Uuid, record: &Record) -> std::io::Result<()> {
        let path = self.record_path(id);
        if let Some(parent) = path.parent() {
            tokio::fs::create_dir_all(parent).await?;
        }
        let partial = path.with_extension("json.partial");
        tokio::fs::write(&partial, serde_json::to_vec(record)?).await?;
        tokio::fs::rename(&partial, &path).await
    }

    /// Rents, generates and leaves the lease on record for `stop` to release. A failure leaves the record where it
    /// stands, which `stop` reads: no record means nothing was rented.
    async fn rent_and_generate(&self, call: &Call<'_>) -> std::io::Result<()> {
        self.write(call.id, &Record::Renting).await?;
        let input = json!({"gpu": self.config.gpu, "call": call.id});
        let answer = run(&self.config.rental.rent, call.id, None, Some(input)).await;
        let lease = answer.as_ref().and_then(|answer| answer.get("lease"));
        let refused = answer.as_ref().and_then(|answer| answer.get("refused"));
        if let Some(lease) = lease.and_then(Value::as_str).filter(|l| !l.is_empty()) {
            self.write(
                call.id,
                &Record::Rented {
                    lease: lease.to_owned(),
                },
            )
            .await?;
            self.generate(call, lease).await;
        } else if refused == Some(&Value::Bool(true)) {
            let refused = Record::Ended {
                cost_micros: Some(0),
            };
            self.write(call.id, &refused).await?;
        }
        Ok(())
    }

    /// Runs the generation command for at most the reserved minutes. Its exit is the run's to read from its own
    /// files: the spend gate settles the rental either way.
    async fn generate(&self, call: &Call<'_>, lease: &str) {
        let argv = fill(&self.config.generate, call.id, Some(lease));
        let minutes = Duration::from_secs(60u64.saturating_mul(call.units.unsigned_abs()));
        let Ok(mut child) = Command::new(&argv[0])
            .args(&argv[1..])
            .current_dir(&self.folder)
            .env("LEASE_ID", lease)
            .env("CALL_ID", call.id.to_string())
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .process_group(0)
            .kill_on_drop(true)
            .spawn()
        else {
            return;
        };
        let _tree = child
            .id()
            .and_then(|id| Pid::from_raw(i32::try_from(id).ok()?))
            .map(Tree);
        let _ = tokio::time::timeout(minutes, child.wait()).await;
    }

    async fn judge(&self, call: &Call<'_>) -> std::io::Result<()> {
        self.write(call.id, &Record::Judging).await?;
        let input = json!({"call": call.id, "units": call.units});
        let answer = run(&self.config.judge, call.id, None, Some(input)).await;
        let cost_micros = answer.as_ref().and_then(cost);
        self.write(call.id, &Record::Ended { cost_micros }).await
    }

    /// Asks the service to release `lease` until it says the lease is released, and returns the cost it reports.
    async fn release(&self, id: Uuid, lease: &str) -> Option<i64> {
        loop {
            run(&self.config.rental.release, id, Some(lease), None).await;
            let status = run(&self.config.rental.status, id, Some(lease), None).await;
            if let Some(status) = status
                && status.get("state") == Some(&json!("released"))
            {
                return cost(&status);
            }
            tokio::time::sleep(RETRY).await;
        }
    }
}

impl PaidTool for Adapter {
    fn manifest(&self) -> &Manifest {
        &self.manifest
    }

    /// The tool runs, then ends through `stop`, so a finished call and a stopped one release the GPU the same way.
    async fn start(&self, call: &Call<'_>) -> Receipt {
        // A failed write leaves the record `stop` reads, and the spend gate warns on what it cannot confirm.
        let _ = match call.tool {
            GPU_RENT => self.rent_and_generate(call).await,
            IMAGE_JUDGE => self.judge(call).await,
            // The spend gate quotes a call from this kit's manifest, which declares only the two tools above.
            _ => Ok(()),
        };
        Receipt {
            charge: self.stop(call.id).await.unwrap_or(Charge::Unknown),
            results: Vec::new(),
        }
    }

    /// Safe to repeat and to call after a restart: an ended call answers its recorded cost and calls no service.
    /// A rental the service never named cannot be released or confirmed, so the stop never answers and the spend
    /// gate's deadline marks the stop unconfirmed.
    async fn stop(&self, id: Uuid) -> Option<Charge> {
        let cost_micros = match self.read(id).await {
            Ok(None) => Some(0),
            Ok(Some(Record::Ended { cost_micros })) => return cost_micros.map(Charge::Cost),
            Ok(Some(Record::Rented { lease })) => self.release(id, &lease).await,
            Ok(Some(Record::Judging)) => None,
            Ok(Some(Record::Renting)) | Err(_) => std::future::pending().await,
        };
        let _ = self.write(id, &Record::Ended { cost_micros }).await;
        cost_micros.map(Charge::Cost)
    }
}

fn fill(argv: &Argv, call: Uuid, lease: Option<&str>) -> Vec<String> {
    let call = call.to_string();
    argv.0
        .iter()
        .map(|arg| {
            let arg = arg.replace("{call}", &call);
            match lease {
                Some(lease) => arg.replace("{lease}", lease),
                None => arg,
            }
        })
        .collect()
}

/// Runs a service command and reads its answer: the JSON it prints when it exits 0.
async fn run(argv: &Argv, call: Uuid, lease: Option<&str>, input: Option<Value>) -> Option<Value> {
    use tokio::io::AsyncWriteExt;

    let argv = fill(argv, call, lease);
    let mut child = Command::new(&argv[0])
        .args(&argv[1..])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn()
        .ok()?;
    if let Some(mut stdin) = child.stdin.take() {
        let text = input.map(|input| input.to_string()).unwrap_or_default();
        let _ = stdin.write_all(text.as_bytes()).await;
    }
    let output = child.wait_with_output().await.ok()?;
    if !output.status.success() {
        return None;
    }
    serde_json::from_slice(&output.stdout).ok()
}

/// A cost the service reported: a whole, non-negative number of millionths.
fn cost(answer: &Value) -> Option<i64> {
    answer
        .get("cost_micros")
        .and_then(Value::as_i64)
        .filter(|n| *n >= 0)
}
