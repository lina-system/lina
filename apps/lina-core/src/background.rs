// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! Work beside the server that runs other programs.

use std::convert::Infallible;
use std::process::{Child, ExitStatus};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

/// How often a wait looks whether the program ended.
const LOOK: Duration = Duration::from_millis(100);

/// A running thread. Dropping it ends the work and waits for it.
pub struct Background {
    ending: Option<Sender<Infallible>>,
    thread: Option<JoinHandle<()>>,
}

/// Tells the work that it has to end.
pub struct Ending(Receiver<Infallible>);

impl Background {
    pub fn start(work: impl FnOnce(&Ending) + Send + 'static) -> Self {
        let (sender, ending) = channel();
        Self {
            ending: Some(sender),
            thread: Some(thread::spawn(move || work(&Ending(ending)))),
        }
    }
}

impl Drop for Background {
    fn drop(&mut self) {
        drop(self.ending.take());
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

impl Ending {
    /// Pauses, and returns whether the work has to end now.
    pub fn within(&self, pause: Duration) -> bool {
        self.0.recv_timeout(pause) != Err(RecvTimeoutError::Timeout)
    }

    /// Waits for the exit. `None` when `limit` passes or the work has to end first.
    pub fn exit(&self, child: &mut Child, limit: Duration) -> Option<ExitStatus> {
        let begun = Instant::now();
        loop {
            if let Ok(Some(status)) = child.try_wait() {
                return Some(status);
            }
            if begun.elapsed() >= limit || self.within(LOOK) {
                return None;
            }
        }
    }
}

/// Gives the program `grace` to end by itself, then kills it. Always reaps it.
pub fn end(mut child: Child, grace: Duration) {
    let begun = Instant::now();
    while begun.elapsed() < grace {
        if matches!(child.try_wait(), Ok(Some(_))) {
            return;
        }
        thread::sleep(Duration::from_millis(10));
    }
    let _ = child.kill();
    let _ = child.wait();
}
