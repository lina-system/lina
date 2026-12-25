//! A queue epoch belongs to one empty poll. It carries no claim authority.
use super::{
    AppState, HeaderMap, Json, JsonRes, Machine, MachineId, Poll, State, SystemTime, Uuid, bearer,
    goals::{
        Availability,
        wake::{Check, Offer},
    },
    live::Reports,
    nodes, unauthorized,
};
use std::sync::Arc;
use tokio::time::{Instant, timeout, timeout_at};

pub(super) struct Idle {
    epoch: Uuid,
    offer: Arc<Offer>,
    build: String,
    skills: bool,
    live: bool,
}

impl Idle {
    pub(super) fn new(machine: MachineId, poll: &Poll, skills: bool) -> Option<Self> {
        if !poll.accepts_wait
            || poll.live.as_ref().is_some_and(|live| {
                live.cap
                    .is_some_and(|cap| poll.claims.len() >= cap as usize)
            })
        {
            return None;
        }
        Some(Self {
            epoch: Uuid::new_v4(),
            offer: Arc::new(Offer {
                machine,
                tools: poll.tools.clone(),
                free_gpus: poll.free_gpus.clone(),
            }),
            build: poll.build.clone()?,
            skills,
            live: poll.live.is_some(),
        })
    }

    pub(super) fn register(self, reports: &mut Reports) -> Uuid {
        let epoch = self.epoch;
        reports.idle.insert(self.offer.machine.0, self);
        epoch
    }
}

pub(super) async fn wait(
    State(app): AppState,
    Machine(machine): Machine,
    headers: HeaderMap,
    Json(epoch): Json<Uuid>,
) -> JsonRes<Option<Uuid>> {
    let token = bearer(&headers)?;
    let Some(mut changes) = app.services.store.queue.clone() else {
        return Ok(Json(None));
    };
    let check = async {
        loop {
            // Arm before reading. The first read reconciles commits between
            // /poll and /wait, including a reconnect with the same epoch.
            changes.mark_unchanged();
            let (offer, build, skills, fleet, backed_off, next_backoff) = {
                let reports = app.reports.lock().await;
                let Some(idle) = reports.idle.get(&machine.0).filter(|i| i.epoch == epoch) else {
                    return Ok(Json(None));
                };
                let now = SystemTime::now();
                let fleet = idle.live.then(|| reports.fresh(now, app.lease));
                if fleet.as_ref().is_some_and(|f| !f.contains_key(&machine.0)) {
                    return Ok(Json(None));
                }
                (
                    Arc::clone(&idle.offer),
                    idle.build.clone(),
                    idle.skills,
                    fleet,
                    reports.backed_off(now),
                    reports.next_backoff(machine, now),
                )
            };
            let start = Instant::now();
            let result = app
                .shared(async |tx| {
                    if !nodes::poll_authorized(tx, machine, token).await? {
                        return Ok(None);
                    }
                    offer
                        .check(
                            tx,
                            Availability {
                                fleet: fleet.as_ref(),
                                skills,
                                build: &build,
                                backed_off: (!backed_off.is_empty()).then_some(&backed_off),
                            },
                        )
                        .await
                        .map(Some)
                })
                .await?
                .ok_or_else(unauthorized)?;
            match result {
                Check::Ready => {
                    let reports = app.reports.lock().await;
                    return Ok(Json(
                        reports
                            .idle
                            .get(&machine.0)
                            .filter(|i| i.epoch == epoch)
                            .map(|i| i.epoch),
                    ));
                }
                Check::Wait(sql_delay) => {
                    let delay = match (sql_delay, next_backoff) {
                        (Some(a), Some(b)) => Some(a.min(b)),
                        (a, b) => a.or(b),
                    };
                    if let Some(delay) = delay
                        && let Some(at) = start.checked_add(delay)
                    {
                        match timeout_at(at, changes.changed()).await {
                            Ok(Err(_)) => return Ok(Json(None)),
                            Ok(Ok(())) | Err(_) => continue,
                        }
                    }
                }
            }
            if changes.changed().await.is_err() {
                return Ok(Json(None));
            }
        }
    };
    timeout(app.lease / 3, check)
        .await
        .unwrap_or(Ok(Json(None)))
}
