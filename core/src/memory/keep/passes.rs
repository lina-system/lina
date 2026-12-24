//! `lina-core keep channels pass|failed|held|lift` (lina#1876).

use chrono::DateTime;
use tokio_postgres::Client;

use super::KeepError;

/// The vault gave the reader nothing to sign in with, so no account refused anything. It holds the channel source like
/// a refusal: only the person can put the credential there.
pub(crate) const CREDENTIAL_MISSING: &str = "credential_missing";

const REFUSED: &[&str] = &[
    CREDENTIAL_MISSING,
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

/// `failing_since` moves only when a good pass came after the last failed one: a good pass reported late, from before
/// the failure, starts no new one.
const FAILED: &str = "INSERT INTO memory.channel_passes (channel, node, failed_at, failed_code, held_at, failing_since)
     VALUES ($1, $2, $3::text::timestamptz, $4, CASE WHEN $5::boolean THEN $3::text::timestamptz END, $3::text::timestamptz)
     ON CONFLICT (channel, node) DO UPDATE SET failed_at = EXCLUDED.failed_at,
         failed_code = EXCLUDED.failed_code,
         failing_since = CASE WHEN channel_passes.good_at > channel_passes.failed_at THEN EXCLUDED.failed_at
             ELSE coalesce(channel_passes.failing_since, EXCLUDED.failed_at) END,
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
