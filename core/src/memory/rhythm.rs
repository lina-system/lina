//! `lina-core messages rhythm`: a room's weekly message counts against its usual rhythm, and who opens the
//! conversations (lina#62).

use std::sync::LazyLock;

use chrono::{DateTime, SecondsFormat, TimeDelta, Utc};
use serde_json::{Value, json};
use tokio_postgres::Client;

use crate::channels::records;

const DAY: i64 = 24 * 60 * 60 * 1_000_000;
const WEEK: i64 = 7 * DAY;
/// Fewer weeks than this say too little about what is usual.
const MIN_WEEKS: usize = 8;
/// How far above the third quartile the latest week must be before it is high.
const HIGH_MARGIN: f64 = 5.0;

#[derive(Debug, thiserror::Error)]
pub enum RhythmError {
    #[error("no room that is read is named {0}")]
    NoRoom(String),
    #[error("{0} names several rooms; ask for one of {1}")]
    Ambiguous(String, String),
    #[error(transparent)]
    Postgres(#[from] tokio_postgres::Error),
}

pub struct Ask<'a> {
    /// `room:<id>`, a room's key, `<channel>:<key>` or its name.
    pub room: &'a str,
    pub weeks: u16,
    pub session_gap_hours: u16,
    pub now: DateTime<Utc>,
}

static ROOM: LazyLock<String> = LazyLock::new(|| {
    format!(
        "SELECT r.room_id FROM ({rooms}) AS r JOIN ({accounts}) AS a USING (account_id)
     WHERE NOT r.left_out AND $1 IN ('room:' || r.room_id, r.key, a.channel || ':' || r.key, r.name)
     ORDER BY r.room_id",
        accounts = records::ACCOUNTS,
        rooms = records::ROOMS
    )
});

/// The room, and every other room held with the same person alone. Only a link the owner confirmed makes two accounts
/// one person.
static ROOMS: LazyLock<String> = LazyLock::new(|| {
    format!(
        "WITH person AS (
         SELECT min(l.person_id) AS id
         FROM (SELECT DISTINCT m.sender FROM ({messages}) AS m
               JOIN ({accounts}) AS a ON a.account_id = m.sender
               WHERE m.room_id = $1 AND a.read_since IS NULL) AS other
         LEFT JOIN memory.person_links AS l ON l.account_id = other.sender
         HAVING count(*) = count(l.person_id) AND count(DISTINCT l.person_id) = 1
     )
     SELECT $1::bigint
     UNION
     SELECT r.room_id FROM person
     JOIN memory.person_links AS l ON l.person_id = person.id
     JOIN ({messages}) AS m ON m.sender = l.account_id
     JOIN ({rooms}) AS r ON r.room_id = m.room_id
     WHERE NOT r.left_out AND NOT EXISTS (
         SELECT FROM ({messages}) AS o JOIN ({accounts}) AS a ON a.account_id = o.sender
         WHERE o.room_id = r.room_id AND a.read_since IS NULL
             AND NOT EXISTS (SELECT FROM memory.person_links AS same
                             WHERE same.account_id = o.sender AND same.person_id = person.id))",
        accounts = records::ACCOUNTS,
        messages = records::MESSAGES,
        rooms = records::ROOMS
    )
});

static FIRST: LazyLock<String> = LazyLock::new(|| {
    format!(
        "SELECT (extract(epoch FROM min(ts)) * 1000000)::bigint FROM ({messages}) AS m
     WHERE room_id = ANY($1)",
        messages = records::MESSAGES
    )
});

/// The messages of the window, and the last one before it, which says whether the window opens inside a conversation.
static MESSAGES: LazyLock<String> = LazyLock::new(|| {
    format!(
        "SELECT (extract(epoch FROM m.ts) * 1000000)::bigint, a.read_since IS NOT NULL
     FROM ({messages}) AS m JOIN ({accounts}) AS a ON a.account_id = m.sender
     WHERE m.room_id = ANY($1) AND m.ts < $3::text::timestamptz
         AND m.ts >= coalesce((SELECT max(b.ts) FROM ({messages}) AS b
                               WHERE b.room_id = ANY($1) AND b.ts < $2::text::timestamptz), $2::text::timestamptz)
     ORDER BY m.ts, m.message_id",
        accounts = records::ACCOUNTS, messages = records::MESSAGES
    )
});

/// The recorded times without a good pass of at least a day, the span after which an outside channel counts as silent. An
/// outside channel is stopped only when none of its machines has a good pass since. The store keeps each machine's last
/// good and latest failed pass and the last told silence, and none is told while a machine is held. So an older stop that
/// ended is not here, nor is one that ended without a told silence; append-only coverage (lina#1966) can replace this
/// query. A silence that ended says only that its first day had no good pass.
static GAPS: LazyLock<String> = LazyLock::new(|| {
    format!(
        "WITH channels AS (
         SELECT DISTINCT a.channel FROM ({rooms}) AS r JOIN ({accounts}) AS a USING (account_id)
         WHERE r.room_id = ANY($1)
     ),
     passes AS (SELECT p.* FROM ({passes}) AS p JOIN channels USING (channel)),
     stops AS (
         SELECT coalesce(max(good_at), min(failed_at)) AS since, NULL::timestamptz AS until
         FROM passes GROUP BY channel
         UNION ALL
         SELECT s.since, CASE WHEN EXISTS (SELECT FROM passes AS p WHERE p.channel = s.channel AND p.good_at > s.since)
             THEN s.since + interval '1 day' END
         FROM ({silences}) AS s JOIN channels USING (channel)
     ),
     spans AS (SELECT since, coalesce(until, $2::text::timestamptz) AS until FROM stops)
     SELECT (extract(epoch FROM since) * 1000000)::bigint, (extract(epoch FROM until) * 1000000)::bigint
     FROM spans WHERE until - since >= interval '1 day'",
        accounts = records::ACCOUNTS, passes = records::PASSES, rooms = records::ROOMS, silences = records::SILENCES
    )
});

/// Seven days from `from`.
struct Week {
    from: i64,
    messages: i64,
    owner_opened: i64,
    other_opened: i64,
    gap: bool,
}

impl Week {
    fn show(&self) -> Value {
        json!({
            "from": time(self.from), "messages": self.messages,
            "coverage": if self.gap { "gap" } else { "not_known" },
        })
    }
}

fn time(micros: i64) -> String {
    DateTime::from_timestamp_micros(micros)
        .expect("a time within the store's range")
        .to_rfc3339_opts(SecondsFormat::Secs, true)
}

/// The quantile `q` of `sorted`, linearly interpolated between its two nearest values.
fn quantile(sorted: &[i64], q: f64) -> Option<f64> {
    let at = q * sorted.len().checked_sub(1)? as f64;
    let (low, high) = (sorted[at.floor() as usize], sorted[at.ceil() as usize]);
    Some(low as f64 + (high - low) as f64 * at.fract())
}

fn openers<'a>(weeks: impl Iterator<Item = &'a Week>) -> Value {
    let (owner, other) = weeks.fold((0, 0), |(owner, other), w| {
        (owner + w.owner_opened, other + w.other_opened)
    });
    let share = |n: i64| (owner + other > 0).then(|| n as f64 / (owner + other) as f64);
    json!({
        "owner": owner, "other": other,
        "owner_share": share(owner), "other_share": share(other),
    })
}

/// The usual rhythm over `baseline`, and where `latest` stands against it; no `latest` when it cannot be judged.
fn compare(baseline: &[&Week], latest: Option<&Week>) -> Value {
    let mut counts: Vec<i64> = baseline.iter().map(|w| w.messages).collect();
    counts.sort_unstable();
    let [p25, median, p75] = [0.25, 0.5, 0.75].map(|q| quantile(&counts, q));
    let flag = match (p25, p75, latest) {
        (Some(p25), Some(p75), Some(latest)) if counts.len() >= MIN_WEEKS && p75 > 0.0 => {
            let n = latest.messages as f64;
            if n < p25 {
                "low"
            } else if n > p75 + HIGH_MARGIN {
                "high"
            } else {
                "usual"
            }
        }
        _ => "not_judged",
    };
    json!({
        "weeks": counts.len(), "p25": p25, "median": median, "p75": p75,
        "openers": openers(baseline.iter().copied()), "latest_flag": flag,
    })
}

pub async fn rhythm(client: &Client, ask: &Ask<'_>) -> Result<Value, RhythmError> {
    let found: Vec<i64> = client
        .query(&**ROOM, &[&ask.room])
        .await?
        .iter()
        .map(|r| r.get(0))
        .collect();
    let room = match found[..] {
        [room] => room,
        [] => return Err(RhythmError::NoRoom(ask.room.to_owned())),
        _ => {
            let ids: Vec<String> = found.iter().map(|id| format!("room:{id}")).collect();
            return Err(RhythmError::Ambiguous(ask.room.to_owned(), ids.join(", ")));
        }
    };
    let rooms: Vec<i64> = client
        .query(&**ROOMS, &[&room])
        .await?
        .iter()
        .map(|r| r.get(0))
        .collect();
    let now = ask.now.timestamp_micros();
    // The store keeps microseconds, so the queries must end where the weeks do.
    let until = DateTime::from_timestamp_micros(now)
        .expect("a time within the store's range")
        .to_rfc3339();
    let latest_from = now - WEEK;
    let first: Option<i64> = client.query_one(&**FIRST, &[&rooms]).await?.get(0);
    let elapsed = first.map_or(0, |first| (latest_from - first).max(0) / WEEK);
    let count = elapsed.min(ask.weeks.into());
    let start = latest_from - count * WEEK;
    let gaps: Vec<(i64, i64)> = client
        .query(&**GAPS, &[&rooms, &until])
        .await?
        .iter()
        .map(|r| (r.get(0), r.get(1)))
        .collect();
    let mut weeks: Vec<Week> = (0..=count)
        .map(|n| start + n * WEEK)
        .map(|from| Week {
            from,
            messages: 0,
            owner_opened: 0,
            other_opened: 0,
            gap: gaps
                .iter()
                .any(|&(since, until)| since < from + WEEK && until > from),
        })
        .collect();
    let session_gap = TimeDelta::hours(ask.session_gap_hours.into())
        .num_microseconds()
        .expect("hours in 16 bits fit");
    let mut previous = None;
    for row in client
        .query(&**MESSAGES, &[&rooms, &time(start), &until])
        .await?
    {
        let (at, owner): (i64, bool) = (row.get(0), row.get(1));
        let opens = previous.is_none_or(|before| at - before > session_gap);
        previous = Some(at);
        if at < start {
            continue;
        }
        let week = &mut weeks[usize::try_from((at - start) / WEEK).expect("at or after start")];
        week.messages += 1;
        match (opens, owner) {
            (true, true) => week.owner_opened += 1,
            (true, false) => week.other_opened += 1,
            (false, _) => {}
        }
    }
    let (latest, baseline) = weeks.split_last().expect("the latest week is always there");
    let counted: Vec<&Week> = baseline.iter().collect();
    let without_gaps: Vec<&Week> = baseline.iter().filter(|w| !w.gap).collect();
    let mut shown = latest.show();
    shown["openers"] = openers(std::iter::once(latest));
    Ok(json!({
        "rooms": rooms.len(),
        "session_gap_hours": ask.session_gap_hours,
        "weeks": baseline.iter().map(Week::show).collect::<Vec<_>>(),
        "latest": shown,
        "gaps_left_out": compare(&without_gaps, (!latest.gap).then_some(latest)),
        "gaps_counted": compare(&counted, Some(latest)),
    }))
}
