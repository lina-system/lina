//! Read-only channel readers run as a core background routine.
//!
//! Each channel lives in its own submodule with only the HTTP GET calls that channel needs.
//! Credentials are read from the install vault by item name in settings and never stored in files.

pub mod calendar;
mod coverage;
pub mod discord;
pub mod mail;
pub mod slack;

use std::collections::{HashMap, HashSet};
use std::fs;
use std::io;
use std::path::Path;
use std::time::Duration;

use chrono::{DateTime, Utc};
use reqwest::StatusCode;
use serde::{Deserialize, Serialize};
use tokio_postgres::Client;

use crate::memory::keep::{channels, passes};
use crate::permissions::redact;
use crate::permissions::secrets::{Secret, Secrets as _, SecretsError, Vault};
use crate::settings::{self, ChannelReaderConfig};
use crate::store::{self, OwnerStore, Store};

/// Node name recorded in `memory.channel_passes` for passes run by the core.
pub const NODE: &str = "core";
/// Default interval between reader passes.
pub const PASS_INTERVAL: Duration = Duration::from_secs(10 * 60);
/// Default vault field label when settings omit `field`.
pub const DEFAULT_FIELD: &str = "credential";
/// Maximum outbound HTTP read calls a single reader pass may make.
pub const MAX_CALLS_PER_PASS: usize = 50;
/// Timeout for each outbound channel API request.
pub(crate) const REQUEST_TIMEOUT: Duration = Duration::from_secs(30);

const ROOM_CURSORS: &str = "SELECT r.key, r.left_out,
        (SELECT m.key FROM memory.channel_messages AS m
         WHERE m.room_id = r.room_id
         ORDER BY m.ts DESC, m.message_id DESC
         LIMIT 1),
        (SELECT extract(epoch FROM m.ts)::bigint FROM memory.channel_messages AS m
         WHERE m.room_id = r.room_id
         ORDER BY m.ts DESC, m.message_id DESC
         LIMIT 1)
    FROM memory.channel_rooms AS r
    JOIN memory.channel_accounts AS a ON a.account_id = r.account_id
    WHERE a.channel = $1 AND a.read_since IS NOT NULL AND ($1 <> 'mail' OR a.key = $2)";

const LEFT_OUT: &str = "SELECT EXISTS (SELECT 1
    FROM memory.channel_rooms AS r
    JOIN memory.channel_accounts AS a ON a.account_id = r.account_id
    WHERE a.channel = $1 AND ($1 <> 'mail' OR a.key = $2) AND r.key = $3 AND r.left_out)";

const KNOWN_KEYS: &str = "SELECT m.key
    FROM memory.channel_messages AS m
    JOIN memory.channel_rooms AS r ON r.room_id = m.room_id
    JOIN memory.channel_accounts AS a ON a.account_id = r.account_id
    WHERE a.channel = 'mail' AND a.read_since IS NOT NULL AND a.key = $1";

/// Production uses the official HTTPS hosts.
#[derive(Clone, Debug)]
pub struct Endpoints {
    pub calendar: String,
    pub discord: String,
    pub mail: String,
    pub slack: String,
}

impl Default for Endpoints {
    fn default() -> Self {
        Self {
            calendar: calendar::DEFAULT_API.to_owned(),
            discord: discord::DEFAULT_API.to_owned(),
            mail: mail::DEFAULT_API.to_owned(),
            slack: slack::DEFAULT_API.to_owned(),
        }
    }
}

/// Non-secret continuation state carried across passes so call caps never drop or starve rooms.
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct ReaderState {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    mail_check: Option<coverage::ReadProof>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    calendar_check: Option<coverage::ReadProof>,
    #[serde(default)]
    pub calendar: calendar::CalendarState,
    #[serde(default)]
    pub discord: discord::DiscordState,
    #[serde(default)]
    pub mail: mail::MailState,
    #[serde(default)]
    pub slack: slack::SlackState,
}

impl ReaderState {
    pub fn load(path: &Path) -> Self {
        fs::read(path)
            .ok()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or_default()
    }

    pub fn save(&self, path: &Path) -> io::Result<()> {
        let bytes = serde_json::to_vec(self).map_err(io::Error::other)?;
        let tmp = path.with_extension("json.tmp");
        fs::write(&tmp, bytes)?;
        fs::rename(&tmp, path)
    }
}

/// Cursor state loaded from `memory.channel_*` so a reader asks only for newer messages.
#[derive(Clone, Debug, Default)]
pub struct ChannelCursor {
    pub room_last_key: HashMap<String, String>,
    pub left_out_rooms: HashSet<String>,
    pub latest_ts_secs: Option<i64>,
    pub known_keys: HashSet<String>,
}

/// Failure from one channel reader pass.
#[derive(Debug, thiserror::Error)]
pub enum ReadError {
    #[error("channel refused reader: {code}")]
    Refused { code: &'static str },
    #[error("mail list refused reader: {code}")]
    MailRefused {
        code: &'static str,
        account: mail::MailAccount,
    },
    #[error("channel read failed ({code}): {detail}")]
    Failed { code: &'static str, detail: String },
}

impl ReadError {
    pub fn code(&self) -> &'static str {
        match self {
            Self::Refused { code } | Self::MailRefused { code, .. } | Self::Failed { code, .. } => {
                code
            }
        }
    }

    pub(crate) fn from_status(status: StatusCode) -> Self {
        match status {
            StatusCode::UNAUTHORIZED => Self::Refused {
                code: "sign_in_refused",
            },
            StatusCode::FORBIDDEN => Self::Refused {
                code: "grant_refused",
            },
            StatusCode::TOO_MANY_REQUESTS => Self::Refused {
                code: "rate_limited",
            },
            other => Self::Failed {
                code: "http_error",
                detail: format!("status {}", other.as_u16()),
            },
        }
    }

    pub(crate) fn transport(error: reqwest::Error) -> Self {
        Self::Failed {
            code: "network_error",
            detail: error.without_url().to_string(),
        }
    }

    pub(crate) fn decode(detail: impl Into<String>) -> Self {
        Self::Failed {
            code: "bad_response",
            detail: detail.into(),
        }
    }
}

/// Outcome of one channel's pass.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PassReport {
    pub channel: &'static str,
    pub messages: usize,
    pub written: u64,
    pub skipped_held: bool,
    pub error_code: Option<&'static str>,
    pub(crate) refused_mail: Option<mail::MailAccount>,
}

pub(crate) fn http_client() -> Result<reqwest::Client, ReadError> {
    reqwest::Client::builder()
        .timeout(REQUEST_TIMEOUT)
        .build()
        .map_err(ReadError::transport)
}

fn store_error(error: tokio_postgres::Error) -> ReadError {
    ReadError::Failed {
        code: "store_error",
        detail: error.to_string(),
    }
}

/// Whether `room` is left out now. A reader asks right before each call that returns content, because a pass can last
/// longer than the owner's decision. An error ends the pass, so an unknown answer fetches nothing.
/// Mail is matched by its account too: without `mail_account` no mail room is ever found.
pub(crate) async fn left_out(
    client: &Client,
    channel: &str,
    mail_account: Option<&str>,
    room: &str,
) -> Result<bool, ReadError> {
    // The writer masks both before it stores them.
    let (account, room) = (mail_account.map(redact::stored), redact::stored(room));
    let row = client
        .query_one(LEFT_OUT, &[&channel, &account, &room])
        .await
        .map_err(store_error)?;
    Ok(row.get(0))
}

/// Loads per-room last message keys, left-out rooms, and known keys for `channel`.
async fn load_cursor(
    client: &Client,
    channel: &str,
    mail_account: Option<&str>,
) -> Result<ChannelCursor, ReadError> {
    let mut cursor = ChannelCursor::default();
    for row in client
        .query(ROOM_CURSORS, &[&channel, &mail_account])
        .await
        .map_err(store_error)?
    {
        let room_key: String = row.get(0);
        let left_out: bool = row.get(1);
        let last_key: Option<String> = row.get(2);
        let last_ts: Option<i64> = row.get(3);
        if left_out {
            cursor.left_out_rooms.insert(room_key);
            continue;
        }
        if let Some(key) = last_key {
            cursor.room_last_key.insert(room_key, key);
        }
        if let Some(ts) = last_ts {
            cursor.latest_ts_secs = Some(cursor.latest_ts_secs.map_or(ts, |prev| prev.max(ts)));
        }
    }
    if let Some(account) = mail_account {
        for row in client
            .query(KNOWN_KEYS, &[&account])
            .await
            .map_err(store_error)?
        {
            cursor.known_keys.insert(row.get(0));
        }
    }
    Ok(cursor)
}

/// Runs one pass for each enabled and configured channel reader.
pub async fn run_once(
    store: &Store,
    owner_store: &OwnerStore,
    vault: Option<&Vault>,
    endpoints: &Endpoints,
    state: &mut ReaderState,
    now: DateTime<Utc>,
) -> Vec<PassReport> {
    run_once_with_budget(
        store,
        owner_store,
        vault,
        endpoints,
        state,
        MAX_CALLS_PER_PASS,
        now,
    )
    .await
}

/// Same as [`run_once`], with an explicit per-channel outbound call budget.
pub async fn run_once_with_budget(
    store: &Store,
    owner_store: &OwnerStore,
    vault: Option<&Vault>,
    endpoints: &Endpoints,
    state: &mut ReaderState,
    max_calls: usize,
    now: DateTime<Utc>,
) -> Vec<PassReport> {
    let (revision, channels, readers) = match store
        .shared(async |tx| settings::channel_readers(tx).await)
        .await
    {
        Ok(found) => found,
        Err(error) => {
            store::report(&error);
            return Vec::new();
        }
    };

    let plan = [
        ("discord", readers.discord.as_ref()),
        ("mail", readers.mail.as_ref()),
        ("slack", readers.slack.as_ref()),
        ("calendar", readers.calendar.as_ref()),
    ];
    let active: Vec<(&'static str, &ChannelReaderConfig)> = plan
        .into_iter()
        .filter_map(|(name, cfg)| {
            (channels.get(name) == Some(&true))
                .then_some(cfg)
                .flatten()
                .map(|c| (name, c))
        })
        .collect();
    if active.is_empty() {
        return Vec::new();
    }

    let mut owner = match owner_store.client().await {
        Ok(client) => client,
        Err(error) => {
            store::report(&error);
            return Vec::new();
        }
    };

    let mut reports = Vec::with_capacity(active.len());
    for (name, cfg) in active {
        let check = if name == "calendar" || (name == "mail" && max_calls > 1) {
            coverage::ReadProof::begin(&owner, name, revision, now).await
        } else {
            None
        };
        let report = run_channel(
            &mut owner, name, cfg, vault, endpoints, state, max_calls, now,
        )
        .await;
        if !report.skipped_held && report.error_code.is_none() {
            match name {
                "mail" => state.mail_check = check,
                "calendar" => state.calendar_check = check,
                _ => {}
            }
        }
        reports.push(report);
    }
    reports
}

#[allow(
    clippy::too_many_arguments,
    reason = "passes the per-channel reader state, endpoints, vault, and budget directly"
)]
async fn run_channel(
    owner: &mut Client,
    channel: &'static str,
    cfg: &ChannelReaderConfig,
    vault: Option<&Vault>,
    endpoints: &Endpoints,
    state: &mut ReaderState,
    max_calls: usize,
    now: DateTime<Utc>,
) -> PassReport {
    match passes::is_held(owner, channel, NODE).await {
        Ok(true) => {
            return PassReport {
                channel,
                messages: 0,
                written: 0,
                skipped_held: true,
                error_code: None,
                refused_mail: None,
            };
        }
        Ok(false) => {}
        Err(error) => {
            eprintln!("lina-core: channel reader {channel} hold check failed: {error}");
            return PassReport {
                channel,
                messages: 0,
                written: 0,
                skipped_held: false,
                error_code: Some("store_error"),
                refused_mail: None,
            };
        }
    }

    let at = now.to_rfc3339();
    let token = match read_secret(vault, cfg).await {
        Ok(secret) => secret,
        Err(code) => {
            record_failure(owner, channel, &at, code).await;
            return PassReport {
                channel,
                messages: 0,
                written: 0,
                skipped_held: false,
                error_code: Some(code),
                refused_mail: None,
            };
        }
    };

    let mut next_state = state.clone();
    let result = async {
        match channel {
            "discord" => match cfg
                .account
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                Some(account) => {
                    discord::read_pass(
                        &endpoints.discord,
                        &token,
                        account,
                        owner,
                        &load_cursor(owner, channel, None).await?,
                        &mut next_state.discord,
                        max_calls,
                    )
                    .await
                }
                None => Err(ReadError::Failed {
                    code: "config_error",
                    detail: "discord reader requires settings.channel_readers.discord.account"
                        .to_owned(),
                }),
            },
            "mail" => {
                mail::read_pass(
                    &endpoints.mail,
                    &token,
                    &cfg.shared_mailboxes,
                    owner,
                    &mut next_state.mail,
                    max_calls,
                    now,
                )
                .await
            }
            "slack" => {
                slack::read_pass(
                    &endpoints.slack,
                    &token,
                    owner,
                    &load_cursor(owner, channel, None).await?,
                    &mut next_state.slack,
                    max_calls,
                )
                .await
            }
            "calendar" => {
                calendar::read_pass(
                    &endpoints.calendar,
                    &token,
                    cfg.account.as_deref().unwrap_or_default(),
                    owner,
                    &mut next_state.calendar,
                    max_calls,
                    now,
                )
                .await
            }
            _ => Ok(Vec::new()),
        }
    }
    .await;

    match result {
        Ok(messages) => {
            let count = messages.len();
            match channels::ingest(owner, &messages).await {
                Ok(written) => {
                    *state = next_state;
                    let count_i32 = i32::try_from(count).unwrap_or(i32::MAX);
                    if let Err(error) =
                        passes::record_good(owner, channel, NODE, &at, count_i32).await
                    {
                        eprintln!(
                            "lina-core: channel reader {channel} pass record failed: {error}"
                        );
                    }
                    PassReport {
                        channel,
                        messages: count,
                        written,
                        skipped_held: false,
                        error_code: None,
                        refused_mail: None,
                    }
                }
                Err(error) => {
                    eprintln!("lina-core: channel reader {channel} intake failed: {error}");
                    record_failure(owner, channel, &at, "intake_error").await;
                    PassReport {
                        channel,
                        messages: count,
                        written: 0,
                        skipped_held: false,
                        error_code: Some("intake_error"),
                        refused_mail: None,
                    }
                }
            }
        }
        Err(error) => {
            let code = error.code();
            eprintln!("lina-core: channel reader {channel} pass failed: {error}");
            record_failure(owner, channel, &at, code).await;
            PassReport {
                channel,
                messages: 0,
                written: 0,
                skipped_held: false,
                error_code: Some(code),
                refused_mail: match error {
                    ReadError::MailRefused { account, .. } => Some(account),
                    _ => None,
                },
            }
        }
    }
}

pub(crate) async fn read_secret(
    vault: Option<&Vault>,
    cfg: &ChannelReaderConfig,
) -> Result<Secret, &'static str> {
    let Some(vault) = vault else {
        return Err("sign_in_refused");
    };
    let field = cfg.field.as_deref().unwrap_or(DEFAULT_FIELD);
    match vault.r#use(&[(cfg.item.as_str(), field)]).await {
        Ok(mut used) if !used.is_empty() => Ok(used.remove(0).value),
        Ok(_) => Err("sign_in_refused"),
        Err(
            SecretsError::Off
            | SecretsError::Missing(_)
            | SecretsError::NoField { .. }
            | SecretsError::TooShort(_)
            | SecretsError::Doubled { .. },
        ) => Err("sign_in_refused"),
        Err(_) => Err("vault_error"),
    }
}

async fn record_failure(owner: &Client, channel: &str, at: &str, code: &'static str) {
    if let Err(error) = passes::record_failed(owner, channel, NODE, at, code).await {
        eprintln!("lina-core: channel reader {channel} failure record failed: {error}");
    }
}
