// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! The collectors: they run plugins on a schedule from the stored cursor and write to the
//! store that the server reads from.

use std::collections::HashSet;
use std::io;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant, SystemTime};

use lina_channels::sdk::*;

use super::micros;
use crate::backend::{Channels, Fault};

/// A plugin whose cursor moves for ever must not run for ever.
const PASS_BATCHES: u32 = 100;

/// A plugin that the core runs for one source.
#[derive(Clone, Debug)]
pub struct Collector {
    pub source: SourceId,
    pub command: PluginCommand,
    /// The pause between two passes.
    pub every: Duration,
    /// How long one pass may take with all its batches. The time limit of the command
    /// holds for one batch.
    pub limit: Duration,
}

/// What one pass brought in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Collected {
    pub batches: u32,
    pub report: IngestReport,
    /// Items refused as malformed or with an impossible time.
    pub rejected: u64,
    /// Complete only when every batch was.
    pub status: PassStatus,
    /// The pass reached its bounds before the plugin had handed in everything.
    pub more: bool,
}

impl Collector {
    /// Runs one pass from the stored cursor, batch after batch while the plugin has more.
    /// Each batch is stored before the next one starts. After an error the next pass
    /// starts from the last batch that was stored. An excluded source runs nothing.
    pub fn collect_once(&self, channels: &Mutex<Channels>) -> Result<Collected, Fault> {
        self.pass(channels, &AtomicBool::new(false))
    }

    fn pass(&self, channels: &Mutex<Channels>, ended: &AtomicBool) -> Result<Collected, Fault> {
        let store = || channels.lock().expect("messenger store");
        let begun = Instant::now();
        let mut pass = Collected {
            batches: 0,
            report: IngestReport::default(),
            rejected: 0,
            status: PassStatus::Complete,
            more: false,
        };
        loop {
            // The owner can exclude a room between two batches. A plugin can take
            // minutes, so it does not hold the lock.
            let (policy, cursor) = {
                let store = store();
                (store.exclusions()?, store.cursor(&self.source)?)
            };
            let request = PluginRequest::new(self.source.clone(), cursor.clone(), &policy);
            let Some(request) = request else {
                pass.more = false;
                return Ok(pass);
            };
            let mut command = self.command.clone();
            let left = self.limit.saturating_sub(begun.elapsed());
            command.timeout = command.timeout.min(left);
            let now = micros(SystemTime::now());
            let mut batch = command.collect_until(&request, &policy, now, ended);
            if ended.load(Ordering::SeqCst) {
                // The core cut it off, which says nothing about the source.
                return Ok(pass);
            }
            pass.more = goes_on(&batch, cursor.as_deref());
            // One pass has one status, or its last batch would hide what an earlier one missed.
            match batch.status {
                PassStatus::Complete => batch.status = pass.status,
                // An earlier batch was read.
                PassStatus::Failed(code) if pass.batches > 0 => {
                    pass.status = PassStatus::Partial(code);
                }
                status => pass.status = status,
            }
            let (excluded, rejected) = (batch.excluded, batch.rejected);
            let report = store().store_batch(batch, SystemTime::now())?;
            pass.batches += 1;
            pass.rejected += rejected;
            pass.report.stored += report.stored;
            pass.report.revised += report.revised;
            pass.report.duplicate += report.duplicate;
            pass.report.excluded += excluded + report.excluded;
            if !pass.more || pass.batches == PASS_BATCHES || begun.elapsed() >= self.limit {
                return Ok(pass);
            }
        }
    }
}

/// Whether to ask the plugin again at once.
fn goes_on(batch: &PluginBatch, asked: Option<&str>) -> bool {
    let waits = matches!(
        batch.status,
        PassStatus::Failed(_)
            | PassStatus::Partial(
                PassCode::AuthExpired
                    | PassCode::CredentialMissing
                    | PassCode::GrantRefused
                    | PassCode::RateLimited
                    | PassCode::Unavailable
            )
    );
    // Some plugins give a new cursor each time, also when there was nothing to read.
    let brought = !batch.messages.is_empty() || batch.excluded + batch.rejected > 0;
    !waits
        && batch.cursor.is_some()
        && batch.cursor.as_deref() != asked
        && batch.has_more.unwrap_or(brought)
}

/// The running collectors, each on a thread of its own so that a slow one holds up no
/// other. Dropping it ends them and the plugins they run.
pub struct Collectors {
    ended: Arc<AtomicBool>,
    running: Vec<(Arc<Mutex<ChannelPass>>, JoinHandle<()>)>,
}

impl Collectors {
    /// `channels` writes to the store the server reads from. The first pass starts at once.
    pub fn start(channels: Channels, collectors: Vec<Collector>) -> io::Result<Self> {
        let invalid = |message| Err(io::Error::new(io::ErrorKind::InvalidInput, message));
        let mut sources = HashSet::new();
        for collector in &collectors {
            if !sources.insert(&collector.source) {
                return invalid("two collectors would share the cursor of one source");
            }
            if !collector.command.program.is_absolute() {
                return invalid("a collector needs the absolute path of its program");
            }
            if collector.every.is_zero() || collector.command.timeout.is_zero() {
                return invalid("a collector needs a pause and a time limit");
            }
            // The pass would end each such batch early and never get past it.
            if collector.command.timeout > collector.limit {
                return invalid("one batch may not take longer than a pass");
            }
        }
        let channels = Arc::new(Mutex::new(channels));
        let ended = Arc::new(AtomicBool::new(false));
        let running = collectors.into_iter().map(|collector| {
            let pass = ChannelPass::new(collector.source.as_str(), "core");
            let pass = Arc::new(Mutex::new(pass));
            let (channels, ended, kept) = (channels.clone(), ended.clone(), pass.clone());
            let thread = thread::spawn(move || collector.run(&channels, &ended, &kept));
            (pass, thread)
        });
        Ok(Self {
            running: running.collect(),
            ended,
        })
    }

    /// The latest good and failed pass of each source. Unlike the status in the store,
    /// it also shows that the store itself failed.
    pub fn passes(&self) -> Vec<ChannelPass> {
        let passes = self.running.iter();
        passes
            .map(|(pass, _)| pass.lock().expect("collector status").clone())
            .collect()
    }
}

impl Drop for Collectors {
    fn drop(&mut self) {
        self.ended.store(true, Ordering::SeqCst);
        for (_, thread) in &self.running {
            thread.thread().unpark();
        }
        for (_, thread) in self.running.drain(..) {
            let _ = thread.join();
        }
    }
}

impl Collector {
    fn run(&self, channels: &Mutex<Channels>, ended: &AtomicBool, kept: &Mutex<ChannelPass>) {
        while !ended.load(Ordering::SeqCst) {
            let result = self.pass(channels, ended);
            let at = SystemTime::now();
            {
                let mut kept = kept.lock().expect("collector status");
                match result {
                    // Excluded or cut off by the end of the core.
                    Ok(pass) if pass.batches == 0 => false,
                    Ok(pass) => match pass.status {
                        PassStatus::Complete => {
                            let IngestReport {
                                stored,
                                revised,
                                duplicate,
                                ..
                            } = pass.report;
                            kept.record_good(at, ItemCount::Count(stored + revised + duplicate))
                        }
                        PassStatus::Partial(code) | PassStatus::Failed(code) => {
                            kept.record_failed(at, code.as_str())
                        }
                    },
                    Err(fault) => kept.record_failed(at, fault.kind.code()),
                };
            }
            let paused = Instant::now();
            while !ended.load(Ordering::SeqCst) {
                let left = self.every.saturating_sub(paused.elapsed());
                if left.is_zero() {
                    break;
                }
                thread::park_timeout(left);
            }
        }
    }
}
