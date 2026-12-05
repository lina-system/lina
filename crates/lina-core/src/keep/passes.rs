//! `lina-core keep channels pass <channel> <machine> <at> <messages>` and `... failed <channel> <machine> <at> <code>`
//! (lina#1876): record one pass of a channel source on a machine. A pass is one read of the source; `<messages>` is how
//! many new messages it found, and 0 is a good pass of a quiet channel. A bad argument writes nothing. The notices a
//! failed pass or a silence gives are the goal driver's (crate::channel_notice), not intake's.

use chrono::DateTime;
use regex::Regex;
use tokio_postgres::Client;

use crate::Error;

/// A good pass sets the time and the count and clears `told`, so a fault after it is told once again.
const GOOD: &str = "INSERT INTO channel.passes (channel, machine, good_at, good_messages)
     VALUES ($1, $2, $3::text::timestamptz, $4)
     ON CONFLICT (channel, machine) DO UPDATE SET good_at = EXCLUDED.good_at,
         good_messages = EXCLUDED.good_messages, told = false";

/// A failed pass leaves `told` as it is, so a second failure of the same fault is not told again.
const FAILED: &str = "INSERT INTO channel.passes (channel, machine, failed_at, failed_code)
     VALUES ($1, $2, $3::text::timestamptz, $4)
     ON CONFLICT (channel, machine) DO UPDATE SET failed_at = EXCLUDED.failed_at,
         failed_code = EXCLUDED.failed_code";

fn named<'a>(value: &'a str, what: &'static str) -> Result<&'a str, Error> {
    if value.is_empty() {
        return Err(Error::Pass(format!("{what} must not be empty")));
    }
    Ok(value)
}

fn time(value: &str) -> Result<String, Error> {
    DateTime::parse_from_rfc3339(value)
        .map(|at| at.to_rfc3339())
        .map_err(|_| Error::Pass("<at> must be an RFC 3339 time with a time zone".to_owned()))
}

/// Keeps a good pass of `channel` on `machine` at `at` that found `messages` new messages.
pub async fn good(
    client: &Client,
    channel: &str,
    machine: &str,
    at: &str,
    messages: &str,
) -> Result<(), Error> {
    let (channel, machine, at) = (
        named(channel, "<channel>")?,
        named(machine, "<machine>")?,
        time(at)?,
    );
    let count = Some(messages)
        .filter(|text| !text.is_empty() && text.bytes().all(|byte| byte.is_ascii_digit()))
        .and_then(|text| text.parse::<i32>().ok())
        .ok_or_else(|| Error::Pass("<messages> must be a whole number, 0 or more".to_owned()))?;
    client
        .execute(GOOD, &[&channel, &machine, &at, &count])
        .await?;
    println!("lina-core: kept a pass of {channel} on {machine}");
    Ok(())
}

/// Keeps a pass of `channel` on `machine` at `at` that could not read, for the reason `code`.
pub async fn failed(
    client: &Client,
    channel: &str,
    machine: &str,
    at: &str,
    code: &str,
) -> Result<(), Error> {
    let (channel, machine, at) = (
        named(channel, "<channel>")?,
        named(machine, "<machine>")?,
        time(at)?,
    );
    if !Regex::new("^[a-z][a-z0-9_]{0,39}$").unwrap().is_match(code) {
        return Err(Error::Pass(
            "<code> must be lower-case letters, digits and underscores, starting with a letter, at most 40".to_owned(),
        ));
    }
    client
        .execute(FAILED, &[&channel, &machine, &at, &code])
        .await?;
    println!("lina-core: kept a failed pass of {channel} on {machine}");
    Ok(())
}
