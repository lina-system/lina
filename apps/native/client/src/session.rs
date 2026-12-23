// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! Keeps one state in step with the core.
//!
//! Two loops share the state in one task. `follow` holds the events socket and tells the state what changed. `read`
//! runs the reads the state asks for and keeps what is settled. Neither holds the lock while it waits.

use std::io;
use std::panic::resume_unwind;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use lina_native_state::{
    Change, ChangeMessage, ClientState, Connection, ConversationKey, Payload, ReadFailure, ReadId, ReadRequest,
};
use tokio::runtime::Handle;
use tokio::sync::Notify;
use tokio::task::{JoinError, JoinHandle, JoinSet};
use tokio::time::{Instant, sleep, sleep_until};

use crate::backoff::Backoff;
use crate::events::{Closed, EventSocket};
use crate::{Accepted, Api, ApiError, Cache, Generation, OutgoingMessage, Stored, Timing};

/// A live connection to one core, and the state it keeps. Dropping it ends the connection.
///
/// When the core refuses the token, [`Connection::Refused`] is the last change: pair again and start a new session.
#[derive(Debug)]
pub struct Session {
    shared: Arc<Shared>,
    runtime: Handle,
    task: JoinHandle<()>,
}

#[derive(Debug)]
struct Shared {
    api: Api,
    cache: Option<Arc<Cache>>,
    timing: Timing,
    state: Mutex<ClientState>,
    /// The state may have reads to begin.
    reads: Notify,
    /// The UI may have changes to take.
    changes: Notify,
    /// The state may have settled.
    settled: Notify,
    /// The app is about to quit.
    closing: Notify,
}

/// The core refused the token, which ends both loops.
struct Refused;

/// The writes to the cache, at most one at a time.
#[derive(Default)]
struct Writes {
    running: JoinSet<io::Result<Stored>>,
    /// The generation and the revision of the state that were written last. A new generation starts with no file.
    last: Option<(Generation, u64)>,
}

impl Session {
    /// Starts on `runtime`. With a cache, the state holds what was shown last when this returns.
    pub fn start(runtime: &Handle, api: Api, cache: Option<Cache>, timing: Timing) -> Self {
        let kept = cache.as_ref().and_then(|cache| {
            cache.load().unwrap_or_else(|error| {
                report("reading", &error);
                None
            })
        });
        let state = kept.map_or_else(ClientState::new, ClientState::restore);
        let shared = Arc::new(Shared {
            api,
            cache: cache.map(Arc::new),
            timing,
            state: Mutex::new(state),
            reads: Notify::new(),
            changes: Notify::new(),
            settled: Notify::new(),
            closing: Notify::new(),
        });
        let task = runtime.spawn(Arc::clone(&shared).run());
        Self {
            shared,
            runtime: runtime.clone(),
            task,
        }
    }

    /// Looks at the state. Keep it short: the session waits meanwhile.
    pub fn read<R>(&self, look: impl FnOnce(&ClientState) -> R) -> R {
        look(&self.shared.lock())
    }

    /// Waits until there are changes to take. Only one caller may wait at a time.
    pub async fn changed(&self) {
        while !self.read(ClientState::has_changes) {
            self.shared.changes.notified().await;
        }
    }

    /// Waits until everything shown matches the core, which [`changed`](Self::changed) does not tell when a read brought
    /// nothing new. Await it before [`close`](Self::close) to keep the whole screen for the next start, with a time limit,
    /// since it does not end while the core is away. Only one caller may wait at a time.
    pub async fn settled(&self) {
        while !self.read(ClientState::is_settled) {
            self.shared.settled.notified().await;
        }
    }

    /// Takes up to `max` changes, oldest first. Each names a part of the state to draw again.
    pub fn drain_changes(&self, max: usize) -> Vec<Change> {
        self.shared.lock().drain_changes(max)
    }

    /// Opens a conversation in place of the one that is open.
    pub fn open_conversation(&self, key: ConversationKey) {
        self.shared.update(|state| state.open_conversation(key));
    }

    /// Closes the open conversation.
    pub fn close_conversation(&self) {
        self.shared.update(ClientState::close_conversation);
    }

    /// Reads the page before the first message held, if there is one.
    pub fn load_older(&self) {
        self.shared.update(ClientState::request_older);
    }

    /// Sends a message and returns once the core has it. The reply arrives in the conversation.
    ///
    /// Dropping the future does not take the message back.
    ///
    /// # Errors
    /// Any [`ApiError`]. Keep the draft then. After [`ApiError::Unreachable`], send the same value again: the core
    /// takes it once.
    pub async fn send(&self, to: ConversationKey, message: OutgoingMessage) -> Result<Accepted, ApiError> {
        let shared = Arc::clone(&self.shared);
        self.call(async move |api| {
            let accepted = api.send(&to, &message).await?.accepted().await?;
            shared.update(|state| state.refresh_conversation(&to));
            Ok(accepted)
        })
        .await
    }

    /// Runs any other call of the [`Api`] on the session's runtime.
    ///
    /// # Errors
    /// What the call returns, or [`ApiError::Unreachable`] when the runtime was shut down.
    pub async fn call<T, F>(&self, work: impl FnOnce(Api) -> F) -> Result<T, ApiError>
    where
        T: Send + 'static,
        F: Future<Output = Result<T, ApiError>> + Send + 'static,
    {
        match self.runtime.spawn(work(self.shared.api.clone())).await {
            Ok(result) => result,
            Err(ended) => Err(ApiError::Unreachable(Box::new(not_a_panic(ended)))),
        }
    }

    /// Ends the connection once the cache holds what is settled now. Dropping the session skips that last write.
    pub async fn close(mut self) {
        self.shared.closing.notify_one();
        if let Err(ended) = (&mut self.task).await {
            not_a_panic(ended);
        }
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        self.task.abort();
    }
}

impl Shared {
    async fn run(self: Arc<Self>) {
        let mut writes = Writes::default();
        let refused = tokio::select! {
            refused = self.follow() => Some(refused),
            refused = self.read(&mut writes) => Some(refused),
            () = self.closing.notified() => None,
        };
        if let Some(Refused) = refused {
            // A device that was removed keeps nothing of the owner's.
            self.drop_cache().await;
            self.update(|state| state.set_connection(Connection::Refused));
        } else {
            writes.finish_one().await;
            self.keep(&mut writes);
            writes.finish_one().await;
        }
    }

    async fn follow(&self) -> Refused {
        let mut backoff = Backoff::new(self.timing);
        loop {
            let since = self.lock().cursor().cloned();
            match EventSocket::open(&self.api, since.as_ref(), self.timing.silence).await {
                Ok(mut socket) => loop {
                    match socket.next().await {
                        Ok(message) => {
                            backoff.reset();
                            self.receive(message).await;
                        }
                        Err(Closed::Refused) => return Refused,
                        Err(Closed::Lost) => break,
                    }
                },
                Err(ApiError::Unauthorized) => return Refused,
                Err(ApiError::Unreachable(_) | ApiError::Refused { .. } | ApiError::Contract(_)) => {}
            }
            self.update(|state| state.set_connection(Connection::Offline));
            sleep(backoff.next()).await;
        }
    }

    async fn receive(&self, message: ChangeMessage) {
        let resync = matches!(message, ChangeMessage::Resync { .. });
        self.update(|state| {
            if state.connection() != Connection::Online {
                state.set_connection(Connection::Online);
                state.retry_failed();
            }
            state.ingest_change(message);
        });
        // After the state took the resync, so nothing from before it can be stamped with the new generation.
        if resync {
            self.drop_cache().await;
        }
    }

    async fn read(&self, writes: &mut Writes) -> Refused {
        let mut reads = JoinSet::new();
        let mut backoff = Backoff::new(self.timing);
        let mut retry_at: Option<Instant> = None;
        loop {
            let due = self.lock().begin_reads();
            for read in due {
                reads.spawn(answer(self.api.clone(), read.id, read.request));
            }
            if writes.running.is_empty() {
                self.keep(writes);
            }
            tokio::select! {
                () = self.reads.notified() => {}
                Some(read) = reads.join_next() => match read.map_err(not_a_panic) {
                    Ok((id, Ok(payload))) => {
                        backoff.reset();
                        self.update(|state| state.ingest(id, payload));
                    }
                    Ok((_, Err(ApiError::Unauthorized))) => return Refused,
                    Ok((id, Err(error))) => {
                        self.update(|state| state.fail(id, failure(&error)));
                        retry_at.get_or_insert_with(|| Instant::now() + backoff.next());
                    }
                    Err(_cancelled) => {}
                },
                () = writes.finish_one(), if !writes.running.is_empty() => {}
                () = sleep_until(retry_at.unwrap_or_else(Instant::now)), if retry_at.is_some() => {
                    retry_at = None;
                    self.update(ClientState::retry_failed);
                }
            }
        }
    }

    /// Writes the state to the cache when it is settled and differs from what was written last.
    fn keep(&self, writes: &mut Writes) {
        let Some(cache) = &self.cache else {
            return;
        };
        // Before the snapshot: if a resync comes between the two, the write is stale rather than wrong.
        let generation = cache.generation();
        let state = self.lock();
        let current = Some((generation, state.revision()));
        if writes.last == current {
            return;
        }
        if let Some(snapshot) = state.snapshot() {
            writes.last = current;
            let cache = Arc::clone(cache);
            writes
                .running
                .spawn_blocking(move || cache.store(generation, &snapshot));
        }
    }

    async fn drop_cache(&self) {
        if let Some(cache) = self.cache.clone() {
            let dropped = tokio::task::spawn_blocking(move || cache.invalidate()).await;
            if let Ok(Err(error)) = dropped.map_err(not_a_panic) {
                report("deleting", &error);
            }
            self.reads.notify_one();
        }
    }

    fn update(&self, change: impl FnOnce(&mut ClientState)) {
        let mut state = self.lock();
        change(&mut state);
        let (has_changes, is_settled) = (state.has_changes(), state.is_settled());
        drop(state);
        self.reads.notify_one();
        if has_changes {
            self.changes.notify_one();
        }
        if is_settled {
            self.settled.notify_one();
        }
    }

    fn lock(&self) -> MutexGuard<'_, ClientState> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl Writes {
    async fn finish_one(&mut self) {
        match self.running.join_next().await.map(|write| write.map_err(not_a_panic)) {
            // After a stale write the generation is a new one, so the next round writes again.
            None | Some(Ok(Ok(Stored::Written | Stored::Stale)) | Err(_)) => {}
            Some(Ok(Err(error))) => report("writing", &error),
        }
    }
}

async fn answer(api: Api, id: ReadId, request: ReadRequest) -> (ReadId, Result<Payload, ApiError>) {
    let result = match request {
        ReadRequest::Agents => api.agents().await.map(Payload::Agents),
        ReadRequest::Items => api.items().await.map(Payload::Items),
        ReadRequest::Talk { conversation, before } => {
            api.talk_page(&conversation, before.as_ref()).await.map(Payload::Talk)
        }
    };
    (id, result)
}

fn failure(error: &ApiError) -> ReadFailure {
    match error {
        ApiError::Refused { status: 404, .. } => ReadFailure::Missing,
        ApiError::Unauthorized | ApiError::Unreachable(_) | ApiError::Refused { .. } | ApiError::Contract(_) => {
            ReadFailure::Unavailable
        }
    }
}

/// A task ends early by a panic, which goes on here, or because the runtime shuts down.
fn not_a_panic(ended: JoinError) -> JoinError {
    if ended.is_panic() {
        resume_unwind(ended.into_panic())
    } else {
        ended
    }
}

/// The app works without its cache, so a failure is told and not returned.
fn report(doing: &str, error: &io::Error) {
    eprintln!("lina-native-client: {doing} the display cache: {error}");
}
