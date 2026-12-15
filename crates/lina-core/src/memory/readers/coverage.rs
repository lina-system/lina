use std::sync::LazyLock;
use std::time::{Duration, SystemTime};

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::time::Instant;
use tokio_postgres::Client;
use uuid::Uuid;

use super::ReaderState;

// A restart can change the vault behind an unchanged reader configuration.
static CLOCK: LazyLock<(Uuid, Instant)> = LazyLock::new(|| (Uuid::new_v4(), Instant::now()));

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct ReadProof {
    process: Uuid,
    elapsed: Duration,
    revision: i32,
    at: String,
}

impl ReadProof {
    pub(super) async fn begin(owner: &Client, revision: i32, now: DateTime<Utc>) -> Option<Self> {
        let at = now.to_rfc3339();
        // Pass records only advance. A repeated timestamp cannot identify a new read.
        let previous = owner
            .query_opt(
                "SELECT FROM memory.channel_passes WHERE channel='mail' AND node='core'
                 AND greatest(good_at, failed_at) >= $1::text::timestamptz",
                &[&at],
            )
            .await;
        match previous {
            Ok(None) => Some(Self {
                process: CLOCK.0,
                elapsed: CLOCK.1.elapsed(),
                revision,
                at,
            }),
            Ok(Some(_)) => None,
            Err(error) => {
                crate::store::report(&error.into());
                None
            }
        }
    }

    fn current(&self, started: Instant) -> bool {
        self.process == CLOCK.0
            && self
                .at
                .parse::<DateTime<Utc>>()
                .is_ok_and(|at| at <= DateTime::<Utc>::from(SystemTime::now()))
            && CLOCK
                .1
                .checked_add(self.elapsed)
                .is_some_and(|read| read > started && read <= Instant::now())
    }
}

// Returning to a previous configuration still breaks continuity with the earlier pass.
const STATUS: &str = "WITH current AS (
        SELECT rev, settings FROM public.settings ORDER BY rev DESC LIMIT 1
    ), active AS (
        SELECT rev, settings #> '{channel_readers,mail}' AS config FROM current
        WHERE settings #> '{channels,mail}' = 'true'::jsonb
          AND jsonb_typeof(settings #> '{channel_readers,mail}') = 'object'
    ), connection AS (
        SELECT a.rev, coalesce((SELECT max(s.rev) FROM public.settings s
            WHERE s.settings #> '{channels,mail}' IS DISTINCT FROM 'true'::jsonb
               OR s.settings #> '{channel_readers,mail}' IS DISTINCT FROM a.config), 0) AS prior
        FROM active a
    )
    SELECT p.good_messages,
        p.good_at = $1::text::timestamptz AND $2 > c.prior AND $2 <= c.rev AS verified,
        p.held_at IS NOT NULL AS held,
        (p.held_at IS NOT NULL OR p.failed_at >= coalesce(p.good_at, '-infinity'))
            AND EXISTS (SELECT FROM public.settings s WHERE s.rev > c.prior AND s.at <= p.failed_at) AS failed
    FROM connection c LEFT JOIN memory.channel_passes p ON p.channel = 'mail' AND p.node = 'core'";

impl ReaderState {
    pub(crate) async fn coverage(
        &self,
        owner: &Client,
        started: Instant,
    ) -> Result<Value, tokio_postgres::Error> {
        let proof = self.mail_check.as_ref().filter(|p| p.current(started));
        let at = proof.map(|p| p.at.as_str());
        let revision = proof.map(|p| p.revision);
        let Some(row) = owner.query_opt(STATUS, &[&at, &revision]).await? else {
            return Ok(json!({}));
        };
        if row.get::<_, bool>("failed") {
            return Ok(json!({"mail":{"status":"failed"}}));
        }
        let Some(items) = row.get::<_, Option<i32>>("good_messages") else {
            return Ok(json!({"mail":{"status":"uncollected"}}));
        };
        if row.get::<_, bool>("held") || row.get::<_, Option<bool>>("verified") != Some(true) {
            return Ok(json!({"mail":{"status":"unknown"}}));
        }
        let gap = self.mail.last_gap.as_ref().map(|g| {
            json!({"kind":"unavailable", "after":g.after, "before":g.before, "count":g.unavailable})
        });
        Ok(json!({"mail": {
            "status":"read",
            "last_success":at,
            "last_pass_items":items,
            "completed_through":self.mail.watermark,
            "in_progress":self.mail.drain.is_some(),
            "last_gap":gap,
        }}))
    }
}
