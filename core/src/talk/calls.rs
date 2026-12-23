//! The tool calls a turn has running. The turn's loop is all that polls them, so a call makes no progress while the loop
//! waits for something else. A wait for what a call can hold, as the events lock, goes through [`Calls::during`]:
//! otherwise the loop waits for the call and the call for the loop, for ever.

use std::collections::VecDeque;
use std::pin::pin;

use futures_util::StreamExt as _;
use futures_util::future::BoxFuture;
use futures_util::stream::FuturesUnordered;

pub(super) struct Calls<'a, T> {
    running: FuturesUnordered<BoxFuture<'a, T>>,
    /// The answers of calls that ended during a wait, in the order they ended.
    ended: VecDeque<T>,
}

impl<'a, T> Calls<'a, T> {
    pub(super) fn new() -> Self {
        Self {
            running: FuturesUnordered::new(),
            ended: VecDeque::new(),
        }
    }

    pub(super) fn push(&self, call: BoxFuture<'a, T>) {
        self.running.push(call);
    }

    /// Whether every answer was taken: one that ended during a wait still counts as in flight.
    pub(super) fn is_empty(&self) -> bool {
        self.running.is_empty() && self.ended.is_empty()
    }

    /// The next answer, and whether it had to wait for the loop since its call ended.
    pub(super) async fn next(&mut self) -> Option<(T, bool)> {
        if let Some(answer) = self.ended.pop_front() {
            return Some((answer, true));
        }
        self.running.next().await.map(|answer| (answer, false))
    }

    /// Does `work` to its end while the calls go on. `stop` ends the calls still running, which frees what they hold,
    /// but never `work`: a write dropped half way could be stored without the loop knowing.
    pub(super) async fn during<W>(
        &mut self,
        stop: impl Future<Output = ()>,
        work: impl Future<Output = W>,
    ) -> W {
        let mut stop = pin!(stop);
        let mut work = pin!(work);
        let mut stopped = false;
        loop {
            tokio::select! {
                biased;
                done = &mut work => return done,
                () = &mut stop, if !stopped => {
                    stopped = true;
                    self.running.clear();
                }
                Some(answer) = self.running.next() => self.ended.push_back(answer),
            }
        }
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
        let mut calls = Calls::new();
        calls.push(Box::pin(async move {
            earlier.await.unwrap();
            free.send(()).unwrap();
            "pushed first"
        }));
        calls.push(Box::pin(async move {
            ended.send(()).unwrap();
            "ended first"
        }));
        timeout(BOUND, calls.during(future::pending(), freed))
            .await
            .expect("the wait ends once a call frees what it waits for")
            .unwrap();
        calls.push(Box::pin(future::ready("no wait")));

        assert_eq!(calls.next().await, Some(("ended first", true)));
        assert!(!calls.is_empty());
        assert_eq!(calls.next().await, Some(("pushed first", true)));
        assert_eq!(calls.next().await, Some(("no wait", false)));
        assert!(calls.is_empty());
    }

    #[tokio::test]
    async fn a_stop_during_a_wait_ends_the_calls_and_lets_the_work_finish() {
        let (held, freed) = oneshot::channel::<()>();
        let mut calls = Calls::new();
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
