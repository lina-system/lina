use super::{MachineId, Refusal};
pub(super) use crate::goals::sizing::capacity::Live;
use crate::goals::sizing::capacity::{Offer, Pressure};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::time::{Duration, SystemTime};
use uuid::Uuid;

const RELEASE_BACKOFF_BASE: Duration = Duration::from_secs(5);
const RELEASE_BACKOFF_MAX: Duration = Duration::from_secs(300);
const RELEASE_BACKOFF_TTL: Duration = Duration::from_secs(1800);

struct ReleaseBackoff {
    offer: String,
    count: u32,
    until: Option<SystemTime>,
    updated: SystemTime,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum CleanupPhase {
    Preparing,
    Active,
    Reclaiming,
    Reclaimed,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct CleanupReport {
    pub(super) run_id: Uuid,
    pub(super) claim_generation: i64,
    pub(super) phase: CleanupPhase,
    pub(super) remaining_ids: Vec<String>,
    pub(super) reclaimed_bytes: u64,
    pub(super) last_checked_at: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) cleanup_error: Option<String>,
}

impl CleanupReport {
    pub(super) fn outcome(&self) -> crate::goals::CleanupOutcome<'_> {
        if let Some(err) = self
            .cleanup_error
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            crate::goals::CleanupOutcome::Failed(err)
        } else if self.phase == CleanupPhase::Reclaimed && self.remaining_ids.is_empty() {
            crate::goals::CleanupOutcome::Ok
        } else {
            crate::goals::CleanupOutcome::Pending
        }
    }
}

impl Live {
    pub(super) fn validate(&self) -> Result<(), Refusal> {
        if !self.is_valid() {
            return Err(Refusal::unprocessable(
                "invalid_live",
                "Invalid available capacity.",
            ));
        }
        Ok(())
    }
}

pub(in crate::adapters::serve) struct Reports {
    recorded_since: f64,
    current: HashMap<Uuid, (SystemTime, Option<Offer>)>,
    reclaims: HashMap<(Uuid, Uuid, i64), CleanupReport>,
    limited: HashMap<Uuid, String>,
    release_backoffs: HashMap<(Uuid, Uuid), ReleaseBackoff>,
    pub(super) idle: HashMap<Uuid, super::wait::Idle>,
    /// By name, what the machines that run no node last reported.
    pub(in crate::adapters::serve) machines:
        HashMap<String, crate::adapters::serve::machines::Report>,
}

impl Reports {
    pub(super) fn offer(
        &self,
        machine: MachineId,
        at: SystemTime,
        lease: std::time::Duration,
        poll: &super::Poll,
    ) -> Option<Offer> {
        let live = poll.live.as_ref()?;
        let healthy_since = match self.current.get(&machine.0) {
            Some((last, Some(prev)))
                if live.pressure == Pressure::Ok
                    && prev.live.pressure == Pressure::Ok
                    && at.duration_since(*last).is_ok_and(|gap| gap <= lease) =>
            {
                prev.healthy_since
            }
            _ => at,
        };
        Some(Offer {
            healthy_since,
            stable: at
                .duration_since(healthy_since)
                .is_ok_and(|d| d.as_secs() >= 30),
            live: live.clone(),
            claims: poll.claims.iter().map(|c| c.claim).collect(),
            build: poll.build.clone().unwrap_or_default(),
        })
    }

    pub(in crate::adapters::serve) fn new(hold: std::time::Duration) -> Self {
        let started = SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .unwrap();
        Self {
            recorded_since: started.saturating_sub(hold).as_secs_f64(),
            current: HashMap::new(),
            reclaims: HashMap::new(),
            limited: HashMap::new(),
            release_backoffs: HashMap::new(),
            idle: HashMap::new(),
            machines: HashMap::new(),
        }
    }

    pub(super) fn record(&mut self, machine: MachineId, at: SystemTime, live: Option<Offer>) {
        self.idle.remove(&machine.0);
        self.current.insert(machine.0, (at, live));
    }

    /// Keeps why the node gets no new work, for the node list and the log, until it does.
    pub(super) fn limit(&mut self, machine: MachineId, reason: Option<&str>) {
        if !self.changes(machine, reason) {
            return;
        }
        match reason {
            Some(reason) => {
                eprintln!("lina-core: node {} gets no new work: {reason}", machine.0);
                self.limited.insert(machine.0, reason.to_owned());
            }
            None => {
                self.limited.remove(&machine.0);
            }
        }
    }

    pub(super) fn changes(&self, machine: MachineId, reason: Option<&str>) -> bool {
        self.limited.get(&machine.0).map(String::as_str) != reason
    }

    /// Whether the node gets new work by the version of its last poll. Before its first poll no version is known.
    pub(super) fn takes(&self, machine: MachineId) -> bool {
        self.has_report(machine) && !self.limited.contains_key(&machine.0)
    }

    /// Stores the latest cleanup status reported by an authenticated node without touching any run result.
    pub(super) fn record_reclaims(&mut self, machine: MachineId, reports: &[CleanupReport]) {
        for report in reports {
            let key = (machine.0, report.run_id, report.claim_generation);
            if report.phase == CleanupPhase::Reclaimed
                && report.remaining_ids.is_empty()
                && report.cleanup_error.is_none()
            {
                self.reclaims.remove(&key);
            } else {
                self.reclaims.insert(key, report.clone());
            }
        }
    }

    pub(super) fn has_report(&self, machine: MachineId) -> bool {
        self.current.contains_key(&machine.0)
    }

    pub(super) fn fresh(&self, at: SystemTime, lease: std::time::Duration) -> HashMap<Uuid, Offer> {
        self.current
            .iter()
            .filter_map(|(&id, (seen, offer))| {
                (at.duration_since(*seen).ok()? <= lease / 3)
                    .then_some((id, offer.as_ref()?.clone()))
            })
            .collect()
    }

    pub(super) fn record_release_backoff(
        &mut self,
        machine: MachineId,
        run: Uuid,
        offer: String,
        immediate: bool,
        now: SystemTime,
    ) {
        self.release_backoffs.retain(|_, entry| {
            !now.duration_since(entry.updated)
                .is_ok_and(|age| age > RELEASE_BACKOFF_TTL)
        });
        let entry = self
            .release_backoffs
            .entry((machine.0, run))
            .or_insert_with(|| ReleaseBackoff {
                offer: offer.clone(),
                count: 0,
                until: None,
                updated: now,
            });
        if entry.offer == offer {
            entry.count = entry.count.saturating_add(1);
        } else {
            entry.offer = offer;
            entry.count = 1;
        }
        entry.updated = now;
        if immediate {
            let shift = entry.count.saturating_sub(1).min(6);
            let delay = RELEASE_BACKOFF_BASE
                .saturating_mul(1u32 << shift)
                .min(RELEASE_BACKOFF_MAX);
            entry.until = Some(now + delay);
        } else if entry.count >= 2 {
            let shift = (entry.count - 2).min(6);
            let delay = RELEASE_BACKOFF_BASE
                .saturating_mul(1u32 << shift)
                .min(RELEASE_BACKOFF_MAX);
            entry.until = Some(now + delay);
        } else {
            entry.until = None;
        }
    }

    pub(super) fn backed_off(&self, now: SystemTime) -> HashSet<(Uuid, Uuid)> {
        self.release_backoffs
            .iter()
            .filter_map(|(&key, entry)| entry.until.is_some_and(|until| until > now).then_some(key))
            .collect()
    }

    pub(super) fn next_backoff(&self, machine: MachineId, now: SystemTime) -> Option<Duration> {
        self.release_backoffs
            .iter()
            .filter(|&(&(m, _), _)| m == machine.0)
            .filter_map(|(_, entry)| entry.until?.duration_since(now).ok())
            .filter(|d| !d.is_zero())
            .min()
    }

    pub(super) fn clear_release_backoff(&mut self, run: Uuid) {
        self.release_backoffs.retain(|&(_, r), _| r != run);
    }

    pub(in crate::adapters::serve) fn forget(&mut self, machine: MachineId) {
        self.idle.remove(&machine.0);
        self.current.remove(&machine.0);
        self.limited.remove(&machine.0);
        self.reclaims.retain(|&(m, _, _), _| m != machine.0);
        self.release_backoffs.retain(|&(m, _), _| m != machine.0);
    }

    pub(in crate::adapters::serve) fn timestamps(&self) -> serde_json::Value {
        let mut times: serde_json::Value = self
            .current
            .iter()
            .map(|(id, (at, _))| {
                (
                    id.to_string(),
                    serde_json::json!(at.duration_since(SystemTime::UNIX_EPOCH).unwrap().as_secs()),
                )
            })
            .collect();
        times["recorded_since"] = serde_json::json!(self.recorded_since);
        times["refused"] = serde_json::json!(self.limited);
        times["live"] = self
            .current
            .iter()
            .filter_map(|(id, (_, offer))| {
                Some((id.to_string(), serde_json::json!(offer.as_ref()?.live)))
            })
            .collect();
        times
    }

    pub(in crate::adapters::serve) fn contacts(&self) -> crate::nodes::Contacts {
        self.current
            .iter()
            .map(|(&id, (at, live))| (id, (*at, live.is_some())))
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn release_backoff_handles_immediate_repeated_reset_and_cleanup() {
        let mut reports = Reports::new(Duration::from_secs(60));
        let now = SystemTime::UNIX_EPOCH + Duration::from_secs(1_000);
        let m1 = MachineId(Uuid::new_v4());
        let m2 = MachineId(Uuid::new_v4());
        let run = Uuid::new_v4();

        // Immediate (missing_commit): 5s, 10s, ..., capped at 300s.
        reports.record_release_backoff(m1, run, "o1".into(), true, now);
        assert!(reports.backed_off(now).contains(&(m1.0, run)));
        assert_eq!(reports.next_backoff(m1, now), Some(Duration::from_secs(5)));
        reports.record_release_backoff(m1, run, "o1".into(), true, now);
        assert_eq!(reports.next_backoff(m1, now), Some(Duration::from_secs(10)));
        for _ in 0..8 {
            reports.record_release_backoff(m1, run, "o1".into(), true, now);
        }
        assert_eq!(
            reports.next_backoff(m1, now),
            Some(Duration::from_secs(300))
        );
        // Changed offer resets to 5s.
        reports.record_release_backoff(m1, run, "o2".into(), true, now);
        assert_eq!(reports.next_backoff(m1, now), Some(Duration::from_secs(5)));

        // Plain release (no missing_commit): first release has no delay; second identical backs off 5s.
        reports.record_release_backoff(m2, run, "o1".into(), false, now);
        assert!(!reports.backed_off(now).contains(&(m2.0, run)));
        assert_eq!(reports.next_backoff(m2, now), None);
        reports.record_release_backoff(m2, run, "o1".into(), false, now);
        assert!(reports.backed_off(now).contains(&(m2.0, run)));
        assert_eq!(reports.next_backoff(m2, now), Some(Duration::from_secs(5)));
        reports.record_release_backoff(m2, run, "o1".into(), false, now);
        assert_eq!(reports.next_backoff(m2, now), Some(Duration::from_secs(10)));
        // Changed offer resets plain release to count 1 (no delay).
        reports.record_release_backoff(m2, run, "o2".into(), false, now);
        assert!(!reports.backed_off(now).contains(&(m2.0, run)));
        assert_eq!(reports.next_backoff(m2, now), None);

        // Clear and forget.
        reports.record_release_backoff(m2, run, "o2".into(), false, now);
        assert!(reports.backed_off(now).contains(&(m2.0, run)));
        reports.clear_release_backoff(run);
        assert!(reports.backed_off(now).is_empty());

        reports.record_release_backoff(m1, run, "o1".into(), true, now);
        reports.forget(m1);
        assert_eq!(reports.next_backoff(m1, now), None);
    }
}
