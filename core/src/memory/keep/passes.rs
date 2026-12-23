//! `lina-core keep channels pass|failed|held|lift` (lina#1876).

use std::time::SystemTime;

use chrono::{DateTime, Utc};
use tokio_postgres::Client;

use super::KeepError;

const REFUSED: &[&str] = &[
    "sign_in_refused",
    "grant_refused",
    "challenge",
    "signed_out",
    "rate_limited",
];

const GOOD: &str = "INSERT INTO memory.channel_passes (channel, node, good_at, good_messages)
     VALUES ($1, $2, $3::text::timestamptz, $4)
     ON CONFLICT (channel, node) DO UPDATE SET good_at = EXCLUDED.good_at,
         good_messages = EXCLUDED.good_messages,
         told = CASE WHEN EXCLUDED.good_at > coalesce(channel_passes.failed_at, '-infinity') THEN false ELSE channel_passes.told END,
         lifted = CASE WHEN EXCLUDED.good_at > coalesce(channel_passes.failed_at, '-infinity'::timestamptz) THEN false ELSE channel_passes.lifted END
     WHERE channel_passes.held_at IS NULL AND EXCLUDED.good_at > coalesce(channel_passes.good_at, '-infinity')";

const FAILED: &str = "INSERT INTO memory.channel_passes (channel, node, failed_at, failed_code, held_at)
     VALUES ($1, $2, $3::text::timestamptz, $4, CASE WHEN $5::boolean THEN $3::text::timestamptz END)
     ON CONFLICT (channel, node) DO UPDATE SET failed_at = EXCLUDED.failed_at,
         failed_code = EXCLUDED.failed_code,
         told = CASE WHEN channel_passes.lifted OR ($5::boolean AND EXCLUDED.failed_at > coalesce(channel_passes.good_at, '-infinity'))
             THEN false ELSE channel_passes.told END,
         lifted = false,
         held_at = coalesce(channel_passes.held_at, CASE WHEN $5::boolean
             AND EXCLUDED.failed_at > coalesce(channel_passes.good_at, '-infinity') THEN EXCLUDED.failed_at END)
     WHERE channel_passes.held_at IS NULL AND EXCLUDED.failed_at > coalesce(channel_passes.failed_at, '-infinity')";

/// Lifting keeps failed_at/told so an older replay neither re-holds nor re-notifies; `lifted` arms the next failure.
const LIFT: &str = "UPDATE memory.channel_passes SET held_at = NULL, told = true, lifted = true
     WHERE channel = $1 AND node = $2 AND held_at IS NOT NULL";

const HELD: &str =
    "SELECT held_at IS NOT NULL FROM memory.channel_passes WHERE channel = $1 AND node = $2";

const READERS: &str = "WITH switches AS (
        SELECT w.key AS channel, w.value = 'true'::jsonb AS enabled
        FROM (SELECT settings FROM public.settings ORDER BY rev DESC LIMIT 1) AS s, jsonb_each(s.settings->'channels') AS w
    )
    SELECT coalesce(p.channel, w.channel), p.node, w.enabled, p.good_at, p.failed_at, p.failed_code,
        p.held_at IS NOT NULL
    FROM memory.channel_passes AS p FULL JOIN switches AS w ON w.channel = p.channel
    WHERE p.channel IS NOT NULL OR w.enabled ORDER BY 1, 2";

/// A messenger reader's own state, for the list of sources.
pub struct Reader {
    pub channel: String,
    /// `None` before the first pass.
    pub node: Option<String>,
    /// `None` when the settings say nothing about this messenger.
    pub enabled: Option<bool>,
    pub good_at: Option<DateTime<Utc>>,
    pub failed_at: Option<DateTime<Utc>>,
    pub failed_code: Option<String>,
    pub held: bool,
}

pub async fn readers(client: &Client) -> Result<Vec<Reader>, tokio_postgres::Error> {
    let rows = client.query(READERS, &[]).await?;
    Ok(rows
        .iter()
        .map(|r| Reader {
            channel: r.get(0),
            node: r.get(1),
            enabled: r.get(2),
            good_at: r.get::<_, Option<SystemTime>>(3).map(Into::into),
            failed_at: r.get::<_, Option<SystemTime>>(4).map(Into::into),
            failed_code: r.get(5),
            held: r.get(6),
        })
        .collect())
}

pub async fn is_held(client: &Client, channel: &str, machine: &str) -> Result<bool, KeepError> {
    Ok(client
        .query_opt(HELD, &[&channel, &machine])
        .await?
        .is_some_and(|r| r.get(0)))
}

fn named<'a>(value: &'a str, what: &'static str) -> Result<&'a str, KeepError> {
    if value.is_empty() {
        return Err(KeepError::Pass(format!("{what} must not be empty")));
    }
    Ok(value)
}

fn validate_base<'a>(
    channel: &'a str,
    machine: &'a str,
    at: &str,
) -> Result<(&'a str, &'a str, String), KeepError> {
    let (channel, machine) = (named(channel, "<channel>")?, named(machine, "<machine>")?);
    let at = DateTime::parse_from_rfc3339(at)
        .map(|dt| dt.to_rfc3339())
        .map_err(|_| {
            KeepError::Pass("<at> must be an RFC 3339 time with a time zone".to_owned())
        })?;
    Ok((channel, machine, at))
}

async fn ensure_open(client: &Client, channel: &str, machine: &str) -> Result<(), KeepError> {
    if is_held(client, channel, machine).await? {
        return Err(KeepError::Pass(format!(
            "{channel} on {machine} is on hold until the person lifts it"
        )));
    }
    Ok(())
}

pub async fn record_good(
    client: &Client,
    channel: &str,
    machine: &str,
    at: &str,
    count: i32,
) -> Result<(), KeepError> {
    let (channel, machine, at) = validate_base(channel, machine, at)?;
    if count < 0 {
        return Err(KeepError::Pass(
            "<messages> must be a whole number, 0 or more".to_owned(),
        ));
    }
    ensure_open(client, channel, machine).await?;
    client
        .execute(GOOD, &[&channel, &machine, &at, &count])
        .await?;
    Ok(())
}

pub async fn good(
    client: &Client,
    channel: &str,
    machine: &str,
    at: &str,
    messages: &str,
) -> Result<(), KeepError> {
    let count = Some(messages)
        .filter(|t| !t.is_empty() && t.bytes().all(|b| b.is_ascii_digit()))
        .and_then(|t| t.parse::<i32>().ok())
        .ok_or_else(|| {
            KeepError::Pass("<messages> must be a whole number, 0 or more".to_owned())
        })?;
    record_good(client, channel, machine, at, count).await?;
    println!("lina-core: kept a pass of {channel} on {machine}");
    Ok(())
}

pub async fn record_failed(
    client: &Client,
    channel: &str,
    machine: &str,
    at: &str,
    code: &str,
) -> Result<(), KeepError> {
    let (channel, machine, at) = validate_base(channel, machine, at)?;
    let valid = !code.is_empty()
        && code.len() <= 40
        && code.bytes().next().is_some_and(|b| b.is_ascii_lowercase())
        && code
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_');
    if !valid {
        return Err(KeepError::Pass(
            "<code> must be lower-case letters, digits and underscores, starting with a letter, at most 40".to_owned(),
        ));
    }
    ensure_open(client, channel, machine).await?;
    let refused = REFUSED.contains(&code);
    client
        .execute(FAILED, &[&channel, &machine, &at, &code, &refused])
        .await?;
    Ok(())
}

pub async fn failed(
    client: &Client,
    channel: &str,
    machine: &str,
    at: &str,
    code: &str,
) -> Result<(), KeepError> {
    record_failed(client, channel, machine, at, code).await?;
    println!("lina-core: kept a failed pass of {channel} on {machine}");
    Ok(())
}

pub async fn held(client: &Client, channel: &str, machine: &str) -> Result<(), KeepError> {
    let (channel, machine) = (named(channel, "<channel>")?, named(machine, "<machine>")?);
    let status = if is_held(client, channel, machine).await? {
        "held"
    } else {
        "not held"
    };
    println!("{status}");
    Ok(())
}

pub async fn lift(client: &Client, channel: &str, machine: &str) -> Result<(), KeepError> {
    let (channel, machine) = (named(channel, "<channel>")?, named(machine, "<machine>")?);
    if client.execute(LIFT, &[&channel, &machine]).await? == 0 {
        return Err(KeepError::Pass(format!(
            "{channel} on {machine} is not on hold"
        )));
    }
    println!("lina-core: lifted the hold of {channel} on {machine}");
    Ok(())
}
