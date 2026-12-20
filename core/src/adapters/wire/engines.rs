use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use serde::Serialize;
use tokio::sync::{Notify, OwnedSemaphorePermit, Semaphore};

pub(crate) struct Engines {
    limit: usize,
    places: Arc<Semaphore>,
    queue: Mutex<Queue>,
}

#[derive(Clone, Copy, Eq, PartialEq, Ord, PartialOrd)]
pub(crate) enum Priority {
    Person,
    Background,
}

#[derive(Default)]
struct Queue {
    next: u64,
    waiting: BTreeMap<(Priority, u64), Arc<Notify>>,
}

#[derive(Serialize)]
pub(crate) struct Counts {
    running: usize,
    waiting: usize,
}

impl Engines {
    pub(crate) fn new(limit: usize) -> Arc<Self> {
        Arc::new(Self {
            limit,
            places: Arc::new(Semaphore::new(limit)),
            queue: Mutex::default(),
        })
    }

    pub(crate) fn counts(&self) -> Counts {
        let queue = self.queue.lock().unwrap();
        Counts {
            running: self.limit - self.places.available_permits(),
            waiting: queue.waiting.len(),
        }
    }

    pub(crate) async fn acquire(self: &Arc<Self>, priority: Priority) -> Place {
        let ready = Arc::new(Notify::new());
        let ticket = {
            let mut queue = self.queue.lock().unwrap();
            let key = (priority, queue.next);
            queue.next += 1;
            queue.waiting.insert(key, Arc::clone(&ready));
            Ticket { engines: self, key }
        };
        loop {
            {
                let mut queue = self.queue.lock().unwrap();
                if queue.waiting.keys().next() == Some(&ticket.key)
                    && let Ok(permit) = Arc::clone(&self.places).try_acquire_owned()
                {
                    queue.waiting.pop_first();
                    return Place {
                        engines: Arc::clone(self),
                        permit: Some(permit),
                    };
                }
            }
            ready.notified().await;
        }
    }

    fn wake_next(&self, queue: &Queue) {
        if self.places.available_permits() > 0
            && let Some(next) = queue.waiting.values().next()
        {
            next.notify_one();
        }
    }
}

struct Ticket<'a> {
    engines: &'a Engines,
    key: (Priority, u64),
}

impl Drop for Ticket<'_> {
    fn drop(&mut self) {
        let mut queue = self.engines.queue.lock().unwrap();
        queue.waiting.remove(&self.key);
        self.engines.wake_next(&queue);
    }
}

pub(crate) struct Place {
    engines: Arc<Engines>,
    permit: Option<OwnedSemaphorePermit>,
}

impl Drop for Place {
    fn drop(&mut self) {
        drop(self.permit.take());
        self.engines.wake_next(&self.engines.queue.lock().unwrap());
    }
}
