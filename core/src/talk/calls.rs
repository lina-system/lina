//! The tool calls a turn has running. They go on beside the turn's loop, whatever it waits for: a call can hold the
//! events lock, a row or a store connection that the loop needs, so a loop that waited alone would never get it.

use std::collections::VecDeque;
use std::future::poll_fn;
use std::pin::pin;
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::task::Poll;

use futures_util::StreamExt as _;
use futures_util::future::BoxFuture;
use futures_util::stream::FuturesUnordered;

pub(super) struct Calls<'a, T>(Mutex<State<'a, T>>);

struct State<'a, T> {
    /// The process id of the engine that asks now.
    engine: Option<u32>,
    /// Each call gives its answer and the engine that asked.
    running: FuturesUnordered<BoxFuture<'a, (T, Option<u32>)>>,
    /// The answers not taken yet, in the order their calls ended, and whether the loop let each wait.
    ended: VecDeque<((T, Option<u32>), bool)>,
}

impl<'a, T: 'a> Calls<'a, T> {
    pub(super) fn new() -> Self {
        Self(Mutex::new(State {
            engine: None,
            running: FuturesUnordered::new(),
            ended: VecDeque::new(),
        }))
    }

    fn state(&self) -> MutexGuard<'_, State<'a, T>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Names the engine that asks from now on.
    pub(super) fn asked_by(&self, engine: Option<u32>) {
        self.state().engine = engine;
    }

    pub(super) fn push(&self, call: BoxFuture<'a, T>) {
        let state = self.state();
        let engine = state.engine;
        state
            .running
            .push(Box::pin(async move { (call.await, engine) }));
    }

    /// Whether every answer was taken: one that ended and was not taken yet still counts as in flight.
    pub(super) fn is_empty(&self) -> bool {
        let state = self.state();
        state.running.is_empty() && state.ended.is_empty()
    }

    /// The next answer, whether it had to wait for the loop since its call ended, and whether the engine that asked was
    /// replaced. It comes only inside [`Calls::during`], which polls the calls and then its work again.
    pub(super) async fn next(&self) -> (T, bool, bool) {
        poll_fn(|_| {
            let mut state = self.state();
            match state.ended.pop_front() {
                Some(((answer, engine), waited)) => {
                    Poll::Ready((answer, waited, engine != state.engine))
                }
                None => Poll::Pending,
            }
        })
        .await
    }

    /// Does `work` to its end while the calls go on. `end` ends the calls still running, which frees what they hold,
    /// but never `work`: a write dropped half way could be stored without the loop knowing.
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
                if !over && end.as_mut().poll(cx).is_ready() {
                    over = true;
                    state.running.clear();
                }
                match state.running.poll_next_unpin(cx) {
                    Poll::Ready(Some(answer)) => state.ended.push_back((answer, false)),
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

    use tokio::sync::oneshot;
    use tokio::time::timeout;

    use super::Calls;

    const BOUND: Duration = Duration::from_secs(5);

    #[tokio::test]
    async fn calls_go_on_during_a_wait_and_their_answers_keep_the_order_they_ended_in() {
        let (ended, earlier) = oneshot::channel();
        let (free, freed) = oneshot::channel();
        let calls = Calls::new();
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
            calls.asked_by(Some(2));
            assert_eq!(calls.next().await, ("no wait", false, true));
        };
        timeout(BOUND, calls.during(future::pending(), work))
            .await
            .expect("the wait ends once a call frees what it waits for");
    }

    #[tokio::test]
    async fn a_stop_during_a_wait_ends_the_calls_and_lets_the_work_finish() {
        let (held, freed) = oneshot::channel::<()>();
        let calls = Calls::new();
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
}
