//! `lina-core keep channels pass <channel> <machine> <at> <messages>` and `... failed <channel> <machine> <at> <code>`
//! (lina#1876): record one pass of a channel source on a machine. A pass is one read of the source; `<messages>` is how
//! many new messages it found, and 0 is a good pass of a quiet channel. A bad argument writes nothing. The notices a
//! failed pass or a silence gives are the goal driver's (crate::channel_notice), not intake's.
//!
//! A pass the channel itself refused (a code of [`REFUSED`]) puts the channel on that machine on hold: `pass` and
//! `failed` are refused until `lift`, and `held` tells a reader whether it may read. Any other code is a fault on our
//! side (a store that cannot be opened, the core not reached): recorded and noticed, never held, so the next pass is
//! taken. A rate limit on a granted API that states its wait is the reader's to wait out: it reports no failed pass
//! for it, only the pass it makes after the wait, so the core has nothing to store for it.
//!
//! A report older than the stored one never moves a time back or re-arms a told fault.

use chrono::DateTime;
use regex::Regex;
use tokio_postgres::Client;

use crate::Error;

/// What the channel itself refuses with. `rate_limited` is a limit beyond the wait the channel states.
const REFUSED: &[&str] = &[
    "sign_in_refused",
    "grant_refused",
    "challenge",
    "signed_out",
    "rate_limited",
];

/// A good pass is taken only when it is newer than the stored one and the row is not held. It ends a fault, and so
/// clears `told` and `lifted`, only when it is after the failed pass; a replay of an old report leaves them as they are.
const GOOD: &str = "INSERT INTO channel.passes (channel, machine, good_at, good_messages)
     VALUES ($1, $2, $3::text::timestamptz, $4)
     ON CONFLICT (channel, machine) DO UPDATE SET good_at = EXCLUDED.good_at,
         good_messages = EXCLUDED.good_messages,
         told = CASE WHEN EXCLUDED.good_at > coalesce(passes.failed_at, '-infinity') THEN false ELSE passes.told END,
         lifted = CASE WHEN EXCLUDED.good_at > coalesce(passes.failed_at, '-infinity'::timestamptz) THEN false ELSE passes.lifted END
     WHERE passes.held_at IS NULL AND EXCLUDED.good_at > coalesce(passes.good_at, '-infinity')";

/// A failed pass is taken only when it is newer than the stored one and the row is not held, and leaves `told` as it
/// is, so a second failure of the same fault is not told again. The first failure after a lift is a new fault and is
/// told. `$5` is a refusal: it holds the row, unless a good pass is already later than it (that fault was over, and no
/// notice would tell the hold).
const FAILED: &str = "INSERT INTO channel.passes (channel, machine, failed_at, failed_code, held_at)
     VALUES ($1, $2, $3::text::timestamptz, $4, CASE WHEN $5::boolean THEN $3::text::timestamptz END)
     ON CONFLICT (channel, machine) DO UPDATE SET failed_at = EXCLUDED.failed_at,
         failed_code = EXCLUDED.failed_code,
         told = CASE WHEN passes.lifted OR ($5::boolean AND EXCLUDED.failed_at > coalesce(passes.good_at, '-infinity'))
             THEN false ELSE passes.told END,
         lifted = false,
         held_at = coalesce(passes.held_at, CASE WHEN $5::boolean
             AND EXCLUDED.failed_at > coalesce(passes.good_at, '-infinity') THEN EXCLUDED.failed_at END)
     WHERE passes.held_at IS NULL AND EXCLUDED.failed_at > coalesce(passes.failed_at, '-infinity')";

/// Lifting keeps the failed pass, told, as the mark a replay of that refusal is older than, so a replay neither holds
/// the row again nor is told again. `lifted` makes the next failed pass after it a new fault.
const LIFT: &str = "UPDATE channel.passes SET held_at = NULL, told = true, lifted = true
     WHERE channel = $1 AND machine = $2 AND held_at IS NOT NULL";

const HELD: &str =
    "SELECT held_at IS NOT NULL FROM channel.passes WHERE channel = $1 AND machine = $2";

async fn is_held(client: &Client, channel: &str, machine: &str) -> Result<bool, Error> {
    Ok(client
        .query_opt(HELD, &[&channel, &machine])
        .await?
        .is_some_and(|row| row.get(0)))
}

/// Fails when `channel` on `machine` is on hold, before anything is written.
async fn open(client: &Client, channel: &str, machine: &str) -> Result<(), Error> {
    if is_held(client, channel, machine).await? {
        return Err(Error::Pass(format!(
            "{channel} on {machine} is on hold until the person lifts it"
        )));
    }
    Ok(())
}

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
    open(client, channel, machine).await?;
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
    open(client, channel, machine).await?;
    let refused = REFUSED.contains(&code);
    client
        .execute(FAILED, &[&channel, &machine, &at, &code, &refused])
        .await?;
    println!("lina-core: kept a failed pass of {channel} on {machine}");
    Ok(())
}

/// Prints `held` or `not held` for `channel` on `machine`, so a reader asks before it reads.
pub async fn held(client: &Client, channel: &str, machine: &str) -> Result<(), Error> {
    let (channel, machine) = (named(channel, "<channel>")?, named(machine, "<machine>")?);
    println!(
        "{}",
        if is_held(client, channel, machine).await? {
            "held"
        } else {
            "not held"
        }
    );
    Ok(())
}

/// Lifts the hold of `channel` on `machine`. A channel that is not on hold fails and nothing is written.
pub async fn lift(client: &Client, channel: &str, machine: &str) -> Result<(), Error> {
    let (channel, machine) = (named(channel, "<channel>")?, named(machine, "<machine>")?);
    if client.execute(LIFT, &[&channel, &machine]).await? == 0 {
        return Err(Error::Pass(format!(
            "{channel} on {machine} is not on hold"
        )));
    }
    println!("lina-core: lifted the hold of {channel} on {machine}");
    Ok(())
}
