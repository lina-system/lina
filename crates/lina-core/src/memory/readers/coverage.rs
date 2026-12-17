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
    pub(super) async fn begin(
        owner: &Client,
        channel: &str,
        revision: i32,
        now: DateTime<Utc>,
    ) -> Option<Self> {
        let at = now.to_rfc3339();
        // Pass records only advance. A repeated timestamp cannot identify a new read.
        let previous = owner
            .query_opt(
                "SELECT FROM memory.channel_passes WHERE channel=$2 AND node='core'
                 AND greatest(good_at, failed_at) >= $1::text::timestamptz",
                &[&at, &channel],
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
    ), checks(channel, stamp, revision) AS (
        VALUES ('mail', $1::text, $2::int), ('calendar', $3::text, $4::int)
    ), active AS (
        SELECT rev, checks.*, settings->'channel_readers'->channel AS config
        FROM current CROSS JOIN checks
        WHERE settings->'channels'->channel = 'true'::jsonb
          AND jsonb_typeof(settings->'channel_readers'->channel) = 'object'
    ), connection AS (
        SELECT a.*, coalesce((SELECT max(s.rev) FROM public.settings s
            WHERE s.settings->'channels'->a.channel IS DISTINCT FROM 'true'::jsonb
               OR s.settings->'channel_readers'->a.channel IS DISTINCT FROM a.config), 0) AS prior
        FROM active a
    )
    SELECT c.channel, c.stamp, c.config->>'account' AS account, p.good_messages,
        p.good_at = c.stamp::timestamptz AND c.revision > c.prior AND c.revision <= c.rev AS verified,
        p.held_at IS NOT NULL AS held,
        (p.held_at IS NOT NULL OR p.failed_at >= coalesce(p.good_at, '-infinity'))
            AND EXISTS (SELECT FROM public.settings s WHERE s.rev > c.prior AND s.at <= p.failed_at) AS failed
    FROM connection c LEFT JOIN memory.channel_passes p ON p.channel = c.channel AND p.node = 'core'
    WHERE c.channel <> 'calendar' OR NOT EXISTS (
        SELECT FROM memory.channel_rooms r JOIN memory.channel_accounts a USING (account_id)
        WHERE a.channel = 'calendar' AND a.key = c.config->>'account' AND r.key = a.key AND r.left_out)";

impl ReaderState {
    pub(crate) async fn coverage(
        &self,
        owner: &Client,
        started: Instant,
    ) -> Result<Value, tokio_postgres::Error> {
        let mail = self.mail_check.as_ref().filter(|p| p.current(started));
        let calendar = self.calendar_check.as_ref().filter(|p| p.current(started));
        let rows = owner
            .query(
                STATUS,
                &[
                    &mail.map(|p| p.at.as_str()),
                    &mail.map(|p| p.revision),
                    &calendar.map(|p| p.at.as_str()),
                    &calendar.map(|p| p.revision),
                ],
            )
            .await?;
        let mut channels = json!({});
        for row in rows {
            let channel: &str = row.get("channel");
            let failed: bool = row.get("failed");
            let count: Option<i32> = row.get("good_messages");
            let status = if failed {
                "failed"
            } else if count.is_none() {
                "uncollected"
            } else {
                "unknown"
            };
            channels[channel] = json!({"status":status});
            if row.get::<_, bool>("held") || row.get::<_, Option<bool>>("verified") != Some(true) {
                continue;
            }
            let (through, progress, gap) = match channel {
                "mail" if !failed => {
                    let gap = self.mail.last_gap.as_ref().map(|g| {
                        json!({"kind":"unavailable", "after":g.after, "before":g.before, "count":g.unavailable})
                    });
                    (self.mail.watermark, self.mail.drain.is_some(), gap)
                }
                "calendar" => {
                    let Some(bounds) = row
                        .get::<_, Option<&str>>("account")
                        .and_then(|id| self.calendar.coverage(id))
                    else {
                        continue;
                    };
                    let gap = bounds.last_gap.map(
                        |g| json!({"kind":"unknown_history","after":g.after,"before":g.before}),
                    );
                    (bounds.through, bounds.in_progress_since.is_some(), gap)
                }
                _ => continue,
            };
            channels[channel] = json!({
                "status": if failed {"failed"} else {"read"},
                "last_success":row.get::<_, &str>("stamp"),
                "last_pass_items":count,
                "completed_through":through,
                "in_progress":progress,
                "last_gap":gap,
            });
        }
        Ok(channels)
    }
}
