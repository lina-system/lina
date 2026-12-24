//! The tool calls a turn has running, and the cover that shortens its conversation. They go on beside the turn's loop,
//! whatever it waits for: each can hold the events lock, a row or a store connection that the loop needs, so a loop that
//! waited alone would never get it.

use std::collections::VecDeque;
use std::future::poll_fn;
use std::pin::pin;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, Weak};
use std::task::{Context, Poll};

use futures_util::StreamExt as _;
use futures_util::future::BoxFuture;
use futures_util::stream::FuturesUnordered;

pub(super) struct Calls<'a, T, C>(Mutex<State<'a, T, C>>);

struct State<'a, T, C> {
    /// The generation of asks that is open now. An engine that settled over its asks starts another too.
    generation: u32,
    /// Each call gives its answer and the generation that asked.
    running: FuturesUnordered<BoxFuture<'a, (T, u32)>>,
    /// The answers not taken yet, in the order their calls ended, and whether the loop let each wait.
    ended: VecDeque<((T, u32), bool)>,
    /// What undoes a dropped answer. It can wait for a lock that a call holds, and it is no answer in flight.
    undoing: FuturesUnordered<BoxFuture<'a, ()>>,
    /// The cover that runs, unless its [`Cover`] was dropped.
    cover: Weak<Mutex<Covering<'a, C>>>,
}

enum Covering<'a, C> {
    Running(BoxFuture<'a, C>),
    /// The result until it is taken; none when a stop ended the cover.
    Ended(Option<C>),
}

/// A cover that goes on beside the loop as the calls do. Dropping this drops the cover.
pub(super) struct Cover<'a, C>(Arc<Mutex<Covering<'a, C>>>);

impl<C> Cover<'_, C> {
    /// The result of the cover, once. Like [`Calls::next`] it comes only inside [`Calls::during`].
    pub(super) async fn ended(&self) -> C {
        poll_fn(|_| match &mut *lock(&self.0) {
            Covering::Ended(result) => result.take().map_or(Poll::Pending, Poll::Ready),
            Covering::Running(_) => Poll::Pending,
        })
        .await
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

impl<T, C> State<'_, T, C> {
    /// Goes on with the cover. Tells whether it ended now.
    fn poll_cover(&mut self, cx: &mut Context<'_>) -> bool {
        let Some(cover) = self.cover.upgrade() else {
            return false;
        };
        let mut covering = lock(&cover);
        let Covering::Running(running) = &mut *covering else {
            return false;
        };
        let Poll::Ready(result) = running.as_mut().poll(cx) else {
            return false;
        };
        *covering = Covering::Ended(Some(result));
        true
    }

    /// Ends the cover unless it ended before.
    fn end_cover(&self) {
        if let Some(cover) = self.cover.upgrade() {
            let mut covering = lock(&cover);
            if matches!(*covering, Covering::Running(_)) {
                *covering = Covering::Ended(None);
            }
        }
    }
}

impl<'a, T: 'a, C: 'a> Calls<'a, T, C> {
    pub(super) fn new() -> Self {
        Self(Mutex::new(State {
            generation: 0,
            running: FuturesUnordered::new(),
            ended: VecDeque::new(),
            undoing: FuturesUnordered::new(),
            cover: Weak::new(),
        }))
    }

    fn state(&self) -> MutexGuard<'_, State<'a, T, C>> {
        lock(&self.0)
    }

    /// Names the generation that asks from now on.
    pub(super) fn asked_by(&self, generation: u32) {
        self.state().generation = generation;
    }

    pub(super) fn push(&self, call: BoxFuture<'a, T>) {
        let state = self.state();
        let generation = state.generation;
        state
            .running
            .push(Box::pin(async move { (call.await, generation) }));
    }

    /// Goes on with `undo` beside the calls.
    pub(super) fn undo(&self, undo: BoxFuture<'a, ()>) {
        self.state().undoing.push(undo);
    }

    /// Drops every undo that has not ended.
    pub(super) fn end_undoing(&self) {
        self.state().undoing.clear();
    }

    /// Starts `cover`. A turn has one at a time.
    pub(super) fn cover(&self, cover: BoxFuture<'a, C>) -> Cover<'a, C> {
        let cover = Arc::new(Mutex::new(Covering::Running(cover)));
        self.state().cover = Arc::downgrade(&cover);
        Cover(cover)
    }

    /// Whether every answer was taken: one that ended and was not taken yet still counts as in flight.
    pub(super) fn is_empty(&self) -> bool {
        let state = self.state();
        state.running.is_empty() && state.ended.is_empty()
    }

    /// The next answer, whether it had to wait for the loop since its call ended, and whether it was asked in
    /// an earlier generation. It comes only inside [`Calls::during`], which polls the calls and then its work again.
    pub(super) async fn next(&self) -> (T, bool, bool) {
        poll_fn(|_| {
            let mut state = self.state();
            match state.ended.pop_front() {
                Some(((answer, generation), waited)) => {
                    Poll::Ready((answer, waited, generation != state.generation))
                }
                None => Poll::Pending,
            }
        })
        .await
    }

    /// Does `work` to its end while the calls and the cover go on. `end` ends those still running, which frees what they
    /// hold, but never `work`: a write dropped half way could be stored without the loop knowing.
    pub(super) async fn during<W>(
        &self,
        end: impl Future<Output = ()>,
        work: impl Future<Output = W>,
    ) -> W {
        let mut end = pin!(end);
        let mut work = pin!(work);
        let mut over = false;
        poll_fn(|cx| {
            loop {
                if let Poll::Ready(done) = work.as_mut().poll(cx) {
                    return Poll::Ready(done);
                }
                let mut state = self.state();
                // The work waits for something else, or it had taken them.
                state
                    .ended
                    .iter_mut()
                    .for_each(|(_, waited)| *waited = true);
                if !over {
                    over = end.as_mut().poll(cx).is_ready();
                }
                // Also what the work started since.
                if over {
                    state.running.clear();
                    state.undoing.clear();
                    state.end_cover();
                }
                while let Poll::Ready(Some(())) = state.undoing.poll_next_unpin(cx) {}
                let covered = state.poll_cover(cx);
                match state.running.poll_next_unpin(cx) {
                    Poll::Ready(Some(answer)) => state.ended.push_back((answer, false)),
                    // The work can take the cover's result now.
                    Poll::Ready(None) | Poll::Pending if covered => {}
                    Poll::Ready(None) | Poll::Pending => return Poll::Pending,
                }
            }
        })
        .await
    }
}

#[cfg(test)]
mod tests {
    use std::future;
    use std::time::Duration;

    use futures_util::FutureExt as _;
    use tokio::sync::oneshot;
    use tokio::time::timeout;

    use super::Calls;

    const BOUND: Duration = Duration::from_secs(5);

    #[tokio::test]
    async fn calls_go_on_during_a_wait_and_their_answers_keep_the_order_they_ended_in() {
        let (ended, earlier) = oneshot::channel();
        let (free, freed) = oneshot::channel();
        let calls = Calls::<_, ()>::new();
        calls.push(Box::pin(async move {
            earlier.await.unwrap();
            free.send(()).unwrap();
            "pushed first"
        }));
        calls.push(Box::pin(async move {
            ended.send(()).unwrap();
            "ended first"
        }));
        let work = async {
            freed.await.unwrap();
            assert!(!calls.is_empty());
            // The first ended while the work still waited, the second freed the work.
            assert_eq!(calls.next().await, ("ended first", true, false));
            assert_eq!(calls.next().await, ("pushed first", false, false));
            assert!(calls.is_empty());
            calls.push(Box::pin(future::ready("no wait")));
            calls.asked_by(2);
            assert_eq!(calls.next().await, ("no wait", false, true));
        };
        timeout(BOUND, calls.during(future::pending(), work))
            .await
            .expect("the wait ends once a call frees what it waits for");
    }

    #[tokio::test]
    async fn a_stop_during_a_wait_ends_the_calls_and_lets_the_work_finish() {
        let (held, freed) = oneshot::channel::<()>();
        let calls = Calls::<_, ()>::new();
        calls.push(Box::pin(async move {
            let _held = held;
            future::pending::<()>().await
        }));
        let freed = timeout(BOUND, calls.during(future::ready(()), freed))
            .await
            .expect("the stop frees what the call held");
        assert!(freed.is_err());
        assert!(calls.is_empty());
    }

    #[tokio::test]
    async fn a_call_that_starts_after_the_stop_is_ended_too() {
        let calls = Calls::<(), ()>::new();
        let work = async {
            for _ in 0..2 {
                let (held, freed) = oneshot::channel::<()>();
                calls.push(Box::pin(async move {
                    let _held = held;
                    future::pending::<()>().await
                }));
                assert!(freed.await.is_err());
            }
        };
        timeout(BOUND, calls.during(future::ready(()), work))
            .await
            .expect("the stop frees what a later call holds");
    }

    #[tokio::test]
    async fn an_undo_goes_on_during_a_wait_and_is_no_call_in_flight() {
        let (free, freed) = oneshot::channel();
        let (held, dropped) = oneshot::channel::<()>();
        let calls = Calls::<(), ()>::new();
        calls.undo(Box::pin(async move { free.send(()).unwrap() }));
        let work = async {
            assert!(calls.is_empty());
            freed.await.unwrap();
            calls.undo(Box::pin(async move {
                let _held = held;
                future::pending::<()>().await
            }));
            calls.end_undoing();
            assert!(dropped.await.is_err());
        };
        timeout(BOUND, calls.during(future::pending(), work))
            .await
            .expect("the wait ends once the undo frees what it waits for");
    }

    #[tokio::test]
    async fn a_cover_goes_on_during_a_wait_and_gives_its_result_once() {
        let (free, freed) = oneshot::channel();
        let calls = Calls::<(), _>::new();
        let cover = calls.cover(Box::pin(async move {
            free.send(()).unwrap();
            "covered"
        }));
        let work = async {
            freed.await.unwrap();
            assert_eq!(cover.ended().await, "covered");
            assert!(cover.ended().now_or_never().is_none());
        };
        timeout(BOUND, calls.during(future::pending(), work))
            .await
            .expect("the wait ends once the cover frees what it waits for");
    }

    #[tokio::test]
    async fn a_stop_and_a_dropped_handle_each_end_the_cover() {
        for stopped in [true, false] {
            let (held, freed) = oneshot::channel::<()>();
            let calls = Calls::<(), ()>::new();
            let cover = calls.cover(Box::pin(async move {
                let _held = held;
                future::pending::<()>().await
            }));
            let end = async move {
                if !stopped {
                    future::pending::<()>().await;
                }
            };
            let work = async {
                let _kept = stopped.then_some(cover);
                freed.await
            };
            let freed = timeout(BOUND, calls.during(end, work))
                .await
                .expect("the end of the cover frees what it held");
            assert!(freed.is_err());
        }
    }
}
