// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! The owner's machines, played by the test.

use std::collections::{BTreeMap, VecDeque};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread;
use std::time::Duration;

use lina_api::backend::*;

use crate::common::*;

/// Long enough for the core to say what it wants, when a test expects that it wants nothing.
pub const SETTLED: Duration = Duration::from_millis(200);

#[derive(Default)]
pub struct State {
    wanted: Vec<WorkOrder>,
    /// Everything that the cores ever asked for.
    pub asked: Vec<Vec<WorkOrder>>,
    /// Who holds an order. Nobody else gets one that has ended.
    held: BTreeMap<String, String>,
    numbers: BTreeMap<String, u64>,
    pub news: VecDeque<(Uuid, u64, JobStep)>,
}

/// The owner's machines. Clones share them, so they outlive a core.
#[derive(Clone, Default)]
pub struct Machines(Arc<(Mutex<State>, Condvar)>);

/// One core's way to them.
pub struct Way {
    machines: Machines,
    closed: AtomicBool,
}

impl Machines {
    pub fn way(&self) -> Way {
        Way {
            machines: self.clone(),
            closed: AtomicBool::new(false),
        }
    }

    pub fn with<T>(&self, change: impl FnOnce(&mut State) -> T) -> T {
        let result = change(&mut self.0.0.lock().unwrap());
        self.0.1.notify_all();
        result
    }

    fn free(&self) -> Option<WorkOrder> {
        self.with(|state| {
            let mut wanted = state.wanted.iter();
            let free = wanted.find(|order| !state.held.contains_key(&order.id.to_string()));
            free.cloned()
        })
    }

    pub fn wants(&self, order: &WorkOrder) -> bool {
        self.with(|state| state.wanted.contains(order))
    }

    /// Delivers the news under a new number and waits until it was taken.
    pub fn tell(&self, order: &WorkOrder, step: JobStep) {
        let number = self.with(|state| {
            let number = state.numbers.entry(order.id.to_string()).or_default();
            *number += 1;
            *number
        });
        self.repeat(order, number, step);
    }

    pub fn repeat(&self, order: &WorkOrder, number: u64, step: JobStep) {
        self.with(|state| state.news.push_back((order.id, number, step)));
        self.delivered();
    }

    pub fn delivered(&self) {
        eventually(|| self.with(|state| state.news.is_empty()));
    }
}

impl WorkerBackend for Way {
    fn keep(&self, wanted: Vec<WorkOrder>) {
        self.machines.with(|state| {
            state.asked.push(wanted.clone());
            state.wanted = wanted;
        });
    }

    fn run(&self, inbox: &dyn WorkInbox) {
        let (state, changed) = &*self.machines.0;
        while !self.closed.load(Ordering::SeqCst) {
            let held = state.lock().unwrap();
            let next = held.news.front().cloned();
            let Some((order, number, step)) = next else {
                drop(
                    changed
                        .wait_timeout(held, Duration::from_millis(20))
                        .unwrap(),
                );
                continue;
            };
            drop(held);
            if inbox.accept(order, number, step).is_ok() {
                self.machines.with(|state| state.news.pop_front());
            } else {
                thread::sleep(Duration::from_millis(5));
            }
        }
    }

    fn close(&self) {
        self.closed.store(true, Ordering::SeqCst);
        self.machines.0.1.notify_all();
    }
}

pub fn ended(exit_code: i64, result: &str) -> JobStep {
    JobStep::Ended(JobEnd {
        digest: [7; 32],
        finished: exit_code == 0,
        exit_code: Some(exit_code),
        result: Some(result.into()),
    })
}

pub fn started(node: &str) -> JobStep {
    JobStep::Started { node: node.into() }
}

impl Host {
    /// Gives the next work to the machine.
    pub fn take(&self, node: &str) -> WorkOrder {
        eventually(|| self.machines.free().is_some());
        let order = self.machines.free().unwrap();
        self.machines
            .with(|state| state.held.insert(order.id.to_string(), node.into()));
        self.machines.tell(&order, started(node));
        order
    }

    /// Nothing is left for a machine to take.
    pub fn is_idle(&self) -> bool {
        thread::sleep(SETTLED);
        self.machines.free().is_none()
    }

    pub fn end(&self, order: &WorkOrder, exit_code: i64, result: &str) {
        self.machines.tell(order, ended(exit_code, result));
    }
}
