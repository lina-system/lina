// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! Work on the owner's machines, through the hub of Psyche's Phoebe. The hub knows who holds a job
//! and refuses everybody else. The core says what it wants done and takes the results.
//!
//! The hub keeps briefs and results in a ledger of its own. A job leaves it once the core no longer
//! wants it and nothing works on it any more.

use std::net::SocketAddr;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use lina_contract::backend::{Fault, JobEnd, JobStep, Uuid, WorkInbox, WorkOrder, WorkerBackend};
use lina_contract::digest::sha256;
use psyche_system::fleet_pg::FleetLedger;
use psyche_system::phoebe::hub::{Hub, Inbox};
use psyche_system::phoebe::key::Digest;
use psyche_system::phoebe::records::{
    Command, Decision, Event, Job, Labels, NewJob, Phase, Policy, Receipt, Shown,
};
use psyche_system::phoebe::sqlite::SqliteLedger;
use psyche_system::phoebe::tls::Certificate;
use psyche_system::phoebe::{BoxFuture, Error, Ledger, http};
use serde_json::{Value, json};
use tokio::runtime::{Builder, Runtime};
use tokio::sync::watch;

use crate::database::{Database, SEAT, down};

/// How long an invitation can be used.
const INVITED_MINUTES: u64 = 24 * 60;
/// How soon to try again after a failure, and to look at work that is being stopped.
const AGAIN: Duration = Duration::from_secs(1);
/// How long nothing at all may happen before the next look.
const QUIET: Duration = Duration::from_secs(60);

#[derive(Default)]
struct Wish {
    /// `None` until the core has said it once.
    orders: Option<Vec<WorkOrder>>,
    closed: bool,
}

/// The owner's machines as the core sees them.
pub struct Workers {
    // Dropped in this order: what runs in the runtime, the runtime, and the server of the ledger.
    hub: Arc<Hub>,
    wish: watch::Sender<Wish>,
    /// What a machine recognizes this hub by, once it listens.
    pin: Option<Digest>,
    runtime: Runtime,
    _database: Option<Arc<Database>>,
}

impl Workers {
    /// The ledger is in the database of the journal. After `silence` the work of a machine is given
    /// to another one.
    pub fn on_database(database: Arc<Database>, silence: Duration) -> Result<Self, Fault> {
        let runtime = runtime()?;
        let ledger = runtime.block_on(FleetLedger::open(database.owner(), SEAT));
        Self::open(
            runtime,
            Arc::new(ledger.map_err(failed)?),
            silence,
            Some(database),
        )
    }

    /// For the local demo, which has no database. The ledger is a private file.
    pub fn in_file(file: &Path, silence: Duration) -> Result<Self, Fault> {
        let ledger = SqliteLedger::open(file).map_err(failed)?;
        Self::open(runtime()?, Arc::new(ledger), silence, None)
    }

    fn open(
        runtime: Runtime,
        ledger: Arc<dyn Ledger>,
        silence: Duration,
        database: Option<Arc<Database>>,
    ) -> Result<Self, Fault> {
        let silence = silence.as_millis() as u64;
        let policy = Policy {
            lease: silence * 2 / 3,
            grace: silence / 3,
            ..Policy::default()
        };
        let hub = Arc::new(Hub::new(ledger, policy));
        runtime.block_on(hub.wake()).map_err(failed)?;
        let tended = hub.clone();
        runtime.spawn(async move { tended.tend().await });
        Ok(Self {
            hub,
            wish: watch::Sender::default(),
            pin: None,
            runtime,
            _database: database,
        })
    }

    /// Lets machines in at `address`, over TLS. `certificate` is a private file, which is made when
    /// it is missing. With another one every machine has to join again.
    pub fn listen(&mut self, address: &str, certificate: &Path) -> Result<SocketAddr, Fault> {
        let certificate = Certificate::open(certificate).map_err(failed)?;
        let bound = self.runtime.block_on(async {
            let listener = tokio::net::TcpListener::bind(address).await?;
            Ok((listener.local_addr()?, listener))
        });
        let (bound, listener) = bound.map_err(|error: std::io::Error| {
            down(format!("cannot listen for workers on {address}: {error}"))
        })?;
        self.pin = Some(certificate.pin().clone());
        let hub = self.hub.clone();
        self.runtime.spawn(async move {
            // It ends with the runtime.
            let _ = http::serve(listener, hub, &certificate, std::future::pending()).await;
        });
        Ok(bound)
    }

    /// A word that lets one machine join, within a day. The machine then gets work for `tool`
    /// and for nothing else, so that it never takes what it has no program for.
    pub fn invite(&self, tool: &str) -> Result<String, Fault> {
        let labels = Labels::from([label(tool)]);
        let token = self.hub.invite(None, labels, INVITED_MINUTES);
        let token = self.runtime.block_on(token).map_err(failed)?;
        let pin = self.pin.as_ref().ok_or_else(|| down("nothing listens"))?;
        Ok(token.with_pin(pin).reveal())
    }

    /// Brings the hub in line with what is wanted. False if something still has to end.
    async fn arrange(&self, wanted: &[WorkOrder], inbox: &dyn WorkInbox) -> Result<bool, Error> {
        let mut settled = true;
        let known = self.hub.jobs(true).await?;
        for mut job in known.iter().cloned() {
            let id = job.work.id.clone();
            if wanted.iter().any(|order| order.id.to_string() == id) {
                continue;
            }
            if job.open() && job.stop_at.is_none() {
                job = self.hub.stop(&id).await?;
            }
            // Its machine is told to stop should it ever come back.
            if job.open() && self.is_deserted(&job) {
                job = self.hub.decide(&id, Decision::Abandon).await?;
            }
            if job.open() {
                settled = false;
            } else {
                self.hub.command(Command::Forget { job: id }).await?;
            }
        }
        for order in wanted {
            let id = order.id.to_string();
            if known.iter().any(|job| job.work.id == id) {
                continue;
            }
            let job = NewJob {
                id,
                payload: json!({ "tool": order.tool, "brief": order.brief }),
                needs: Labels::from([label(&order.tool)]),
                node: None,
                outward: false,
            };
            match self.hub.assign(job).await {
                Ok(_) => {}
                // For example because the brief is too long. Nobody will ever do it, and the owner
                // has to hear of that.
                Err(Error::Refused(_)) => {
                    let started = JobStep::Started {
                        node: String::new(),
                    };
                    take(inbox, order.id, 1, started)?;
                    take(inbox, order.id, 2, cut_off())?;
                }
                Err(error) => return Err(error),
            }
        }
        Ok(settled)
    }

    /// Nobody has answered for it since the stop.
    fn is_deserted(&self, job: &Job) -> bool {
        let policy = self.hub.policy();
        let limit = policy.lease + policy.grace;
        job.phase != Phase::Running
            && job
                .stop_at
                .is_some_and(|at| at.saturating_add(limit) <= self.hub.now())
    }
}

impl WorkerBackend for Workers {
    fn keep(&self, wanted: Vec<WorkOrder>) {
        self.wish.send_modify(|wish| wish.orders = Some(wanted));
    }

    fn run(&self, inbox: &dyn WorkInbox) {
        let mut wish = self.wish.subscribe();
        let mut changes = self.hub.changes();
        let news = News {
            hub: &self.hub,
            inbox,
        };
        self.runtime.block_on(async {
            loop {
                changes.borrow_and_update();
                let orders = {
                    let wish = wish.borrow_and_update();
                    if wish.closed {
                        return;
                    }
                    wish.orders.clone()
                };
                let pause = match orders {
                    None => QUIET,
                    Some(orders) => {
                        let arranged = self.arrange(&orders, inbox).await;
                        let delivered = self.hub.deliver(&news).await;
                        let done = matches!((arranged, delivered), (Ok(true), Ok(_)));
                        if done { QUIET } else { AGAIN }
                    }
                };
                tokio::select! {
                    _ = wish.changed() => {}
                    _ = changes.changed() => {}
                    () = tokio::time::sleep(pause) => {}
                }
            }
        });
    }

    fn close(&self) {
        self.wish.send_modify(|wish| wish.closed = true);
    }
}

/// Turns the hub's receipts into news for the core.
struct News<'a> {
    hub: &'a Hub,
    inbox: &'a dyn WorkInbox,
}

impl News<'_> {
    async fn step(&self, receipt: &Receipt) -> Result<Option<JobStep>, Error> {
        Ok(Some(match &receipt.event {
            Event::Claimed { node } | Event::Returned { node } => {
                JobStep::Started { node: node.clone() }
            }
            // It was handed out as often as it may be.
            Event::Lapsed { .. } if self.is_given_up(&receipt.job).await? => cut_off(),
            Event::Lapsed { .. } | Event::Requeued { .. } => JobStep::Lost,
            Event::Interrupted { .. } => cut_off(),
            Event::Finished { ok, result, .. } => ended(*ok, result),
            _ => return Ok(None),
        }))
    }

    async fn is_given_up(&self, job: &str) -> Result<bool, Error> {
        match self.hub.job(job).await {
            Ok(job) => Ok(job.shown(self.hub.policy()) == Shown::NeedsDecision),
            // It was not wanted any more.
            Err(Error::Refused(_)) => Ok(false),
            Err(error) => Err(error),
        }
    }
}

impl Inbox for News<'_> {
    fn accept<'a>(&'a self, receipt: &'a Receipt) -> BoxFuture<'a, Result<(), Error>> {
        Box::pin(async move {
            // The same transition always has the same number, also after a restart.
            let number = receipt
                .id
                .rsplit_once('/')
                .and_then(|(_, n)| n.parse().ok());
            let (Some(order), Some(number)) = (Uuid::parse(&receipt.job), number) else {
                return Ok(());
            };
            match self.step(receipt).await? {
                Some(step) => take(self.inbox, order, number, step),
                None => Ok(()),
            }
        })
    }
}

/// The core writes its journal before it answers, which waits for another runtime.
fn take(inbox: &dyn WorkInbox, order: Uuid, number: u64, step: JobStep) -> Result<(), Error> {
    tokio::task::block_in_place(|| inbox.accept(order, number, step))
        .map_err(|fault| Error::Store(fault.to_string()))
}

/// The label of the machines that offer a tool.
fn label(tool: &str) -> (String, String) {
    (format!("tool/{tool}"), "yes".to_owned())
}

/// What a worker reports. See `worker.rs`.
fn ended(ok: bool, report: &Value) -> JobStep {
    let exit_code = report["exit_code"].as_i64();
    let result = report["result"].as_str().map(str::to_owned);
    JobStep::Ended(JobEnd {
        digest: sha256(report.to_string().as_bytes()),
        finished: ok && exit_code == Some(0) && result.is_some(),
        exit_code,
        result,
    })
}

/// Nobody knows how far it came, so nobody repeats it unasked.
fn cut_off() -> JobStep {
    ended(false, &Value::Null)
}

pub(crate) fn runtime() -> Result<Runtime, Fault> {
    Builder::new_multi_thread()
        .worker_threads(2)
        .thread_name("lina-phoebe")
        .enable_all()
        .build()
        .map_err(|error| down(error.to_string()))
}

pub(crate) fn failed(error: Error) -> Fault {
    down(error.to_string())
}
