//! `lina-core keep channels pass|failed|held|lift` (lina#1876).

use chrono::{DateTime, Utc};
use serde_json::Value;
use tokio_postgres::{Client, GenericClient};

use std::time::SystemTime;

use super::IntakeError;
use crate::talk::notice::MailFailingNotice;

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

const GOOD: &str = "INSERT INTO channels.passes (channel, node, good_at, good_messages)
     VALUES ($1, $2, $3::text::timestamptz, $4)
     ON CONFLICT (channel, node) DO UPDATE SET good_at = EXCLUDED.good_at,
         good_messages = EXCLUDED.good_messages,
         told = CASE WHEN EXCLUDED.good_at > coalesce(passes.failed_at, '-infinity') THEN false ELSE passes.told END,
         lifted = CASE WHEN EXCLUDED.good_at > coalesce(passes.failed_at, '-infinity'::timestamptz) THEN false ELSE passes.lifted END
     WHERE passes.held_at IS NULL AND EXCLUDED.good_at > coalesce(passes.good_at, '-infinity')";

/// `failing_since` moves only when a good pass came after the last failed one: a good pass reported late, from before
/// the failure, starts no new one.
const FAILED: &str = "INSERT INTO channels.passes (channel, node, failed_at, failed_code, held_at, failing_since)
     VALUES ($1, $2, $3::text::timestamptz, $4, CASE WHEN $5::boolean THEN $3::text::timestamptz END, $3::text::timestamptz)
     ON CONFLICT (channel, node) DO UPDATE SET failed_at = EXCLUDED.failed_at,
         failed_code = EXCLUDED.failed_code,
         failing_since = CASE WHEN passes.good_at > passes.failed_at THEN EXCLUDED.failed_at
             ELSE coalesce(passes.failing_since, EXCLUDED.failed_at) END,
         told = CASE WHEN passes.lifted OR ($5::boolean AND EXCLUDED.failed_at > coalesce(passes.good_at, '-infinity'))
             THEN false ELSE passes.told END,
         lifted = false,
         held_at = coalesce(passes.held_at, CASE WHEN $5::boolean
             AND EXCLUDED.failed_at > coalesce(passes.good_at, '-infinity') THEN EXCLUDED.failed_at END)
     WHERE passes.held_at IS NULL AND EXCLUDED.failed_at > coalesce(passes.failed_at, '-infinity')";

/// Lifting keeps failed_at/told so an older replay neither re-holds nor re-notifies; `lifted` arms the next failure.
const LIFT: &str = "UPDATE channels.passes SET held_at = NULL, told = true, lifted = true
     WHERE channel = $1 AND node = $2 AND held_at IS NOT NULL";

const HELD: &str =
    "SELECT held_at IS NOT NULL FROM channels.passes WHERE channel = $1 AND node = $2";

/// The hold of the core's mail reader that started at `$1` and the notice told of, with nothing about the mail reader
/// changed in the settings since.
const UNCHANGED_MAIL_HOLD: &str = "SELECT s.settings #> '{channel_readers,mail}' FROM channels.passes p
    CROSS JOIN LATERAL (SELECT settings, rev FROM public.settings WHERE at <= p.held_at ORDER BY rev DESC LIMIT 1) s
    WHERE p.channel='mail' AND p.node='core' AND p.held_at=$1::text::timestamptz
        AND p.told AND s.settings #> '{channels,mail}'='true'::jsonb
        AND $2::timestamptz >= p.held_at AND $3::text=p.channel AND $4::text=p.node AND $5::text=p.failed_code
        AND NOT EXISTS (SELECT FROM public.settings later WHERE later.rev > s.rev
            AND (later.settings #> '{channels,mail}' IS DISTINCT FROM 'true'::jsonb
                OR later.settings #> '{channel_readers,mail}' IS DISTINCT FROM s.settings #> '{channel_readers,mail}'))";

const TOLD_MAIL_HOLD: &str = "SELECT held_at, failed_code FROM channels.passes
    WHERE channel='mail' AND node='core' AND told AND held_at=$1::text::timestamptz
        AND $2::timestamptz >= held_at AND $3::text=channel AND $4::text=node AND $5::text=failed_code";

/// The mail reader's settings when its hold since `held_at` is the one `notice` told of and they are unchanged.
pub(crate) async fn unchanged_mail_hold(
    client: &Client,
    held_at: &str,
    notice: &MailFailingNotice,
) -> Result<Option<Option<Value>>, tokio_postgres::Error> {
    Ok(client
        .query_opt(
            UNCHANGED_MAIL_HOLD,
            &[
                &held_at,
                &notice.at,
                &notice.channel,
                &notice.machine,
                &notice.code,
            ],
        )
        .await?
        .map(|r| r.get(0)))
}

/// Ends that hold; false when it is no longer the one the notice told of.
pub(crate) async fn end_mail_hold(
    client: &Client,
    held_at: &str,
    notice: &MailFailingNotice,
) -> Result<bool, tokio_postgres::Error> {
    let update = format!(
        "UPDATE channels.passes SET held_at = NULL, good_at = clock_timestamp(),
            good_messages = 0, told = false, lifted = false
         WHERE channel = 'mail' AND node = 'core' AND held_at = $1::text::timestamptz
            AND EXISTS ({UNCHANGED_MAIL_HOLD})"
    );
    let ended = client
        .execute(
            &update,
            &[
                &held_at,
                &notice.at,
                &notice.channel,
                &notice.machine,
                &notice.code,
            ],
        )
        .await?;
    Ok(ended == 1)
}

/// The time and code of the mail reader's hold since `held_at`, when it is the one `notice` told of.
pub(crate) async fn told_mail_hold(
    client: &impl GenericClient,
    held_at: &str,
    notice: &MailFailingNotice,
) -> Result<Option<(SystemTime, String)>, tokio_postgres::Error> {
    Ok(client
        .query_opt(
            TOLD_MAIL_HOLD,
            &[
                &held_at,
                &notice.at,
                &notice.channel,
                &notice.machine,
                &notice.code,
            ],
        )
        .await?
        .map(|r| (r.get(0), r.get(1))))
}

const READERS: &str = "WITH switches AS (
        SELECT w.key AS channel, w.value = 'true'::jsonb AS enabled
        FROM (SELECT settings FROM public.settings ORDER BY rev DESC LIMIT 1) AS s, jsonb_each(s.settings->'channels') AS w
    )
    SELECT coalesce(p.channel, w.channel), p.node, w.enabled, p.good_at, p.failed_at, p.failed_code,
        p.held_at IS NOT NULL
    FROM channels.passes AS p FULL JOIN switches AS w ON w.channel = p.channel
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

pub async fn is_held(client: &Client, channel: &str, machine: &str) -> Result<bool, IntakeError> {
    Ok(client
        .query_opt(HELD, &[&channel, &machine])
        .await?
        .is_some_and(|r| r.get(0)))
}

fn named<'a>(value: &'a str, what: &'static str) -> Result<&'a str, IntakeError> {
    if value.is_empty() {
        return Err(IntakeError::Pass(format!("{what} must not be empty")));
    }
    Ok(value)
}

fn validate_base<'a>(
    channel: &'a str,
    machine: &'a str,
    at: &str,
) -> Result<(&'a str, &'a str, String), IntakeError> {
    let (channel, machine) = (named(channel, "<channel>")?, named(machine, "<machine>")?);
    let at = DateTime::parse_from_rfc3339(at)
        .map(|dt| dt.to_rfc3339())
        .map_err(|_| {
            IntakeError::Pass("<at> must be an RFC 3339 time with a time zone".to_owned())
        })?;
    Ok((channel, machine, at))
}

async fn ensure_open(client: &Client, channel: &str, machine: &str) -> Result<(), IntakeError> {
    if is_held(client, channel, machine).await? {
        return Err(IntakeError::Pass(format!(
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
) -> Result<(), IntakeError> {
    let (channel, machine, at) = validate_base(channel, machine, at)?;
    if count < 0 {
        return Err(IntakeError::Pass(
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
) -> Result<(), IntakeError> {
    let count = Some(messages)
        .filter(|t| !t.is_empty() && t.bytes().all(|b| b.is_ascii_digit()))
        .and_then(|t| t.parse::<i32>().ok())
        .ok_or_else(|| {
            IntakeError::Pass("<messages> must be a whole number, 0 or more".to_owned())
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
) -> Result<(), IntakeError> {
    let (channel, machine, at) = validate_base(channel, machine, at)?;
    let valid = !code.is_empty()
        && code.len() <= 40
        && code.bytes().next().is_some_and(|b| b.is_ascii_lowercase())
        && code
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_');
    if !valid {
        return Err(IntakeError::Pass(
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
) -> Result<(), IntakeError> {
    record_failed(client, channel, machine, at, code).await?;
    println!("lina-core: kept a failed pass of {channel} on {machine}");
    Ok(())
}

pub async fn held(client: &Client, channel: &str, machine: &str) -> Result<(), IntakeError> {
    let (channel, machine) = (named(channel, "<channel>")?, named(machine, "<machine>")?);
    let status = if is_held(client, channel, machine).await? {
        "held"
    } else {
        "not held"
    };
    println!("{status}");
    Ok(())
}

pub async fn lift(client: &Client, channel: &str, machine: &str) -> Result<(), IntakeError> {
    let (channel, machine) = (named(channel, "<channel>")?, named(machine, "<machine>")?);
    if client.execute(LIFT, &[&channel, &machine]).await? == 0 {
        return Err(IntakeError::Pass(format!(
            "{channel} on {machine} is not on hold"
        )));
    }
    println!("lina-core: lifted the hold of {channel} on {machine}");
    Ok(())
}
