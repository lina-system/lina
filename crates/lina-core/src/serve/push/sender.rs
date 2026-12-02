//! The sender: one task that keeps each subscribed device in step with the open to-dos on the person. Each sweep sends
//! the difference between the record and what each device was last shown, so a restart neither repeats nor misses a
//! message.

use std::sync::Arc;
use std::time::Duration;

use reqwest::{Client, StatusCode};
use tokio::time::{self, Instant};
use url::Url;

use super::{Vapid, message};
use crate::serve::App;
use crate::store::StoreError;
use crate::turn;
use crate::work;

/// Other processes write the record too and do not wake this one, so the sender also reads the events this often.
const IDLE: Duration = Duration::from_secs(3);
/// After a sweep that left something owed, the next one comes at the latest this long after it.
const RETRY: Duration = Duration::from_secs(60);
const SEND_TIMEOUT: Duration = Duration::from_secs(15);

/// Sweeps once at start, then whenever the record gained a `work` event, and again [`RETRY`] after a sweep that left
/// something owed. Only an event starts a sweep, never a wake alone: a sweep's own commits wake the store's watch.
pub(in crate::serve) async fn sender(app: Arc<App>, vapid: Vapid) {
    let client = Client::builder()
        .timeout(SEND_TIMEOUT)
        .build()
        .expect("the push client builds");
    // Before the first read, so a change appended between that read and the wait still wakes the sender.
    let mut wake = app.services.store.subscribe();
    let mut cursor = None;
    let mut retry_at = None;
    loop {
        let due = match cursor {
            // At start, and after a failed first read: everything up to the cursor is swept.
            None => {
                cursor = read(app.services.store.last_event().await);
                cursor.is_some()
            }
            Some(after) => match read(app.services.store.events_after(after).await) {
                Some(events) => {
                    if let Some(last) = events.last() {
                        cursor = Some(last.seq);
                    }
                    events.iter().any(|event| event.source == "work")
                        || retry_at.is_some_and(|at| Instant::now() >= at)
                }
                None => false,
            },
        };
        if due {
            retry_at = sweep(&app, &vapid, &client)
                .await
                .then(|| Instant::now() + RETRY);
        }
        tokio::select! {
            _ = wake.changed() => {}
            () = time::sleep(IDLE) => {}
        }
    }
}

/// A store error goes to stderr.
fn read<T>(result: Result<T, StoreError>) -> Option<T> {
    result.map_err(|error| turn::report(&error)).ok()
}

/// What a log line names of an endpoint: its host only, since the path is the device's capability.
fn host(endpoint: &str) -> String {
    Url::parse(endpoint)
        .ok()
        .and_then(|url| url.host_str().map(str::to_owned))
        .unwrap_or_else(|| "?".to_owned())
}

/// Sends each device what it is owed, in tag order, and records what its push service accepted. A device that failed
/// gets nothing more until the next sweep. True when something is still owed.
async fn sweep(app: &App, vapid: &Vapid, client: &Client) -> bool {
    let Some(owed) = read(
        app.services
            .store
            .shared(async |transaction| work::push_owed(transaction).await)
            .await,
    ) else {
        return true;
    };
    let mut left = false;
    let mut stopped = None;
    for owed in &owed {
        let device = owed.subscription.id.as_str();
        if stopped == Some(device) {
            continue;
        }
        let recorded = match message::post(client, vapid, owed).await {
            Ok(status) if status.is_success() => {
                let shown = (!owed.close).then_some(owed.message.as_str());
                app.services
                    .store
                    .shared(async |transaction| {
                        work::push_shown(transaction, device, &owed.tag, shown).await
                    })
                    .await
            }
            Ok(StatusCode::NOT_FOUND | StatusCode::GONE) => {
                stopped = Some(device);
                app.services
                    .store
                    .shared(async |transaction| work::push_gone(transaction, device).await)
                    .await
            }
            failed => {
                let host = host(&owed.subscription.endpoint);
                match failed {
                    Ok(status) => eprintln!("lina-core: push to {host} answered {status}"),
                    Err(why) => eprintln!("lina-core: push to {host} failed: {why}"),
                }
                stopped = Some(device);
                left = true;
                Ok(())
            }
        };
        left |= read(recorded).is_none();
    }
    left
}
