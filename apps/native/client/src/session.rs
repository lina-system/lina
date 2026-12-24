// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! Keeps one state in step with the core.
//!
//! Two loops share the state in one task. `follow` holds the events socket and tells the state what changed. `read`
//! runs the reads the state asks for and keeps what is settled. Neither holds the lock while it waits.

mod cache_writes;

use std::panic::resume_unwind;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use lina_native_state::{
    Change, ChangeMessage, ClientState, Connection, ConversationKey, Payload, ReadFailure, ReadId, ReadRequest,
};
use tokio::runtime::Handle;
use tokio::sync::{Notify, watch};
use tokio::task::{JoinError, JoinHandle, JoinSet};
use tokio::time::{Instant, sleep, sleep_until, timeout};

use self::cache_writes::{Writes, load};
use crate::backoff::Backoff;
use crate::events::{Closed, EventSocket};
use crate::{Accepted, Api, ApiError, Cache, OutgoingMessage, Timing};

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
    /// How many messages are on their way.
    sending: watch::Sender<usize>,
}

/// The longest from the first byte sent until the core takes a message. That the core says it is still there does not
/// extend it: a message for a running turn waits until that turn takes it, which can take any time.
const TAKEN: Duration = Duration::from_secs(30);

/// Counts one message as on its way while it lives.
struct OnItsWay(Arc<Shared>);

impl OnItsWay {
    fn new(shared: &Arc<Shared>) -> Self {
        shared.sending.send_modify(|count| *count += 1);
        Self(Arc::clone(shared))
    }
}

impl Drop for OnItsWay {
    fn drop(&mut self) {
        self.0.sending.send_modify(|count| *count -= 1);
    }
}

/// The core refused the token, which ends both loops.
struct Refused;

impl Session {
    /// Starts on `runtime`. With a cache, the state holds what was shown last when this returns.
    pub fn start(runtime: &Handle, api: Api, cache: Option<Cache>, timing: Timing) -> Self {
        let state = cache
            .as_ref()
            .and_then(load)
            .map_or_else(ClientState::new, ClientState::restore);
        let shared = Arc::new(Shared {
            api,
            cache: cache.map(Arc::new),
            timing,
            state: Mutex::new(state),
            reads: Notify::new(),
            changes: Notify::new(),
            settled: Notify::new(),
            closing: Notify::new(),
            sending: watch::Sender::new(0),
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
    /// since it does not end while something shown cannot be read. Only one caller may wait at a time.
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

    /// Sends a message. The future ends once the core has it, or after 30 seconds. The reply arrives in the conversation.
    ///
    /// The message is on its way when this returns, and dropping the future does not take it back.
    ///
    /// # Errors
    /// Any [`ApiError`]. Keep the message then. When it does not say that the core refused the message or gave it up,
    /// send the same value again: the core takes it once. One that still waits for a running turn keeps its place there
    /// before later ones, but the core can take a message that does not wait, such as a numbered answer, before it.
    pub fn send(
        &self,
        to: ConversationKey,
        message: OutgoingMessage,
    ) -> impl Future<Output = Result<Accepted, ApiError>> + use<> {
        let api = self.shared.api.clone();
        let on_its_way = OnItsWay::new(&self.shared);
        self.spawn(async move {
            let taken = timeout(TAKEN, async { api.send(&to, &message).await?.accepted().await }).await;
            let accepted = taken.map_err(|silence| ApiError::Unreachable(Box::new(silence)))??;
            on_its_way.0.update(|state| state.refresh_conversation(&to));
            Ok(accepted)
        })
    }

    /// Ends once no message is on its way. Await it before the app quits, with a time limit: the core drops a message
    /// whose sender is gone before it was stored.
    pub fn all_sent(&self) -> impl Future<Output = ()> + use<> {
        let mut sending = self.shared.sending.subscribe();
        async move {
            // An error means the session is gone, and its messages with it.
            sending.wait_for(|count| *count == 0).await.ok();
        }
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
        self.spawn(work(self.shared.api.clone())).await
    }

    fn spawn<T, F>(&self, work: F) -> impl Future<Output = Result<T, ApiError>> + use<T, F>
    where
        T: Send + 'static,
        F: Future<Output = Result<T, ApiError>> + Send + 'static,
    {
        let running = self.runtime.spawn(work);
        async move {
            match running.await {
                Ok(result) => result,
                Err(ended) => Err(ApiError::Unreachable(Box::new(not_a_panic(ended)))),
            }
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
            // A device that was removed keeps nothing of the owner's: not the file, and with `Refused` not the state.
            self.drop_cache();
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
                            self.receive(message);
                        }
                        Err(Closed::Refused) => return Refused,
                        Err(Closed::Lost) => break,
                    }
                },
                Err(ApiError::Unauthorized) => return Refused,
                Err(
                    ApiError::Unreachable(_) | ApiError::Refused { .. } | ApiError::GivenUp | ApiError::Contract(_),
                ) => {}
            }
            self.update(|state| state.set_connection(Connection::Offline));
            sleep(backoff.next()).await;
        }
    }

    fn receive(&self, message: ChangeMessage) {
        let outdates_cache = match &message {
            ChangeMessage::Resync { .. } => true,
            ChangeMessage::Batch { events, .. } => !events.is_empty(),
        };
        self.update(|state| {
            if state.connection() != Connection::Online {
                state.set_connection(Connection::Online);
                state.retry_failed();
            }
            state.ingest_change(message);
        });
        // What changed may have been forgotten, so the file goes before the reads, which can fail. After the state took
        // the message, so nothing from before it can be stamped with the new generation.
        if outdates_cache {
            self.drop_cache();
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
            if writes.is_idle() {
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
                () = writes.finish_one(), if !writes.is_idle() => {}
                () = sleep_until(retry_at.unwrap_or_else(Instant::now)), if retry_at.is_some() => {
                    retry_at = None;
                    self.update(ClientState::retry_failed);
                }
            }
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

async fn answer(api: Api, id: ReadId, request: ReadRequest) -> (ReadId, Result<Payload, ApiError>) {
    let result = match request {
        ReadRequest::Agents => api.agents().await.map(Payload::Agents),
        ReadRequest::Items => api.items().await.map(Payload::Items),
        ReadRequest::Talk {
            conversation,
            before,
            limit,
        } => {
            let page = api.talk_page(&conversation, before.as_ref(), limit).await;
            page.map(Payload::Talk)
        }
    };
    (id, result)
}

fn failure(error: &ApiError) -> ReadFailure {
    match error {
        ApiError::Refused { status: 404, .. } => ReadFailure::Missing,
        ApiError::Unauthorized
        | ApiError::Unreachable(_)
        | ApiError::Refused { .. }
        | ApiError::GivenUp
        | ApiError::Contract(_) => ReadFailure::Unavailable,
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
